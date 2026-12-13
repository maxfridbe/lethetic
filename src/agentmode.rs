//! `--agentmode`: a machine controller interface over two named pipes.
//!
//! The pipes live at a stable path (`<dir>/in`, `<dir>/out`) from startup to
//! exit. A controller writes NDJSON to `in` and reads NDJSON from `out`.
//! Everything here runs on plain threads: the actor only does `try_send` into
//! a bounded channel, so a missing, slow or dead controller can never block
//! the TUI, the WFE or the actor. See docs/agentmode.md for the protocol.
#![cfg(unix)]

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub const PROTOCOL_VERSION: u32 = 1;
const PING_EVERY: Duration = Duration::from_secs(5);
const DEAD_AFTER: Duration = Duration::from_secs(15);
const RING: usize = 500;
const MAX_TEXT: usize = 60_000;
const WRITE_STALL: Duration = Duration::from_secs(2);

/// A controller request handed to the actor.
#[derive(Debug, Clone)]
pub struct AgentCommand {
    pub id: String,
    pub kind: AgentCommandKind,
}

#[derive(Debug, Clone)]
pub enum AgentCommandKind {
    Prompt(String),
    Answer(String),
    Approve(String),
    Cancel,
    Status,
}

enum Msg {
    In(Value),
    Out(Value),
}

struct Shared {
    tx: SyncSender<Msg>,
}

static SHARED: OnceLock<Shared> = OnceLock::new();
static CMD_RX: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<AgentCommand>>> = Mutex::new(None);
static STATE: Mutex<Observed> = Mutex::new(Observed::new());

struct Observed {
    session_id: String,
    busy_since_idle: bool,
    idle_since: Option<Instant>,
    turn_text: String,
    last_text: String,
    state: &'static str,
}

impl Observed {
    const fn new() -> Self {
        Self {
            session_id: String::new(),
            busy_since_idle: false,
            idle_since: None,
            turn_text: String::new(),
            last_text: String::new(),
            state: "idle",
        }
    }
}

/// What the actor knows right now, sampled once per loop iteration.
pub struct Snapshot {
    pub session_id: String,
    pub fully_idle: bool,
    pub awaiting_approval: bool,
    pub asking: bool,
    pub pending_tool: Option<String>,
    pub question: Option<String>,
    /// Full command and rule of a pending approval.
    pub command: Option<String>,
    pub rule: Option<String>,
    pub waiting_secs: Option<u64>,
    pub model: String,
}

pub fn active() -> bool {
    SHARED.get().is_some()
}

pub fn take_receiver() -> Option<tokio::sync::mpsc::UnboundedReceiver<AgentCommand>> {
    CMD_RX.lock().ok().and_then(|mut slot| slot.take())
}

fn clip(text: &str) -> String {
    if text.len() <= MAX_TEXT {
        return text.to_string();
    }
    let mut end = MAX_TEXT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…[truncated]", &text[..end])
}

fn mkfifo(path: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::other("bad path"))?;
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        use std::os::unix::fs::FileTypeExt;
        if meta.file_type().is_fifo() {
            return Ok(());
        }
        return Err(std::io::Error::other(format!(
            "{} exists and is not a FIFO",
            path.display()
        )));
    }
    // SAFETY: c is a valid NUL-terminated path.
    if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Create the pipes and start the controller threads.
pub fn start(dir: &Path, lethetic_version: &str) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("agentmode dir: {e}"))?;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    let (inp, outp) = (dir.join("in"), dir.join("out"));
    mkfifo(&inp).map_err(|e| format!("agentmode in pipe: {e}"))?;
    mkfifo(&outp).map_err(|e| format!("agentmode out pipe: {e}"))?;
    // O_RDWR on both ends: opening never blocks, `in` never yields EOF when a
    // controller disconnects, and `out` writes never raise EPIPE. Liveness is
    // decided by ping/pong instead.
    let in_file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&inp)
        .map_err(|e| format!("agentmode in pipe: {e}"))?;
    let out_file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&outp)
        .map_err(|e| format!("agentmode out pipe: {e}"))?;
    let (tx, rx) = mpsc::sync_channel::<Msg>(4096);
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    if SHARED.set(Shared { tx: tx.clone() }).is_err() {
        return Err("agentmode already started".to_string());
    }
    if let Ok(mut slot) = CMD_RX.lock() {
        *slot = Some(cmd_rx);
    }
    let reader_tx = tx;
    std::thread::Builder::new()
        .name("agentmode-in".into())
        .spawn(move || reader(in_file, reader_tx))
        .map_err(|e| e.to_string())?;
    let version = lethetic_version.to_string();
    std::thread::Builder::new()
        .name("agentmode".into())
        .spawn(move || Manager::new(out_file, cmd_tx, version).run(rx))
        .map_err(|e| e.to_string())?;
    Ok(dir.to_path_buf())
}

fn reader(mut file: File, tx: SyncSender<Msg>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => std::thread::sleep(Duration::from_millis(200)),
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=pos).collect();
                    if let Ok(value) = serde_json::from_slice::<Value>(&line)
                        && value.is_object()
                    {
                        // Blocking send is fine: this thread is ours.
                        let _ = tx.send(Msg::In(value));
                    }
                }
                if buf.len() > 4 * 1024 * 1024 {
                    buf.clear();
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

struct Manager {
    out: File,
    cmd_tx: tokio::sync::mpsc::UnboundedSender<AgentCommand>,
    version: String,
    connected: bool,
    last_rx: Instant,
    last_ping: Instant,
    next_id: u64,
    seq: u64,
    ring: VecDeque<(u64, Value)>,
}

impl Manager {
    fn new(
        out: File,
        cmd_tx: tokio::sync::mpsc::UnboundedSender<AgentCommand>,
        version: String,
    ) -> Self {
        Self {
            out,
            cmd_tx,
            version,
            connected: false,
            last_rx: Instant::now(),
            last_ping: Instant::now(),
            next_id: 0,
            seq: 0,
            ring: VecDeque::new(),
        }
    }

    fn run(mut self, rx: Receiver<Msg>) {
        loop {
            match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(Msg::In(v)) => self.inbound(v),
                Ok(Msg::Out(v)) => self.outbound(v),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if self.connected {
                if self.last_rx.elapsed() >= DEAD_AFTER {
                    self.disconnect("peer silent");
                } else if self.last_ping.elapsed() >= PING_EVERY {
                    self.last_ping = Instant::now();
                    let id = self.id();
                    self.write(json!({"type":"ping","id":id}));
                }
            }
        }
    }

    fn id(&mut self) -> String {
        self.next_id += 1;
        format!("lt-{}", self.next_id)
    }

    fn disconnect(&mut self, _why: &str) {
        self.connected = false;
    }

    fn drain_out(&mut self) {
        let mut sink = [0u8; 8192];
        while matches!(self.out.read(&mut sink), Ok(n) if n > 0) {}
    }

    /// Write one line; a pipe nobody reads for WRITE_STALL drops the peer.
    fn write(&mut self, msg: Value) {
        let mut line = msg.to_string();
        line.push('\n');
        let bytes = line.as_bytes();
        let mut off = 0;
        let started = Instant::now();
        while off < bytes.len() {
            match self.out.write(&bytes[off..]) {
                Ok(n) => off += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if started.elapsed() > WRITE_STALL {
                        // Partial line may be in the pipe; the next hello
                        // drains it before any reply is written.
                        self.disconnect("write stalled");
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => {
                    self.disconnect("write failed");
                    return;
                }
            }
        }
    }

    fn outbound(&mut self, mut v: Value) {
        // Replies (have reply_to) are not sequenced; events are, and replayable.
        if v.get("reply_to").is_none() && v.get("type").and_then(Value::as_str) != Some("ping") {
            self.seq += 1;
            let id = self.id();
            v["seq"] = json!(self.seq);
            v["id"] = json!(id);
            self.ring.push_back((self.seq, v.clone()));
            if self.ring.len() > RING {
                self.ring.pop_front();
            }
        } else if v.get("id").is_none() {
            let id = self.id();
            v["id"] = json!(id);
        }
        if self.connected {
            self.write(v);
        }
    }

    fn reply(&mut self, to: &Value, kind: &str, mut body: Value) {
        body["type"] = json!(kind);
        body["reply_to"] = to.get("id").cloned().unwrap_or(Value::Null);
        let id = self.id();
        body["id"] = json!(id);
        if self.connected {
            self.write(body);
        }
    }

    fn inbound(&mut self, v: Value) {
        let kind = v
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if kind == "hello" {
            // New (re)connect: drop any stale bytes, then acknowledge.
            self.drain_out();
            self.connected = true;
            self.last_rx = Instant::now();
            self.last_ping = Instant::now();
            let since = v.get("since").and_then(Value::as_u64);
            let (session_id, state) = STATE
                .lock()
                .map(|s| (s.session_id.clone(), s.state))
                .unwrap_or_default();
            let ack = json!({
                "protocol": PROTOCOL_VERSION,
                "lethetic_version": self.version,
                "session_id": session_id,
                "state": state,
                "seq": self.seq,
                "capabilities": ["prompt","cancel","approve","answer","status","replay","ping"],
            });
            self.reply(&v, "hello_ack", ack);
            if let Some(since) = since {
                let replay: Vec<Value> = self
                    .ring
                    .iter()
                    .filter(|(s, _)| *s > since)
                    .map(|(_, e)| e.clone())
                    .collect();
                for event in replay {
                    if !self.connected {
                        break;
                    }
                    self.write(event);
                }
            }
            return;
        }
        if !self.connected {
            // Not handshaken: answer once, but a reply to a stranger is
            // best-effort, so write only if someone is demonstrably reading.
            return;
        }
        self.last_rx = Instant::now();
        let id = v
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let text = v
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let kind_cmd = match kind.as_str() {
            "ping" => {
                self.reply(&v, "pong", json!({}));
                return;
            }
            "pong" => return,
            "prompt" | "submit" => {
                if text.trim().is_empty() {
                    self.reply(
                        &v,
                        "error",
                        json!({"code":"bad_request","message":"prompt needs non-empty text"}),
                    );
                    return;
                }
                AgentCommandKind::Prompt(text)
            }
            "answer" => AgentCommandKind::Answer(text),
            "approve" => AgentCommandKind::Approve(
                v.get("decision")
                    .and_then(Value::as_str)
                    .unwrap_or("once")
                    .to_string(),
            ),
            "cancel" => AgentCommandKind::Cancel,
            "status" => AgentCommandKind::Status,
            other => {
                self.reply(&v, "error", json!({"code":"unknown_type","message":format!("unknown message type {other:?}")}));
                return;
            }
        };
        let _ = self.cmd_tx.send(AgentCommand { id, kind: kind_cmd });
    }
}

fn send(msg: Value) {
    if let Some(shared) = SHARED.get() {
        // Never blocks: a full channel drops the event (replay ring only
        // holds what the manager saw).
        let _ = shared.tx.try_send(Msg::Out(msg));
    }
}

/// Emit an event to the controller (no-op when agentmode is off).
pub fn event(kind: &str, mut data: Value) {
    if !active() {
        return;
    }
    data["type"] = json!(kind);
    send(data);
}

/// Answer a controller request.
pub fn reply(to_id: &str, kind: &str, mut data: Value) {
    if !active() {
        return;
    }
    data["type"] = json!(kind);
    data["reply_to"] = json!(to_id);
    send(data);
}

pub fn status_body(snapshot: &Snapshot) -> Value {
    let state = STATE.lock().map(|s| s.state).unwrap_or("idle");
    json!({
        "state": state,
        "session_id": snapshot.session_id,
        "model": snapshot.model,
        "pending_tool": snapshot.pending_tool,
        "question": snapshot.question,
        "command": snapshot.command,
        "rule": snapshot.rule,
        "waiting_secs": snapshot.waiting_secs,
    })
}

/// Mirror of the watcher events; called for every stream event.
#[cfg(feature = "native")]
pub fn observe_stream(ev: &crate::client::StreamEvent, model: &str) {
    use crate::client::StreamEvent as E;
    if !active() {
        return;
    }
    match ev {
        E::RequestStarted(_) => {
            if let Ok(mut s) = STATE.lock() {
                s.turn_text.clear();
            }
            event("turn_start", json!({"model": model}));
        }
        E::Chunk(text) => {
            if let Ok(mut s) = STATE.lock() {
                s.turn_text.push_str(text);
            }
        }
        E::ToolCalls { calls, .. } => {
            for call in calls {
                event(
                    "tool_call",
                    json!({"tool": call.function.name,
                           "args": crate::watchers::summarize_args(&call.function.arguments)}),
                );
            }
        }
        E::ToolResult {
            func_name,
            result,
            is_error,
            ..
        } => {
            let mut body = json!({"tool": func_name, "bytes": result.len(), "is_error": is_error});
            if *is_error {
                body["excerpt"] = json!(clip(result).chars().take(300).collect::<String>());
            }
            event("tool_result", body);
        }
        E::Done {
            stop_reason,
            completion_tokens,
            prompt_tokens,
            usage,
            ..
        } => {
            let text = {
                let mut s = STATE.lock().unwrap_or_else(|p| p.into_inner());
                let t = crate::watchers::without_thinking(&s.turn_text)
                    .trim()
                    .to_string();
                if !t.is_empty() {
                    s.last_text = t.clone();
                }
                t
            };
            event(
                "turn_end",
                json!({"stop_reason": stop_reason, "completion_tokens": completion_tokens,
                       "prompt_tokens": prompt_tokens,
                       "cached_tokens": usage.as_ref().map(|u| u.cache_read_input_tokens),
                       "prefix_stable": crate::context::last_prefix_report().map(|r| r.prefix_stable),
                       "text": clip(&text)}),
            );
        }
        E::CompactionFinished { result, .. } => {
            event(
                "compaction",
                json!({"ok": result.is_ok(), "detail": match result {
                    Ok(_) => String::new(), Err(e) => e.chars().take(200).collect() }}),
            );
        }
        E::Error(message) => event(
            "error",
            json!({"message": message.chars().take(300).collect::<String>()}),
        ),
        _ => {}
    }
}

/// Track the state and detect prompt_done. Approvals and questions are
/// announced by [`crate::interaction_watch`].
pub fn observe_state(s: &Snapshot) {
    if !active() {
        return;
    }
    let mut obs = STATE.lock().unwrap_or_else(|p| p.into_inner());
    obs.session_id = s.session_id.clone();
    obs.state = if s.awaiting_approval {
        "awaiting_approval"
    } else if s.asking {
        "asking"
    } else if s.fully_idle {
        "idle"
    } else {
        "busy"
    };
    if !s.fully_idle {
        obs.busy_since_idle = true;
        obs.idle_since = None;
        return;
    }
    if obs.busy_since_idle {
        let since = *obs.idle_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= Duration::from_millis(700) {
            obs.busy_since_idle = false;
            obs.idle_since = None;
            let text = obs.last_text.clone();
            obs.last_text.clear();
            drop(obs);
            event("prompt_done", json!({"text": clip(&text)}));
        }
    }
}
