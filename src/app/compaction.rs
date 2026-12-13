use super::*;
use tokio_util::sync::CancellationToken;

/// Live state of the session-compaction popup.
pub struct CompactionPopupState {
    pub content: String,
    /// `usize::MAX` means "follow the bottom"; the renderer clamps it.
    pub scroll: usize,
    pub done: bool,
    pub new_session_id: Option<String>,
    pub cancel: CancellationToken,
}

impl CompactionPopupState {
    pub fn new(model_id: &str, cancel: CancellationToken) -> Self {
        Self {
            content: format!("Model: {}\n", model_id),
            scroll: usize::MAX,
            done: false,
            new_session_id: None,
            cancel,
        }
    }

    fn line_count(&self) -> usize {
        self.content.lines().count()
    }

    pub fn scroll_up(&mut self, lines: usize) {
        if self.scroll == usize::MAX {
            self.scroll = self.line_count().saturating_sub(1);
        }
        self.scroll = self.scroll.saturating_sub(lines);
    }

    pub fn scroll_down(&mut self, lines: usize) {
        if self.scroll != usize::MAX {
            let max = self.line_count().saturating_sub(1);
            self.scroll = (self.scroll + lines).min(max);
        }
    }
}

const GLOBAL_HISTORY_CAP: usize = 500;

impl App {
    /// Input history shared across sessions of this project.
    pub fn load_global_history() -> Vec<String> {
        crate::storage::native::read(std::path::Path::new(".lethetic"), "history.json")
            .map(|bytes| bytes.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub(super) fn persist_global_history(history: &[String]) {
        if let Ok(json) = serde_json::to_string(history) {
            let _ = crate::storage::native::write(
                std::path::Path::new(".lethetic"),
                "history.json",
                json.as_bytes(),
            );
        }
    }

    pub(super) fn global_history_cap() -> usize {
        GLOBAL_HISTORY_CAP
    }

    /// Replace the in-memory history with the global one, keeping session-only
    /// entries when no global history exists yet.
    pub fn adopt_global_history(&mut self, session_history: Vec<String>) {
        let global = Self::load_global_history();
        self.history = if global.is_empty() {
            session_history
        } else {
            global
        };
    }

    /// Re-read the todo list the model's tools maintain in
    /// `.lethetic/todos.json` (workspace root, then the tool cwd).
    pub fn refresh_todos(&mut self) {
        let roots = [
            self.tool_runtime.workspace_root().to_path_buf(),
            std::path::PathBuf::from(&self.current_dir),
        ];
        for root in roots {
            if let Ok(snapshot) =
                crate::todo_store::TodoStore::open(&root).and_then(|store| store.get())
                && (!snapshot.todos.is_empty() || snapshot.revision > 0)
            {
                self.set_todos(snapshot);
                return;
            }
        }
        self.set_todos(Default::default());
    }

    /// A new session starts with an empty todo list. The list lives in the
    /// project (`.lethetic/todos.json`, shared with sub-agents, step handoff
    /// and compaction continuations), so a fresh session started by the user
    /// would otherwise inherit whatever an earlier run left there. Sessions
    /// that continue work (step handoff, compaction) do not call this.
    pub fn start_todos_fresh(&mut self) {
        self.write_todos(Vec::new());
    }

    /// Resuming puts back the list the session saved. Sessions saved before
    /// it was kept have none and go on with the project's list.
    pub fn restore_session_todos(&mut self, saved: Option<crate::todo_store::TodoSnapshot>) {
        match saved {
            Some(snapshot) => self.write_todos(snapshot.todos),
            None => self.refresh_todos(),
        }
    }

    fn write_todos(&mut self, todos: Vec<crate::todo_store::TodoItem>) {
        let roots = [
            self.tool_runtime.workspace_root().to_path_buf(),
            std::path::PathBuf::from(&self.current_dir),
        ];
        let mut written = None;
        for (index, root) in roots.iter().enumerate() {
            let Ok(store) = crate::todo_store::TodoStore::open(root) else {
                continue;
            };
            let exists = store
                .get()
                .is_ok_and(|snapshot| !snapshot.todos.is_empty() || snapshot.revision > 0);
            // The first root is where the tools write; the other is cleared
            // only when it holds a list that refresh_todos would read.
            if (index == 0 || exists)
                && let Ok(snapshot) = store.restore(todos.clone())
                && written.is_none()
            {
                written = Some(snapshot);
            }
        }
        self.set_todos(written.unwrap_or(crate::todo_store::TodoSnapshot { revision: 0, todos }));
    }

    /// What the user asked for in this session, in their words.
    pub fn user_requests(&self) -> String {
        crate::step_handoff::user_requests(
            self.blocks
                .iter()
                .filter(|block| block.block_type == super::BlockType::User)
                .map(|block| block.content.as_str()),
        )
    }

    /// What was looked up outside the project, for the next session.
    pub fn outside_lookups(&self) -> String {
        crate::step_handoff::lookups(
            self.blocks
                .iter()
                .filter(|block| block.block_type == super::BlockType::User)
                .map(|block| block.content.as_str()),
            self.context_manager.get_messages(),
            &self.current_dir,
        )
    }

    /// The task for a reviewer: the confirmed contract and the user's words.
    pub fn task_statement(&self) -> String {
        let requests = self.user_requests();
        match crate::system_prompt::contract_section(&self.system_prompt) {
            Some(contract) => format!("{contract}\n\nWhat the user said:\n{requests}"),
            None => requests,
        }
    }

    /// Update the todo pane and the todo block sent with the latest message.
    pub fn set_todos(&mut self, snapshot: crate::todo_store::TodoSnapshot) {
        self.context_manager
            .set_todo_summary(render_todo_context(&snapshot));
        if let Some(step) = crate::step_handoff::newly_verified(&self.todos, &snapshot) {
            self.verified_step = Some(step);
        }
        self.todos = snapshot;
    }

    pub fn toggle_background_tasks(&mut self) {
        self.show_background_tasks = !self.show_background_tasks;
        for block in &mut self.blocks {
            block.invalidate();
        }
        self.should_redraw = true;
    }

    pub fn toggle_todos(&mut self) {
        self.show_todos = !self.show_todos;
        if self.show_todos {
            self.refresh_todos();
        }
        for block in &mut self.blocks {
            block.invalidate();
        }
        self.should_redraw = true;
    }

    pub fn toggle_hide_thinking(&mut self) {
        self.hide_thinking = !self.hide_thinking;
        for block in &mut self.blocks {
            if block.block_type == BlockType::Thought || block.block_type == BlockType::Formulating
            {
                block.invalidate();
            }
        }
        self.stop_reason = if self.hide_thinking {
            "Thinking blocks hidden (Ctrl+O to show)".to_string()
        } else {
            "Thinking blocks shown (Ctrl+O to hide)".to_string()
        };
        self.needs_save = true;
        self.should_redraw = true;
    }

    /// Read the diagnostic log of a session for compaction. Falls back to the
    /// durable messages when the session predates `ui_log.txt`.
    pub fn compaction_source_text(session_dir: &str) -> Result<String, String> {
        if let Some(bytes) = read_session_file(session_dir, "ui_log.txt")?
            && let Ok(text) = String::from_utf8(bytes)
            && !text.trim().is_empty()
        {
            return Ok(text);
        }
        let state = SessionState::load_checked(session_dir)?;
        if state.messages.is_empty() {
            return Err("session has no log or messages to compact".to_string());
        }
        let mut out = String::new();
        for message in &state.messages {
            let header = match message.role.as_str() {
                "user" => "=== USER ===",
                "assistant" => "=== TEXT ===",
                "tool" => "=== TOOL RESULT ===",
                _ => "=== TEXT ===",
            };
            out.push_str(header);
            out.push('\n');
            out.push_str(&message.content);
            out.push_str("\n\n");
        }
        Ok(out)
    }

    #[cfg(not(target_os = "linux"))]
    pub fn create_compacted_session(
        &mut self,
        _source_session_id: &str,
        _summary: String,
    ) -> Result<String, String> {
        Err(
            "compacted session creation is disabled because secure session locking is available only on Linux"
                .to_string(),
        )
    }

    /// Write a new durable session whose context is only `summary`, inheriting
    /// the source session's model, prompt, theme, history, and accounting.
    /// The new session is registered but not activated; it appears in the
    /// session manager ready to resume. Returns the new session ID.
    #[cfg(target_os = "linux")]
    pub fn create_compacted_session(
        &mut self,
        source_session_id: &str,
        summary: String,
    ) -> Result<String, String> {
        // The summary rarely restates the plan; carry the todo list itself so
        // the new session keeps working the same items under the same ids.
        self.refresh_todos();
        let plan = render_todo_context(&self.todos)
            .map(|todos| format!("\n\n{todos}"))
            .unwrap_or_default();
        let source_path = self.session_path_for_id(source_session_id)?;
        let source_label = std::path::Path::new(&source_path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(source_session_id)
            .to_string();
        let original = SessionState::load_checked(&source_path)?;

        let timestamp = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
        let session_id = lifecycle::new_session_id();
        let directory_name = format!("session_{}_{}_compacted", timestamp, &session_id[..8]);
        let store = self.session_store_ref()?;
        let (path, lease) = store.create_locked_session(&directory_name, &session_id)?;
        let path_string = path
            .to_str()
            .ok_or_else(|| "session directory must be UTF-8".to_string())?
            .to_string();

        let context_user_content = format!(
            "Context from compacted session ({}):\n\n{}{plan}",
            source_label, summary
        );
        let messages = vec![
            crate::context::Message {
                role: "user".to_string(),
                content: context_user_content,
                tool_calls: None,
                provider_content: None,
                tool_result_is_error: false,
            },
            crate::context::Message {
                role: "assistant".to_string(),
                content: "Understood. I have the context from the previous session and am ready to continue."
                    .to_string(),
                tool_calls: None,
                provider_content: None,
                tool_result_is_error: false,
            },
        ];
        let blocks = vec![RenderBlock::text(format!(
            "**Compacted from `{}`**\n\n{}",
            source_label, summary
        ))];
        let state = SessionState {
            session_id: Some(session_id.clone()),
            display_name: original.display_name.as_deref().and_then(|name| {
                normalize_session_display_name(&format!("{name} (compacted)"))
                    .ok()
                    .flatten()
            }),
            session_directory_binding: Some(lease.binding().clone()),
            messages,
            blocks,
            history: original.history,
            theme_name: original.theme_name,
            accounting: original.accounting,
            connection_id: original.connection_id,
            model_name: original.model_name,
            system_prompt: original.system_prompt,
            hide_thinking: original.hide_thinking,
            // Settings the session was using carry over like the model does.
            python_policy: original.python_policy,
            loop_mode: original.loop_mode,
            remote_control: original.remote_control,
            remote_control_open: original.remote_control_open,
            remote_control_files: original.remote_control_files,
            tool_use_counts: original.tool_use_counts,
            // Compaction does not reset where the time went. The session in
            // use has newer totals in memory than its last save.
            session_times: if source_session_id == self.session_id {
                self.session_times
            } else {
                original.session_times
            },
            ..Default::default()
        };
        let written = state
            .save_to_directory_checked(&path_string)
            .and_then(|()| store.commit_locked_session_creation(&lease));
        if let Err(error) = written {
            let _ = store.remove_locked_session(&lease);
            return Err(error);
        }
        if let Some(bytes) = read_session_file(&source_path, "ui_log.txt")? {
            write_session_file(&path_string, "ui_log_original.txt", &bytes)?;
        }
        drop(lease);
        self.refresh_session_list();
        Ok(session_id)
    }
}

/// The todo list as the model sees it, or `None` when there are no items.
pub(crate) fn render_todo_context(snapshot: &crate::todo_store::TodoSnapshot) -> Option<String> {
    const MAX_ITEMS: usize = 40;
    if snapshot.todos.is_empty() {
        return None;
    }
    let mut text = String::from(
        "<todos>\nYour current plan. Name the id of the item each tool call serves in its todo_id, and keep the list updated with todowrite (resend every item, keeping ids) as you finish or change steps.\n",
    );
    for todo in snapshot.todos.iter().take(MAX_ITEMS) {
        let id = todo.id.as_deref().unwrap_or("no-id");
        text.push_str(&format!(
            "- {id}: [{}] ({}) {}\n",
            todo.status.as_str(),
            todo.priority.as_str(),
            todo.content
        ));
        if todo.status.is_open()
            && let Some(check) = &todo.check
        {
            text.push_str(&format!("  check: {check}\n"));
        }
    }
    if snapshot.todos.len() > MAX_ITEMS {
        text.push_str(&format!("- … {} more\n", snapshot.todos.len() - MAX_ITEMS));
    }
    text.push_str("</todos>");
    Some(text)
}

impl App {
    pub fn record_tool_use(&mut self, name: &str) {
        *self.tool_use_counts.entry(name.to_string()).or_insert(0) += 1;
        self.needs_save = true;
    }

    /// Rebuild counts from the conversation (sessions saved before counts
    /// were recorded).
    pub fn tool_use_counts_from_messages(
        messages: &[crate::context::Message],
    ) -> std::collections::BTreeMap<String, u64> {
        let mut counts = std::collections::BTreeMap::new();
        for call in messages
            .iter()
            .flat_map(|message| message.tool_calls.iter().flatten())
        {
            *counts.entry(call.function.name.clone()).or_insert(0) += 1;
        }
        counts
    }

    /// "87 shell commands, 10 edits, 4 file writes, 5 line reads", most used
    /// first; `None` before the first tool call.
    pub fn tool_use_summary(&self) -> Option<String> {
        tool_use_summary(&self.tool_use_counts)
    }
}

pub fn tool_use_summary(counts: &std::collections::BTreeMap<String, u64>) -> Option<String> {
    let label = |name: &str, count: u64| -> String {
        let (singular, plural) = match name {
            "run_shell_command" => ("shell command", "shell commands"),
            "edit" | "replace_text" | "apply_patch" => ("edit", "edits"),
            "write_file" => ("file write", "file writes"),
            "read_file" => ("file read", "file reads"),
            "read_file_lines" => ("line read", "line reads"),
            "read_folder" => ("folder read", "folder reads"),
            "search_text" | "glob" | "find_symbol" => ("search", "searches"),
            "todowrite" => ("todo update", "todo updates"),
            "fetch_url" | "web_fetch" | "read_page" | "web_search" => ("web fetch", "web fetches"),
            "task" => ("sub-agent", "sub-agents"),
            "review_step" => ("step review", "step reviews"),
            "python" => ("python cell", "python cells"),
            "background_task" => ("background task call", "background task calls"),
            "skill" => ("skill load", "skill loads"),
            other => return format!("{count} {other}"),
        };
        format!("{count} {}", if count == 1 { singular } else { plural })
    };
    // Merge names that share a label (edit/replace_text/apply_patch...).
    let mut merged: Vec<(String, u64)> = Vec::new();
    for (name, count) in counts {
        let key = label(name, 2)
            .trim_start_matches(char::is_numeric)
            .trim()
            .to_string();
        match merged.iter_mut().find(|(existing, _)| *existing == key) {
            Some((_, total)) => *total += count,
            None => merged.push((key, *count)),
        }
    }
    if merged.is_empty() {
        return None;
    }
    merged.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));
    let parts: Vec<String> = merged
        .iter()
        .map(|(plural_label, count)| {
            let name = counts
                .keys()
                .find(|name| label(name, 2).ends_with(plural_label.as_str()))
                .cloned()
                .unwrap_or_default();
            label(&name, *count)
        })
        .collect();
    Some(parts.join(", "))
}

#[cfg(test)]
mod tool_use_tests {
    #[test]
    fn summary_merges_and_orders_by_use() {
        let mut counts = std::collections::BTreeMap::new();
        counts.insert("run_shell_command".to_string(), 87);
        counts.insert("edit".to_string(), 7);
        counts.insert("replace_text".to_string(), 3);
        counts.insert("write_file".to_string(), 4);
        counts.insert("read_file_lines".to_string(), 5);
        counts.insert("read_file".to_string(), 1);
        assert_eq!(
            super::tool_use_summary(&counts).unwrap(),
            "87 shell commands, 10 edits, 5 line reads, 4 file writes, 1 file read"
        );
        assert!(super::tool_use_summary(&Default::default()).is_none());
    }
}

#[cfg(test)]
mod timing_tests {
    use crate::app::{App, BlockType};
    use crate::config::Config;

    #[test]
    fn thought_and_tool_blocks_record_how_long_they_took() {
        let mut app = App::new(&Config::default());
        app.show_session_manager = false;
        app.add_segment("planning".to_string(), BlockType::Thought);
        std::thread::sleep(std::time::Duration::from_millis(20));
        app.tool_call_started_at = Some(std::time::Instant::now());
        app.add_segment_with_title("call:run{}".to_string(), BlockType::ToolCall, "Run".into());
        std::thread::sleep(std::time::Duration::from_millis(20));
        app.add_segment_with_title(
            "EXIT_CODE: 0".to_string(),
            BlockType::ToolResult,
            "Run".into(),
        );
        let thought = app
            .blocks
            .iter()
            .find(|b| b.block_type == BlockType::Thought)
            .unwrap();
        assert!(thought.duration_ms.unwrap() >= 20);
        let result = app
            .blocks
            .iter()
            .find(|b| b.block_type == BlockType::ToolResult)
            .unwrap();
        assert!(result.duration_ms.unwrap() >= 20);
        assert!(
            crate::status_summary::block_duration_label(result)
                .unwrap()
                .starts_with("tool call took")
        );
    }

    fn finished_item(id: &str) -> crate::todo_store::TodoItem {
        crate::todo_store::TodoItem::new(
            id,
            "done earlier",
            crate::todo_store::TodoStatus::Completed,
            crate::todo_store::TodoPriority::Low,
        )
    }

    fn app_in(dir: &std::path::Path) -> App {
        let mut app = App::new(&Config::default());
        app.show_session_manager = false;
        app.current_dir = dir.to_string_lossy().into_owned();
        app.tool_runtime = crate::tool_runtime::ToolRuntime::interactive(app.current_dir.clone());
        app
    }

    #[test]
    fn a_fresh_session_does_not_inherit_the_projects_todos() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::todo_store::TodoStore::open(dir.path()).unwrap();
        store.restore(vec![finished_item("run-echo")]).unwrap();
        let mut app = app_in(dir.path());
        app.refresh_todos();
        assert_eq!(app.todos.todos.len(), 1, "the project list is the old one");

        app.start_todos_fresh();
        assert!(app.todos.todos.is_empty());
        assert!(store.get().unwrap().todos.is_empty());
        app.refresh_todos();
        assert!(app.todos.todos.is_empty());
    }

    #[test]
    fn resuming_restores_the_sessions_own_todos() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::todo_store::TodoStore::open(dir.path()).unwrap();
        store.restore(vec![finished_item("other-session")]).unwrap();
        let mut app = app_in(dir.path());
        let saved = crate::todo_store::TodoSnapshot {
            revision: 1,
            todos: vec![finished_item("mine")],
        };
        app.restore_session_todos(Some(saved));
        let ids: Vec<_> = app.todos.todos.iter().map(|t| t.id.clone()).collect();
        assert_eq!(ids, [Some("mine".to_string())]);
        let stored = store.get().unwrap();
        assert_eq!(stored.todos[0].id.as_deref(), Some("mine"));

        // A session saved before todos were kept uses the project list.
        app.restore_session_todos(None);
        assert_eq!(app.todos.todos[0].id.as_deref(), Some("mine"));
    }

    #[test]
    fn the_plan_block_names_every_item_id() {
        use crate::todo_store::{TodoItem, TodoPriority, TodoSnapshot, TodoStatus};
        let snapshot = TodoSnapshot {
            revision: 3,
            todos: vec![TodoItem {
                id: Some("fix_plane".to_string()),
                content: "Fix normal binding".to_string(),
                status: TodoStatus::InProgress,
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
        let block = super::render_todo_context(&snapshot).unwrap();
        assert!(
            block.contains("- fix_plane: [in_progress] (high) Fix normal binding"),
            "{block}"
        );
        assert!(block.contains("todo_id"));
    }

    #[test]
    fn every_model_turn_records_how_long_it_took() {
        let mut app = App::new(&Config::default());
        app.show_session_manager = false;
        app.add_segment("question".to_string(), BlockType::User);
        app.add_segment("Here is the answer.".to_string(), BlockType::Text);
        app.finish_response_timing(Some(4_200));
        let text = app
            .blocks
            .iter()
            .rfind(|b| b.block_type == BlockType::Text)
            .unwrap();
        assert_eq!(
            crate::status_summary::block_duration_label(text).as_deref(),
            Some("model turn took 4.2s")
        );

        // A turn that calls a tool puts the line under the call, once.
        app.add_segment("next question".to_string(), BlockType::User);
        app.add_segment("Let me check.".to_string(), BlockType::Text);
        app.add_segment_with_title("call:run{}".to_string(), BlockType::ToolCall, "Run".into());
        app.finish_response_timing(Some(900));
        app.finish_response_timing(Some(5_000));
        let call = app
            .blocks
            .iter()
            .rfind(|b| b.block_type == BlockType::ToolCall)
            .unwrap();
        assert_eq!(call.duration_ms, Some(900));
        let reply = app
            .blocks
            .iter()
            .rfind(|b| b.block_type == BlockType::Text)
            .unwrap();
        assert_eq!(reply.duration_ms, None);
    }
}
