//! Watchers: fire-and-forget event streaming to external commands.
//!
//! A watcher is configured in the *trusted global* config
//! (`~/.config/lethetic/config.yml`; project configs cannot define watchers,
//! because a watcher runs a command):
//!
//! ```yaml
//! watchers:
//!   - name: bus
//!     events: [turn_start, turn_end, tool_call, tool_result, error]   # empty/omitted = all
//!     command: ["~/.config/lethetic/watchers/bus.sh"]
//!     timeout_secs: 10        # optional, default 10
//! ```
//!
//! Each matching event is delivered as one JSON object on the command's stdin
//! (`{"event":"tool_call","ts":<unix secs>,"data":{...}}`). Delivery is
//! asynchronous: every watcher has its own bounded queue and worker thread;
//! when the queue is full the event is dropped, a slow command is killed after
//! `timeout_secs`, and a failing command is ignored. Streaming tokens are never
//! emitted. Tool arguments are truncated and secret-looking keys are redacted;
//! tool results contribute only their size (plus a short excerpt on error).

use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const EVENT_NAMES: &[&str] = &[
    "turn_start",
    "turn_end",
    "tool_call",
    "tool_result",
    "error",
    "auto_continue",
    "auto_continue_gave_up",
    "approval_needed",
    "approval_reminder",
    "question",
    "question_reminder",
    "repeat_stopped",
    "step_session",
];
const QUEUE_DEPTH: usize = 64;
const DEFAULT_TIMEOUT_SECS: u64 = 10;

#[derive(Deserialize, Debug, Clone, Default, PartialEq)]
pub struct WatcherConfig {
    #[serde(default)]
    pub name: String,
    /// Event names to receive; empty means every event.
    #[serde(default)]
    pub events: Vec<String>,
    /// Program and arguments (no shell). A leading `~/` is expanded.
    pub command: Vec<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

impl WatcherConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.command.is_empty() || self.command[0].trim().is_empty() {
            return Err(format!("watcher '{}' needs a non-empty command", self.name));
        }
        for event in &self.events {
            if !EVENT_NAMES.contains(&event.as_str()) {
                return Err(format!(
                    "watcher '{}': unknown event '{event}' (known: {})",
                    self.name,
                    EVENT_NAMES.join(", ")
                ));
            }
        }
        Ok(())
    }

    fn wants(&self, event: &str) -> bool {
        self.events.is_empty() || self.events.iter().any(|e| e == event)
    }
}

struct Sink {
    config: WatcherConfig,
    tx: SyncSender<String>,
}

struct Dispatcher {
    sinks: Vec<Sink>,
    state: std::sync::Mutex<TurnState>,
}

#[derive(Default)]
struct TurnState {
    text: String,
    tool_calls: u32,
    started: Option<Instant>,
}

static DISPATCHER: OnceLock<Dispatcher> = OnceLock::new();

/// Start the worker threads. Call once at startup; later calls are ignored.
pub fn init(configs: &[WatcherConfig]) {
    if configs.is_empty() {
        return;
    }
    let sinks = configs
        .iter()
        .filter(|c| c.validate().is_ok())
        .map(|config| {
            let (tx, rx) = sync_channel::<String>(QUEUE_DEPTH);
            let worker = config.clone();
            std::thread::Builder::new()
                .name(format!("watcher-{}", worker.name))
                .spawn(move || {
                    while let Ok(line) = rx.recv() {
                        run_once(&worker, &line);
                    }
                })
                .ok();
            Sink {
                config: config.clone(),
                tx,
            }
        })
        .collect();
    let _ = DISPATCHER.set(Dispatcher {
        sinks,
        state: Default::default(),
    });
}

fn expand(arg: &str) -> String {
    if let Some(rest) = arg.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return format!("{}/{rest}", home.to_string_lossy());
    }
    arg.to_string()
}

fn run_once(config: &WatcherConfig, line: &str) {
    let mut command = Command::new(expand(&config.command[0]));
    command
        .args(config.command[1..].iter().map(|a| expand(a)))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else {
        return;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(line.as_bytes());
        let _ = stdin.write_all(b"\n");
    }
    let deadline = Instant::now()
        + Duration::from_secs(config.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS).max(1));
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}

/// Emit a named event (one of [`EVENT_NAMES`]) with its data.
pub fn emit_event(event: &str, data: Value) {
    let Some(d) = DISPATCHER.get() else { return };
    emit(d, event, data);
}

fn emit(dispatcher: &Dispatcher, event: &str, data: Value) {
    let line = json!({
        "event": event,
        "ts": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        "data": data,
    })
    .to_string();
    for sink in dispatcher.sinks.iter().filter(|s| s.config.wants(event)) {
        // Never block: a full queue drops the event.
        let _ = sink.tx.try_send(line.clone());
    }
}

fn clip(text: &str, max: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let mut out: String = flat.chars().take(max).collect();
        out.push_str("...");
        out
    }
}

fn is_secret_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "token",
        "secret",
        "password",
        "passwd",
        "api_key",
        "apikey",
        "authorization",
        "credential",
    ]
    .iter()
    .any(|needle| key.contains(needle))
}

/// Short, redacted rendering of tool arguments.
pub fn summarize_args(args: &Value) -> String {
    fn walk(value: &Value, key: Option<&str>) -> Value {
        if key.is_some_and(is_secret_key) {
            return json!("<redacted>");
        }
        match value {
            Value::String(s) => json!(clip(s, 80)),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| (k.clone(), walk(v, Some(k))))
                    .collect(),
            ),
            Value::Array(items) => {
                Value::Array(items.iter().take(5).map(|v| walk(v, None)).collect())
            }
            other => other.clone(),
        }
    }
    clip(&walk(args, None).to_string(), 200)
}

pub fn turn_start(model: &str) {
    let Some(d) = DISPATCHER.get() else { return };
    if let Ok(mut s) = d.state.lock() {
        *s = TurnState {
            started: Some(Instant::now()),
            ..Default::default()
        };
    }
    emit(d, "turn_start", json!({ "model": model }));
}

/// Accumulate assistant text (bounded) so turn_end can carry a short summary.
pub fn assistant_text(chunk: &str) {
    let Some(d) = DISPATCHER.get() else { return };
    if let Ok(mut s) = d.state.lock()
        && s.text.len() < 2000
    {
        s.text.push_str(chunk);
    }
}

pub fn tool_call(name: &str, args: &Value) {
    let Some(d) = DISPATCHER.get() else { return };
    if let Ok(mut s) = d.state.lock() {
        s.tool_calls += 1;
    }
    emit(
        d,
        "tool_call",
        json!({ "name": name, "args": summarize_args(args) }),
    );
}

pub fn tool_result(name: &str, result: &str, is_error: bool) {
    let Some(d) = DISPATCHER.get() else { return };
    let mut data = json!({ "name": name, "ok": !is_error, "bytes": result.len() });
    if is_error {
        data["excerpt"] = json!(clip(result, 160));
    }
    emit(d, "tool_result", data);
}

pub fn turn_end(
    stop_reason: Option<&str>,
    completion_tokens: Option<u32>,
    prompt_tokens: Option<u32>,
    cached_tokens: Option<u64>,
    prefix_stable: Option<bool>,
) {
    let Some(d) = DISPATCHER.get() else { return };
    let (summary, calls, secs) = match d.state.lock() {
        Ok(s) => (
            clip(&without_thinking(&s.text), 200),
            s.tool_calls,
            s.started.map(|t| t.elapsed().as_secs()).unwrap_or(0),
        ),
        Err(_) => (String::new(), 0, 0),
    };
    emit(
        d,
        "turn_end",
        json!({
            "stop_reason": stop_reason,
            "completion_tokens": completion_tokens,
            "prompt_tokens": prompt_tokens,
            "cached_tokens": cached_tokens,
            "prefix_stable": prefix_stable,
            "tool_calls": calls,
            "secs": secs,
            "summary": summary,
        }),
    );
}

/// Drop `<think>...</think>` reasoning (also an unterminated trailing one) from streamed text.
pub fn without_thinking(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("<think>") {
        out.push_str(&rest[..start]);
        match rest[start..].find("</think>") {
            Some(end) => rest = &rest[start + end + "</think>".len()..],
            None => return out,
        }
    }
    if let Some(end) = rest.rfind("</think>") {
        // Stream began inside a thinking block (the opening tag was a separate event).
        rest = &rest[end + "</think>".len()..];
    }
    out.push_str(rest);
    out
}

pub fn error(message: &str) {
    let Some(d) = DISPATCHER.get() else { return };
    emit(d, "error", json!({ "message": clip(message, 200) }));
}

/// Map an application stream event onto watcher events. Cheap no-op when no
/// watchers are configured; streaming chunks only feed the turn summary.
#[cfg(feature = "native")]
pub fn observe_stream(event: &crate::client::StreamEvent, model: &str) {
    use crate::client::StreamEvent as E;
    if DISPATCHER.get().is_none() {
        return;
    }
    match event {
        E::RequestStarted(_) => turn_start(model),
        E::Chunk(text) => assistant_text(text),
        E::ToolCalls { calls, .. } => {
            for call in calls {
                tool_call(&call.function.name, &call.function.arguments);
            }
        }
        E::ToolResult {
            func_name,
            result,
            is_error,
            ..
        } => tool_result(func_name, result, *is_error),
        E::Done {
            stop_reason,
            completion_tokens,
            prompt_tokens,
            usage,
            ..
        } => turn_end(
            stop_reason.as_deref(),
            *completion_tokens,
            *prompt_tokens,
            usage.as_ref().map(|usage| usage.cache_read_input_tokens),
            crate::context::last_prefix_report().map(|report| report.prefix_stable),
        ),
        E::Error(message) => error(message),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "native")] // serde_yaml comes with the native runtime
    #[test]
    fn parses_and_validates() {
        let c: WatcherConfig = serde_yaml::from_str(
            "name: bus\nevents: [turn_end, tool_call]\ncommand: [\"/bin/true\"]\n",
        )
        .unwrap();
        assert!(c.validate().is_ok());
        assert!(c.wants("tool_call") && !c.wants("error"));
        let bad: WatcherConfig = serde_yaml::from_str("events: [nope]\ncommand: [x]\n").unwrap();
        assert!(bad.validate().is_err());
        let empty: WatcherConfig = serde_yaml::from_str("command: []\n").unwrap();
        assert!(empty.validate().is_err());
    }

    #[test]
    fn strips_thinking_from_summaries() {
        assert_eq!(without_thinking("<think>a b</think>answer"), "answer");
        assert_eq!(without_thinking("x</think>answer"), "answer");
        assert_eq!(without_thinking("hi <think>unfinished"), "hi ");
        assert_eq!(without_thinking("plain"), "plain");
    }

    #[test]
    fn redacts_and_truncates_args() {
        let args = json!({"path": "a.rs", "api_key": "sk-123", "body": "x".repeat(500)});
        let s = summarize_args(&args);
        assert!(!s.contains("sk-123"));
        assert!(s.contains("<redacted>"));
        assert!(s.len() < 260);
    }
}
