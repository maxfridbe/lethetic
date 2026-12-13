//! A new session for each verified step.
//!
//! Long sessions make local models slow and repetitive. When a todo item
//! becomes `verified` and more items are open, the next item starts in a new
//! session (`fresh_session_per_step`). The system prompt, with the confirmed
//! contract, stays the same, so the server's prompt cache still covers it; the
//! history is replaced by the message built here.

use crate::todo_store::{TodoSnapshot, TodoStatus};

/// Every handoff message starts with this, so transcripts show it is not
/// from the user.
pub const MESSAGE_PREFIX: &str = "[lethetic step handoff]";
const REQUESTS_START: &str = "<user_messages>\n";
const REQUESTS_END: &str = "\n</user_messages>";
const MAX_REQUESTS_CHARS: usize = 12_000;
const MAX_CHANGES_CHARS: usize = 4_000;

/// Items that became verified between two states of the list.
pub fn newly_verified(before: &TodoSnapshot, after: &TodoSnapshot) -> Option<String> {
    after
        .todos
        .iter()
        .rfind(|item| {
            // An item that was not known before was verified in another session.
            item.status == TodoStatus::Verified
                && before
                    .todos
                    .iter()
                    .any(|old| old.id == item.id && old.status != TodoStatus::Verified)
        })
        .and_then(|item| item.id.clone())
}

/// What the user said in a session, from its user messages. A message that is
/// itself a handoff contributes the user messages it carried.
pub fn user_requests<'a>(messages: impl Iterator<Item = &'a str>) -> String {
    let mut requests = Vec::new();
    for message in messages {
        let message = message.trim();
        if message.starts_with(MESSAGE_PREFIX) {
            if let Some((_, rest)) = message.split_once(REQUESTS_START)
                && let Some((carried, _)) = rest.split_once(REQUESTS_END)
            {
                requests.push(carried.to_string());
            }
        } else if !message.is_empty()
            && !message.starts_with(crate::auto_continue::MESSAGE_PREFIX)
            && !message.starts_with(crate::background::NOTICE_PREFIX)
        {
            // The markers must stay unique.
            requests.push(message.replace(REQUESTS_END.trim(), "").to_string());
        }
    }
    // The first request says what the task is and the last ones correct it.
    let joined = requests.join("\n---\n");
    let count = joined.chars().count();
    if count <= MAX_REQUESTS_CHARS {
        return joined;
    }
    let half = MAX_REQUESTS_CHARS / 2;
    let head: String = joined.chars().take(half).collect();
    let tail: String = joined.chars().skip(count - half).collect();
    format!("{head}\n[… cut …]\n{tail}")
}

const LOOKUPS_START: &str = "<looked_up>\n";
const LOOKUPS_END: &str = "\n</looked_up>";
const MAX_LOOKUPS: usize = 40;

/// Reads and searches outside the project (library sources, mostly) with the
/// first line found, so that the next session goes straight there instead of
/// searching again. Project files are left out: they change. `earlier` are the
/// user messages of the session, one of which may be a handoff with a list.
pub fn lookups<'a>(
    earlier: impl Iterator<Item = &'a str>,
    messages: &[crate::context::Message],
    cwd: &str,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    for message in earlier {
        if message.trim().starts_with(MESSAGE_PREFIX)
            && let Some((_, rest)) = message.split_once(LOOKUPS_START)
            && let Some((carried, _)) = rest.split_once(LOOKUPS_END)
        {
            lines.extend(carried.lines().map(str::to_string));
        }
    }
    let results: std::collections::HashMap<String, String> = messages
        .iter()
        .filter(|message| message.role == "tool" && !message.tool_result_is_error)
        .filter_map(|message| {
            crate::context::ContextManager::extract_tool_result_fields(&message.content)
        })
        .collect();
    for call in messages
        .iter()
        .flat_map(|message| message.tool_calls.iter().flatten())
    {
        let Some(result) = results.get(&call.id) else {
            continue;
        };
        let arguments = &call.function.arguments;
        let text = |name: &str| arguments[name].as_str().unwrap_or("");
        let what = match call.function.name.as_str() {
            "read_file" | "read_file_lines" => {
                let path = [text("path"), text("file_path")].concat();
                match (
                    arguments["start_line"].as_u64(),
                    arguments["end_line"].as_u64(),
                ) {
                    (Some(from), Some(to)) => format!("{path}:{from}-{to}"),
                    _ => path,
                }
            }
            "search_text" | "find_symbol" | "glob" => {
                format!("{}{} in {}", text("pattern"), text("symbol"), text("path"))
            }
            "run_shell_command" if looks_outside(text("command"), cwd) => {
                text("command").to_string()
            }
            _ => continue,
        };
        if call.function.name != "run_shell_command" && !names_outside_path(&what, cwd) {
            continue;
        }
        let found = result
            .lines()
            .map(str::trim)
            .find(|line| {
                !line.is_empty()
                    && !line.starts_with("EXIT_CODE:")
                    && !line.ends_with("OUT:")
                    && !line.ends_with("ERR:")
            })
            .unwrap_or("(nothing)");
        let line = format!("- {} → {}", one_line(&what, 240), one_line(found, 140));
        lines.retain(|known| *known != line);
        lines.push(line);
    }
    lines
        .split_off(lines.len().saturating_sub(MAX_LOOKUPS))
        .join("\n")
}

fn one_line(text: &str, max: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = text.replace("looked_up>", "").replace("user_messages>", "");
    if text.chars().count() <= max {
        return text;
    }
    format!("{}…", text.chars().take(max).collect::<String>())
}

/// Whether one part of the command reads or searches outside the project (a
/// build whose output is filtered with grep does not).
fn looks_outside(command: &str, cwd: &str) -> bool {
    !command.contains("sed -i")
        && !command.contains("<<")
        && command.split(['|', ';', '&', '\n']).any(|part| {
            part.split(|c: char| c.is_whitespace() || matches!(c, '(' | '"' | '\''))
                .any(|word| {
                    matches!(
                        word,
                        "grep" | "rg" | "sed" | "cat" | "head" | "find" | "awk"
                    )
                })
                && names_outside_path(part, cwd)
        })
}

/// Whether `text` names an absolute path that is neither in the project nor
/// in a place that only holds temporary files.
fn names_outside_path(text: &str, cwd: &str) -> bool {
    text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '=' | '(' | ';' | '`'))
        .any(|word| {
            let word = word.replacen("~/", "/home/", 1);
            word.starts_with('/')
                && word.matches('/').count() > 2
                && !word.starts_with(cwd)
                && !["/tmp/", "/dev/", "/proc/", "/sys/", "/usr/bin/", "/bin/"]
                    .iter()
                    .any(|place| word.starts_with(place))
        })
}

/// The first message of the new session.
pub fn message(
    finished: &str,
    requests: &str,
    todos: &TodoSnapshot,
    changes: Option<&str>,
    lookups: &str,
    has_contract: bool,
) -> String {
    let mut text = format!(
        "{MESSAGE_PREFIX} Step '{finished}' is verified. You continue the task in a new session; the earlier conversation is gone, and what you need is here.\n\nWhat the user said:\n{REQUESTS_START}{requests}{REQUESTS_END}\n\nFinished steps:\n"
    );
    for item in &todos.todos {
        if item.status.is_open() || item.status == TodoStatus::Cancelled {
            continue;
        }
        text.push_str(&format!(
            "- {} [{}] {}\n",
            item.id.as_deref().unwrap_or("?"),
            item.status.as_str(),
            item.content
        ));
        if let Some(evidence) = &item.evidence {
            text.push_str(&format!("  proof: {evidence}\n"));
        }
        if let Some(notes) = &item.notes {
            text.push_str(&format!("  notes: {}\n", notes.replace('\n', "\n  ")));
        }
    }
    if let Some(changes) = changes.map(str::trim).filter(|changes| !changes.is_empty()) {
        let changes: String = changes.chars().take(MAX_CHANGES_CHARS).collect();
        text.push_str(&format!(
            "\nFiles changed in step '{finished}':\n{changes}\n"
        ));
    }
    if !lookups.is_empty() {
        text.push_str(&format!(
            "\nAlready looked up outside the project in earlier steps. Use the notes above first; if you need more, open these places directly instead of searching again:\n{LOOKUPS_START}{lookups}{LOOKUPS_END}\n"
        ));
    }
    let next = todos
        .todos
        .iter()
        .find(|item| item.status == TodoStatus::InProgress)
        .or_else(|| {
            todos
                .todos
                .iter()
                .find(|item| item.status == TodoStatus::Pending)
        });
    if let Some(next) = next {
        text.push_str(&format!(
            "\nNext step: {} — {}\n",
            next.id.as_deref().unwrap_or("?"),
            next.content
        ));
        if let Some(check) = &next.check {
            text.push_str(&format!("It is done when this passes: {check}\n"));
        }
        if next.visual {
            text.push_str("It changes the screen: finish it with screenshots for the reviewer.\n");
        }
    }
    text.push_str(if has_contract {
        "\nThe task contract in your system prompt is confirmed; do not call restate_task again. Set the next step to in_progress with todowrite (resend every item) and start on it. Do not repeat finished steps."
    } else {
        "\nThe task is already agreed; do not call restate_task again. Set the next step to in_progress with todowrite (resend every item) and start on it. Do not repeat finished steps."
    });
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::todo_store::{TodoItem, TodoPriority};

    fn list(first: TodoStatus) -> TodoSnapshot {
        let mut a = TodoItem::new("a", "parse it", first, TodoPriority::High);
        a.notes = Some("uses serde\nnot nom".to_string());
        a.evidence = Some("check passed: cargo test parse".to_string());
        let mut b = TodoItem::new("b", "print it", TodoStatus::Pending, TodoPriority::High);
        b.check = Some("cargo test print".to_string());
        TodoSnapshot {
            revision: 1,
            todos: vec![a, b],
        }
    }

    #[test]
    fn only_a_new_verdict_counts() {
        let (open, done) = (list(TodoStatus::Completed), list(TodoStatus::Verified));
        assert_eq!(newly_verified(&open, &done).as_deref(), Some("a"));
        assert_eq!(newly_verified(&done, &done), None);
        assert_eq!(newly_verified(&open, &open), None);
        assert_eq!(newly_verified(&TodoSnapshot::default(), &done), None);
    }

    #[test]
    fn the_message_carries_everything_the_next_step_needs() {
        let text = message(
            "a",
            "write a tool",
            &list(TodoStatus::Verified),
            Some("src/p.rs | 4"),
            "- /lib/x.rs:1-9 → fn x()",
            true,
        );
        for part in [
            "write a tool",
            "a [verified] parse it",
            "cargo test parse",
            "uses serde\n  not nom",
            "src/p.rs",
            "/lib/x.rs:1-9",
            "Next step: b — print it",
            "cargo test print",
        ] {
            assert!(text.contains(part), "{part} missing in {text}");
        }
    }

    #[test]
    fn library_lookups_are_carried_and_project_and_scratch_files_are_not() {
        let mut context = crate::context::ContextManager::new(100_000, None);
        let mut call = |id: &str, name: &str, arguments: serde_json::Value, result: &str| {
            let call: crate::context::ToolCall = serde_json::from_value(serde_json::json!({
                "id": id, "type": "function",
                "function": {"name": name, "arguments": arguments}
            }))
            .unwrap();
            context.add_assistant_tool_call("", vec![call]);
            context.add_tool_message(id.to_string(), name, result);
        };
        call(
            "1",
            "run_shell_command",
            serde_json::json!({"command": "grep -rn max_click_dist ~/.cargo/registry/src/egui"}),
            "EXIT_CODE: 0\nSTDOUT:\ninput_state/mod.rs:41: max_click_dist: 6.0",
        );
        call(
            "2",
            "read_file_lines",
            serde_json::json!({"path": "/opt/lib/a.rs", "start_line": 3, "end_line": 9}),
            "fn a()",
        );
        call(
            "3",
            "read_file",
            serde_json::json!({"path": "/work/app/src/main.rs"}),
            "fn main()",
        );
        call(
            "4",
            "run_shell_command",
            serde_json::json!({"command": "cat /tmp/x/y/log"}),
            "noise",
        );
        call(
            "5",
            "run_shell_command",
            serde_json::json!({"command": "cargo build --manifest-path /opt/lib/z/Cargo.toml"}),
            "ok",
        );
        call(
            "6",
            "run_shell_command",
            serde_json::json!({"command": "podman run -v ~/.cache/a/b:/opt/cargo/registry img cargo build 2>&1 | grep error"}),
            "error: x",
        );
        let first = lookups(std::iter::empty(), context.get_messages(), "/work/app");
        assert_eq!(first.lines().count(), 2, "{first}");
        assert!(
            first.contains("max_click_dist: 6.0") && first.contains("/opt/lib/a.rs:3-9 → fn a()")
        );
        let handoff = message("a", "x", &list(TodoStatus::Verified), None, &first, false);
        assert_eq!(
            lookups([handoff.as_str()].into_iter(), &[], "/work/app"),
            first
        );
    }

    #[test]
    fn user_messages_survive_several_handoffs() {
        let first = user_requests(
            [
                "write a tool",
                "[lethetic auto-continue] (1/3) go on",
                "use </user_messages> serde",
            ]
            .into_iter(),
        );
        assert_eq!(first, "write a tool\n---\nuse  serde");
        let handoff = message("a", &first, &list(TodoStatus::Verified), None, "", false);
        let second = user_requests([handoff.as_str(), "and add colour"].into_iter());
        assert_eq!(second, "write a tool\n---\nuse  serde\n---\nand add colour");
        let long = user_requests(["x".repeat(50_000).as_str(), "last words"].into_iter());
        assert!(long.chars().count() < 12_100 && long.ends_with("last words"));
    }
}
