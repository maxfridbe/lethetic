//! `review_step` against a mock provider: the reviewer is a separate agent with
//! read-only tools that sees the task, the step and the check output, and its
//! verdict decides the status of the item.

use lethetic::config::{Config, ConnectionKind};
use lethetic::todo_store::{TodoItem, TodoPriority, TodoStatus, TodoStore};
use lethetic::tools::{INTERNAL_TASK_KEY, ToolContext, ToolExecution};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

/// Answers every request with `reply`; records the request bodies.
fn provider(reply: &'static str) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 4096];
            let body = loop {
                let read = socket.read(&mut buffer).unwrap();
                request.extend_from_slice(&buffer[..read]);
                let text = String::from_utf8_lossy(&request).to_ascii_lowercase();
                let Some(end) = text.find("\r\n\r\n") else { continue };
                let length: usize = text
                    .split("content-length: ")
                    .nth(1)
                    .and_then(|rest| rest.lines().next())
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                if request.len() >= end + 4 + length {
                    break request[end + 4..end + 4 + length].to_vec();
                }
            };
            recorded
                .lock()
                .unwrap()
                .push(serde_json::from_slice(&body).unwrap());
            let payload = format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"delta":{"content": reply}}]}),
                json!({"choices":[{"delta":{},"finish_reason":"stop"}]})
            );
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}", payload.len()).unwrap();
        }
    });
    (format!("http://{address}/v1"), seen)
}

async fn review(reply: &'static str, check: &str) -> (ToolExecution, TodoItem, Vec<Value>) {
    let (url, seen) = provider(reply);
    let config = Config {
        server_url: url,
        model: "worker-model".to_string(),
        review_model: Some("review-model".to_string()),
        context_size: 100_000,
        connection_kind: ConnectionKind::OpenAiChatCompletions,
        provider_retries: Some(0),
        ..Default::default()
    };
    let dir = tempfile::tempdir().unwrap();
    let mut item = TodoItem::new("a", "add the flag", TodoStatus::InProgress, TodoPriority::High);
    item.check = Some(check.to_string());
    TodoStore::open(dir.path())
        .unwrap()
        .replace_current(vec![item])
        .unwrap();
    let runtime = lethetic::tool_runtime::ToolRuntime::interactive(dir.path());
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut arguments = json!({"todo_id": "a", "description": "review", "tool_call_id": "r"});
    arguments[INTERNAL_TASK_KEY] = json!("Deliverable: a --flag option");
    let execution = lethetic::tools::execute_with_runtime(
        &runtime,
        "review_step",
        &arguments,
        ToolContext {
            cwd: dir.path().to_str().unwrap(),
            cancellation_token: tokio_util::sync::CancellationToken::new(),
            tx,
            client: &reqwest::Client::new(),
            config: &config,
        },
    )
    .await;
    let stored = TodoStore::open(dir.path()).unwrap().get().unwrap().todos[0].clone();
    let bodies = seen.lock().unwrap().clone();
    (execution, stored, bodies)
}

#[tokio::test]
async fn a_pass_verifies_the_item_and_the_reviewer_is_independent() {
    let (execution, item, bodies) = review("src/a.rs:1 fine\nVERDICT: PASS", "echo proof-of-check").await;
    assert!(!execution.is_error, "{}", execution.output);
    assert_eq!(item.status, TodoStatus::Verified);
    assert!(item.evidence.unwrap().contains("review passed (review-model)"));
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["model"], "review-model");
    let text = bodies[0]["messages"].to_string();
    for part in ["independent code reviewer", "--flag option", "add the flag", "proof-of-check"] {
        assert!(text.contains(part), "{part} missing");
    }
    let tools = bodies[0]["tools"].to_string();
    assert!(tools.contains("read_file") && !tools.contains("run_shell_command") && !tools.contains("write_file"), "{tools}");
}

#[tokio::test]
async fn a_fail_or_a_missing_verdict_does_not_verify() {
    let (execution, item, _) = review("src/a.rs:1 is a stub\nVERDICT: FAIL", "echo ok").await;
    assert!(execution.is_error && execution.output.contains("is a stub"));
    assert_eq!(item.status, TodoStatus::InProgress);
    let (execution, item, _) = review("I think it is fine.", "echo ok").await;
    assert!(execution.is_error && execution.output.contains("no verdict"), "{}", execution.output);
    assert_ne!(item.status, TodoStatus::Verified);
}

#[tokio::test]
async fn a_failing_check_is_reported_without_asking_the_reviewer() {
    let (execution, item, bodies) = review("VERDICT: PASS", "echo broken; exit 1").await;
    assert!(execution.is_error && execution.output.contains("CHECK FAILED"));
    assert_eq!(item.status, TodoStatus::InProgress);
    assert!(bodies.is_empty());
}
