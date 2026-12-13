//! Auto-continue after an "unfinished stop".
//!
//! Some local models (seen with qwen4-35b every 5-10 steps) end a turn with
//! finish_reason "stop" and no tool call while clearly mid-task: the visible
//! text is empty or only announces the next action ("Now rebuild the bundle
//! and re-run the test:"). The session then goes idle until a human types
//! "continue". When such a stop is detected and todos are still open, lethetic
//! appends one short user message ([`MESSAGE_PREFIX`]) and asks again, up to
//! `auto_continue_max` times in a row. History is only appended to.

use serde_json::json;

/// Every automatic continuation message starts with this, so transcripts,
/// the session database and the WFE show it is not from the user.
pub const MESSAGE_PREFIX: &str = "[lethetic auto-continue]";
/// Consecutive automatic continuations before giving up.
pub const DEFAULT_MAX: u32 = 3;
/// Longer texts are announcements only when they end with ':' or an ellipsis.
pub const SHORT_TEXT_CHARS: usize = 400;

const ANNOUNCE_STARTS: &[&str] = &[
    "now i'll",
    "now i will",
    "now let's",
    "now let me",
    "now rebuild",
    "now run",
    "now wire",
    "now wiring",
    "let me",
    "let's",
    "next,",
    "next i'll",
    "next i will",
    "next step",
    "continuing",
    "i'll now",
    "i will now",
    "i'll continue",
    "running",
    "rebuilding",
    "proceeding",
];

/// The text the user sees: reasoning (`<think>…</think>`) removed, trimmed.
pub fn visible_text(raw: &str) -> String {
    crate::watchers::without_thinking(raw).trim().to_string()
}

/// True when the todo list still has a pending or in-progress item.
pub fn has_open_todos(snapshot: &crate::todo_store::TodoSnapshot) -> bool {
    snapshot.todos.iter().any(|todo| {
        matches!(
            todo.status,
            crate::todo_store::TodoStatus::Pending | crate::todo_store::TodoStatus::InProgress
        )
    })
}

/// What ended the turn, as far as the classifier needs to know.
#[derive(Debug, Clone, Copy)]
pub struct StopFacts<'a> {
    /// The assistant reply as streamed (may contain thinking).
    pub raw_text: &'a str,
    /// Names of the tools the turn called (none for a candidate).
    pub tool_names: &'a [&'a str],
    /// A pending or in-progress todo exists.
    pub open_todos: bool,
    /// The user or controller cancelled this turn.
    pub cancelled: bool,
}

/// Is this a stop in the middle of the work, which should be continued?
pub fn is_unfinished_stop(facts: &StopFacts<'_>) -> bool {
    if facts.cancelled || !facts.tool_names.is_empty() || !facts.open_todos {
        return false;
    }
    text_is_unfinished(&visible_text(facts.raw_text))
}

/// The text part of the decision: empty, or an announcement of the next
/// action; never a question to the user or a final report.
pub fn text_is_unfinished(visible: &str) -> bool {
    let text = visible
        .trim()
        .trim_end_matches(|c: char| c == '*' || c == '_' || c == '`' || c.is_whitespace());
    if text.is_empty() {
        return true;
    }
    if text.ends_with('?') || is_completion_report(text) {
        return false;
    }
    if text.ends_with(':') || text.ends_with('…') || text.ends_with("...") {
        return true;
    }
    text.chars().count() <= SHORT_TEXT_CHARS && has_announce_sentence(text)
}

/// The default prompt's final answer: "Changed: … Verified: …".
fn is_completion_report(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line
            .trim()
            .trim_start_matches(|c: char| {
                matches!(c, '-' | '*' | '#' | '_' | '>') || c.is_whitespace()
            })
            .to_ascii_lowercase();
        line.starts_with("changed:")
            || line.starts_with("verified:")
            || line.starts_with("not verified")
    }) || text.contains("Changed:")
        || text.contains("Verified:")
}

/// Some sentence (of a short text) starts with an announcement phrase.
fn has_announce_sentence(text: &str) -> bool {
    let lower = text.to_lowercase();
    let mut start = true;
    let mut chars = lower.char_indices().peekable();
    while let Some((index, c)) = chars.next() {
        if start && !c.is_whitespace() && !matches!(c, '*' | '_' | '-' | '>' | '#') {
            let rest = &lower[index..];
            if rest.starts_with("let me know") {
                return false;
            }
            if ANNOUNCE_STARTS
                .iter()
                .any(|phrase| rest.starts_with(phrase))
            {
                return true;
            }
            start = false;
        }
        if matches!(c, '.' | '!' | '\n' | ':' | ';') {
            // A sentence boundary, unless it is a dot inside a word/file name.
            let next_is_space = chars.peek().is_none_or(|(_, n)| n.is_whitespace());
            if c == '\n' || next_is_space {
                start = true;
            }
        }
    }
    false
}

/// The synthetic user message for continuation `count` of `max`.
pub fn message(count: u32, max: u32) -> String {
    format!(
        "{MESSAGE_PREFIX} ({count}/{max}) You stopped without calling a tool. Continue with the next step now by calling the appropriate tool. If you are finished, give the final answer in the required format."
    )
}

/// The synthetic user message after the loop detector cut a reply off.
pub fn loop_cut_message(count: u32, max: u32) -> String {
    format!(
        "{MESSAGE_PREFIX} ({count}/{max}) Your last reply was cut off because it was repeating itself. Do not go over the plan again. Continue with the single next step now by calling the appropriate tool."
    )
}

pub fn is_loop_cut_message(message: &str) -> bool {
    message.starts_with(MESSAGE_PREFIX)
        && message.contains("cut off because it was repeating itself")
}

/// What to do after a turn without tool calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Not an unfinished stop: end normally.
    Stop,
    /// Send continuation number `count`.
    Continue { count: u32 },
    /// It was an unfinished stop, but `count` continuations in a row did not
    /// help: end normally and say so.
    GaveUp { count: u32 },
}

/// Consecutive automatic continuations in the current prompt.
#[derive(Debug, Default, Clone)]
pub struct Counter {
    consecutive: u32,
}

impl Counter {
    pub fn count(&self) -> u32 {
        self.consecutive
    }

    /// A turn with tool calls, or a new user prompt: start over.
    pub fn reset(&mut self) {
        self.consecutive = 0;
    }

    pub fn decide(&mut self, unfinished: bool, max: u32) -> Decision {
        if !unfinished {
            self.consecutive = 0;
            return Decision::Stop;
        }
        if self.consecutive >= max {
            let count = self.consecutive;
            self.consecutive = 0;
            return Decision::GaveUp { count };
        }
        self.consecutive += 1;
        Decision::Continue {
            count: self.consecutive,
        }
    }
}

/// Tell the agentmode controller and the watchers. `reason` is
/// `unfinished_stop` (empty or announce-only reply) or `intent_text` (the
/// older plain-text-action re-prompt, which shares the counter).
pub fn emit(decision: Decision, max: u32, reason: &str, visible: &str) {
    let text: String = visible.chars().take(300).collect();
    let (kind, count) = match decision {
        Decision::Stop => return,
        Decision::Continue { count } => ("auto_continue", count),
        Decision::GaveUp { count } => ("auto_continue_gave_up", count),
    };
    let body = json!({"count": count, "max": max, "reason": reason, "text": text});
    crate::watchers::emit_event(kind, body.clone());
    #[cfg(unix)]
    crate::agentmode::event(kind, body);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::todo_store::{TodoItem, TodoPriority, TodoSnapshot, TodoStatus};

    fn facts<'a>(text: &'a str, open_todos: bool) -> StopFacts<'a> {
        StopFacts {
            raw_text: text,
            tool_names: &[],
            open_todos,
            cancelled: false,
        }
    }

    const OBSERVED: &[&str] = &[
        "Continuing web-photos (step 4d). Now wiring the wasm decode path…, then the exported wasm functions and the `index.html`…",
        "Let me check a few things before editing:",
        "Wasm check passes. Now rebuild the bundle, recopy testpics, and re-run the browser test:",
    ];

    #[test]
    fn observed_announcements_and_empty_text_are_unfinished() {
        for text in OBSERVED {
            assert!(is_unfinished_stop(&facts(text, true)), "{text}");
        }
        assert!(is_unfinished_stop(&facts("", true)));
        assert!(is_unfinished_stop(&facts(
            "<think>plan the edit</think>\n\n",
            true
        )));
        assert!(is_unfinished_stop(&facts(
            "<think>ok</think>Continuing step 4e (in progress). Now wiring the slide_secs hook parsing into web_main.rs",
            true
        )));
        assert!(is_unfinished_stop(&facts(
            "Running the browser test now.",
            true
        )));
        assert!(is_unfinished_stop(&facts(
            "Tests pass. Next, update the docs",
            true
        )));
    }

    #[test]
    fn a_final_report_is_not_unfinished() {
        let report = "Done.\n\nChanged: src/web_main.rs (slide_secs hook).\nVerified: cargo test, 42 passed.\nNot verified or left undone: nothing.";
        assert!(!is_unfinished_stop(&facts(report, true)));
        assert!(!is_unfinished_stop(&facts(
            "Let me summarize. **Changed:** a.rs. **Verified:** tests pass:",
            true
        )));
    }

    #[test]
    fn a_question_to_the_user_is_not_unfinished() {
        assert!(!is_unfinished_stop(&facts(
            "Let me know: should I also update the README?",
            true
        )));
        assert!(!is_unfinished_stop(&facts(
            "Which port should the server use?",
            true
        )));
    }

    #[test]
    fn without_open_todos_nothing_continues() {
        for text in OBSERVED {
            assert!(!is_unfinished_stop(&facts(text, false)), "{text}");
        }
        assert!(!is_unfinished_stop(&facts("", false)));
        let done = TodoSnapshot {
            revision: 3,
            todos: vec![TodoItem {
                id: Some("a".into()),
                content: "build".into(),
                status: TodoStatus::Completed,
                priority: TodoPriority::High,
                check: None,
                notes: None,
                base: None,
                evidence: None,
                visual: false,
                screenshots: Vec::new(),
                no_screenshots: None,
                failed_reviews: 0,
            }],
        };
        assert!(!has_open_todos(&done));
        let mut open = done.clone();
        open.todos[0].status = TodoStatus::InProgress;
        assert!(has_open_todos(&open));
    }

    #[test]
    fn tool_calls_or_cancellation_never_continue() {
        let names = ["ask_the_user"];
        let mut f = facts("Let me check:", true);
        f.tool_names = &names;
        assert!(!is_unfinished_stop(&f));
        let mut f = facts("Let me check:", true);
        f.cancelled = true;
        assert!(!is_unfinished_stop(&f));
    }

    #[test]
    fn ordinary_answers_are_not_unfinished() {
        assert!(!text_is_unfinished(
            "The build is green and the slideshow advances every 5 s."
        ));
        let long = format!("{} Let me know if you want more.", "x ".repeat(300));
        assert!(!text_is_unfinished(&long));
        assert!(!text_is_unfinished(
            "All steps are done. Let me know if you want more."
        ));
        // A dotted file name is not a sentence boundary.
        assert!(!text_is_unfinished("Updated web.running config."));
    }

    #[test]
    fn counter_continues_up_to_max_then_gives_up_and_resets() {
        let mut counter = Counter::default();
        assert_eq!(counter.decide(true, 3), Decision::Continue { count: 1 });
        assert_eq!(counter.decide(true, 3), Decision::Continue { count: 2 });
        counter.reset(); // a turn with tool calls
        assert_eq!(counter.decide(true, 3), Decision::Continue { count: 1 });
        assert_eq!(counter.decide(true, 3), Decision::Continue { count: 2 });
        assert_eq!(counter.decide(true, 3), Decision::Continue { count: 3 });
        assert_eq!(counter.decide(true, 3), Decision::GaveUp { count: 3 });
        assert_eq!(counter.count(), 0);
        assert_eq!(counter.decide(false, 3), Decision::Stop);
        assert_eq!(counter.decide(true, 0), Decision::GaveUp { count: 0 });
    }

    #[test]
    fn message_is_marked_automatic() {
        assert!(message(1, 3).starts_with(MESSAGE_PREFIX));
        assert!(message(2, 3).contains("(2/3)"));
    }
}
