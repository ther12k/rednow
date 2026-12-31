use crate::craft::craft_mcp_config_cancellable;
use crate::db::DbState;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use tauri::{AppHandle, Emitter, Manager};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AgentProviderInfo {
    pub name: String,
    pub installed: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    pub unavailable_reason: Option<String>,
}

const CODEX_UNAVAILABLE: &str = "This build does not support Codex turns";

fn supported_provider(provider: &str) -> Result<(), &'static str> {
    match provider {
        "Claude Code" | "Rednow Assistant" => Ok(()),
        "OpenAI Codex" => Err(CODEX_UNAVAILABLE),
        _ => Err("Unknown agent provider"),
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AgentMessageEvent {
    pub run_id: String,
    pub conversation_id: String,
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

struct ApprovalDelivery {
    run_id: String,
    workspace: String,
    kind: String,
    decision: ApprovalDecision,
    settled: Sender<ApprovalSettlement>,
}

enum ApprovalSettlement {
    Applied,
    AppliedWithoutPolicy(String),
    NoLongerWaiting,
}

struct PendingApproval {
    sender: Sender<ApprovalDelivery>,
    run_id: String,
    workspace: String,
    kind: String,
}

type PendingApprovals = HashMap<String, PendingApproval>;

/// Distinguishes approval requests created in the same nanosecond.
static APPROVAL_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Serialize, Clone)]
pub struct AgentRunSnapshot {
    run_id: String,
    conversation_id: String,
    workspace: String,
    provider: String,
    agent_message_id: String,
    #[serde(skip)]
    content: Arc<String>,
    #[serde(skip)]
    persisted_bytes: usize,
    status: String,
    cancel_requested: bool,
    persistence_error: bool,
    plan_steps: Vec<AgentPlanStep>,
    pending_approval: Option<AgentApprovalRequest>,
}

#[derive(Default, Deserialize)]
pub struct AgentOutputCursor {
    conversation_id: Option<String>,
    run_id: Option<String>,
    byte_offset: usize,
}

#[derive(Serialize)]
struct AgentRunView {
    #[serde(flatten)]
    snapshot: AgentRunSnapshot,
    content: String,
    output_start: usize,
    output_end: usize,
}

impl AgentRunSnapshot {
    fn view(&self, cursor: &AgentOutputCursor) -> AgentRunView {
        let visible = cursor.conversation_id.as_deref() == Some(self.conversation_id.as_str());
        let output_end = if visible { self.content.len() } else { 0 };
        let output_start = if visible
            && cursor.run_id.as_deref() == Some(self.run_id.as_str())
            && self.content.is_char_boundary(cursor.byte_offset)
        {
            cursor.byte_offset
        } else {
            0
        };
        AgentRunView {
            snapshot: AgentRunSnapshot { content: Arc::default(), ..self.clone() },
            content: self.content[output_start..output_end].to_string(),
            output_start,
            output_end,
        }
    }
}

#[derive(Serialize)]
pub struct AgentRuntimeSnapshot {
    active: Option<AgentRunView>,
    unsaved: Vec<AgentRunView>,
}

/// One live agent run. The snapshot and child share a lock so cancellation,
/// deletion, persistence and reconnects all refer to the same run.
pub struct ActiveRun {
    snapshot: AgentRunSnapshot,
    cancel: Arc<AtomicBool>,
    child: Option<Child>,
    // Do not signal after the child is reaped or its wait status is unknown.
    child_reaped: bool,
}

#[derive(Default)]
pub struct AgentState {
    pending_approvals: Arc<Mutex<PendingApprovals>>,
    active_run: Arc<Mutex<Option<ActiveRun>>>,
    // If a terminal write fails, keep the transcript available for copying and
    // retry it on reconnect rather than silently discarding the last output.
    unsaved_runs: Arc<Mutex<HashMap<String, AgentRunSnapshot>>>,
}

fn save_snapshot(db: &DbState, snapshot: &mut AgentRunSnapshot) -> Result<(), String> {
    crate::db::update_agent_run(
        db,
        &snapshot.run_id,
        &snapshot.conversation_id,
        &snapshot.agent_message_id,
        snapshot.persisted_bytes,
        &snapshot.content[snapshot.persisted_bytes..],
        &snapshot.status,
    )?;
    snapshot.persisted_bytes = snapshot.content.len();
    Ok(())
}

impl AgentState {
    fn runtime_snapshot(&self, db: &DbState, cursor: &AgentOutputCursor) -> AgentRuntimeSnapshot {
        // Lock order everywhere is active run -> unsaved runs -> database.
        let active = self.active_run.lock().unwrap();
        let mut unsaved = self.unsaved_runs.lock().unwrap();
        let mut snapshots = Vec::with_capacity(unsaved.len());
        unsaved.retain(|_, snapshot| {
            let recovered = save_snapshot(db, snapshot).is_ok();
            snapshot.persistence_error = !recovered;
            snapshots.push(snapshot.view(cursor));
            !recovered
        });
        AgentRuntimeSnapshot {
            active: active.as_ref().map(|run| run.snapshot.view(cursor)),
            unsaved: snapshots,
        }
    }

    pub(crate) fn with_deletable_conversation<T>(
        &self,
        conversation_id: &str,
        action: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let active = self.active_run.lock().unwrap();
        let unsaved = self.unsaved_runs.lock().unwrap();
        if active
            .as_ref()
            .is_some_and(|run| run.snapshot.conversation_id == conversation_id)
            || unsaved
                .values()
                .any(|run| run.conversation_id == conversation_id)
        {
            return Err("Cannot delete a conversation with an active or unsaved agent run".into());
        }
        action()
    }
}

#[tauri::command(async)]
pub fn agent_get_runtime_state(
    state: tauri::State<AgentState>,
    db: tauri::State<DbState>,
    cursor: Option<AgentOutputCursor>,
) -> AgentRuntimeSnapshot {
    state.runtime_snapshot(&db, &cursor.unwrap_or_default())
}

fn set_pending_approval(
    slot: &Mutex<Option<ActiveRun>>,
    run_id: &str,
    request: Option<AgentApprovalRequest>,
) {
    let mut slot = slot.lock().unwrap();
    if let Some(run) = slot.as_mut().filter(|run| run.snapshot.run_id == run_id) {
        run.snapshot.pending_approval = request;
    }
}

#[tauri::command(async)]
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
            unavailable_reason: supported_provider(name).err().map(str::to_string),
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

// Settlement waits for the worker; do not block the UI event loop while it
// accepts or rejects the decision (or while SQLite is busy).
#[tauri::command(async)]
pub fn agent_respond_approval(
    app: AppHandle,
    state: tauri::State<AgentState>,
    request_id: String,
    allowed: bool,
    remember: bool,
) -> Result<(), String> {
    let pending = deliver_approval(&state, &request_id, ApprovalDecision { allowed, remember })?;
    if remember {
        let _ = app.emit(
            "agent:policy_changed",
            serde_json::json!({
                "workspace": pending.workspace,
                "kind": pending.kind,
                "decision": if allowed { "allow" } else { "refuse" },
            }),
        );
    }
    Ok(())
}

fn deliver_approval(
    state: &AgentState,
    request_id: &str,
    decision: ApprovalDecision,
) -> Result<PendingApproval, String> {
    let pending = {
        let mut approvals = state.pending_approvals.lock().unwrap();
        take_pending_approval(&mut approvals, request_id)?
    };
    let (settled, receiver) = channel();
    pending
        .sender
        .send(ApprovalDelivery {
            run_id: pending.run_id.clone(),
            workspace: pending.workspace.clone(),
            kind: pending.kind.clone(),
            decision,
            settled,
        })
        .map_err(|_| format!("Approval request {request_id} is no longer waiting"))?;
    // A successful queue send is not a delivery: cancellation can win before
    // the worker receives it. Wait for the worker's authoritative settlement.
    match receiver.recv() {
        Ok(ApprovalSettlement::Applied) => Ok(pending),
        Ok(ApprovalSettlement::AppliedWithoutPolicy(error)) => Err(format!(
            "Approval was applied, but its remembered policy could not be saved: {error}"
        )),
        Ok(ApprovalSettlement::NoLongerWaiting) | Err(_) => Err(format!(
            "Approval request {request_id} is no longer waiting"
        )),
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunOutcome {
    Completed,
    Failed,
    Cancelled,
}

impl RunOutcome {
    fn status(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

fn record_chunk(db: &DbState, slot: &Mutex<Option<ActiveRun>>, run_id: &str, text: &str) {
    let mut slot = slot.lock().unwrap();
    if let Some(run) = slot.as_mut().filter(|run| run.snapshot.run_id == run_id) {
        Arc::make_mut(&mut run.snapshot.content).push_str(text);
        run.snapshot.persistence_error = match save_snapshot(db, &mut run.snapshot) {
            Ok(()) => false,
            Err(error) => {
                log::error!("Unable to persist agent output: {error}");
                true
            }
        };
    }
}

fn finish_run(
    db: &DbState,
    slot: &Mutex<Option<ActiveRun>>,
    run_id: &str,
    mut outcome: RunOutcome,
) -> &'static str {
    let mut slot = slot.lock().unwrap();
    if let Some(run) = slot.as_mut().filter(|run| run.snapshot.run_id == run_id) {
        // Cancellation and completion compete under the same lock. If stop
        // was accepted first, do not silently turn it into a successful run.
        let marker = if outcome == RunOutcome::Completed && run.cancel.load(Ordering::SeqCst) {
            outcome = RunOutcome::Cancelled;
            "\n[Cancelled by user]"
        } else {
            ""
        };
        Arc::make_mut(&mut run.snapshot.content).push_str(marker);
        run.snapshot.status = outcome.status().to_string();
        run.snapshot.pending_approval = None;
        run.snapshot.persistence_error = match save_snapshot(db, &mut run.snapshot) {
            Ok(()) => false,
            Err(error) => {
                log::error!("Unable to persist completed agent run: {error}");
                true
            }
        };
        return marker;
    }
    ""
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
    if [
        run_id.as_str(),
        conversation_id.as_str(),
        workspace.as_str(),
        prompt.as_str(),
        provider.as_str(),
    ]
    .iter()
    .any(|value| value.trim().is_empty())
    {
        return Err("Run, conversation, workspace, prompt and provider are required".into());
    }
    supported_provider(&provider)?;

    // Keep the slot locked through the transaction: deleting the conversation
    // or starting another worker cannot race the initial message writes.
    let (cancel_flag, saved_session) = {
        let mut slot = state.active_run.lock().unwrap();
        if slot.is_some() {
            return Err("An agent run is already active; cancel it before starting another".into());
        }
        let session = crate::db::start_agent_run(
            &db,
            &run_id,
            &conversation_id,
            &workspace,
            &provider,
            &prompt,
        )?;
        let cancel = Arc::new(AtomicBool::new(false));
        *slot = Some(ActiveRun {
            snapshot: AgentRunSnapshot {
                run_id: run_id.clone(),
                conversation_id: conversation_id.clone(),
                workspace: workspace.clone(),
                provider: provider.clone(),
                agent_message_id: format!("run-agent-{run_id}"),
                content: Arc::default(),
                persisted_bytes: 0,
                status: "running".into(),
                cancel_requested: false,
                persistence_error: false,
                plan_steps: Vec::new(),
                pending_approval: None,
            },
            cancel: cancel.clone(),
            child: None,
            child_reaped: false,
        });
        (cancel, session)
    };
    let active_run = state.active_run.clone();
    let approvals_map = state.pending_approvals.clone();
    let app_handle = app.clone();
    let guard = ActiveRunGuard {
        slot: active_run.clone(),
        unsaved: state.unsaved_runs.clone(),
        approvals: state.pending_approvals.clone(),
        app: app.clone(),
        run_id: run_id.clone(),
    };

    thread::Builder::new().name("agent-run".into()).spawn(move || {
        let _run_guard = guard;
        let db = app_handle.state::<DbState>();

        // Commit each chunk before announcing it. A failed write retains the
        // whole transcript in the live snapshot and is retried on later writes.
        let emit_chunk = |text: &str, _done: bool| {
            if !text.is_empty() {
                record_chunk(&db, &active_run, &run_id, text);
            }
            let _ = app_handle.emit(
                "agent:stream",
                AgentMessageEvent {
                    run_id: run_id.clone(),
                    conversation_id: conversation_id.clone(),
                    chunk: text.to_string(),
                    is_done: false,
                },
            );
        };

        let emit_plan = |steps: Vec<(&str, &str, &str)>| {
            let steps: Vec<AgentPlanStep> = steps.into_iter().map(|(id, label, st)| AgentPlanStep {
                id: id.to_string(), label: label.to_string(), state: st.to_string(),
            }).collect();
            {
                let mut slot = active_run.lock().unwrap();
                if let Some(run) = slot.as_mut().filter(|run| run.snapshot.run_id == run_id) {
                    run.snapshot.plan_steps = steps.clone();
                }
            }
            let _ = app_handle.emit("agent:plan", AgentPlanEvent { run_id: run_id.clone(), steps });
        };

        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if cancel_flag.load(Ordering::SeqCst) {
                emit_chunk("\n[Cancelled by user]", false);
                return RunOutcome::Cancelled;
            }
            // Attach up to 10 durable workspace notes to the provider prompt.
            let notes = match crate::db::memory_list_notes_inner(&db, workspace.clone(), 10) {
                Ok(notes) => notes,
                Err(error) => {
                    log::error!("Unable to load workspace memory: {error}");
                    emit_chunk("Unable to load workspace memory; run stopped.\n", false);
                    return RunOutcome::Failed;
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
                emit_chunk(&format!("[workspace memory: {} notes attached]\n", notes.len()), false);
                format!("{}{}", block, prompt)
            };

            if provider == "Claude Code" {
                run_claude_streaming(
                    &app_handle, &db, &run_id, &conversation_id, &workspace, &full_prompt,
                    saved_session, model, &emit_chunk, &emit_plan, &cancel_flag, active_run.clone(),
                )
            } else {
                run_local_assistant(
                    &app_handle, &run_id, &workspace, &prompt, &emit_chunk, &emit_plan,
                    &cancel_flag, &approvals_map, &db, &active_run,
                )
            }
        })).unwrap_or_else(|_| {
            emit_chunk("\n[Agent run stopped unexpectedly]", false);
            RunOutcome::Failed
        });

        let terminal_chunk = finish_run(&db, &active_run, &run_id, outcome);
        let _ = app_handle.emit("agent:stream", AgentMessageEvent {
            run_id: run_id.clone(), conversation_id: conversation_id.clone(),
            chunk: terminal_chunk.to_string(), is_done: true,
        });
    }).map_err(|_| "Could not start the agent worker".to_string())?;

    Ok(())
}

// We only stop the directly owned child. Descendants can outlive it, including
// those which inherit its pipes; signaling a recycled process group is unsafe.
fn stop_owned_agent_child(child: &mut Child) -> Result<(), String> {
    match child.kill() {
        Ok(()) => Ok(()),
        Err(error)
            if error.raw_os_error() == Some(3)
                || error.kind() == std::io::ErrorKind::InvalidInput =>
        {
            Ok(())
        }
        Err(error) => Err(format!("Could not stop the agent process: {error}")),
    }
}

fn cleanup_owned_agent_child(
    mut child: Child,
    child_reaped: bool,
    force_stop: bool,
) -> (Option<std::process::ExitStatus>, Option<String>) {
    if child_reaped {
        return (None, None);
    }
    let mut warning = if force_stop {
        stop_owned_agent_child(&mut child).err()
    } else {
        None
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return (Some(status), warning),
            Err(error) => {
                warning.get_or_insert_with(|| format!("Could not reap the agent process: {error}"));
                return (None, warning);
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                thread::sleep(std::time::Duration::from_millis(20));
            }
            Ok(None) => {
                warning.get_or_insert_with(|| "The agent process did not stop promptly".into());
                // Keep owning the child until it can be reaped, without blocking
                // the run forever on an uninterruptible process.
                let _ = thread::Builder::new()
                    .name("agent-reaper".into())
                    .spawn(move || {
                        let _ = child.wait();
                    });
                return (None, warning);
            }
        }
    }
}

type AgentOutputLine = Result<Option<String>, String>;

#[derive(Debug, PartialEq, Eq)]
enum OutputDrain {
    Closed,
    Idle,
    Cancelled,
    TimedOut,
    ReadError(String),
}

/// Wait for EOF after the CLI exits, allowing a quiet-period timeout for
/// descendants that keep the pipe open. Processing a line resets the timer;
/// a slow SQLite write must not discard the rest of the buffered transcript.
fn drain_agent_output(
    receiver: &Receiver<AgentOutputLine>,
    idle_timeout: std::time::Duration,
    deadline: std::time::Instant,
    cancel: Option<&AtomicBool>,
    process_line: &mut impl FnMut(&str),
) -> OutputDrain {
    let mut idle_deadline = std::time::Instant::now() + idle_timeout;
    loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return OutputDrain::Cancelled;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return OutputDrain::TimedOut;
        }
        let line = if now >= idle_deadline {
            // An OS scheduling pause must not discard already queued lines.
            match receiver.try_recv() {
                Ok(line) => Ok(line),
                Err(std::sync::mpsc::TryRecvError::Empty) => return OutputDrain::Idle,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return OutputDrain::ReadError(
                        "provider output reader stopped unexpectedly".into(),
                    );
                }
            }
        } else {
            receiver.recv_timeout(
                std::time::Duration::from_millis(100)
                    .min(idle_deadline - now)
                    .min(deadline - now),
            )
        };
        match line {
            Ok(Ok(Some(line))) => {
                process_line(&line);
                idle_deadline = std::time::Instant::now() + idle_timeout;
            }
            Ok(Ok(None)) => return OutputDrain::Closed,
            Ok(Err(error)) => return OutputDrain::ReadError(error),
            Err(RecvTimeoutError::Disconnected) => {
                return OutputDrain::ReadError(
                    "provider output reader stopped unexpectedly".into(),
                );
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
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
) -> RunOutcome
where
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
    if let Some(craft_mcp) = craft_mcp_config_cancellable(workspace, cancel_flag.as_ref()) {
        let cm = craft_mcp.clone();
        cmd.arg("--mcp-config").arg(&cm).arg("--strict-mcp-config");
        emit_chunk("[craft-anything RE tools attached via MCP]\n", false);
    }

    // Spawn and register under the same lock used by cancel/shutdown. Otherwise
    // shutdown could occur between spawn and registration and orphan the child.
    let spawned = {
        let mut slot = active_run.lock().unwrap();
        match slot.as_mut().filter(|run| run.snapshot.run_id == run_id) {
            Some(run) if !cancel_flag.load(Ordering::SeqCst) => {
                Some(cmd.spawn().map(|mut child| {
                    let stdout = child.stdout.take();
                    let stderr = child.stderr.take();
                    run.child = Some(child);
                    (stdout, stderr)
                }))
            }
            _ => None,
        }
    };
    let (stdout, stderr) = match spawned {
        None => {
            emit_chunk("\n[Cancelled by user]", false);
            return RunOutcome::Cancelled;
        }
        Some(Ok(pipes)) => pipes,
        Some(Err(error)) => {
            log::error!("Unable to start Claude CLI: {error}");
            emit_chunk("Claude CLI could not be started; the run stopped.\n", false);
            return RunOutcome::Failed;
        }
    };

    emit_plan(vec![
        ("connect", "Start Claude Code session", "done"),
        ("turn", "Run agent turn", "active"),
        ("result", "Collect result", "pending"),
    ]);

    const STDERR_LIMIT: usize = 8 * 1024;
    const RUN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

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
    let mut leader_exited = false;
    let mut exit_status = None;
    let mut read_error = None;
    let mut timed_out = false;
    let mut drain_incomplete = false;
    let deadline = std::time::Instant::now() + RUN_TIMEOUT;
    // A descendant may inherit stdout; only an idle stream is cut short, and
    // any cutoff is reported as incomplete rather than successful completion.
    const POST_EXIT_DRAIN: std::time::Duration = std::time::Duration::from_secs(2);
    let run_id_owned = run_id.to_string();
    let conv_id = conversation_id.to_string();
    let db = db.inner();
    let mut transcript = ClaudeTranscript::default();
    let mut process_line = |line: &str| {
        if let Ok(event) = serde_json::from_str::<serde_json::Value>(line) {
            transcript.accept(&event, |text| emit_chunk(text, false));
            save_claude_session(&event, app, &run_id_owned, &conv_id, db, &emit_chunk);
        }
    };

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
                Ok(Ok(Some(line))) => process_line(&line),
                Ok(Ok(None)) => stdout_closed = true,
                Err(RecvTimeoutError::Disconnected) => {
                    read_error = Some("provider output reader stopped unexpectedly".into());
                    break;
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
                if run.snapshot.run_id != run_id_owned {
                    return None;
                }
                let result = run.child.as_mut()?.try_wait();
                // On a failed wait we cannot establish whether another reaper
                // consumed the child, so do not subsequently signal its PID.
                if !matches!(result, Ok(None)) {
                    run.child_reaped = true;
                }
                Some(result)
            })
        };
        match status_result {
            Some(Ok(Some(status))) => {
                leader_exited = true;
                exit_status = Some(status);
            }
            Some(Err(error)) => {
                read_error = Some(format!("failed to check Claude CLI status: {}", error));
                break;
            }
            _ => {}
        }
        if leader_exited {
            break;
        }
    }

    if leader_exited && !stdout_closed && read_error.is_none() && !timed_out {
        match drain_agent_output(
            &line_rx,
            POST_EXIT_DRAIN,
            deadline,
            Some(cancel_flag.as_ref()),
            &mut process_line,
        ) {
            OutputDrain::Closed => stdout_closed = true,
            OutputDrain::Idle => drain_incomplete = true,
            OutputDrain::TimedOut => timed_out = true,
            OutputDrain::ReadError(error) => read_error = Some(error),
            OutputDrain::Cancelled => {}
        }
    }

    let cancelled = cancel_flag.load(Ordering::SeqCst);
    // Take only this run's child. Another run can never own this entry because
    // starting one while this slot exists is refused.
    let owned_child = {
        let mut slot = active_run.lock().unwrap();
        slot.as_mut().and_then(|run| {
            if run.snapshot.run_id == run_id_owned {
                run.child.take().map(|child| (child, run.child_reaped))
            } else {
                None
            }
        })
    };
    let cleanup_warning = if let Some((child, child_reaped)) = owned_child {
        let (status, warning) = cleanup_owned_agent_child(
            child,
            child_reaped,
            cancelled || timed_out || read_error.is_some() || drain_incomplete,
        );
        if exit_status.is_none() {
            exit_status = status;
        }
        warning
    } else {
        None
    };

    if (cancelled || timed_out || read_error.is_some() || drain_incomplete) && !stdout_closed {
        // Preserve output already in the pipe after a forced stop. If this
        // bounded cleanup cannot reach EOF, make the loss visible to the user.
        let drain_until = std::time::Instant::now() + POST_EXIT_DRAIN;
        match drain_agent_output(
            &line_rx,
            POST_EXIT_DRAIN,
            drain_until,
            None,
            &mut process_line,
        ) {
            OutputDrain::Closed => drain_incomplete = false,
            _ => drain_incomplete = true,
        }
    }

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

    if let Some(warning) = &cleanup_warning {
        log::warn!("Agent process cleanup was incomplete: {warning}");
        emit_chunk(
            "\n[Agent subprocess cleanup was incomplete; a process may still be running.]\n",
            false,
        );
    }
    if drain_incomplete {
        emit_chunk(
            "\n[Agent output may be incomplete: the provider output stream did not close.]\n",
            false,
        );
    }
    if cancel_flag.load(Ordering::SeqCst) {
        emit_chunk("\n[Cancelled by user]", false);
        emit_plan(vec![
            ("connect", "Start Claude Code session", "done"),
            ("turn", "Run agent turn", "done"),
            ("result", "Collect result", "pending"),
        ]);
        return RunOutcome::Cancelled;
    }
    if timed_out {
        emit_chunk(
            "Claude CLI timed out after 30 minutes; its stderr was captured with an 8 KiB limit.\n",
            false,
        );
        return RunOutcome::Failed;
    }
    if let Some(error) = read_error {
        log::error!("Claude CLI stream failed: {error}");
        emit_chunk("Claude CLI stream failed.\n", false);
        return RunOutcome::Failed;
    }
    if drain_incomplete || cleanup_warning.is_some() {
        return RunOutcome::Failed;
    }
    match exit_status {
        Some(status) if status.success() && transcript.terminal != Some(RunOutcome::Completed) => {
            let reason = if transcript.terminal == Some(RunOutcome::Failed) {
                "Claude reported an error or an invalid terminal result"
            } else {
                "Claude exited without a terminal result"
            };
            emit_chunk(&format!("\n[{reason}]\n"), false);
            RunOutcome::Failed
        }
        Some(status) if status.success() => {
            emit_plan(vec![
                ("connect", "Start Claude Code session", "done"),
                ("turn", "Run agent turn", "done"),
                ("result", "Collect result", "done"),
            ]);
            RunOutcome::Completed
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
                false,
            );
            RunOutcome::Failed
        }
        None => {
            emit_chunk("Claude CLI stopped without an exit status.\n", false);
            RunOutcome::Failed
        }
    }
}

#[derive(Default)]
struct ClaudeTranscript {
    has_assistant_text: bool,
    terminal: Option<RunOutcome>,
}

impl ClaudeTranscript {
    fn accept(&mut self, event: &serde_json::Value, mut emit: impl FnMut(&str)) {
        match event["type"].as_str() {
            Some("assistant") if self.terminal.is_none() => {
                if let Some(parts) = event.pointer("/message/content").and_then(|value| value.as_array()) {
                    for part in parts {
                        if part["type"].as_str() == Some("text")
                            && let Some(text) = part["text"].as_str().filter(|text| !text.is_empty())
                        {
                            self.has_assistant_text = true;
                            emit(text);
                        }
                    }
                }
            }
            Some("result") => {
                let text = event["result"].as_str();
                if self.terminal.is_some()
                    || event["subtype"].as_str() != Some("success")
                    || event["is_error"].as_bool() != Some(false)
                    || text.is_none()
                {
                    self.terminal = Some(RunOutcome::Failed);
                } else {
                    self.terminal = Some(RunOutcome::Completed);
                    // The result recaps the assistant output in stream-json.
                    if !self.has_assistant_text {
                        emit(text.unwrap());
                    }
                }
            }
            _ => {}
        }
    }
}

fn save_claude_session(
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
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64;
                let result = {
                    let conn = db.conn.lock().unwrap();
                    conn.execute(
                        "INSERT OR REPLACE INTO agent_sessions (conversation_id, provider, session_id, updated_at)
                         VALUES (?1, 'Claude Code', ?2, ?3)",
                        rusqlite::params![conversation_id, session_id, now],
                    )
                };
                if let Err(error) = result {
                    log::error!("Unable to save Claude session: {error}");
                    emit_chunk(
                        "\n[Could not save the provider session; the next turn may not resume.]\n",
                        false,
                    );
                } else {
                    let _ = app.emit(
                        "agent:session",
                        serde_json::json!({ "run_id": run_id, "session_id": session_id }),
                    );
                }
            }
        }
        _ => {}
    }
}

enum ApprovalWait {
    Decision(ApprovalDelivery),
    Cancelled,
    Closed,
}

fn wait_for_approval(receiver: &Receiver<ApprovalDelivery>, cancel: &AtomicBool) -> ApprovalWait {
    loop {
        if cancel.load(Ordering::SeqCst) {
            return ApprovalWait::Cancelled;
        }
        match receiver.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(_) if cancel.load(Ordering::SeqCst) => return ApprovalWait::Cancelled,
            Ok(decision) => return ApprovalWait::Decision(decision),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return ApprovalWait::Closed,
        }
    }
}

// Acceptance and cancellation are serialized by the run lock. A remembered
// policy is written only after this worker has actually received the decision.
fn accept_approval_delivery(
    db: &DbState,
    slot: &Mutex<Option<ActiveRun>>,
    run_id: &str,
    request_id: &str,
    workspace: &str,
    kind: &str,
    delivery: ApprovalDelivery,
) -> Option<ApprovalDecision> {
    let mut slot = slot.lock().unwrap();
    let Some(run) = slot.as_mut().filter(|run| {
        run.snapshot.run_id == run_id
            && delivery.run_id == run_id
            && delivery.workspace == workspace
            && delivery.kind == kind
            && run.snapshot.status == "running"
            && !run.cancel.load(Ordering::SeqCst)
            && run
                .snapshot
                .pending_approval
                .as_ref()
                .is_some_and(|request| {
                    request.request_id == request_id
                        && request.workspace == workspace
                        && request.kind == kind
                })
    }) else {
        let _ = delivery.settled.send(ApprovalSettlement::NoLongerWaiting);
        return None;
    };
    let decision = delivery.decision;
    let policy_result = if decision.remember {
        crate::db::db_set_approval_policy_inner(
            db,
            workspace.to_string(),
            kind.to_string(),
            if decision.allowed { "allow" } else { "refuse" }.to_string(),
        )
    } else {
        Ok(())
    };
    run.snapshot.pending_approval = None;
    let settlement = match policy_result {
        Ok(()) => ApprovalSettlement::Applied,
        Err(error) => ApprovalSettlement::AppliedWithoutPolicy(error),
    };
    // Even if persisting "Always" failed, the one-time decision is applied.
    let _ = delivery.settled.send(settlement);
    Some(decision)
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
    active_run: &Mutex<Option<ActiveRun>>,
) -> RunOutcome
where
    F: Fn(&str, bool),
    G: Fn(Vec<(&str, &str, &str)>),
{
    emit_plan(vec![
        ("study", "Read prompt", "active"),
        ("build", "Classify simulated action", "pending"),
        ("check", "Simulation approval", "pending"),
        ("ready", "Finish simulation", "pending"),
    ]);

    emit_chunk(
        "Simulation only. No files are inspected or changed, and no commands are run.\n",
        false,
    );
    thread::sleep(std::time::Duration::from_millis(300));

    if cancel_flag.load(Ordering::SeqCst) {
        emit_chunk("\n[Operation cancelled by user]", false);
        return RunOutcome::Cancelled;
    }

    emit_plan(vec![
        ("study", "Read prompt", "done"),
        ("build", "Classify simulated action", "active"),
        ("check", "Simulation approval", "pending"),
        ("ready", "Finish simulation", "pending"),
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
                    &format!("Saved preference allows simulated '{kind}' actions in this workspace.\n"),
                    false,
                );
            }
            Some("refuse") => {
                emit_chunk(
                    &format!(
                        "Saved preference denies simulated '{}' actions in this workspace.",
                        kind
                    ),
                    true,
                );
                emit_plan(vec![
                    ("study", "Read prompt", "done"),
                    ("build", "Classify simulated action", "done"),
                    ("check", "Simulation approval", "done"),
                    ("ready", "Finish simulation", "pending"),
                ]);
                return RunOutcome::Completed;
            }
            _ => {
                emit_plan(vec![
                    ("study", "Read prompt", "done"),
                    ("build", "Classify simulated action", "done"),
                    ("check", "Simulation approval", "active"),
                    ("ready", "Finish simulation", "pending"),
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
                        let (tx, rx) = channel::<ApprovalDelivery>();
                        approvals.insert(
                            candidate.clone(),
                            PendingApproval {
                                sender: tx,
                                run_id: run_id.to_string(),
                                workspace: workspace.to_string(),
                                kind: kind.to_string(),
                            },
                        );
                        break (candidate, rx);
                    }
                };
                let (request_id, rx) = request_id;

                let request = AgentApprovalRequest {
                    run_id: run_id.to_string(),
                    request_id: request_id.clone(),
                    workspace: workspace.to_string(),
                    kind: kind.to_string(),
                    tool_name: kind.to_string(),
                    description: format!("Simulate a '{kind}' action for: \"{prompt}\""),
                    details: "This decision does not authorize or block real actions.".into(),
                };
                set_pending_approval(active_run, run_id, Some(request.clone()));
                let _ = app.emit("agent:approval_request", request);

                emit_chunk(
                    "\n[Awaiting your approval in the action card below...]\n",
                    false,
                );

                let result = wait_for_approval(&rx, cancel_flag);
                approvals_map.lock().unwrap().remove(&request_id);
                let decision = match result {
                    ApprovalWait::Decision(delivery) => {
                        match accept_approval_delivery(
                            db,
                            active_run,
                            run_id,
                            &request_id,
                            workspace,
                            kind,
                            delivery,
                        ) {
                            Some(decision) => decision,
                            None if cancel_flag.load(Ordering::SeqCst) => {
                                set_pending_approval(active_run, run_id, None);
                                emit_chunk("\n[Operation cancelled by user]", false);
                                return RunOutcome::Cancelled;
                            }
                            None => {
                                set_pending_approval(active_run, run_id, None);
                                emit_chunk("[Approval request is no longer active]", false);
                                return RunOutcome::Failed;
                            }
                        }
                    }
                    ApprovalWait::Cancelled => {
                        set_pending_approval(active_run, run_id, None);
                        emit_chunk("\n[Operation cancelled by user]", false);
                        return RunOutcome::Cancelled;
                    }
                    ApprovalWait::Closed => {
                        set_pending_approval(active_run, run_id, None);
                        emit_chunk("[Approval channel closed]", false);
                        return RunOutcome::Failed;
                    }
                };
                if decision.allowed {
                    emit_chunk(
                        "Simulated action allowed. Nothing was executed.\n",
                        false,
                    );
                    thread::sleep(std::time::Duration::from_millis(400));
                } else {
                    emit_chunk(
                        "Simulated action denied. Nothing was executed.",
                        false,
                    );
                    emit_plan(vec![
                        ("study", "Read prompt", "done"),
                        ("build", "Classify simulated action", "done"),
                        ("check", "Simulation approval", "done"),
                        ("ready", "Finish simulation", "pending"),
                    ]);
                    return RunOutcome::Completed;
                }
            }
        }
    }

    if cancel_flag.load(Ordering::SeqCst) {
        emit_chunk("\n[Operation cancelled by user]", false);
        return RunOutcome::Cancelled;
    }
    emit_plan(vec![
        ("study", "Read prompt", "done"),
        ("build", "Classify simulated action", "done"),
        ("check", "Simulation approval", "done"),
        ("ready", "Finish simulation", "active"),
    ]);

    emit_chunk(
        "Simulation finished. No workspace changes were made.",
        true,
    );

    emit_plan(vec![
        ("study", "Read prompt", "done"),
        ("build", "Classify simulated action", "done"),
        ("check", "Simulation approval", "done"),
        ("ready", "Finish simulation", "done"),
    ]);
    RunOutcome::Completed
}

fn request_cancellation(state: &AgentState, expected_run_id: Option<&str>) -> Result<(), String> {
    let mut slot = state.active_run.lock().unwrap();
    match slot.as_mut() {
        Some(run)
            if expected_run_id.is_none_or(|id| id == run.snapshot.run_id)
                && run.snapshot.status == "running" =>
        {
            run.snapshot.cancel_requested = true;
            run.cancel.store(true, Ordering::SeqCst);
            if !run.child_reaped {
                if let Some(child) = run.child.as_mut() {
                    stop_owned_agent_child(child).map_err(|error| {
                        format!("Cancellation was requested, but subprocess cleanup is incomplete: {error}")
                    })?;
                }
            }
            Ok(())
        }
        None if expected_run_id.is_none() => Ok(()),
        _ => Err("The requested agent run is no longer active".to_string()),
    }
}

#[tauri::command]
pub fn agent_cancel(state: tauri::State<AgentState>, run_id: Option<String>) -> Result<(), String> {
    request_cancellation(&state, run_id.as_deref())
}

impl AgentState {
    /// Called by the application shutdown hook. Child registration uses the
    /// same lock, so shutdown cannot miss a concurrently spawning CLI process.
    pub fn shutdown(&self) {
        let child = {
            let mut slot = self.active_run.lock().unwrap_or_else(|e| e.into_inner());
            slot.as_mut().and_then(|run| {
                run.snapshot.cancel_requested = true;
                run.cancel.store(true, Ordering::SeqCst);
                run.child.take().map(|child| (child, run.child_reaped))
            })
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        if let Some((mut child, false)) = child {
            if let Err(error) = stop_owned_agent_child(&mut child) {
                log::warn!("Agent shutdown cleanup was incomplete: {error}");
            }
            let mut reaped = false;
            while std::time::Instant::now() < deadline {
                match child.try_wait() {
                    Ok(None) => thread::sleep(std::time::Duration::from_millis(25)),
                    _ => {
                        reaped = true;
                        break;
                    }
                }
            }
            if !reaped {
                let _ = thread::Builder::new()
                    .name("agent-reaper".into())
                    .spawn(move || {
                        let _ = child.wait();
                    });
            }
        }
        // Allow the worker to observe cancellation, reap any Craft initializer,
        // and commit its final transcript. Do not indefinitely block app exit.
        while std::time::Instant::now() < deadline {
            if self
                .active_run
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none()
            {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(25));
        }
    }
}

/// Clears this run's slot on every exit, preserving a failed terminal write in
/// memory. If the worker panics or could not spawn, record a failed run too.
struct ActiveRunGuard {
    slot: Arc<Mutex<Option<ActiveRun>>>,
    unsaved: Arc<Mutex<HashMap<String, AgentRunSnapshot>>>,
    approvals: Arc<Mutex<PendingApprovals>>,
    app: AppHandle,
    run_id: String,
}

impl Drop for ActiveRunGuard {
    fn drop(&mut self) {
        let (fallback_event, child) = {
            let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            if !slot
                .as_ref()
                .is_some_and(|run| run.snapshot.run_id == self.run_id)
            {
                return;
            }
            let mut run = slot.take().unwrap();
            let fallback = run.snapshot.status == "running";
            if fallback {
                Arc::make_mut(&mut run.snapshot.content).push_str("\n[Agent run stopped unexpectedly]");
                run.snapshot.status = "failed".to_string();
                run.snapshot.pending_approval = None;
                run.snapshot.persistence_error =
                    save_snapshot(&self.app.state::<DbState>(), &mut run.snapshot).is_err();
            }
            if run.snapshot.persistence_error {
                self.unsaved
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(self.run_id.clone(), run.snapshot.clone());
            }
            let event = fallback.then(|| AgentMessageEvent {
                run_id: self.run_id.clone(),
                conversation_id: run.snapshot.conversation_id.clone(),
                chunk: String::new(),
                is_done: true,
            });
            (
                event,
                run.child.take().map(|child| (child, run.child_reaped)),
            )
        };
        self.approvals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, pending| pending.run_id != self.run_id);
        if let Some((child, reaped)) = child {
            let (_, warning) = cleanup_owned_agent_child(child, reaped, true);
            if let Some(warning) = warning {
                log::warn!("Agent worker cleanup was incomplete: {warning}");
            }
        }
        if let Some(event) = fallback_event {
            let _ = self.app.emit("agent:stream", event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_provider_is_not_dispatchable() {
        assert_eq!(supported_provider("OpenAI Codex"), Err(CODEX_UNAVAILABLE));
        assert!(supported_provider("unknown").is_err());
        assert!(supported_provider("Claude Code").is_ok());
        assert!(supported_provider("Rednow Assistant").is_ok());
    }

    #[test]
    fn claude_result_does_not_repeat_assistant_output() {
        let mut transcript = ClaudeTranscript::default();
        let mut output = String::new();
        transcript.accept(
            &serde_json::json!({"type": "assistant", "message": {
                "content": [{"type": "text", "text": "Hello"}]
            }}),
            |text| output.push_str(text),
        );
        assert_eq!(transcript.terminal, None, "assistant text is not a result");
        transcript.accept(
            &serde_json::json!({"type": "result", "subtype": "success", "is_error": false, "result": "Hello"}),
            |text| output.push_str(text),
        );
        assert_eq!(transcript.terminal, Some(RunOutcome::Completed));
        assert_eq!(output, "Hello");
    }

    #[test]
    fn claude_result_requires_protocol_success_and_can_supply_missing_text() {
        for bad in [
            serde_json::json!({"type": "result"}),
            serde_json::json!({"type": "result", "subtype": "success", "is_error": true, "result": "bad"}),
            serde_json::json!({"type": "result", "subtype": "error_max_turns", "is_error": false}),
        ] {
            let mut transcript = ClaudeTranscript::default();
            transcript.accept(&bad, |_| panic!("invalid result must not emit final text"));
            assert_eq!(transcript.terminal, Some(RunOutcome::Failed));
        }
        let mut transcript = ClaudeTranscript::default();
        let mut output = String::new();
        transcript.accept(
            &serde_json::json!({"type": "result", "subtype": "success", "is_error": false, "result": "Fallback"}),
            |text| output.push_str(text),
        );
        assert_eq!(output, "Fallback");
        assert_eq!(transcript.terminal, Some(RunOutcome::Completed));
    }

    fn run_fixture() -> (DbState, AgentState) {
        let db = crate::db::test_database();
        db.conn.lock().unwrap().execute(
            "INSERT INTO conversations VALUES ('conversation-a', '/workspace-a', 'Chat', 'Rednow Assistant', 1, 1)", [],
        ).unwrap();
        crate::db::start_agent_run(
            &db,
            "run-a",
            "conversation-a",
            "/workspace-a",
            "Rednow Assistant",
            "hello",
        )
        .unwrap();
        let state = AgentState::default();
        *state.active_run.lock().unwrap() = Some(ActiveRun {
            snapshot: AgentRunSnapshot {
                run_id: "run-a".into(),
                conversation_id: "conversation-a".into(),
                workspace: "/workspace-a".into(),
                provider: "Rednow Assistant".into(),
                agent_message_id: "run-agent-run-a".into(),
                content: Arc::default(),
                persisted_bytes: 0,
                status: "running".into(),
                cancel_requested: false,
                persistence_error: false,
                plan_steps: Vec::new(),
                pending_approval: None,
            },
            cancel: Arc::new(AtomicBool::new(false)),
            child: None,
            child_reaped: false,
        });
        (db, state)
    }

    fn fixture_cursor() -> AgentOutputCursor {
        AgentOutputCursor {
            conversation_id: Some("conversation-a".into()),
            ..AgentOutputCursor::default()
        }
    }

    fn saved_output(db: &DbState) -> (String, String) {
        let mut page = crate::db::get_message_page(db, "conversation-a", None).unwrap();
        let message = page.messages.pop().unwrap();
        (message.content, message.run_status.unwrap())
    }

    #[test]
    fn runtime_returns_only_new_utf8_bytes_for_the_viewed_run() {
        let (db, state) = run_fixture();
        record_chunk(&db, &state.active_run, "run-a", "One \u{2713}");
        let first = state.runtime_snapshot(&db, &fixture_cursor()).active.unwrap();
        assert_eq!(first.output_end, 7);
        let cursor = AgentOutputCursor {
            run_id: Some("run-a".into()),
            byte_offset: first.output_end,
            ..fixture_cursor()
        };
        record_chunk(&db, &state.active_run, "run-a", " two");
        let delta = state.runtime_snapshot(&db, &cursor).active.unwrap();
        assert_eq!((delta.output_start, delta.output_end, delta.content.as_str()), (7, 11, " two"));
        let partial_codepoint = AgentOutputCursor { byte_offset: 5, ..cursor };
        let reset = state.runtime_snapshot(&db, &partial_codepoint).active.unwrap();
        assert_eq!((reset.output_start, reset.content.as_str()), (0, "One \u{2713} two"));
        let other = state.runtime_snapshot(&db, &AgentOutputCursor::default()).active.unwrap();
        assert!(other.content.is_empty());
    }

    #[test]
    fn post_exit_drain_keeps_buffered_lines_when_processing_is_slower_than_idle_limit() {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<AgentOutputLine>(13);
        for index in 0..12 {
            sender.send(Ok(Some(index.to_string()))).unwrap();
        }
        sender.send(Ok(None)).unwrap();
        drop(sender);
        let mut lines = Vec::new();
        let result = drain_agent_output(
            &receiver,
            std::time::Duration::from_millis(10),
            std::time::Instant::now() + std::time::Duration::from_secs(5),
            None,
            &mut |line| {
                thread::sleep(std::time::Duration::from_millis(20));
                lines.push(line.to_string());
            },
        );
        assert_eq!(result, OutputDrain::Closed);
        assert_eq!(
            lines,
            (0..12).map(|index| index.to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn post_exit_stream_without_eof_is_reported_incomplete() {
        let (sender, receiver) = channel::<AgentOutputLine>();
        sender.send(Ok(Some("preserved".into()))).unwrap();
        let mut lines = Vec::new();
        let result = drain_agent_output(
            &receiver,
            std::time::Duration::from_millis(20),
            std::time::Instant::now() + std::time::Duration::from_secs(1),
            None,
            &mut |line| lines.push(line.to_string()),
        );
        assert_eq!(lines, ["preserved"]);
        assert_eq!(result, OutputDrain::Idle);
        drop(sender);
    }

    #[test]
    fn output_reader_disconnection_without_eof_is_not_success() {
        let (sender, receiver) = channel::<AgentOutputLine>();
        sender.send(Ok(Some("preserved".into()))).unwrap();
        drop(sender);
        let mut lines = Vec::new();
        let result = drain_agent_output(
            &receiver,
            std::time::Duration::from_millis(20),
            std::time::Instant::now() + std::time::Duration::from_secs(1),
            None,
            &mut |line| lines.push(line.to_string()),
        );
        assert_eq!(lines, ["preserved"]);
        assert!(matches!(result, OutputDrain::ReadError(_)));
    }

    #[test]
    fn chunks_and_terminal_failure_are_saved_without_frontend_listeners() {
        let (db, state) = run_fixture();
        record_chunk(&db, &state.active_run, "run-a", "partial ");
        record_chunk(&db, &state.active_run, "unrelated-run", "wrong");
        record_chunk(&db, &state.active_run, "run-a", "failure");
        finish_run(&db, &state.active_run, "run-a", RunOutcome::Failed);
        let snapshot = state.runtime_snapshot(&db, &fixture_cursor()).active.unwrap();
        assert_eq!(snapshot.content, "partial failure");
        assert_eq!(snapshot.snapshot.status, "failed");
        let (content, status) = saved_output(&db);
        assert_eq!(
            (content.as_str(), status.as_str()),
            ("partial failure", "failed")
        );
    }

    #[test]
    fn transient_write_failure_keeps_output_and_next_chunk_repairs_it() {
        let (db, state) = run_fixture();
        db.conn.lock().unwrap().execute_batch(
            "CREATE TRIGGER fail_output BEFORE INSERT ON agent_output_chunks BEGIN SELECT RAISE(ABORT, 'test write failure'); END;",
        ).unwrap();
        record_chunk(&db, &state.active_run, "run-a", "first");
        let snapshot = state.runtime_snapshot(&db, &fixture_cursor()).active.unwrap();
        assert_eq!(snapshot.content, "first");
        assert!(snapshot.snapshot.persistence_error);
        db.conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_output;")
            .unwrap();
        record_chunk(&db, &state.active_run, "run-a", " second");
        let snapshot = state.runtime_snapshot(&db, &fixture_cursor()).active.unwrap();
        assert_eq!(snapshot.content, "first second");
        assert!(!snapshot.snapshot.persistence_error);
        let (stored, _) = saved_output(&db);
        assert_eq!(stored, "first second");
    }

    #[test]
    fn unsaved_terminal_snapshot_remains_visible_and_retries() {
        let (db, state) = run_fixture();
        record_chunk(&db, &state.active_run, "run-a", "preserved");
        db.conn.lock().unwrap().execute_batch(
            "CREATE TRIGGER fail_output BEFORE UPDATE OF status ON agent_runs BEGIN SELECT RAISE(ABORT, 'test write failure'); END;",
        ).unwrap();
        finish_run(&db, &state.active_run, "run-a", RunOutcome::Cancelled);
        let run = state.active_run.lock().unwrap().take().unwrap();
        state
            .unsaved_runs
            .lock()
            .unwrap()
            .insert(run.snapshot.run_id.clone(), run.snapshot);
        let failed = state.runtime_snapshot(&db, &fixture_cursor());
        assert!(failed.active.is_none());
        assert_eq!(failed.unsaved[0].content, "preserved");
        assert!(failed.unsaved[0].snapshot.persistence_error);
        db.conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_output;")
            .unwrap();
        let recovered = state.runtime_snapshot(&db, &fixture_cursor());
        assert_eq!(recovered.unsaved[0].snapshot.status, "cancelled");
        assert!(!recovered.unsaved[0].snapshot.persistence_error);
        assert!(state.runtime_snapshot(&db, &fixture_cursor()).unsaved.is_empty());
        let stored: String = db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT status FROM agent_runs WHERE run_id = 'run-a'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, "cancelled");
    }

    #[test]
    fn cancellation_is_scoped_to_the_expected_run() {
        let (_, state) = run_fixture();
        assert!(request_cancellation(&state, Some("old-run")).is_err());
        assert!(
            !state
                .active_run
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .cancel
                .load(Ordering::SeqCst)
        );
        request_cancellation(&state, Some("run-a")).unwrap();
        let slot = state.active_run.lock().unwrap();
        let run = slot.as_ref().unwrap();
        assert!(run.cancel.load(Ordering::SeqCst));
        assert!(run.snapshot.cancel_requested);
    }

    #[test]
    fn cancellation_and_completion_are_ordered_by_the_run_lock() {
        let (db, state) = run_fixture();
        request_cancellation(&state, Some("run-a")).unwrap();
        assert_eq!(
            finish_run(&db, &state.active_run, "run-a", RunOutcome::Completed),
            "\n[Cancelled by user]"
        );
        let snapshot = state.runtime_snapshot(&db, &fixture_cursor()).active.unwrap();
        assert_eq!(snapshot.snapshot.status, "cancelled");
        assert!(snapshot.content.ends_with("[Cancelled by user]"));
        assert!(request_cancellation(&state, Some("run-a")).is_err());
    }

    #[test]
    fn cancellation_keeps_partial_output_and_persists_terminal_state() {
        let (db, state) = run_fixture();
        record_chunk(&db, &state.active_run, "run-a", "partial output");
        request_cancellation(&state, Some("run-a")).unwrap();
        record_chunk(&db, &state.active_run, "run-a", "\n[Cancelled by user]");
        finish_run(&db, &state.active_run, "run-a", RunOutcome::Cancelled);
        let (content, status) = saved_output(&db);
        assert_eq!(content, "partial output\n[Cancelled by user]");
        assert_eq!(status, "cancelled");
    }

    #[test]
    fn shutdown_waits_for_worker_to_persist_cancellation() {
        let (db, state) = run_fixture();
        let db = Arc::new(db);
        let state = Arc::new(state);
        record_chunk(&db, &state.active_run, "run-a", "partial");
        let cancel = state
            .active_run
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .cancel
            .clone();
        let worker_state = state.clone();
        let worker_db = db.clone();
        let worker = thread::spawn(move || {
            while !cancel.load(Ordering::SeqCst) {
                thread::sleep(std::time::Duration::from_millis(5));
            }
            record_chunk(
                &worker_db,
                &worker_state.active_run,
                "run-a",
                " [Cancelled]",
            );
            finish_run(
                &worker_db,
                &worker_state.active_run,
                "run-a",
                RunOutcome::Cancelled,
            );
            worker_state.active_run.lock().unwrap().take();
        });
        state.shutdown();
        assert!(state.active_run.lock().unwrap().is_none());
        worker.join().unwrap();
        let (content, status) = saved_output(&db);
        assert_eq!(
            (content.as_str(), status.as_str()),
            ("partial [Cancelled]", "cancelled")
        );
    }

    #[test]
    fn cancellation_unblocks_an_unanswered_approval() {
        let (_sender, receiver) = channel();
        let (_db, state) = run_fixture();
        let worker_cancel = state.active_run.lock().unwrap().as_ref().unwrap().cancel.clone();
        let (finished_tx, finished_rx) = channel();
        let worker = thread::spawn(move || {
            let cancelled = matches!(
                wait_for_approval(&receiver, &worker_cancel),
                ApprovalWait::Cancelled
            );
            finished_tx.send(cancelled).unwrap();
        });
        thread::sleep(std::time::Duration::from_millis(20));
        assert!(request_cancellation(&state, Some("stale-run")).is_err());
        request_cancellation(&state, Some("run-a")).unwrap();
        assert!(
            finished_rx
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
        );
        worker.join().unwrap();
    }

    #[test]
    fn pending_approval_is_visible_to_a_reconnecting_panel() {
        let (db, state) = run_fixture();
        let request = AgentApprovalRequest {
            run_id: "run-a".into(),
            request_id: "request-a".into(),
            workspace: "/workspace-a".into(),
            kind: "command".into(),
            tool_name: "command".into(),
            description: "Run command".into(),
            details: "Details".into(),
        };
        set_pending_approval(&state.active_run, "run-a", Some(request));
        let snapshot = state.runtime_snapshot(&db, &fixture_cursor()).active.unwrap();
        assert_eq!(snapshot.snapshot.pending_approval.unwrap().request_id, "request-a");
        set_pending_approval(&state.active_run, "other-run", None);
        assert!(
            state
                .runtime_snapshot(&db, &fixture_cursor())
                .active
                .unwrap()
                .snapshot.pending_approval
                .is_some()
        );
        set_pending_approval(&state.active_run, "run-a", None);
        assert!(
            state
                .runtime_snapshot(&db, &fixture_cursor())
                .active
                .unwrap()
                .snapshot.pending_approval
                .is_none()
        );
    }

    #[test]
    fn active_or_unsaved_conversations_cannot_be_deleted() {
        let (_, state) = run_fixture();
        assert!(
            state
                .with_deletable_conversation("conversation-a", || Ok(()))
                .is_err()
        );
        let run = state.active_run.lock().unwrap().take().unwrap();
        state
            .unsaved_runs
            .lock()
            .unwrap()
            .insert(run.snapshot.run_id.clone(), run.snapshot);
        assert!(
            state
                .with_deletable_conversation("conversation-a", || Ok(()))
                .is_err()
        );
        assert!(
            state
                .with_deletable_conversation("conversation-b", || Ok(()))
                .is_ok()
        );
    }

    #[test]
    fn remembered_approval_scope_comes_from_pending_request() {
        let (sender, receiver) = channel();
        let mut approvals = HashMap::new();
        approvals.insert(
            "request-1".to_string(),
            PendingApproval {
                sender,
                run_id: "run-1".to_string(),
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

    fn approval_fixture() -> (Arc<DbState>, Arc<AgentState>, Receiver<ApprovalDelivery>) {
        let (db, state) = run_fixture();
        let request = AgentApprovalRequest {
            run_id: "run-a".into(),
            request_id: "request-a".into(),
            workspace: "/workspace-a".into(),
            kind: "delete".into(),
            tool_name: "delete".into(),
            description: "Delete".into(),
            details: "".into(),
        };
        set_pending_approval(&state.active_run, "run-a", Some(request));
        let (sender, receiver) = channel();
        state.pending_approvals.lock().unwrap().insert(
            "request-a".into(),
            PendingApproval {
                sender,
                run_id: "run-a".into(),
                workspace: "/workspace-a".into(),
                kind: "delete".into(),
            },
        );
        (Arc::new(db), Arc::new(state), receiver)
    }

    fn spawn_approval_response(state: Arc<AgentState>) -> thread::JoinHandle<Result<(), String>> {
        thread::spawn(move || {
            deliver_approval(
                &state,
                "request-a",
                ApprovalDecision {
                    allowed: true,
                    remember: true,
                },
            )
            .map(|_| ())
        })
    }

    #[test]
    fn remembered_decision_uses_stored_workspace_and_kind() {
        let (db, state, receiver) = approval_fixture();
        let response = spawn_approval_response(state.clone());
        let delivery = receiver
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        assert!(
            accept_approval_delivery(
                &db,
                &state.active_run,
                "run-a",
                "request-a",
                "/workspace-a",
                "delete",
                delivery
            )
            .unwrap()
            .allowed
        );
        assert!(response.join().unwrap().is_ok());
        assert_eq!(
            crate::db::db_get_approval_policy_inner(&db, "/workspace-a".into(), "delete".into())
                .unwrap()
                .as_deref(),
            Some("allow")
        );
        assert_eq!(
            crate::db::db_get_approval_policy_inner(
                &db,
                "/client-supplied/workspace".into(),
                "system".into()
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn closed_approval_receiver_does_not_write_or_replace_a_policy() {
        let (db, state, receiver) = approval_fixture();
        crate::db::db_set_approval_policy_inner(
            &db,
            "/workspace-a".into(),
            "delete".into(),
            "refuse".into(),
        )
        .unwrap();
        drop(receiver);
        assert!(
            deliver_approval(
                &state,
                "request-a",
                ApprovalDecision {
                    allowed: true,
                    remember: true
                }
            )
            .is_err()
        );
        assert_eq!(
            crate::db::db_get_approval_policy_inner(&db, "/workspace-a".into(), "delete".into())
                .unwrap()
                .as_deref(),
            Some("refuse")
        );
    }

    #[test]
    fn cancellation_before_worker_acceptance_cannot_install_always_policy() {
        let (db, state, receiver) = approval_fixture();
        crate::db::db_set_approval_policy_inner(
            &db,
            "/workspace-a".into(),
            "delete".into(),
            "refuse".into(),
        )
        .unwrap();
        let response = spawn_approval_response(state.clone());
        let delivery = receiver
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        request_cancellation(&state, Some("run-a")).unwrap();
        assert!(
            accept_approval_delivery(
                &db,
                &state.active_run,
                "run-a",
                "request-a",
                "/workspace-a",
                "delete",
                delivery
            )
            .is_none()
        );
        assert!(response.join().unwrap().is_err());
        assert_eq!(
            crate::db::db_get_approval_policy_inner(&db, "/workspace-a".into(), "delete".into())
                .unwrap()
                .as_deref(),
            Some("refuse")
        );
    }

    #[test]
    fn failed_policy_write_still_delivers_one_time_decision() {
        let (db, state, receiver) = approval_fixture();
        db.conn.lock().unwrap().execute_batch(
            "CREATE TRIGGER fail_approval BEFORE INSERT ON approval_policies BEGIN SELECT RAISE(ABORT, 'test failure'); END;",
        ).unwrap();
        let response = spawn_approval_response(state.clone());
        let delivery = receiver
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        assert!(
            accept_approval_delivery(
                &db,
                &state.active_run,
                "run-a",
                "request-a",
                "/workspace-a",
                "delete",
                delivery
            )
            .unwrap()
            .allowed
        );
        assert!(
            response
                .join()
                .unwrap()
                .unwrap_err()
                .contains("Approval was applied")
        );
        assert_eq!(
            crate::db::db_get_approval_policy_inner(&db, "/workspace-a".into(), "delete".into())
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
