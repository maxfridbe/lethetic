//! Read-only dry run of resuming a real session with the prompt-cache fixes.
//! Ignored by default; point it at a COPY of a session directory:
//!   LETHETIC_DRYRUN_SESSION_DIR=/copy/.lethetic/sessions/session_X \
//!   LETHETIC_DRYRUN_CONTEXT=524288 LETHETIC_DRYRUN_BUDGET_PERCENT=80 \
//!   cargo test --test resume_dryrun -- --ignored --nocapture
//! It never saves the session.
use lethetic::app::SessionState;
use lethetic::context::{ContextManager, RequestFingerprint};

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[test]
#[ignore]
fn resume_dry_run() {
    let Ok(dir) = std::env::var("LETHETIC_DRYRUN_SESSION_DIR") else {
        eprintln!("LETHETIC_DRYRUN_SESSION_DIR not set; skipped");
        return;
    };
    let window = env_usize("LETHETIC_DRYRUN_CONTEXT", 524_288);
    let budget = window / 100 * env_usize("LETHETIC_DRYRUN_BUDGET_PERCENT", 80);
    let target = window / 100 * env_usize("LETHETIC_DRYRUN_TARGET_PERCENT", 55);
    let state = SessionState::load_checked(&dir).expect("load session copy");
    let messages = state.messages.clone();
    let mut context = ContextManager::new(budget, Some(state.system_prompt.clone()));
    context.set_compact_target_tokens(target);
    let before = messages.len();
    let estimate_before = {
        let mut full = ContextManager::new(usize::MAX / 4, Some(state.system_prompt.clone()));
        full.set_messages(messages.clone());
        full.prepare_api_context().estimated_tokens()
    };
    let compacted = context.set_resumed_messages(messages);
    let first = context.prepare_api_context();
    println!(
        "session {dir}\n  stored messages {before}, projected estimate before {estimate_before}\n  \
         budget {budget}, target {target}, compacted on resume: {compacted}\n  \
         after: {} stored messages, first request {} messages, estimate {}",
        context.get_messages().len(),
        first.messages().len(),
        first.estimated_tokens()
    );
    if let Some(note) = context.get_messages().iter().find(|m| {
        m.content
            .starts_with(lethetic::context::COMPACTION_NOTE_PREFIX)
    }) {
        println!("  note: {}", note.content);
    }
    assert!(
        first.estimated_tokens() <= budget,
        "first request fits the budget"
    );
    // The next request extends the first one.
    let first_fp = RequestFingerprint::of(first.messages());
    context.add_message("user", "dry-run: next turn");
    let second = RequestFingerprint::of(context.prepare_api_context().messages());
    let report = second.compare(Some(&first_fp));
    println!("  second request vs first: {report:?}");
    assert!(report.prefix_stable);
}
