//! Starts the next step in a new session (see [`lethetic::step_handoff`]).

use crate::context::RuntimeContext;
use lethetic::app::AppEventOutcome;
use lethetic::step_handoff;
use serde_json::json;

/// The step that was just verified, when the next one belongs in a new
/// session: the setting is on, work is left, and no background task would
/// lose the conversation it reports to.
pub(crate) fn due(context: &mut RuntimeContext<'_>) -> Option<String> {
    let step = context.app.verified_step.take()?;
    (context.config.fresh_session_per_step()
        && !context.lifecycle.is_shutting_down()
        && lethetic::auto_continue::has_open_todos(&context.app.todos)
        && lethetic::background::running_count() == 0)
        .then_some(step)
}

/// Opens the new session and sends the handoff. When the session cannot be
/// created the work goes on in the current one, so a run never stalls here.
pub(crate) async fn start(context: &mut RuntimeContext<'_>, step: &str) {
    let app = &mut *context.app;
    let base = app
        .todos
        .todos
        .iter()
        .find(|item| item.id.as_deref() == Some(step))
        .and_then(|item| item.base.clone());
    let changes = match base.filter(|base| !base.is_empty()) {
        Some(base) => lethetic::step_verify::change_summary(&app.current_dir, &base).await,
        None => None,
    };
    let handoff = step_handoff::message(
        step,
        &app.user_requests(),
        &app.todos,
        changes.as_deref(),
        &app.outside_lookups(),
        lethetic::system_prompt::contract_section(&app.system_prompt).is_some(),
    );
    let previous = app.session_id.clone();
    // "Always allow" was given for this work, which goes on.
    let approval = (
        app.shell_approval_mode,
        app.approval_policy_fingerprint.clone(),
    );
    let cancellation = context.shutdown_cancellation.child_token();
    match crate::session_transition::start_committed_session_transition(
        context.app,
        context.config,
        cancellation,
    )
    .await
    {
        Ok(created) => {
            (
                context.app.shell_approval_mode,
                context.app.approval_policy_fingerprint,
            ) = approval;
            lethetic::interaction_watch::announce(
                "step_session",
                json!({"step": step, "session_id": created.session_id, "previous_session_id": previous}),
            );
        }
        Err(error) => {
            if context.lifecycle.is_shutting_down() {
                return;
            }
            context.app.log_debug(&format!(
                "STEP_SESSION: staying in the current session: {error}"
            ));
        }
    }
    let _ = context
        .dispatch_app_event(AppEventOutcome::SendPrompt(handoff))
        .await;
    context.app.should_redraw = true;
}
