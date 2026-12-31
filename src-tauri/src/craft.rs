use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

/// Find the CLI without starting an unsupervised `which` child during shutdown.
pub fn craft_cli_path() -> Option<String> {
    let paths = std::env::var_os("PATH")?;
    #[cfg(windows)]
    let names = {
        let extensions =
            std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
        extensions
            .split(';')
            .filter(|extension| !extension.is_empty())
            .map(|extension| format!("craft-anything-cli{extension}"))
            .collect::<Vec<_>>()
    };
    #[cfg(not(windows))]
    let names = ["craft-anything-cli"];

    for directory in std::env::split_paths(&paths) {
        for name in &names {
            let candidate = directory.join(name);
            let Ok(metadata) = fs::metadata(&candidate) else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
            // Resolve relative PATH entries before a tool changes current_dir.
            let path = fs::canonicalize(&candidate).unwrap_or(candidate);
            return Some(path.to_string_lossy().into_owned());
        }
    }
    None
}

/// Serializes first-use project creation: Claude attachment and Preview can
/// ask for the same workspace at the same time, and Craft rejects a directory
/// it did not finish writing.
static PROJECT_INIT_LOCK: Mutex<()> = Mutex::new(());

/// Resolve the workspace once for filesystem work. Craft absolutizes
/// `--project` but not `output_directory`, so every path handed to it must be
/// absolute even when the user typed a relative workspace.
fn workspace_root(workspace: &str) -> std::io::Result<PathBuf> {
    fs::canonicalize(workspace)
}

/// Reopen a valid legacy evidence store (`project.toml`) instead of orphaning
/// its evidence IDs; otherwise use the CLI-owned `.cany` project.
fn craft_project_candidate(root: &std::path::Path) -> PathBuf {
    let legacy = root.join(".rednow").join("craft-project");
    if legacy.join("project.toml").is_file() {
        return legacy;
    }
    root.join(".rednow").join("craft-project.cany")
}

/// Serialize project creation, but let a cancelled caller leave while another
/// caller holds the lock. Never delete an incomplete store: it may contain user
/// evidence.
fn prepare_craft_project_with(
    root: &Path,
    cancelled: impl Fn() -> bool,
    initialize: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let deadline = Instant::now() + PROJECT_INIT_TIMEOUT;
    let _guard = loop {
        if cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Craft initialization cancelled",
            ));
        }
        match PROJECT_INIT_LOCK.try_lock() {
            Ok(guard) => break guard,
            Err(std::sync::TryLockError::Poisoned(error)) => break error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(POLL_INTERVAL);
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Timed out waiting for Craft project initialization",
                ));
            }
        }
    };
    if cancelled() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Craft initialization cancelled",
        ));
    }
    let project = craft_project_candidate(root);
    if project.join("project.toml").is_file() {
        return Ok(project);
    }
    if project.is_dir()
        && fs::read_dir(&project)
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(false)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Craft project at {} is incomplete (no project.toml); remove it to reinitialize",
                project.display()
            ),
        ));
    }
    fs::create_dir_all(root.join(".rednow"))?;
    initialize(&project)?;
    Ok(project)
}

fn project_init_command(cli: &str, project: &Path) -> Command {
    let mut cmd = Command::new(cli);
    // `capabilities` opens (creating if missing) the project, without
    // touching the network or a target.
    cmd.args(["capabilities", "--project"])
        .arg(project)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    cmd
}

fn project_init_error(project: &Path, stderr: &[u8]) -> io::Error {
    io::Error::new(
        io::ErrorKind::Other,
        format!(
            "Craft could not initialize {}: {}",
            project.display(),
            String::from_utf8_lossy(stderr).trim()
        ),
    )
}

/// Agent-side initialization with cancellable lock acquisition and supervised
/// project creation. The flag is checked before/after spawn and while waiting;
/// an atomic flag alone cannot make cancellation and OS spawn indivisible.
pub fn craft_mcp_config_cancellable(workspace: &str, cancel: &AtomicBool) -> Option<String> {
    let state = CraftState::default();
    let result = (|| {
        if cancel.load(Ordering::SeqCst) {
            return None;
        }
        let cli = craft_cli_path()?;
        let root = workspace_root(workspace).ok()?;
        let guard = state.reserve_capture(None).ok()?;
        let project = prepare_craft_project_with(
            &root,
            || cancel.load(Ordering::SeqCst) || guard.cancelled(),
            |project| {
                initialize_project_managed(&guard, &cli, project, || cancel.load(Ordering::SeqCst))
            },
        )
        .ok()?;
        if cancel.load(Ordering::SeqCst) {
            return None;
        }
        write_mcp_config(&root, &project, &cli)
    })();
    // The monitor keeps ownership even if the bounded shutdown wait expires.
    state.shutdown();
    result
}

fn write_mcp_config(root: &Path, project: &Path, cli: &str) -> Option<String> {
    let path = root.join(".rednow").join("mcp.json");
    let config = serde_json::json!({
        "mcpServers": {
            "craft-anything": {
                "command": cli,
                "args": ["mcp", "--all-tools", "--project", project.to_string_lossy(), "--allow-run"]
            }
        }
    });
    fs::write(&path, config.to_string()).ok()?;
    Some(path.to_string_lossy().to_string())
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CraftInfo {
    pub installed: bool,
    pub path: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CraftLogEvent {
    pub id: String,
    pub line: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CraftStatusEvent {
    pub id: String,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub tool: String,
}

const POLL_INTERVAL: Duration = Duration::from_millis(25);
const STOP_TIMEOUT: Duration = Duration::from_secs(2);
const PROJECT_INIT_TIMEOUT: Duration = Duration::from_secs(60);
const TOOL_OUTPUT_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
const TOOL_LINE_LIMIT: usize = 64 * 1024;
const CAPTURE_LINE_LIMIT: usize = 8 * 1024 * 1024;
const STDERR_TAIL_LIMIT: usize = 4096;
const QUEUED_LOG_LIMIT: usize = 256;

// Identity is independent of a client-supplied ID, which may be reused.
type RunToken = Arc<()>;
type StatusSink = Arc<dyn Fn(CraftStatusEvent) + Send + Sync>;
type LogSink = Arc<dyn Fn(CraftLogEvent) + Send + Sync>;
type EventTask = Box<dyn FnOnce() + Send>;

#[derive(Clone)]
struct EventDispatcher {
    sender: mpsc::Sender<EventTask>,
    queued_logs: Arc<AtomicUsize>,
}

impl EventDispatcher {
    fn new() -> Option<Self> {
        let (sender, receiver) = mpsc::channel::<EventTask>();
        thread::Builder::new()
            .name("rednow-craft-events".to_string())
            .spawn(move || {
                for event in receiver {
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(event)).is_err() {
                        log::warn!("A Craft event listener panicked");
                    }
                }
            })
            .ok()?;
        Some(Self {
            sender,
            queued_logs: Arc::new(AtomicUsize::new(0)),
        })
    }

    fn enqueue(&self, is_log: bool, event: impl FnOnce() + Send + 'static) {
        if is_log && self.queued_logs.fetch_add(1, Ordering::SeqCst) >= QUEUED_LOG_LIMIT {
            self.queued_logs.fetch_sub(1, Ordering::SeqCst);
            return;
        }
        let count = self.queued_logs.clone();
        if self
            .sender
            .send(Box::new(move || {
                if is_log {
                    count.fetch_sub(1, Ordering::SeqCst);
                }
                event();
            }))
            .is_err()
            && is_log
        {
            self.queued_logs.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

#[derive(Clone)]
pub struct CraftState {
    runtime: Arc<Mutex<CraftRuntime>>,
    events: Option<EventDispatcher>,
}

impl Default for CraftState {
    fn default() -> Self {
        Self {
            runtime: Arc::new(Mutex::new(CraftRuntime::default())),
            events: EventDispatcher::new(),
        }
    }
}

#[derive(Default)]
struct CraftRuntime {
    shutting_down: bool,
    tools: HashMap<String, ToolRun>,
    capture: Option<CaptureRun>,
}

struct ToolRun {
    token: RunToken,
    child: Option<Child>,
    tool: String,
    workspace: String,
    status_sink: Option<StatusSink>,
    readers: Arc<AtomicUsize>,
    exited_at: Option<Instant>,
    terminating: bool,
}

struct CaptureRun {
    token: RunToken,
    request_id: Option<String>,
    cancel: Arc<AtomicBool>,
    child: Option<Child>,
    finished: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct CraftRuntimeSnapshot {
    pub active_tool_count: usize,
    pub active_tools: Vec<CraftActiveTool>,
    pub capturing: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct CraftActiveTool {
    id: String,
    tool: String,
    workspace: String,
    stoppable: bool,
}

impl CraftState {
    fn snapshot(&self) -> CraftRuntimeSnapshot {
        let runtime = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let mut active_tools: Vec<_> = runtime.tools.iter().filter_map(|(id, run)| {
            run.child.as_ref().map(|_| CraftActiveTool {
                id: id.clone(),
                tool: run.tool.clone(),
                workspace: run.workspace.clone(),
                stoppable: !run.terminating && run.exited_at.is_none(),
            })
        }).collect();
        active_tools.sort_by(|a, b| a.id.cmp(&b.id));
        CraftRuntimeSnapshot {
            active_tool_count: runtime.tools.len(),
            active_tools,
            capturing: runtime.capture.is_some(),
        }
    }

    fn reserve_tool(&self, id: &str, workspace: &str) -> Result<ToolReservation, String> {
        let mut runtime = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if runtime.shutting_down {
            return Err("Craft is shutting down".to_string());
        }
        if self.events.is_none() {
            return Err("Failed to start Craft event dispatcher".to_string());
        }
        if runtime.tools.contains_key(id) {
            return Err(format!("Tool run '{}' is already active", id));
        }
        let token = Arc::new(());
        runtime.tools.insert(
            id.to_string(),
            ToolRun {
                token: token.clone(),
                child: None,
                tool: String::new(),
                workspace: workspace.to_string(),
                status_sink: None,
                readers: Arc::new(AtomicUsize::new(0)),
                exited_at: None,
                terminating: false,
            },
        );
        Ok(ToolReservation {
            state: self.clone(),
            id: id.to_string(),
            token,
            armed: true,
        })
    }

    fn reserve_capture(&self, request_id: Option<String>) -> Result<CaptureGuard, String> {
        let mut runtime = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if runtime.shutting_down {
            return Err("Craft is shutting down".to_string());
        }
        if self.events.is_none() {
            return Err("Failed to start Craft event dispatcher".to_string());
        }
        if runtime.capture.is_some() {
            return Err("A capture is already running — wait for it to finish".to_string());
        }
        let token = Arc::new(());
        let cancel = Arc::new(AtomicBool::new(false));
        runtime.capture = Some(CaptureRun {
            token: token.clone(),
            request_id,
            cancel: cancel.clone(),
            child: None,
            finished: false,
        });
        let state = self.clone();
        let monitor_token = token.clone();
        if let Err(error) = thread::Builder::new()
            .name("rednow-craft-capture-monitor".to_string())
            .spawn(move || monitor_capture(state, monitor_token))
        {
            runtime.capture = None;
            return Err(format!("Failed to start capture supervisor: {error}"));
        }
        Ok(CaptureGuard {
            state: self.clone(),
            token,
            cancel,
        })
    }

    fn cancel_capture(&self, request_id: &str) -> Result<(), String> {
        let mut runtime = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let capture = runtime.capture.as_mut()
            .filter(|run| !run.finished && run.request_id.as_deref() == Some(request_id))
            .ok_or("This preview capture is no longer active")?;
        capture.cancel.store(true, Ordering::SeqCst);
        // Also interrupt an MCP pipe write if the child has stopped reading.
        if let Some(child) = capture.child.as_mut() {
            let _ = child.kill();
        }
        Ok(())
    }

    fn stop_tool(&self, id: &str) -> Result<(), String> {
        let token = {
            let mut runtime = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            let Some(run) = runtime.tools.get_mut(id) else {
                return Err(format!("Tool run '{}' is not active", id));
            };
            let token = run.token.clone();
            if let Some(child) = run.child.as_mut() {
                run.terminating = true;
                if let Err(error) = child.kill() {
                    // Killing an already exited process can fail; try_wait also reaps it.
                    if !matches!(child.try_wait(), Ok(Some(_))) {
                        return Err(format!("Failed to stop tool run '{}': {}", id, error));
                    }
                }
            } else {
                // Cancel a reserved start before it can spawn.
                runtime.tools.remove(id);
                return Ok(());
            }
            token
        };

        // The monitor owns reaping and the final event. Do not claim success
        // until it has reaped this particular run.
        let deadline = Instant::now() + STOP_TIMEOUT;
        loop {
            let still_active = self
                .runtime
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .tools
                .get(id)
                .is_some_and(|run| Arc::ptr_eq(&run.token, &token));
            if !still_active {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!("Tool run '{}' has not exited yet", id));
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    /// Prevent future starts, kill direct children, and wait briefly for their
    /// supervisors to reap them. If the OS cannot terminate a child in time,
    /// its supervisor retains ownership and continues trying in the background.
    /// This is best-effort direct-child cleanup, not process-tree sandboxing.
    pub fn shutdown(&self) {
        {
            let mut runtime = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            runtime.shutting_down = true;
            runtime.tools.retain(|_, run| {
                if let Some(child) = run.child.as_mut() {
                    run.terminating = true;
                    let _ = child.kill();
                    true
                } else {
                    false
                }
            });
            if let Some(capture) = runtime.capture.as_mut() {
                capture.finished = true;
                if let Some(child) = capture.child.as_mut() {
                    let _ = child.kill();
                } else {
                    runtime.capture = None;
                }
            }
        }
        let deadline = Instant::now() + STOP_TIMEOUT;
        loop {
            let runtime = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
            if runtime.tools.is_empty() && runtime.capture.is_none() {
                return;
            }
            drop(runtime);
            if Instant::now() >= deadline {
                log::warn!(
                    "Craft children did not all exit before the shutdown deadline; supervisors will continue reaping"
                );
                return;
            }
            thread::sleep(POLL_INTERVAL);
        }
    }
}

#[tauri::command]
pub fn craft_runtime_snapshot(state: tauri::State<CraftState>) -> CraftRuntimeSnapshot {
    state.snapshot()
}

struct ToolReservation {
    state: CraftState,
    id: String,
    token: RunToken,
    armed: bool,
}

impl Drop for ToolReservation {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut runtime = self.state.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(run) = runtime.tools.get_mut(&self.id)
            && Arc::ptr_eq(&run.token, &self.token)
        {
            if let Some(child) = run.child.as_mut() {
                run.terminating = true;
                let _ = child.kill();
            } else {
                runtime.tools.remove(&self.id);
            }
        }
    }
}

struct CaptureGuard {
    state: CraftState,
    token: RunToken,
    cancel: Arc<AtomicBool>,
}

struct ChildPipes {
    stdin: Option<std::process::ChildStdin>,
    stdout: Option<std::process::ChildStdout>,
    stderr: Option<ChildStderr>,
}

impl CaptureGuard {
    fn cancelled(&self) -> bool {
        let runtime = self.state.runtime.lock().unwrap_or_else(|e| e.into_inner());
        self.cancel.load(Ordering::SeqCst) || runtime.shutting_down
            || !runtime.capture.as_ref().is_some_and(|capture| {
                Arc::ptr_eq(&capture.token, &self.token) && !capture.finished
            })
    }

    fn request_stop(&self) {
        let mut runtime = self.state.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(capture) = runtime.capture.as_mut()
            && Arc::ptr_eq(&capture.token, &self.token)
        {
            capture.finished = true;
            if let Some(child) = capture.child.as_mut() {
                let _ = child.kill();
            } else {
                runtime.capture = None;
            }
        }
    }

    fn stop_and_reap(&self) {
        self.request_stop();
        let deadline = Instant::now() + STOP_TIMEOUT;
        loop {
            let active = self
                .state
                .runtime
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .capture
                .as_ref()
                .is_some_and(|capture| Arc::ptr_eq(&capture.token, &self.token));
            if !active {
                return;
            }
            if Instant::now() >= deadline {
                log::warn!(
                    "Craft project initializer did not exit before the cleanup deadline; its supervisor will continue reaping"
                );
                return;
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn emit_if_active(&self, emit: impl FnOnce() + Send + 'static) {
        let runtime = self.state.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if !runtime.shutting_down
            && runtime.capture.as_ref().is_some_and(|capture| {
                Arc::ptr_eq(&capture.token, &self.token) && !capture.finished
            })
            && let Some(events) = &self.state.events
        {
            events.enqueue(false, emit);
        }
    }

    fn spawn(&self, cmd: &mut Command) -> io::Result<ChildPipes> {
        let mut runtime = self.state.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if runtime.shutting_down {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Craft is shutting down",
            ));
        }
        let capture = runtime
            .capture
            .as_mut()
            .filter(|capture| Arc::ptr_eq(&capture.token, &self.token) && !capture.finished && !self.cancel.load(Ordering::SeqCst))
            .ok_or_else(|| io::Error::new(io::ErrorKind::Interrupted, "Capture was cancelled"))?;
        if capture.child.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Capture already has a child",
            ));
        }
        // Spawn and registration share the shutdown lock: after shutdown has
        // acquired it, no delayed capture worker can start another child.
        let mut child = cmd.spawn()?;
        let pipes = ChildPipes {
            stdin: child.stdin.take(),
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
        };
        capture.child = Some(child);
        Ok(pipes)
    }

    fn try_wait(&self) -> io::Result<Option<ExitStatus>> {
        let mut runtime = self.state.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if runtime.shutting_down {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Craft is shutting down",
            ));
        }
        let capture = runtime
            .capture
            .as_mut()
            .filter(|capture| Arc::ptr_eq(&capture.token, &self.token) && !capture.finished)
            .ok_or_else(|| io::Error::new(io::ErrorKind::Interrupted, "Capture was cancelled"))?;
        let child = capture.child.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "Capture child is not running")
        })?;
        let status = child.try_wait()?;
        if status.is_some() {
            // try_wait(Some) has reaped the child; preserve the reservation for
            // the next project-init/MCP phase.
            capture.child = None;
        }
        Ok(status)
    }
}

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        self.request_stop();
    }
}

fn monitor_capture(state: CraftState, token: RunToken) {
    loop {
        {
            let mut runtime = state.runtime.lock().unwrap_or_else(|e| e.into_inner());
            let shutting_down = runtime.shutting_down;
            let Some(capture) = runtime
                .capture
                .as_mut()
                .filter(|capture| Arc::ptr_eq(&capture.token, &token))
            else {
                return;
            };
            let finished = capture.finished || shutting_down;
            let reaped = match capture.child.as_mut() {
                Some(child) => match child.try_wait() {
                    Ok(Some(_)) => true,
                    Ok(None) | Err(_) => {
                        if finished {
                            let _ = child.kill();
                        }
                        false
                    }
                },
                None => true,
            };
            if finished && reaped {
                runtime.capture = None;
                return;
            }
        }
        thread::sleep(POLL_INTERVAL);
    }
}

struct StderrTail {
    bytes: Arc<Mutex<Vec<u8>>>,
    done: Arc<AtomicBool>,
}

impl StderrTail {
    fn new(stderr: Option<ChildStderr>) -> Self {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(stderr.is_none()));
        if let Some(mut stderr) = stderr {
            let captured = bytes.clone();
            let reader_done = done.clone();
            if thread::Builder::new()
                .name("rednow-craft-stderr".to_string())
                .spawn(move || {
                    let mut chunk = [0u8; 1024];
                    while let Ok(read) = stderr.read(&mut chunk) {
                        if read == 0 {
                            break;
                        }
                        let mut tail: std::sync::MutexGuard<'_, Vec<u8>> =
                            captured.lock().unwrap_or_else(|e| e.into_inner());
                        tail.extend_from_slice(&chunk[..read]);
                        if tail.len() > STDERR_TAIL_LIMIT {
                            let excess = tail.len() - STDERR_TAIL_LIMIT;
                            tail.drain(..excess);
                        }
                    }
                    reader_done.store(true, Ordering::SeqCst);
                })
                .is_err()
            {
                done.store(true, Ordering::SeqCst);
            }
        }
        Self { bytes, done }
    }

    fn snapshot(&self, drain_for: Duration) -> Vec<u8> {
        let deadline = Instant::now() + drain_for;
        while !self.done.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        self.bytes.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

fn initialize_project_managed(
    guard: &CaptureGuard,
    cli: &str,
    project: &Path,
    cancelled: impl Fn() -> bool,
) -> io::Result<()> {
    initialize_project_command_managed(
        guard,
        &mut project_init_command(cli, project),
        project,
        cancelled,
    )
}

fn initialize_project_command_managed(
    guard: &CaptureGuard,
    command: &mut Command,
    project: &Path,
    cancelled: impl Fn() -> bool,
) -> io::Result<()> {
    if cancelled() || guard.cancelled() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Craft initialization cancelled",
        ));
    }
    let pipes = guard.spawn(command)?;
    let stderr = StderrTail::new(pipes.stderr);
    let deadline = Instant::now() + PROJECT_INIT_TIMEOUT;
    let result = (|| {
        loop {
            if cancelled() || guard.cancelled() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Craft initialization cancelled",
                ));
            }
            if let Some(status) = guard.try_wait()? {
                if !status.success() || !project.join("project.toml").is_file() {
                    return Err(project_init_error(
                        project,
                        &stderr.snapshot(Duration::from_millis(100)),
                    ));
                }
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Craft project initialization timed out",
                ));
            }
            thread::sleep(POLL_INTERVAL);
        }
    })();
    if result.is_err() {
        // Keep the project-init lock through ordinary kill/reap, so another
        // initializer cannot race a cancelled process still writing the store.
        guard.stop_and_reap();
    }
    result
}

#[tauri::command]
pub fn detect_craft_anything() -> CraftInfo {
    match craft_cli_path() {
        Some(path) => {
            let version = Command::new(&path)
                .arg("--version")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
            CraftInfo {
                installed: true,
                path: Some(path),
                version,
            }
        }
        None => CraftInfo {
            installed: false,
            path: None,
            version: None,
        },
    }
}

impl ToolReservation {
    fn start(
        &mut self,
        cmd: &mut Command,
        tool: String,
        status_sink: StatusSink,
        log_sink: LogSink,
    ) -> Result<u32, String> {
        let mut runtime = self.state.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if runtime.shutting_down {
            return Err("Craft is shutting down".to_string());
        }
        if !runtime
            .tools
            .get(&self.id)
            .is_some_and(|run| Arc::ptr_eq(&run.token, &self.token))
        {
            return Err("Tool start was cancelled".to_string());
        }
        let dispatcher = self
            .state
            .events
            .clone()
            .ok_or_else(|| "Craft event dispatcher is unavailable".to_string())?;
        let log_dispatcher = dispatcher.clone();
        let status_sink: StatusSink = Arc::new(move |event| {
            let sink = status_sink.clone();
            dispatcher.enqueue(false, move || sink(event));
        });
        let log_sink: LogSink = Arc::new(move |event| {
            let sink = log_sink.clone();
            log_dispatcher.enqueue(true, move || sink(event));
        });

        // Start the supervisor first, so a successfully spawned child always
        // has an owner capable of reaping it, even if thread creation fails.
        let state = self.state.clone();
        let id = self.id.clone();
        let token = self.token.clone();
        thread::Builder::new()
            .name("rednow-craft-tool-monitor".to_string())
            .spawn(move || monitor_tool(state, id, token))
            .map_err(|error| format!("Failed to start tool supervisor: {error}"))?;

        // The same lock serializes spawn/registration, stop, and shutdown.
        let mut child = cmd.spawn().map_err(|error| error.to_string())?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let run = runtime.tools.get_mut(&self.id).unwrap();
        run.child = Some(child);
        run.tool = tool.clone();
        run.status_sink = Some(status_sink.clone());
        let readers = run.readers.clone();
        if let Some(stdout) = stdout {
            start_tool_reader(
                stdout,
                false,
                self.state.clone(),
                self.id.clone(),
                self.token.clone(),
                log_sink.clone(),
                readers.clone(),
            );
        }
        if let Some(stderr) = stderr {
            start_tool_reader(
                stderr,
                true,
                self.state.clone(),
                self.id.clone(),
                self.token.clone(),
                log_sink,
                readers,
            );
        }
        // Enqueue under the lifecycle lock to order events against replacement
        // starts; the dispatcher invokes listeners without holding that lock.
        status_sink(CraftStatusEvent {
            id: self.id.clone(),
            running: true,
            exit_code: None,
            tool,
        });
        self.armed = false;
        Ok(pid)
    }
}

fn monitor_tool(state: CraftState, id: String, token: RunToken) {
    let mut reported_wait_error = false;
    loop {
        {
            let mut runtime = state.runtime.lock().unwrap_or_else(|e| e.into_inner());
            let shutting_down = runtime.shutting_down;
            let Some(run) = runtime
                .tools
                .get_mut(&id)
                .filter(|run| Arc::ptr_eq(&run.token, &token))
            else {
                return;
            };
            let mut exit_code = None;
            if let Some(child) = run.child.as_mut() {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        let exited_at = *run.exited_at.get_or_insert_with(Instant::now);
                        if shutting_down
                            || run.readers.load(Ordering::SeqCst) == 0
                            || exited_at.elapsed() >= TOOL_OUTPUT_DRAIN_TIMEOUT
                        {
                            exit_code = Some(status.code().unwrap_or(-1));
                        }
                    }
                    Ok(None) => {
                        if run.terminating || shutting_down {
                            let _ = child.kill();
                        }
                    }
                    Err(error) => {
                        if !reported_wait_error {
                            log::warn!(
                                "Could not poll a Craft child; its supervisor will keep trying: {error}"
                            );
                            reported_wait_error = true;
                        }
                        if run.terminating || shutting_down {
                            let _ = child.kill();
                        }
                    }
                }
            }
            if let Some(exit_code) = exit_code {
                let run = runtime.tools.remove(&id).unwrap();
                if let Some(status_sink) = run.status_sink {
                    status_sink(CraftStatusEvent {
                        id: id.clone(),
                        running: false,
                        exit_code: Some(exit_code),
                        tool: run.tool,
                    });
                }
                return;
            }
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn start_tool_reader<R: Read + Send + 'static>(
    stream: R,
    is_stderr: bool,
    state: CraftState,
    id: String,
    token: RunToken,
    sink: LogSink,
    readers: Arc<AtomicUsize>,
) {
    readers.fetch_add(1, Ordering::SeqCst);
    let count = readers.clone();
    if thread::Builder::new()
        .name("rednow-craft-output".to_string())
        .spawn(move || {
            let mut reader = BufReader::new(stream);
            while let Ok(Some((line, truncated))) = read_bounded_line(&mut reader, TOOL_LINE_LIMIT)
            {
                let runtime = state.runtime.lock().unwrap_or_else(|e| e.into_inner());
                if !runtime
                    .tools
                    .get(&id)
                    .is_some_and(|run| Arc::ptr_eq(&run.token, &token))
                {
                    break;
                }
                let prefix = if is_stderr { "[err] " } else { "" };
                let suffix = if truncated { " [line truncated]" } else { "" };
                sink(CraftLogEvent {
                    id: id.clone(),
                    line: format!("{prefix}{line}{suffix}"),
                });
            }
            count.fetch_sub(1, Ordering::SeqCst);
        })
        .is_err()
    {
        readers.fetch_sub(1, Ordering::SeqCst);
        log::warn!("Could not start a Craft output reader");
    }
}

/// Drain the entire line while retaining at most `limit` bytes.
fn read_bounded_line(
    reader: &mut impl BufRead,
    limit: usize,
) -> io::Result<Option<(String, bool)>> {
    let mut bytes = Vec::new();
    let mut truncated = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if bytes.is_empty() && !truncated {
                return Ok(None);
            }
            break;
        }
        let end = available.iter().position(|byte| *byte == b'\n');
        let content_len = end.unwrap_or(available.len());
        let keep = content_len.min(limit.saturating_sub(bytes.len()));
        bytes.extend_from_slice(&available[..keep]);
        truncated |= keep < content_len;
        let consumed = end.map_or(available.len(), |index| index + 1);
        reader.consume(consumed);
        if end.is_some() {
            break;
        }
    }
    if !truncated && bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    Ok(Some((
        String::from_utf8_lossy(&bytes).into_owned(),
        truncated,
    )))
}

/// Run a craft-anything tool as a supervised subprocess.
#[tauri::command]
pub fn craft_tool_run(
    app: AppHandle,
    state: tauri::State<CraftState>,
    id: String,
    workspace: String,
    tool: String,
    args: Vec<String>,
) -> Result<(), String> {
    let mut reservation = state.reserve_tool(&id, &workspace)?;
    let cli = craft_cli_path()
        .ok_or_else(|| "craft-anything-cli is not installed. Install it with `cargo install --path apps/craft-anything-cli` from github.com/storytold/craft-anything".to_string())?;
    let subcommand = tool.replace('_', "-");
    let mut cmd = Command::new(&cli);
    cmd.arg(&subcommand)
        .args(&args)
        .current_dir(&workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let status_app = app.clone();
    let status_sink = Arc::new(move |event: CraftStatusEvent| {
        let _ = status_app.emit("craft:status", event);
    });
    let log_sink = Arc::new(move |event: CraftLogEvent| {
        let _ = app.emit("craft:log", event);
    });
    reservation
        .start(&mut cmd, tool, status_sink, log_sink)
        .map(|_| ())
        .map_err(|error| format!("Failed to run craft-anything-cli {}: {}", subcommand, error))
}

#[tauri::command(async)]
pub fn craft_tool_stop(state: tauri::State<CraftState>, id: String) -> Result<(), String> {
    state.stop_tool(&id)
}

/// List every craft-anything tool (the CLI's own catalog).
#[tauri::command]
pub fn craft_list_commands() -> Result<Vec<String>, String> {
    let cli = craft_cli_path().ok_or_else(|| "craft-anything-cli is not installed".to_string())?;

    let output = Command::new(&cli)
        .arg("commands")
        .output()
        .map_err(|e| e.to_string())?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).to_string());
    }

    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PreviewCaptureEvent {
    pub request_id: String,
    pub stage: String, // "running" | "done" | "error"
    pub message: String,
    pub directory: Option<String>,
    pub workspace: String,
}

/// Wonder parity: `wonderDesktop.previewCapturePage` — clean-room capture of
/// the previewed URL (screenshot at 1440/390, measured layout, tokens, a11y
/// tree) into `<workspace>/.rednow/captures/<ts>/`. Drives one craft-anything
/// MCP session over stdio — the web tools are session-scoped, so the stateless
/// CLI cannot hold the page open.
#[tauri::command]
pub fn preview_capture(
    app: AppHandle,
    state: tauri::State<CraftState>,
    request_id: String,
    url: String,
    workspace: String,
) -> Result<(), String> {
    let capture_guard = state.reserve_capture(Some(request_id.clone()))?;
    thread::Builder::new()
        .name("rednow-preview-capture".to_string())
        .spawn(move || {
            let events = capture_guard.state.events.clone();
            let send = |stage: &str, message: String, directory: Option<String>| {
                let event = PreviewCaptureEvent {
                    request_id: request_id.clone(),
                    stage: stage.to_string(),
                    message,
                    directory,
                    workspace: workspace.clone(),
                };
                let app = app.clone();
                move || { let _ = app.emit("preview:capture", event); }
            };
            let terminal = std::cell::RefCell::new(None);
            let emit = |guard: &CaptureGuard, stage: &str, message: String, directory: Option<String>| {
                if stage == "running" {
                    guard.emit_if_active(send(stage, message, directory));
                } else {
                    terminal.replace(Some((stage == "done", message, directory)));
                }
            };
            emit(&capture_guard, "running", "Preparing Craft project...".into(), None);
            let result = prepare_preview_capture(&capture_guard, &workspace);
            match result {
                Ok((command, out_dir)) => {
                    emit(&capture_guard, "running", "Opening page in Craft...".into(), None);
                    run_capture_session(&capture_guard, command, emit, url, out_dir);
                }
                Err(error) => { terminal.replace(Some((false, error, None))); }
            }
            capture_guard.stop_and_reap();
            let cancelled = capture_guard.cancel.load(Ordering::SeqCst);
            let (done, message, directory) = terminal.into_inner()
                .unwrap_or_else(|| (false, "Capture stopped before producing a result".into(), None));
            let notify = if cancelled {
                send("cancelled", "Capture cancelled.".into(), None)
            } else {
                send(if done { "done" } else { "error" }, message, directory)
            };
            if let Some(events) = events {
                events.enqueue(false, notify);
            }
        })
        .map_err(|e| format!("Failed to start capture worker: {e}"))?;
    Ok(())
}

#[tauri::command]
pub fn cancel_preview_capture(state: tauri::State<CraftState>, request_id: String) -> Result<(), String> {
    state.cancel_capture(&request_id)
}

fn prepare_preview_capture(capture_guard: &CaptureGuard, workspace: &str) -> Result<(Command, String), String> {
    let cli = craft_cli_path().ok_or_else(|| "craft-anything-cli is not installed".to_string())?;
    let root = workspace_root(workspace)
        .map_err(|e| format!("Workspace path cannot be resolved: {e}"))?;
    // Project initialization is also a supervised capture child.
    let project_dir = prepare_craft_project_with(
        &root,
        || capture_guard.cancelled(),
        |project| initialize_project_managed(capture_guard, &cli, project, || false),
    )
    .map_err(|e| format!("Failed to prepare Craft project: {e}"))?;

    // web_site_capture requires a nonexistent destination: create only the parent.
    let captures_root = root.join(".rednow").join("captures");
    fs::create_dir_all(&captures_root).map_err(|e| e.to_string())?;
    let out_dir = captures_root.join(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .to_string(),
    );
    Ok((capture_mcp_command(&cli, &project_dir), out_dir.to_string_lossy().into_owned()))
}

fn capture_mcp_command(cli: &str, project: &Path) -> Command {
    // Permissions remain confined to this clean-room capture session.
    let mut command = Command::new(cli);
    command
        .args([
            "mcp",
            "--all-tools",
            "--restricted",
            "--allow-web",
            "--allow-capture",
            "--project",
        ])
        .arg(project)
        .args(["--allow-run", "--clean-room"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn run_capture_session(
    guard: &CaptureGuard,
    mut command: Command,
    emit: impl Fn(&CaptureGuard, &str, String, Option<String>),
    url: String,
    out_dir_str: String,
) {
    let pipes = match guard.spawn(&mut command) {
        Ok(pipes) => pipes,
        Err(error) => {
            emit(
                &guard,
                "error",
                format!("Failed to start craft MCP: {error}"),
                None,
            );
            return;
        }
    };
    let stderr_tail = StderrTail::new(pipes.stderr);
    let fail = |msg: String| {
        let tail = stderr_tail.snapshot(Duration::from_millis(50));
        let diagnosis = String::from_utf8_lossy(&tail).trim().to_string();
        let message = if diagnosis.is_empty() {
            msg
        } else {
            format!("{} — Craft stderr: {}", msg, diagnosis)
        };
        emit(&guard, "error", message, None);
    };
    let (Some(mut stdin), Some(stdout)) = (pipes.stdin, pipes.stdout) else {
        return fail("Failed to open MCP session pipes".to_string());
    };
    // Bound both each response and the number of queued responses.
    let (tx, rx) = mpsc::sync_channel::<Result<String, String>>(4);
    if let Err(error) = thread::Builder::new()
        .name("rednow-craft-mcp-output".to_string())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                match read_bounded_line(&mut reader, CAPTURE_LINE_LIMIT) {
                    Ok(Some((_, true))) => {
                        let _ = tx.send(Err("MCP response exceeded the 8 MiB limit".to_string()));
                        break;
                    }
                    Ok(Some((line, false))) => {
                        if tx.send(Ok(line)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(_) => {
                        let _ = tx.send(Err("Could not read MCP output".to_string()));
                        break;
                    }
                }
            }
        })
    {
        return fail(format!("Failed to start MCP output reader: {error}"));
    }
    let mut next_id = 0u64;
    let mut session_exit: Option<(Instant, ExitStatus)> = None;

    macro_rules! call {
            ($method:expr, $params:expr, $timeout_secs:expr) => {{
                next_id += 1;
                let id = next_id;
                let msg = serde_json::json!({
                    "jsonrpc": "2.0", "method": $method, "params": $params, "id": id,
                });
                if guard.cancelled() {
                    return;
                }
                if writeln!(stdin, "{}", msg).and_then(|_| stdin.flush()).is_err() {
                    return fail("MCP session closed while sending".to_string());
                }
                let deadline = Instant::now() + Duration::from_secs($timeout_secs);
                loop {
                    if guard.cancelled() {
                        return;
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return fail(format!("Timed out waiting for {} (id {})", $method, id));
                    }
                    let line = match rx.recv_timeout(remaining.min(Duration::from_millis(100))) {
                        Ok(Ok(line)) => line,
                        Ok(Err(error)) => return fail(error),
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            return fail(format!("MCP session closed waiting for {}", $method));
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if let Some((exited_at, status)) = session_exit {
                                if exited_at.elapsed() >= TOOL_OUTPUT_DRAIN_TIMEOUT {
                                    return fail(format!("MCP session exited waiting for {} ({})", $method, status));
                                }
                            } else {
                                match guard.try_wait() {
                                    Ok(Some(status)) => session_exit = Some((Instant::now(), status)),
                                    Ok(None) => {}
                                    Err(_) if guard.cancelled() => return,
                                    Err(_) => return fail("Could not monitor MCP session".to_string()),
                                }
                            }
                            continue;
                        }
                    };
                    let parsed: serde_json::Value = match serde_json::from_str(&line) {
                        Ok(value) => value,
                        Err(_) => continue,
                    };
                    if parsed.get("id").and_then(|value| value.as_u64()) == Some(id) {
                        if parsed.get("error").is_some() {
                            let error = parsed.get("error").and_then(|value| value.get("message"))
                                .and_then(|value| value.as_str()).unwrap_or("unknown error");
                            return fail(format!("{} failed: {}", $method, error));
                        }
                        if parsed.pointer("/result/isError").and_then(|value| value.as_bool()).unwrap_or(false) {
                            let text = parsed.pointer("/result/content/0/text")
                                .and_then(|value| value.as_str()).unwrap_or("tool failed");
                            return fail(format!("{} failed: {}", $method, text));
                        }
                        break parsed.get("result").cloned().unwrap_or(serde_json::Value::Null);
                    }
                }
            }};
        }

    // All calls use the same MCP process and the original capture permissions.
    call!(
        "initialize",
        serde_json::json!({ "protocolVersion": "2025-06-18", "capabilities": {},
              "clientInfo": { "name": "rednow-preview", "version": "0.1.0" } }),
        30
    );
    let _ = writeln!(
        stdin,
        "{}",
        serde_json::json!({
            "jsonrpc": "2.0", "method": "notifications/initialized"
        })
    );
    let _ = stdin.flush();
    call!(
        "tools/call",
        serde_json::json!({ "name": "web_site_open", "arguments": { "url": url } }),
        120
    );
    emit(
        &guard,
        "running",
        "Capturing layout, tokens and screenshots…".to_string(),
        None,
    );
    call!(
        "tools/call",
        serde_json::json!({ "name": "web_site_capture", "arguments": { "output_directory": out_dir_str } }),
        180
    );

    // Graceful exit first; the guard/supervisor kill and reap on timeout.
    drop(stdin);
    if session_exit.is_none() {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match guard.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => thread::sleep(POLL_INTERVAL),
                _ => break,
            }
        }
    }
    // Emit before releasing the reservation so a replacement capture cannot
    // receive this run's final status after its own start event.
    emit(
        &guard,
        "done",
        format!("Captured to {}", out_dir_str),
        Some(out_dir_str),
    );
}

#[cfg(test)]
mod capture_tests {
    use super::*;

    #[test]
    fn project_preparation_prefers_valid_legacy_store_and_rejects_incomplete_cany() {
        struct TestWorkspace(PathBuf);
        impl Drop for TestWorkspace {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let path = std::env::temp_dir().join(format!(
            "rednow-craft-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        let workspace = TestWorkspace(path);

        // A legacy `craft.json`-only directory is not a valid evidence store
        // and must not be reopened; the CLI-owned path is used instead.
        let legacy = workspace.0.join(".rednow/craft-project");
        fs::create_dir_all(&legacy).unwrap();
        let bootstrap = legacy.join("craft.json");
        fs::write(&bootstrap, "legacy bootstrap data").unwrap();
        let project = craft_project_candidate(&workspace.0);
        assert_eq!(project, workspace.0.join(".rednow/craft-project.cany"));

        // A legacy store with `project.toml` is valid and must be preferred so
        // existing evidence IDs stay reachable.
        fs::write(legacy.join("project.toml"), "schema = 1\n").unwrap();
        assert_eq!(craft_project_candidate(&workspace.0), legacy);

        // The broken bootstrap is never modified.
        assert_eq!(
            fs::read_to_string(&bootstrap).unwrap(),
            "legacy bootstrap data"
        );

        // An interrupted CLI initialization leaves a nonempty `.cany` without
        // a manifest; treat that as a diagnosable failure, not a retry loop.
        fs::remove_dir_all(&legacy).unwrap();
        let cany = workspace.0.join(".rednow/craft-project.cany");
        fs::create_dir_all(&cany).unwrap();
        fs::write(cany.join("partial"), "partial").unwrap();
        let error = prepare_craft_project_with(
            &workspace.0,
            || false,
            |_| panic!("an incomplete project must not be reinitialized"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("incomplete"));
    }

    const FIXTURE_MODE: &str = "REDNOW_CRAFT_TEST_CHILD";
    const FIXTURE_MARKER: &str = "REDNOW_CRAFT_TEST_MARKER";

    // The current test executable is a portable, direct child: no shell,
    // network access, external Craft installation, or descendant process.
    #[test]
    fn subprocess_fixture() {
        let Ok(mode) = std::env::var(FIXTURE_MODE) else {
            return;
        };
        if let Some(marker) = std::env::var_os(FIXTURE_MARKER) {
            fs::write(marker, "started").unwrap();
        }
        match mode.as_str() {
            "sleep" => thread::sleep(Duration::from_secs(15)),
            "exit" => println!("fixture-output"),
            "mcp" | "mcp-error" | "mcp-hang" => fixture_mcp(&mode),
            _ => panic!("unknown fixture mode"),
        }
    }

    fn fixture_mcp(mode: &str) {
        // Separate the test harness's prefix from the first JSON-RPC line.
        println!();
        io::stdout().flush().unwrap();
        let mut initialized = false;
        let mut opened = false;
        for line in io::stdin().lock().lines() {
            let line = line.unwrap();
            let message: serde_json::Value = serde_json::from_str(&line).unwrap();
            let method = message["method"].as_str().unwrap();
            if method == "notifications/initialized" {
                assert!(initialized);
                continue;
            }
            if mode == "mcp-hang" {
                thread::sleep(Duration::from_secs(15));
                return;
            }
            let result = match method {
                "initialize" => {
                    assert_eq!(message["params"]["protocolVersion"], "2025-06-18");
                    initialized = true;
                    serde_json::json!({})
                }
                "tools/call" if message["params"]["name"] == "web_site_open" => {
                    assert!(initialized);
                    assert_eq!(
                        message["params"]["arguments"]["url"],
                        "https://example.invalid/"
                    );
                    opened = true;
                    serde_json::json!({})
                }
                "tools/call" if message["params"]["name"] == "web_site_capture" => {
                    assert!(opened);
                    assert_eq!(
                        message["params"]["arguments"]["output_directory"],
                        "/fixture/capture"
                    );
                    if mode == "mcp-error" {
                        serde_json::json!({ "isError": true, "content": [{"text": "fixture denied"}] })
                    } else {
                        serde_json::json!({ "isError": false })
                    }
                }
                _ => panic!("unexpected fixture request: {method}"),
            };
            println!(
                "{}",
                serde_json::json!({"jsonrpc": "2.0", "id": message["id"], "result": result})
            );
            io::stdout().flush().unwrap();
        }
    }

    fn fixture_command(mode: &str) -> Command {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "craft::capture_tests::subprocess_fixture",
            "--nocapture",
        ])
        .env(FIXTURE_MODE, mode)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        cmd
    }

    fn sinks() -> (
        StatusSink,
        LogSink,
        mpsc::Receiver<CraftStatusEvent>,
        mpsc::Receiver<CraftLogEvent>,
    ) {
        let (status_tx, status_rx) = mpsc::channel();
        let (log_tx, log_rx) = mpsc::channel();
        let status = Arc::new(move |event| {
            let _ = status_tx.send(event);
        });
        let log = Arc::new(move |event| {
            let _ = log_tx.send(event);
        });
        (status, log, status_rx, log_rx)
    }

    fn assert_reaped(pid: u32) {
        #[cfg(target_os = "linux")]
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "child {pid} still exists or is a zombie"
        );
        #[cfg(not(target_os = "linux"))]
        let _ = pid;
    }

    fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if condition() {
                return true;
            }
            thread::sleep(POLL_INTERVAL);
        }
        condition()
    }

    #[test]
    fn capture_guard_releases_reservation_without_a_child() {
        let state = CraftState::default();
        let guard = state.reserve_capture(None).unwrap();
        assert!(state.snapshot().capturing);
        drop(guard);
        assert!(!state.snapshot().capturing);
        state.shutdown();
    }

    #[test]
    fn duplicate_tool_reservations_are_atomic() {
        let state = CraftState::default();
        let start = Arc::new(std::sync::Barrier::new(3));
        let finish = Arc::new(std::sync::Barrier::new(3));
        let (tx, rx) = mpsc::channel();
        let mut workers = Vec::new();
        for _ in 0..2 {
            let state = state.clone();
            let start = start.clone();
            let finish = finish.clone();
            let tx = tx.clone();
            workers.push(thread::spawn(move || {
                start.wait();
                let reservation = state.reserve_tool("same-id", "/workspace");
                tx.send(reservation.is_ok()).unwrap();
                finish.wait();
                drop(reservation);
            }));
        }
        start.wait();
        let first = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let second = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let count = state.snapshot().active_tool_count;
        finish.wait();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_ne!(first, second);
        assert_eq!(count, 1);
        assert_eq!(state.snapshot().active_tool_count, 0);
        state.shutdown();
    }

    #[test]
    fn stopped_tool_is_killed_reaped_and_emits_one_final_status() {
        let state = CraftState::default();
        let (status, logs, rx, _) = sinks();
        let mut reservation = state.reserve_tool("run", "/workspace").unwrap();
        let pid = reservation
            .start(&mut fixture_command("sleep"), "first".into(), status, logs)
            .unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap().running);
        state.stop_tool("run").unwrap();
        let final_status = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!final_status.running);
        assert_eq!(final_status.tool, "first");
        assert!(final_status.exit_code.is_some());
        assert_eq!(state.snapshot().active_tool_count, 0);
        assert_reaped(pid);
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        state.shutdown();
    }

    #[test]
    fn active_tools_keep_workspace_and_run_identity_in_stable_order() {
        let state = CraftState::default();
        let (status, logs, _statuses, _lines) = sinks();
        for (id, workspace) in [("craft-b", "/second/project"), ("craft-a", "/first/project")] {
            state
                .reserve_tool(id, workspace)
                .unwrap()
                .start(
                    &mut fixture_command("sleep"),
                    "same-tool".into(),
                    status.clone(),
                    logs.clone(),
                )
                .unwrap();
        }

        let snapshot = serde_json::to_value(state.snapshot()).unwrap();
        state.stop_tool("craft-a").unwrap();
        let remaining = state.snapshot();
        state.shutdown();
        assert_eq!(
            snapshot["active_tools"],
            serde_json::json!([
                {"id": "craft-a", "tool": "same-tool", "workspace": "/first/project", "stoppable": true},
                {"id": "craft-b", "tool": "same-tool", "workspace": "/second/project", "stoppable": true}
            ])
        );
        assert_eq!(remaining.active_tools.len(), 1);
        assert_eq!(remaining.active_tools[0].id, "craft-b");
    }

    #[test]
    fn natural_exit_is_reported_and_reaped_after_output() {
        let state = CraftState::default();
        let (status, logs, rx, log_rx) = sinks();
        let mut reservation = state.reserve_tool("short", "/workspace").unwrap();
        let pid = reservation
            .start(
                &mut fixture_command("exit"),
                "short-tool".into(),
                status,
                logs,
            )
            .unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap().running);
        let final_status = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!final_status.running);
        assert_eq!(final_status.exit_code, Some(0));
        assert!(
            log_rx
                .try_iter()
                .any(|event| event.line.contains("fixture-output"))
        );
        assert_reaped(pid);
        state.shutdown();
    }

    #[test]
    fn stale_waiter_cannot_remove_or_report_a_replacement() {
        let state = CraftState::default();
        let (status, logs, rx, _) = sinks();
        let mut old = state.reserve_tool("reused", "/workspace-old").unwrap();
        let old_token = old.token.clone();
        old.start(
            &mut fixture_command("sleep"),
            "old".into(),
            status.clone(),
            logs.clone(),
        )
        .unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap().running);
        state.stop_tool("reused").unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap().tool, "old");

        let mut replacement = state.reserve_tool("reused", "/workspace-new").unwrap();
        let pid = replacement
            .start(&mut fixture_command("sleep"), "new".into(), status, logs)
            .unwrap();
        let started = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(started.running);
        assert_eq!(started.tool, "new");
        let (done_tx, done_rx) = mpsc::channel();
        let monitor_state = state.clone();
        let stale = thread::spawn(move || {
            monitor_tool(monitor_state, "reused".into(), old_token);
            let _ = done_tx.send(());
        });
        let stale_returned = done_rx.recv_timeout(Duration::from_secs(1)).is_ok();
        let snapshot = state.snapshot();
        let unexpected = rx.try_recv().ok();
        state.stop_tool("reused").unwrap();
        stale.join().unwrap();
        let finished = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(stale_returned);
        assert_eq!(snapshot.active_tool_count, 1);
        assert_eq!(snapshot.active_tools, vec![CraftActiveTool {
            id: "reused".into(), tool: "new".into(), workspace: "/workspace-new".into(), stoppable: true,
        }]);
        assert!(unexpected.is_none());
        assert!(!finished.running);
        assert_eq!(finished.tool, "new");
        assert_reaped(pid);
        state.shutdown();
    }

    #[test]
    fn shutdown_cancels_pending_starts_and_never_spawns_them_later() {
        let state = CraftState::default();
        let mut tool = state.reserve_tool("pending", "/workspace").unwrap();
        let capture = state.reserve_capture(None).unwrap();
        assert_eq!(
            state.snapshot(),
            CraftRuntimeSnapshot {
                active_tool_count: 1,
                active_tools: vec![],
                capturing: true
            }
        );
        state.shutdown();
        state.shutdown();
        assert_eq!(
            state.snapshot(),
            CraftRuntimeSnapshot {
                active_tool_count: 0,
                active_tools: vec![],
                capturing: false
            }
        );
        let (status, logs, _, _) = sinks();
        assert!(
            tool.start(
                &mut fixture_command("sleep"),
                "pending".into(),
                status,
                logs
            )
            .is_err()
        );
        assert!(capture.spawn(&mut fixture_command("sleep")).is_err());
        assert!(state.reserve_tool("later", "/workspace").is_err());
        assert!(state.reserve_capture(None).is_err());
    }

    #[test]
    fn shutdown_kills_and_reaps_tool_and_capture_while_guard_is_held() {
        let state = CraftState::default();
        let (status, logs, rx, _) = sinks();
        let mut tool = state.reserve_tool("tool", "/workspace").unwrap();
        let tool_pid = tool
            .start(&mut fixture_command("sleep"), "tool".into(), status, logs)
            .unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap().running);
        let capture = state.reserve_capture(None).unwrap();
        let _pipes = capture.spawn(&mut fixture_command("sleep")).unwrap();
        let capture_pid = state
            .runtime
            .lock()
            .unwrap()
            .capture
            .as_ref()
            .unwrap()
            .child
            .as_ref()
            .unwrap()
            .id();
        let started = Instant::now();
        state.shutdown();
        assert!(started.elapsed() < STOP_TIMEOUT + Duration::from_secs(1));
        assert_eq!(
            state.snapshot(),
            CraftRuntimeSnapshot {
                active_tool_count: 0,
                active_tools: vec![],
                capturing: false
            }
        );
        assert!(!rx.recv_timeout(Duration::from_secs(5)).unwrap().running);
        assert_reaped(tool_pid);
        assert_reaped(capture_pid);
        assert!(capture.spawn(&mut fixture_command("sleep")).is_err());
    }

    #[test]
    fn capture_supervisor_reaps_natural_exit_without_worker_polling() {
        let state = CraftState::default();
        let capture = state.reserve_capture(None).unwrap();
        let _pipes = capture.spawn(&mut fixture_command("exit")).unwrap();
        let pid = state
            .runtime
            .lock()
            .unwrap()
            .capture
            .as_ref()
            .unwrap()
            .child
            .as_ref()
            .unwrap()
            .id();
        #[cfg(target_os = "linux")]
        assert!(wait_until(|| !Path::new(&format!("/proc/{pid}")).exists()));
        assert!(wait_until(|| matches!(capture.try_wait(), Ok(Some(_)))));
        assert_reaped(pid);
        drop(capture);
        assert!(!state.snapshot().capturing);
        state.shutdown();
    }

    #[test]
    fn project_initializer_cancellation_kills_and_reaps_the_child() {
        let state = CraftState::default();
        let guard = state.reserve_capture(Some("requested".into())).unwrap();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut command = fixture_command("sleep");
            let result =
                initialize_project_command_managed(&guard, &mut command, Path::new("."), || false);
            drop(guard);
            let _ = tx.send(result.map_err(|error| error.kind()));
        });
        let mut pid = None;
        let started = wait_until(|| {
            pid = state
                .runtime
                .lock()
                .unwrap()
                .capture
                .as_ref()
                .and_then(|capture| capture.child.as_ref())
                .map(Child::id);
            pid.is_some()
        });
        assert!(state.cancel_capture("different").is_err());
        state.cancel_capture("requested").unwrap();
        let result = rx.recv_timeout(Duration::from_secs(5));
        state.shutdown();
        worker.join().unwrap();
        assert!(started);
        assert_eq!(result.unwrap(), Err(io::ErrorKind::Interrupted));
        assert_reaped(pid.unwrap());
    }

    #[test]
    fn project_lock_wait_can_be_cancelled() {
        let project_lock = PROJECT_INIT_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let result = prepare_craft_project_with(
                Path::new("."),
                || worker_cancel.load(Ordering::SeqCst),
                |_| panic!("cancelled initializer ran"),
            );
            let _ = tx.send(result.map_err(|error| error.kind()));
        });
        thread::sleep(Duration::from_millis(50));
        cancel.store(true, Ordering::SeqCst);
        let result = rx.recv_timeout(Duration::from_secs(2));
        drop(project_lock);
        worker.join().unwrap();
        assert_eq!(result.unwrap(), Err(io::ErrorKind::Interrupted));
    }

    #[test]
    fn capture_protocol_preserves_permissions_success_and_tool_errors() {
        let command = capture_mcp_command("fixture-cli", Path::new("/fixture/project"));
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "mcp",
                "--all-tools",
                "--restricted",
                "--allow-web",
                "--allow-capture",
                "--project",
                "/fixture/project",
                "--allow-run",
                "--clean-room",
            ]
        );

        for mode in ["mcp", "mcp-error"] {
            let state = CraftState::default();
            let guard = state.reserve_capture(None).unwrap();
            let mut command = fixture_command(mode);
            command.stdin(Stdio::piped());
            let (tx, rx) = mpsc::channel();
            let emit = move |guard: &CaptureGuard,
                             stage: &str,
                             message: String,
                             directory: Option<String>| {
                let tx = tx.clone();
                let stage = stage.to_string();
                guard.emit_if_active(move || {
                    let _ = tx.send((stage, message, directory));
                });
            };
            run_capture_session(
                &guard,
                command,
                emit,
                "https://example.invalid/".into(),
                "/fixture/capture".into(),
            );
            guard.stop_and_reap();
            let mut events = Vec::new();
            loop {
                let event = rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("capture event");
                let terminal = event.0 == "done" || event.0 == "error";
                events.push(event);
                if terminal {
                    break;
                }
            }
            assert_eq!(
                events.first().map(|event| event.0.as_str()),
                Some("running"),
                "{events:?}"
            );
            let final_event = events.last().expect("capture must report a final event");
            if mode == "mcp" {
                assert_eq!(final_event.0, "done", "{events:?}");
                assert_eq!(final_event.2.as_deref(), Some("/fixture/capture"));
            } else {
                assert_eq!(final_event.0, "error", "{events:?}");
                assert!(final_event.1.contains("fixture denied"));
                assert!(final_event.2.is_none());
            }
            assert!(wait_until(|| !state.snapshot().capturing));
            state.shutdown();
        }
    }

    #[test]
    fn shutdown_interrupts_a_capture_waiting_for_mcp_response() {
        let state = CraftState::default();
        let guard = state.reserve_capture(None).unwrap();
        let mut command = fixture_command("mcp-hang");
        command.stdin(Stdio::piped());
        let (tx, rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let emit = move |guard: &CaptureGuard,
                             stage: &str,
                             message: String,
                             directory: Option<String>| {
                let tx = tx.clone();
                let stage = stage.to_string();
                guard.emit_if_active(move || {
                    let _ = tx.send((stage, message, directory));
                });
            };
            run_capture_session(
                &guard,
                command,
                emit,
                "https://example.invalid/".into(),
                "/fixture/capture".into(),
            );
            let _ = done_tx.send(());
        });
        let mut pid = None;
        let started = wait_until(|| {
            pid = state
                .runtime
                .lock()
                .unwrap()
                .capture
                .as_ref()
                .and_then(|capture| capture.child.as_ref())
                .map(Child::id);
            pid.is_some()
        });
        state.shutdown();
        let stopped = done_rx.recv_timeout(Duration::from_secs(2)).is_ok();
        if stopped {
            worker.join().unwrap();
        }
        assert!(started);
        assert!(stopped, "capture worker did not stop after shutdown");
        assert_reaped(pid.unwrap());
        assert!(rx.try_iter().all(|event| event.0 != "done"));
    }

    #[test]
    fn shutdown_does_not_wait_for_a_blocked_event_listener() {
        let state = CraftState::default();
        let capture = state.reserve_capture(None).unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        capture.emit_if_active(move || {
            let _ = entered_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
        });
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let dispatcher = state.events.as_ref().unwrap();
        for _ in 0..(QUEUED_LOG_LIMIT + 10) {
            dispatcher.enqueue(true, || {});
        }
        assert_eq!(
            dispatcher.queued_logs.load(Ordering::SeqCst),
            QUEUED_LOG_LIMIT
        );
        let (done_tx, done_rx) = mpsc::channel();
        let shutdown_state = state.clone();
        let worker = thread::spawn(move || {
            shutdown_state.shutdown();
            let _ = done_tx.send(());
        });
        let shutdown_returned = done_rx.recv_timeout(Duration::from_secs(1)).is_ok();
        let _ = release_tx.send(());
        worker.join().unwrap();
        assert!(
            shutdown_returned,
            "shutdown waited for a blocked event listener"
        );
        assert!(!state.snapshot().capturing);
    }

    #[test]
    fn bounded_lines_discard_excess_and_preserve_following_lines() {
        let mut reader = BufReader::new(&b"abcdef\nok\r\n\n"[..]);
        assert_eq!(
            read_bounded_line(&mut reader, 4).unwrap(),
            Some(("abcd".into(), true))
        );
        assert_eq!(
            read_bounded_line(&mut reader, 4).unwrap(),
            Some(("ok".into(), false))
        );
        assert_eq!(
            read_bounded_line(&mut reader, 4).unwrap(),
            Some((String::new(), false))
        );
        assert_eq!(read_bounded_line(&mut reader, 4).unwrap(), None);
    }
}
