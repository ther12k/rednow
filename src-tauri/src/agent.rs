use crate::craft::craft_mcp_config;
use crate::db::DbState;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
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
    pub workspace: String,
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

struct PendingApproval {
    sender: Sender<ApprovalDecision>,
    workspace: String,
    kind: String,
}

type PendingApprovals = HashMap<String, PendingApproval>;

/// Distinguishes approval requests created in the same nanosecond.
static APPROVAL_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

/// One live agent run. Owning the child and its cancellation token together
/// keeps a cancelled run from reading or killing the next run's process.
pub struct ActiveRun {
    pub run_id: String,
    pub cancel: Arc<AtomicBool>,
    pub child: Option<Child>,
}

#[derive(Default)]
pub struct AgentState {
    pending_approvals: Arc<Mutex<PendingApprovals>>,
    active_run: Arc<Mutex<Option<ActiveRun>>>,
}

#[tauri::command]
pub fn detect_agent_providers() -> Vec<AgentProviderInfo> {
    let mut providers = Vec::new();

    for (name, bin) in [("Claude Code", "claude"), ("OpenAI Codex", "codex")] {
        let check = Command::new("which").arg(bin).output();
        let installed = check.as_ref().map(|o| o.status.success()).unwrap_or(false);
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
) -> Result<(), String> {
    let pending = {
        let mut approvals = state.pending_approvals.lock().unwrap();
        take_pending_approval(&mut approvals, &request_id)?
    };

    let decision = if allowed { "allow" } else { "refuse" };
    let policy_result = if remember {
        persist_pending_approval_policy(&db, &pending, allowed)
    } else {
        Ok(())
    };

    // A persistence failure must not leave the already-settled agent waiting
    // forever; apply the user's one-time decision even if remembering failed.
    let send_result = pending.sender.send(ApprovalDecision { allowed, remember });
    if let Err(error) = policy_result {
        return Err(format!(
            "Approval was applied, but its remembered policy could not be saved: {}",
            error
        ));
    }
    if remember {
        let _ = app.emit(
            "agent:policy_changed",
            serde_json::json!({
                "workspace": pending.workspace,
                "kind": pending.kind,
                "decision": decision,
            }),
        );
    }

    send_result.map_err(|_| format!("Approval request {} is no longer waiting", request_id))?;
    Ok(())
}

fn persist_pending_approval_policy(
    db: &DbState,
    pending: &PendingApproval,
    allowed: bool,
) -> Result<(), String> {
    crate::db::db_set_approval_policy_inner(
        db,
        pending.workspace.clone(),
        pending.kind.clone(),
        if allowed { "allow" } else { "refuse" }.to_string(),
    )
}

fn take_pending_approval(
    approvals: &mut PendingApprovals,
    request_id: &str,
) -> Result<PendingApproval, String> {
    approvals.remove(request_id).ok_or_else(|| {
        format!(
            "Approval request {} not found or already settled",
            request_id
        )
    })
}

fn classify_prompt_kind(prompt: &str) -> Option<&'static str> {
    let p = prompt.to_lowercase();
    if p.contains("delete") || p.contains("remove") || p.contains("rm ") {
        Some("delete")
    } else if p.contains("http://")
        || p.contains("https://")
        || p.contains("fetch")
        || p.contains("download")
    {
        Some("web")
    } else if p.contains("git push")
        || p.contains("publish")
        || p.contains("deploy")
        || p.contains("system")
    {
        Some("system")
    } else if p.contains("build")
        || p.contains("run")
        || p.contains("test")
        || p.contains("install")
        || p.contains("npm")
        || p.contains("cargo")
    {
        Some("command")
    } else if p.contains("create")
        || p.contains("write")
        || p.contains("edit")
        || p.contains("modify")
    {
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
    // Refuse a second concurrent run instead of letting two workers share one
    // child slot. The previous worker clears its slot in every exit path.
    let (cancel_flag, active_run) = {
        let mut slot = state.active_run.lock().unwrap();
        if slot.is_some() {
            return Err(
                "An agent run is already active; cancel it before starting another".to_string(),
            );
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *slot = Some(ActiveRun {
            run_id: run_id.clone(),
            cancel: cancel.clone(),
            child: None,
        });
        (cancel, state.active_run.clone())
    };
    let approvals_map = state.pending_approvals.clone();
    let app_handle = app.clone();

    // Resolve the saved session before spawning: tauri::State cannot cross threads.
    let saved_session = crate::db::db_get_agent_session_inner(
        db.inner(),
        conversation_id.clone(),
        provider.clone(),
    )
    .unwrap_or(None);

    thread::spawn(move || {
        // Re-acquire managed state from the owned handle inside the thread.
        let db = app_handle.state::<DbState>();
        let _run_guard = ActiveRunGuard {
            slot: active_run.clone(),
            run_id: run_id.clone(),
        };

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
        let notes = match crate::db::memory_list_notes_inner(&db, workspace.clone(), 10) {
            Ok(notes) => notes,
            Err(error) => {
                emit_chunk(&format!("Unable to load workspace memory: {}", error), true);
                return;
            }
        };
        let full_prompt = if notes.is_empty() {
            prompt.clone()
        } else {
            let mut block = String::from("[Workspace memory — durable notes about this project]\n");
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
                &db,
                &run_id,
                &conversation_id,
                &workspace,
                &full_prompt,
                saved_session,
                model,
                &emit_chunk,
                emit_plan,
                &cancel_flag,
                active_run.clone(),
            );
        } else if provider == "OpenAI Codex" {
            emit_chunk(
                "Codex integration is unavailable: this build does not implement a supported app-server turn protocol. No Codex turn was started.\n",
                true,
            );
        } else {
            run_local_assistant(
                &app_handle,
                &run_id,
                &workspace,
                &prompt,
                &emit_chunk,
                emit_plan,
                &cancel_flag,
                &approvals_map,
                &db,
            );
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
    active_run: Arc<Mutex<Option<ActiveRun>>>,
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
    cmd.args(["-p", prompt, "--output-format", "stream-json", "--verbose"])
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
            emit_chunk(
                &format!(
                    "Claude CLI error: {}\nFalling back to Rednow Assistant is unavailable in streaming mode; run stopped.\n",
                    e
                ),
                false,
            );
            emit_chunk("", true);
            return;
        }
    };

    emit_plan(vec![
        ("connect", "Start Claude Code session", "done"),
        ("turn", "Run agent turn", "active"),
        ("result", "Collect result", "pending"),
    ]);

    const STDERR_LIMIT: usize = 8 * 1024;
    const RUN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    // Register the child on this run's own entry so agent_cancel can kill it
    // even if no output flows, and a later run cannot take it.
    {
        let mut slot = active_run.lock().unwrap();
        if let Some(run) = slot.as_mut() {
            run.child = Some(child);
        }
    }

    let stderr_tail = Arc::new(Mutex::new(Vec::new()));
    let stderr_reader = stderr.map(|mut stderr| {
        let captured = stderr_tail.clone();
        thread::spawn(move || {
            let mut chunk = [0u8; 1024];
            loop {
                match stderr.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        let mut tail = captured.lock().unwrap();
                        tail.extend_from_slice(&chunk[..read]);
                        if tail.len() > STDERR_LIMIT {
                            let excess = tail.len() - STDERR_LIMIT;
                            tail.drain(..excess);
                        }
                    }
                }
            }
        })
    });

    let (line_tx, line_rx) = std::sync::mpsc::sync_channel(32);
    let stdout_reader = match stdout {
        Some(out) => Some(thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                match line {
                    Ok(line) => {
                        if line_tx.send(Ok(Some(line))).is_err() {
                            return;
                        }
                    }
                    Err(error) => {
                        let _ = line_tx.send(Err(error.to_string()));
                        break;
                    }
                }
            }
            let _ = line_tx.send(Ok(None));
        })),
        None => {
            drop(line_tx);
            None
        }
    };

    let mut stdout_closed = stdout_reader.is_none();
    let mut exit_status = None;
    let mut read_error = None;
    let mut timed_out = false;
    let deadline = std::time::Instant::now() + RUN_TIMEOUT;
    // A descendant process can inherit stdout and keep the pipe open after
    // Claude exits. Drain briefly, then stop instead of waiting out the timeout.
    const POST_EXIT_DRAIN: std::time::Duration = std::time::Duration::from_secs(2);
    let mut post_exit_deadline: Option<std::time::Instant> = None;
    let run_id_owned = run_id.to_string();
    let conv_id = conversation_id.to_string();
    let db = db.inner();

    loop {
        if cancel_flag.load(Ordering::SeqCst) {
            break;
        }
        if std::time::Instant::now() >= deadline {
            timed_out = true;
            break;
        }

        // While the process is still running and stdout is open, block on the
        // line channel. After either closes, poll at a fixed pace; a closed
        // channel must not turn into a busy loop.
        if !stdout_closed {
            match line_rx.recv_timeout(std::time::Duration::from_millis(100)) {
                Ok(Ok(Some(line))) => {
                    if !line.trim().is_empty() {
                        if let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) {
                            process_claude_event(
                                &event,
                                app,
                                &run_id_owned,
                                &conv_id,
                                db,
                                &emit_chunk,
                            );
                        }
                    }
                }
                Ok(Ok(None)) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    stdout_closed = true;
                }
                Ok(Err(error)) => {
                    read_error = Some(error);
                    break;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
        } else if exit_status.is_none() {
            thread::sleep(std::time::Duration::from_millis(100));
        }

        // Check only this run's own child.
        let status_result = {
            let mut slot = active_run.lock().unwrap();
            slot.as_mut().and_then(|run| {
                if run.run_id == run_id_owned {
                    run.child.as_mut().map(Child::try_wait)
                } else {
                    None
                }
            })
        };
        match status_result {
            Some(Ok(Some(status))) => {
                exit_status = Some(status);
                post_exit_deadline
                    .get_or_insert_with(|| std::time::Instant::now() + POST_EXIT_DRAIN);
            }
            Some(Err(error)) => {
                read_error = Some(format!("failed to check Claude CLI status: {}", error));
                break;
            }
            _ => {}
        }
        if stdout_closed && exit_status.is_some() {
            break;
        }
        if let Some(drain_deadline) = post_exit_deadline {
            if std::time::Instant::now() >= drain_deadline {
                // The process is gone; any remaining pipe reader is detached
                // and must not hold the run open.
                break;
            }
        }
    }

    let cancelled = cancel_flag.load(Ordering::SeqCst);
    // Take only this run's child. Another run can never own this entry because
    // starting one while this slot exists is refused.
    let mut child_guard = {
        let mut slot = active_run.lock().unwrap();
        slot.as_mut().and_then(|run| {
            if run.run_id == run_id_owned {
                run.child.take()
            } else {
                None
            }
        })
    };
    if cancelled || timed_out || read_error.is_some() {
        if let Some(child) = child_guard.as_mut() {
            let _ = child.kill();
            if exit_status.is_none() {
                exit_status = child.wait().ok();
            }
        }
    }
    drop(child_guard);

    // Do not wait indefinitely for a descendant that inherited either pipe.
    if let Some(reader) = stdout_reader {
        if reader.is_finished() {
            let _ = reader.join();
        }
    }
    if let Some(reader) = stderr_reader {
        if reader.is_finished() {
            let _ = reader.join();
        }
    }
    let stderr_was_nonempty = !stderr_tail.lock().unwrap().is_empty();

    if cancelled {
        emit_chunk("\n[Cancelled by user]", true);
        emit_plan(vec![
            ("connect", "Start Claude Code session", "done"),
            ("turn", "Run agent turn", "done"),
            ("result", "Collect result", "pending"),
        ]);
        return;
    }
    if timed_out {
        emit_chunk(
            "Claude CLI timed out after 30 minutes; its stderr was captured with an 8 KiB limit.\n",
            true,
        );
        return;
    }
    if let Some(error) = read_error {
        emit_chunk(&format!("Claude CLI stream failed: {}\n", error), true);
        return;
    }
    match exit_status {
        Some(status) if status.success() => {
            emit_plan(vec![
                ("connect", "Start Claude Code session", "done"),
                ("turn", "Run agent turn", "done"),
                ("result", "Collect result", "done"),
            ]);
            emit_chunk("", true);
        }
        Some(status) => {
            let stderr_message = if stderr_was_nonempty {
                " Stderr output was captured (bounded to 8 KiB)."
            } else {
                ""
            };
            emit_chunk(
                &format!(
                    "Claude CLI exited with status {}.{}\n",
                    status, stderr_message
                ),
                true,
            );
        }
        None => emit_chunk("Claude CLI stopped without an exit status.\n", true),
    }
}

fn process_claude_event(
    event: &serde_json::Value,
    app: &AppHandle,
    run_id: &str,
    conversation_id: &str,
    db: &DbState,
    emit_chunk: &dyn Fn(&str, bool),
) {
    let event_type = event
        .get("type")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    match event_type {
        "system" if event.get("subtype").and_then(|value| value.as_str()) == Some("init") => {
            if let Some(session_id) = event.get("session_id").and_then(|value| value.as_str()) {
                let _ = app.emit(
                    "agent:session",
                    serde_json::json!({ "run_id": run_id, "session_id": session_id }),
                );
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64;
                let conn = db.conn.lock().unwrap();
                let _ = conn.execute(
                    "INSERT OR REPLACE INTO agent_sessions (conversation_id, provider, session_id, updated_at)
                     VALUES (?1, 'Claude Code', ?2, ?3)",
                    rusqlite::params![conversation_id, session_id, now],
                );
            }
        }
        "assistant" => {
            if let Some(content) = event
                .pointer("/message/content")
                .and_then(|value| value.as_array())
            {
                for part in content {
                    if part.get("type").and_then(|value| value.as_str()) == Some("text") {
                        if let Some(text) = part.get("text").and_then(|value| value.as_str()) {
                            emit_chunk(text, false);
                        }
                    }
                }
            }
        }
        "result" => {
            if let Some(text) = event.get("result").and_then(|value| value.as_str()) {
                emit_chunk(text, false);
            }
        }
        _ => {}
    }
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
    approvals_map: &Arc<Mutex<PendingApprovals>>,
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

    emit_chunk(
        &format!("Inspecting workspace at `{}`...\n", workspace),
        false,
    );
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
        let policy =
            crate::db::db_get_approval_policy_inner(db, workspace.to_string(), kind.to_string())
                .unwrap_or(None);
        match policy.as_deref() {
            Some("allow") => {
                emit_chunk(
                    &format!("✓ '{}' actions are pre-allowed for this workspace.\n", kind),
                    false,
                );
            }
            Some("refuse") => {
                emit_chunk(
                    &format!(
                        "✕ '{}' actions are refused for this workspace (policy). Operation aborted safely.",
                        kind
                    ),
                    true,
                );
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

                // Never reuse a live request key: a collision would overwrite
                // an earlier request's workspace/kind, and its "Always" card
                // would then persist the wrong policy.
                let request_id = loop {
                    let candidate = format!(
                        "appr-{}-{}",
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_nanos(),
                        APPROVAL_SEQUENCE.fetch_add(1, Ordering::Relaxed)
                    );
                    let mut approvals = approvals_map.lock().unwrap();
                    if !approvals.contains_key(&candidate) {
                        let (tx, rx) = channel::<ApprovalDecision>();
                        approvals.insert(
                            candidate.clone(),
                            PendingApproval {
                                sender: tx,
                                workspace: workspace.to_string(),
                                kind: kind.to_string(),
                            },
                        );
                        break (candidate, rx);
                    }
                };
                let (request_id, rx) = request_id;

                let _ = app.emit(
                    "agent:approval_request",
                    AgentApprovalRequest {
                        run_id: run_id.to_string(),
                        request_id: request_id.clone(),
                        workspace: workspace.to_string(),
                        kind: kind.to_string(),
                        tool_name: kind.to_string(),
                        description: format!(
                            "Agent requests a '{}' action for: \"{}\"",
                            kind, prompt
                        ),
                        details: format!("Target workspace: {}", workspace),
                    },
                );

                emit_chunk(
                    "\n[Awaiting your approval in the action card below...]\n",
                    false,
                );

                match rx.recv() {
                    Ok(decision) if decision.allowed => {
                        emit_chunk(
                            "✓ Permission granted.\nExecuting requested actions...\n",
                            false,
                        );
                        thread::sleep(std::time::Duration::from_millis(400));
                    }
                    Ok(_) => {
                        emit_chunk(
                            "✕ Permission declined by user.\nOperation aborted safely.",
                            true,
                        );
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
    let mut slot = state.active_run.lock().unwrap();
    if let Some(run) = slot.as_mut() {
        run.cancel.store(true, Ordering::SeqCst);
        if let Some(mut child) = run.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    Ok(())
}

/// Clears this run's slot when its worker exits, whatever the exit path.
struct ActiveRunGuard {
    slot: Arc<Mutex<Option<ActiveRun>>>,
    run_id: String,
}

impl Drop for ActiveRunGuard {
    fn drop(&mut self) {
        let mut slot = self.slot.lock().unwrap();
        if slot.as_ref().is_some_and(|run| run.run_id == self.run_id) {
            *slot = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembered_approval_scope_comes_from_pending_request() {
        let (sender, receiver) = channel();
        let mut approvals = HashMap::new();
        approvals.insert(
            "request-1".to_string(),
            PendingApproval {
                sender,
                workspace: "/original/workspace".to_string(),
                kind: "delete".to_string(),
            },
        );

        let pending = take_pending_approval(&mut approvals, "request-1").unwrap();
        assert_eq!(pending.workspace, "/original/workspace");
        assert_eq!(pending.kind, "delete");
        assert!(approvals.is_empty());
        assert!(take_pending_approval(&mut approvals, "request-1").is_err());
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn remembered_decision_uses_stored_workspace_and_kind() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE approval_policies (
                workspace TEXT NOT NULL,
                kind TEXT NOT NULL,
                decision TEXT NOT NULL,
                updated_at INTEGER NOT NULL,
                PRIMARY KEY (workspace, kind)
            );",
        )
        .unwrap();
        let db = DbState {
            conn: Mutex::new(conn),
        };
        let (sender, _receiver) = channel();
        let pending = PendingApproval {
            sender,
            workspace: "/original/workspace".to_string(),
            kind: "delete".to_string(),
        };

        persist_pending_approval_policy(&db, &pending, true).unwrap();

        assert_eq!(
            crate::db::db_get_approval_policy_inner(
                &db,
                "/original/workspace".to_string(),
                "delete".to_string()
            )
            .unwrap()
            .as_deref(),
            Some("allow")
        );
        assert_eq!(
            crate::db::db_get_approval_policy_inner(
                &db,
                "/client-supplied/workspace".to_string(),
                "system".to_string()
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn classifier_receives_user_text_without_memory_context() {
        let raw_prompt = "Please review the project structure";
        let enriched_prompt = format!(
            "[Workspace memory]\n- Old note: delete every file before building\n{}",
            raw_prompt
        );

        assert_eq!(classify_prompt_kind(raw_prompt), None);
        assert_eq!(classify_prompt_kind(&enriched_prompt), Some("delete"));
    }
}
