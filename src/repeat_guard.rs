//! Refuses tool calls that can only repeat what the model already knows.
//!
//! Local models get stuck calling the same tool with the same arguments and
//! reading the same answer. A call is refused when its last
//! [`SAME_RESULT_LIMIT`] results were identical and nothing has happened since
//! that could change the answer. Polling keeps working: a result that differs
//! starts the count again, and commands that wait are never refused.

use serde_json::Value;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

/// Identical results in a row after which the same call is refused.
pub const SAME_RESULT_LIMIT: usize = 3;
/// Refusals in a row (no other tool ran in between) after which the turn is
/// stopped.
pub const REFUSAL_LIMIT: usize = 3;
/// The world outside the project may have changed after this long.
const STALE_AFTER: Duration = Duration::from_secs(120);
const EXCERPT_CHARS: usize = 1500;

#[derive(Debug)]
struct Entry {
    result_hash: u64,
    same_results: usize,
    /// Value of `changes` right after the last run.
    changes: u64,
    finished: Instant,
    excerpt: String,
}

#[derive(Debug, Default)]
pub struct RepeatGuard {
    entries: HashMap<String, Entry>,
    /// Counts events that may change the result of other calls.
    changes: u64,
    refusals: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// Told to the model in place of a result.
    pub message: String,
    /// The model keeps trying: end the turn.
    pub stop: bool,
}

/// The call without the arguments that only label it.
pub fn fingerprint(tool: &str, arguments: &Value) -> String {
    let mut arguments = arguments.clone();
    if let Some(object) = arguments.as_object_mut() {
        for label in ["description", "tool_call_id", "todo_id"] {
            if tool == "review_step" && label == "todo_id" {
                continue;
            }
            object.remove(label);
        }
    }
    format!("{tool}:{arguments}")
}

/// Tools (besides the editing ones) that can change files, processes or the plan.
fn may_change_something(tool: &str) -> bool {
    matches!(
        tool,
        "run_shell_command" | "background_task" | "python" | "dotnet" | "task" | "todowrite"
    )
}

fn edits_files(tool: &str) -> bool {
    matches!(tool, "write_file" | "replace_text" | "edit" | "apply_patch")
}

/// Calls whose purpose is to wait for something.
fn is_polling(tool: &str, arguments: &Value) -> bool {
    tool == "background_task"
        || (tool == "run_shell_command"
            && arguments["command"].as_str().is_some_and(|command| {
                command
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|word| matches!(word, "sleep" | "wait" | "watch"))
            }))
}

/// Run times differ between otherwise identical results ("finished in 0.31s").
fn result_hash(result: &str) -> u64 {
    static TIMES: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\b\d+(\.\d+)?\s?(ms|s|secs?|seconds)\b").expect("valid regex")
    });
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    TIMES.replace_all(result, "T").hash(&mut hasher);
    hasher.finish()
}

impl RepeatGuard {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Records a finished call; returns how many results in a row (with this
    /// one) were identical.
    pub fn record(
        &mut self,
        tool: &str,
        arguments: &Value,
        result: &str,
        is_error: bool,
    ) -> usize {
        self.refusals = 0;
        let hash = result_hash(result);
        let key = fingerprint(tool, arguments);
        let previous = self
            .entries
            .get(&key)
            .filter(|entry| entry.result_hash == hash)
            .map_or(0, |entry| entry.same_results);
        let changed = if edits_files(tool) {
            !is_error
        } else {
            may_change_something(tool) && previous == 0
        };
        if changed {
            self.changes += 1;
        }
        self.entries.insert(
            key,
            Entry {
                result_hash: hash,
                same_results: previous + 1,
                changes: self.changes,
                finished: Instant::now(),
                excerpt: result.chars().take(EXCERPT_CHARS).collect(),
            },
        );
        previous + 1
    }

    /// Asked before a call runs.
    pub fn refuse(&mut self, tool: &str, arguments: &Value) -> Option<Refusal> {
        let entry = self.entries.get(&fingerprint(tool, arguments))?;
        if entry.same_results < SAME_RESULT_LIMIT
            || entry.changes != self.changes
            || entry.finished.elapsed() >= STALE_AFTER
            || is_polling(tool, arguments)
        {
            return None;
        }
        self.refusals += 1;
        Some(Refusal {
            message: format!(
                "ERROR: NOT RUN. This exact `{tool}` call returned the same result {} times in a row and nothing has changed since. Running it again cannot tell you anything new. Use the result below, change something first, or try a different approach. To wait for something, use a command with `sleep`.\n\nThe result was:\n{}",
                entry.same_results, entry.excerpt
            ),
            stop: self.refusals >= REFUSAL_LIMIT,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shell(command: &str, id: usize) -> Value {
        json!({"command": command, "description": format!("try {id}"), "tool_call_id": format!("c{id}")})
    }

    /// Runs `command` unless refused.
    fn run(guard: &mut RepeatGuard, command: &str, result: &str) -> Option<Refusal> {
        let refusal = guard.refuse("run_shell_command", &shell(command, 0));
        if refusal.is_none() {
            guard.record("run_shell_command", &shell(command, 1), result, false);
        }
        refusal
    }

    #[test]
    fn the_fourth_identical_call_is_refused_and_the_third_refusal_stops() {
        let mut guard = RepeatGuard::default();
        for time in ["0.31s", "0.42s", "12.1s"] {
            assert!(run(&mut guard, "make", &format!("error A, took {time}")).is_none());
        }
        let first = run(&mut guard, "make", "").unwrap();
        assert!(first.message.contains("NOT RUN") && first.message.contains("error A"));
        assert!(!first.stop);
        assert!(!run(&mut guard, "make", "").unwrap().stop);
        assert!(run(&mut guard, "make", "").unwrap().stop);
    }

    #[test]
    fn alternating_between_two_dead_ends_is_also_refused() {
        let mut guard = RepeatGuard::default();
        for _ in 0..3 {
            assert!(run(&mut guard, "make", "error").is_none());
            assert!(run(&mut guard, "ls", "a b").is_none());
        }
        assert!(run(&mut guard, "make", "error").is_some());
        assert!(run(&mut guard, "ls", "a b").is_some());
    }

    #[test]
    fn an_edit_or_a_new_command_allows_the_call_again() {
        let mut guard = RepeatGuard::default();
        let edit = json!({"path": "a", "old_string": "x", "new_string": "y"});
        for _ in 0..3 {
            run(&mut guard, "make", "error");
        }
        // A failed edit changes nothing.
        guard.record("edit", &edit, "not found", true);
        assert!(guard.refuse("read_file", &json!({"path": "a"})).is_none());
        assert!(run(&mut guard, "make", "error").is_some());
        guard.record("edit", &edit, "Successfully replaced", false);
        assert!(run(&mut guard, "make", "error").is_none());
        assert!(run(&mut guard, "make", "error").is_some());
        run(&mut guard, "./start-server &", "started");
        assert!(run(&mut guard, "make", "error").is_none());
    }

    #[test]
    fn polling_is_not_refused() {
        let mut guard = RepeatGuard::default();
        for progress in 0..8 {
            assert!(run(&mut guard, "cat log", &format!("{progress}%")).is_none());
            assert!(run(&mut guard, "sleep 5; cat state", "pending").is_none());
        }
        let status = json!({"action": "status", "id": "1"});
        for _ in 0..8 {
            assert!(guard.refuse("background_task", &status).is_none());
            guard.record("background_task", &status, "running", false);
        }
    }

    #[test]
    fn old_results_do_not_count() {
        let mut guard = RepeatGuard::default();
        for _ in 0..3 {
            run(&mut guard, "curl localhost", "refused");
        }
        for entry in guard.entries.values_mut() {
            entry.finished = Instant::now().checked_sub(STALE_AFTER).unwrap();
        }
        assert!(run(&mut guard, "curl localhost", "refused").is_none());
    }
}
