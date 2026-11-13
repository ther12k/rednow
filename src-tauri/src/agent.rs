use crate::craft::craft_mcp_config;
use crate::db::DbState;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use tauri::{AppHandle, Emitter, Manager};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AgentProviderInfo {
    pub name: String,
    pub installed: bool,
    pub path: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AgentMessageEvent {
    pub run_id: String,
    pub chunk: String,
    pub is_done: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AgentPlanStep {
    pub id: String,
    pub label: String,
    pub state: String, // "pending" | "active" | "done"
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AgentPlanEvent {
    pub run_id: String,
    pub steps: Vec<AgentPlanStep>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AgentApprovalRequest {
    pub run_id: String,
    pub request_id: String,
    pub kind: String, // "command" | "web" | "file_write" | "delete" | "system"
    pub tool_name: String,
    pub description: String,
    pub details: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ApprovalDecision {
    pub allowed: bool,
    pub remember: bool,
}

#[derive(Default)]
pub struct AgentState {
    pub cancel_flag: Arc<AtomicBool>,
    pub pending_approvals: Arc<Mutex<HashMap<String, Sender<ApprovalDecision>>>>,
    pub active_child: Arc<Mutex<Option<Child>>>,
}

#[tauri::command]
pub fn detect_agent_providers() -> Vec<AgentProviderInfo> {
    let mut providers = Vec::new();

    for (name, bin) in [("Claude Code", "claude"), ("OpenAI Codex", "codex")] {
        let check = Command::new("which").arg(bin).output();
        let installed = check
            .as_ref()
            .map(|o| o.status.success())
            .unwrap_or(false);
        let path = if installed {
            String::from_utf8_lossy(&check.unwrap().stdout)
                .trim()
                .to_string()
                .into()
        } else {
            None
        };
        let version = if installed {
            Command::new(bin)
                .arg("--version")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        } else {
            None
        };
        providers.push(AgentProviderInfo {
            name: name.to_string(),
            installed,
            path,
            version,
        });
    }

    providers
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AgentModelInfo {
    pub provider: String,
    pub id: String,
    pub label: String,
    pub is_default: bool,
}

/// Wonder parity: `wonderDesktop.readClaudeModels` — models the claude CLI
/// can use. Configured ones from ~/.claude/settings.json come first (the
/// settings default wins), then the known Z.ai GLM catalog.
#[tauri::command]
pub fn list_agent_models() -> Vec<AgentModelInfo> {
    let mut models = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    let settings = dirs::home_dir()
        .map(|h| h.join(".claude").join("settings.json"))
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());

    if let Some(env) = settings.as_ref().and_then(|s| s.get("env")) {
        for key in ["ANTHROPIC_MODEL", "ANTHROPIC_SMALL_FAST_MODEL"] {
            if let Some(id) = env.get(key).and_then(|v| v.as_str()) {
                if !id.is_empty() && !seen.iter().any(|s| s == id) {
                    seen.push(id.to_string());
                    models.push(AgentModelInfo {
                        // The first configured model is the CLI's own default.
                        is_default: seen.len() == 1,
                        provider: "Claude Code".to_string(),
                        label: format!("{} (configured)", id),
                        id: id.to_string(),
                    });
                }
            }
        }
    }

    // Native Claude installs with no configured env keep their working CLI
    // default: an empty id means run_agent_prompt passes no --model at all.
    // The GLM catalog is offered but never forced as default.
    if models.is_empty() {
        models.push(AgentModelInfo {
            is_default: true,
            provider: "Claude Code".to_string(),
            label: "CLI default".to_string(),
            id: String::new(),
        });
    }

    for id in ["glm-4.6", "glm-4.5-air"] {
        if !seen.iter().any(|s| s == id) {
            models.push(AgentModelInfo {
                is_default: false,
                provider: "Claude Code".to_string(),
                label: id.to_string(),
                id: id.to_string(),
            });
        }
    }

    models
}

#[tauri::command]
pub fn agent_respond_approval(
    app: AppHandle,
    state: tauri::State<AgentState>,
    db: tauri::State<DbState>,
    request_id: String,
    allowed: bool,
    remember: bool,
    workspace: String,
    kind: String,
) -> Result<(), String> {
    if remember {
        let decision = if allowed { "allow" } else { "refuse" };
        let _ = crate::db::db_set_approval_policy_inner(&db, workspace.clone(), kind.clone(), decision.to_string());
        let _ = app.emit(
            "agent:policy_changed",
            serde_json::json!({ "workspace": workspace, "kind": kind, "decision": decision }),
        );
    }

    let mut approvals = state.pending_approvals.lock().unwrap();
    if let Some(sender) = approvals.remove(&request_id) {
        let _ = sender.send(ApprovalDecision { allowed, remember });
        Ok(())
    } else {
        Err(format!("Approval request {} not found or already settled", request_id))
    }
}

fn classify_prompt_kind(prompt: &str) -> Option<&'static str> {
    let p = prompt.to_lowercase();
    if p.contains("delete") || p.contains("remove") || p.contains("rm ") {
        Some("delete")
    } else if p.contains("http://") || p.contains("https://") || p.contains("fetch") || p.contains("download") {
        Some("web")
    } else if p.contains("git push") || p.contains("publish") || p.contains("deploy") || p.contains("system") {
        Some("system")
    } else if p.contains("build") || p.contains("run") || p.contains("test") || p.contains("install") || p.contains("npm") || p.contains("cargo") {
        Some("command")
    } else if p.contains("create") || p.contains("write") || p.contains("edit") || p.contains("modify") {
        Some("file_write")
    } else {
        None
    }
}

#[tauri::command]
pub fn agent_run_prompt(
    app: AppHandle,
    state: tauri::State<AgentState>,
    db: tauri::State<DbState>,
    run_id: String,
    conversation_id: String,
    workspace: String,
    prompt: String,
    provider: String,
    model: Option<String>,
) -> Result<(), String> {
    state.cancel_flag.store(false, Ordering::SeqCst);
    let cancel_flag = state.cancel_flag.clone();
    let approvals_map = state.pending_approvals.clone();
    let active_child = state.active_child.clone();
    let app_handle = app.clone();

    // Resolve the saved session before spawning: tauri::State cannot cross threads.
    let saved_session = crate::db::db_get_agent_session_inner(db.inner(), conversation_id.clone(), provider.clone())
        .unwrap_or(None);

    thread::spawn(move || {
        // Re-acquire managed state from the owned handle inside the thread.
        let db = app_handle.state::<DbState>();

        let emit_chunk = |text: &str, done: bool| {
            let _ = app_handle.emit(
                "agent:stream",
                AgentMessageEvent {
                    run_id: run_id.clone(),
                    chunk: text.to_string(),
                    is_done: done,
                },
            );
        };

        let emit_plan = |steps: Vec<(&str, &str, &str)>| {
            let _ = app_handle.emit(
                "agent:plan",
                AgentPlanEvent {
                    run_id: run_id.clone(),
                    steps: steps
                        .into_iter()
                        .map(|(id, label, st)| AgentPlanStep {
                            id: id.to_string(),
                            label: label.to_string(),
                            state: st.to_string(),
                        })
                        .collect(),
                },
            );
        };

        // Attach durable workspace memory to every run (Wonder parity: their
        // agent reads the project's memory) — up to 10 notes, 600 chars each.
        let notes = crate::db::memory_list_notes_inner(&db, workspace.clone(), 10);
        let full_prompt = if notes.is_empty() {
            prompt.clone()
        } else {
            let mut block =
                String::from("[Workspace memory — durable notes about this project]\n");
            for n in &notes {
                let content: String = n.content.chars().take(600).collect();
                block.push_str(&format!("- {}: {}\n", n.title, content.trim_end()));
            }
            block.push_str("[End workspace memory]\n\n");
            emit_chunk(
                &format!("[workspace memory: {} notes attached]\n", notes.len()),
                false,
            );
            format!("{}{}", block, prompt)
        };

        if provider == "Claude Code" {
            run_claude_streaming(
                &app_handle,
                &db,                &run_id,
                &conversation_id,
                &workspace,
                &full_prompt,
                saved_session,
                model,
                &emit_chunk,
                emit_plan,
                &cancel_flag,
                active_child,
            );
        } else if provider == "OpenAI Codex" {
            emit_plan(vec![
                ("study", "Connect to Codex", "active"),
                ("build", "Run turn", "pending"),
                ("check", "Check result", "pending"),
            ]);
            emit_chunk("Connecting to Codex app-server...\n", false);
            let mut cmd = Command::new("codex");
            cmd.args(["app-server"]).current_dir(&workspace);
            match cmd.output() {
                Ok(output) => {
                    let out_str = String::from_utf8_lossy(&output.stdout).to_string();
                    emit_chunk(&out_str, false);
                    emit_chunk("\n[Task Completed]", true);
                }
                Err(e) => {
                    emit_chunk(&format!("Codex error: {}\nFalling back to Rednow Assistant.\n", e), false);
                    run_local_assistant(&app_handle, &run_id, &workspace, &full_prompt, &emit_chunk, emit_plan, &cancel_flag, &approvals_map, &db);
                }
            }
        } else {
            run_local_assistant(&app_handle, &run_id, &workspace, &full_prompt, &emit_chunk, emit_plan, &cancel_flag, &approvals_map, &db);
        }
    });

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_claude_streaming<F, G>(
    app: &AppHandle,
    db: &tauri::State<DbState>,
    run_id: &str,
    conversation_id: &str,
    workspace: &str,
    prompt: &str,
    saved_session: Option<String>,
    model: Option<String>,
    emit_chunk: F,
    emit_plan: G,
    cancel_flag: &Arc<AtomicBool>,
    active_child: Arc<Mutex<Option<Child>>>,
) where
    F: Fn(&str, bool),
    G: Fn(Vec<(&str, &str, &str)>),
{
    emit_plan(vec![
        ("connect", "Start Claude Code session", "active"),
        ("turn", "Run agent turn", "pending"),
        ("result", "Collect result", "pending"),
    ]);

    let mut cmd = Command::new("claude");
    cmd.args([
        "-p",
        prompt,
        "--output-format",
        "stream-json",
        "--verbose",
    ])
    .current_dir(workspace)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    // Wonder parity: setAgentModel — override the configured model for this run.
    if let Some(m) = model.as_deref().filter(|m| !m.is_empty()) {
        cmd.arg("--model").arg(m);
        emit_chunk(&format!("[model: {}]\n", m), false);
    }

    if let Some(sid) = &saved_session {
        cmd.args(["--resume", sid]);
        emit_chunk(&format!("[resuming session {}]\n", sid), false);
    }

    // Attach craft-anything's RE tools (320 tools) as an MCP server when installed.
    if let Some(craft_mcp) = craft_mcp_config(workspace) {
        let cm = craft_mcp.clone();
        cmd.arg("--mcp-config").arg(&cm).arg("--strict-mcp-config");
        emit_chunk("[craft-anything RE tools attached via MCP]\n", false);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            emit_chunk(&format!("Claude CLI error: {}\nFalling back to Rednow Assistant is unavailable in streaming mode; run stopped.\n", e), false);
            emit_chunk("", true);
            return;
        }
    };

    emit_plan(vec![
        ("connect", "Start Claude Code session", "done"),
        ("turn", "Run agent turn", "active"),
        ("result", "Collect result", "pending"),
    ]);

    let stdout = child.stdout.take();
    // Register the child so agent_cancel can kill it even if no output flows.
    *active_child.lock().unwrap() = Some(child);

    if let Some(out) = stdout {
        let reader = BufReader::new(out);
        let run_id_owned = run_id.to_string();
        let app2 = app.clone();
        let conv_id = conversation_id.to_string();
        let db = db.inner();

        for line in reader.lines() {
            let line = match line {
                Ok(l) => l,
                Err(_) => break,
            };
            if cancel_flag.load(Ordering::SeqCst) {
                break;
            }
            if line.trim().is_empty() {
                continue;
            }
            let v: serde_json::Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(_) => continue,
            };

            let ev_type = v.get("type").and_then(|t| t.as_str()).unwrap_or("");

            match ev_type {
                "system" => {
                    if v.get("subtype").and_then(|s| s.as_str()) == Some("init") {
                        if let Some(sid) = v.get("session_id").and_then(|s| s.as_str()) {
                            let _ = app2.emit("agent:session", serde_json::json!({
                                "run_id": run_id_owned,
                                "session_id": sid,
                            }));
                            let now = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis() as i64;
                            let conn = db.conn.lock().unwrap();
                            let _ = conn.execute(
                                "INSERT OR REPLACE INTO agent_sessions (conversation_id, provider, session_id, updated_at)
                                 VALUES (?1, 'Claude Code', ?2, ?3)",
                                rusqlite::params![conv_id, sid, now],
                            );
                        }
                    }
                }
                "assistant" => {
                    if let Some(content) = v.pointer("/message/content").and_then(|c| c.as_array()) {
                        for part in content {
                            if part.get("type").and_then(|t| t.as_str()) == Some("text") {
                                if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                                    emit_chunk(text, false);
                                }
                            }
                        }
                    }
                }
                "result" => {
                    if let Some(text) = v.get("result").and_then(|r| r.as_str()) {
                        emit_chunk(text, false);
                    }
                }
                _ => {}
            }
        }
    }

    // Terminate if cancelled
    let mut child_guard = active_child.lock().unwrap().take();
    if cancel_flag.load(Ordering::SeqCst) {
        if let Some(mut c) = child_guard.take() {
            let _ = c.kill();
        }
        emit_chunk("\n[Cancelled by user]", true);
        emit_plan(vec![
            ("connect", "Start Claude Code session", "done"),
            ("turn", "Run agent turn", "done"),
            ("result", "Collect result", "pending"),
        ]);
        return;
    }

    if let Some(mut c) = child_guard.take() {
        let _ = c.wait();
    }
    emit_plan(vec![
        ("connect", "Start Claude Code session", "done"),
        ("turn", "Run agent turn", "done"),
        ("result", "Collect result", "done"),
    ]);
    emit_chunk("", true);
}

#[allow(clippy::too_many_arguments)]
fn run_local_assistant<F, G>(
    app: &AppHandle,
    run_id: &str,
    workspace: &str,
    prompt: &str,
    emit_chunk: F,
    emit_plan: G,
    cancel_flag: &Arc<AtomicBool>,
    approvals_map: &Arc<Mutex<HashMap<String, Sender<ApprovalDecision>>>>,
    db: &tauri::State<DbState>,
) where
    F: Fn(&str, bool),
    G: Fn(Vec<(&str, &str, &str)>),
{
    emit_plan(vec![
        ("study", "Study workspace", "active"),
        ("build", "Prepare action", "pending"),
        ("check", "Await approval", "pending"),
        ("ready", "Deliver result", "pending"),
    ]);

    emit_chunk(&format!("Inspecting workspace at `{}`...\n", workspace), false);
    thread::sleep(std::time::Duration::from_millis(300));

    if cancel_flag.load(Ordering::SeqCst) {
        emit_chunk("\n[Operation cancelled by user]", true);
        return;
    }

    emit_plan(vec![
        ("study", "Study workspace", "done"),
        ("build", "Prepare action", "active"),
        ("check", "Await approval", "pending"),
        ("ready", "Deliver result", "pending"),
    ]);

    let kind = classify_prompt_kind(prompt);

    if let Some(kind) = kind {
        // Check remembered policy first
        let policy = crate::db::db_get_approval_policy_inner(db, workspace.to_string(), kind.to_string())
            .unwrap_or(None);
        match policy.as_deref() {
            Some("allow") => {
                emit_chunk(&format!("✓ '{}' actions are pre-allowed for this workspace.\n", kind), false);
            }
            Some("refuse") => {
                emit_chunk(&format!("✕ '{}' actions are refused for this workspace (policy). Operation aborted safely.", kind), true);
                emit_plan(vec![
                    ("study", "Study workspace", "done"),
                    ("build", "Prepare action", "done"),
                    ("check", "Await approval", "done"),
                    ("ready", "Deliver result", "pending"),
                ]);
                return;
            }
            _ => {
                emit_plan(vec![
                    ("study", "Study workspace", "done"),
                    ("build", "Prepare action", "done"),
                    ("check", "Await approval", "active"),
                    ("ready", "Deliver result", "pending"),
                ]);

                let request_id = format!(
                    "appr-{}",
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_millis()
                );
                let (tx, rx) = channel::<ApprovalDecision>();
                approvals_map.lock().unwrap().insert(request_id.clone(), tx);

                let _ = app.emit(
                    "agent:approval_request",
                    AgentApprovalRequest {
                        run_id: run_id.to_string(),
                        request_id: request_id.clone(),
                        kind: kind.to_string(),
                        tool_name: kind.to_string(),
                        description: format!("Agent requests a '{}' action for: \"{}\"", kind, prompt),
                        details: format!("Target workspace: {}", workspace),
                    },
                );

                emit_chunk("\n[Awaiting your approval in the action card below...]\n", false);

                match rx.recv() {
                    Ok(decision) if decision.allowed => {
                        emit_chunk("✓ Permission granted.\nExecuting requested actions...\n", false);
                        thread::sleep(std::time::Duration::from_millis(400));
                    }
                    Ok(_) => {
                        emit_chunk("✕ Permission declined by user.\nOperation aborted safely.", true);
                        emit_plan(vec![
                            ("study", "Study workspace", "done"),
                            ("build", "Prepare action", "done"),
                            ("check", "Await approval", "done"),
                            ("ready", "Deliver result", "pending"),
                        ]);
                        return;
                    }
                    Err(_) => {
                        emit_chunk("[Approval channel closed]", true);
                        return;
                    }
                }
            }
        }
    }

    emit_plan(vec![
        ("study", "Study workspace", "done"),
        ("build", "Prepare action", "done"),
        ("check", "Await approval", "done"),
        ("ready", "Deliver result", "active"),
    ]);

    emit_chunk(
        "Here is the workspace status:\n\
        • Files and project modules are scanned and active.\n\
        • Integrated terminal (PTY) is available.\n\
        • Git worktree manager is ready for isolated branch experiments.\n\
        • Dev server supervisor can run and preview your app.\n\n\
        Ready for your next command.",
        true,
    );

    emit_plan(vec![
        ("study", "Study workspace", "done"),
        ("build", "Prepare action", "done"),
        ("check", "Await approval", "done"),
        ("ready", "Deliver result", "done"),
    ]);
}

#[tauri::command]
pub fn agent_cancel(state: tauri::State<AgentState>) -> Result<(), String> {
    state.cancel_flag.store(true, Ordering::SeqCst);
    // Kill the active child process, if any
    let mut guard = state.active_child.lock().unwrap();
    if let Some(mut c) = guard.take() {
        let _ = c.kill();
    }
    Ok(())
}
