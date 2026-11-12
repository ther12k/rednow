use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use tauri::{AppHandle, Emitter};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DevServerConfig {
    pub label: String,
    pub command: String,
    pub port: u16,
    pub framework: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DevServerLogEvent {
    pub id: String,
    pub line: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DevServerStatusEvent {
    pub id: String,
    pub running: bool,
    pub port: u16,
}

pub struct ActiveServer {
    pub child: Child,
    pub port: u16,
}

#[derive(Default)]
pub struct DevServerState {
    pub servers: Arc<Mutex<HashMap<String, ActiveServer>>>,
    /// Ring buffer of recent output per server id, so `get_dev_server_logs`
    /// can rehydrate a panel that remounts mid-run (Wonder: getDevServerLogs).
    pub logs: Arc<Mutex<HashMap<String, VecDeque<String>>>>,
}

const LOG_BUFFER_CAP: usize = 1000;

fn push_log(
    logs: &Arc<Mutex<HashMap<String, VecDeque<String>>>>,
    id: &str,
    line: String,
) {
    let mut map = logs.lock().unwrap();
    let buf = map.entry(id.to_string()).or_default();
    if buf.len() >= LOG_BUFFER_CAP {
        buf.pop_front();
    }
    buf.push_back(line);
}

#[tauri::command]
pub fn detect_dev_servers(workspace_path: String) -> Result<Vec<DevServerConfig>, String> {
    let p = Path::new(&workspace_path);
    let mut configs = Vec::new();

    // 1. Check Node.js package.json
    let pkg_path = p.join("package.json");
    if pkg_path.is_file() {
        if let Ok(content) = fs::read_to_string(&pkg_path) {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&content) {
                if let Some(scripts) = json.get("scripts").and_then(|s| s.as_object()) {
                    let pnpm = p.join("pnpm-lock.yaml").exists();
                    let yarn = p.join("yarn.lock").exists();
                    let bun = p.join("bun.lockb").exists();
                    let runner = if bun {
                        "bun"
                    } else if pnpm {
                        "pnpm"
                    } else if yarn {
                        "yarn"
                    } else {
                        "npm run"
                    };

                    for (name, cmd_val) in scripts {
                        if name == "dev" || name == "start" || name == "serve" || name == "preview" {
                            let cmd_str = cmd_val.as_str().unwrap_or("");
                            let mut port = 3000;
                            let mut framework = "Node.js".to_string();

                            if cmd_str.contains("vite") {
                                port = 5173;
                                framework = "Vite".to_string();
                            } else if cmd_str.contains("next") {
                                port = 3000;
                                framework = "Next.js".to_string();
                            } else if cmd_str.contains("astro") {
                                port = 4321;
                                framework = "Astro".to_string();
                            } else if cmd_str.contains("nuxt") {
                                port = 3000;
                                framework = "Nuxt".to_string();
                            }

                            configs.push(DevServerConfig {
                                label: format!("{} ({})", name, framework),
                                command: format!("{} {}", runner, name),
                                port,
                                framework,
                            });
                        }
                    }
                }
            }
        }
    }

    // 2. Check Python / Django
    if p.join("manage.py").is_file() {
        configs.push(DevServerConfig {
            label: "Django runserver".to_string(),
            command: "python manage.py runserver".to_string(),
            port: 8000,
            framework: "Django".to_string(),
        });
    }

    // 3. Check Ruby on Rails
    if p.join("bin/rails").is_file() {
        configs.push(DevServerConfig {
            label: "Rails server".to_string(),
            command: "bin/rails server".to_string(),
            port: 3000,
            framework: "Rails".to_string(),
        });
    }

    // 4. Check PHP / Laravel
    if p.join("artisan").is_file() {
        configs.push(DevServerConfig {
            label: "Laravel serve".to_string(),
            command: "php artisan serve".to_string(),
            port: 8000,
            framework: "Laravel".to_string(),
        });
    }

    // 5. Check Go
    if p.join("go.mod").is_file() {
        configs.push(DevServerConfig {
            label: "Go run".to_string(),
            command: "go run .".to_string(),
            port: 8080,
            framework: "Go".to_string(),
        });
    }

    Ok(configs)
}

#[tauri::command]
pub fn start_dev_server(
    app: AppHandle,
    state: tauri::State<DevServerState>,
    id: String,
    workspace_path: String,
    command: String,
    port: u16,
) -> Result<(), String> {
    // Split command
    let parts: Vec<&str> = command.split_whitespace().collect();
    if parts.is_empty() {
        return Err("Command cannot be empty".to_string());
    }

    let program = parts[0];
    let args = &parts[1..];

    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(&workspace_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn dev server '{}': {}", command, e))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let server_id = id.clone();
    let logs = state.logs.clone();
    logs.lock().unwrap().insert(server_id.clone(), VecDeque::new());

    // Stream stdout (and buffer for later replays)
    if let Some(out) = stdout {
        let sid = server_id.clone();
        let ah = app.clone();
        let buf = logs.clone();
        thread::spawn(move || {
            let reader = BufReader::new(out);
            for line in reader.lines() {
                if let Ok(l) = line {
                    push_log(&buf, &sid, l.clone());
                    let _ = ah.emit(
                        "devserver:log",
                        DevServerLogEvent {
                            id: sid.clone(),
                            line: l,
                        },
                    );
                }
            }
        });
    }

    // Stream stderr (and buffer), prefixed
    if let Some(err) = stderr {
        let sid = server_id.clone();
        let ah = app.clone();
        let buf = logs.clone();
        thread::spawn(move || {
            let reader = BufReader::new(err);
            for line in reader.lines() {
                if let Ok(l) = line {
                    let prefixed = format!("[err] {}", l);
                    push_log(&buf, &sid, prefixed.clone());
                    let _ = ah.emit(
                        "devserver:log",
                        DevServerLogEvent {
                            id: sid.clone(),
                            line: prefixed,
                        },
                    );
                }
            }
        });
    }

    let mut map = state.servers.lock().unwrap();
    map.insert(id.clone(), ActiveServer { child, port });

    let _ = app.emit(
        "devserver:status",
        DevServerStatusEvent {
            id,
            running: true,
            port,
        },
    );

    Ok(())
}

#[tauri::command]
pub fn stop_dev_server(
    app: AppHandle,
    state: tauri::State<DevServerState>,
    id: String,
) -> Result<(), String> {
    let mut map = state.servers.lock().unwrap();
    if let Some(mut s) = map.remove(&id) {
        let _ = s.child.kill();
        // Evict the retained buffer with the process, so stopped-server
        // histories don't accumulate forever.
        state.logs.lock().unwrap().remove(&id);
        let _ = app.emit(
            "devserver:status",
            DevServerStatusEvent {
                id,
                running: false,
                port: s.port,
            },
        );
        Ok(())
    } else {
        Err(format!("Server {} not running", id))
    }
}

/// Wonder parity: `wonderDesktop.getDevServerLogs` — replay buffered output.
#[tauri::command]
pub fn get_dev_server_logs(
    state: tauri::State<DevServerState>,
    id: String,
) -> Vec<String> {
    let map = state.logs.lock().unwrap();
    map.get(&id).map(|buf| buf.iter().cloned().collect()).unwrap_or_default()
}

#[tauri::command]
pub fn open_external_url(url: String) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let cmd = "start";
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let cmd = "xdg-open";

    Command::new(cmd)
        .arg(&url)
        .spawn()
        .map_err(|e| format!("Failed to open URL {}: {}", url, e))?;

    Ok(())
}
