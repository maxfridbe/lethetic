//! Executes `--agentmode` controller requests on the actor, through the same
//! app events the TUI and WFE use, so prompts land in the transcript and
//! reach watchers and the browser exactly like typed ones.

use lethetic::agentmode::{self, AgentCommand, AgentCommandKind, Snapshot};
use serde_json::json;

use crate::context::RuntimeContext;
use lethetic::app::AppEventOutcome;
use lethetic::interaction_watch::Pending;

pub(crate) fn snapshot(context: &RuntimeContext<'_>) -> Snapshot {
    let app = &*context.app;
    let pending = app.pending_interaction();
    let (command, rule, question) = match pending {
        Some(Pending::Approval { command, rule, .. }) => (Some(command), Some(rule), None),
        Some(Pending::Question { question, .. }) => (None, None, Some(question)),
        None => (None, None, None),
    };
    Snapshot {
        session_id: app.session_id.clone(),
        // A step handoff is about to start the next prompt.
        fully_idle: app.is_fully_idle() && app.pending_handoff.is_none(),
        awaiting_approval: app.show_approval_prompt && !app.is_asking_user,
        asking: app.is_asking_user,
        pending_tool: app
            .pending_tool_call
            .as_ref()
            .map(|call| call.function.name.clone()),
        question,
        command,
        rule,
        waiting_secs: app.interaction_watch.waiting().map(|wait| wait.as_secs()),
        model: context.config.model.clone(),
    }
}

pub(crate) async fn process_agent_command(cmd: AgentCommand, context: &mut RuntimeContext<'_>) {
    let id = cmd.id.clone();
    let fail = |code: &str, message: &str| {
        agentmode::reply(&id, "error", json!({"code": code, "message": message}));
    };
    match cmd.kind {
        AgentCommandKind::Status => {
            agentmode::observe_state(&snapshot(context));
            agentmode::reply(&id, "status", agentmode::status_body(&snapshot(context)));
        }
        AgentCommandKind::Prompt(text) => {
            if !context.accepts_new_work() {
                fail("shutting_down", "lethetic is shutting down");
            } else if context.app.is_asking_user {
                fail("asking", "a question is pending; send an answer message");
            } else if !context.app.is_fully_idle() {
                fail(
                    "busy",
                    "wait for prompt_done (or send cancel) before a new prompt",
                );
            } else {
                let _ = context
                    .dispatch_app_event(AppEventOutcome::SendPrompt(text))
                    .await;
                if context.app.is_processing {
                    agentmode::reply(
                        &id,
                        "prompt_ack",
                        json!({"session_id": context.app.session_id}),
                    );
                } else {
                    fail("not_started", "prompt could not be started");
                }
            }
        }
        AgentCommandKind::Answer(text) => {
            if !context.app.is_asking_user {
                fail("not_asking", "no question is pending");
            } else {
                let _ = context
                    .dispatch_app_event(AppEventOutcome::SendPrompt(text))
                    .await;
                agentmode::reply(&id, "answer_ack", json!({}));
            }
        }
        AgentCommandKind::Approve(decision) => {
            if !context.app.show_approval_prompt {
                fail("not_pending", "no approval is pending");
            } else {
                let outcome = match decision.as_str() {
                    "deny" | "no" => AppEventOutcome::ToolApproved(false, false),
                    "always" => AppEventOutcome::ToolApproved(true, true),
                    _ => AppEventOutcome::ToolApproved(true, false),
                };
                let _ = context.dispatch_app_event(outcome).await;
                agentmode::reply(&id, "approve_ack", json!({"decision": decision}));
            }
        }
        AgentCommandKind::Cancel => {
            let _ = context.dispatch_app_event(AppEventOutcome::Stop).await;
            agentmode::reply(&id, "cancel_ack", json!({}));
        }
    }
}
