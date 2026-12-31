use portable_pty::{Child as PtyChild, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

const OUTPUT_BUFFER_CAP: usize = 256 * 1024;
const INPUT_QUEUE_CAP: usize = 16;
const INPUT_CHUNK_CAP: usize = 64 * 1024;
const MONITOR_INTERVAL: Duration = Duration::from_millis(100);
const OUTPUT_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
const STOP_TIMEOUT: Duration = Duration::from_secs(2);

struct TerminalSession {
    master: Box<dyn MasterPty + Send>,
    input: PtyInput,
    child: Box<dyn PtyChild + Send + Sync>,
    transcript: TerminalTranscript,
    exited: Option<u32>,
    reader_done: Arc<AtomicBool>,
}

struct TerminalTranscript {
    cwd: Option<String>,
    generation: u64,
    sequence: u64,
    output: VecDeque<String>,
    output_bytes: usize,
}

impl TerminalTranscript {
    fn snapshot(&self, id: &str, after_sequence: u64, exit_code: Option<u32>) -> TerminalSnapshot {
        // The retained output is a contiguous suffix of the session stream.
        let start = self.sequence + 1 - self.output.len() as u64;
        let first_sequence = after_sequence
            .min(self.sequence)
            .saturating_add(1)
            .max(start);
        TerminalSnapshot {
            id: id.to_string(),
            cwd: self.cwd.clone(),
            generation: self.generation,
            first_sequence,
            sequence: self.sequence,
            output_chunks: self
                .output
                .iter()
                .skip((first_sequence - start) as usize)
                .cloned()
                .collect(),
            exit_code,
        }
    }

    fn cursor(&self) -> TerminalOutputCursor {
        TerminalOutputCursor {
            generation: self.generation,
            sequence: self.sequence,
        }
    }
}

struct CompletedTerminal {
    transcript: TerminalTranscript,
    exit_code: u32,
}

struct PtyInput {
    sender: SyncSender<Box<str>>,
    cancelled: Arc<AtomicBool>,
}

impl PtyInput {
    fn spawn(
        mut writer: impl Write + Send + 'static,
        report_error: impl FnOnce(String) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel::<Box<str>>(INPUT_QUEUE_CAP);
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        thread::Builder::new()
            .name("pty-input".to_string())
            .spawn(move || {
                while let Ok(data) = receiver.recv() {
                    if worker_cancelled.load(Ordering::Acquire) {
                        break;
                    }
                    let result = writer
                        .write_all(data.as_bytes())
                        .map_err(|e| format!("Failed to write to PTY: {e}"))
                        .and_then(|()| {
                            writer
                                .flush()
                                .map_err(|e| format!("Failed to flush PTY: {e}"))
                        });
                    if let Err(error) = result {
                        // A partial write may have reached the shell. Discard
                        // the rest rather than continuing a damaged stream.
                        drop(receiver);
                        if !worker_cancelled.load(Ordering::Acquire) {
                            report_error(format!("{error}. Queued input was discarded."));
                        }
                        return;
                    }
                }
            })?;
        Ok(Self { sender, cancelled })
    }

    fn enqueue(&self, data: String) -> Result<(), String> {
        if data.len() > INPUT_CHUNK_CAP {
            return Err(format!(
                "Terminal input exceeds {INPUT_CHUNK_CAP} bytes; send a smaller chunk"
            ));
        }
        if data.is_empty() {
            return Ok(());
        }
        self.sender
            .try_send(data.into_boxed_str())
            .map_err(|e| match e {
                TrySendError::Full(_) => {
                    "Terminal input queue is full; input was not sent".to_string()
                }
                TrySendError::Disconnected(_) => {
                    "Terminal input worker stopped; input was not sent".to_string()
                }
            })
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl Drop for PtyInput {
    fn drop(&mut self) {
        // Dropping the sender wakes an idle worker. Never join a worker that
        // might still be blocked in the OS, including during kill/shutdown.
        self.cancel();
    }
}

#[derive(Default)]
struct TerminalRegistry {
    sessions: HashMap<String, TerminalSession>,
    completed: HashMap<String, CompletedTerminal>,
    next_generation: u64,
    shutting_down: bool,
}

impl TerminalRegistry {
    fn complete(&mut self, id: &str, exit_code: u32, events: &TerminalEvents) {
        let TerminalSession { transcript, .. } = self.sessions.remove(id).unwrap();
        let event = TerminalExitEvent {
            id: id.to_string(),
            generation: transcript.generation,
            sequence: transcript.sequence,
            exit_code,
        };
        // Keep the bounded transcript, not the PTY handles. A view can recover
        // the exit and its final sequence even if it missed both event streams.
        self.completed.insert(
            id.to_string(),
            CompletedTerminal {
                transcript,
                exit_code,
            },
        );
        (events.exit)(event);
    }
}

#[derive(Default)]
pub struct TerminalState {
    registry: Arc<Mutex<TerminalRegistry>>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct TerminalOutputEvent {
    pub id: String,
    pub data: String,
    pub generation: u64,
    pub sequence: u64,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct TerminalExitEvent {
    pub id: String,
    pub generation: u64,
    pub sequence: u64,
    pub exit_code: u32,
}

#[derive(Debug, Serialize, Clone)]
struct TerminalWriteErrorEvent {
    id: String,
    generation: u64,
    message: String,
}

#[derive(Debug, Serialize, Clone)]
pub struct TerminalOutputCursor {
    generation: u64,
    sequence: u64,
}

#[derive(Debug, Serialize, Clone)]
pub struct TerminalSnapshot {
    pub id: String,
    pub cwd: Option<String>,
    pub generation: u64,
    pub first_sequence: u64,
    pub sequence: u64,
    pub output_chunks: Vec<String>,
    pub exit_code: Option<u32>,
}

#[derive(Clone)]
struct TerminalEvents {
    output: Arc<dyn Fn(TerminalOutputEvent) + Send + Sync>,
    exit: Arc<dyn Fn(TerminalExitEvent) + Send + Sync>,
    write_error: Arc<dyn Fn(TerminalWriteErrorEvent) + Send + Sync>,
}

impl TerminalEvents {
    fn for_app(app: AppHandle) -> Self {
        let output_app = app.clone();
        let exit_app = app.clone();
        Self {
            output: Arc::new(move |event| {
                let _ = output_app.emit("pty:output", event);
            }),
            exit: Arc::new(move |event| {
                let _ = exit_app.emit("pty:exit", event);
            }),
            write_error: Arc::new(move |event| {
                log::warn!("{}", event.message);
                let _ = app.emit("pty:write-error", event);
            }),
        }
    }
}

#[cfg(unix)]
unsafe extern "C" {
    #[link_name = "kill"]
    fn posix_kill(pid: i32, signal: i32) -> i32;
}

#[cfg(unix)]
fn kill_pid(pid: i32) -> Result<(), String> {
    // SIGKILL is 9 on supported Unix platforms.
    if unsafe { posix_kill(pid, 9) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
unsafe extern "C" {
    fn ioctl(fd: i32, request: std::os::raw::c_ulong, ...) -> i32;
}

// TIOCSIG targets the PTY's current foreground group inside the kernel. Using
// tcgetpgrp followed by kill(-pgid, ...) is unsafe: that group can exit and
// its numeric ID be reused by an unrelated process between the two calls.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn interrupt_foreground(session: &TerminalSession) -> Result<(), String> {
    const TIOCSIG: std::os::raw::c_ulong = 0x4004_5436;
    const SIGINT: i32 = 2;
    let fd = session
        .master
        .as_raw_fd()
        .ok_or_else(|| "PTY has no signalable handle".to_string())?;
    if unsafe { ioctl(fd, TIOCSIG, SIGINT) } == 0 {
        Ok(())
    } else {
        Err(format!(
            "Could not interrupt the foreground job: {}",
            std::io::Error::last_os_error()
        ))
    }
}

#[cfg(all(
    unix,
    not(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))
))]
fn interrupt_foreground(session: &TerminalSession) -> Result<(), String> {
    let shell_pid = session
        .child
        .process_id()
        .and_then(|pid| i32::try_from(pid).ok());
    if session
        .master
        .process_group_leader()
        .filter(|group| *group > 0)
        == shell_pid
        && shell_pid.is_some()
    {
        Ok(()) // The reserved shell group is terminated below.
    } else {
        Err("Foreground job could not be safely interrupted on this platform".to_string())
    }
}

// Signal only the reserved shell group by numeric ID. Foreground jobs in
// another group are interrupted where supported; detached and signal-ignoring
// jobs can still outlive the shell.
#[cfg(unix)]
fn terminate_tree(session: &mut TerminalSession) -> Result<(), String> {
    let mut errors = Vec::new();
    if let Err(e) = interrupt_foreground(session) {
        errors.push(e);
    }
    let shell_pid = session
        .child
        .process_id()
        .and_then(|pid| i32::try_from(pid).ok());
    if let Some(pid) = shell_pid {
        if let Err(e) = kill_pid(-pid) {
            errors.push(e);
        }
        // The shell may have changed groups, so signal it directly as well.
        if let Err(e) = kill_pid(pid)
            && session
                .child
                .try_wait()
                .map_err(|err| err.to_string())?
                .is_none()
        {
            return Err(format!("Failed to stop shell: {e}"));
        }
    } else {
        session
            .child
            .kill()
            .map_err(|e| format!("Failed to stop shell: {e}"))?;
        errors
            .push("Shell process id unavailable; descendant cleanup is not guaranteed".to_string());
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

#[cfg(windows)]
fn terminate_tree(session: &mut TerminalSession) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let tree_result = match session.child.process_id() {
        Some(pid) => Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| e.to_string())
            .and_then(|status| {
                if status.success() {
                    Ok(())
                } else {
                    Err(format!("taskkill exited with {status}"))
                }
            }),
        None => Err("Shell process id unavailable".to_string()),
    };
    if let Err(e) = session.child.kill()
        && session
            .child
            .try_wait()
            .map_err(|err| err.to_string())?
            .is_none()
    {
        return Err(format!("Failed to stop shell: {e}"));
    }
    tree_result
}

#[cfg(not(any(unix, windows)))]
fn terminate_tree(session: &mut TerminalSession) -> Result<(), String> {
    session
        .child
        .kill()
        .map_err(|e| format!("Failed to stop shell: {e}"))?;
    Err("Process-tree termination is unsupported on this platform".to_string())
}

// Retain the session on failure so another stop or the monitor can reap it.
fn terminate_session(session: &mut TerminalSession) -> Result<(u32, Option<String>), String> {
    if let Some(code) = session.exited {
        return Ok((code, None));
    }
    if let Some(status) = session
        .child
        .try_wait()
        .map_err(|e| format!("Failed to check shell: {e}"))?
    {
        #[cfg(unix)]
        let warning = interrupt_foreground(session).err();
        #[cfg(not(unix))]
        let warning = None;
        return Ok((status.exit_code(), warning));
    }
    let tree_error = terminate_tree(session).err();
    let deadline = Instant::now() + STOP_TIMEOUT;
    loop {
        match session.child.try_wait() {
            Ok(Some(status)) => {
                return Ok((
                    status.exit_code(),
                    tree_error.map(|e| {
                        format!("Shell stopped, but some terminal processes may remain: {e}")
                    }),
                ));
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                return Err(
                    "Shell did not exit after termination; it is still being monitored".to_string(),
                );
            }
            Err(e) => return Err(format!("Failed to reap shell: {e}")),
        }
    }
}

impl TerminalState {
    fn spawn(
        &self,
        id: String,
        cwd: Option<String>,
        cols: u16,
        rows: u16,
        cmd: CommandBuilder,
        events: TerminalEvents,
        replace_generation: Option<u64>,
    ) -> Result<u64, String> {
        if id.trim().is_empty() {
            return Err("PTY id cannot be empty".to_string());
        }
        // portable-pty otherwise silently falls back to the home directory on
        // Unix if the requested working directory does not exist.
        if cwd
            .as_deref()
            .is_some_and(|dir| !std::path::Path::new(dir).is_dir())
        {
            return Err("Terminal working directory is not a directory".to_string());
        }
        let (generation, mut reader, reader_done) = {
            let mut registry = self.registry.lock().unwrap();
            if registry.shutting_down {
                return Err("Application is shutting down".to_string());
            }
            if registry.sessions.contains_key(&id) {
                return Err(format!("PTY session already exists: {id}"));
            }
            if registry.completed.get(&id).map(|s| s.transcript.generation) != replace_generation {
                return Err("PTY session changed; reconnect before starting a shell".to_string());
            }

            let size = PtySize {
                rows: if rows == 0 { 24 } else { rows },
                cols: if cols == 0 { 80 } else { cols },
                pixel_width: 0,
                pixel_height: 0,
            };
            let pair = native_pty_system()
                .openpty(size)
                .map_err(|e| format!("Failed to open PTY: {e}"))?;
            // Acquire fallible PTY handles before spawning so an error cannot
            // leave an untracked shell behind.
            let reader = pair
                .master
                .try_clone_reader()
                .map_err(|e| format!("Failed to clone reader: {e}"))?;
            let writer = pair
                .master
                .take_writer()
                .map_err(|e| format!("Failed to take writer: {e}"))?;
            let generation = registry.next_generation.wrapping_add(1);
            let input_id = id.clone();
            let write_error = events.write_error.clone();
            let input = PtyInput::spawn(writer, move |message| {
                write_error(TerminalWriteErrorEvent {
                    id: input_id,
                    generation,
                    message,
                });
            })
            .map_err(|e| format!("Failed to start PTY input worker: {e}"))?;
            let child = pair
                .slave
                .spawn_command(cmd)
                .map_err(|e| format!("Failed to spawn shell: {e}"))?;
            drop(pair.slave);
            registry.next_generation = generation;
            let reader_done = Arc::new(AtomicBool::new(false));
            registry.completed.remove(&id);
            registry.sessions.insert(
                id.clone(),
                TerminalSession {
                    master: pair.master,
                    input,
                    child,
                    transcript: TerminalTranscript {
                        cwd,
                        generation,
                        sequence: 0,
                        output: VecDeque::new(),
                        output_bytes: 0,
                    },
                    exited: None,
                    reader_done: reader_done.clone(),
                },
            );
            (generation, reader, reader_done)
        };

        let monitor_registry = self.registry.clone();
        let monitor_id = id.clone();
        let monitor_events = events.clone();
        if let Err(e) = thread::Builder::new()
            .name("pty-monitor".to_string())
            .spawn(move || {
                loop {
                    thread::sleep(MONITOR_INTERVAL);
                    let mut registry = monitor_registry.lock().unwrap();
                    let Some(session) = registry.sessions.get_mut(&monitor_id) else {
                        break;
                    };
                    if session.transcript.generation != generation {
                        break;
                    }
                    let status = match session.child.try_wait() {
                        Ok(Some(status)) => status,
                        Ok(None) => continue,
                        Err(e) => {
                            log::warn!("Could not check PTY child: {e}");
                            continue;
                        }
                    };
                    let exit_code = status.exit_code();
                    #[cfg(unix)]
                    if let Err(error) = interrupt_foreground(session) {
                        log::warn!("Terminal shell exited; {error}");
                    }
                    session.exited = Some(exit_code);
                    session.input.cancel();
                    let reader_done = session.reader_done.clone();
                    drop(registry);
                    // Drain output already written by the shell before announcing
                    // exit; don't wait forever for inherited PTY handles.
                    let deadline = Instant::now() + OUTPUT_DRAIN_TIMEOUT;
                    while !reader_done.load(Ordering::Acquire) && Instant::now() < deadline {
                        thread::sleep(Duration::from_millis(10));
                    }
                    let mut registry = monitor_registry.lock().unwrap();
                    if registry
                        .sessions
                        .get(&monitor_id)
                        .is_some_and(|s| s.transcript.generation == generation)
                    {
                        registry.complete(&monitor_id, exit_code, &monitor_events);
                    }
                    break;
                }
            })
        {
            let _ = self.kill(&id, generation, &events);
            return Err(format!("Failed to monitor PTY: {e}"));
        }

        let output_registry = self.registry.clone();
        let output_id = id.clone();
        let output_events = events.clone();
        if let Err(e) = thread::Builder::new()
            .name("pty-output".to_string())
            .spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let data = String::from_utf8_lossy(&buf[..n]).into_owned();
                            let mut registry = output_registry.lock().unwrap();
                            let Some(session) = registry.sessions.get_mut(&output_id) else {
                                break;
                            };
                            let transcript = &mut session.transcript;
                            if transcript.generation != generation {
                                break;
                            }
                            transcript.sequence += 1;
                            transcript.output_bytes += data.len();
                            transcript.output.push_back(data.clone());
                            while transcript.output_bytes > OUTPUT_BUFFER_CAP {
                                if let Some(chunk) = transcript.output.pop_front() {
                                    transcript.output_bytes -= chunk.len();
                                }
                            }
                            (output_events.output)(TerminalOutputEvent {
                                id: output_id.clone(),
                                data,
                                generation,
                                sequence: transcript.sequence,
                            });
                        }
                    }
                }
                reader_done.store(true, Ordering::Release);
            })
        {
            let _ = self.kill(&id, generation, &events);
            return Err(format!("Failed to read PTY output: {e}"));
        }
        Ok(generation)
    }

    fn write(&self, id: &str, generation: u64, data: String) -> Result<(), String> {
        // Validate and enqueue under the same lock so accepted writes target
        // only this generation and are consumed in FIFO order.
        let registry = self.registry.lock().unwrap();
        let session = registry
            .sessions
            .get(id)
            .filter(|session| {
                session.exited.is_none() && session.transcript.generation == generation
            })
            .ok_or_else(|| "PTY session not found or has been replaced".to_string())?;
        session.input.enqueue(data)
    }

    fn kill(&self, id: &str, generation: u64, events: &TerminalEvents) -> Result<(), String> {
        let mut registry = self.registry.lock().unwrap();
        let Some(session) = registry.sessions.get_mut(id) else {
            return Err(format!("PTY session not found: {id}"));
        };
        if session.transcript.generation != generation {
            return Err("PTY session has been replaced; reconnect before stopping it".to_string());
        }
        let (exit_code, warning) = terminate_session(session)?;
        registry.complete(id, exit_code, events);
        match warning {
            Some(warning) => Err(warning),
            None => Ok(()),
        }
    }

    fn snapshot(&self, id: &str) -> Option<TerminalSnapshot> {
        self.output_since(id, 0)
    }

    fn output_cursor(&self, id: &str) -> TerminalOutputCursor {
        let registry = self.registry.lock().unwrap();
        if let Some(session) = registry.sessions.get(id) {
            session.transcript.cursor()
        } else if let Some(session) = registry.completed.get(id) {
            session.transcript.cursor()
        } else {
            // No current session: only generations created after this lookup
            // are eligible, and all their output is live.
            TerminalOutputCursor {
                generation: registry.next_generation.wrapping_add(1),
                sequence: 0,
            }
        }
    }

    fn output_since(&self, id: &str, after_sequence: u64) -> Option<TerminalSnapshot> {
        let registry = self.registry.lock().unwrap();
        if let Some(session) = registry.sessions.get(id) {
            Some(session.transcript.snapshot(id, after_sequence, None))
        } else {
            registry.completed.get(id).map(|session| {
                session
                    .transcript
                    .snapshot(id, after_sequence, Some(session.exit_code))
            })
        }
    }

    /// Called during a graceful application exit, not when a panel is hidden.
    pub fn shutdown(&self) {
        let mut registry = self.registry.lock().unwrap();
        registry.shutting_down = true;
        for session in registry.sessions.values_mut() {
            match terminate_session(session) {
                Ok((_, Some(warning))) | Err(warning) => log::warn!("{warning}"),
                Ok((_, None)) => {}
            }
        }
        registry.sessions.clear();
        registry.completed.clear();
    }
}

impl Drop for TerminalState {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[tauri::command]
pub fn pty_spawn(
    app: AppHandle,
    state: tauri::State<TerminalState>,
    id: String,
    cwd: Option<String>,
    cols: u16,
    rows: u16,
    replace_generation: Option<u64>,
) -> Result<u64, String> {
    let shell = if cfg!(target_os = "windows") {
        "powershell.exe".to_string()
    } else {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string())
    };
    let mut cmd = CommandBuilder::new(shell);
    if let Some(dir) = &cwd {
        cmd.cwd(dir);
    }
    state.spawn(
        id,
        cwd,
        cols,
        rows,
        cmd,
        TerminalEvents::for_app(app),
        replace_generation,
    )
}

#[tauri::command]
pub fn pty_write(
    state: tauri::State<TerminalState>,
    id: String,
    data: String,
    generation: u64,
) -> Result<(), String> {
    state.write(&id, generation, data)
}

#[tauri::command]
pub fn pty_resize(
    state: tauri::State<TerminalState>,
    id: String,
    cols: u16,
    rows: u16,
    generation: u64,
) -> Result<(), String> {
    if cols == 0 || rows == 0 {
        return Err("PTY dimensions must be nonzero".to_string());
    }
    let registry = state.registry.lock().unwrap();
    let session = registry
        .sessions
        .get(&id)
        .filter(|session| session.exited.is_none() && session.transcript.generation == generation)
        .ok_or_else(|| "PTY session not found or has been replaced".to_string())?;
    session
        .master
        .resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| format!("Failed to resize PTY: {e}"))
}

#[tauri::command]
pub fn pty_kill(
    app: AppHandle,
    state: tauri::State<TerminalState>,
    id: String,
    generation: u64,
) -> Result<(), String> {
    state.kill(&id, generation, &TerminalEvents::for_app(app))
}

#[tauri::command]
pub fn list_pty_sessions(state: tauri::State<TerminalState>) -> Vec<String> {
    let registry = state.registry.lock().unwrap();
    let mut ids: Vec<_> = registry
        .sessions
        .iter()
        .filter(|(_, session)| session.exited.is_none())
        .map(|(id, _)| id.clone())
        .collect();
    ids.sort();
    ids
}

#[tauri::command]
pub fn get_pty_output_cursor(
    state: tauri::State<TerminalState>,
    id: String,
) -> TerminalOutputCursor {
    state.output_cursor(&id)
}

#[tauri::command]
pub fn get_pty_snapshot(
    state: tauri::State<TerminalState>,
    id: String,
    after_sequence: Option<u64>,
) -> Option<TerminalSnapshot> {
    match after_sequence {
        Some(sequence) => state.output_since(&id, sequence),
        None => state.snapshot(&id),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    type OutputEvents = Arc<Mutex<Vec<TerminalOutputEvent>>>;
    type ExitEvents = Arc<Mutex<Vec<TerminalExitEvent>>>;

    fn events() -> (TerminalEvents, OutputEvents, ExitEvents) {
        let output = Arc::new(Mutex::new(Vec::new()));
        let exits = Arc::new(Mutex::new(Vec::new()));
        let output_capture = output.clone();
        let exit_capture = exits.clone();
        (
            TerminalEvents {
                output: Arc::new(move |event| output_capture.lock().unwrap().push(event)),
                exit: Arc::new(move |event| exit_capture.lock().unwrap().push(event)),
                write_error: Arc::new(|_| {}),
            },
            output,
            exits,
        )
    }

    fn shell(script: &str) -> CommandBuilder {
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg(script);
        cmd
    }

    fn wait_until(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(Instant::now() < deadline, "condition timed out");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn input_queue_rejects_overflow_without_waiting_and_keeps_fifo_order() {
        struct GatedWriter {
            observed: mpsc::Sender<String>,
            release: Option<mpsc::Receiver<()>>,
        }

        impl Write for GatedWriter {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                self.observed
                    .send(String::from_utf8_lossy(data).into_owned())
                    .unwrap();
                if let Some(release) = self.release.take() {
                    release
                        .recv_timeout(Duration::from_secs(5))
                        .map_err(std::io::Error::other)?;
                }
                Ok(data.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let (observed, writes) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let input = PtyInput::spawn(
            GatedWriter {
                observed,
                release: Some(gate),
            },
            |error| panic!("{error}"),
        )
        .unwrap();
        assert!(
            input
                .enqueue("x".repeat(INPUT_CHUNK_CAP + 1))
                .unwrap_err()
                .contains("exceeds")
        );
        input.enqueue("first".into()).unwrap();
        let timeout = Duration::from_secs(5);
        assert_eq!(writes.recv_timeout(timeout).unwrap(), "first");
        for i in 0..INPUT_QUEUE_CAP {
            input.enqueue(i.to_string()).unwrap();
        }
        assert!(
            input
                .enqueue("overflow".into())
                .unwrap_err()
                .contains("queue is full")
        );
        release.send(()).unwrap();
        input.enqueue(String::new()).unwrap();
        for i in 0..INPUT_QUEUE_CAP {
            assert_eq!(writes.recv_timeout(timeout).unwrap(), i.to_string());
        }
        drop(input);
        assert_eq!(
            writes.recv_timeout(timeout),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn input_worker_reports_write_and_flush_errors_then_rejects_more_input() {
        struct BrokenWriter {
            fail_on_flush: bool,
        }

        impl Write for BrokenWriter {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                if self.fail_on_flush {
                    Ok(data.len())
                } else {
                    Err(std::io::Error::other("broken write"))
                }
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::Error::other("broken flush"))
            }
        }

        for (fail_on_flush, phase) in [(false, "write"), (true, "flush")] {
            let (report, errors) = mpsc::channel();
            let input = PtyInput::spawn(BrokenWriter { fail_on_flush }, move |message| {
                report.send(message).unwrap()
            })
            .unwrap();
            input.enqueue("test".into()).unwrap();
            let error = errors.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(error.contains(&format!("broken {phase}")));
            assert!(error.contains("Queued input was discarded"));
            assert!(
                input
                    .enqueue("again".into())
                    .unwrap_err()
                    .contains("worker stopped")
            );
        }
    }

    #[test]
    fn reattaches_to_buffered_output_and_reaps_natural_exit() {
        let state = TerminalState::default();
        let (events, output, exits) = events();
        state
            .spawn(
                "test".into(),
                None,
                80,
                24,
                shell("printf 'hello-pty\\n'; read -r line; printf 'new-pty\\n'; read -r line; printf 'final-pty\\n'; exit 7"),
                events,
                None,
            )
            .unwrap();
        wait_until(|| {
            state
                .snapshot("test")
                .is_some_and(|snapshot| snapshot.output_chunks.concat().contains("hello-pty"))
        });
        let snapshot = state.snapshot("test").unwrap();
        assert_eq!(snapshot.exit_code, None);
        assert!(snapshot.sequence >= snapshot.first_sequence);
        assert!(snapshot.output_chunks.concat().contains("hello-pty"));
        let cursor = state.output_cursor("test");
        assert_eq!(cursor.generation, snapshot.generation);
        assert!(cursor.sequence >= snapshot.sequence);
        state.write("test", cursor.generation, "\n".into()).unwrap();
        wait_until(|| {
            state
                .output_since("test", cursor.sequence)
                .is_some_and(|suffix| suffix.output_chunks.concat().contains("new-pty"))
        });
        let suffix = state.output_since("test", cursor.sequence).unwrap();
        assert_eq!(suffix.generation, cursor.generation);
        assert_eq!(suffix.first_sequence, cursor.sequence + 1);
        assert!(!suffix.output_chunks.concat().contains("hello-pty"));
        assert_eq!(
            suffix.output_chunks,
            output
                .lock()
                .unwrap()
                .iter()
                .filter(|event| (suffix.first_sequence..=suffix.sequence).contains(&event.sequence))
                .map(|event| event.data.clone())
                .collect::<Vec<_>>()
        );
        state
            .write("test", snapshot.generation, "\n".into())
            .unwrap();
        wait_until(|| !exits.lock().unwrap().is_empty());
        assert!(state.registry.lock().unwrap().sessions.is_empty());
        let completed = state.snapshot("test").unwrap();
        assert_eq!(completed.generation, cursor.generation);
        assert_eq!(completed.exit_code, Some(7));
        assert!(completed.output_chunks.concat().contains("hello-pty"));
        let final_suffix = state.output_since("test", suffix.sequence).unwrap();
        assert_eq!(final_suffix.exit_code, Some(7));
        assert_eq!(final_suffix.first_sequence, suffix.sequence + 1);
        assert!(final_suffix.output_chunks.concat().contains("final-pty"));
        assert!(!final_suffix.output_chunks.concat().contains("new-pty"));
        let final_cursor = state.output_cursor("test");
        assert_eq!(final_cursor.generation, cursor.generation);
        assert_eq!(final_cursor.sequence, completed.sequence);
        let exit = exits.lock().unwrap()[0].clone();
        assert_eq!(exit.generation, snapshot.generation);
        assert_eq!(exit.exit_code, 7);
        assert_eq!(exit.sequence, completed.sequence);
        assert!(
            output
                .lock()
                .unwrap()
                .iter()
                .any(|event| event.data.contains("hello-pty"))
        );
    }

    #[test]
    fn duplicate_and_stale_kills_cannot_replace_or_stop_a_live_session() {
        let state = TerminalState::default();
        let (events, _, exits) = events();
        let cwd = std::env::temp_dir().to_string_lossy().into_owned();
        let mut command = shell("sleep 30");
        command.cwd(&cwd);
        state
            .spawn(
                "test".into(),
                Some(cwd.clone()),
                80,
                24,
                command,
                events.clone(),
                None,
            )
            .unwrap();
        let first = state.snapshot("test").unwrap();
        assert_eq!(first.cwd.as_deref(), Some(cwd.as_str()));
        assert!(
            state
                .spawn(
                    "test".into(),
                    None,
                    80,
                    24,
                    shell("sleep 30"),
                    events.clone(),
                    None,
                )
                .is_err()
        );
        assert!(state.kill("test", first.generation + 1, &events).is_err());
        assert_eq!(state.snapshot("test").unwrap().generation, first.generation);
        state.kill("test", first.generation, &events).unwrap();
        let completed = state.snapshot("test").unwrap();
        assert_eq!(completed.generation, first.generation);
        assert!(completed.exit_code.is_some());
        for replacement in [None, Some(first.generation + 1)] {
            assert!(
                state
                    .spawn(
                        "test".into(),
                        None,
                        80,
                        24,
                        shell("sleep 30"),
                        events.clone(),
                        replacement,
                    )
                    .is_err()
            );
            assert_eq!(state.output_cursor("test").generation, first.generation);
        }
        state
            .spawn(
                "test".into(),
                None,
                80,
                24,
                shell("sleep 30"),
                events.clone(),
                Some(first.generation),
            )
            .unwrap();
        let second = state.snapshot("test").unwrap();
        assert_ne!(first.generation, second.generation);
        assert_eq!(second.exit_code, None);
        assert!(state.kill("test", first.generation, &events).is_err());
        assert!(
            state
                .write(
                    "test",
                    first.generation,
                    "must not reach replacement\n".into()
                )
                .is_err()
        );
        assert_eq!(
            state.snapshot("test").unwrap().generation,
            second.generation
        );
        assert_eq!(exits.lock().unwrap()[0].generation, first.generation);
        state.shutdown();
        assert!(state.snapshot("test").is_none());
        assert!(
            state
                .spawn("new".into(), None, 80, 24, shell("sleep 30"), events, None)
                .is_err()
        );
    }

    #[test]
    fn blocked_input_does_not_block_termination() {
        let state = TerminalState::default();
        let (events, _, _) = events();
        state
            .spawn(
                "test".into(),
                None,
                80,
                24,
                shell("stty raw -echo; printf ready; sleep 30"),
                events.clone(),
                None,
            )
            .unwrap();
        wait_until(|| {
            state
                .snapshot("test")
                .is_some_and(|snapshot| snapshot.output_chunks.concat().contains("ready"))
        });
        let generation = state.snapshot("test").unwrap().generation;
        let chunk = "x".repeat(INPUT_CHUNK_CAP);
        wait_until(|| match state.write("test", generation, chunk.clone()) {
            Ok(()) => false,
            Err(message) => {
                assert!(message.contains("queue is full"), "{message}");
                true
            }
        });
        let start = Instant::now();
        let result = state.kill("test", generation, &events);
        let elapsed = start.elapsed();
        result.unwrap();
        assert!(
            elapsed < Duration::from_secs(3),
            "termination took {elapsed:?}"
        );
        assert!(state.snapshot("test").unwrap().exit_code.is_some());
    }

    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    #[test]
    fn ending_shell_interrupts_a_separate_foreground_job() {
        struct TestDir(std::path::PathBuf);
        impl Drop for TestDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = (0..1000)
            .find_map(|counter| {
                let path = std::env::temp_dir()
                    .join(format!("rednow-pty-job-{}-{counter}", std::process::id()));
                std::fs::create_dir(&path).ok().map(|_| TestDir(path))
            })
            .expect("could not create disposable test directory");
        let state = TerminalState::default();
        let (events, _, _) = events();
        let mut command = CommandBuilder::new("/bin/sh");
        command.arg("-i");
        command.cwd(&dir.0);
        state
            .spawn(
                "test".into(),
                Some(dir.0.to_string_lossy().into_owned()),
                80,
                24,
                command,
                events.clone(),
                None,
            )
            .unwrap();
        let generation = state.snapshot("test").unwrap().generation;
        state
            .write(
                "test",
                generation,
                "sh -c 'sleep 2; printf orphan > marker'\n".into(),
            )
            .unwrap();
        wait_until(|| {
            let registry = state.registry.lock().unwrap();
            registry.sessions.get("test").is_some_and(|session| {
                let fg = session.master.process_group_leader();
                let shell = session
                    .child
                    .process_id()
                    .and_then(|pid| i32::try_from(pid).ok());
                fg.is_some() && fg != shell
            })
        });
        state.kill("test", generation, &events).unwrap();
        thread::sleep(Duration::from_millis(2200));
        assert!(!dir.0.join("marker").exists());
    }

    #[test]
    fn failed_spawn_does_not_leave_a_session() {
        let state = TerminalState::default();
        let (events, _, _) = events();
        let mut command = shell("exit 0");
        let missing = std::env::temp_dir()
            .join(format!("rednow-missing-pty-{}", std::process::id()))
            .join("missing");
        command.cwd(&missing);
        assert!(
            state
                .spawn(
                    "test".into(),
                    Some(missing.to_string_lossy().into_owned()),
                    80,
                    24,
                    command,
                    events,
                    None,
                )
                .is_err()
        );
        assert!(state.snapshot("test").is_none());
    }
}
