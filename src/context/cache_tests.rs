//! Prompt-cache stability: what was sent once must be sent again byte for
//! byte, except at a deliberate compaction.
use super::*;
use crate::engine::transport_types::Message as ApiMessage;
use std::cell::RefCell;
use std::collections::HashMap;

fn call(id: &str) -> ToolCall {
    ToolCall {
        id: id.to_string(),
        provider_id: None,
        function: FunctionCall {
            name: "run_shell_command".to_string(),
            arguments: serde_json::json!({"command": format!("echo {id}")}),
        },
    }
}

fn long_output(seed: usize) -> String {
    (0..120)
        .map(|line| format!("output {seed} line {line}\n"))
        .collect()
}

fn render(messages: &[ApiMessage]) -> Vec<String> {
    messages
        .iter()
        .map(|message| format!("{message:?}"))
        .collect()
}

fn is_working_context(message: &ApiMessage) -> bool {
    message
        .content
        .text()
        .starts_with(api::WORKING_CONTEXT_HEADER)
}

fn tool_step(context: &mut ContextManager, id: &str, seed: usize) {
    context.upsert_assistant_tool_call_with_provider("", vec![call(id)], None);
    context.add_tool_message_with_status(
        id.to_string(),
        "run_shell_command",
        &long_output(seed),
        false,
    );
}

/// Every message of `before` except its trailing working context reappears,
/// byte-identical and in place, at the start of `after`.
fn assert_extends(before: &[ApiMessage], after: &[ApiMessage]) {
    let history = match before.last() {
        Some(last) if is_working_context(last) => &before[..before.len() - 1],
        _ => before,
    };
    assert!(after.len() > history.len(), "the next request only grows");
    assert_eq!(render(history), render(&after[..history.len()]));
}

#[test]
fn requests_extend_each_other_while_todos_files_and_background_change() {
    let disk = RefCell::new(HashMap::from([(
        "src/a.rs".to_string(),
        "fn a() {}".to_string(),
    )]));
    let read = |path: &str, _limit: usize| match disk.borrow().get(path) {
        Some(content) => FileRead::Complete(content.clone()),
        None => FileRead::Unavailable,
    };
    let mut context = ContextManager::new(400_000, Some("You are a coding agent.".to_string()));
    context.add_message("user", "fix the build");
    context.update_latest_file("src/a.rs".to_string(), "fn a() {}".to_string());
    context.set_todo_summary(Some("<todos>\n1. [ ] fix build\n</todos>".to_string()));
    let mut previous = context
        .prepare_api_context_with_files(&read)
        .into_messages();
    assert!(is_working_context(previous.last().unwrap()));
    // The user's own message is sent as typed, not with blocks prepended.
    assert_eq!(previous[1].content.text(), "fix the build");

    for step in 0..12 {
        tool_step(&mut context, &format!("call_{step}"), step);
        // Everything dynamic changes between requests.
        disk.borrow_mut()
            .insert("src/a.rs".to_string(), format!("fn a() {{ {step} }}"));
        context.set_todo_summary(Some(format!("<todos>\n1. [{step}] fix build\n</todos>")));
        context.set_background_summary(
            (step % 2 == 0)
                .then(|| format!("<background_tasks>\ntask {step} running\n</background_tasks>")),
        );
        if step == 6 {
            context.add_message("user", "also run the tests");
        }
        let next = context
            .prepare_api_context_with_files(&read)
            .into_messages();
        assert_extends(&previous, &next);
        let tail = next.last().unwrap().content.text();
        assert!(
            tail.contains(&format!("fn a() {{ {step} }}")),
            "the tail has the file as it is on disk now"
        );
        assert!(tail.contains(&format!("1. [{step}] fix build")));
        previous = next;
    }
    // More than six tool results, none rewritten: they are only shortened at a compaction.
    assert!(previous.iter().all(|m| {
        !m.content
            .text()
            .contains("omitted from this older tool output")
    }));
}

#[test]
fn a_changed_working_directory_does_not_rewrite_the_system_message() {
    let mut context = ContextManager::new(100_000, Some("prompt".to_string()));
    context.set_cwd("/work".to_string());
    context.add_message("user", "go");
    tool_step(&mut context, "a", 0);
    let before = context.prepare_api_context().into_messages();
    context.set_cwd("/work/sub".to_string());
    tool_step(&mut context, "b", 1);
    let after = context.prepare_api_context().into_messages();
    assert_extends(&before, &after);
    assert!(
        after[0]
            .content
            .text()
            .contains("Current working directory: /work")
    );
    assert!(!after[0].content.text().contains("/work/sub"));
    let note = after
        .iter()
        .position(|m| {
            m.content.text()
                == format!(
                    "{}Current working directory: /work/sub",
                    api::SYSTEM_NOTE_PREFIX
                )
        })
        .expect("the change is sent in place");
    // After the batch's result, before the next call.
    assert_eq!(
        after[note - 1].role,
        crate::engine::transport_types::Role::Tool
    );
}

fn assert_pairs_intact(messages: &[ApiMessage]) {
    use crate::engine::transport_types::Role;
    let mut open: Vec<String> = Vec::new();
    for message in messages {
        match message.role {
            Role::Assistant => {
                assert!(
                    open.is_empty(),
                    "every call is answered before the next turn"
                );
                open = message
                    .tool_calls
                    .iter()
                    .map(|call| call.id.clone())
                    .collect();
            }
            Role::Tool => {
                let id = message.tool_call_id.clone().unwrap();
                let at = open
                    .iter()
                    .position(|open| *open == id)
                    .expect("a result follows its call");
                open.remove(at);
            }
            _ => assert!(
                open.is_empty(),
                "nothing comes between a call and its result"
            ),
        }
    }
}

#[test]
fn compaction_fires_once_then_history_stays_stable() {
    let mut context = ContextManager::new(30_000, Some("prompt".to_string()));
    context.set_compact_target_tokens(12_000);
    let compactions = |context: &ContextManager| {
        context
            .get_messages()
            .iter()
            .find(|m| m.content.starts_with(COMPACTION_NOTE_PREFIX))
            .map(|m| compaction_note_count(&m.content))
    };
    let mut step = 0;
    let mut turn = 0;
    // Grow until the first compaction.
    while compactions(&context).is_none() {
        if step % 5 == 0 {
            context.add_message("user", &format!("turn {turn}"));
            turn += 1;
        }
        tool_step(&mut context, &format!("c{step}"), step);
        step += 1;
        assert!(step < 500, "history over budget must compact");
    }
    let dropped = compactions(&context).unwrap();
    assert!(context.history_tokens() <= context.compact_target_tokens());
    assert_pairs_intact(context.prepare_api_context().messages());
    let first = context
        .get_messages()
        .iter()
        .find(|m| m.role != "system")
        .unwrap();
    assert_eq!(first.role, "user", "whole turns are dropped");
    // Old results were shortened once, in the stored transcript; the newest are whole.
    let tools: Vec<&Message> = context
        .get_messages()
        .iter()
        .filter(|m| m.role == "tool")
        .collect();
    assert!(tools.len() > api::FULL_TOOL_RESULTS);
    assert!(
        tools[0]
            .content
            .contains("omitted from this older tool output")
    );
    assert!(
        tools
            .iter()
            .rev()
            .take(api::FULL_TOOL_RESULTS)
            .all(|m| !m.content.contains("omitted"))
    );

    // Then: append without any rewriting until the budget is reached again.
    let mut previous = context.prepare_api_context().into_messages();
    let mut stable_turns = 0;
    loop {
        if step % 5 == 0 {
            context.add_message("user", &format!("turn {turn}"));
            turn += 1;
        }
        tool_step(&mut context, &format!("c{step}"), step);
        step += 1;
        let next = context.prepare_api_context().into_messages();
        if compactions(&context) != Some(dropped) {
            break;
        }
        assert_extends(&previous, &next);
        previous = next;
        stable_turns += 1;
    }
    // The gap between budget and target (18k tokens) holds many ~1k-token steps.
    assert!(
        stable_turns >= 10,
        "only {stable_turns} steps between compactions"
    );
    assert!(
        compactions(&context).unwrap() > dropped,
        "the note counts all compactions"
    );
    assert_eq!(
        context
            .get_messages()
            .iter()
            .filter(|m| m.content.starts_with(COMPACTION_NOTE_PREFIX))
            .count(),
        1
    );
    assert_pairs_intact(context.prepare_api_context().messages());
}

#[test]
fn compaction_never_separates_a_call_from_its_result() {
    // One long turn with several parallel results per call and no user cut
    // point other than the active turn.
    let mut context = ContextManager::new(20_000, None);
    context.set_compact_target_tokens(8_000);
    context.add_message("user", "old turn");
    for step in 0..6 {
        context.upsert_assistant_tool_call_with_provider(
            "",
            vec![call(&format!("p{step}a")), call(&format!("p{step}b"))],
            None,
        );
        for suffix in ["a", "b"] {
            context.add_tool_message_with_status(
                format!("p{step}{suffix}"),
                "run_shell_command",
                &long_output(step),
                false,
            );
        }
    }
    context.add_message("user", "active turn");
    for step in 0..40 {
        tool_step(&mut context, &format!("q{step}"), step);
        assert_pairs_intact(context.prepare_api_context().messages());
    }
}

#[test]
fn headless_history_without_user_messages_keeps_the_last_call() {
    let mut context = ContextManager::new(6_000, None);
    context.set_compact_target_tokens(3_000);
    for step in 0..30 {
        tool_step(&mut context, &format!("h{step}"), step);
        assert_pairs_intact(context.prepare_api_context().messages());
        assert_eq!(context.get_messages().last().unwrap().role, "tool");
    }
}

#[test]
fn resuming_a_large_session_compacts_it_once() {
    let mut source = ContextManager::new(1_000_000, Some("prompt".to_string()));
    for turn in 0..10 {
        source.add_message("user", &format!("turn {turn}"));
        for step in 0..5 {
            tool_step(&mut source, &format!("r{turn}_{step}"), step);
        }
    }
    let messages = source.get_messages().to_vec();
    let mut resumed = ContextManager::new(60_000, Some("prompt".to_string()));
    resumed.set_compact_target_tokens(20_000);
    assert!(resumed.set_resumed_messages(messages.clone()));
    assert!(resumed.history_tokens() <= 20_000);
    let first = resumed.prepare_api_context().into_messages();
    tool_step(&mut resumed, "after", 0);
    assert_extends(&first, &resumed.prepare_api_context().into_messages());

    // Below the low-water mark nothing changes.
    let mut small = ContextManager::new(1_000_000, Some("prompt".to_string()));
    assert!(!small.set_resumed_messages(messages.clone()));
    assert_eq!(small.get_messages(), messages.as_slice());
}

#[test]
fn stored_tool_results_are_shortened_once_with_their_envelope() {
    let mut context = ContextManager::new(1_000_000, None);
    context.add_tool_message_with_status("id7".to_string(), "read_file", &long_output(1), false);
    let stored = context.get_messages()[0].content.clone();
    let shortened = api::shorten_stored_tool_result(&stored).unwrap();
    assert!(shortened.len() < stored.len());
    assert_eq!(
        ContextManager::extract_tool_result_fields(&shortened)
            .unwrap()
            .0,
        "id7"
    );
    assert!(
        api::shorten_stored_tool_result(&shortened).is_none(),
        "idempotent"
    );
}

#[test]
fn prefix_report_flags_a_rewritten_old_message() {
    let session = "cache-tests-prefix-report";
    let mut context = ContextManager::new(100_000, Some("prompt".to_string()));
    context.add_message("user", "go");
    context.set_todo_summary(Some("<todos>a</todos>".to_string()));
    let first = RequestFingerprint::of(context.prepare_api_context().messages());
    assert!(first.working_tail);
    let report = record_request_prefix(session, first);
    assert!(
        report.prefix_stable,
        "nothing to compare the first request with"
    );

    tool_step(&mut context, "a", 0);
    context.set_todo_summary(Some("<todos>b</todos>".to_string()));
    let report = record_request_prefix(
        session,
        RequestFingerprint::of(context.prepare_api_context().messages()),
    );
    assert!(report.prefix_stable, "{report:?}");
    assert_eq!(
        report.previous_history, 2,
        "system + user; the old tail does not count"
    );
    assert_eq!(last_prefix_report(), Some(report));

    // Rewriting an old message is reported with its position.
    let mut rewritten = context.prepare_api_context().into_messages();
    rewritten[1] = ApiMessage::user("go!");
    let report = record_request_prefix(session, RequestFingerprint::of(&rewritten));
    assert!(!report.prefix_stable);
    assert_eq!(report.first_changed, Some(1));
}

#[test]
fn auto_continue_appends_without_rewriting_the_announcement() {
    let mut context = ContextManager::new(400_000, Some("You are a coding agent.".to_string()));
    context.add_message("user", "wire the decode path");
    context.set_todo_summary(Some(
        "<todos>\n1. [in_progress] decode\n</todos>".to_string(),
    ));
    tool_step(&mut context, "call_0", 0);
    let mut previous = context.prepare_api_context().into_messages();
    for (index, reply) in ["Let me check a few things before editing:", ""]
        .iter()
        .enumerate()
    {
        // The TUI checkpoints the reply while it streams, then upserts it.
        context.upsert_assistant_message(reply, None);
        context.upsert_assistant_message(reply, None);
        context.add_message(
            "user",
            &crate::auto_continue_messages::message(index as u32 + 1, 3),
        );
        let next = context.prepare_api_context().into_messages();
        assert_extends(&previous, &next);
        previous = next;
    }
    tool_step(&mut context, "call_1", 1);
    let next = context.prepare_api_context().into_messages();
    assert_extends(&previous, &next);
}

/// The trailing message is re-read on every request, so a big cached file is
/// named there, not repeated.
#[test]
fn a_large_cached_file_is_not_repeated_in_the_working_context() {
    let large = "let x = 1;\n".repeat(2_900);
    let read = |path: &str, limit: usize| match path {
        "small.rs" => FileRead::Complete("fn small() {}".to_string()),
        _ if large.len() > limit => FileRead::TooLarge,
        _ => FileRead::Complete(large.clone()),
    };
    let mut context = ContextManager::new(400_000, Some("sys".to_string()));
    context.add_message("user", "go");
    context.update_latest_file("small.rs".to_string(), "fn small() {}".to_string());
    context.update_latest_file("widgets.rs".to_string(), large.clone());
    let messages = context
        .prepare_api_context_with_files(&read)
        .into_messages();
    let tail = messages.last().unwrap().content.text().to_string();
    assert!(is_working_context(messages.last().unwrap()));
    assert!(tail.contains("fn small() {}"), "{tail}");
    assert!(tail.contains("`widgets.rs` (omitted: too large"), "{tail}");
    assert!(
        tail.len() < api::WORKING_FILES_MAX_BYTES + 1_000,
        "{}",
        tail.len()
    );
}

fn thinking_step(context: &mut ContextManager, id: &str, thinking: &str) {
    let call: ToolCall = serde_json::from_value(serde_json::json!({
        "id": id, "type": "function", "function": {"name": "t", "arguments": {}}
    }))
    .unwrap();
    context.add_assistant_tool_call(&format!("<think>\n{thinking}\n</think>\nnext"), vec![call]);
    context.add_tool_message(id.to_string(), "t", "ok");
}

#[test]
fn earlier_reasoning_is_sent_within_a_limit_and_keeps_the_prefix() {
    let mut context = ContextManager::new(20_000, Some("prompt".to_string()));
    context.add_message("user", "go");
    thinking_step(&mut context, "a", "the threshold is 6 px");
    let sent = |context: &ContextManager| context.prepare_api_context().into_messages();
    assert!(
        sent(&context).iter().all(|m| m.thinking.is_none()),
        "off by default"
    );
    let without = context.history_tokens();
    context.set_replay_thinking(true);
    let assistant = sent(&context)[2].clone();
    assert_eq!(assistant.thinking.as_deref(), Some("the threshold is 6 px"));
    assert_eq!(assistant.content.text().trim(), "next");
    assert!(context.history_tokens() > without);

    // 5000 tokens of reasoning fit; each step adds about 540.
    let mut changed = 0;
    let mut previous = sent(&context);
    for step in 0..40 {
        thinking_step(&mut context, &format!("s{step}"), &"why ".repeat(500));
        let now = sent(&context);
        let kept: usize = now
            .iter()
            .filter_map(|m| m.thinking.as_ref())
            .map(String::len)
            .sum();
        assert!(
            estimate_byte_len_tokens(kept) <= 20_000 / 4,
            "{kept} at {step}"
        );
        assert!(
            now.iter()
                .rev()
                .find(|m| !m.tool_calls.is_empty())
                .unwrap()
                .thinking
                .is_some()
        );
        if render(&previous) != render(&now[..previous.len()]) {
            changed += 1;
        }
        previous = now;
    }
    assert!(
        (1..=9).contains(&changed),
        "the prefix changes rarely: {changed} of 40"
    );
}

#[test]
fn reasoning_of_a_reply_cut_off_as_a_loop_is_not_sent_back() {
    let mut context = ContextManager::new(20_000, Some("prompt".to_string()));
    context.set_replay_thinking(true);
    context.add_message("user", "go");
    context.add_message(
        "assistant",
        "<think>\nActually, wait, actually\n</think>\nLet me read it.",
    );
    let before = context.history_tokens();
    let message = crate::auto_continue_messages::loop_cut_message(1, 3);
    assert!(crate::auto_continue_messages::is_loop_cut_message(&message));
    context.add_message("user", &message);
    assert!(context.history_tokens() < before + estimate_tokens(&message));
    let sent = context.prepare_api_context().into_messages();
    assert!(sent.iter().all(|m| m.thinking.is_none()));
}
