//! Announces that lethetic waits for a person: a tool approval or a question.
//!
//! An unattended run once waited 54 minutes for an approval nobody knew about.
//! So the wait is announced with everything needed to decide (the full
//! command, the rule that asked for approval) to the agentmode controller and
//! the watchers, and announced again until it is answered.

use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pending {
    Approval {
        call_id: String,
        tool: String,
        /// The whole command, or the arguments of another tool.
        command: String,
        /// Why this call is not approved automatically.
        rule: String,
    },
    Question {
        call_id: String,
        question: String,
    },
}

impl Pending {
    fn call_id(&self) -> &str {
        match self {
            Self::Approval { call_id, .. } | Self::Question { call_id, .. } => call_id,
        }
    }

    fn body(&self, waiting: Duration) -> Value {
        match self {
            Self::Approval {
                tool,
                command,
                rule,
                ..
            } => json!({"tool": tool, "command": command, "rule": rule,
                        "waiting_secs": waiting.as_secs()}),
            Self::Question { question, .. } => {
                json!({"question": question, "waiting_secs": waiting.as_secs()})
            }
        }
    }
}

#[derive(Debug)]
struct Wait {
    call_id: String,
    is_question: bool,
    since: Instant,
    announced: Instant,
}

#[derive(Debug, Default)]
pub struct InteractionWatch {
    wait: Option<Wait>,
}

impl InteractionWatch {
    /// Call regularly with what is pending now; returns an event to send.
    pub fn observe(
        &mut self,
        pending: Option<&Pending>,
        now: Instant,
        reminder: Option<Duration>,
    ) -> Option<(&'static str, Value)> {
        let Some(pending) = pending else {
            self.wait = None;
            return None;
        };
        let is_question = matches!(pending, Pending::Question { .. });
        match &mut self.wait {
            Some(wait) if wait.call_id == pending.call_id() && wait.is_question == is_question => {
                if reminder.is_none_or(|every| now.duration_since(wait.announced) < every) {
                    return None;
                }
                wait.announced = now;
                let event = if is_question {
                    "question_reminder"
                } else {
                    "approval_reminder"
                };
                Some((event, pending.body(now.duration_since(wait.since))))
            }
            _ => {
                self.wait = Some(Wait {
                    call_id: pending.call_id().to_string(),
                    is_question,
                    since: now,
                    announced: now,
                });
                let event = if is_question {
                    "question"
                } else {
                    "approval_needed"
                };
                Some((event, pending.body(Duration::ZERO)))
            }
        }
    }

    /// How long the current wait has lasted.
    pub fn waiting(&self) -> Option<Duration> {
        self.wait.as_ref().map(|wait| wait.since.elapsed())
    }
}

/// Sends an event to the agentmode controller and the watchers.
pub fn announce(event: &'static str, body: Value) {
    crate::watchers::emit_event(event, body.clone());
    #[cfg(unix)]
    crate::agentmode::event(event, body);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approval(call_id: &str) -> Pending {
        Pending::Approval {
            call_id: call_id.to_string(),
            tool: "run_shell_command".to_string(),
            command: "cat ~/.config/x".to_string(),
            rule: "matches auto_approve_deny pattern '\\.config'".to_string(),
        }
    }

    #[test]
    fn a_wait_is_announced_once_and_then_repeated() {
        let mut watch = InteractionWatch::default();
        let start = Instant::now();
        let every = Some(Duration::from_secs(300));
        let at = |secs| start + Duration::from_secs(secs);
        let pending = approval("a");
        let (event, body) = watch.observe(Some(&pending), start, every).unwrap();
        assert_eq!(event, "approval_needed");
        assert_eq!(body["command"], "cat ~/.config/x");
        assert!(body["rule"].as_str().unwrap().contains("config"));
        assert!(watch.observe(Some(&pending), at(299), every).is_none());
        let (event, body) = watch.observe(Some(&pending), at(300), every).unwrap();
        assert_eq!(
            (event, body["waiting_secs"].as_u64()),
            ("approval_reminder", Some(300))
        );
        assert!(watch.observe(Some(&pending), at(301), every).is_none());
        let (_, body) = watch.observe(Some(&pending), at(650), every).unwrap();
        assert_eq!(body["waiting_secs"], 650);
        // The next approval is a new wait, even without a gap in between.
        let (event, body) = watch.observe(Some(&approval("b")), at(651), every).unwrap();
        assert_eq!(
            (event, body["waiting_secs"].as_u64()),
            ("approval_needed", Some(0))
        );
        assert!(watch.observe(None, at(652), every).is_none());
        assert!(watch.waiting().is_none());
    }

    #[test]
    fn reminders_can_be_switched_off() {
        let mut watch = InteractionWatch::default();
        let start = Instant::now();
        let question = Pending::Question {
            call_id: "q".to_string(),
            question: "which?".to_string(),
        };
        assert_eq!(
            watch.observe(Some(&question), start, None).unwrap().0,
            "question"
        );
        assert!(
            watch
                .observe(Some(&question), start + Duration::from_secs(90_000), None)
                .is_none()
        );
    }
}
