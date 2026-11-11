use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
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

/// Write the MCP config exposing craft-anything's tools to Claude Code runs,
/// verified against craft-anything v0.4.0 (see docs/re-wonder/FINDINGS.md):
/// - the MCP server is project-scoped and needs a `craft.json` manifest
/// - run-code tools (web_site_open...) need `--allow-run` consent headlessly
/// - `--all-tools` lists every toolset, not just Essentials
pub fn craft_mcp_config(workspace: &str) -> Option<String> {
    let cli = craft_cli_path()?;
    let rednow_dir = PathBuf::from(workspace).join(".rednow");
    let project_dir = rednow_dir.join("craft-project");
    fs::create_dir_all(&project_dir).ok()?;
    let path = rednow_dir.join("mcp.json");

    // Bootstrap the manifest craft-anything requires (schema: name/request/target/created_ms/updated_ms).
    let manifest = project_dir.join("craft.json");
    if !manifest.exists() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let bootstrap = serde_json::json!({
            "name": "rednow-agent-session",
            "request": "Rednow agent session",
            "target": { "kind": "workspace", "path": workspace },
            "created_ms": now,
            "updated_ms": now,
            "status": "new",
        });
        fs::write(&manifest, bootstrap.to_string()).ok()?;
    }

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

pub struct CraftState {
    pub procs: Arc<Mutex<HashMap<String, Child>>>,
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
                        let _ = ah.emit("craft:log", CraftLogEvent { id: sid.clone(), line: l });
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
    let cli = craft_cli_path()
        .ok_or_else(|| "craft-anything-cli is not installed".to_string())?;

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
