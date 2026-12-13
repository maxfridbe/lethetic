use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::client::{
    StreamEvent, trigger_llm_request_with_surface_and_start_hook_and_settlement_fallback,
};
use crate::config::Config;
use crate::context::{ContextManager, ToolCall};
use crate::parser::{self, StreamParser};
use crate::system_prompt::SystemPromptManager;
use crate::tools;

struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

struct HeadlessRequest {
    tx: mpsc::UnboundedSender<StreamEvent>,
    settlement_fallback: Option<mpsc::UnboundedSender<StreamEvent>>,
    cancellation_token: CancellationToken,
    session_dir: Option<String>,
    request_started_hook: Option<RequestAccountingHook>,
}

fn trigger_headless_request(
    client: reqwest::Client,
    config: Config,
    context: &ContextManager,
    options: HeadlessRequest,
) -> Result<String, String> {
    let HeadlessRequest {
        tx,
        settlement_fallback,
        cancellation_token,
        session_dir,
        request_started_hook,
    } = options;

    trigger_llm_request_with_surface_and_start_hook_and_settlement_fallback(
        crate::client::RequestExecution {
            client,
            tx,
            token: cancellation_token,
            is_debug: false,
            session_dir,
            tool_surface: tools::ToolSurface::Headless,
        },
        config,
        context,
        settlement_fallback,
        request_started_hook,
    )
}

fn find_legacy_text_tool_call(
    config: &Config,
    text: &str,
    is_final: bool,
) -> Option<parser::ToolCallParseResult> {
    if config.active_connection_kind().uses_native_tools() {
        None
    } else if crate::tool_call_mode::allows_batches(config) {
        parser::find_tool_calls(text, is_final).map(|found| {
            found.map(|(calls, end)| (crate::tool_call_mode::with_unique_ids(calls), end))
        })
    } else {
        parser::find_tool_call(text, is_final)
            .map(|found| found.map(|(call, end)| (vec![call], end)))
    }
}

async fn forward_nested_tool_events(
    mut tool_rx: mpsc::UnboundedReceiver<StreamEvent>,
    local_tx: mpsc::UnboundedSender<StreamEvent>,
    progress_tx: Option<mpsc::UnboundedSender<StreamEvent>>,
) {
    while let Some(event) = tool_rx.recv().await {
        match event {
            StreamEvent::RequestStarted(_) | StreamEvent::RequestFinished(_) => {
                if let Some(progress) = &progress_tx {
                    let _ = progress.send(event.clone());
                }
                let _ = local_tx.send(event);
            }
            _ => {
                if let Some(progress) = &progress_tx {
                    let _ = progress.send(event);
                } else {
                    let _ = local_tx.send(event);
                }
            }
        }
    }
}

fn mark_pending_python_audits(
    pending: &Option<(Vec<ToolCall>, Option<Vec<serde_json::Value>>)>,
    tool_runtime: &crate::tool_runtime::ToolRuntime,
    status: crate::python::notebook::NotebookAttemptStatus,
    message: &str,
) -> Result<(), String> {
    if let Some((calls, _)) = pending {
        for call in calls {
            if call.function.name == "python" {
                tool_runtime.mark_python_audit_status(
                    call.provider_id.as_deref().unwrap_or(&call.id),
                    status,
                    Some(message),
                )?;
            }
        }
    }
    Ok(())
}

struct ToolBatch<'a> {
    calls: Vec<ToolCall>,
    assistant_content: &'a str,
    provider_content: Option<Vec<serde_json::Value>>,
    assistant_already_checkpointed: bool,
}

struct ToolExecutionContext<'a> {
    context: &'a mut ContextManager,
    current_dir: &'a mut String,
    client: &'a reqwest::Client,
    config: &'a Config,
    print_output: bool,
    tx: &'a mpsc::UnboundedSender<StreamEvent>,
    progress_tx: &'a Option<mpsc::UnboundedSender<StreamEvent>>,
    cancellation_token: CancellationToken,
    tool_runtime: &'a crate::tool_runtime::ToolRuntime,
    result_root: &'a Path,
    session_directory: Option<&'a Path>,
    request_hook: &'a Option<RequestAccountingHook>,
    transcript_hook: &'a Option<TranscriptHook>,
    repeat_guard: &'a mut crate::repeat_guard::RepeatGuard,
}

async fn execute_tool_calls(
    batch: ToolBatch<'_>,
    options: ToolExecutionContext<'_>,
) -> Result<(), String> {
    let ToolExecutionContext {
        context,
        current_dir,
        client,
        config,
        print_output,
        tx,
        progress_tx,
        cancellation_token,
        tool_runtime,
        result_root,
        session_directory,
        request_hook,
        transcript_hook,
        repeat_guard,
    } = options;

    let ToolBatch {
        calls,
        assistant_content,
        provider_content,
        assistant_already_checkpointed,
    } = batch;

    context.add_assistant_tool_call_with_provider(
        assistant_content,
        calls.clone(),
        provider_content,
    );
    if !assistant_already_checkpointed && let Some(hook) = transcript_hook {
        hook(
            context.get_messages(),
            TranscriptStage::Intermediate,
            None,
            &[],
        )?;
    }

    if calls.len() > 1 && !crate::tool_call_mode::allows_batches(config) {
        let reason = format!(
            "Provider returned {} tool calls in one turn; Headless mode requires exactly one and rejected the entire batch.",
            calls.len()
        );
        let mut tool_events = Vec::with_capacity(calls.len());
        for call in &calls {
            let mut result = format!("ERROR: {reason}");
            if call.function.name == "python" {
                let audit_id = call.provider_id.as_deref().unwrap_or(&call.id);
                let begin = tool_runtime.begin_python_audit_attempt(
                    session_directory,
                    config,
                    audit_id,
                    call.function.arguments["code"].as_str().unwrap_or(""),
                    call.function.arguments["description"]
                        .as_str()
                        .unwrap_or("Python cell"),
                    current_dir,
                );
                if let Some(path) = tool_runtime.take_python_notebook_notice() {
                    if let Some(progress) = progress_tx {
                        let _ = progress.send(StreamEvent::PythonNotebookNotice(path));
                    } else {
                        let _ = tx.send(StreamEvent::PythonNotebookNotice(path));
                    }
                }
                let audit = begin.and_then(|_| {
                    tool_runtime.mark_python_audit_status(
                        audit_id,
                        crate::python::notebook::NotebookAttemptStatus::Denied,
                        Some(
                            "Provider returned multiple tool calls; the entire batch was rejected.",
                        ),
                    )
                });
                if let Err(error) = audit {
                    result.push_str(&format!(
                        " The notebook rejection checkpoint also failed: {error}"
                    ));
                }
            }
            tool_events.push(ToolTranscriptEvent::new(call, result.clone(), true));
            context.add_tool_message_with_status(
                call.id.clone(),
                &call.function.name,
                &result,
                true,
            );
        }
        if let Some(hook) = transcript_hook {
            hook(
                context.get_messages(),
                TranscriptStage::Intermediate,
                None,
                &tool_events,
            )?;
        }
        return Ok(());
    }

    for call in calls {
        if call.function.name == "python"
            && print_output
            && let Some(display) =
                crate::python::display::PythonCallDisplay::from_arguments(&call.function.arguments)
        {
            print!("\r{:60}\r", "");
            println!("{}", display.plain_text(false));
        }
        let mut arguments = call.function.arguments.clone();
        let audit_call_id = if call.function.name == "python" {
            let source = call.function.arguments["code"].as_str().unwrap_or("");
            let description = call.function.arguments["description"]
                .as_str()
                .unwrap_or("Python cell");
            let audit_call_id = call.provider_id.clone().unwrap_or_else(|| call.id.clone());
            tool_runtime.begin_python_audit_attempt(
                session_directory,
                config,
                &audit_call_id,
                source,
                description,
                current_dir,
            )?;
            if let Some(path) = tool_runtime.take_python_notebook_notice() {
                if let Some(progress) = progress_tx {
                    let _ = progress.send(StreamEvent::PythonNotebookNotice(path));
                } else {
                    let _ = tx.send(StreamEvent::PythonNotebookNotice(path));
                }
            }
            Some(audit_call_id)
        } else {
            None
        };
        if let Some(admission_error) =
            tools::tool_admission_error(config, tools::ToolSurface::Headless, &call.function.name)
        {
            let mut message = format!("ERROR: {admission_error}");
            if let Some(audit_call_id) = audit_call_id.as_deref()
                && let Err(error) = tool_runtime.mark_python_audit_status(
                    audit_call_id,
                    crate::python::notebook::NotebookAttemptStatus::Denied,
                    Some("Python dispatch was rejected by the active headless tool policy."),
                )
            {
                message.push_str(&format!(
                    " The notebook rejection checkpoint also failed: {error}"
                ));
            }
            let tool_event = ToolTranscriptEvent::new(&call, message.clone(), true);
            context.add_tool_message_with_status(
                call.id.clone(),
                &call.function.name,
                &message,
                true,
            );
            if let Some(hook) = transcript_hook {
                hook(
                    context.get_messages(),
                    TranscriptStage::Intermediate,
                    None,
                    std::slice::from_ref(&tool_event),
                )?;
            }
            continue;
        }
        if call.function.name != "python"
            && let Some(refusal) =
                repeat_guard.refuse(&call.function.name, &call.function.arguments)
        {
            let tool_event = ToolTranscriptEvent::new(&call, refusal.message.clone(), true);
            context.add_tool_message_with_status(
                call.id.clone(),
                &call.function.name,
                &refusal.message,
                true,
            );
            if let Some(hook) = transcript_hook {
                hook(
                    context.get_messages(),
                    TranscriptStage::Intermediate,
                    None,
                    std::slice::from_ref(&tool_event),
                )?;
            }
            if refusal.stop {
                return Err(format!(
                    "stopped: the model keeps repeating the same {} call although its result does not change",
                    call.function.name
                ));
            }
            continue;
        }
        if call.function.name == "python" {
            let audit_call_id = audit_call_id.expect("Python audit ID was initialized");
            let validation = tools::python::validate_arguments(&call.function.arguments);
            if let Err(argument_error) = validation {
                let message = format!("Malformed Python tool call: {argument_error}.");
                tool_runtime.mark_python_audit_status(
                    &audit_call_id,
                    crate::python::notebook::NotebookAttemptStatus::Denied,
                    Some(&message),
                )?;
                let result = format!("ERROR: {message}");
                let tool_event = ToolTranscriptEvent::new(&call, result.clone(), true);
                context.add_tool_message_with_status(
                    call.id.clone(),
                    &call.function.name,
                    &result,
                    true,
                );
                if let Some(hook) = transcript_hook {
                    hook(
                        context.get_messages(),
                        TranscriptStage::Intermediate,
                        None,
                        std::slice::from_ref(&tool_event),
                    )?;
                }
                continue;
            }
            tool_runtime.mark_python_audit_status(
                &audit_call_id,
                crate::python::notebook::NotebookAttemptStatus::Approved,
                None,
            )?;
            arguments
                .as_object_mut()
                .expect("validated Python arguments are an object")
                .insert(
                    tools::INTERNAL_TOOL_CALL_ID_KEY.to_string(),
                    serde_json::Value::String(audit_call_id),
                );
        }
        let (tool_tx, tool_rx) = mpsc::unbounded_channel();
        let local_tx = tx.clone();
        let progress = progress_tx.clone();
        let forwarder = tokio::spawn(forward_nested_tool_events(tool_rx, local_tx, progress));
        let execution = tools::execute_with_runtime_and_request_hook(
            tool_runtime,
            &call.function.name,
            &arguments,
            crate::tools::ToolContext {
                cwd: current_dir,
                cancellation_token: cancellation_token.clone(),
                tx: tool_tx,
                client,
                config,
            },
            request_hook.clone(),
        )
        .await;
        forwarder
            .await
            .map_err(|error| format!("nested tool accounting forwarder failed: {error}"))?;
        let presented = tools::present_tool_execution_in(result_root, &call.id, execution);
        repeat_guard.record(
            &call.function.name,
            &call.function.arguments,
            &presented.context,
            presented.is_error,
        );
        let tool_event = ToolTranscriptEvent::new(&call, presented.ui, presented.is_error);
        *current_dir = presented.cwd;
        context.add_tool_message_with_status(
            call.id.clone(),
            &call.function.name,
            &presented.context,
            presented.is_error,
        );
        if let Some(hook) = transcript_hook {
            hook(
                context.get_messages(),
                TranscriptStage::Intermediate,
                None,
                std::slice::from_ref(&tool_event),
            )?;
        }
    }

    context.set_cwd(current_dir.clone());
    if !config.reviewer {
        refresh_todo_summary(
            context,
            &[tool_runtime.workspace_root(), Path::new(current_dir)],
        );
    }
    Ok(())
}

/// Gives the agent the shared todo list, as the interactive session has it:
/// every tool call must name the item it serves.
fn refresh_todo_summary(context: &mut ContextManager, roots: &[&Path]) {
    for root in roots {
        if let Ok(snapshot) = crate::todo_store::TodoStore::open(root).and_then(|store| store.get())
            && (!snapshot.todos.is_empty() || snapshot.revision > 0)
        {
            context.set_todo_summary(crate::app::render_todo_context(&snapshot));
            return;
        }
    }
    context.set_todo_summary(None);
}

/// A pending or in-progress item in the shared todo list under any of the roots.
fn open_todos(roots: &[&Path]) -> bool {
    roots.iter().any(|root| {
        crate::todo_store::TodoStore::open(root)
            .and_then(|store| store.get())
            .is_ok_and(|snapshot| crate::auto_continue::has_open_todos(&snapshot))
    })
}

#[derive(Debug, Clone)]
pub struct AgentRun {
    pub text: String,
    pub requests: Vec<crate::accounting::ProviderRequestAccounting>,
    pub messages: Vec<crate::context::Message>,
}

impl AgentRun {
    pub fn total_usage(&self) -> crate::accounting::Usage {
        self.requests.iter().map(|request| request.usage).fold(
            crate::accounting::Usage {
                breakdown_complete: true,
                ..crate::accounting::Usage::default()
            },
            crate::accounting::Usage::saturating_add,
        )
    }
}

/// Run a self-contained agent loop with the given prompt.
///
/// If `progress_tx` is Some, ToolProgress events from tool execution are
/// forwarded so the parent TUI session can show sub-agent activity.
/// Returns the final assistant text response.
pub async fn run_agent(
    prompt: String,
    client: &reqwest::Client,
    config: &Config,
    print_output: bool,
    progress_tx: Option<mpsc::UnboundedSender<StreamEvent>>,
) -> Result<String, String> {
    run_agent_accounted(prompt, client, config, print_output, progress_tx)
        .await
        .map(|run| run.text)
}

pub type RequestAccountingHook = crate::client::RequestStartedHook;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranscriptStage {
    Intermediate,
    Final,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolTranscriptEvent {
    pub projection_id: String,
    pub call: ToolCall,
    pub ui: String,
    pub is_error: bool,
}

impl ToolTranscriptEvent {
    fn new(call: &ToolCall, ui: String, is_error: bool) -> Self {
        Self {
            projection_id: format!("headless-tool-{}", uuid::Uuid::new_v4()),
            call: call.clone(),
            ui,
            is_error,
        }
    }
}

pub type TranscriptHook = Arc<
    dyn Fn(
            &[crate::context::Message],
            TranscriptStage,
            Option<&str>,
            &[ToolTranscriptEvent],
        ) -> Result<(), String>
        + Send
        + Sync,
>;

pub async fn run_agent_accounted(
    prompt: String,
    client: &reqwest::Client,
    config: &Config,
    print_output: bool,
    progress_tx: Option<mpsc::UnboundedSender<StreamEvent>>,
) -> Result<AgentRun, String> {
    run_agent_accounted_with_cancellation(prompt, client, config, print_output, progress_tx, None)
        .await
}

pub async fn run_agent_accounted_with_cancellation(
    prompt: String,
    client: &reqwest::Client,
    config: &Config,
    print_output: bool,
    progress_tx: Option<mpsc::UnboundedSender<StreamEvent>>,
    cancellation: Option<CancellationToken>,
) -> Result<AgentRun, String> {
    run_agent_accounted_with_cancellation_and_hook(
        prompt,
        client,
        config,
        print_output,
        progress_tx,
        cancellation,
        None,
    )
    .await
}

pub async fn run_agent_accounted_with_cancellation_and_hook(
    prompt: String,
    client: &reqwest::Client,
    config: &Config,
    print_output: bool,
    progress_tx: Option<mpsc::UnboundedSender<StreamEvent>>,
    cancellation: Option<CancellationToken>,
    request_hook: Option<RequestAccountingHook>,
) -> Result<AgentRun, String> {
    let workspace = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let tool_runtime = crate::tool_runtime::ToolRuntime::headless(workspace.clone());
    run_agent_accounted_with_runtime(
        prompt,
        client,
        config,
        AgentRunOptions {
            print_output,
            progress_tx,
            workspace,
            initial_messages: Vec::new(),
            add_initial_user_message: true,
            session_dir: None,
            request_hook,
            transcript_hook: None,
            cancellation,
        },
        &tool_runtime,
    )
    .await
}

/// Session context, accounting hooks, and output policy for a headless run.
pub struct AgentRunOptions {
    pub print_output: bool,
    pub progress_tx: Option<mpsc::UnboundedSender<StreamEvent>>,
    pub workspace: PathBuf,
    pub initial_messages: Vec<crate::context::Message>,
    pub add_initial_user_message: bool,
    pub session_dir: Option<String>,
    pub request_hook: Option<RequestAccountingHook>,
    pub transcript_hook: Option<TranscriptHook>,
    pub cancellation: Option<CancellationToken>,
}

pub async fn run_agent_accounted_with_runtime(
    prompt: String,
    client: &reqwest::Client,
    config: &Config,
    options: AgentRunOptions,
    tool_runtime: &crate::tool_runtime::ToolRuntime,
) -> Result<AgentRun, String> {
    let AgentRunOptions {
        print_output,
        progress_tx,
        workspace,
        initial_messages,
        add_initial_user_message,
        session_dir,
        request_hook,
        transcript_hook,
        cancellation,
    } = options;

    if tool_runtime.surface() != tools::ToolSurface::Headless {
        return Err("Headless agent requires a Headless tool runtime".to_string());
    }
    if let Some(error) = config.python_mode_validation_error() {
        return Err(format!("Invalid Python-only policy: {error}"));
    }
    let workspace = workspace.canonicalize().unwrap_or(workspace);
    let cwd = workspace.to_string_lossy().into_owned();
    if matches!(
        config.tool_profile,
        crate::config::ToolProfile::PythonOnly | crate::config::ToolProfile::DotnetOnly
    ) {
        let isolated;
        let runtime_config = if config.tool_profile == crate::config::ToolProfile::DotnetOnly {
            isolated = crate::dotnet::isolated_config(config);
            &isolated
        } else {
            config
        };
        tool_runtime
            .ensure_ready(runtime_config, &workspace)
            .await
            .map_err(|error| {
                if config.tool_profile == crate::config::ToolProfile::DotnetOnly {
                    format!("Isolated .NET runtime is unavailable: {error}. Build its image from the repository root: podman build -t {} runtime/dotnet. No host fallback is available.", crate::dotnet::IMAGE)
                } else {
                    format!("Python-only runtime is unavailable: {error}")
                }
            })?;
        while let Some(notice) = tool_runtime.take_python_runtime_notice() {
            if print_output {
                println!("{}", notice.render());
            }
            if let Some(progress_tx) = &progress_tx {
                let _ = progress_tx.send(StreamEvent::PythonRuntimeNotice(notice));
            }
        }
    }

    // Build a system prompt without task/ask_the_user so a sub-agent cannot
    // recursively spawn another sub-agent or pause for interactive input.
    let spm = SystemPromptManager::new();
    let template = if config.reviewer {
        crate::step_verify::REVIEW_SYSTEM_PROMPT.to_string()
    } else {
        spm.load_prompt("software_engineer")
            .unwrap_or_else(|| crate::system_prompt::DEFAULT_PROMPT_TEMPLATE.to_string())
    };
    let tool_declarations =
        tools::get_prompt_templates_for_surface(config, tools::ToolSurface::Headless);
    let tool_call_format = format!(
        "{}\n{}",
        if config.active_connection_kind().uses_native_tools() {
            crate::system_prompt::TOOL_CALL_FORMAT_NATIVE
        } else {
            match config.active_parser() {
                "qwen3" | "default" | "generic" => crate::system_prompt::TOOL_CALL_FORMAT_QWEN3,
                _ => crate::system_prompt::TOOL_CALL_FORMAT_GEMMA4,
            }
        },
        crate::system_prompt::tool_call_count_guidance(config)
    );
    let offered = tools::offered_tool_names(config, tools::ToolSurface::Headless);
    let mut resolved = crate::system_prompt::adapt_to_offered_tools(&template, &offered)
        .replace("[TOOLS_DEFINITIONS]", &tool_declarations)
        .replace("[CWD]", &cwd)
        .replace("[TOOL_CALL_FORMAT]", &tool_call_format);
    if !config.reviewer
        && let Some(guidance) = crate::system_prompt::capability_guidance(config)
    {
        resolved.push_str("\n\n");
        resolved.push_str(&guidance);
    }

    let mut context = ContextManager::new(config.input_token_budget(), Some(resolved));
    context.set_compact_target_tokens(config.compact_target_tokens());
    context.set_replay_thinking(config.replay_thinking());
    if let Some(mode) = config.context_mode {
        context.mode = mode;
    }
    if !initial_messages.is_empty() {
        context.set_messages(initial_messages);
    }
    context.set_cwd(cwd.clone());
    if !config.reviewer {
        refresh_todo_summary(
            &mut context,
            &[tool_runtime.workspace_root(), Path::new(&cwd)],
        );
    }
    if add_initial_user_message {
        context.add_message("user", &prompt);
        if let Some(hook) = &transcript_hook {
            hook(
                context.get_messages(),
                TranscriptStage::Intermediate,
                None,
                &[],
            )?;
        }
    }

    let mut parser =
        StreamParser::with_mode(crate::parser::ParserMode::from(config.active_parser()));
    let mut current_dir = cwd;
    let mut full_response = String::new();
    let mut retry_attempts = 0_u32;
    let mut pending_structured: Option<(Vec<ToolCall>, Option<Vec<serde_json::Value>>)> = None;
    let mut requests = Vec::new();
    let mut auto_continue = crate::auto_continue::Counter::default();
    let mut repeat_guard = crate::repeat_guard::RepeatGuard::default();

    let (tx, mut rx) = mpsc::unbounded_channel::<StreamEvent>();
    let mut last_intermediate_checkpoint: Option<std::time::Instant> = None;
    let run_cancellation = cancellation.unwrap_or_default();
    let _cancel_on_drop = CancelOnDrop(run_cancellation.clone());
    let mut cancellation_token = run_cancellation.child_token();

    let mut active_request_id = trigger_headless_request(
        client.clone(),
        config.clone(),
        &context,
        HeadlessRequest {
            tx: tx.clone(),
            settlement_fallback: progress_tx.clone(),
            cancellation_token: cancellation_token.clone(),
            session_dir: session_dir.clone(),
            request_started_hook: request_hook.clone(),
        },
    )?;

    loop {
        match rx.recv().await {
            Some(StreamEvent::Chunk(chunk)) => {
                full_response.push_str(&chunk);
                parser.parse_chunk(&chunk);
                // Each checkpoint rewrites the whole durable session; per chunk it
                // throttled streaming to the disk's fsync rate. The terminal
                // request checkpoint stores the complete reply.
                if let Some(hook) = &transcript_hook
                    && last_intermediate_checkpoint.is_none_or(|last: std::time::Instant| {
                        last.elapsed() >= crate::app::PARTIAL_CHECKPOINT_INTERVAL
                    })
                {
                    last_intermediate_checkpoint = Some(std::time::Instant::now());
                    let mut checkpoint = context.get_messages().to_vec();
                    checkpoint.push(crate::context::Message {
                        role: "assistant".to_string(),
                        content: full_response.clone(),
                        tool_calls: None,
                        provider_content: None,
                        tool_result_is_error: false,
                    });
                    hook(
                        &checkpoint,
                        TranscriptStage::Intermediate,
                        Some(&active_request_id),
                        &[],
                    )?;
                }
                if print_output {
                    print!("{}", chunk);
                    let _ = std::io::Write::flush(&mut std::io::stdout());
                }
            }
            Some(StreamEvent::ToolCalls {
                calls,
                provider_content,
            }) => {
                for call in &calls {
                    if call.function.name != "python" {
                        continue;
                    }
                    tool_runtime.begin_python_audit_attempt(
                        session_dir.as_deref().map(Path::new),
                        config,
                        call.provider_id.as_deref().unwrap_or(&call.id),
                        call.function.arguments["code"].as_str().unwrap_or(""),
                        call.function.arguments["description"]
                            .as_str()
                            .unwrap_or("Python cell"),
                        &current_dir,
                    )?;
                    if let Some(path) = tool_runtime.take_python_notebook_notice() {
                        if let Some(progress) = &progress_tx {
                            let _ = progress.send(StreamEvent::PythonNotebookNotice(path));
                        } else {
                            let _ = tx.send(StreamEvent::PythonNotebookNotice(path));
                        }
                    }
                }
                pending_structured = Some((calls, provider_content));
            }
            Some(StreamEvent::ToolProgress(message)) => {
                if print_output {
                    print!("\r[…] {}          ", message.replace('\n', " | "));
                    let _ = std::io::Write::flush(&mut std::io::stdout());
                }
                if let Some(progress_tx) = &progress_tx {
                    let _ = progress_tx.send(StreamEvent::ToolProgress(message));
                }
            }
            Some(StreamEvent::TodoUpdated(snapshot)) => {
                if print_output {
                    print!("\r{:60}\r", "");
                    println!(
                        "Todo list refreshed via lethetic_todo: {} task(s) (revision {})",
                        snapshot.todos.len(),
                        snapshot.revision
                    );
                }
                if let Some(progress_tx) = &progress_tx {
                    let _ = progress_tx.send(StreamEvent::TodoUpdated(snapshot));
                }
            }
            Some(StreamEvent::PythonRuntimeNotice(notice)) => {
                if print_output {
                    print!("\r{:60}\r", "");
                    println!("{}", notice.render());
                }
                if let Some(progress_tx) = &progress_tx {
                    let _ = progress_tx.send(StreamEvent::PythonRuntimeNotice(notice));
                }
            }
            Some(StreamEvent::PythonNotebookNotice(path)) => {
                if print_output {
                    print!("\r{:60}\r", "");
                    println!("Python notebook audit: {}", path.display());
                }
                if let Some(progress_tx) = &progress_tx {
                    let _ = progress_tx.send(StreamEvent::PythonNotebookNotice(path));
                }
            }
            Some(StreamEvent::UsageUpdate { .. }) => {}
            Some(StreamEvent::RequestStarted(_)) => {}
            Some(StreamEvent::RequestFinished(request)) => {
                requests.push(request);
            }
            Some(StreamEvent::Done {
                provider_content, ..
            }) => {
                retry_attempts = 0;
                if print_output {
                    print!("\r{:60}\r", "");
                }

                if let Some((calls, call_provider_content)) = pending_structured.take() {
                    auto_continue.reset();
                    execute_tool_calls(
                        ToolBatch {
                            calls,
                            assistant_content: &full_response,
                            provider_content: call_provider_content.or(provider_content),
                            assistant_already_checkpointed: request_hook.is_some(),
                        },
                        ToolExecutionContext {
                            context: &mut context,
                            current_dir: &mut current_dir,
                            client,
                            config,
                            print_output,
                            tx: &tx,
                            progress_tx: &progress_tx,
                            cancellation_token: cancellation_token.clone(),
                            tool_runtime,
                            result_root: &workspace,
                            session_directory: session_dir.as_deref().map(Path::new),
                            request_hook: &request_hook,
                            transcript_hook: &transcript_hook,
                            repeat_guard: &mut repeat_guard,
                        },
                    )
                    .await?;
                    full_response.clear();
                    parser.reset();
                    cancellation_token = run_cancellation.child_token();
                    active_request_id = trigger_headless_request(
                        client.clone(),
                        config.clone(),
                        &context,
                        HeadlessRequest {
                            tx: tx.clone(),
                            settlement_fallback: progress_tx.clone(),
                            cancellation_token: cancellation_token.clone(),
                            session_dir: session_dir.clone(),
                            request_started_hook: request_hook.clone(),
                        },
                    )?;
                    continue;
                }

                match find_legacy_text_tool_call(config, &full_response, true) {
                    Some(Ok((calls, _))) => {
                        auto_continue.reset();
                        execute_tool_calls(
                            ToolBatch {
                                calls,
                                assistant_content: &full_response,
                                provider_content: None,
                                assistant_already_checkpointed: false,
                            },
                            ToolExecutionContext {
                                context: &mut context,
                                current_dir: &mut current_dir,
                                client,
                                config,
                                print_output,
                                tx: &tx,
                                progress_tx: &progress_tx,
                                cancellation_token: cancellation_token.clone(),
                                tool_runtime,
                                result_root: &workspace,
                                session_directory: session_dir.as_deref().map(Path::new),
                                request_hook: &request_hook,
                                transcript_hook: &transcript_hook,
                                repeat_guard: &mut repeat_guard,
                            },
                        )
                        .await?;
                        full_response.clear();
                        parser.reset();
                        cancellation_token = run_cancellation.child_token();
                        active_request_id = trigger_headless_request(
                            client.clone(),
                            config.clone(),
                            &context,
                            HeadlessRequest {
                                tx: tx.clone(),
                                settlement_fallback: progress_tx.clone(),
                                cancellation_token: cancellation_token.clone(),
                                session_dir: session_dir.clone(),
                                request_started_hook: request_hook.clone(),
                            },
                        )?;
                        continue;
                    }
                    Some(Err((error, _))) => {
                        context.add_assistant_message(&full_response, provider_content);
                        context.add_message(
                            "user",
                            &format!(
                                "Your tool call could not be parsed: {error}. Correct it and call one tool again."
                            ),
                        );
                        if let Some(hook) = &transcript_hook {
                            hook(
                                context.get_messages(),
                                TranscriptStage::Intermediate,
                                None,
                                &[],
                            )?;
                        }
                        full_response.clear();
                        parser.reset();
                        cancellation_token = run_cancellation.child_token();
                        active_request_id = trigger_headless_request(
                            client.clone(),
                            config.clone(),
                            &context,
                            HeadlessRequest {
                                tx: tx.clone(),
                                settlement_fallback: progress_tx.clone(),
                                cancellation_token: cancellation_token.clone(),
                                session_dir: session_dir.clone(),
                                request_started_hook: request_hook.clone(),
                            },
                        )?;
                        continue;
                    }
                    None => {}
                }

                // A stop mid-task (no tool call, an empty or announce-only
                // reply, todos still open): append one automatic continue.
                if config.auto_continue_enabled() {
                    let max = config.auto_continue_limit();
                    let unfinished = crate::auto_continue::is_unfinished_stop(
                        &crate::auto_continue::StopFacts {
                            raw_text: &full_response,
                            tool_names: &[],
                            open_todos: open_todos(&[
                                tool_runtime.workspace_root(),
                                Path::new(&current_dir),
                            ]),
                            cancelled: run_cancellation.is_cancelled(),
                        },
                    );
                    let decision = auto_continue.decide(unfinished, max);
                    crate::auto_continue::emit(
                        decision,
                        max,
                        "unfinished_stop",
                        &crate::auto_continue::visible_text(&full_response),
                    );
                    if print_output
                        && let crate::auto_continue::Decision::GaveUp { count } = decision
                    {
                        println!(
                            "\n{} still no tool call after {count} automatic continuations; stopping.",
                            crate::auto_continue::MESSAGE_PREFIX
                        );
                    }
                    if let crate::auto_continue::Decision::Continue { count } = decision {
                        let message = crate::auto_continue::message(count, max);
                        if print_output {
                            println!("\n{message}");
                        }
                        context.add_assistant_message(&full_response, provider_content);
                        context.add_message("user", &message);
                        if let Some(hook) = &transcript_hook {
                            hook(
                                context.get_messages(),
                                TranscriptStage::Intermediate,
                                None,
                                &[],
                            )?;
                        }
                        full_response.clear();
                        parser.reset();
                        cancellation_token = run_cancellation.child_token();
                        active_request_id = trigger_headless_request(
                            client.clone(),
                            config.clone(),
                            &context,
                            HeadlessRequest {
                                tx: tx.clone(),
                                settlement_fallback: progress_tx.clone(),
                                cancellation_token: cancellation_token.clone(),
                                session_dir: session_dir.clone(),
                                request_started_hook: request_hook.clone(),
                            },
                        )?;
                        continue;
                    }
                }

                context.add_assistant_message(&full_response, provider_content);
                if request_hook.is_none()
                    && let Some(hook) = &transcript_hook
                {
                    hook(context.get_messages(), TranscriptStage::Final, None, &[])?;
                }
                return Ok(AgentRun {
                    text: full_response,
                    requests,
                    messages: context.get_messages().to_vec(),
                });
            }
            Some(StreamEvent::RequestCancelled { request_id }) => {
                mark_pending_python_audits(
                    &pending_structured,
                    tool_runtime,
                    crate::python::notebook::NotebookAttemptStatus::Cancelled,
                    "Provider request was cancelled before Python dispatch.",
                )?;
                return Err(format!("provider request {request_id} was cancelled"));
            }
            Some(StreamEvent::RequestSettlementFailed {
                request_id,
                error,
                cancellation_requested,
            }) => {
                if request_id != active_request_id
                    && let Some(progress_tx) = &progress_tx
                {
                    let _ = progress_tx.send(StreamEvent::RequestSettlementFailed {
                        request_id,
                        error: error.clone(),
                        cancellation_requested,
                    });
                }
                mark_pending_python_audits(
                    &pending_structured,
                    tool_runtime,
                    crate::python::notebook::NotebookAttemptStatus::Interrupted,
                    "Provider failed after recognizing Python but before dispatch.",
                )?;
                return Err(error);
            }
            Some(StreamEvent::Error(error)) => {
                let allowed = crate::provider_retry::retries_for(config);
                if pending_structured.is_none()
                    && retry_attempts < allowed
                    && crate::provider_retry::is_retryable(&error)
                    && !run_cancellation.is_cancelled()
                {
                    retry_attempts += 1;
                    let wait = crate::provider_retry::delay(retry_attempts);
                    if print_output {
                        println!(
                            "\n⚠ Model request failed: {error}\n↻ Retrying in {}s (attempt {retry_attempts} of {allowed})",
                            wait.as_secs()
                        );
                    }
                    tokio::select! {
                        () = tokio::time::sleep(wait) => {}
                        () = run_cancellation.cancelled() => return Err(error),
                    }
                    full_response.clear();
                    parser.reset();
                    cancellation_token = run_cancellation.child_token();
                    active_request_id = trigger_headless_request(
                        client.clone(),
                        config.clone(),
                        &context,
                        HeadlessRequest {
                            tx: tx.clone(),
                            settlement_fallback: progress_tx.clone(),
                            cancellation_token: cancellation_token.clone(),
                            session_dir: session_dir.clone(),
                            request_started_hook: request_hook.clone(),
                        },
                    )?;
                    continue;
                }
                mark_pending_python_audits(
                    &pending_structured,
                    tool_runtime,
                    crate::python::notebook::NotebookAttemptStatus::Interrupted,
                    "Provider failed after recognizing Python but before dispatch.",
                )?;
                return Err(error);
            }
            None => {
                mark_pending_python_audits(
                    &pending_structured,
                    tool_runtime,
                    crate::python::notebook::NotebookAttemptStatus::Interrupted,
                    "Provider stream ended after recognizing Python but before dispatch.",
                )?;
                break;
            }
            _ => {}
        }
    }

    Ok(AgentRun {
        text: full_response,
        requests,
        messages: context.get_messages().to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConnectionKind;

    #[tokio::test]
    async fn nested_settlement_failure_is_forwarded_to_parent_progress() {
        let (tool_tx, tool_rx) = mpsc::unbounded_channel();
        let (local_tx, mut local_rx) = mpsc::unbounded_channel();
        let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
        let forwarder = tokio::spawn(forward_nested_tool_events(
            tool_rx,
            local_tx,
            Some(progress_tx),
        ));
        tool_tx
            .send(StreamEvent::RequestSettlementFailed {
                request_id: "nested-one".to_string(),
                error: "durability failed".to_string(),
                cancellation_requested: true,
            })
            .unwrap();
        drop(tool_tx);
        forwarder.await.unwrap();

        let event = progress_rx.try_recv().unwrap();
        assert!(matches!(
            event,
            StreamEvent::RequestSettlementFailed {
                request_id,
                error,
                cancellation_requested: true,
            } if request_id == "nested-one" && error == "durability failed"
        ));
        assert!(local_rx.try_recv().is_err());
    }

    #[test]
    fn accounted_run_sums_each_provider_request() {
        let request = |id: &str, input: u64| crate::accounting::ProviderRequestAccounting {
            request_id: id.to_string(),
            connection_id: "proxy".to_string(),
            model: "gpt-5.6-sol".to_string(),
            usage: crate::accounting::Usage {
                uncached_input_tokens: input,
                output_tokens: 1,
                total_input_tokens: Some(input),
                breakdown_complete: true,
                ..Default::default()
            },
            usage_reported: true,
            estimated_cost: None,
            completed: true,
            in_flight: false,
        };
        let run = AgentRun {
            text: "done".to_string(),
            requests: vec![request("one", 10), request("two", 20)],
            messages: Vec::new(),
        };

        let usage = run.total_usage();
        assert_eq!(usage.total_input(), 30);
        assert_eq!(usage.output_tokens, 2);
        assert!(usage.breakdown_complete);
    }

    #[tokio::test]
    async fn nested_accounting_reaches_parent_before_successor_and_stays_local() {
        let request = |request_id: &str| crate::accounting::ProviderRequestAccounting {
            request_id: request_id.to_string(),
            connection_id: "proxy".to_string(),
            model: "gpt-5.6-sol".to_string(),
            usage: crate::accounting::Usage::default(),
            usage_reported: false,
            estimated_cost: None,
            completed: false,
            in_flight: true,
        };
        let nested = request("nested");
        let mut nested_finished = nested.clone();
        nested_finished.in_flight = false;
        nested_finished.completed = true;
        let successor = request("successor");

        let (tool_tx, tool_rx) = mpsc::unbounded_channel();
        let (local_tx, mut local_rx) = mpsc::unbounded_channel();
        let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
        let forwarder = tokio::spawn(forward_nested_tool_events(
            tool_rx,
            local_tx,
            Some(progress_tx.clone()),
        ));
        tool_tx
            .send(StreamEvent::RequestStarted(nested.clone()))
            .unwrap();
        tool_tx
            .send(StreamEvent::ToolProgress("working".to_string()))
            .unwrap();
        tool_tx
            .send(StreamEvent::RequestFinished(nested_finished.clone()))
            .unwrap();
        drop(tool_tx);
        forwarder.await.unwrap();

        // This is the next primary request's independent parent route. Nested
        // accounting must already be ahead of it even though its local copies
        // have not been drained by the headless agent loop yet.
        progress_tx
            .send(StreamEvent::RequestStarted(successor.clone()))
            .unwrap();

        let parent_events = [
            progress_rx.try_recv().unwrap(),
            progress_rx.try_recv().unwrap(),
            progress_rx.try_recv().unwrap(),
            progress_rx.try_recv().unwrap(),
        ];
        assert!(matches!(
            &parent_events[0],
            StreamEvent::RequestStarted(request) if request.request_id == "nested"
        ));
        assert!(matches!(
            &parent_events[1],
            StreamEvent::ToolProgress(message) if message == "working"
        ));
        assert!(matches!(
            &parent_events[2],
            StreamEvent::RequestFinished(request) if request.request_id == "nested"
        ));
        assert!(matches!(
            &parent_events[3],
            StreamEvent::RequestStarted(request) if request.request_id == "successor"
        ));
        assert!(progress_rx.try_recv().is_err());

        let mut app = crate::app::App::new(&Config::default());
        app.add_logical_turn_user_segment("request".to_string());
        for event in parent_events {
            match event {
                StreamEvent::RequestStarted(request) => {
                    app.begin_provider_request(request.request_id.clone());
                    app.record_provider_request(request).unwrap();
                }
                StreamEvent::RequestFinished(request) => {
                    app.record_provider_request(request).unwrap();
                }
                _ => {}
            }
        }
        assert_eq!(app.active_request_id.as_deref(), Some("successor"));
        assert!(
            app.close_provider_request_marker("successor"),
            "successor provider_request_turns marker was lost"
        );
        assert!(
            !app.close_provider_request_marker("nested"),
            "finished nested provider_request_turns marker remained open"
        );

        assert!(matches!(
            local_rx.try_recv().unwrap(),
            StreamEvent::RequestStarted(request) if request.request_id == "nested"
        ));
        assert!(matches!(
            local_rx.try_recv().unwrap(),
            StreamEvent::RequestFinished(request) if request.request_id == "nested"
        ));
        assert!(local_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn injected_python_call_in_general_mode_is_denied_before_execution() {
        let workspace = tempfile::tempdir().unwrap();
        let workspace = workspace.path().canonicalize().unwrap();
        let runtime = crate::tool_runtime::ToolRuntime::headless(workspace.clone());
        let config = Config {
            context_size: 100_000,
            ..Default::default()
        };
        let mut context = ContextManager::new(100_000, None);
        let mut current_dir = workspace.to_string_lossy().into_owned();
        let call = ToolCall {
            id: "effective-injected".to_string(),
            provider_id: Some("provider-injected".to_string()),
            function: crate::context::FunctionCall {
                name: "python".to_string(),
                arguments: serde_json::json!({
                    "code": "raise RuntimeError('must not execute')",
                    "description": "injected unavailable call"
                }),
            },
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        let checkpoints = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let checkpoint_count = checkpoints.clone();
        let transcript_hook: TranscriptHook = Arc::new(move |_, _, _, _| {
            checkpoint_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        });

        execute_tool_calls(
            ToolBatch {
                calls: vec![call],
                assistant_content: "",
                provider_content: None,
                assistant_already_checkpointed: false,
            },
            ToolExecutionContext {
                context: &mut context,
                current_dir: &mut current_dir,
                client: &reqwest::Client::new(),
                config: &config,
                print_output: false,
                tx: &tx,
                progress_tx: &None,
                cancellation_token: CancellationToken::new(),
                tool_runtime: &runtime,
                result_root: &workspace,
                session_directory: None,
                request_hook: &None,
                transcript_hook: &Some(transcript_hook),
                repeat_guard: &mut Default::default(),
            },
        )
        .await
        .unwrap();

        let messages = context.get_messages();
        assert!(messages.iter().any(|message| message.role == "assistant"));
        let result = messages
            .iter()
            .find(|message| message.role == "tool")
            .unwrap();
        assert!(result.tool_result_is_error);
        assert!(result.content.contains("not allowed"));
        assert!(checkpoints.load(std::sync::atomic::Ordering::Relaxed) >= 2);
        assert!(!runtime.is_running().await);
        let notebook: serde_json::Value = serde_json::from_slice(
            &std::fs::read(runtime.python_notebook_path().unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(
            notebook["cells"][0]["metadata"]["lethetic"]["status"],
            "denied"
        );
    }

    #[tokio::test]
    async fn parallel_headless_batch_is_rejected_before_any_side_effect() {
        let workspace = tempfile::tempdir().unwrap();
        let workspace = workspace.path().canonicalize().unwrap();
        let sentinel = workspace.join("must-not-exist");
        let runtime = crate::tool_runtime::ToolRuntime::headless(workspace.clone());
        // `single` rejects a batch; the default (`sequential`) runs it.
        let config = Config {
            context_size: 100_000,
            tool_calls: crate::tool_call_mode::ToolCallMode::Single,
            ..Default::default()
        };
        let calls = vec![
            ToolCall {
                id: "shell-call".to_string(),
                provider_id: None,
                function: crate::context::FunctionCall {
                    name: "run_shell_command".to_string(),
                    arguments: serde_json::json!({
                        "command": format!("touch {}", sentinel.display()),
                        "description": "must be rejected"
                    }),
                },
            },
            ToolCall {
                id: "calculation-call".to_string(),
                provider_id: None,
                function: crate::context::FunctionCall {
                    name: "calculate".to_string(),
                    arguments: serde_json::json!({"expression": "2 + 2"}),
                },
            },
        ];
        let mut context = ContextManager::new(100_000, None);
        let mut current_dir = workspace.to_string_lossy().into_owned();
        let (tx, _rx) = mpsc::unbounded_channel();

        execute_tool_calls(
            ToolBatch {
                calls,
                assistant_content: "",
                provider_content: None,
                assistant_already_checkpointed: false,
            },
            ToolExecutionContext {
                context: &mut context,
                current_dir: &mut current_dir,
                client: &reqwest::Client::new(),
                config: &config,
                print_output: false,
                tx: &tx,
                progress_tx: &None,
                cancellation_token: CancellationToken::new(),
                tool_runtime: &runtime,
                result_root: &workspace,
                session_directory: None,
                request_hook: &None,
                transcript_hook: &None,
                repeat_guard: &mut Default::default(),
            },
        )
        .await
        .unwrap();

        assert!(!sentinel.exists());
        let results = context
            .get_messages()
            .iter()
            .filter(|message| message.role == "tool")
            .collect::<Vec<_>>();
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|result| result.tool_result_is_error));
        assert!(
            results
                .iter()
                .all(|result| result.content.contains("entire batch"))
        );
    }

    #[test]
    fn native_transport_never_executes_quoted_text_tool_markers() {
        let marker = r#"<|tool_call>{"name":"todowrite","args":{"todos":[],"tool_call_id":"quoted"}}<tool_call|>"#;
        assert!(parser::find_tool_call(marker, true).is_some());

        let native = Config {
            connection_kind: ConnectionKind::ClaudeCodeProxy,
            ..Default::default()
        };
        assert!(find_legacy_text_tool_call(&native, marker, true).is_none());

        let textual = Config::default();
        assert!(find_legacy_text_tool_call(&textual, marker, true).is_some());
    }

    #[test]
    fn sub_agents_receive_the_shared_todo_list() {
        let directory = tempfile::tempdir().unwrap();
        let store = crate::todo_store::TodoStore::open(directory.path()).unwrap();
        store
            .replace_current(
                crate::todo_store::TodoStore::parse_todos(&serde_json::json!([
                    {"id": "beta", "content": "Beta task", "status": "pending", "priority": "high"}
                ]))
                .unwrap(),
            )
            .unwrap();
        let mut context = ContextManager::new(100_000, None);
        refresh_todo_summary(&mut context, &[directory.path()]);
        context.add_message("user", "go");
        let prepared = context.prepare_api_context();
        let text = prepared.messages().last().unwrap().content.text();
        assert!(
            text.contains("- beta: [pending] (high) Beta task"),
            "{text}"
        );
    }
}
