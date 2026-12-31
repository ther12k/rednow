use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DevServerConfig {
    pub label: String,
    pub command: String,
    pub framework: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DevServerLogEvent {
    pub id: String,
    pub workspace_path: String,
    pub generation: u64,
    pub line: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DevServerStatusEvent {
    pub id: String,
    pub workspace_path: String,
    pub generation: u64,
    pub phase: ServerPhase,
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServerPhase {
    Starting,
    Ready,
    Unverified,
    Stopped,
}

#[derive(Debug, Serialize, Clone)]
pub struct DevServerInfo {
    pub id: String,
    pub command: String,
    pub phase: ServerPhase,
    pub url: Option<String>,
    pub generation: u64,
}

#[derive(Debug, Serialize, Clone)]
pub struct DevServerSnapshot {
    pub workspace_path: String,
    pub servers: Vec<DevServerInfo>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct ServerKey {
    workspace: PathBuf,
    id: String,
}

fn display_workspace(path: &Path) -> String {
    let path = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{unc}");
        }
        if let Some(local) = path.strip_prefix(r"\\?\") {
            return local.to_string();
        }
    }
    path.into_owned()
}

impl ServerKey {
    fn workspace_string(&self) -> String {
        display_workspace(&self.workspace)
    }
}

struct ActiveServer {
    child: Child,
    command: String,
    phase: ServerPhase,
    endpoint: Option<Arc<tauri::Url>>,
    started: Instant,
    generation: u64,
}

impl ActiveServer {
    fn info(&self, key: &ServerKey) -> DevServerInfo {
        DevServerInfo {
            id: key.id.clone(),
            command: self.command.clone(),
            phase: self.phase,
            url: self.endpoint.as_ref().filter(|_| self.phase == ServerPhase::Ready)
                .map(|url| url.as_str().to_string()),
            generation: self.generation,
        }
    }
}

struct ServerLogs {
    generation: u64,
    lines: VecDeque<String>,
    bytes: usize,
}

#[derive(Default)]
struct ServerRegistry {
    servers: HashMap<ServerKey, ActiveServer>,
    logs: HashMap<ServerKey, ServerLogs>,
    next_generation: u64,
    shutting_down: bool,
}

#[derive(Default)]
pub struct DevServerState {
    registry: Arc<Mutex<ServerRegistry>>,
}

#[derive(Clone)]
struct ServerEvents {
    log: Arc<dyn Fn(DevServerLogEvent) + Send + Sync>,
    status: Arc<dyn Fn(DevServerStatusEvent) + Send + Sync>,
}

impl ServerEvents {
    fn for_app(app: AppHandle) -> Self {
        let log_app = app.clone();
        Self {
            log: Arc::new(move |event| {
                let _ = log_app.emit("devserver:log", event);
            }),
            status: Arc::new(move |event| {
                let _ = app.emit("devserver:status", event);
            }),
        }
    }
}

const LOG_BUFFER_CAP: usize = 1000;
const LOG_BUFFER_BYTES: usize = 256 * 1024;
const MAX_LOG_LINE_BYTES: u64 = 4096;
const MAX_LOG_HISTORIES: usize = 100;
const MONITOR_INTERVAL: Duration = Duration::from_millis(100);
const READY_PROBE_INTERVAL: Duration = Duration::from_secs(1);
const STOP_TIMEOUT: Duration = Duration::from_secs(2);
const STARTUP_NOTICE: Duration = Duration::from_secs(30);

fn advertised_endpoint(line: &str) -> Option<tauri::Url> {
    // Frameworks such as Vite colorize their startup banner.
    let mut plain = String::new();
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.next_if_eq(&'[').is_some() {
            for code in chars.by_ref() {
                if ('@'..='~').contains(&code) {
                    break;
                }
            }
        } else {
            plain.push(ch);
        }
    }
    let lower = plain.to_ascii_lowercase();
    let tail = ["local:", "starting development server at", "listening on", "server running on"]
        .iter()
        .find_map(|marker| {
            let (_, tail) = lower.split_once(*marker)?;
            Some(&plain[plain.len() - tail.len()..])
        })?;
    let raw = tail.trim_start_matches(|ch: char| ch.is_whitespace() || matches!(ch, '[' | '('))
        .split_whitespace().next()?.trim_end_matches([']', ')', '.', ',']);
    let mut url = tauri::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    match url.host_str()? {
        "0.0.0.0" => url.set_host(Some("127.0.0.1")).ok()?,
        "[::]" => url.set_host(Some("[::1]")).ok()?,
        "localhost" | "127.0.0.1" | "[::1]" => {}
        _ => return None,
    }
    url.port_or_known_default().filter(|&port| port != 0)?;
    Some(url)
}

fn endpoint_listens(url: &tauri::Url) -> bool {
    let Some(port) = url.port_or_known_default() else { return false };
    let v4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
    let addresses: &[IpAddr] = match url.host_str() {
        Some("localhost") => &[v4, v6],
        Some("127.0.0.1") => &[v4],
        Some("[::1]") => &[v6],
        _ => return false,
    };
    addresses.iter().any(|&addr| {
        TcpStream::connect_timeout(&SocketAddr::new(addr, port), MONITOR_INTERVAL).is_ok()
    })
}

fn canonical_workspace(path: &str) -> Result<PathBuf, String> {
    if path.trim().is_empty() {
        return Err("Workspace path cannot be empty".to_string());
    }
    let path = fs::canonicalize(path).map_err(|e| format!("Invalid workspace path: {e}"))?;
    if !path.is_dir() {
        return Err("Workspace path is not a directory".to_string());
    }
    Ok(path)
}

fn server_key(path: &str, id: String) -> Result<ServerKey, String> {
    if id.trim().is_empty() {
        return Err("Server id cannot be empty".to_string());
    }
    Ok(ServerKey {
        workspace: canonical_workspace(path)?,
        id,
    })
}

// A running server remains owned even if its directory is later removed or
// renamed. Only an exact previously registered canonical spelling is accepted
// as a fallback; never guess which new workspace might own the process.
fn registered_workspace(state: &DevServerState, path: &str) -> Result<PathBuf, String> {
    match canonical_workspace(path) {
        Ok(workspace) => Ok(workspace),
        Err(error) => {
            let registry = state.registry.lock().unwrap();
            registry
                .servers
                .keys()
                .chain(registry.logs.keys())
                .find(|key| key.workspace_string() == path)
                .map(|key| key.workspace.clone())
                .ok_or(error)
        }
    }
}

fn registered_key(state: &DevServerState, path: &str, id: String) -> Result<ServerKey, String> {
    if id.trim().is_empty() {
        return Err("Server id cannot be empty".to_string());
    }
    Ok(ServerKey {
        workspace: registered_workspace(state, path)?,
        id,
    })
}

fn emit_status(events: &ServerEvents, key: &ServerKey, generation: u64, phase: ServerPhase) {
    (events.status)(DevServerStatusEvent {
        id: key.id.clone(),
        workspace_path: key.workspace_string(),
        generation,
        phase,
    });
}

// Call while holding the registry lock. A reader from a previous run must never
// write into a replacement run's history, even if its pipe closes late.
fn append_log(
    registry: &mut ServerRegistry,
    events: &ServerEvents,
    key: &ServerKey,
    generation: u64,
    line: String,
) {
    let Some(history) = registry.logs.get_mut(key) else {
        return;
    };
    if history.generation != generation {
        return;
    }
    history.bytes += line.len();
    history.lines.push_back(line.clone());
    while history.lines.len() > LOG_BUFFER_CAP || history.bytes > LOG_BUFFER_BYTES {
        if let Some(oldest) = history.lines.pop_front() {
            history.bytes -= oldest.len();
        }
    }
    (events.log)(DevServerLogEvent {
        id: key.id.clone(),
        workspace_path: key.workspace_string(),
        generation,
        line,
    });
}

fn trim_log_histories(registry: &mut ServerRegistry) {
    while registry.logs.len() > MAX_LOG_HISTORIES {
        let oldest = registry
            .logs
            .iter()
            .filter(|(key, _)| !registry.servers.contains_key(*key))
            .min_by_key(|(_, history)| history.generation)
            .map(|(key, _)| key.clone());
        let Some(key) = oldest else {
            break;
        };
        registry.logs.remove(&key);
    }
}

#[cfg(unix)]
unsafe extern "C" {
    #[link_name = "kill"]
    fn posix_kill(pid: i32, signal: i32) -> i32;
}

// The group leader is still an unreaped child when this is called, so its pid
// cannot have been recycled into an unrelated process group.
#[cfg(unix)]
fn terminate_group(child: &Child) -> Result<(), String> {
    let pid = i32::try_from(child.id()).map_err(|_| "Invalid process id".to_string())?;
    // SIGKILL is 9 on supported Unix platforms. Only processes that remain in
    // this group are covered; processes that detach can outlive the server.
    if unsafe { posix_kill(-pid, 9) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

#[cfg(windows)]
fn terminate_group(child: &Child) -> Result<(), String> {
    let status = Command::new("taskkill")
        .args(["/PID", &child.id().to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("taskkill exited with {status}"))
    }
}

#[cfg(not(any(unix, windows)))]
fn terminate_group(_child: &Child) -> Result<(), String> {
    Err("Process-tree termination is unsupported on this platform".to_string())
}

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn waitid(idtype: i32, id: u32, info: *mut std::ffi::c_void, options: i32) -> i32;
}

// Linux waitid with WNOWAIT lets us clean up a leader's process group before
// reaping it. The unreaped PID cannot be recycled into an unrelated group.
// Other platforms use try_wait and report that descendants may have survived.
#[cfg(target_os = "linux")]
fn poll_server(child: &mut Child) -> std::io::Result<Option<std::process::ExitStatus>> {
    // Linux siginfo_t is 128 bytes and no more than 16-byte aligned. Only the
    // first field (si_signo) is inspected; zero means no child has exited.
    #[repr(C, align(16))]
    struct SigInfo([u8; 128]);
    let mut info = SigInfo([0; 128]);
    const P_PID: i32 = 1;
    const WNOHANG: i32 = 1;
    const WEXITED: i32 = 4;
    const WNOWAIT: i32 = 0x0100_0000;
    let result = unsafe {
        waitid(
            P_PID,
            child.id(),
            (&mut info as *mut SigInfo).cast(),
            WNOHANG | WEXITED | WNOWAIT,
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if i32::from_ne_bytes(info.0[..4].try_into().unwrap()) == 0 {
        return Ok(None);
    }
    // ESRCH is expected if the group already has no surviving members.
    let _ = terminate_group(child);
    child.try_wait()
}

#[cfg(not(target_os = "linux"))]
fn poll_server(child: &mut Child) -> std::io::Result<Option<std::process::ExitStatus>> {
    child.try_wait()
}

// Returns an optional tree-cleanup warning only after the direct child has been
// reaped. On failure the caller retains ownership so the monitor can retry.
fn terminate_child(child: &mut Child) -> Result<Option<String>, String> {
    if poll_server(child)
        .map_err(|e| format!("Failed to check server: {e}"))?
        .is_some()
    {
        return Ok(None);
    }
    let group_error = terminate_group(child).err();
    if let Err(error) = child.kill()
        && child
            .try_wait()
            .map_err(|e| format!("Failed to check server: {e}"))?
            .is_none()
    {
        return Err(format!("Failed to stop server: {error}"));
    }
    let deadline = Instant::now() + STOP_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                return Ok(group_error.map(|e| {
                    format!(
                        "Server stopped, but its process group could not be fully terminated: {e}"
                    )
                }));
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                return Err(
                    "Server did not exit after termination; it is still being monitored"
                        .to_string(),
                );
            }
            Err(e) => return Err(format!("Failed to reap server: {e}")),
        }
    }
}

impl DevServerState {
    fn start(
        &self,
        key: ServerKey,
        command: String,
        events: ServerEvents,
    ) -> Result<(), String> {
        let parts: Vec<&str> = command.split_whitespace().collect();
        if parts.is_empty() {
            return Err("Command cannot be empty".to_string());
        }

        let (generation, stdout, stderr) = {
            let mut registry = self.registry.lock().unwrap();
            if registry.shutting_down {
                return Err("Application is shutting down".to_string());
            }
            if let Some(server) = registry.servers.get_mut(&key) {
                match poll_server(&mut server.child) {
                    Ok(Some(_)) => {
                        let old = registry.servers.remove(&key).unwrap();
                        append_log(&mut registry, &events, &key, old.generation,
                            "[rednow] Server process exited. Descendants that outlived it may still be running.".to_string());
                        emit_status(&events, &key, old.generation, ServerPhase::Stopped);
                    }
                    Ok(None) => {
                        return Err(format!(
                            "Server '{}' is already running in this workspace",
                            key.id
                        ));
                    }
                    Err(e) => return Err(format!("Failed to check existing server: {e}")),
                }
            }

            let mut cmd = Command::new(parts[0]);
            cmd.args(&parts[1..])
                .current_dir(&key.workspace)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                cmd.process_group(0);
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0000_0200); // CREATE_NEW_PROCESS_GROUP
            }
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("Failed to spawn dev server: {e}"))?;
            let stdout = child.stdout.take();
            let stderr = child.stderr.take();
            registry.next_generation = registry.next_generation.wrapping_add(1);
            let generation = registry.next_generation;
            registry.logs.insert(
                key.clone(),
                ServerLogs {
                    generation,
                    lines: VecDeque::new(),
                    bytes: 0,
                },
            );
            registry.servers.insert(
                key.clone(),
                ActiveServer {
                    child,
                    command,
                    phase: ServerPhase::Starting,
                    endpoint: None,
                    started: Instant::now(),
                    generation,
                },
            );
            trim_log_histories(&mut registry);
            emit_status(&events, &key, generation, ServerPhase::Starting);
            (generation, stdout, stderr)
        };

        let monitor_registry = self.registry.clone();
        let monitor_key = key.clone();
        let monitor_events = events.clone();
        let monitor = thread::Builder::new().name("devserver-monitor".to_string()).spawn(move || {
            let mut last_probe = Instant::now();
            loop {
                thread::sleep(MONITOR_INTERVAL);
                let mut registry = monitor_registry.lock().unwrap();
                let Some(server) = registry.servers.get_mut(&monitor_key) else { break; };
                if server.generation != generation { break; }
                match poll_server(&mut server.child) {
                    Ok(None) => {}
                    Ok(Some(status)) => {
                        registry.servers.remove(&monitor_key);
                        append_log(&mut registry, &monitor_events, &monitor_key, generation,
                            format!("[rednow] Server process exited ({status}). Descendants that outlived it may still be running."));
                        emit_status(&monitor_events, &monitor_key, generation, ServerPhase::Stopped);
                        trim_log_histories(&mut registry);
                        break;
                    }
                    Err(e) => {
                        log::warn!("Could not check dev-server process: {e}");
                        continue;
                    }
                }
                if server.phase == ServerPhase::Starting && server.started.elapsed() >= STARTUP_NOTICE {
                    server.phase = ServerPhase::Unverified;
                    append_log(&mut registry, &monitor_events, &monitor_key, generation,
                        "[rednow] No listening loopback URL verified yet. Check the logs or enter a URL manually.".to_string());
                    emit_status(&monitor_events, &monitor_key, generation, ServerPhase::Unverified);
                }
                let server = &registry.servers[&monitor_key];
                if server.phase == ServerPhase::Ready && last_probe.elapsed() < READY_PROBE_INTERVAL {
                    continue;
                }
                let Some(endpoint) = server.endpoint.clone() else { continue; };
                drop(registry);
                last_probe = Instant::now();
                let listening = endpoint_listens(&endpoint);
                let mut registry = monitor_registry.lock().unwrap();
                let Some(server) = registry.servers.get_mut(&monitor_key) else { break; };
                if server.generation != generation { break; }
                // A new announcement can arrive while the probe is in flight.
                if !server.endpoint.as_ref().is_some_and(|current| Arc::ptr_eq(current, &endpoint)) {
                    continue;
                }
                let phase = match (listening, server.phase) {
                    (true, _) => ServerPhase::Ready,
                    (false, ServerPhase::Ready) => ServerPhase::Unverified,
                    (false, phase) => phase,
                };
                if phase != server.phase {
                    server.phase = phase;
                    emit_status(&monitor_events, &monitor_key, generation, phase);
                }
            }
        });
        if let Err(e) = monitor {
            let _ = self.stop(&key, generation, &events);
            return Err(format!("Failed to monitor dev server: {e}"));
        }

        for (stream, prefix) in [
            (stdout.map(|s| Box::new(s) as Box<dyn Read + Send>), ""),
            (
                stderr.map(|s| Box::new(s) as Box<dyn Read + Send>),
                "[err] ",
            ),
        ] {
            if let Some(stream) = stream {
                let registry = self.registry.clone();
                let output_key = key.clone();
                let output_events = events.clone();
                if let Err(e) = thread::Builder::new()
                    .name("devserver-output".to_string())
                    .spawn(move || {
                        let mut reader = BufReader::new(stream);
                        let mut bytes = Vec::new();
                        loop {
                            bytes.clear();
                            match (&mut reader)
                                .take(MAX_LOG_LINE_BYTES)
                                .read_until(b'\n', &mut bytes)
                            {
                                Ok(0) | Err(_) => break,
                                Ok(_) => {
                                    if bytes.last() == Some(&b'\n') {
                                        bytes.pop();
                                        if bytes.last() == Some(&b'\r') {
                                            bytes.pop();
                                        }
                                    }
                                    let line = String::from_utf8_lossy(&bytes);
                                    let endpoint = advertised_endpoint(&line);
                                    let mut registry = registry.lock().unwrap();
                                    if let Some(server) = registry.servers.get_mut(&output_key)
                                        && server.generation == generation
                                        && let Some(endpoint) = endpoint
                                        && server.endpoint.as_deref() != Some(&endpoint)
                                    {
                                        server.endpoint = Some(Arc::new(endpoint));
                                        if server.phase == ServerPhase::Ready {
                                            server.phase = ServerPhase::Unverified;
                                            emit_status(&output_events, &output_key, generation, ServerPhase::Unverified);
                                        }
                                    }
                                    append_log(
                                        &mut registry,
                                        &output_events,
                                        &output_key,
                                        generation,
                                        format!("{prefix}{line}"),
                                    );
                                }
                            }
                        }
                    })
                {
                    let _ = self.stop(&key, generation, &events);
                    return Err(format!("Failed to read dev-server output: {e}"));
                }
            }
        }
        Ok(())
    }

    fn stop(&self, key: &ServerKey, generation: u64, events: &ServerEvents) -> Result<(), String> {
        let mut registry = self.registry.lock().unwrap();
        let Some(server) = registry.servers.get_mut(key) else {
            return Err(format!(
                "Server '{}' is not running in this workspace",
                key.id
            ));
        };
        if server.generation != generation {
            return Err(
                "Server has been replaced; refresh its status before stopping it".to_string(),
            );
        }
        let warning = terminate_child(&mut server.child)?;
        let server = registry.servers.remove(key).unwrap();
        append_log(
            &mut registry,
            events,
            key,
            server.generation,
            "[rednow] Server stopped.".to_string(),
        );
        emit_status(events, key, server.generation, ServerPhase::Stopped);
        trim_log_histories(&mut registry);
        match warning {
            Some(warning) => Err(warning),
            None => Ok(()),
        }
    }

    fn snapshot(&self, workspace: &Path) -> DevServerSnapshot {
        let registry = self.registry.lock().unwrap();
        let mut servers: Vec<_> = registry
            .servers
            .iter()
            .filter(|(key, _)| key.workspace == workspace)
            .map(|(key, server)| server.info(key))
            .collect();
        servers.sort_by(|a, b| a.id.cmp(&b.id));
        DevServerSnapshot {
            workspace_path: display_workspace(workspace),
            servers,
        }
    }

    /// Called during a graceful application exit, independently of panel lifetime.
    pub fn shutdown(&self) {
        let mut registry = self.registry.lock().unwrap();
        registry.shutting_down = true;
        for server in registry.servers.values_mut() {
            match terminate_child(&mut server.child) {
                Ok(Some(warning)) | Err(warning) => log::warn!("{warning}"),
                Ok(None) => {}
            }
        }
        registry.servers.clear();
    }
}

impl Drop for DevServerState {
    fn drop(&mut self) {
        self.shutdown();
    }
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
                        if name == "dev" || name == "start" || name == "serve" || name == "preview"
                        {
                            let cmd_str = cmd_val.as_str().unwrap_or("");
                            let framework = if cmd_str.contains("vite") {
                                "Vite"
                            } else if cmd_str.contains("next") {
                                "Next.js"
                            } else if cmd_str.contains("astro") {
                                "Astro"
                            } else if cmd_str.contains("nuxt") {
                                "Nuxt"
                            } else {
                                "Node.js"
                            };

                            configs.push(DevServerConfig {
                                label: format!("{} ({})", name, framework),
                                command: format!("{} {}", runner, name),
                                framework: framework.to_string(),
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
            framework: "Django".to_string(),
        });
    }

    // 3. Check Ruby on Rails
    if p.join("bin/rails").is_file() {
        configs.push(DevServerConfig {
            label: "Rails server".to_string(),
            command: "bin/rails server".to_string(),
            framework: "Rails".to_string(),
        });
    }

    // 4. Check PHP / Laravel
    if p.join("artisan").is_file() {
        configs.push(DevServerConfig {
            label: "Laravel serve".to_string(),
            command: "php artisan serve".to_string(),
            framework: "Laravel".to_string(),
        });
    }

    // 5. Check Go
    if p.join("go.mod").is_file() {
        configs.push(DevServerConfig {
            label: "Go run".to_string(),
            command: "go run .".to_string(),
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
) -> Result<(), String> {
    state.start(
        server_key(&workspace_path, id)?,
        command,
        ServerEvents::for_app(app),
    )
}

#[tauri::command]
pub fn stop_dev_server(
    app: AppHandle,
    state: tauri::State<DevServerState>,
    id: String,
    workspace_path: String,
    generation: u64,
) -> Result<(), String> {
    state.stop(
        &registered_key(&state, &workspace_path, id)?,
        generation,
        &ServerEvents::for_app(app),
    )
}

#[tauri::command]
pub fn get_dev_server_logs(
    state: tauri::State<DevServerState>,
    id: String,
    workspace_path: String,
) -> Result<Vec<String>, String> {
    let key = registered_key(&state, &workspace_path, id)?;
    let registry = state.registry.lock().unwrap();
    Ok(registry
        .logs
        .get(&key)
        .map(|history| history.lines.iter().cloned().collect())
        .unwrap_or_default())
}

#[tauri::command]
pub fn get_dev_server_snapshot(
    state: tauri::State<DevServerState>,
    workspace_path: String,
) -> Result<DevServerSnapshot, String> {
    Ok(state.snapshot(&registered_workspace(&state, &workspace_path)?))
}

#[tauri::command]
pub fn list_dev_server_snapshots(state: tauri::State<DevServerState>) -> Vec<DevServerSnapshot> {
    let registry = state.registry.lock().unwrap();
    let mut by_workspace: HashMap<PathBuf, Vec<DevServerInfo>> = HashMap::new();
    for (key, server) in &registry.servers {
        by_workspace
            .entry(key.workspace.clone())
            .or_default()
            .push(server.info(key));
    }
    let mut snapshots: Vec<_> = by_workspace
        .into_iter()
        .map(|(workspace, mut servers)| {
            servers.sort_by(|a, b| a.id.cmp(&b.id));
            DevServerSnapshot {
                workspace_path: display_workspace(&workspace),
                servers,
            }
        })
        .collect();
    snapshots.sort_by(|a, b| a.workspace_path.cmp(&b.workspace_path));
    snapshots
}

fn validate_external_url(url: &str) -> Result<tauri::Url, String> {
    let parsed = tauri::Url::parse(url).map_err(|_| "Invalid URL".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("Only HTTP(S) URLs with a host can be opened".to_string());
    }
    Ok(parsed)
}

#[tauri::command]
pub fn open_external_url(url: String) -> Result<(), String> {
    let url = validate_external_url(&url)?;
    #[cfg(target_os = "windows")]
    let cmd = "explorer.exe";
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let cmd = "xdg-open";

    let mut child = Command::new(cmd)
        .arg(url.as_str())
        .spawn()
        .map_err(|e| format!("Failed to open URL: {e}"))?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            loop {
                let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir()
                    .join(format!("rednow-server-test-{}-{id}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("Could not create disposable test directory: {e}"),
                }
            }
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn events() -> (ServerEvents, Arc<Mutex<Vec<DevServerStatusEvent>>>) {
        let statuses = Arc::new(Mutex::new(Vec::new()));
        let captured = statuses.clone();
        (
            ServerEvents {
                log: Arc::new(|_| {}),
                status: Arc::new(move |event| captured.lock().unwrap().push(event)),
            },
            statuses,
        )
    }

    #[cfg(unix)]
    fn wait_until(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(Instant::now() < deadline, "condition timed out");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn external_links_require_http_or_https_and_a_host() {
        assert!(validate_external_url("https://example.invalid/path?q=a&b=c").is_ok());
        assert!(validate_external_url("http://localhost:3000/").is_ok());
        assert!(validate_external_url("file:///etc/passwd").is_err());
        assert!(validate_external_url("javascript:alert(1)").is_err());
        assert!(validate_external_url("https://").is_err());
    }

    #[test]
    fn startup_banners_use_the_announced_loopback_endpoint() {
        let cases = [
            ("\x1b[32m  ➜  Local:   \x1b[0mhttp://localhost:1420/", "http://localhost:1420/"),
            ("- Local: https://localhost:5174/app", "https://localhost:5174/app"),
            ("Starting development server at http://0.0.0.0:8765/", "http://127.0.0.1:8765/"),
            ("INFO Server running on [http://127.0.0.1:8012].", "http://127.0.0.1:8012/"),
            ("Listening on http://[::]:9292", "http://[::1]:9292/"),
        ];
        for (line, expected) in cases {
            assert_eq!(advertised_endpoint(line).unwrap().as_str(), expected, "{line}");
        }
        for line in [
            "Network: http://127.0.0.1:1420",
            "Local: http://192.168.1.1:5173",
            "Local: http://user:password@localhost:5173",
            "Local: http://localhost:0",
            "Local: file:///tmp",
        ] {
            assert!(advertised_endpoint(line).is_none(), "{line}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn readiness_waits_for_the_announced_port_to_listen() {
        let dir = TestDir::new();
        let address = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap().local_addr().unwrap();
        let url = format!("http://{address}/");
        let script = dir.0.join("announce.sh");
        fs::write(&script, format!("printf '%s\\n' 'Local: {url}'\nexec sleep 30\n")).unwrap();
        let key = server_key(dir.0.to_str().unwrap(), "dev".into()).unwrap();
        let state = DevServerState::default();
        let (events, statuses) = events();
        state.start(key.clone(), format!("sh {}", script.display()), events.clone()).unwrap();
        wait_until(|| state.registry.lock().unwrap().servers[&key].endpoint.is_some());
        let first = &state.snapshot(&key.workspace).servers[0];
        assert_eq!(first.phase, ServerPhase::Starting);
        assert!(first.url.is_none());
        let listener = std::net::TcpListener::bind(address).unwrap();
        wait_until(|| state.snapshot(&key.workspace).servers[0].phase == ServerPhase::Ready);
        assert_eq!(state.snapshot(&key.workspace).servers[0].url.as_deref(), Some(url.as_str()));
        state.stop(&key, first.generation, &events).unwrap();
        drop(listener);
        let phases: Vec<_> = statuses.lock().unwrap().iter().map(|status| status.phase).collect();
        assert_eq!(phases, vec![ServerPhase::Starting, ServerPhase::Ready, ServerPhase::Stopped]);
    }

    #[cfg(unix)]
    #[test]
    fn readiness_tracks_listener_restarts_during_the_same_launcher() {
        use std::net::TcpListener;

        let dir = TestDir::new();
        let first = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let first_url = format!("http://{}/", first.local_addr().unwrap());
        let next = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let next_address = next.local_addr().unwrap();
        let next_url = format!("http://{next_address}/");
        drop(next);

        fs::write(dir.0.join("announce.sh"), format!(
            "printf '%s\\n' 'Local: {first_url}'\n\
             while [ ! -f reannounce ]; do sleep 0.05; done\n\
             printf '%s\\n' 'Local: {next_url}'\n\
             while [ ! -f switch_back ]; do sleep 0.05; done\n\
             printf '%s\\n' 'Local: {first_url}'\n\
             exec sleep 30\n"
        )).unwrap();
        let key = server_key(dir.0.to_str().unwrap(), "dev".into()).unwrap();
        let state = DevServerState::default();
        let (events, statuses) = events();
        state.start(key.clone(), "sh announce.sh".into(), events.clone()).unwrap();
        let info = || state.snapshot(&key.workspace).servers.remove(0);
        wait_until(|| info().url.as_deref() == Some(first_url.as_str()));
        let generation = info().generation;

        drop(first);
        wait_until(|| info().phase == ServerPhase::Unverified);
        assert_eq!(info().url, None);

        fs::write(dir.0.join("reannounce"), "").unwrap();
        wait_until(|| {
            let registry = state.registry.lock().unwrap();
            registry.servers[&key].endpoint.as_ref().map(|url| url.as_str()) == Some(next_url.as_str())
        });
        assert_eq!(info().phase, ServerPhase::Unverified);
        assert_eq!(info().url, None);

        let _next = TcpListener::bind(next_address).unwrap();
        wait_until(|| info().url.as_deref() == Some(next_url.as_str()));

        // A changed announcement also withdraws the old URL while its port
        // still listens. Only the newly announced listener can restore Ready.
        fs::write(dir.0.join("switch_back"), "").unwrap();
        wait_until(|| info().phase == ServerPhase::Unverified);
        assert_eq!(info().url, None);
        state.stop(&key, generation, &events).unwrap();
        let statuses = statuses.lock().unwrap();
        assert!(statuses.iter().all(|status| status.generation == generation));
        assert_eq!(
            statuses.iter().map(|status| status.phase).collect::<Vec<_>>(),
            vec![
                ServerPhase::Starting,
                ServerPhase::Ready,
                ServerPhase::Unverified,
                ServerPhase::Ready,
                ServerPhase::Unverified,
                ServerPhase::Stopped,
            ],
        );
    }

    #[test]
    fn retained_log_history_is_bounded_by_bytes() {
        let key = ServerKey {
            workspace: PathBuf::from("workspace"),
            id: "dev".into(),
        };
        let mut registry = ServerRegistry::default();
        registry.logs.insert(
            key.clone(),
            ServerLogs {
                generation: 1,
                lines: VecDeque::new(),
                bytes: 0,
            },
        );
        let (events, _) = events();
        for _ in 0..200 {
            append_log(&mut registry, &events, &key, 1, "x".repeat(4096));
        }
        let history = &registry.logs[&key];
        assert!(history.bytes <= LOG_BUFFER_BYTES);
        assert_eq!(
            history.bytes,
            history.lines.iter().map(String::len).sum::<usize>()
        );
        assert!(history.lines.len() < 200);
    }

    #[cfg(unix)]
    #[test]
    fn same_label_is_isolated_by_canonical_workspace_and_generation() {
        use std::os::unix::fs::symlink;
        let parent = TestDir::new();
        let one = parent.0.join("one");
        let two = parent.0.join("two");
        let alias = parent.0.join("alias");
        fs::create_dir(&one).unwrap();
        fs::create_dir(&two).unwrap();
        symlink(&one, &alias).unwrap();
        let a = server_key(one.to_str().unwrap(), "dev".into()).unwrap();
        let alias_key = server_key(alias.to_str().unwrap(), "dev".into()).unwrap();
        let b = server_key(two.to_str().unwrap(), "dev".into()).unwrap();
        assert_eq!(a, alias_key);
        let state = DevServerState::default();
        let (events, _) = events();
        state
            .start(a.clone(), "sleep 30".into(), events.clone())
            .unwrap();
        assert!(
            state
                .start(alias_key, "sleep 30".into(), events.clone())
                .is_err()
        );
        state
            .start(b.clone(), "sleep 30".into(), events.clone())
            .unwrap();
        let generation_a = state.snapshot(&a.workspace).servers[0].generation;
        let generation_b = state.snapshot(&b.workspace).servers[0].generation;
        assert!(state.stop(&a, generation_b, &events).is_err());
        assert_eq!(state.snapshot(&a.workspace).servers.len(), 1);
        state.stop(&a, generation_a, &events).unwrap();
        assert_eq!(state.snapshot(&b.workspace).servers.len(), 1);
        state.stop(&b, generation_b, &events).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn renamed_workspace_remains_stoppable_by_its_registered_identity() {
        let parent = TestDir::new();
        let original = parent.0.join("original");
        let renamed = parent.0.join("renamed");
        fs::create_dir(&original).unwrap();
        let original_path = fs::canonicalize(&original)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let key = server_key(&original_path, "dev".into()).unwrap();
        let state = DevServerState::default();
        let (events, _) = events();
        state
            .start(key.clone(), "sleep 30".into(), events.clone())
            .unwrap();
        let generation = state.snapshot(&key.workspace).servers[0].generation;
        fs::rename(&original, &renamed).unwrap();

        let resolved = registered_workspace(&state, &original_path).unwrap();
        assert_eq!(resolved, key.workspace);
        assert_eq!(state.snapshot(&resolved).servers[0].generation, generation);
        assert!(server_key(&original_path, "dev".into()).is_err());
        let other = registered_key(&state, renamed.to_str().unwrap(), "dev".into()).unwrap();
        assert!(state.stop(&other, generation, &events).is_err());
        let owned = registered_key(&state, &original_path, "dev".into()).unwrap();
        state.stop(&owned, generation, &events).unwrap();
        assert!(state.registry.lock().unwrap().logs.contains_key(&owned));
        assert_eq!(
            registered_workspace(&state, &original_path).unwrap(),
            key.workspace
        );
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_starts_never_replace_the_owned_child() {
        use std::sync::Barrier;
        let dir = TestDir::new();
        let key = server_key(dir.0.to_str().unwrap(), "dev".into()).unwrap();
        let state = Arc::new(DevServerState::default());
        let (events, _) = events();
        let barrier = Arc::new(Barrier::new(8));
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let state = state.clone();
                let key = key.clone();
                let events = events.clone();
                let barrier = barrier.clone();
                thread::spawn(move || {
                    barrier.wait();
                    state.start(key, "sleep 30".into(), events).is_ok()
                })
            })
            .collect();
        assert_eq!(
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .filter(|success| *success)
                .count(),
            1
        );
        let snapshot = state.snapshot(&key.workspace);
        assert_eq!(snapshot.servers.len(), 1);
        state
            .stop(&key, snapshot.servers[0].generation, &events)
            .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn natural_exit_is_reaped_and_stale_output_cannot_pollute_a_restart() {
        let dir = TestDir::new();
        let script = dir.0.join("exit.sh");
        fs::write(&script, "printf 'first-run\\n'\nexit 7\n").unwrap();
        let key = server_key(dir.0.to_str().unwrap(), "dev".into()).unwrap();
        let state = DevServerState::default();
        let (events, statuses) = events();
        state
            .start(
                key.clone(),
                format!("sh {}", script.display()),
                events.clone(),
            )
            .unwrap();
        wait_until(|| state.snapshot(&key.workspace).servers.is_empty());
        let old_generation = statuses
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.phase == ServerPhase::Stopped)
            .unwrap()
            .generation;
        state
            .start(key.clone(), "sleep 30".into(), events.clone())
            .unwrap();
        let generation = state.snapshot(&key.workspace).servers[0].generation;
        assert_ne!(generation, old_generation);
        {
            let mut registry = state.registry.lock().unwrap();
            append_log(&mut registry, &events, &key, old_generation, "stale".into());
            assert!(!registry.logs[&key].lines.iter().any(|line| line == "stale"));
        }
        assert!(state.stop(&key, old_generation, &events).is_err());
        state.stop(&key, generation, &events).unwrap();
        assert!(
            statuses
                .lock()
                .unwrap()
                .iter()
                .any(|event| event.phase == ServerPhase::Stopped && event.generation == old_generation)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn natural_exit_cleans_surviving_members_of_the_server_group() {
        let dir = TestDir::new();
        let script = dir.0.join("leave-child.sh");
        fs::write(&script, "( sleep 1; printf orphan > marker ) &\nexit 0\n").unwrap();
        let key = server_key(dir.0.to_str().unwrap(), "dev".into()).unwrap();
        let state = DevServerState::default();
        let (events, _) = events();
        state
            .start(
                key.clone(),
                format!("sh {}", script.display()),
                events,
            )
            .unwrap();
        wait_until(|| state.snapshot(&key.workspace).servers.is_empty());
        thread::sleep(Duration::from_millis(1200));
        assert!(!dir.0.join("marker").exists());
    }
}
