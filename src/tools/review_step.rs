//! `review_step`: an independent reviewer decides whether a finished todo item
//! is really done. The harness runs the item's check, collects the diff since
//! the step started and gives both, with the task, to a separate read-only
//! agent that has not seen the conversation. Its PASS makes the item
//! `verified`; its FAIL reopens the item with the findings.

use super::icons;
use super::task::{SubagentTimeouts, execute_with_hook_and_timeouts};
use crate::client::StreamEvent;
use crate::config::Config;
use crate::step_verify::{self, Pictures};
use crate::todo_store::{TodoItem, TodoSnapshot, TodoStatus, TodoStore};
use crate::tools::{FunctionDefinition, Tool, ToolExecution};
use serde_json::json;
use std::path::Path;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const REVIEW_TIMEOUT: Duration = Duration::from_secs(900);
/// After this many rejections an item is no longer reviewed by itself.
pub(super) const MAX_FAILED_REVIEWS: u32 = 3;

pub fn get_definition() -> Tool {
    Tool {
        tool_type: "function".to_string(),
        function: FunctionDefinition {
            name: "review_step".to_string(),
            description: "Have a finished todo item reviewed by an independent agent. It sees the task, the item, the diff since the item was started and the output of the item's check, not this conversation. PASS makes the item `verified`; FAIL puts it back to in_progress with the findings. Use it for items without a check and for items where a passing check does not prove enough. An item that changes what the user sees needs its `screenshots` set first (todowrite); its review starts by itself when you complete it.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "todo_id": {
                        "type": "string",
                        "description": "id of the todo item to review"
                    },
                    "focus": {
                        "type": "string",
                        "description": "Optional: what the reviewer should look at closely"
                    },
                    "description": {
                        "type": "string",
                        "description": "Short description of the action"
                    },
                    "tool_call_id": {
                        "type": "string",
                        "description": "A unique, descriptive string identifier for this call"
                    }
                },
                "required": ["todo_id", "description", "tool_call_id"]
            }),
        },
    }
}

pub fn get_ui_description(arguments: &serde_json::Value) -> String {
    format!(
        "{} Review step: {}",
        icons::COMMAND,
        arguments["todo_id"].as_str().unwrap_or("?")
    )
}

fn find_item(snapshot: &TodoSnapshot, id: &str) -> Result<TodoItem, String> {
    let item = snapshot
        .todos
        .iter()
        .find(|item| item.id.as_deref() == Some(id))
        .ok_or_else(|| format!("todo_id '{id}' is not in the todo list"))?;
    match item.status {
        TodoStatus::Verified => Err(format!("'{id}' is already verified")),
        TodoStatus::Cancelled => Err(format!("'{id}' is cancelled")),
        TodoStatus::Pending => Err(format!("'{id}' has not been started")),
        TodoStatus::InProgress | TodoStatus::Completed => Ok(item.clone()),
    }
}

/// What a review needs besides the item.
pub(super) struct Reviewing<'a> {
    /// The confirmed contract and the user's words.
    pub task: &'a str,
    pub client: &'a reqwest::Client,
    pub config: &'a Config,
    pub request_hook: Option<crate::client::RequestStartedHook>,
}

pub(super) async fn execute_classified(
    arguments: &serde_json::Value,
    cwd: &str,
    cancellation: CancellationToken,
    tx: mpsc::UnboundedSender<StreamEvent>,
    client: &reqwest::Client,
    config: &Config,
    request_hook: Option<crate::client::RequestStartedHook>,
) -> ToolExecution {
    let reviewing = Reviewing {
        task: arguments[super::INTERNAL_TASK_KEY].as_str().unwrap_or(""),
        client,
        config,
        request_hook,
    };
    match review(arguments, cwd, cancellation, tx, reviewing).await {
        Ok(output) => ToolExecution::success(output, cwd),
        Err(output) => ToolExecution::error(output, cwd),
    }
}

async fn review(
    arguments: &serde_json::Value,
    cwd: &str,
    cancellation: CancellationToken,
    tx: mpsc::UnboundedSender<StreamEvent>,
    reviewing: Reviewing<'_>,
) -> Result<String, String> {
    let id = arguments["todo_id"].as_str().unwrap_or("").trim();
    let error = |error: &dyn std::fmt::Display| format!("ERROR: {error}");
    let store = TodoStore::open(Path::new(cwd)).map_err(|e| error(&e))?;
    let snapshot = store.get().map_err(|e| error(&e))?;
    let item = find_item(&snapshot, id).map_err(|e| error(&e))?;
    if reviewing.config.fresh_session_per_step()
        && let Some(request) = super::todowrite::notes_request(&item, &snapshot.todos)
    {
        return Err(request);
    }

    let mut check = None;
    if let Some(command) = &item.check {
        let timeout = reviewing.config.check_timeout();
        let outcome = step_verify::run_check(command, cwd, timeout, &cancellation, &tx).await;
        if cancellation.is_cancelled() {
            return Err("[Operation Cancelled by User]".to_string());
        }
        if !outcome.passed {
            // Nothing to review yet; the check already says no.
            store
                .record_verification(&item, false, "")
                .map_err(|e| error(&e))?;
            return Err(format!(
                "CHECK FAILED for '{id}': {command}\n{}\nThe item was not reviewed and is in_progress. Fix the cause first.",
                outcome.report
            ));
        }
        check = Some(outcome);
    }
    let focus = arguments["focus"].as_str().unwrap_or("");
    judge(
        &store,
        &item,
        check.as_ref(),
        focus,
        cwd,
        cancellation,
        tx,
        reviewing,
    )
    .await
}

/// Whether the item changes what the user sees, and the files that say so.
pub(super) async fn changes_screen(
    item: &TodoItem,
    cwd: &str,
    config: &Config,
) -> Option<Vec<String>> {
    if !config.review_screen_steps() {
        return None;
    }
    let files =
        step_verify::changed_screen_files(cwd, item.base.as_deref().unwrap_or_default()).await;
    (item.visual || !files.is_empty()).then_some(files)
}

/// Asks the reviewer about an item whose check (if any) has passed and
/// records the verdict.
#[allow(clippy::too_many_arguments)]
pub(super) async fn judge(
    store: &TodoStore,
    item: &TodoItem,
    check: Option<&step_verify::CheckOutcome>,
    focus: &str,
    cwd: &str,
    cancellation: CancellationToken,
    tx: mpsc::UnboundedSender<StreamEvent>,
    reviewing: Reviewing<'_>,
) -> Result<String, String> {
    let id = item.id.as_deref().unwrap_or("?");
    let error = |error: &dyn std::fmt::Display| format!("ERROR: {error}");
    let reviewer = reviewing.config.for_reviewer().map_err(|e| error(&e))?;
    let pictures = match changes_screen(item, cwd, reviewing.config).await {
        None => Pictures::NotNeeded,
        Some(_) if !reviewer.enable_image_processing_tool => {
            Pictures::Missing("image processing is switched off in the settings".to_string())
        }
        Some(files) => match step_verify::attach_screenshots(item, cwd, &files) {
            Ok(pictures) => pictures,
            Err(request) => {
                store
                    .record_verification(item, false, "")
                    .map_err(|e| error(&e))?;
                return Err(format!(
                    "NOT VERIFIED: '{id}' is in_progress again.\n{request}"
                ));
            }
        },
    };

    // Leave the reviewer most of its window for reading code (about 4 bytes
    // per token, a quarter of the window for the diff).
    let diff = step_verify::step_diff(
        cwd,
        item.base.as_deref().unwrap_or_default(),
        reviewer.input_token_budget(),
    )
    .await;
    let prompt = step_verify::review_prompt(reviewing.task, item, check, &diff, focus, &pictures);
    let _ = tx.send(StreamEvent::ToolProgress(format!(
        "Reviewing '{id}' with {}",
        reviewer.model
    )));
    let result = execute_with_hook_and_timeouts(
        &prompt,
        cancellation,
        tx,
        reviewing.client,
        &reviewer,
        reviewing.request_hook,
        SubagentTimeouts {
            execution: REVIEW_TIMEOUT,
            containment: Duration::from_secs(30),
        },
    )
    .await;
    if result.is_error {
        return Err(format!(
            "ERROR: the review of '{id}' did not finish, so it is not verified. Call review_step to try again: {}",
            result.output
        ));
    }
    let report = crate::watchers::without_thinking(&result.output)
        .trim()
        .to_string();
    let Some(passed) = step_verify::parse_verdict(&report) else {
        return Err(format!(
            "ERROR: the reviewer gave no verdict, so '{id}' is not verified. Call review_step to try again. Its report:\n{report}"
        ));
    };
    if !passed {
        let snapshot = store.record_failed_review(item).map_err(|e| error(&e))?;
        let failed = snapshot
            .todos
            .iter()
            .find(|stored| stored.id == item.id)
            .map_or(1, |stored| stored.failed_reviews);
        let advice = if failed >= MAX_FAILED_REVIEWS {
            "It has now failed several reviews. Fix what is really wrong; if you disagree with the rest, complete the item: it stays unverified, and you must tell the user what the reviewer objected to."
        } else {
            "Fix the findings, then complete it again. If a finding is wrong, say why in `notes`."
        };
        return Err(format!(
            "REVIEW FAILED: '{id}' is in_progress again. {advice}\n\n{report}"
        ));
    }
    let seen = match &pictures {
        Pictures::NotNeeded => String::new(),
        Pictures::Attached(pictures) => format!("; {} screenshots seen", pictures.len()),
        Pictures::Missing(reason) => format!("; NO screenshots: {reason}"),
    };
    let checked = item
        .check
        .as_ref()
        .map(|check| format!("; check passed: {check}"))
        .unwrap_or_default();
    store
        .record_verification(
            item,
            true,
            &format!("review passed ({}){seen}{checked}", reviewer.model),
        )
        .map_err(|e| error(&e))?;
    Ok(format!("REVIEW PASSED: '{id}' is verified.\n\n{report}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::todo_store::TodoPriority;

    #[test]
    fn only_started_unverified_items_are_reviewed() {
        let snapshot = TodoSnapshot {
            revision: 1,
            todos: [
                ("p", TodoStatus::Pending),
                ("i", TodoStatus::InProgress),
                ("c", TodoStatus::Completed),
                ("v", TodoStatus::Verified),
            ]
            .into_iter()
            .map(|(id, status)| TodoItem::new(id, id, status, TodoPriority::Low))
            .collect(),
        };
        assert!(find_item(&snapshot, "i").is_ok() && find_item(&snapshot, "c").is_ok());
        for id in ["p", "v", "nope"] {
            assert!(find_item(&snapshot, id).is_err(), "{id}");
        }
    }

    #[test]
    fn reviewers_get_read_only_tools_and_no_reviewer_of_their_own() {
        let config = Config::default().for_reviewer().unwrap();
        let mut names: Vec<String> =
            crate::tools::get_tools_for_surface(&config, crate::tools::ToolSurface::Headless)
                .into_iter()
                .map(|tool| tool.function.name)
                .collect();
        names.sort();
        // Pictures only when image processing is on.
        let mut expected: Vec<String> = step_verify::REVIEW_TOOLS
            .iter()
            .filter(|name| **name != "process_image")
            .map(|n| n.to_string())
            .collect();
        expected.sort();
        assert_eq!(names, expected);
        for name in [
            "run_shell_command",
            "write_file",
            "review_step",
            "web_fetch",
            "todowrite",
        ] {
            assert!(
                !crate::tools::is_tool_allowed(&config, crate::tools::ToolSurface::Headless, name),
                "{name}"
            );
        }
        assert!(!crate::tools::is_tool_allowed(
            &Config::default(),
            crate::tools::ToolSurface::Headless,
            "review_step"
        ));
    }
}
