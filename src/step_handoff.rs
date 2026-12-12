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

/// The first message of the new session.
pub fn message(
    finished: &str,
    requests: &str,
    todos: &TodoSnapshot,
    changes: Option<&str>,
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
        text.push_str(&format!("\nFiles changed in step '{finished}':\n{changes}\n"));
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
        let text = message("a", "write a tool", &list(TodoStatus::Verified), Some("src/p.rs | 4"), true);
        for part in [
            "write a tool",
            "a [verified] parse it",
            "cargo test parse",
            "uses serde\n  not nom",
            "src/p.rs",
            "Next step: b — print it",
            "cargo test print",
        ] {
            assert!(text.contains(part), "{part} missing in {text}");
        }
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
        let handoff = message("a", &first, &list(TodoStatus::Verified), None, false);
        let second = user_requests([handoff.as_str(), "and add colour"].into_iter());
        assert_eq!(second, "write a tool\n---\nuse  serde\n---\nand add colour");
        let long = user_requests(["x".repeat(50_000).as_str(), "last words"].into_iter());
        assert!(long.chars().count() < 12_100 && long.ends_with("last words"));
    }
}
