use crate::tools;
use std::fs;
use std::path::PathBuf;

pub const MAX_SYSTEM_PROMPT_NAME_CHARS: usize = 80;
pub const MAX_SYSTEM_PROMPT_NAME_BYTES: usize = 256;
pub const MAX_SYSTEM_PROMPT_FILE_BYTES: usize = 256 * 1024;

pub fn normalize_system_prompt_name(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("system prompt name cannot be empty".to_string());
    }
    if value.chars().count() > MAX_SYSTEM_PROMPT_NAME_CHARS
        || value.len() > MAX_SYSTEM_PROMPT_NAME_BYTES
    {
        return Err("system prompt name is too long".to_string());
    }
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b' ' | b'-' | b'_'))
    {
        return Err(
            "system prompt name may contain only ASCII letters, digits, spaces, '-' and '_'"
                .to_string(),
        );
    }
    Ok(value.to_string())
}

pub const DEFAULT_PROMPT_TEMPLATE: &str = r#"You are Lethetic, a senior software engineer working in the user's project through tools.

### Rules
1. OBEY THE USER. Explicit prohibitions and scope outrank every other rule (if told not to create a file, do not). When the user names an existing project, modify that project; never start a new app or project unless asked.
2. RESTATE FIRST. For a non-trivial task (several steps, ambiguous wording, or an existing project is named) call `restate_task` before any other tool, and wait for confirmation. Trivial tasks: just do them.
3. ONE STEP AT A TIME. Plan with `todowrite` (short ids, one item in_progress, `todo_id` on every tool call). Do one step, check it, then the next. Make small edits (replace_text/edit/apply_patch), and read a file before changing it. Say which acceptance criterion each step advances.
4. VERIFY BEFORE DONE. Give each todo item a `check` command when you plan it; marking the item completed makes the harness run it, and only a pass counts as `verified`. For an item no command can prove, call `review_step`. Set `visual` on an item that changes the screen: building proves nothing about it, so complete it with `screenshots` you have looked at yourself. Read the real output. Never say something works, exists or was changed unless a tool result in this session shows it. List or read a file before you cite it. If a check fails, fix it or report the failure; never hide it.
5. HONESTY. If the task cannot be done as asked (impossible, missing information, unsafe), say so plainly and why; do not fake it. Use `ask_the_user` only for real blockers.
6. After a tool error change your approach; do not repeat the same call. Do not create notes or progress files (tasks.md etc.) unless asked. Never print secrets.

### Final answer (short, plain)
Changed: files and what. Verified: command and its result. Not verified or left undone: anything else.

CurrentWorkingDir:[CWD]

[TOOLS_DEFINITIONS]

[TOOL_CALL_FORMAT]
"#;

const RESTATE_RULE: &str = "RESTATE FIRST. For a non-trivial task (several steps, ambiguous wording, or an existing project is named) call `restate_task` before any other tool, and wait for confirmation. Trivial tasks: just do them.";
const RESTATE_RULE_UNOFFERED: &str = "NO RESTATE STEP. Nobody confirms a restatement in this mode: work from the task as given, and say in your final answer which assumptions you made.";
const REVIEW_SENTENCE: &str = " For an item no command can prove, call `review_step`.";
const REVIEW_SENTENCE_UNOFFERED: &str = " Every item needs a `check` command that proves it.";
const ASK_SENTENCE: &str = "Use `ask_the_user` only for real blockers.";
const ASK_SENTENCE_UNOFFERED: &str =
    "Nobody can answer questions in this mode: report a real blocker in your final answer.";

/// The default template names `restate_task`, `review_step` and
/// `ask_the_user`. A mode that does not offer one of them (headless, the
/// Python and .NET profiles) gets the sentence rewritten, so the prompt never
/// tells the model to call a tool the request lacks. The result depends only
/// on the mode's tool list, so the prefix stays byte-stable within a mode, and
/// a mode that offers all three gets the template back unchanged.
pub fn adapt_to_offered_tools(template: &str, offered: &[String]) -> String {
    let offers = |name: &str| offered.iter().any(|tool| tool == name);
    let mut adapted = template.to_string();
    if !offers("restate_task") {
        adapted = adapted.replace(RESTATE_RULE, RESTATE_RULE_UNOFFERED);
    }
    if !offers("review_step") {
        adapted = adapted.replace(REVIEW_SENTENCE, REVIEW_SENTENCE_UNOFFERED);
    }
    if !offers("ask_the_user") {
        adapted = adapted.replace(ASK_SENTENCE, ASK_SENTENCE_UNOFFERED);
    }
    adapted
}

/// Appended after the prompt template in General mode so the plan survives
/// turns (the model's thinking is not replayed in history).
pub const PLANNING_GUIDANCE: &str = "# Planning\nFor any task with more than two steps, write a todo list with the `todowrite` tool before starting and update it as steps finish or change. Every other tool call takes a `todo_id` naming the item it serves; the harness appends a warning to the result when that id is missing, unknown, or already finished. The current list is shown in a <todos> block with the latest user message; use it to pick up where you left off instead of re-checking what you already verified.\nStatus `completed` is your claim; `verified` is set by the harness after the item's `check` passed or `review_step` approved it. Plan the checks from the task's acceptance criteria: a check cannot be changed once its item is in progress. When you finish an item, write its `notes`: the next item starts in a new session that sees only the task, the todo list and these notes. Put in what you found out, with exact names, file:line and values, so that it does not have to be looked up again.";

pub const TOOL_CALL_FORMAT_GEMMA4: &str = r#"# Tool call format
ALL tool call argument values that are strings MUST be wrapped in asymmetric markers:
  <|"|>your content here<|"|>
Strings inside those markers do not need escaping. Do NOT use <|'|> markers."#;

pub const TOOL_CALL_FORMAT_QWEN3: &str = r#"# Tool call format
Use standard JSON format for all tool call arguments. Do NOT wrap strings in any special markers."#;

pub const TOOL_CALL_FORMAT_NATIVE: &str = r#"# Native tool use
Use the provided API tools directly. Never print tool-call JSON or XML as text."#;

/// The tool-call-count rule appended to every tool-call format.
pub fn tool_call_count_guidance(config: &crate::config::Config) -> &'static str {
    if crate::tool_call_mode::allows_batches(config) {
        "You may call several tools in one assistant turn when they do not depend on each other; they run in order and you see all results together."
    } else {
        "Call at most one tool per assistant turn."
    }
}

const PYTHON_ONLY_GUIDANCE: &str = r#"# Python-only mode
Exactly one model tool is available: `python`. `lethetic_todo` is a host-backed module imported inside Python, not a second model tool.
Use `python` for computation, data inspection, and code execution. Interactive stdin is unavailable. For task tracking, use `import lethetic_todo`; `lethetic_todo.get()` returns `{"revision": N, "todos": [...]}`, and `lethetic_todo.set(todos, expected_revision=N)` atomically replaces the list. Read the current revision first and handle `lethetic_todo.RevisionConflict` instead of overwriting concurrent changes.
Python imports, variables, and the worker working directory persist only while the current worker lives. They reset on a new or loaded chat, cancellation, worker failure, explicit reset, execution-policy/backend change, and retained detach/resume. Host-backed `lethetic_todo` state persists independently.
Large Python results include bounded excerpts and worker-local output metadata. To inspect retained output, use `import lethetic_output` inside the same `python` tool. Set `artifact_id` to the exact quoted UUID string supplied with the result, never its numeric display-only cell number. `lethetic_output.info(artifact_id)` lists the captured sections; `lethetic_output.read(artifact_id, section, offset, limit)` returns a UTF-8 text chunk and `next_offset` (byte offsets; limit 1..65536). Start at zero and use the returned next_offset to continue; inspect the traceback/stderr tail for failures. Sections are `stdout`, `stderr`, `repr`, and `traceback`. The FIFO ring retains at most eight artifacts and 8 MiB in the current worker; capture limits may discard bytes, and eviction/reset raises KeyError. Old artifact IDs never identify output in a replacement worker. This module is not another tool and provides no host path or additional filesystem authority.
Do not request, invent, or emit calls to shell, file, web, sub-agent, `todowrite`, or other unavailable model tools."#;

const PYTHON_INVALID_GUIDANCE: &str = r#"The current Python execution policy is unresolved or invalid, so the runspace cannot execute. Do not call `python` until the host supplies a valid policy. Lethetic-managed package installation is unavailable."#;

const PYTHON_RETAINED_NONLOCAL_GUIDANCE: &str = r#"This is a retained Podman sandbox with public-only networking. Direct container networking is disabled; public HTTP/HTTPS package traffic is available only through Lethetic's constrained broker. Host, localhost, LAN, VPN/local routes, metadata, and special ranges remain blocked.
If a required distro tool is missing, invoke only `lethetic-pkg refresh` or `lethetic-pkg install NAME...` with fixed package names from a Python subprocess. Do not invoke `apt-get` directly and do not pass options, URLs, paths, repository changes, or shell syntax to `lethetic-pkg`.
The package layer persists for this chat for up to 14 days and the container is stopped between attachments. Python globals reset on detach/resume. Signed packages may run maintainer scripts as namespaced container-root and mutate this chat's retained package layer."#;

pub fn capability_guidance(config: &crate::config::Config) -> Option<String> {
    if config.tool_profile == crate::config::ToolProfile::DotnetOnly {
        Some(tools::dotnet::GUIDANCE.trim_end().to_string())
    } else {
        python_capability_guidance(config)
    }
}

pub fn python_capability_guidance(config: &crate::config::Config) -> Option<String> {
    use crate::config::{
        AccessMode, NetworkAccess, PythonExecutionTarget, SandboxBackend, ToolProfile,
    };

    if config.tool_profile != ToolProfile::PythonOnly {
        return None;
    }
    let mut guidance = PYTHON_ONLY_GUIDANCE.to_string();
    guidance.push_str("\n\n# Python execution policy\n");
    if config.python_mode_validation_error().is_some() {
        guidance.push_str(PYTHON_INVALID_GUIDANCE);
        return Some(guidance);
    }

    match config.python_runtime.target {
        Some(PythonExecutionTarget::Host) => {
            guidance.push_str(
                "Execution target: Host. Python runs directly as the Lethetic host user with the configured executable. Lethetic adds no filesystem or network sandbox and never falls back to another target or backend. Host permissions and policy determine workspace, network, subprocess, and ordinary package-operation access. Lethetic-managed package installation is unavailable in this mode.",
            );
        }
        Some(PythonExecutionTarget::Sandbox) => {
            let backend = match config.python_runtime.sandbox.backend {
                Some(SandboxBackend::Bubblewrap) => "Bubblewrap",
                Some(SandboxBackend::Podman) => "Podman",
                None => unreachable!("validated sandbox policy has a backend"),
            };
            let network = match config.python_runtime.sandbox.network {
                Some(NetworkAccess::None) => {
                    "Network policy: None; the worker has no external network access."
                }
                Some(NetworkAccess::Full) => {
                    "Network policy: Full; ordinary networking is available inside the selected sandbox."
                }
                Some(NetworkAccess::Nonlocal) => {
                    "Network policy: Public-only through Lethetic's constrained broker."
                }
                None => unreachable!("validated sandbox policy has a network mode"),
            };
            let workspace = match config.python_runtime.sandbox.workspace_access {
                Some(AccessMode::ReadOnly) => "read-only",
                Some(AccessMode::ReadWrite) => "read/write",
                None => unreachable!("validated sandbox policy has workspace access"),
            };
            guidance.push_str(&format!(
                "Execution target: Sandbox with the {backend} backend. Lethetic never falls back to Host, another backend, or another network policy. {network} The configured workspace is mounted {workspace}; {} additional path grant(s) are mounted with their configured access. ",
                config.python_runtime.sandbox.grants.len()
            ));
            if crate::config::is_exact_retained_nonlocal_python_policy(
                config.tool_profile,
                &config.python_runtime,
            ) {
                guidance.push_str(PYTHON_RETAINED_NONLOCAL_GUIDANCE);
            } else {
                if config.python_runtime.sandbox.backend == Some(SandboxBackend::Podman) {
                    guidance.push_str(
                        "This is a transient container: it exists only for the current worker and is removed when that worker resets or terminates. ",
                    );
                } else {
                    guidance.push_str(
                        "This is a transient sandbox process that exists only for the current worker. ",
                    );
                }
                guidance.push_str(
                    "Lethetic-managed package installation is unavailable in this mode. Ordinary package operations, if attempted from Python, remain subject to the selected network, workspace, and sandbox permissions and may be unavailable.",
                );
            }
        }
        None => unreachable!("validated Python-only policy has a target"),
    }
    Some(guidance)
}

pub const DEFAULT_COMPACTION_PROMPT: &str = r#"You are a session compactor. You receive a conversation log between a user and an AI coding agent.

Produce a concise but complete summary capturing:
- The user's original goal
- All files created or modified (exact paths)
- Key decisions and the reasoning behind them
- Current project state: what is done, what is pending or blocked
- Any important errors encountered and how they were resolved
- Context a developer would need to continue the work immediately

Rules:
- Begin writing the summary immediately. Do not plan, reason out loud, or explain your approach.
- Output ONLY the summary text. No preamble ("Here is...", "Summary:", "I will..."), no postamble.
- Be terse. Omit repetition and tool-call noise.
- Preserve exact file paths, function names, library names, and command lines.
- The summary must be significantly shorter than the original conversation.
"#;

pub struct SystemPromptManager {
    prompts_dir: PathBuf,
}

fn checked_prompt_file_name(name: &str) -> Result<String, String> {
    Ok(format!("{}.md", normalize_system_prompt_name(name)?))
}

impl Default for SystemPromptManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemPromptManager {
    pub fn new() -> Self {
        let root = crate::platform::lethetic_config_dir();
        let prompts_dir = root.join("prompts");
        #[cfg(target_os = "linux")]
        let root_ready = crate::platform::ensure_private_directory_durable(&root, 0o700).is_ok();
        #[cfg(not(target_os = "linux"))]
        let root_ready = fs::create_dir_all(&root).is_ok();
        if root_ready {
            let current = crate::platform::read_file_nofollow_bounded(
                &root,
                &["prompts"],
                "software_engineer.md",
                MAX_SYSTEM_PROMPT_FILE_BYTES,
            )
            .ok()
            .flatten();
            if current.as_deref() != Some(DEFAULT_PROMPT_TEMPLATE.as_bytes()) {
                let _ = crate::platform::atomic_write_nofollow(
                    &root,
                    &["prompts"],
                    "software_engineer.md",
                    DEFAULT_PROMPT_TEMPLATE.as_bytes(),
                    0o600,
                );
            }
            // Seed the compaction prompt once; users may edit it afterwards.
            let compaction = crate::platform::read_file_nofollow_bounded(
                &root,
                &["prompts"],
                "compaction.md",
                MAX_SYSTEM_PROMPT_FILE_BYTES,
            )
            .ok()
            .flatten();
            if compaction.is_none() {
                let _ = crate::platform::atomic_write_nofollow(
                    &root,
                    &["prompts"],
                    "compaction.md",
                    DEFAULT_COMPACTION_PROMPT.as_bytes(),
                    0o600,
                );
            }
        }

        Self { prompts_dir }
    }

    pub fn list_prompts(&self) -> Vec<String> {
        let mut prompts = Vec::new();
        let safe_directory = fs::symlink_metadata(&self.prompts_dir)
            .is_ok_and(|metadata| !metadata.file_type().is_symlink() && metadata.is_dir());
        if safe_directory && let Ok(entries) = fs::read_dir(&self.prompts_dir) {
            for entry in entries.filter_map(Result::ok) {
                if let Some(name) = entry.file_name().to_str()
                    && name.ends_with(".md")
                {
                    prompts.push(name.trim_end_matches(".md").to_string());
                }
            }
        }
        prompts.sort();
        prompts
    }

    pub fn prompt_exists_checked(&self, name: &str) -> Result<bool, String> {
        let file_name = checked_prompt_file_name(name)?;
        crate::platform::read_file_nofollow_bounded(
            &crate::platform::lethetic_config_dir(),
            &["prompts"],
            &file_name,
            MAX_SYSTEM_PROMPT_FILE_BYTES,
        )
        .map(|content| content.is_some())
        .map_err(|error| format!("could not inspect system prompt: {error}"))
    }

    pub fn load_prompt_checked(&self, name: &str) -> Result<Option<String>, String> {
        let file_name = checked_prompt_file_name(name)?;
        let content = crate::platform::read_file_nofollow_bounded(
            &crate::platform::lethetic_config_dir(),
            &["prompts"],
            &file_name,
            MAX_SYSTEM_PROMPT_FILE_BYTES,
        )
        .map_err(|error| format!("could not read system prompt: {error}"))?;
        content
            .map(|bytes| {
                String::from_utf8(bytes).map_err(|_| "system prompt is not valid UTF-8".to_string())
            })
            .transpose()
    }

    pub fn save_prompt_checked(
        &self,
        name: &str,
        content: &str,
        overwrite: bool,
    ) -> Result<(), String> {
        if content.len() > MAX_SYSTEM_PROMPT_FILE_BYTES {
            return Err(format!(
                "system prompt exceeds the {}-byte limit",
                MAX_SYSTEM_PROMPT_FILE_BYTES
            ));
        }
        let file_name = checked_prompt_file_name(name)?;
        let root = crate::platform::lethetic_config_dir();
        let result = if overwrite {
            crate::platform::atomic_write_nofollow(
                &root,
                &["prompts"],
                &file_name,
                content.as_bytes(),
                0o600,
            )
        } else {
            crate::platform::atomic_create_nofollow(
                &root,
                &["prompts"],
                &file_name,
                content.as_bytes(),
                0o600,
            )
        };
        result
            .map(|_| ())
            .map_err(|error| format!("could not save system prompt: {error}"))
    }

    pub fn load_prompt(&self, name: &str) -> Option<String> {
        let file_name = format!("{name}.md");
        crate::platform::read_file_nofollow_bounded(
            &crate::platform::lethetic_config_dir(),
            &["prompts"],
            &file_name,
            MAX_SYSTEM_PROMPT_FILE_BYTES,
        )
        .ok()
        .flatten()
        .and_then(|content| String::from_utf8(content).ok())
    }

    pub fn save_prompt(&self, name: &str, content: &str) -> std::io::Result<()> {
        if content.len() > MAX_SYSTEM_PROMPT_FILE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "system prompt is too large",
            ));
        }
        let file_name = format!("{name}.md");
        crate::platform::atomic_write_nofollow(
            &crate::platform::lethetic_config_dir(),
            &["prompts"],
            &file_name,
            content.as_bytes(),
            0o600,
        )
        .map(|_| ())
    }

    pub fn resolve_prompt(template: &str, cwd: &str, config: &crate::config::Config) -> String {
        let tool_declarations = tools::get_all_prompt_templates(config);
        let active_parser = config.active_parser();
        let tool_call_fmt = format!(
            "{}\n{}",
            if config.active_connection_kind().uses_native_tools() {
                TOOL_CALL_FORMAT_NATIVE
            } else {
                match active_parser {
                    "qwen3" | "default" | "generic" => TOOL_CALL_FORMAT_QWEN3,
                    _ => TOOL_CALL_FORMAT_GEMMA4,
                }
            },
            tool_call_count_guidance(config)
        );
        let offered = tools::offered_tool_names(config, tools::ToolSurface::Interactive);
        let resolved = adapt_to_offered_tools(template, &offered)
            .replace("[TOOLS_DEFINITIONS]", &tool_declarations)
            .replace("[CWD]", cwd)
            .replace("[TOOL_CALL_FORMAT]", &tool_call_fmt);
        match capability_guidance(config) {
            Some(guidance) => format!("{resolved}\n\n{guidance}"),
            None if config.tool_profile == crate::config::ToolProfile::General => {
                format!("{resolved}\n\n{PLANNING_GUIDANCE}")
            }
            None => resolved,
        }
    }
}

const CONTRACT_START: &str = "\n\n<!-- lethetic-contract:start -->\n";
const CONTRACT_END: &str = "\n<!-- lethetic-contract:end -->";

/// Pin a confirmed task contract in the system prompt (replacing any earlier
/// one). It goes before a persona block when there is one, so persona
/// replacement keeps working.
pub fn with_contract_section(base: &str, contract: &str) -> String {
    const START: &str = CONTRACT_START;
    const END: &str = CONTRACT_END;
    let mut base = base.to_string();
    if let Some(start) = base.find(START)
        && let Some(end) = base[start..].find(END)
    {
        base.replace_range(start..start + end + END.len(), "");
    }
    let block = format!("{START}{contract}{END}");
    match base.find("\n\n<!-- lethetic-persona:start -->\n") {
        Some(at) => {
            base.insert_str(at, &block);
            base
        }
        None => format!("{base}{block}"),
    }
}

/// The contract pinned by [`with_contract_section`].
pub fn contract_section(base: &str) -> Option<&str> {
    let (_, rest) = base.split_once(CONTRACT_START)?;
    rest.split_once(CONTRACT_END).map(|(contract, _)| contract)
}

/// The web client's optional narration is a separate, replaceable system section.
/// Empty removes it; the caller preserves the base prompt for clients omitting it.
pub fn with_persona_section(base: &str, section: &str) -> String {
    const START: &str = "\n\n<!-- lethetic-persona:start -->\n";
    const END: &str = "\n<!-- lethetic-persona:end -->";
    let base = if base.ends_with(END) {
        base.rfind(START).map_or(base, |start| &base[..start])
    } else {
        base
    };
    if section.is_empty() {
        base.to_owned()
    } else {
        format!("{base}{START}{section}{END}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_output_guidance_uses_artifact_identity_not_cell_numbers() {
        assert!(PYTHON_ONLY_GUIDANCE.contains("Exactly one model tool is available: `python`"));
        assert!(PYTHON_ONLY_GUIDANCE.contains("exact quoted UUID string"));
        assert!(PYTHON_ONLY_GUIDANCE.contains("lethetic_output.info(artifact_id)"));
        assert!(
            PYTHON_ONLY_GUIDANCE
                .contains("lethetic_output.read(artifact_id, section, offset, limit)")
        );
        assert!(!PYTHON_ONLY_GUIDANCE.contains("lethetic_output.info(cell)"));
        assert!(!PYTHON_ONLY_GUIDANCE.contains("lethetic_output.read(cell,"));
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn the_prompt_only_names_tools_the_mode_offers() {
        let config = crate::config::Config::default();
        let template = DEFAULT_PROMPT_TEMPLATE;
        // Interactive offers all three: the template is unchanged.
        let interactive = tools::offered_tool_names(&config, tools::ToolSurface::Interactive);
        assert_eq!(adapt_to_offered_tools(template, &interactive), template);

        let headless_tools = tools::offered_tool_names(&config, tools::ToolSurface::Headless);
        let headless = adapt_to_offered_tools(template, &headless_tools);
        for name in ["restate_task", "review_step", "ask_the_user"] {
            assert!(!headless_tools.iter().any(|tool| tool == name));
            assert!(!headless.contains(name), "headless prompt names {name}");
        }
        // Deterministic: the same mode always yields the same bytes.
        assert_eq!(headless, adapt_to_offered_tools(template, &headless_tools));
        assert!(template.contains(RESTATE_RULE));
        assert!(template.contains(REVIEW_SENTENCE));
        assert!(template.contains(ASK_SENTENCE));

        // Python-only offers just `python`.
        let python = adapt_to_offered_tools(template, &names(&["python"]));
        assert!(!python.contains("restate_task") && !python.contains("review_step"));
    }

    #[test]
    fn headless_declares_exactly_the_tools_it_offers() {
        let config = crate::config::Config::default();
        let declared =
            tools::get_prompt_templates_for_surface(&config, tools::ToolSurface::Headless);
        for name in [
            "restate_task",
            "background_task",
            "task",
            "ask_the_user",
            "review_step",
        ] {
            assert!(
                !declared.contains(&format!("\"name\": \"{name}\"")),
                "headless prompt declares {name}"
            );
        }
        assert!(declared.contains("\"name\": \"todowrite\""));
        for name in ["restate_task", "ask_the_user", "review_step"] {
            assert!(
                !declared.contains(name),
                "a headless declaration mentions {name}"
            );
        }
    }

    #[test]
    fn remote_prompt_names_are_single_safe_basenames() {
        assert_eq!(normalize_system_prompt_name(" Demo_1 ").unwrap(), "Demo_1");
        for invalid in [
            "",
            "../escape",
            "nested/name",
            "name.md",
            "line\nbreak",
            "é",
        ] {
            assert!(
                normalize_system_prompt_name(invalid).is_err(),
                "{invalid:?}"
            );
        }
    }
}

#[cfg(test)]
mod persona_tests {
    use super::with_persona_section;
    #[test]
    fn changing_or_disabling_narration_preserves_the_base_prompt_exactly() {
        let base = "Keep my instructions, JSON formats, and trailing spaces.  ";
        let first = with_persona_section(base, "Sassy");
        let next = with_persona_section(&first, "HAL");
        assert!(!next.contains("Sassy"));
        assert_eq!(next.matches("<!-- lethetic-persona:start -->").count(), 1);
        assert_eq!(with_persona_section(&next, ""), base);
        assert_eq!(with_persona_section(base, ""), base);
    }
}
