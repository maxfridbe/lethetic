use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const TODO_DIRECTORY: &str = ".lethetic";
const TODO_FILE_NAME: &str = "todos.json";
const TODO_LOCK_FILE_NAME: &str = "todos.lock";
const MAX_TODO_FILE_BYTES: usize = 1024 * 1024;
const MAX_TODOS: usize = 512;
const MAX_TODO_ID_BYTES: usize = 256;
const MAX_TODO_CONTENT_BYTES: usize = 16 * 1024;
const MAX_TODO_CHECK_BYTES: usize = 4 * 1024;
const MAX_TODO_NOTES_BYTES: usize = 16 * 1024;
const LOCK_TIMEOUT: Duration = Duration::from_secs(2);
const LOCK_RETRY: Duration = Duration::from_millis(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TodoStoreErrorCode {
    Invalid,
    Conflict,
    Oversized,
    Busy,
    Storage,
}

impl TodoStoreErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::Conflict => "revision_conflict",
            Self::Oversized => "oversized",
            Self::Busy => "busy",
            Self::Storage => "storage",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoStoreError {
    pub code: TodoStoreErrorCode,
    pub message: String,
}

impl TodoStoreError {
    fn new(code: TodoStoreErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn storage(context: &str, error: impl fmt::Display) -> Self {
        Self::new(TodoStoreErrorCode::Storage, format!("{context}: {error}"))
    }
}

impl fmt::Display for TodoStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for TodoStoreError {}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    /// Claimed done by the model; nothing confirmed it.
    Completed,
    /// Confirmed by the harness: the item's check passed or a reviewer
    /// approved it. Only [`TodoStore::record_verification`] sets this.
    Verified,
    Cancelled,
}

impl TodoStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Verified => "verified",
            Self::Cancelled => "cancelled",
        }
    }

    /// Pending or in progress: there is still work to do.
    pub fn is_open(self) -> bool {
        matches!(self, Self::Pending | Self::InProgress)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TodoPriority {
    High,
    Medium,
    Low,
}

impl TodoPriority {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TodoItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub content: String,
    pub status: TodoStatus,
    pub priority: TodoPriority,
    /// Shell command that proves the item is done. Fixed once work starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// The model's notes for later steps: decisions, files, pitfalls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Commit the item was started from, empty outside git (set by the
    /// harness; present once work has started).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// How the item was verified (set by the harness).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    /// The item changes what the user sees on screen, so only a review with
    /// screenshots verifies it. Stays set once work has started.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub visual: bool,
    /// Image files that show the finished item.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screenshots: Vec<String>,
    /// Why there can be no screenshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_screenshots: Option<String>,
    /// Reviews that rejected the item (set by the harness).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub failed_reviews: u32,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

impl TodoItem {
    pub fn new(
        id: impl Into<String>,
        content: impl Into<String>,
        status: TodoStatus,
        priority: TodoPriority,
    ) -> Self {
        Self {
            id: Some(id.into()),
            content: content.into(),
            status,
            priority,
            check: None,
            notes: None,
            base: None,
            evidence: None,
            visual: false,
            screenshots: Vec::new(),
            no_screenshots: None,
            failed_reviews: 0,
        }
    }

    /// Work on the item has started, so its check may no longer be changed
    /// or dropped (also not by moving the item back to pending).
    fn check_is_locked(&self) -> bool {
        self.check.is_some() && (self.status != TodoStatus::Pending || self.base.is_some())
    }
}

/// Applies the rules a list written by the model must follow:
/// `verified`, `base` and `evidence` belong to the harness; a check is fixed
/// once work on its item has started; and an unfinished item with a check can
/// be cancelled but not silently dropped. `new_checks` is false for callers
/// whose commands were never screened for approval.
fn reconcile(
    current: &[TodoItem],
    mut next: Vec<TodoItem>,
    base: Option<&str>,
    new_checks: bool,
) -> Vec<TodoItem> {
    for item in &mut next {
        let stored = current
            .iter()
            .find(|stored| stored.id.is_some() && stored.id == item.id);
        item.check = item
            .check
            .take()
            .map(|check| check.trim().to_string())
            .filter(|check| !check.is_empty());
        match stored {
            Some(stored) if stored.check_is_locked() || !new_checks => {
                item.check = stored.check.clone();
            }
            Some(stored) if item.check.is_none() => item.check = stored.check.clone(),
            None if !new_checks => item.check = None,
            _ => {}
        }
        if item.notes.is_none() {
            item.notes = stored.and_then(|stored| stored.notes.clone());
        }
        item.base = stored.and_then(|stored| stored.base.clone());
        item.visual |= stored.is_some_and(|stored| stored.visual && stored.base.is_some());
        if let Some(stored) = stored {
            if item.screenshots.is_empty() {
                item.screenshots = stored.screenshots.clone();
            }
            if item.no_screenshots.is_none() {
                item.no_screenshots = stored.no_screenshots.clone();
            }
        }
        item.failed_reviews = stored.map_or(0, |stored| stored.failed_reviews);
        if item.base.is_none() && item.status != TodoStatus::Pending {
            item.base = Some(base.unwrap_or_default().to_string());
        }
        item.evidence = None;
        if matches!(item.status, TodoStatus::Verified | TodoStatus::Completed) {
            match stored {
                Some(stored) if stored.status == TodoStatus::Verified => {
                    // Models shorten the text of finished items when they
                    // resend the list; what was verified is the stored text.
                    item.content = stored.content.clone();
                    item.status = TodoStatus::Verified;
                    item.evidence = stored.evidence.clone();
                }
                _ => item.status = TodoStatus::Completed,
            }
        }
    }
    let dropped: Vec<TodoItem> = current
        .iter()
        .filter(|stored| {
            stored.id.is_some()
                && stored.check_is_locked()
                && !matches!(stored.status, TodoStatus::Verified | TodoStatus::Cancelled)
                && !next.iter().any(|item| item.id == stored.id)
        })
        .cloned()
        .collect();
    next.extend(dropped);
    next
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[derive(Default)]
pub struct TodoSnapshot {
    pub revision: u64,
    pub todos: Vec<TodoItem>,
}

#[derive(Debug)]
struct RootIdentity {
    canonical_path: PathBuf,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

impl RootIdentity {
    fn capture(path: &Path) -> Result<Self, TodoStoreError> {
        let link = std::fs::symlink_metadata(path)
            .map_err(|error| TodoStoreError::storage("Could not inspect todo root", error))?;
        if link.file_type().is_symlink() || !link.is_dir() {
            return Err(TodoStoreError::new(
                TodoStoreErrorCode::Storage,
                format!("Todo root must be a real directory: {}", path.display()),
            ));
        }
        let canonical_path = path
            .canonicalize()
            .map_err(|error| TodoStoreError::storage("Could not canonicalize todo root", error))?;
        let metadata = std::fs::metadata(&canonical_path).map_err(|error| {
            TodoStoreError::storage("Could not inspect canonical todo root", error)
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.uid() != rustix::process::geteuid().as_raw() {
                return Err(TodoStoreError::new(
                    TodoStoreErrorCode::Storage,
                    "Todo root is not owned by the invoking user",
                ));
            }
            Ok(Self {
                canonical_path,
                device: metadata.dev(),
                inode: metadata.ino(),
            })
        }
        #[cfg(not(unix))]
        {
            let _ = metadata;
            Ok(Self { canonical_path })
        }
    }

    fn verify(&self) -> Result<(), TodoStoreError> {
        let _current = Self::capture(&self.canonical_path)?;
        #[cfg(unix)]
        if _current.device != self.device || _current.inode != self.inode {
            return Err(TodoStoreError::new(
                TodoStoreErrorCode::Storage,
                "Todo root directory identity changed",
            ));
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct TodoStore {
    root: RootIdentity,
}

impl TodoStore {
    pub fn open(root: &Path) -> Result<Self, TodoStoreError> {
        Ok(Self {
            root: RootIdentity::capture(root)?,
        })
    }

    pub fn path(&self) -> PathBuf {
        self.root
            .canonical_path
            .join(TODO_DIRECTORY)
            .join(TODO_FILE_NAME)
    }

    pub fn parse_todos(value: &serde_json::Value) -> Result<Vec<TodoItem>, TodoStoreError> {
        // Models sometimes put the call's own arguments inside the items.
        let mut value = value.clone();
        for item in value.as_array_mut().into_iter().flatten() {
            if let Some(item) = item.as_object_mut() {
                for stray in ["tool_call_id", "todo_id", "description"] {
                    item.remove(stray);
                }
            }
        }
        let todos = serde_json::from_value::<Vec<TodoItem>>(value).map_err(|error| {
            TodoStoreError::new(
                TodoStoreErrorCode::Invalid,
                format!("Invalid todo list: {error}"),
            )
        })?;
        validate_todos(&todos)?;
        Ok(todos)
    }

    pub fn get(&self) -> Result<TodoSnapshot, TodoStoreError> {
        self.root.verify()?;
        let _lock = self.acquire_lock()?;
        self.root.verify()?;
        self.read_locked()
    }

    pub fn replace(
        &self,
        todos: Vec<TodoItem>,
        expected_revision: u64,
    ) -> Result<TodoSnapshot, TodoStoreError> {
        validate_todos(&todos)?;
        self.root.verify()?;
        let _lock = self.acquire_lock()?;
        self.root.verify()?;
        let current = self.read_locked()?;
        if current.revision != expected_revision {
            return Err(TodoStoreError::new(
                TodoStoreErrorCode::Conflict,
                format!(
                    "Todo revision conflict: expected {expected_revision}, current revision is {}",
                    current.revision
                ),
            ));
        }
        let todos = reconcile(&current.todos, todos, None, false);
        self.write_next_locked(current.revision, todos)
    }

    /// Writes `todos` exactly as given, keeping their checks, bases and
    /// evidence. For putting back a session's own list on resume (or an empty
    /// one for a fresh session), where [`Self::replace_current`] would
    /// reconcile it against whatever another session left behind.
    pub fn restore(&self, todos: Vec<TodoItem>) -> Result<TodoSnapshot, TodoStoreError> {
        validate_todos(&todos)?;
        self.root.verify()?;
        let _lock = self.acquire_lock()?;
        self.root.verify()?;
        let current = self.read_locked()?;
        self.write_next_locked(current.revision, todos)
    }

    pub fn replace_current(&self, todos: Vec<TodoItem>) -> Result<TodoSnapshot, TodoStoreError> {
        self.replace_current_from(todos, None)
    }

    /// Like [`Self::replace_current`]; items that start now remember `base`,
    /// the commit the work starts from.
    pub fn replace_current_from(
        &self,
        todos: Vec<TodoItem>,
        base: Option<&str>,
    ) -> Result<TodoSnapshot, TodoStoreError> {
        validate_todos(&todos)?;
        self.root.verify()?;
        let _lock = self.acquire_lock()?;
        self.root.verify()?;
        let current = self.read_locked()?;
        let todos = reconcile(&current.todos, todos, base, true);
        self.write_next_locked(current.revision, todos)
    }

    /// The harness's verdict on one item: `verified` with its evidence, or
    /// back to `in_progress`. Refused when the item changed while it was
    /// being verified.
    pub fn record_verification(
        &self,
        verified: &TodoItem,
        passed: bool,
        evidence: &str,
    ) -> Result<TodoSnapshot, TodoStoreError> {
        self.root.verify()?;
        let _lock = self.acquire_lock()?;
        self.root.verify()?;
        let mut current = self.read_locked()?;
        let Some(item) = current.todos.iter_mut().find(|item| {
            item.id == verified.id
                && item.content == verified.content
                && item.check == verified.check
                && item.status != TodoStatus::Cancelled
        }) else {
            return Err(TodoStoreError::new(
                TodoStoreErrorCode::Conflict,
                "The todo item changed while it was being verified",
            ));
        };
        item.status = if passed {
            TodoStatus::Verified
        } else {
            TodoStatus::InProgress
        };
        item.evidence = passed.then(|| evidence.to_string());
        self.write_next_locked(current.revision, current.todos)
    }

    /// A reviewer rejected the item: back to `in_progress`, and counted.
    pub fn record_failed_review(
        &self,
        reviewed: &TodoItem,
    ) -> Result<TodoSnapshot, TodoStoreError> {
        self.record_verification(reviewed, false, "")?;
        self.root.verify()?;
        let _lock = self.acquire_lock()?;
        let mut current = self.read_locked()?;
        if let Some(item) = current.todos.iter_mut().find(|item| item.id == reviewed.id) {
            item.failed_reviews = item.failed_reviews.saturating_add(1);
        }
        self.write_next_locked(current.revision, current.todos)
    }

    fn read_locked(&self) -> Result<TodoSnapshot, TodoStoreError> {
        let bytes = crate::storage::native::read(
            &self.root.canonical_path.join(TODO_DIRECTORY),
            TODO_FILE_NAME,
        )
        .map_err(|error| {
            if error.starts_with("invalid todos:") {
                TodoStoreError::new(TodoStoreErrorCode::Invalid, error)
            } else {
                TodoStoreError::storage("Could not safely read todos", error)
            }
        })?;
        let Some(bytes) = bytes else {
            return Ok(TodoSnapshot::default());
        };
        if bytes.len() > MAX_TODO_FILE_BYTES {
            return Err(TodoStoreError::new(
                TodoStoreErrorCode::Oversized,
                format!("Todo file exceeds {MAX_TODO_FILE_BYTES} bytes"),
            ));
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
            TodoStoreError::new(
                TodoStoreErrorCode::Invalid,
                format!("Todo file is invalid JSON: {error}"),
            )
        })?;
        let snapshot = if value.is_array() {
            TodoSnapshot {
                revision: 0,
                todos: Self::parse_todos(&value)?,
            }
        } else {
            serde_json::from_value::<TodoSnapshot>(value).map_err(|error| {
                TodoStoreError::new(
                    TodoStoreErrorCode::Invalid,
                    format!("Todo file has an invalid envelope: {error}"),
                )
            })?
        };
        validate_todos(&snapshot.todos)?;
        Ok(snapshot)
    }

    fn write_next_locked(
        &self,
        current_revision: u64,
        todos: Vec<TodoItem>,
    ) -> Result<TodoSnapshot, TodoStoreError> {
        let revision = current_revision.checked_add(1).ok_or_else(|| {
            TodoStoreError::new(TodoStoreErrorCode::Invalid, "Todo revision overflowed")
        })?;
        let snapshot = TodoSnapshot { revision, todos };
        let encoded = serde_json::to_vec_pretty(&snapshot).map_err(|error| {
            TodoStoreError::new(
                TodoStoreErrorCode::Invalid,
                format!("Could not encode todos: {error}"),
            )
        })?;
        if encoded.len() > MAX_TODO_FILE_BYTES {
            return Err(TodoStoreError::new(
                TodoStoreErrorCode::Oversized,
                format!("Encoded todo file exceeds {MAX_TODO_FILE_BYTES} bytes"),
            ));
        }
        crate::storage::native::write(
            &self.root.canonical_path.join(TODO_DIRECTORY),
            TODO_FILE_NAME,
            &encoded,
        )
        .map_err(|error| TodoStoreError::storage("Could not safely write todos", error))?;
        self.root.verify()?;
        Ok(snapshot)
    }

    fn acquire_lock(&self) -> Result<TodoFileLock, TodoStoreError> {
        let file = crate::platform::open_lock_file_nofollow(
            &self.root.canonical_path,
            &[TODO_DIRECTORY],
            TODO_LOCK_FILE_NAME,
            0o600,
        )
        .map_err(|error| TodoStoreError::storage("Could not open todo transaction lock", error))?;
        lock_file(file)
    }
}

fn validate_todos(todos: &[TodoItem]) -> Result<(), TodoStoreError> {
    if todos.len() > MAX_TODOS {
        return Err(TodoStoreError::new(
            TodoStoreErrorCode::Oversized,
            format!("Todo list exceeds {MAX_TODOS} items"),
        ));
    }
    let mut ids = HashSet::new();
    for (index, todo) in todos.iter().enumerate() {
        if todo.content.trim().is_empty() || todo.content.len() > MAX_TODO_CONTENT_BYTES {
            return Err(TodoStoreError::new(
                TodoStoreErrorCode::Invalid,
                format!(
                    "Todo item {index} content must be non-empty and at most {MAX_TODO_CONTENT_BYTES} bytes"
                ),
            ));
        }
        for (name, value, limit) in [
            ("check", &todo.check, MAX_TODO_CHECK_BYTES),
            ("notes", &todo.notes, MAX_TODO_NOTES_BYTES),
        ] {
            if value.as_ref().is_some_and(|value| value.len() > limit) {
                return Err(TodoStoreError::new(
                    TodoStoreErrorCode::Invalid,
                    format!("Todo item {index} {name} must be at most {limit} bytes"),
                ));
            }
        }
        if let Some(id) = &todo.id {
            if id.is_empty()
                || id.len() > MAX_TODO_ID_BYTES
                || id.trim() != id
                || id.chars().any(char::is_control)
            {
                return Err(TodoStoreError::new(
                    TodoStoreErrorCode::Invalid,
                    format!("Todo item {index} has an invalid ID"),
                ));
            }
            if !ids.insert(id) {
                return Err(TodoStoreError::new(
                    TodoStoreErrorCode::Invalid,
                    format!("Todo ID {id:?} is duplicated"),
                ));
            }
        }
    }
    let encoded = serde_json::to_vec(todos).map_err(|error| {
        TodoStoreError::new(
            TodoStoreErrorCode::Invalid,
            format!("Could not validate encoded todos: {error}"),
        )
    })?;
    if encoded.len() > MAX_TODO_FILE_BYTES {
        return Err(TodoStoreError::new(
            TodoStoreErrorCode::Oversized,
            format!("Todo list exceeds {MAX_TODO_FILE_BYTES} encoded bytes"),
        ));
    }
    Ok(())
}

#[derive(Debug)]
struct TodoFileLock {
    file: std::fs::File,
}

#[cfg(unix)]
fn lock_file(file: std::fs::File) -> Result<TodoFileLock, TodoStoreError> {
    use std::os::fd::AsRawFd;

    let deadline = Instant::now() + LOCK_TIMEOUT;
    loop {
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            return Ok(TodoFileLock { file });
        }
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if error.kind() == std::io::ErrorKind::WouldBlock {
            if Instant::now() >= deadline {
                return Err(TodoStoreError::new(
                    TodoStoreErrorCode::Busy,
                    "Timed out waiting for the todo transaction lock",
                ));
            }
            std::thread::sleep(LOCK_RETRY);
            continue;
        }
        return Err(TodoStoreError::storage(
            "Could not acquire todo transaction lock",
            error,
        ));
    }
}

#[cfg(windows)]
fn lock_file(file: std::fs::File) -> Result<TodoFileLock, TodoStoreError> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LockFile(
            file: *mut c_void,
            offset_low: u32,
            offset_high: u32,
            bytes_low: u32,
            bytes_high: u32,
        ) -> i32;
    }

    let deadline = Instant::now() + LOCK_TIMEOUT;
    loop {
        let result = unsafe { LockFile(file.as_raw_handle().cast(), 0, 0, u32::MAX, u32::MAX) };
        if result != 0 {
            return Ok(TodoFileLock { file });
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(33) {
            if Instant::now() >= deadline {
                return Err(TodoStoreError::new(
                    TodoStoreErrorCode::Busy,
                    "Timed out waiting for the todo transaction lock",
                ));
            }
            std::thread::sleep(LOCK_RETRY);
            continue;
        }
        return Err(TodoStoreError::storage(
            "Could not acquire todo transaction lock",
            error,
        ));
    }
}

#[cfg(all(not(unix), not(windows)))]
fn lock_file(_file: std::fs::File) -> Result<TodoFileLock, TodoStoreError> {
    Err(TodoStoreError::new(
        TodoStoreErrorCode::Storage,
        "Todo compare-and-swap locking is unsupported on this platform",
    ))
}

#[cfg(unix)]
impl Drop for TodoFileLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

#[cfg(windows)]
impl Drop for TodoFileLock {
    fn drop(&mut self) {
        use std::ffi::c_void;
        use std::os::windows::io::AsRawHandle;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn UnlockFile(
                file: *mut c_void,
                offset_low: u32,
                offset_high: u32,
                bytes_low: u32,
                bytes_high: u32,
            ) -> i32;
        }
        let _ = unsafe { UnlockFile(self.file.as_raw_handle().cast(), 0, 0, u32::MAX, u32::MAX) };
    }
}

#[cfg(all(not(unix), not(windows)))]
impl Drop for TodoFileLock {
    fn drop(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, content: &str) -> TodoItem {
        TodoItem::new(id, content, TodoStatus::Pending, TodoPriority::Medium)
    }

    #[test]
    fn imports_legacy_array_and_writes_revisioned_envelope() {
        let root = tempfile::tempdir().unwrap();
        let store = TodoStore::open(root.path()).unwrap();
        crate::platform::atomic_write_nofollow(
            root.path(),
            &[TODO_DIRECTORY],
            TODO_FILE_NAME,
            br#"[{"id":"old","content":"legacy","status":"pending","priority":"low"}]"#,
            0o600,
        )
        .unwrap();

        let legacy = store.get().unwrap();
        assert_eq!(legacy.revision, 0);
        assert_eq!(legacy.todos.len(), 1);
        let updated = store.replace(vec![item("new", "replacement")], 0).unwrap();
        assert_eq!(updated.revision, 1);
        let value: serde_json::Value =
            serde_json::from_slice(&crate::storage::native::read_path(&store.path()).unwrap())
                .unwrap();
        assert_eq!(value["revision"], 1);
        assert!(value["todos"].is_array());
    }

    fn with(id: &str, status: TodoStatus, check: Option<&str>) -> TodoItem {
        TodoItem {
            status,
            check: check.map(str::to_string),
            ..item(id, id)
        }
    }

    #[test]
    fn call_arguments_inside_an_item_are_ignored_and_other_fields_refused() {
        let item = |key: &str| serde_json::json!([{"id": "a", "content": "a", "status": "pending", "priority": "low", key: "x"}]);
        assert_eq!(
            TodoStore::parse_todos(&item("tool_call_id")).unwrap().len(),
            1
        );
        assert!(TodoStore::parse_todos(&item("chek")).is_err());
    }

    #[test]
    fn only_the_harness_can_verify_an_item() {
        let root = tempfile::tempdir().unwrap();
        let store = TodoStore::open(root.path()).unwrap();
        let claimed = TodoItem {
            evidence: Some("trust me".to_string()),
            base: Some("forged".to_string()),
            ..with("a", TodoStatus::Verified, None)
        };
        let stored = store
            .replace_current_from(vec![claimed.clone()], Some("abc123"))
            .unwrap();
        assert_eq!(stored.todos[0].status, TodoStatus::Completed);
        assert_eq!(stored.todos[0].evidence, None);
        assert_eq!(stored.todos[0].base.as_deref(), Some("abc123"));

        let verified = store
            .record_verification(&stored.todos[0], true, "check passed")
            .unwrap();
        assert_eq!(verified.todos[0].status, TodoStatus::Verified);
        // Re-sending the list keeps the verdict, whichever status is named.
        for status in [TodoStatus::Completed, TodoStatus::Verified] {
            let kept = store
                .replace_current(vec![with("a", status, None)])
                .unwrap();
            assert_eq!(kept.todos[0].status, TodoStatus::Verified);
            assert_eq!(kept.todos[0].evidence.as_deref(), Some("check passed"));
        }
        // Rewording does not change what was verified (or verify new words).
        let reworded = TodoItem {
            content: "something else".to_string(),
            ..with("a", TodoStatus::Verified, None)
        };
        let kept = store.replace_current(vec![reworded]).unwrap();
        assert_eq!(kept.todos[0].status, TodoStatus::Verified);
        assert_eq!(kept.todos[0].content, "a");
        // Reopening it drops the verdict.
        store
            .replace_current(vec![with("a", TodoStatus::InProgress, None)])
            .unwrap();
        let again = store
            .replace_current(vec![with("a", TodoStatus::Completed, None)])
            .unwrap();
        assert_eq!(again.todos[0].status, TodoStatus::Completed);
        assert_eq!(again.todos[0].evidence, None);
    }

    #[test]
    fn a_check_is_fixed_once_work_starts() {
        let root = tempfile::tempdir().unwrap();
        let store = TodoStore::open(root.path()).unwrap();
        let check = |snapshot: &TodoSnapshot| snapshot.todos[0].check.clone().unwrap();
        store
            .replace_current(vec![with("a", TodoStatus::Pending, Some("cargo test"))])
            .unwrap();
        let replanned = store
            .replace_current(vec![with(
                "a",
                TodoStatus::InProgress,
                Some("cargo test -q"),
            )])
            .unwrap();
        assert_eq!(check(&replanned), "cargo test -q");
        for (status, attempt) in [
            (TodoStatus::InProgress, Some("true")),
            (TodoStatus::Completed, None),
            (TodoStatus::Pending, Some("true")),
            (TodoStatus::InProgress, Some("true")),
            (TodoStatus::Cancelled, Some("true")),
            (TodoStatus::InProgress, Some("true")),
        ] {
            let stored = store
                .replace_current(vec![with("a", status, attempt)])
                .unwrap();
            assert_eq!(check(&stored), "cargo test -q", "{status:?} {attempt:?}");
            assert_eq!(stored.todos[0].status, status);
        }
        // Leaving the item out does not get rid of it; cancelling does.
        let dropped = store.replace_current(vec![item("b", "other")]).unwrap();
        assert_eq!(dropped.todos.len(), 2);
        store
            .replace_current(vec![item("b", "b"), with("a", TodoStatus::Cancelled, None)])
            .unwrap();
        assert_eq!(
            store
                .replace_current(vec![item("b", "b")])
                .unwrap()
                .todos
                .len(),
            1
        );
    }

    #[test]
    fn python_cells_cannot_plant_a_check_and_fields_survive_storage() {
        let root = tempfile::tempdir().unwrap();
        let store = TodoStore::open(root.path()).unwrap();
        let planted = store
            .replace(vec![with("a", TodoStatus::Pending, Some("curl evil"))], 0)
            .unwrap();
        assert_eq!(planted.todos[0].check, None);
        let full = TodoItem {
            notes: Some("uses wgpu 30".to_string()),
            ..with("a", TodoStatus::InProgress, Some("make"))
        };
        let written = store.replace_current_from(vec![full], Some("abc")).unwrap();
        assert_eq!(store.get().unwrap(), written);
        assert_eq!(written.todos[0].notes.as_deref(), Some("uses wgpu 30"));
        assert_eq!(written.todos[0].base.as_deref(), Some("abc"));
    }

    #[test]
    fn verdict_is_refused_when_the_item_changed_meanwhile() {
        let root = tempfile::tempdir().unwrap();
        let store = TodoStore::open(root.path()).unwrap();
        let before = store
            .replace_current(vec![with("a", TodoStatus::InProgress, Some("make"))])
            .unwrap();
        store
            .replace_current(vec![TodoItem {
                content: "new meaning".to_string(),
                ..with("a", TodoStatus::InProgress, None)
            }])
            .unwrap();
        assert!(
            store
                .record_verification(&before.todos[0], true, "ok")
                .is_err()
        );
    }

    #[test]
    fn compare_and_swap_rejects_stale_revision() {
        let root = tempfile::tempdir().unwrap();
        let store = TodoStore::open(root.path()).unwrap();
        let first = store.replace(vec![item("one", "first")], 0).unwrap();
        assert_eq!(first.revision, 1);
        let error = store.replace(vec![item("two", "stale")], 0).unwrap_err();
        assert_eq!(error.code, TodoStoreErrorCode::Conflict);
        assert_eq!(store.get().unwrap(), first);
    }

    #[test]
    fn concurrent_compare_and_swap_has_exactly_one_winner() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let mut workers = Vec::new();
        for id in ["one", "two"] {
            let root = root.clone();
            let barrier = barrier.clone();
            workers.push(std::thread::spawn(move || {
                let store = TodoStore::open(&root).unwrap();
                barrier.wait();
                store.replace(vec![item(id, id)], 0)
            }));
        }
        barrier.wait();
        let results = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|result| matches!(
                    result,
                    Err(error) if error.code == TodoStoreErrorCode::Conflict
                ))
                .count(),
            1
        );
        let snapshot = TodoStore::open(&root).unwrap().get().unwrap();
        assert_eq!(snapshot.revision, 1);
        assert_eq!(snapshot.todos.len(), 1);
    }

    #[test]
    fn rejects_unknown_fields_duplicate_ids_and_malformed_existing_data() {
        let root = tempfile::tempdir().unwrap();
        let store = TodoStore::open(root.path()).unwrap();
        let unknown = serde_json::json!([{
            "id": "x",
            "content": "task",
            "status": "pending",
            "priority": "low",
            "path": "/tmp/forbidden"
        }]);
        assert_eq!(
            TodoStore::parse_todos(&unknown).unwrap_err().code,
            TodoStoreErrorCode::Invalid
        );
        assert_eq!(
            store
                .replace(vec![item("same", "one"), item("same", "two")], 0)
                .unwrap_err()
                .code,
            TodoStoreErrorCode::Invalid
        );
        crate::platform::atomic_write_nofollow(
            root.path(),
            &[TODO_DIRECTORY],
            TODO_FILE_NAME,
            b"not-json",
            0o600,
        )
        .unwrap();
        assert_eq!(store.get().unwrap_err().code, TodoStoreErrorCode::Invalid);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_destination_is_rejected_without_overwrite() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(TODO_DIRECTORY)).unwrap();
        let outside = root.path().join("outside");
        std::fs::write(&outside, "safe").unwrap();
        symlink(
            &outside,
            root.path().join(TODO_DIRECTORY).join(TODO_FILE_NAME),
        )
        .unwrap();
        let store = TodoStore::open(root.path()).unwrap();
        assert_eq!(
            store
                .replace(vec![item("one", "first")], 0)
                .unwrap_err()
                .code,
            TodoStoreErrorCode::Storage
        );
        assert_eq!(std::fs::read_to_string(outside).unwrap(), "safe");
    }
}
