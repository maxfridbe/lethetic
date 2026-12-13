use super::{
    CHARS_PER_TOKEN, ContextManager, ContextMode, estimate_byte_len_tokens, sanitize_file_content,
    strip_delimited,
};
use crate::engine::transport_types::{Content, ContentPart, Message, Role, ToolCall};

#[derive(Debug, Clone)]
pub struct PreparedApiContext {
    messages: Vec<Message>,
    estimated_tokens: usize,
}

/// Fingerprint of one request's messages, for watching prompt-cache reuse.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestFingerprint {
    /// One hash per message, in order.
    pub message_hashes: Vec<u64>,
    /// Whether the last message is the trailing working context, which is
    /// expected to change from one request to the next.
    pub working_tail: bool,
}

/// How a request's prefix compares with the previous request of the same
/// session: the server reuses its cache only for an exact token prefix, so
/// every message of the previous request (bar its working-context tail)
/// should reappear unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct PrefixReport {
    pub messages: usize,
    /// Messages of the previous request, without its working-context tail.
    pub previous_history: usize,
    /// Leading messages identical to the previous request.
    pub common_prefix: usize,
    /// `common_prefix` covers the whole previous history (true for the first request).
    pub prefix_stable: bool,
    /// First message that differs when the prefix is not stable.
    pub first_changed: Option<usize>,
    /// Hash of this request's first `previous_history` messages.
    pub prefix_hash: String,
}

struct DebugHasher(std::collections::hash_map::DefaultHasher);

impl std::fmt::Write for DebugHasher {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        std::hash::Hasher::write(&mut self.0, text.as_bytes());
        Ok(())
    }
}

fn message_hash(message: &Message) -> u64 {
    use std::fmt::Write as _;
    let mut hasher = DebugHasher(std::collections::hash_map::DefaultHasher::new());
    let _ = write!(hasher, "{message:?}");
    std::hash::Hasher::finish(&hasher.0)
}

impl RequestFingerprint {
    pub fn of(messages: &[Message]) -> Self {
        Self {
            message_hashes: messages.iter().map(message_hash).collect(),
            working_tail: messages
                .last()
                .is_some_and(|last| last.content.text().starts_with(WORKING_CONTEXT_HEADER)),
        }
    }

    fn history_len(&self) -> usize {
        self.message_hashes.len() - usize::from(self.working_tail)
    }

    /// Compare with the previous request's fingerprint.
    pub fn compare(&self, previous: Option<&RequestFingerprint>) -> PrefixReport {
        let previous_history = previous.map_or(0, RequestFingerprint::history_len);
        let common_prefix = previous.map_or(0, |previous| {
            previous
                .message_hashes
                .iter()
                .zip(&self.message_hashes)
                .take_while(|(a, b)| a == b)
                .count()
        });
        let prefix_stable = common_prefix >= previous_history;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for hash in self.message_hashes.iter().take(previous_history) {
            std::hash::Hasher::write_u64(&mut hasher, *hash);
        }
        PrefixReport {
            messages: self.message_hashes.len(),
            previous_history,
            common_prefix,
            prefix_stable,
            first_changed: (!prefix_stable).then_some(common_prefix),
            prefix_hash: format!("{:016x}", std::hash::Hasher::finish(&hasher)),
        }
    }
}

static PREVIOUS_REQUESTS: std::sync::Mutex<
    Option<std::collections::HashMap<String, RequestFingerprint>>,
> = std::sync::Mutex::new(None);
static LAST_PREFIX_REPORT: std::sync::Mutex<Option<PrefixReport>> = std::sync::Mutex::new(None);

/// Record a request about to be sent for `session` and report how its prefix
/// compares with that session's previous request.
pub fn record_request_prefix(session: &str, fingerprint: RequestFingerprint) -> PrefixReport {
    let mut previous = PREVIOUS_REQUESTS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let map = previous.get_or_insert_with(Default::default);
    let report = fingerprint.compare(map.get(session));
    map.insert(session.to_string(), fingerprint);
    *LAST_PREFIX_REPORT
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = Some(report.clone());
    report
}

/// The report of the most recently recorded request, if any.
pub fn last_prefix_report() -> Option<PrefixReport> {
    LAST_PREFIX_REPORT
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone()
}

impl PreparedApiContext {
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub fn estimated_tokens(&self) -> usize {
        self.estimated_tokens
    }

    /// Counts the tool definitions sent with the messages. They are part of
    /// the prompt the server reads (several thousand tokens for the full tool
    /// set), so an estimate without them is far too low. Uses the same
    /// estimator as the messages.
    #[cfg(feature = "native")]
    pub fn add_tool_definitions(&mut self, tools: &[crate::transport::ToolDefinition]) {
        self.estimated_tokens = self
            .estimated_tokens
            .saturating_add(estimate_tool_definitions(tools));
    }

    pub fn into_messages(self) -> Vec<Message> {
        self.messages
    }
}

/// Prefix of a mid-conversation system note sent as a user message.
pub(crate) const SYSTEM_NOTE_PREFIX: &str = "[System note] ";

#[derive(Default)]
struct Projection {
    root_system: Option<String>,
    history_system: Vec<String>,
    final_guidance: Option<String>,
    conversation: Vec<Message>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileTier {
    Active,
    Latest,
}

#[derive(Default)]
struct FileSections {
    active: Vec<String>,
    latest: Vec<String>,
    /// The model's current todo list, rendered for context.
    todos: Option<String>,
    /// Background tasks still running or finished but not yet reviewed.
    background: Option<String>,
}

impl FileSections {
    fn entries_mut(&mut self, tier: FileTier) -> &mut Vec<String> {
        match tier {
            FileTier::Active => &mut self.active,
            FileTier::Latest => &mut self.latest,
        }
    }

    fn rendered_parts(&self, mode: ContextMode) -> Vec<String> {
        match mode {
            ContextMode::Lethetic => {
                let mut parts = Vec::new();
                if !self.latest.is_empty() {
                    parts.push(format!(
                        "<latest_files>\n{}</latest_files>",
                        self.latest.concat()
                    ));
                }
                if !self.active.is_empty() {
                    parts.push(format!(
                        "<active_file>\n{}</active_file>",
                        self.active.concat()
                    ));
                }
                parts
            }
            ContextMode::Vercel => {
                let entries = self
                    .latest
                    .iter()
                    .chain(self.active.iter())
                    .cloned()
                    .collect::<Vec<_>>();
                if entries.is_empty() {
                    Vec::new()
                } else {
                    vec![entries.join("\n\n")]
                }
            }
        }
    }

    fn added_bytes(&self, mode: ContextMode) -> usize {
        match mode {
            ContextMode::Lethetic => {
                let latest = grouped_bytes(&self.latest, "<latest_files>\n", "</latest_files>");
                let active = grouped_bytes(&self.active, "<active_file>\n", "</active_file>");
                latest.saturating_add(active)
            }
            ContextMode::Vercel => {
                let count = self.latest.len().saturating_add(self.active.len());
                if count == 0 {
                    0
                } else {
                    self.latest
                        .iter()
                        .chain(self.active.iter())
                        .fold(0_usize, |total, entry| total.saturating_add(entry.len()))
                        .saturating_add(count.saturating_sub(1).saturating_mul(2))
                        // One possible separator from the non-file system projection.
                        .saturating_add(2)
                }
            }
        }
    }

    fn try_push(
        &mut self,
        tier: FileTier,
        entry: String,
        mode: ContextMode,
        byte_budget: usize,
    ) -> bool {
        self.entries_mut(tier).push(entry);
        if self.added_bytes(mode) <= byte_budget {
            true
        } else {
            self.entries_mut(tier).pop();
            false
        }
    }
}

fn grouped_bytes(entries: &[String], opening: &str, closing: &str) -> usize {
    if entries.is_empty() {
        return 0;
    }
    entries
        .iter()
        .fold(opening.len(), |total, entry| {
            total.saturating_add(entry.len())
        })
        .saturating_add(closing.len())
        // One possible separator from another system part.
        .saturating_add(2)
}

#[derive(Debug)]
pub enum FileRead {
    Complete(String),
    TooLarge,
    Unavailable,
    Changed,
    NonUtf8,
}

/// When history is compacted (see `ContextManager::compact`), tool results
/// older than the most recent `FULL_TOOL_RESULTS` are shortened to their first
/// and last lines in the stored transcript, once. They used to be shortened in
/// every request by a sliding window, which rewrote a different old message
/// each turn and made the server re-read the conversation from there.
pub(super) const FULL_TOOL_RESULTS: usize = 6;
const SHORTENED_HEAD_LINES: usize = 20;
const SHORTENED_TAIL_LINES: usize = 20;
/// Outputs with few but very long lines are also cut by characters.
const SHORTENED_MAX_CHARS: usize = 4_000;

/// Marker present in every shortened output; shortening is never applied twice.
const SHORTENED_MARKER: &str = "omitted from this older tool output";

fn shorten_tool_output(text: &str) -> Option<String> {
    if text.contains(SHORTENED_MARKER) {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() > SHORTENED_HEAD_LINES + SHORTENED_TAIL_LINES + 5 {
        let omitted = lines.len() - SHORTENED_HEAD_LINES - SHORTENED_TAIL_LINES;
        return Some(format!(
            "{}\n… {omitted} lines omitted from this older tool output (re-run the tool if you need them) …\n{}",
            lines[..SHORTENED_HEAD_LINES].join("\n"),
            lines[lines.len() - SHORTENED_TAIL_LINES..].join("\n")
        ));
    }
    if text.len() > SHORTENED_MAX_CHARS {
        let head_end = floor_char_boundary(text, SHORTENED_MAX_CHARS / 2);
        let tail_start = floor_char_boundary(text, text.len() - SHORTENED_MAX_CHARS / 4);
        let omitted = tail_start - head_end;
        return Some(format!(
            "{}\n… {omitted} characters omitted from this older tool output …\n{}",
            &text[..head_end],
            &text[tail_start..]
        ));
    }
    None
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// Shorten the result inside a stored tool message (its envelope and call id
/// stay intact). `None` when it is short, already shortened, or unparseable.
pub(super) fn shorten_stored_tool_result(content: &str) -> Option<String> {
    const RESULT_PREFIX: &str = "result:<|'|>";
    const ID_SEPARATOR: &str = "<|'|>,tool_call_id:<|'|>";
    let result_start = content.find(RESULT_PREFIX)? + RESULT_PREFIX.len();
    let separator = content.rfind(ID_SEPARATOR)?;
    if separator < result_start {
        return None;
    }
    let shortened = shorten_tool_output(&content[result_start..separator])?;
    Some(format!(
        "{}{shortened}{}",
        &content[..result_start],
        &content[separator..]
    ))
}

pub(super) fn prepare(
    ctx: &ContextManager,
    read_file: &dyn Fn(&str, usize) -> FileRead,
    guidance: Option<&str>,
) -> PreparedApiContext {
    let mut projection = project_messages(ctx);
    // Relocate only the exact footer already installed in the root prompt.
    // Missing, altered or duplicated policy remains invalid for request validation.
    if let (Some(guidance), Some(root)) = (guidance, projection.root_system.as_mut())
        && root.ends_with(guidance)
        && root.match_indices(guidance).count() == 1
        && projection
            .history_system
            .iter()
            .all(|message| !message.contains(guidance))
    {
        root.truncate(root.len() - guidance.len());
        *root = root.trim_end().to_string();
        projection.final_guidance = Some(guidance.to_string());
    }
    let base_messages = assemble_messages(ctx.mode, &projection, &FileSections::default());
    let mut base_estimate = estimate_api_messages(&base_messages);
    trim_projected_conversation(
        &mut projection.conversation,
        &mut base_estimate,
        ctx.max_tokens,
    );
    let file_ceiling = ctx
        .max_tokens
        .saturating_mul(super::LATEST_FILES_BUDGET_FRACTION)
        / 100;
    let available = ctx.max_tokens.saturating_sub(base_estimate);
    let file_tokens = file_ceiling.min(available);
    let file_byte_budget = file_tokens
        .saturating_mul(CHARS_PER_TOKEN)
        .min(WORKING_FILES_MAX_BYTES);
    let mut files = prepare_files(ctx, file_byte_budget, read_file);
    files.todos = ctx.todo_summary.clone();
    files.background = ctx.background_summary.clone();
    let messages = assemble_messages(ctx.mode, &projection, &files);
    let estimated_tokens = estimate_api_messages(&messages);

    PreparedApiContext {
        messages,
        estimated_tokens,
    }
}

fn trim_projected_conversation(
    conversation: &mut Vec<Message>,
    estimated_tokens: &mut usize,
    max_tokens: usize,
) {
    let mut protected_start = conversation
        .iter()
        .rposition(|message| message.role == Role::User)
        .unwrap_or(conversation.len());
    while *estimated_tokens > max_tokens && protected_start > 0 {
        let mut unit_len = 1;
        if (conversation[0].role == Role::Assistant && !conversation[0].tool_calls.is_empty())
            || conversation[0].role == Role::Tool
        {
            while unit_len < protected_start && conversation[unit_len].role == Role::Tool {
                unit_len += 1;
            }
        }
        let removed_tokens = conversation[..unit_len]
            .iter()
            .fold(0_usize, |total, message| {
                total.saturating_add(estimate_api_message(message))
            });
        conversation.drain(..unit_len);
        protected_start -= unit_len;
        *estimated_tokens = estimated_tokens.saturating_sub(removed_tokens);
    }
}

/// Keeps tool-call ids unique across the whole conversation. Text-format and
/// OpenAI-compatible models choose their own `tool_call_id`, and may reuse one
/// ("commit_fix") many turns later; strict providers reject a conversation
/// with two calls or results under one id. A reused id is sent as
/// `commit_fix-2`, on the call and on the result that answers it. The stored
/// transcript is unchanged, and the renaming is deterministic, so the same
/// history always projects to the same request.
#[derive(Default)]
struct UniqueCallIds {
    /// How many calls have used each original id so far.
    uses: std::collections::HashMap<String, usize>,
    /// Every id already sent.
    sent: std::collections::HashSet<String>,
    /// Wire ids of the latest assistant turn's calls, by original id.
    pending: std::collections::HashMap<String, std::collections::VecDeque<String>>,
}

impl UniqueCallIds {
    fn begin_turn(&mut self) {
        self.pending.clear();
    }

    fn call(&mut self, id: &str) -> String {
        let uses = self.uses.entry(id.to_string()).or_insert(0);
        let wire = loop {
            *uses += 1;
            let candidate = if *uses == 1 {
                id.to_string()
            } else {
                format!("{id}-{uses}")
            };
            if !self.sent.contains(&candidate) {
                break candidate;
            }
        };
        self.sent.insert(wire.clone());
        self.pending
            .entry(id.to_string())
            .or_default()
            .push_back(wire.clone());
        wire
    }

    fn result(&mut self, id: String) -> String {
        self.pending
            .get_mut(&id)
            .and_then(std::collections::VecDeque::pop_front)
            .unwrap_or(id)
    }
}

fn project_messages(ctx: &ContextManager) -> Projection {
    let root_system = ctx.system_prompt.as_ref().and_then(|system| {
        let mut clean = system.clone();
        strip_delimited(&mut clean, "<|tool>", "<tool|>");
        clean = clean
            .replace("<|think|>", "")
            .replace("<|turn>", "")
            .replace("<turn|>", "");
        let clean = clean.trim().to_string();
        (!clean.is_empty()).then_some(clean)
    });

    let mut history_system = Vec::new();
    let mut conversation = Vec::new();
    let mut call_ids = UniqueCallIds::default();
    // A working-directory change recorded mid-conversation is sent where it
    // happened, as user notes, instead of being folded
    // into the system message: changing the first message would make the
    // server re-read the whole conversation. They wait until the current
    // tool batch has all its results, so a call and its result stay adjacent.
    let mut pending_notes: Vec<String> = Vec::new();
    let flush_notes = |pending: &mut Vec<String>, conversation: &mut Vec<Message>| {
        for note in pending.drain(..) {
            conversation.push(Message::user(format!("{SYSTEM_NOTE_PREFIX}{note}")));
        }
    };
    let thinking_from = ctx.thinking_sent_from();
    for (index, message) in ctx.messages.iter().enumerate() {
        if matches!(message.role.as_str(), "user" | "assistant") {
            flush_notes(&mut pending_notes, &mut conversation);
        }
        match message.role.as_str() {
            "system" if message.content.is_empty() => {}
            "system"
                if !conversation.is_empty()
                    && message.content.starts_with(super::CWD_NOTE_PREFIX) =>
            {
                pending_notes.push(message.content.clone())
            }
            "system" => history_system.push(message.content.clone()),
            "user" => conversation.push(user_message(&message.content, &ctx.cwd)),
            "assistant"
                if message.tool_calls.as_deref().unwrap_or_default().is_empty()
                    && ctx.strip_thinking(&message.content).trim().is_empty() =>
            {
                // A reply that failed before producing anything (stream
                // error, cancellation). Say so instead of sending a blank turn.
                call_ids.begin_turn();
                conversation.push(Message::assistant(
                    "[My previous reply was interrupted before it produced any output.]",
                ));
            }
            "assistant" => {
                call_ids.begin_turn();
                let calls: Vec<ToolCall> = message
                    .tool_calls
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .map(|call| ToolCall {
                        id: call_ids.call(&call.id),
                        name: call.function.name.clone(),
                        arguments: call.function.arguments.clone(),
                    })
                    .collect();
                let mut provider_content = message.provider_content.clone();
                if let Some(blocks) = &mut provider_content {
                    for (block, call) in blocks
                        .iter_mut()
                        .filter(|block| block["type"] == "tool_use")
                        .zip(&calls)
                    {
                        // Native blocks and portable calls must use the same
                        // repaired ID. Thinking/signatures remain byte-for-byte intact.
                        block["id"] = call.id.clone().into();
                    }
                }
                let mut sent = Message::assistant_with_tools(
                    ctx.strip_thinking(&message.content),
                    calls,
                    provider_content,
                );
                if index >= thinking_from
                    && !ctx.was_cut_off(index)
                    && sent.provider_content.is_none()
                {
                    sent.thinking = super::thinking_of(&message.content);
                }
                conversation.push(sent);
            }
            "tool" => {
                let (tool_call_id, result) = ContextManager::extract_tool_result_fields(
                    &message.content,
                )
                .unwrap_or_else(|| {
                    let tool_call_id = ContextManager::extract_delimited(
                        &message.content,
                        "tool_call_id:<|'|>",
                        "<|'|>",
                    )
                    .unwrap_or("unknown".into());
                    let result = ContextManager::extract_delimited(
                        &message.content,
                        "result:<|'|>",
                        "<|'|>",
                    )
                    .unwrap_or(message.content.clone());
                    (tool_call_id, result)
                });
                conversation.push(Message::tool_result_with_status(
                    call_ids.result(tool_call_id),
                    result,
                    message.tool_result_is_error,
                ));
            }
            _ => {}
        }
    }
    flush_notes(&mut pending_notes, &mut conversation);

    Projection {
        root_system,
        history_system,
        final_guidance: None,
        conversation,
    }
}

/// Most bytes of cached files repeated in the working context. That message is
/// the last one of every request and is never in the server's prompt cache: a
/// 2,900-line file there cost 33K tokens (21 s) per request and buried the
/// newest tool result, so the model kept restarting the same step.
pub(crate) const WORKING_FILES_MAX_BYTES: usize = 16 * 1024;

/// Opening line of the trailing working-context message.
pub(crate) const WORKING_CONTEXT_HEADER: &str = "<working_context>\nRefreshed for every request (cached files, todo list, background tasks); not a new instruction.";
const WORKING_CONTEXT_FOOTER: &str = "</working_context>";

/// Build the request. Everything already sent stays byte-identical from one
/// request to the next, so the server can reuse its processed prefix: the
/// system message holds only the stable prompt, and the parts that change as
/// the model works (cached files, the todo list, background tasks) ride in one
/// extra user message after the last real one. Only that tail differs between
/// requests. Without any conversation they fall back to the system message.
fn assemble_messages(
    mode: ContextMode,
    projection: &Projection,
    files: &FileSections,
) -> Vec<Message> {
    let file_parts = files.rendered_parts(mode);
    let mut working = Vec::new();
    match mode {
        ContextMode::Lethetic => {
            if let Some(latest) = file_parts.first()
                && !files.latest.is_empty()
            {
                working.push(latest.clone());
            }
            if !files.active.is_empty()
                && let Some(active) = file_parts.last()
            {
                working.push(active.clone());
            }
        }
        ContextMode::Vercel => working.extend(file_parts),
    }
    if let Some(todos) = &files.todos {
        working.push(todos.clone());
    }
    if let Some(background) = &files.background {
        working.push(background.clone());
    }

    let mut system = Vec::new();
    if let Some(root) = &projection.root_system {
        system.push(root.clone());
    }
    system.extend(projection.history_system.iter().cloned());

    let mut conversation = projection.conversation.clone();
    if !working.is_empty() {
        if conversation.is_empty() {
            system.extend(working);
        } else {
            conversation.push(Message::user(working_context_message(&working)));
        }
    }

    if let Some(guidance) = &projection.final_guidance {
        system.push(guidance.clone());
    }
    let mut messages = Vec::with_capacity(conversation.len() + 1);
    if !system.is_empty() {
        messages.push(Message::system(system.join("\n\n")));
    }
    messages.extend(conversation);
    messages
}

fn working_context_message(parts: &[String]) -> String {
    format!(
        "{WORKING_CONTEXT_HEADER}\n\n{}\n{WORKING_CONTEXT_FOOTER}",
        parts.join("\n\n")
    )
}

fn prepare_files(
    ctx: &ContextManager,
    byte_budget: usize,
    read_file: &dyn Fn(&str, usize) -> FileRead,
) -> FileSections {
    if byte_budget == 0 {
        return FileSections::default();
    }

    let mut active = ctx.active_files.iter().collect::<Vec<_>>();
    active.sort_by(|(path_a, file_a), (path_b, file_b)| {
        file_b
            .timestamp
            .cmp(&file_a.timestamp)
            .then_with(|| path_a.cmp(path_b))
    });
    let mut latest = ctx.latest_files.iter().collect::<Vec<_>>();
    latest.sort_by(|(path_a, file_a), (path_b, file_b)| {
        file_b
            .timestamp
            .cmp(&file_a.timestamp)
            .then_with(|| path_a.cmp(path_b))
    });

    let candidates = active
        .into_iter()
        .map(|(path, _)| (FileTier::Active, path.as_str()))
        .chain(
            latest
                .into_iter()
                .map(|(path, _)| (FileTier::Latest, path.as_str())),
        )
        .collect::<Vec<_>>();
    let mut sections = FileSections::default();
    let mut unreported_active = 0_usize;
    let mut unreported_latest = 0_usize;

    for (tier, path) in candidates {
        let remaining = byte_budget.saturating_sub(sections.added_bytes(ctx.mode));
        if remaining < 32 {
            match tier {
                FileTier::Active => unreported_active = unreported_active.saturating_add(1),
                FileTier::Latest => unreported_latest = unreported_latest.saturating_add(1),
            }
            continue;
        }
        let read = read_file(path, remaining);
        let entry = render_file_entry(ctx.mode, path, read);
        if sections.try_push(tier, entry, ctx.mode, byte_budget) {
            continue;
        }

        let notice = render_file_entry(ctx.mode, path, FileRead::TooLarge);
        if !sections.try_push(tier, notice, ctx.mode, byte_budget) {
            match tier {
                FileTier::Active => unreported_active = unreported_active.saturating_add(1),
                FileTier::Latest => unreported_latest = unreported_latest.saturating_add(1),
            }
        }
    }

    for (tier, count) in [
        (FileTier::Active, unreported_active),
        (FileTier::Latest, unreported_latest),
    ] {
        if count == 0 {
            continue;
        }
        let notice = match ctx.mode {
            ContextMode::Lethetic => {
                format!(
                    "{count} additional cached file(s) were omitted by the file context budget.\n"
                )
            }
            ContextMode::Vercel => {
                format!(
                    "{count} additional cached file(s) were omitted by the file context budget."
                )
            }
        };
        let _ = sections.try_push(tier, notice, ctx.mode, byte_budget);
    }

    sections
}

fn render_file_entry(mode: ContextMode, path: &str, read: FileRead) -> String {
    let path = bounded_display_path(path);
    match (mode, read) {
        (ContextMode::Lethetic, FileRead::Complete(content)) => {
            let content = sanitize_file_content(&content);
            format!(
                "File: `{path}` (complete, {} lines)\n```\n{content}\n```\n",
                content.lines().count()
            )
        }
        (ContextMode::Vercel, FileRead::Complete(content)) => {
            let content = sanitize_file_content(&content);
            format!("## File: {path}\n```\n{content}\n```")
        }
        (ContextMode::Lethetic, reason) => {
            format!("File: `{path}` (omitted: {}).\n", omission_reason(reason))
        }
        (ContextMode::Vercel, reason) => {
            format!(
                "## File: {path}\n[Complete file omitted: {}.]",
                omission_reason(reason)
            )
        }
    }
}

fn omission_reason(read: FileRead) -> &'static str {
    match read {
        FileRead::TooLarge => {
            "too large to repeat here; read the lines you need with read_file_lines"
        }
        FileRead::Unavailable => "it is unavailable on disk",
        FileRead::Changed => "it changed while a bounded snapshot was read",
        FileRead::NonUtf8 => "it is not valid UTF-8",
        FileRead::Complete(_) => "it could not be prepared",
    }
}

fn bounded_display_path(path: &str) -> String {
    const MAX_BYTES: usize = 512;
    let cleaned = path
        .chars()
        .map(|character| {
            if character.is_control() {
                '\u{fffd}'
            } else {
                character
            }
        })
        .collect::<String>();
    if cleaned.len() <= MAX_BYTES {
        return cleaned;
    }
    let mut end = MAX_BYTES.saturating_sub(3);
    while !cleaned.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &cleaned[..end])
}

/// Bytes of each definition as sent: name, description, JSON schema, plus the
/// fixed wrapper (`{"type":"function","function":{...}}`) every provider adds.
#[cfg(feature = "native")]
pub(crate) fn estimate_tool_definitions(tools: &[crate::transport::ToolDefinition]) -> usize {
    const WRAPPER_BYTES: usize = 64;
    let bytes = tools.iter().fold(0_usize, |total, tool| {
        let schema = serde_json::to_vec(&tool.input_schema)
            .map(|encoded| encoded.len())
            .unwrap_or_default();
        total
            .saturating_add(tool.name.len())
            .saturating_add(tool.description.len())
            .saturating_add(schema)
            .saturating_add(WRAPPER_BYTES)
    });
    estimate_byte_len_tokens(bytes)
}

fn estimate_api_messages(messages: &[Message]) -> usize {
    messages.iter().fold(0_usize, |total, message| {
        total.saturating_add(estimate_api_message(message))
    })
}

fn estimate_api_message(message: &Message) -> usize {
    let content_bytes = match &message.content {
        Content::Text(text) => text.len(),
        Content::Parts(parts) => parts.iter().fold(0_usize, |total, part| {
            total.saturating_add(match part {
                ContentPart::Text(text) => text.len(),
                ContentPart::Image { media_type, data } => {
                    media_type.len().saturating_add(data.len())
                }
            })
        }),
    }
    .saturating_add(message.thinking.as_deref().map_or(0, str::len));
    let tool_bytes = message.tool_calls.iter().fold(0_usize, |total, call| {
        let argument_bytes = serde_json::to_vec(&call.arguments)
            .map(|encoded| encoded.len())
            .unwrap_or_default();
        total
            .saturating_add(call.id.len())
            .saturating_add(call.name.len())
            .saturating_add(argument_bytes)
            .saturating_add(32)
    });
    let portable_bytes = content_bytes.saturating_add(tool_bytes).saturating_add(
        message
            .tool_call_id
            .as_deref()
            .map(str::len)
            .unwrap_or_default(),
    );
    let provider_bytes = message
        .provider_content
        .as_ref()
        .filter(|blocks| !blocks.is_empty())
        .and_then(|blocks| serde_json::to_vec(blocks).ok())
        .map(|bytes| bytes.len())
        .unwrap_or_default();
    let selected_bytes = if message.role == Role::Assistant {
        portable_bytes.max(provider_bytes)
    } else {
        portable_bytes
    };
    estimate_byte_len_tokens(selected_bytes)
}

/// A user message; image markers become `image_url` content parts.
fn user_message(content: &str, cwd: &str) -> Message {
    #[cfg(feature = "native")]
    {
        if content.contains("[[lethetic-image:") {
            let (text, images) =
                crate::images::split_for_request(content, std::path::Path::new(cwd));
            if !images.is_empty() {
                return Message::user_with_pngs(text, &images);
            }
            return Message::user(text);
        }
    }
    #[cfg(not(feature = "native"))]
    let _ = cwd;
    Message::user(content.to_string())
}
