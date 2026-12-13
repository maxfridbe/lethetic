use super::icons;
use super::review_step::{self, Reviewing};
use crate::client::StreamEvent;
use crate::step_verify;
use crate::todo_store::{TodoItem, TodoPriority, TodoSnapshot, TodoStatus, TodoStore};
use crate::tools::{FunctionDefinition, Tool, ToolExecution};
use serde_json::json;
use std::path::Path;

pub fn get_definition() -> Tool {
    Tool {
        tool_type: "function".to_string(),
        function: FunctionDefinition {
            name: "todowrite".to_string(),
            description: "Update the task todo list. Replaces the entire list with the provided todos. Use this to track your work: create tasks at the start, update status as you go, mark done when complete. Give every item you can a `check` command: when you mark the item completed the harness runs it, and the item becomes `verified` on exit 0 or goes back to in_progress with the output. Set `visual` on every item that changes what the user sees: a check alone never verifies it; give `screenshots` of the finished state when you complete it, and an independent reviewer looks at them. Read back the current list by calling with the same todos.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "todos": {
                        "type": "array",
                        "description": "The complete todo list (replaces the existing list)",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": {
                                    "type": "string",
                                    "description": "Short unique identifier, e.g. 'setup-db', 'write-tests'. Other tool calls name it in their todo_id."
                                },
                                "content": {
                                    "type": "string",
                                    "description": "Description of the task"
                                },
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "completed", "cancelled"],
                                    "description": "Current status. Only the harness sets `verified`; keep sending such items as completed."
                                },
                                "priority": {
                                    "type": "string",
                                    "enum": ["high", "medium", "low"],
                                    "description": "Task priority"
                                },
                                "check": {
                                    "type": "string",
                                    "description": "Shell command that exits 0 only when this item is really done (a build, a test, a script that tests the behaviour). Set it while planning; it cannot be changed once the item is in_progress."
                                },
                                "notes": {
                                    "type": "string",
                                    "description": "Required when you finish the item. The next step runs in a new session that sees only this, so write down what you found out, so that nobody has to look it up again: exact names, signatures and file:line (also in libraries), values and limits, commands that work, decisions, pitfalls. Facts, not 'understood the structure'."
                                },
                                "visual": {
                                    "type": "boolean",
                                    "description": "true when the item changes what the user sees on screen"
                                },
                                "screenshots": {
                                    "type": "array",
                                    "items": {"type": "string"},
                                    "description": "For a visual item, when completing it: paths of up to 6 images of the running app, taken after the last change, that show the result in every view and window size the item names"
                                },
                                "no_screenshots": {
                                    "type": "string",
                                    "description": "Only when the app cannot be run here: why there are no screenshots"
                                }
                            },
                            "required": ["id", "content", "status", "priority"]
                        }
                    },
                    "description": {
                        "type": "string",
                        "description": "Short description of the update"
                    },
                    "tool_call_id": {
                        "type": "string",
                        "description": "Unique identifier for this call"
                    }
                },
                "required": ["todos", "description", "tool_call_id"]
            }),
        },
    }
}

pub fn get_ui_description(arguments: &serde_json::Value) -> String {
    if let Some(desc) = arguments["description"].as_str() {
        return format!("{} {}", icons::COMMAND, desc);
    }
    let count = arguments["todos"].as_array().map_or(0, |a| a.len());
    format!("{} Todo update ({} tasks)", icons::COMMAND, count)
}

pub async fn execute(todos: &serde_json::Value, cwd: &str) -> String {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    execute_classified(
        &json!({"todos": todos}),
        cwd,
        tokio_util::sync::CancellationToken::new(),
        &tx,
        std::time::Duration::from_secs(60),
        None,
    )
    .await
    .output
}

/// Shorter notes than this say nothing a next step could use.
const MIN_NOTES_CHARS: usize = 100;

/// What to answer when an item is finished without notes for the steps that
/// are still open: the next one starts without this conversation.
pub(super) fn notes_request(item: &TodoItem, all: &[TodoItem]) -> Option<String> {
    let open: Vec<&str> = all
        .iter()
        .filter(|other| other.id != item.id && other.status.is_open())
        .map(|other| other.content.as_str())
        .take(8)
        .collect();
    let written = item.notes.as_deref().unwrap_or("").trim().chars().count();
    if open.is_empty() || written >= MIN_NOTES_CHARS {
        return None;
    }
    let problem = if written == 0 {
        "needs `notes` first".to_string()
    } else {
        format!(
            "has `notes` that are too short: {written} characters given, at least {MIN_NOTES_CHARS} needed. Add more detail to the notes"
        )
    };
    Some(format!(
        "NOT FINISHED: '{}' {problem}. The next step starts in a new session that does not see this conversation, only the notes. Write down what you found out that these steps need, so that nobody has to look it up again: exact names, signatures and file:line (also in libraries), values and limits, commands that work, decisions, pitfalls. Then finish the item again. Still open:\n- {}",
        item.id.as_deref().unwrap_or("?"),
        open.join("\n- ")
    ))
}

pub(super) async fn execute_classified(
    arguments: &serde_json::Value,
    cwd: &str,
    cancellation_token: tokio_util::sync::CancellationToken,
    tx: &tokio::sync::mpsc::UnboundedSender<StreamEvent>,
    check_timeout: std::time::Duration,
    reviewing: Option<Reviewing<'_>>,
) -> ToolExecution {
    if cancellation_token.is_cancelled() {
        return ToolExecution::error("[Operation Cancelled by User]", cwd);
    }
    let mut todos = match TodoStore::parse_todos(&arguments["todos"]) {
        Ok(todos) => todos,
        Err(error) => return ToolExecution::error(format!("ERROR: {error}"), cwd),
    };
    // Every item needs an id so tool calls can name the item they serve.
    let mut next = 1;
    for index in 0..todos.len() {
        if todos[index]
            .id
            .as_deref()
            .is_none_or(|id| id.trim().is_empty())
        {
            while todos
                .iter()
                .any(|todo| todo.id.as_deref() == Some(&format!("t{next}")))
            {
                next += 1;
            }
            todos[index].id = Some(format!("t{next}"));
        }
    }
    if let Some(todo) = todos.iter().find(|todo| {
        todo.check
            .as_deref()
            .is_some_and(step_verify::check_is_vacuous)
    }) {
        return ToolExecution::error(
            format!(
                "ERROR: the check of '{}' always succeeds, so it proves nothing. Give a command that fails when the item is not done, or leave the check out and use review_step.",
                todo.id.as_deref().unwrap_or("?")
            ),
            cwd,
        );
    }
    let asked = todos.clone();
    let base = step_verify::head_commit(cwd).await;
    let store = match TodoStore::open(Path::new(cwd)) {
        Ok(store) => store,
        Err(error) => {
            return ToolExecution::error(format!("ERROR: Could not open todo store: {error}"), cwd);
        }
    };
    if cancellation_token.is_cancelled() {
        return ToolExecution::error("[Operation Cancelled by User]", cwd);
    }
    let was_finished = |id: &Option<String>, before: &TodoSnapshot| {
        before
            .todos
            .iter()
            .any(|item| item.id == *id && !item.status.is_open())
    };
    let before = match store.get() {
        Ok(before) => before,
        Err(error) => {
            return ToolExecution::error(format!("ERROR: Could not read todos: {error}"), cwd);
        }
    };
    let mut reports = Vec::new();
    let mut failed = false;
    if reviewing
        .as_ref()
        .is_some_and(|reviewing| reviewing.config.fresh_session_per_step())
    {
        for index in 0..todos.len() {
            let mut item = todos[index].clone();
            if !matches!(item.status, TodoStatus::Completed | TodoStatus::Verified)
                || was_finished(&item.id, &before)
            {
                continue;
            }
            if item.notes.is_none() {
                item.notes = before
                    .todos
                    .iter()
                    .find(|stored| stored.id == item.id)
                    .and_then(|stored| stored.notes.clone());
            }
            if let Some(request) = notes_request(&item, &todos) {
                todos[index].status = TodoStatus::InProgress;
                reports.push(request);
                failed = true;
            }
        }
    }
    let mut snapshot = match store.replace_current_from(todos, base.as_deref()) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return ToolExecution::error(
                format!("ERROR: Could not safely write todos: {error}"),
                cwd,
            );
        }
    };

    reports.extend(kept_against_request(&asked, &snapshot));
    // Run the checks of the items that are now claimed to be done.
    let claimed: Vec<TodoItem> = snapshot
        .todos
        .iter()
        .filter(|item| item.status == TodoStatus::Completed)
        .cloned()
        .collect();
    let mut reviewing = reviewing;
    for item in claimed {
        let id = item.id.as_deref().unwrap_or("?");
        // A step that changes the screen is verified by a reviewer who looks
        // at it; "it compiles" says nothing about that.
        let visual = match &reviewing {
            Some(reviewing) => review_step::changes_screen(&item, cwd, reviewing.config)
                .await
                .is_some(),
            None => item.visual,
        };
        let again = was_finished(&item.id, &before);
        if (visual && again) || (!visual && item.check.is_none()) {
            continue;
        }
        let outcome = match &item.check {
            Some(check) => Some(
                step_verify::run_check(check, cwd, check_timeout, &cancellation_token, tx).await,
            ),
            None => None,
        };
        if visual && outcome.as_ref().is_none_or(|outcome| outcome.passed) {
            let Some(reviewing) = reviewing.as_mut() else {
                continue;
            };
            if item.failed_reviews >= review_step::MAX_FAILED_REVIEWS {
                reports.push(format!(
                    "'{id}' stays unverified after {} failed reviews. Tell the user what the reviewer objected to.",
                    item.failed_reviews
                ));
                continue;
            }
            if cancellation_token.is_cancelled() {
                break;
            }
            let verdict = review_step::judge(
                &store,
                &item,
                outcome.as_ref(),
                "",
                cwd,
                cancellation_token.clone(),
                tx.clone(),
                Reviewing {
                    task: reviewing.task,
                    client: reviewing.client,
                    config: reviewing.config,
                    request_hook: reviewing.request_hook.clone(),
                },
            )
            .await;
            failed |= verdict.is_err();
            reports.push(verdict.unwrap_or_else(|report| report));
            match store.get() {
                Ok(updated) => snapshot = updated,
                Err(error) => reports.push(format!("ERROR: Could not read todos: {error}")),
            }
            continue;
        }
        let Some(outcome) = outcome else { continue };
        let check = item.check.as_deref().unwrap_or_default();
        failed |= !outcome.passed;
        match store.record_verification(&item, outcome.passed, &format!("check passed: {check}")) {
            Ok(updated) => snapshot = updated,
            Err(error) => {
                return ToolExecution::error(
                    format!("ERROR: Could not record the check of '{id}': {error}"),
                    cwd,
                );
            }
        }
        reports.push(if outcome.passed {
            format!("CHECK PASSED for '{id}': {check}\nThe item is verified.")
        } else {
            format!(
                "CHECK FAILED for '{id}': {check}\n{}\nThe item is NOT done and is in_progress again. Fix the cause, then mark it completed to run the check again. If the check itself is wrong, use ask_the_user.",
                outcome.report
            )
        });
    }

    let mut output = format!(
        "Todo list updated ({} tasks, revision {}):\n\n",
        snapshot.todos.len(),
        snapshot.revision
    );
    let mut unproven = Vec::new();
    for item in snapshot.todos {
        if item.status == TodoStatus::Completed {
            unproven.extend(item.id.clone());
        }
        let status_icon = match item.status {
            TodoStatus::Verified => "✔ verified",
            TodoStatus::Completed => "✓ completed, not verified",
            TodoStatus::InProgress => "→",
            TodoStatus::Cancelled => "✗",
            TodoStatus::Pending => "○",
        };
        let priority = match item.priority {
            TodoPriority::High => "[H]",
            TodoPriority::Medium => "[M]",
            TodoPriority::Low => "[L]",
        };
        let id = item.id.map(|id| format!(" ({id})")).unwrap_or_default();
        output.push_str(&format!("{status_icon} {priority} {}{id}\n", item.content));
    }
    for report in reports {
        output.push_str(&format!("\n{report}\n"));
    }
    if !unproven.is_empty() {
        output.push_str(&format!(
            "\nCompleted without proof: {}. Call review_step with the item's id to have it reviewed and verified.\n",
            unproven.join(", ")
        ));
    }
    if failed {
        return ToolExecution::error(output, cwd);
    }
    ToolExecution::success(output, cwd)
}

/// Tells the model where the store's rules overrode its list.
fn kept_against_request(asked: &[TodoItem], stored: &TodoSnapshot) -> Vec<String> {
    let mut notes = Vec::new();
    for item in &stored.todos {
        let id = item.id.as_deref().unwrap_or("?");
        match asked.iter().find(|asked| asked.id == item.id) {
            None => notes.push(format!(
                "'{id}' was kept: it has a check and is not finished. Finish it, or resend it as cancelled."
            )),
            Some(asked)
                if asked
                    .check
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|check| !check.is_empty() && Some(check) != item.check.as_deref()) =>
            {
                notes.push(format!(
                    "The check of '{id}' was NOT changed: work on it has started. It stays: {}",
                    item.check.as_deref().unwrap_or("(none)")
                ));
            }
            Some(_) => {}
        }
    }
    notes
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn completing_an_item_runs_its_check() {
        let dir = tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let list = |status: &str| {
            json!([
                {"id": "a", "content": "make it", "status": status, "priority": "high", "check": "test -f made"},
                {"id": "b", "content": "next", "status": "pending", "priority": "low"}
            ])
        };
        let status = || TodoStore::open(dir.path()).unwrap().get().unwrap().todos[0].status;
        execute(&list("in_progress"), cwd).await;
        let failed = execute(&list("completed"), cwd).await;
        assert!(
            failed.contains("CHECK FAILED for 'a'") && failed.contains("EXIT_CODE: 1"),
            "{failed}"
        );
        assert_eq!(status(), TodoStatus::InProgress);

        let mut weaker = list("completed");
        weaker[0]["check"] = json!("test -d .");
        let refused = execute(&weaker, cwd).await;
        assert!(
            refused.contains("was NOT changed") && refused.contains("CHECK FAILED"),
            "{refused}"
        );

        fs::write(dir.path().join("made"), "x").unwrap();
        let passed = execute(&list("completed"), cwd).await;
        assert!(
            passed.contains("CHECK PASSED for 'a'") && passed.contains("✔ verified"),
            "{passed}"
        );
        assert_eq!(status(), TodoStatus::Verified);
        // Verified once: sending the list again does not run the check again.
        fs::remove_file(dir.path().join("made")).unwrap();
        assert!(!execute(&list("completed"), cwd).await.contains("CHECK"));
        assert_eq!(status(), TodoStatus::Verified);
    }

    #[test]
    fn notes_are_asked_for_while_other_items_are_open() {
        let item = |id: &str, status, notes: Option<String>| TodoItem {
            notes,
            ..TodoItem::new(id, id, status, TodoPriority::Low)
        };
        let open = item("b", TodoStatus::Pending, None);
        let done = item("c", TodoStatus::Completed, None);
        let short = item(
            "a",
            TodoStatus::Completed,
            Some("Understood structure.".to_string()),
        );
        assert!(
            notes_request(&short, &[short.clone(), open.clone()])
                .unwrap()
                .contains("- b")
        );
        assert_eq!(notes_request(&short, &[short.clone(), done]), None);
        let short_text = notes_request(&short, &[short.clone(), open.clone()]).unwrap();
        assert!(
            short_text.contains("too short")
                && short_text.contains("21 characters")
                && short_text.contains("100"),
            "{short_text}"
        );
        assert!(!short_text.contains("needs `notes` first"), "{short_text}");
        let missing = item("a", TodoStatus::Completed, None);
        assert!(
            notes_request(&missing, &[missing.clone(), open.clone()])
                .unwrap()
                .contains("needs `notes` first")
        );
        let full = item("a", TodoStatus::Completed, Some("fact ".repeat(30)));
        assert_eq!(notes_request(&full, &[full.clone(), open]), None);
    }

    #[tokio::test]
    async fn empty_proof_is_refused_and_missing_proof_is_named() {
        let dir = tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let vacuous = execute(&json!([{"id": "a", "content": "x", "status": "pending", "priority": "low", "check": "true"}]), cwd).await;
        assert!(vacuous.starts_with("ERROR") && vacuous.contains("proves nothing"));
        let unproven = execute(
            &json!([{"id": "a", "content": "x", "status": "completed", "priority": "low"}]),
            cwd,
        )
        .await;
        assert!(
            unproven.contains("Completed without proof: a"),
            "{unproven}"
        );
    }

    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_todowrite_creates_file() {
        let dir = tempdir().unwrap();
        let todos = json!([
            {"id": "t1", "content": "Write tests", "status": "pending", "priority": "high"},
            {"id": "t2", "content": "Deploy", "status": "completed", "priority": "low"}
        ]);
        let result = execute(&todos, dir.path().to_str().unwrap()).await;
        assert!(result.contains("2 tasks"), "{}", result);
        assert!(result.contains("Write tests"));
        assert!(
            crate::storage::native::read_text_path(&dir.path().join(".lethetic/todos.json"))
                .is_ok()
        );
    }

    #[tokio::test]
    async fn test_todowrite_rejects_non_array_without_writing() {
        let dir = tempdir().unwrap();
        let todo_dir = dir.path().join(".lethetic");
        fs::create_dir(&todo_dir).unwrap();
        let todo_path = todo_dir.join("todos.json");
        fs::write(&todo_path, "existing-safe").unwrap();

        let result = execute(&json!({"not": "an array"}), dir.path().to_str().unwrap()).await;

        assert!(result.contains("Invalid todo list"), "{result}");
        assert_eq!(fs::read_to_string(todo_path).unwrap(), "existing-safe");
    }

    #[tokio::test]
    async fn test_todowrite_status_icons() {
        let dir = tempdir().unwrap();
        let todos = json!([
            {"content": "done task", "status": "completed", "priority": "medium"},
            {"content": "wip task",  "status": "in_progress", "priority": "high"}
        ]);
        let result = execute(&todos, dir.path().to_str().unwrap()).await;
        assert!(result.contains('✓'), "{}", result);
        assert!(result.contains('→'), "{}", result);
    }

    #[tokio::test]
    async fn pre_cancelled_todowrite_does_not_create_a_store() {
        let dir = tempdir().unwrap();
        let token = tokio_util::sync::CancellationToken::new();
        token.cancel();

        let result = execute_classified(
            &json!({"todos": [{"content": "never written", "status": "pending", "priority": "low"}]}),
            dir.path().to_str().unwrap(),
            token,
            &tokio::sync::mpsc::unbounded_channel().0,
            std::time::Duration::from_secs(60),
            None,
        )
        .await;

        assert!(result.is_error);
        assert_eq!(result.output, "[Operation Cancelled by User]");
        assert!(!dir.path().join(".lethetic").exists());
    }
}
