//! `review_step`: an independent reviewer decides whether a finished todo item
//! is really done. The harness runs the item's check, collects the diff since
//! the step started and gives both, with the task, to a separate read-only
//! agent that has not seen the conversation. Its PASS makes the item
//! `verified`; its FAIL reopens the item with the findings.

use super::icons;
use super::task::{SubagentTimeouts, execute_with_hook_and_timeouts};
use crate::client::StreamEvent;
use crate::config::Config;
use crate::step_verify;
use crate::todo_store::{TodoItem, TodoSnapshot, TodoStatus, TodoStore};
use crate::tools::{FunctionDefinition, Tool, ToolExecution};
use serde_json::json;
use std::path::Path;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const REVIEW_TIMEOUT: Duration = Duration::from_secs(900);

pub fn get_definition() -> Tool {
    Tool {
        tool_type: "function".to_string(),
        function: FunctionDefinition {
            name: "review_step".to_string(),
            description: "Have a finished todo item reviewed by an independent agent. It sees the task, the item, the diff since the item was started and the output of the item's check, not this conversation. PASS makes the item `verified`; FAIL puts it back to in_progress with the findings. Use it for items without a check and for items where a passing check does not prove enough.".to_string(),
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

pub(super) async fn execute_classified(
    arguments: &serde_json::Value,
    cwd: &str,
    cancellation: CancellationToken,
    tx: mpsc::UnboundedSender<StreamEvent>,
    client: &reqwest::Client,
    config: &Config,
    request_hook: Option<crate::client::RequestStartedHook>,
) -> ToolExecution {
    match review(arguments, cwd, cancellation, tx, client, config, request_hook).await {
        Ok(output) => ToolExecution::success(output, cwd),
        Err(output) => ToolExecution::error(output, cwd),
    }
}

async fn review(
    arguments: &serde_json::Value,
    cwd: &str,
    cancellation: CancellationToken,
    tx: mpsc::UnboundedSender<StreamEvent>,
    client: &reqwest::Client,
    config: &Config,
    request_hook: Option<crate::client::RequestStartedHook>,
) -> Result<String, String> {
    let id = arguments["todo_id"].as_str().unwrap_or("").trim();
    let error = |error: &dyn std::fmt::Display| format!("ERROR: {error}");
    let store = TodoStore::open(Path::new(cwd)).map_err(|e| error(&e))?;
    let item = find_item(&store.get().map_err(|e| error(&e))?, id).map_err(|e| error(&e))?;
    let reviewer = config.for_reviewer().map_err(|e| error(&e))?;

    let mut check = None;
    if let Some(command) = &item.check {
        let outcome =
            step_verify::run_check(command, cwd, config.check_timeout(), &cancellation, &tx).await;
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

    // Leave the reviewer most of its window for reading code (about 4 bytes
    // per token, a quarter of the window for the diff).
    let diff = step_verify::step_diff(
        cwd,
        item.base.as_deref().unwrap_or_default(),
        reviewer.input_token_budget(),
    )
    .await;
    let prompt = step_verify::review_prompt(
        arguments[super::INTERNAL_TASK_KEY].as_str().unwrap_or(""),
        &item,
        check.as_ref(),
        &diff,
        arguments["focus"].as_str().unwrap_or(""),
    );
    let _ = tx.send(StreamEvent::ToolProgress(format!(
        "Reviewing '{id}' with {}",
        reviewer.model
    )));
    let result = execute_with_hook_and_timeouts(
        &prompt,
        cancellation,
        tx,
        client,
        &reviewer,
        request_hook,
        SubagentTimeouts {
            execution: REVIEW_TIMEOUT,
            containment: Duration::from_secs(30),
        },
    )
    .await;
    if result.is_error {
        return Err(format!(
            "ERROR: the review of '{id}' did not finish, so it is not verified: {}",
            result.output
        ));
    }
    let report = crate::watchers::without_thinking(&result.output)
        .trim()
        .to_string();
    let Some(passed) = step_verify::parse_verdict(&report) else {
        return Err(format!(
            "ERROR: the reviewer gave no verdict, so '{id}' is not verified. Its report:\n{report}"
        ));
    };
    store
        .record_verification(
            &item,
            passed,
            &format!(
                "review passed ({}){}",
                reviewer.model,
                item.check
                    .as_ref()
                    .map(|check| format!("; check passed: {check}"))
                    .unwrap_or_default()
            ),
        )
        .map_err(|e| error(&e))?;
    if passed {
        Ok(format!("REVIEW PASSED: '{id}' is verified.\n\n{report}"))
    } else {
        Err(format!(
            "REVIEW FAILED: '{id}' is in_progress again. Fix the findings, then review it again. If a finding is wrong, say why in `focus`.\n\n{report}"
        ))
    }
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
        let mut expected: Vec<String> =
            step_verify::REVIEW_TOOLS.iter().map(|n| n.to_string()).collect();
        expected.sort();
        assert_eq!(names, expected);
        for name in ["run_shell_command", "write_file", "review_step", "web_fetch", "todowrite"] {
            assert!(
                !crate::tools::is_tool_allowed(
                    &config,
                    crate::tools::ToolSurface::Headless,
                    name
                ),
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
