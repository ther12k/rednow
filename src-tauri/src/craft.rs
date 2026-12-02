use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use tauri::{AppHandle, Emitter};

/// Path of the craft-anything CLI, if installed.
pub fn craft_cli_path() -> Option<String> {
    Command::new("which")
        .arg("craft-anything-cli")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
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

/// Ensure the project exists before either caller spawns Craft. The CLI creates
/// `project.toml` and subdirectories; an interrupted creation leaves a
/// nonempty directory without that manifest, which every retry would reject.
fn prepare_craft_project(root: &std::path::Path) -> std::io::Result<PathBuf> {
    let _guard = PROJECT_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let project = craft_project_candidate(root);
    if project.join("project.toml").is_file() {
        return Ok(project);
    }
    // A directory with content but no manifest is a half-written project from
    // an interrupted run. It cannot be repaired by Craft and must not be
    // deleted (it may hold user evidence); fail with a clear cause instead.
    if project.is_dir()
        && fs::read_dir(&project)
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(false)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "Craft project at {} is incomplete (no project.toml); remove it to reinitialize",
                project.display()
            ),
        ));
    }
    fs::create_dir_all(root.join(".rednow"))?;
    let cli = craft_cli_path().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "craft-anything-cli is not installed",
        )
    })?;
    // `capabilities` opens (creating if missing) the project and exits; it
    // does not touch the network or a target.
    let output = Command::new(cli)
        .args([
            "capabilities",
            "--project",
            project.to_string_lossy().as_ref(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()?;
    if !output.status.success() || !project.join("project.toml").is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Other,
            format!(
                "Craft could not initialize {}: {}",
                project.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    Ok(project)
}

/// Write the MCP config exposing craft-anything's tools to Claude Code runs.
/// `--all-tools` lists every toolset, and `--allow-run` provides headless consent.
pub fn craft_mcp_config(workspace: &str) -> Option<String> {
    let cli = craft_cli_path()?;
    let root = workspace_root(workspace).ok()?;
    let project_dir = prepare_craft_project(&root).ok()?;
    let path = root.join(".rednow").join("mcp.json");

    let config = serde_json::json!({
        "mcpServers": {
            "craft-anything": {
                "command": cli,
                "args": ["mcp", "--all-tools", "--project", project_dir.to_string_lossy(), "--allow-run"]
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

#[derive(Default)]
pub struct CraftState {
    pub procs: Arc<Mutex<HashMap<String, Child>>>,
    /// True while a preview capture MCP session is running (one at a time).
    pub capturing: Arc<AtomicBool>,
}

/// Ensures the supervised MCP child is killed and reaped on every exit path
/// (Rust does neither on drop), and clears the capture-in-progress flag.
struct CaptureGuard {
    child: Option<Child>,
    flag: Arc<AtomicBool>,
}

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
        if let Some(c) = self.child.as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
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

/// Run a craft-anything tool as a supervised subprocess.
/// `tool` is the tool id with underscores (e.g. "core_target_triage");
/// the CLI subcommand is the id with dashes per docs/tools.md.
#[tauri::command]
pub fn craft_tool_run(
    app: AppHandle,
    state: tauri::State<CraftState>,
    id: String,
    workspace: String,
    tool: String,
    args: Vec<String>,
) -> Result<(), String> {
    let cli = craft_cli_path()
        .ok_or_else(|| "craft-anything-cli is not installed. Install it with `cargo install --path apps/craft-anything-cli` from github.com/storytold/craft-anything".to_string())?;

    let subcommand = tool.replace('_', "-");

    {
        let procs = state.procs.lock().unwrap();
        if procs.contains_key(&id) {
            return Err(format!("Tool run '{}' is already active", id));
        }
    }

    let mut cmd = Command::new(&cli);
    cmd.arg(&subcommand)
        .args(&args)
        .current_dir(&workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to run craft-anything-cli {}: {}", subcommand, e))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    state.procs.lock().unwrap().insert(id.clone(), child);

    let _ = app.emit(
        "craft:status",
        CraftStatusEvent {
            id: id.clone(),
            running: true,
            exit_code: None,
            tool: tool.clone(),
        },
    );

    // Stream stdout lines
    if let Some(out) = stdout {
        let sid = id.clone();
        let ah = app.clone();
        thread::spawn(move || {
            let reader = BufReader::new(out);
            for line in reader.lines() {
                match line {
                    Ok(l) => {
                        let _ = ah.emit(
                            "craft:log",
                            CraftLogEvent {
                                id: sid.clone(),
                                line: l,
                            },
                        );
                    }
                    Err(_) => break,
                }
            }
        });
    }

    // Stream stderr lines, prefixed
    if let Some(err) = stderr {
        let sid = id.clone();
        let ah = app.clone();
        thread::spawn(move || {
            let reader = BufReader::new(err);
            for line in reader.lines() {
                match line {
                    Ok(l) => {
                        let _ = ah.emit(
                            "craft:log",
                            CraftLogEvent {
                                id: sid.clone(),
                                line: format!("[err] {}", l),
                            },
                        );
                    }
                    Err(_) => break,
                }
            }
        });
    }

    // Waiter: reaps the child and emits the final status
    let sid = id;
    let ah = app.clone();
    let tool_owned = tool;
    let procs = state.procs.clone();
    thread::spawn(move || {
        let exit_code = loop {
            let mut guard = procs.lock().unwrap();
            match guard.get_mut(&sid) {
                Some(child) => match child.try_wait() {
                    Ok(Some(status)) => break status.code().unwrap_or(-1),
                    Ok(None) => {}
                    Err(_) => break -1,
                },
                None => break -1, // removed by craft_tool_stop
            }
            drop(guard);
            thread::sleep(std::time::Duration::from_millis(200));
        };
        procs.lock().unwrap().remove(&sid);
        let _ = ah.emit(
            "craft:status",
            CraftStatusEvent {
                id: sid,
                running: false,
                exit_code: Some(exit_code),
                tool: tool_owned,
            },
        );
    });

    Ok(())
}

#[tauri::command]
pub fn craft_tool_stop(state: tauri::State<CraftState>, id: String) -> Result<(), String> {
    let mut procs = state.procs.lock().unwrap();
    if let Some(mut child) = procs.remove(&id) {
        let _ = child.kill();
        Ok(())
    } else {
        Err(format!("Tool run '{}' is not active", id))
    }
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
    pub stage: String, // "running" | "done" | "error"
    pub message: String,
    pub directory: Option<String>,
    pub workspace: String,
}

/// Wonder parity: `wonderDesktop.previewCapturePage` — clean-room capture of
/// the previewed URL (screenshot at 1440/390, measured layout, tokens, a11y
/// tree) into `<workspace>/.rednow/captures/<ts>/`. Drives one craft-anything
/// MCP session over stdio — the web tools are session-scoped, so the stateless
/// CLI cannot hold the page open (see docs/re-wonder/FINDINGS.md).
#[tauri::command]
pub fn preview_capture(
    app: AppHandle,
    state: tauri::State<CraftState>,
    url: String,
    workspace: String,
) -> Result<(), String> {
    if state
        .capturing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("A capture is already running — wait for it to finish".to_string());
    }

    // Own the global busy flag before any fallible setup so every early return
    // releases it. The child is attached after the worker successfully starts it.
    let capture_guard = CaptureGuard {
        child: None,
        flag: state.inner().capturing.clone(),
    };

    let cli = craft_cli_path().ok_or_else(|| "craft-anything-cli is not installed".to_string())?;
    let root = workspace_root(&workspace)
        .map_err(|e| format!("Workspace path cannot be resolved: {e}"))?;
    // File-system paths must be absolute; event correlation keeps the original
    // workspace string.
    let project_dir = prepare_craft_project(&root)
        .map_err(|e| format!("Failed to prepare Craft project: {e}"))?;

    // web_site_capture requires a NONEXISTENT destination (artifact_tools.rs
    // rejects any existing dir), so create only the parent and pass a fresh leaf.
    let captures_root = root.join(".rednow").join("captures");
    fs::create_dir_all(&captures_root).map_err(|e| e.to_string())?;
    let out_dir = captures_root.join(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .to_string(),
    );
    let out_dir_str = out_dir.to_string_lossy().to_string();

    let emit_app = app.clone();
    let emit = move |stage: &str, message: String, directory: Option<String>| {
        let _ = emit_app.emit(
            "preview:capture",
            PreviewCaptureEvent {
                stage: stage.to_string(),
                message,
                directory,
                workspace: workspace.clone(),
            },
        );
    };

    emit(
        "running",
        format!("Opening {} in a capture session…", url),
        None,
    );

    let capture = move || {
        let mut guard = capture_guard;
        let stderr_tail = Arc::new(Mutex::new(Vec::new()));
        let fail = |msg: String| {
            let tail = stderr_tail.lock().unwrap();
            let diagnosis = String::from_utf8_lossy(&tail).trim().to_string();
            let message = if diagnosis.is_empty() {
                msg
            } else {
                format!("{} — Craft stderr: {}", msg, diagnosis)
            };
            drop(tail);
            emit("error", message, None);
        };

        // This user-requested capture needs web and capture permissions only
        // for this MCP process, not a persisted builder approval.
        let mut child = match Command::new(&cli)
            .args([
                "mcp",
                "--all-tools",
                "--restricted",
                "--allow-web",
                "--allow-capture",
                "--project",
                project_dir.to_string_lossy().as_ref(),
                "--allow-run",
                "--clean-room",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => return fail(format!("Failed to start craft MCP: {}", e)),
        };

        // Craft can print a startup diagnosis before MCP exists. Keep a bounded
        // tail so a closed session is reported with a cause instead of only
        // "session closed".
        if let Some(mut stderr) = child.stderr.take() {
            let captured = stderr_tail.clone();
            thread::spawn(move || {
                use std::io::Read;
                let mut chunk = [0u8; 1024];
                while let Ok(read) = stderr.read(&mut chunk) {
                    if read == 0 {
                        break;
                    }
                    let mut tail = captured.lock().unwrap();
                    tail.extend_from_slice(&chunk[..read]);
                    if tail.len() > 4096 {
                        let excess = tail.len() - 4096;
                        tail.drain(..excess);
                    }
                }
            });
        }

        guard.child = Some(child);
        let stdout = guard.child.as_mut().unwrap().stdout.take().unwrap();
        let (tx, rx) = mpsc::channel::<String>();
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(l) => {
                        if tx.send(l).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });

        // Every early return below unwinds through the guard: flag cleared,
        // child killed and reaped.
        let mut stdin = guard.child.as_mut().unwrap().stdin.take().unwrap();
        let mut next_id = 0u64;

        macro_rules! call {
            ($method:expr, $params:expr, $timeout_secs:expr) => {{
                next_id += 1;
                let id = next_id;
                let msg = serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": $method,
                    "params": $params,
                    "id": id,
                });
                if writeln!(stdin, "{}", msg).and_then(|_| stdin.flush()).is_err() {
                    return fail("MCP session closed while sending".to_string());
                }
                let deadline = std::time::Instant::now()
                    + std::time::Duration::from_secs($timeout_secs);
                loop {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() {
                        return fail(format!("Timed out waiting for {} (id {})", $method, id));
                    }
                    let line = match rx.recv_timeout(remaining) {
                        Ok(l) => l,
                        Err(_) => {
                            return fail(format!("MCP session closed waiting for {}", $method));
                        }
                    };
                    let parsed: serde_json::Value = match serde_json::from_str(&line) {
                        Ok(v) => v,
                        Err(_) => continue, // non-JSON noise
                    };
                    if parsed.get("id").and_then(|v| v.as_u64()) == Some(id) {
                        if parsed.get("error").is_some() {
                            let err = parsed
                                .get("error")
                                .and_then(|e| e.get("message"))
                                .and_then(|m| m.as_str())
                                .unwrap_or("unknown error");
                            return fail(format!("{} failed: {}", $method, err));
                        }
                        // Tool failures arrive as successful JSON-RPC results
                        // with isError: true (crates/mcp/src/lib.rs:808).
                        if parsed
                            .pointer("/result/isError")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false)
                        {
                            let text = parsed
                                .pointer("/result/content/0/text")
                                .and_then(|t| t.as_str())
                                .unwrap_or("tool failed");
                            return fail(format!("{} failed: {}", $method, text));
                        }
                        break parsed.get("result").cloned().unwrap_or(serde_json::Value::Null);
                    }
                    // notification for another id: ignore
                }
            }};
        }

        // Keep initialization, page open and capture in the same MCP process.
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
            "running",
            "Capturing layout, tokens and screenshots…".to_string(),
            None,
        );

        call!(
            "tools/call",
            serde_json::json!({ "name": "web_site_capture",
              "arguments": { "output_directory": out_dir_str } }),
            180
        );

        // Graceful exit first: closing stdin lets the MCP server finish
        // in-flight work and shut the browser down cleanly; the guard's
        // kill+wait is the fallback.
        drop(stdin);
        if let Some(c) = guard.child.as_mut() {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                match c.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if std::time::Instant::now() >= deadline => break,
                    Ok(None) => thread::sleep(std::time::Duration::from_millis(100)),
                    Err(_) => break,
                }
            }
        }
        drop(guard);
        emit(
            "done",
            format!("Captured to {}", out_dir_str),
            Some(out_dir_str),
        );
    };
    thread::Builder::new()
        .name("rednow-preview-capture".to_string())
        .spawn(capture)
        .map_err(|e| format!("Failed to start capture worker: {}", e))?;

    Ok(())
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
        let error = prepare_craft_project(&workspace.0).unwrap_err();
        assert!(error.to_string().contains("incomplete"));
    }

    #[test]
    fn capture_guard_releases_busy_flag_without_a_child() {
        let flag = Arc::new(AtomicBool::new(true));
        let guard = CaptureGuard {
            child: None,
            flag: flag.clone(),
        };

        drop(guard);
        assert!(!flag.load(Ordering::SeqCst));
    }
}
