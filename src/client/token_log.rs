//! Opt-in `tokens.jsonl` recording (`record_tokens: true`) that never blocks the
//! task polling the provider stream on storage.
//!
//! Every storage append opens the session database, commits and checkpoints the
//! WAL (several fsyncs, ~35 ms). Doing that once per streamed delta throttled a
//! 120 tok/s server to ~29 tok/s and wrote tens of GB. Lines are buffered here
//! and written in batches: at most every [`FLUSH_INTERVAL`] by a blocking writer
//! task, and once more when the stream ends.

use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

pub(crate) const FILE_NAME: &str = "tokens.jsonl";
/// Mid-stream crash durability: buffered lines reach storage at most this late.
pub(crate) const FLUSH_INTERVAL: Duration = Duration::from_secs(2);

pub(crate) struct TokenRecorder {
    prefix: Option<String>,
    buffer: Vec<u8>,
    last_flush: Instant,
    writer: Option<(Sender<Vec<u8>>, tokio::task::JoinHandle<()>)>,
}

impl TokenRecorder {
    /// A disabled recorder ignores every line and never touches storage.
    pub(crate) fn new(prefix: &str, enabled: bool) -> Self {
        Self {
            prefix: enabled.then(|| prefix.to_string()),
            buffer: Vec::new(),
            last_flush: Instant::now(),
            writer: None,
        }
    }

    /// Truncate the file for a new request (enabled recorders only). Runs before
    /// the stream task starts, so it is ordered before every append.
    pub(crate) fn start(&self) {
        if let Some(prefix) = &self.prefix {
            let _ = crate::app::write_session_file(prefix, FILE_NAME, b"");
        }
    }

    /// Buffer one line; the JSON is only built when recording is enabled.
    pub(crate) fn record(&mut self, line: impl FnOnce() -> serde_json::Value) {
        if self.prefix.is_none() {
            return;
        }
        if serde_json::to_writer(&mut self.buffer, &line()).is_ok() {
            self.buffer.push(b'\n');
        }
        if self.last_flush.elapsed() >= FLUSH_INTERVAL {
            self.flush_in_background();
        }
    }

    /// Hand the buffer to the writer task without waiting for it.
    fn flush_in_background(&mut self) {
        self.last_flush = Instant::now();
        let Some(prefix) = &self.prefix else { return };
        if self.buffer.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.buffer);
        if self.writer.is_none() {
            let Ok(handle) = tokio::runtime::Handle::try_current() else {
                let _ = crate::app::append_session_file(prefix, FILE_NAME, &batch);
                return;
            };
            // One writer per request keeps the batches in order.
            let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
            let prefix = prefix.clone();
            let task = handle.spawn_blocking(move || {
                for batch in rx {
                    let _ = crate::app::append_session_file(&prefix, FILE_NAME, &batch);
                }
            });
            self.writer = Some((tx, task));
        }
        if let Some((tx, _)) = &self.writer {
            let _ = tx.send(batch);
        }
    }

    /// Write everything buffered and wait (asynchronously) until it is stored,
    /// so `tokens.jsonl` is complete before the terminal event is announced.
    pub(crate) async fn finish(&mut self) {
        self.flush_in_background();
        if let Some((tx, task)) = self.writer.take() {
            drop(tx);
            let _ = task.await;
        }
    }
}

impl Drop for TokenRecorder {
    /// Non-terminal exits (error, cancellation, closed receiver) still persist
    /// the buffered lines, in the background.
    fn drop(&mut self) {
        if self.prefix.is_some() {
            self.flush_in_background();
        }
    }
}
