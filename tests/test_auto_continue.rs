//! Auto-continue against a local mock OpenAI-compatible provider: a turn that
//! stops with only an announcement (no tool call, todos still open) gets one
//! automatic "continue" message, the counter resets after a tool call, and
//! the run gives up after `auto_continue_max` continuations in a row.

use lethetic::config::{Config, ConnectionKind};
use lethetic::headless::{AgentRunOptions, run_agent_accounted_with_runtime};
use lethetic::todo_store::{TodoItem, TodoPriority, TodoStatus, TodoStore};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PREFIX: &str = "[lethetic auto-continue]";

enum Reply {
    Text(&'static str),
    Calc,
}

fn sse(reply: &Reply) -> String {
    let mut events = Vec::new();
    match reply {
        Reply::Text(text) => {
            if !text.is_empty() {
                events.push(json!({"choices":[{"delta":{"content": text}}]}));
            }
            events.push(json!({"choices":[{"delta":{},"finish_reason":"stop"}]}));
        }
        Reply::Calc => {
            let arguments = json!({"expression":"1+1","description":"add","tool_call_id":"add_numbers","todo_id":"step-1"}).to_string();
            events.push(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_add","type":"function",
                "function":{"name":"calculate","arguments": arguments}}]}}]}));
            events.push(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}));
        }
    }
    events.push(json!({"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":1}}));
    let mut body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    body.push_str("data: [DONE]\n\n");
    body
}

async fn read_body(socket: &mut tokio::net::TcpStream) -> Vec<u8> {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4096];
    let header_end = loop {
        if let Some(position) = request.windows(4).position(|w| w == b"\r\n\r\n") {
            break position + 4;
        }
        let read = socket.read(&mut buffer).await.unwrap();
        assert_ne!(read, 0);
        request.extend_from_slice(&buffer[..read]);
    };
    let headers = String::from_utf8_lossy(&request[..header_end]).to_string();
    let length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    while request.len() - header_end < length {
        let read = socket.read(&mut buffer).await.unwrap();
        assert_ne!(read, 0);
        request.extend_from_slice(&buffer[..read]);
    }
    request[header_end..header_end + length].to_vec()
}

/// Serves `replies` in order, one per request; records each request body.
async fn mock_provider(replies: Vec<Reply>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    tokio::spawn(async move {
        for reply in replies {
            let (mut socket, _) = listener.accept().await.unwrap();
            let body = read_body(&mut socket).await;
            recorded
                .lock()
                .unwrap()
                .push(serde_json::from_slice::<Value>(&body).unwrap());
            let payload = sse(&reply);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(payload.as_bytes()).await.unwrap();
            let _ = socket.shutdown().await;
        }
    });
    (format!("http://{address}/v1"), seen)
}

fn workspace(status: TodoStatus) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    TodoStore::open(dir.path())
        .unwrap()
        .replace_current(vec![TodoItem {
            id: Some("step-1".to_string()),
            content: "wire the decode path".to_string(),
            status,
            priority: TodoPriority::High,
            check: None,
            notes: None,
            base: None,
            evidence: None,
            visual: false,
            screenshots: Vec::new(),
            no_screenshots: None,
            failed_reviews: 0,
        }])
        .unwrap();
    dir
}

async fn run(
    replies: Vec<Reply>,
    todo: TodoStatus,
    auto_continue: Option<bool>,
    max: Option<u32>,
) -> (Result<lethetic::headless::AgentRun, String>, Vec<Value>) {
    let expected = replies.len();
    let (url, seen) = mock_provider(replies).await;
    let config = Config {
        server_url: url,
        model: "mock-model".to_string(),
        context_size: 100_000,
        connection_kind: ConnectionKind::OpenAiChatCompletions,
        provider_retries: Some(0),
        auto_continue,
        auto_continue_max: max,
        ..Default::default()
    };
    let dir = workspace(todo);
    let session = dir.path().join(".lethetic");
    let runtime = lethetic::tool_runtime::ToolRuntime::headless(dir.path().to_path_buf());
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        run_agent_accounted_with_runtime(
            "wire the decode path".to_string(),
            &reqwest::Client::new(),
            &config,
            AgentRunOptions {
                print_output: false,
                progress_tx: None,
                workspace: dir.path().to_path_buf(),
                initial_messages: Vec::new(),
                add_initial_user_message: true,
                // Each run keeps its provider diagnostics in its own workspace.
                // With None they go to the process cwd (the package root), where
                // concurrent tests share one database and its lock.
                session_dir: Some(session.to_string_lossy().into_owned()),
                request_hook: None,
                transcript_hook: None,
                cancellation: None,
            },
            &runtime,
        ),
    )
    .await
    .expect("agent run timed out");
    let bodies = seen.lock().unwrap().clone();
    assert!(bodies.len() <= expected);
    // The run's provider diagnostics land in its own session, not the cwd.
    if let Some(last) = bodies.last() {
        let stored = lethetic::storage::native::read(&session, "last_request.json")
            .unwrap()
            .expect("last_request.json in the run's session");
        assert_eq!(&serde_json::from_slice::<Value>(&stored).unwrap(), last);
    }
    (result, bodies)
}

/// Text of every user message in a request, in order.
fn user_texts(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user")
        .map(|m| match &m["content"] {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .collect()
}

fn auto_messages(body: &Value) -> Vec<String> {
    user_texts(body)
        .into_iter()
        .filter(|t| t.contains(PREFIX))
        .collect()
}

#[tokio::test]
async fn announcement_stop_is_continued_and_the_counter_resets_after_a_tool_call() {
    let (result, bodies) = run(
        vec![
            Reply::Text("Wasm check passes. Now rebuild the bundle, recopy testpics, and re-run the browser test:"),
            Reply::Calc,
            Reply::Text(""),
            Reply::Text("Done.\nChanged: src/decode.rs.\nVerified: cargo test passed."),
        ],
        TodoStatus::InProgress,
        Some(true),
        None,
    )
    .await;
    let run = result.unwrap();
    assert!(run.text.contains("Changed:"), "{}", run.text);
    assert_eq!(
        bodies.len(),
        4,
        "announce, tool call, empty stop, final answer"
    );
    assert!(auto_messages(&bodies[0]).is_empty());
    let tool_ran = bodies[2]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["role"] == "tool");
    assert!(tool_ran, "the calculate call ran before the third request");
    // The announcement got continuation 1 of 3.
    let first = auto_messages(&bodies[1]);
    assert_eq!(first.len(), 1);
    assert!(
        first[0].starts_with(PREFIX) && first[0].contains("(1/3)"),
        "{first:?}"
    );
    // The tool call reset the counter: the empty stop is again 1/3, not 2/3.
    let after_tool = auto_messages(&bodies[3]);
    assert_eq!(after_tool.len(), 2, "{after_tool:?}");
    assert!(after_tool[1].contains("(1/3)"), "{after_tool:?}");
    // The stored history has the assistant announcement then the marked message.
    let messages = &run.messages;
    let index = messages
        .iter()
        .position(|m| m.role == "user" && m.content.starts_with(PREFIX))
        .unwrap();
    assert_eq!(messages[index - 1].role, "assistant");
    assert!(
        messages[index - 1]
            .content
            .contains("Now rebuild the bundle")
    );
    // Earlier requests are a prefix of later ones (history is only appended to).
    for pair in bodies.windows(2) {
        let before = pair[0]["messages"].as_array().unwrap();
        let after = pair[1]["messages"].as_array().unwrap();
        // The last message of a request may be the per-request working context.
        let stable = before.len() - 1;
        assert_eq!(before[..stable], after[..stable]);
    }
}

#[tokio::test]
async fn gives_up_after_max_consecutive_continuations() {
    let (result, bodies) = run(
        vec![
            Reply::Text("Let me check a few things before editing:"),
            Reply::Text("Let me check a few things before editing:"),
            Reply::Text("Let me check a few things before editing:"),
            Reply::Text("unused"),
        ],
        TodoStatus::Pending,
        Some(true),
        Some(2),
    )
    .await;
    let run = result.unwrap();
    assert_eq!(
        bodies.len(),
        3,
        "first try plus two continuations, then stop"
    );
    assert!(run.text.contains("Let me check"));
    let auto = auto_messages(&bodies[2]);
    assert_eq!(auto.len(), 2);
    assert!(
        auto[0].contains("(1/2)") && auto[1].contains("(2/2)"),
        "{auto:?}"
    );
}

#[tokio::test]
async fn no_continuation_when_todos_are_done_or_the_feature_is_off() {
    let (result, bodies) = run(
        vec![Reply::Text("Let me check:"), Reply::Text("unused")],
        TodoStatus::Completed,
        Some(true),
        None,
    )
    .await;
    result.unwrap();
    assert_eq!(bodies.len(), 1);

    let (result, bodies) = run(
        vec![Reply::Text("Let me check:"), Reply::Text("unused")],
        TodoStatus::InProgress,
        Some(false),
        None,
    )
    .await;
    result.unwrap();
    assert_eq!(bodies.len(), 1);

    // Headless without auto_approve/agentmode: off by default.
    let (result, bodies) = run(
        vec![Reply::Text("Let me check:"), Reply::Text("unused")],
        TodoStatus::InProgress,
        None,
        None,
    )
    .await;
    result.unwrap();
    assert_eq!(bodies.len(), 1);
}

#[tokio::test]
async fn a_question_to_the_user_is_not_continued() {
    let (result, bodies) = run(
        vec![
            Reply::Text("Should I also update the README?"),
            Reply::Text("unused"),
        ],
        TodoStatus::InProgress,
        Some(true),
        None,
    )
    .await;
    result.unwrap();
    assert_eq!(bodies.len(), 1);
}
