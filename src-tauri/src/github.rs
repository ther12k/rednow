use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// GitHub CLI integration via `gh` (Rednow's pattern: supervise existing CLIs).
/// Read operations match Wonder's getGhStatus / getRepoPullRequests members;
/// repository publishing is separately confirmation- and history-checked.

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GhInfo {
    pub installed: bool,
    pub authed: bool,
    pub user: Option<String>,
}

/// Wonder parity: `wonderDesktop.getGhStatus`.
#[tauri::command]
pub fn gh_status() -> GhInfo {
    let installed = Command::new("gh")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if !installed {
        return GhInfo {
            installed: false,
            authed: false,
            user: None,
        };
    }

    // `gh api user -q .login` doubles as auth check + user lookup
    let user = Command::new("gh")
        .args(["api", "user", "-q", ".login"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());

    GhInfo {
        installed: true,
        authed: user.is_some(),
        user,
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GhRepo {
    pub name_with_owner: String,
    pub url: String,
}

/// The GitHub repo linked to this workspace, if any (`gh repo view`).
#[tauri::command]
pub fn gh_repo_view(repo_path: String) -> Result<Option<GhRepo>, String> {
    let output = Command::new("gh")
        .args(["repo", "view", "--json", "nameWithOwner,url"])
        .current_dir(&repo_path)
        .output()
        .map_err(|e| format!("Failed to run gh: {}", e))?;

    if !output.status.success() {
        // No github remote / not a repo — not an error for the caller
        return Ok(None);
    }

    let json: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("Unexpected gh output: {}", e))?;

    Ok(Some(GhRepo {
        name_with_owner: json
            .get("nameWithOwner")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        url: json
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
    }))
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GhPr {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub url: String,
}

/// Wonder parity: `wonderDesktop.getRepoPullRequests` — open PRs of the
/// repo linked to this workspace.
#[tauri::command]
pub fn gh_list_prs(repo_path: String, limit: Option<u32>) -> Result<Vec<GhPr>, String> {
    let n = limit.unwrap_or(15).to_string();
    let output = Command::new("gh")
        .args([
            "pr",
            "list",
            "--json",
            "number,title,state,url",
            "--limit",
            &n,
        ])
        .current_dir(&repo_path)
        .output()
        .map_err(|e| format!("Failed to run gh: {}", e))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).to_string();
        return Err(err);
    }

    let json: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("Unexpected gh output: {}", e))?;

    Ok(json
        .into_iter()
        .map(|p| GhPr {
            number: p.get("number").and_then(|v| v.as_u64()).unwrap_or(0),
            title: p
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            state: p
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            url: p
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
        })
        .collect())
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GhPublishResult {
    pub repo: GhRepo,
    pub branch: String,
}

/// Creates a GitHub repository and pushes exactly the confirmed commit. The UI
/// must pass the branch and full commit OID it showed during confirmation; the
/// push is pinned to `<oid>:refs/heads/<branch>`, never to the live branch tip.
#[tauri::command]
pub fn gh_publish_repo(
    repo_path: String,
    name: String,
    visibility: String,
    description: String,
    expected_branch: String,
    expected_oid: String,
) -> Result<GhPublishResult, String> {
    let name = name.trim().to_string();
    if name.is_empty()
        || name.len() > 100
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(
            "Repository name may only contain letters, digits, '-', '_' and '.' (max 100)"
                .to_string(),
        );
    }
    if !matches!(visibility.as_str(), "public" | "private") {
        return Err("Visibility must be 'public' or 'private'".to_string());
    }
    if expected_branch.is_empty()
        || expected_branch.len() > 1024
        || expected_branch.contains('\0')
        || !is_valid_oid(&expected_oid)
    {
        return Err("Publish confirmation is stale; refresh and confirm again".to_string());
    }
    if contains_credential_signal(description.as_bytes()) {
        return Err(
            "Repository description resembles a credential; publishing was blocked".to_string(),
        );
    }

    let confirmed = capture_publish_snapshot(Path::new(&repo_path))?;
    ensure_matches_confirmation(&confirmed, &expected_branch, &expected_oid)?;
    scan_history_for_sensitive_content(&confirmed.root, &confirmed.oid)?;

    let desc = description.trim().to_string();
    let mut args = vec![
        "repo".to_string(),
        "create".to_string(),
        name,
        format!("--{}", visibility),
        "--source".to_string(),
        confirmed.root.to_string_lossy().to_string(),
        "--remote".to_string(),
        "origin".to_string(),
    ];
    if !desc.is_empty() {
        args.push("--description".to_string());
        args.push(desc);
    }
    let str_args: Vec<&str> = args.iter().map(|s| s.as_str()).collect();

    // Re-check the selected root, symbolic branch, OID, origin, and all
    // reachable Git objects just before handing control to gh.
    let current = capture_publish_snapshot(&confirmed.root)?;
    if current.root != confirmed.root {
        return Err("Workspace root changed after confirmation; confirm again".to_string());
    }
    ensure_matches_confirmation(&current, &expected_branch, &expected_oid)?;
    scan_history_for_sensitive_content(&current.root, &current.oid)?;

    // Create the remote without pushing: `--push` would send whatever the live
    // branch tip is at that moment, not the commit the user confirmed.
    let output = Command::new("gh")
        .args(&str_args)
        .current_dir(&current.root)
        .output()
        .map_err(|_| "Failed to run GitHub CLI".to_string())?;

    if !output.status.success() {
        // gh stderr is not trusted to be secret-free; never return it to the UI.
        return Err("GitHub publish failed; command output was withheld".to_string());
    }

    // Push exactly the scanned commit to the confirmed branch. The OID is a
    // fixed object name, so a branch move after confirmation cannot change
    // what leaves the machine.
    let push_refspec = format!("{}:refs/heads/{}", current.oid, current.branch);
    let push = Command::new("git")
        .args(["push", "--set-upstream", "origin", &push_refspec])
        .current_dir(&current.root)
        .output()
        .map_err(|_| "Repository created, but the push could not be started".to_string())?;
    if !push.status.success() {
        return Err(
            "Repository created, but pushing the confirmed commit failed; the remote branch was not updated"
                .to_string(),
        );
    }

    let repo = gh_repo_view(current.root.to_string_lossy().to_string())?
        .ok_or_else(|| "Repository created but could not be read back".to_string())?;

    Ok(GhPublishResult {
        repo,
        branch: current.branch,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PublishSnapshot {
    root: PathBuf,
    branch: String,
    oid: String,
}

fn capture_publish_snapshot(repo_path: &Path) -> Result<PublishSnapshot, String> {
    let requested_root = repo_path
        .canonicalize()
        .map_err(|_| "Workspace path cannot be resolved".to_string())?;
    let root_output = run_git(&requested_root, &["rev-parse", "--show-toplevel"])?;
    if !root_output.status.success() {
        return Err("Not a git repository".to_string());
    }
    let root = decode_git_path(&root_output.stdout)?;
    let root = root
        .canonicalize()
        .map_err(|_| "Git repository root cannot be resolved".to_string())?;
    if requested_root != root {
        return Err("Publishing from a nested repository directory is not allowed".to_string());
    }

    let branch_output = run_git(&root, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    if !branch_output.status.success() {
        return Err("HEAD is detached — checkout a branch before publishing".to_string());
    }
    let branch = String::from_utf8_lossy(&branch_output.stdout)
        .trim()
        .to_string();
    if branch.is_empty() {
        return Err("HEAD is detached — checkout a branch before publishing".to_string());
    }

    let oid_output = run_git(&root, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    if !oid_output.status.success() {
        return Err("No commits yet — make a commit before publishing".to_string());
    }
    let oid = String::from_utf8_lossy(&oid_output.stdout)
        .trim()
        .to_string();
    if !is_valid_oid(&oid) {
        return Err("Could not verify the current commit".to_string());
    }

    let shallow = run_git(&root, &["rev-parse", "--is-shallow-repository"])?;
    if !shallow.status.success() || String::from_utf8_lossy(&shallow.stdout).trim() == "true" {
        return Err(
            "Shallow repository history cannot be fully inspected; publishing was blocked"
                .to_string(),
        );
    }

    let graft_path = run_git(&root, &["rev-parse", "--git-path", "info/grafts"])?;
    if !graft_path.status.success() {
        return Err("Unable to inspect Git history; publishing was blocked".to_string());
    }
    let graft_path = decode_git_path(&graft_path.stdout)?;
    let graft_path = if graft_path.is_absolute() {
        graft_path
    } else {
        root.join(graft_path)
    };
    match std::fs::read(graft_path) {
        Ok(contents) if !contents.is_empty() => {
            return Err(
                "Custom Git grafts prevent complete history inspection; publishing was blocked"
                    .to_string(),
            );
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("Unable to inspect Git history; publishing was blocked".to_string()),
    }

    // Preserve the origin guard regardless of whether the remote URL is valid.
    let origin = run_git(&root, &["remote", "get-url", "origin"])?;
    if origin.status.success() {
        return Err("A remote 'origin' already exists — refusing to publish over it".to_string());
    }

    Ok(PublishSnapshot { root, branch, oid })
}

fn ensure_matches_confirmation(
    snapshot: &PublishSnapshot,
    expected_branch: &str,
    expected_oid: &str,
) -> Result<(), String> {
    if snapshot.branch != expected_branch || snapshot.oid != expected_oid {
        return Err(
            "Repository branch or commit changed after confirmation; confirm again".to_string(),
        );
    }
    Ok(())
}

/// Decode a Git path listing without lossy trimming. `git rev-parse` output is
/// terminated by a single newline; path bytes are otherwise preserved, so a
/// directory whose name ends in a space keeps that space.
#[cfg(unix)]
fn decode_git_path(output: &[u8]) -> Result<PathBuf, String> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = output.strip_suffix(b"\n").unwrap_or(output);
    if bytes.is_empty() {
        return Err("Git returned an empty repository path".to_string());
    }
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
fn decode_git_path(output: &[u8]) -> Result<PathBuf, String> {
    let text = std::str::from_utf8(output)
        .map_err(|_| "Git repository path is not valid UTF-8".to_string())?;
    let text = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    if text.is_empty() {
        return Err("Git returned an empty repository path".to_string());
    }
    Ok(PathBuf::from(text))
}

fn is_valid_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn run_git(repo: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    Command::new("git")
        .args(args)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .current_dir(repo)
        .output()
        .map_err(|_| "Unable to verify the local repository".to_string())
}

const MAX_HISTORY_OBJECTS: usize = 100_000;
const MAX_HISTORY_SCAN_BYTES: u64 = 128 * 1024 * 1024;

/// Enumerate reachable objects, enforcing the count cap while streaming. A
/// whole-output `rev-list` would allocate the full walk just to reject it.
fn list_history_objects(repo: &Path, oid: &str) -> Result<Vec<String>, String> {
    use std::io::{BufRead, BufReader};

    let mut child = Command::new("git")
        .args(["rev-list", "--objects", "--no-object-names", oid])
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .current_dir(repo)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Unable to inspect Git history; publishing was blocked".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Unable to inspect Git history; publishing was blocked".to_string())?;

    let mut object_ids = Vec::new();
    let mut seen = HashSet::new();
    let mut over_limit = false;
    let mut read_error = false;
    let mut reader = BufReader::with_capacity(32 * 1024, stdout);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => {
                read_error = true;
                break;
            }
        }
        let object_id = line.trim();
        if object_id.is_empty() {
            continue;
        }
        if !is_valid_oid(object_id) {
            read_error = true;
            break;
        }
        if seen.insert(object_id.to_string()) {
            object_ids.push(object_id.to_string());
        }
        if object_ids.len() > MAX_HISTORY_OBJECTS {
            over_limit = true;
            break;
        }
    }
    drop(reader);

    if over_limit {
        let _ = child.kill();
        let _ = child.wait();
        return Err(
            "Git history exceeds the safe inspection limit; publishing was blocked".to_string(),
        );
    }
    let status = child
        .wait()
        .map_err(|_| "Unable to inspect Git history; publishing was blocked".to_string())?;
    if read_error || !status.success() {
        return Err("Unable to inspect Git history; publishing was blocked".to_string());
    }
    Ok(object_ids)
}

fn scan_history_for_sensitive_content(repo: &Path, oid: &str) -> Result<(), String> {
    let object_ids = list_history_objects(repo, oid)?;
    let object_input = object_ids.join("\n") + "\n";
    let types_output = run_git_with_input(
        repo,
        &[
            "cat-file",
            "--batch-check=%(objectname) %(objecttype) %(objectsize)",
        ],
        object_input.as_bytes(),
    )?;
    if !types_output.status.success() {
        return Err("Unable to inspect Git objects; publishing was blocked".to_string());
    }

    let mut inspect_ids = Vec::new();
    let mut total_size = 0_u64;
    for (expected_id, line) in object_ids
        .iter()
        .zip(types_output.stdout.split(|byte| *byte == b'\n'))
    {
        if line.is_empty() {
            continue;
        }
        let line = std::str::from_utf8(line)
            .map_err(|_| "Unable to inspect Git objects; publishing was blocked".to_string())?;
        let mut fields = line.split_whitespace();
        let object_id = fields.next().unwrap_or_default();
        let object_type = fields.next().unwrap_or_default();
        let size = fields
            .next()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| "Unable to inspect Git objects; publishing was blocked".to_string())?;
        if object_id != expected_id || !matches!(object_type, "blob" | "tree" | "commit" | "tag") {
            return Err("Unable to inspect Git objects; publishing was blocked".to_string());
        }
        total_size = total_size.checked_add(size).ok_or_else(|| {
            "Git history exceeds the safe inspection limit; publishing was blocked".to_string()
        })?;
        if total_size > MAX_HISTORY_SCAN_BYTES {
            return Err(
                "Git history exceeds the safe inspection limit; publishing was blocked".to_string(),
            );
        }
        inspect_ids.push((object_id.to_string(), object_type.to_string(), size));
    }
    if inspect_ids.len() != object_ids.len() {
        return Err("Unable to inspect Git objects; publishing was blocked".to_string());
    }

    let contents = run_git_with_input(repo, &["cat-file", "--batch"], object_input.as_bytes())?;
    if !contents.status.success() {
        return Err("Unable to inspect Git object contents; publishing was blocked".to_string());
    }
    inspect_git_object_contents(&contents.stdout, &inspect_ids, oid.len() / 2)
}

fn run_git_with_input(
    repo: &Path,
    args: &[&str],
    input: &[u8],
) -> Result<std::process::Output, String> {
    let mut child = Command::new("git")
        .args(args)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .current_dir(repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Unable to inspect Git history; publishing was blocked".to_string())?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Unable to inspect Git history; publishing was blocked".to_string())?;
    let input = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let output = child
        .wait_with_output()
        .map_err(|_| "Unable to inspect Git history; publishing was blocked".to_string())?;
    writer
        .join()
        .map_err(|_| "Unable to inspect Git history; publishing was blocked".to_string())?
        .map_err(|_| "Unable to inspect Git history; publishing was blocked".to_string())?;
    Ok(output)
}

fn inspect_git_object_contents(
    output: &[u8],
    objects: &[(String, String, u64)],
    oid_bytes: usize,
) -> Result<(), String> {
    let mut cursor = 0;
    for (expected_id, expected_type, expected_size) in objects {
        let header_end = output[cursor..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|offset| cursor + offset)
            .ok_or_else(|| {
                "Unable to inspect Git object contents; publishing was blocked".to_string()
            })?;
        let header = std::str::from_utf8(&output[cursor..header_end]).map_err(|_| {
            "Unable to inspect Git object contents; publishing was blocked".to_string()
        })?;
        let mut fields = header.split_whitespace();
        if fields.next() != Some(expected_id) || fields.next() != Some(expected_type) {
            return Err(
                "Unable to inspect Git object contents; publishing was blocked".to_string(),
            );
        }
        let size = fields
            .next()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| {
                "Unable to inspect Git object contents; publishing was blocked".to_string()
            })?;
        if size != *expected_size {
            return Err(
                "Unable to inspect Git object contents; publishing was blocked".to_string(),
            );
        }
        let data_start = header_end + 1;
        let data_end = data_start
            .checked_add(size as usize)
            .filter(|end| *end < output.len())
            .ok_or_else(|| {
                "Unable to inspect Git object contents; publishing was blocked".to_string()
            })?;
        let data = &output[data_start..data_end];

        match expected_type.as_str() {
            "blob" => {
                if is_git_lfs_pointer(data) {
                    return Err(
                        "Git LFS content cannot be inspected; publishing was blocked".to_string(),
                    );
                }
                if contains_credential_signal(data) {
                    return Err(
                        "Credential-like content was found in Git history; publishing was blocked"
                            .to_string(),
                    );
                }
            }
            "commit" | "tag" => {
                if contains_credential_signal(data) {
                    return Err(
                        "Credential-like content was found in Git history; publishing was blocked"
                            .to_string(),
                    );
                }
            }
            "tree" => {
                if tree_has_sensitive_path_or_submodule(data, oid_bytes)? {
                    return Err("Sensitive files or submodules were found in Git history; publishing was blocked".to_string());
                }
            }
            _ => return Err("Unable to inspect Git objects; publishing was blocked".to_string()),
        }

        cursor = data_end + 1;
        if output.get(data_end) != Some(&b'\n') {
            return Err(
                "Unable to inspect Git object contents; publishing was blocked".to_string(),
            );
        }
    }
    if cursor != output.len() {
        return Err("Unable to inspect Git object contents; publishing was blocked".to_string());
    }
    Ok(())
}

fn tree_has_sensitive_path_or_submodule(tree: &[u8], oid_bytes: usize) -> Result<bool, String> {
    let mut cursor = 0;
    while cursor < tree.len() {
        let mode_end = tree[cursor..]
            .iter()
            .position(|byte| *byte == b' ')
            .map(|offset| cursor + offset)
            .ok_or_else(|| "Unable to inspect Git tree; publishing was blocked".to_string())?;
        let mode = &tree[cursor..mode_end];
        let name_start = mode_end + 1;
        let name_end = tree[name_start..]
            .iter()
            .position(|byte| *byte == 0)
            .map(|offset| name_start + offset)
            .ok_or_else(|| "Unable to inspect Git tree; publishing was blocked".to_string())?;
        let name = &tree[name_start..name_end];
        let oid_start = name_end + 1;
        let oid_end = oid_start
            .checked_add(oid_bytes)
            .filter(|end| *end <= tree.len())
            .ok_or_else(|| "Unable to inspect Git tree; publishing was blocked".to_string())?;
        if mode == b"160000" || is_sensitive_path(name) {
            return Ok(true);
        }
        cursor = oid_end;
    }
    Ok(false)
}

fn is_sensitive_path(path: &[u8]) -> bool {
    let path = String::from_utf8_lossy(path).to_ascii_lowercase();
    let normalized = path.replace('\\', "/");
    normalized.split('/').any(|part| {
        part == ".env"
            || (part.starts_with(".env.")
                && ![".env.example", ".env.sample", ".env.template", ".env.dist"].contains(&part))
            || matches!(
                part,
                ".npmrc"
                    | ".pypirc"
                    | ".netrc"
                    | ".git-credentials"
                    | "credentials"
                    | "credentials.json"
                    | "service-account.json"
                    | "secrets"
                    | "secrets.json"
                    | "secrets.yaml"
                    | "secrets.yml"
                    | "kubeconfig"
                    | "id_rsa"
                    | "id_dsa"
                    | "id_ecdsa"
                    | "id_ed25519"
                    | "application_default_credentials.json"
                    | ".aws"
                    | ".docker"
                    | ".ssh"
            )
            || part.starts_with("credentials.")
            || part.starts_with("secrets.")
            || [".pem", ".key", ".p12", ".pfx", ".jks", ".keystore"]
                .iter()
                .any(|suffix| part.ends_with(suffix))
    })
}

fn is_git_lfs_pointer(data: &[u8]) -> bool {
    data.starts_with(b"version https://git-lfs.github.com/spec/v1\n")
}

fn contains_credential_signal(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes).to_ascii_lowercase();
    let private_key_markers = [
        "-----begin private key-----",
        "-----begin rsa private key-----",
        "-----begin openssh private key-----",
        "-----begin ec private key-----",
    ];
    if private_key_markers
        .iter()
        .any(|marker| text.contains(marker))
    {
        return true;
    }
    if contains_url_credentials(&text) {
        return true;
    }
    let token_markers = [
        ("github_pat_", 20),
        ("ghp_", 20),
        ("gho_", 20),
        ("ghu_", 20),
        ("ghs_", 20),
        ("ghr_", 20),
        ("glpat-", 20),
        ("xoxb-", 16),
        ("xoxp-", 16),
        ("sk_live_", 20),
        ("rk_live_", 20),
        ("sk-ant-", 20),
        ("bearer ", 20),
        ("basic ", 16),
        ("npm_", 30),
        ("akia", 16),
        ("asia", 16),
        ("aiza", 30),
    ];
    if token_markers
        .iter()
        .any(|(marker, min_len)| has_long_token_after(&text, marker, *min_len))
    {
        return true;
    }

    [
        "api_key",
        "api-key",
        "apikey",
        "access_token",
        "access-token",
        "refresh_token",
        "client_secret",
        "client-secret",
        "private_key",
        "private-key",
        "password",
        "passwd",
        "secret",
        "token",
    ]
    .iter()
    .any(|marker| has_non_placeholder_assignment(&text, marker))
}

fn contains_url_credentials(text: &str) -> bool {
    let mut remainder = text;
    while let Some((_, after_scheme)) = remainder.split_once("://") {
        let authority = after_scheme
            .split(|character| matches!(character, '/' | '?' | '#' | '\\' | ' ' | '\n' | '\t'))
            .next()
            .unwrap_or_default();
        if let Some((userinfo, _)) = authority.rsplit_once('@') {
            if let Some((_, password)) = userinfo.split_once(':') {
                if password.len() >= 4 {
                    return true;
                }
            }
        }
        remainder = after_scheme;
    }
    false
}

fn has_long_token_after(text: &str, marker: &str, minimum_length: usize) -> bool {
    let mut start = 0;
    while let Some(found) = text[start..].find(marker) {
        let token_start = start + found + marker.len();
        let token_len = text[token_start..]
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            .count();
        if token_len >= minimum_length {
            return true;
        }
        start = token_start;
    }
    false
}

fn has_non_placeholder_assignment(text: &str, marker: &str) -> bool {
    let mut start = 0;
    while let Some(found) = text[start..].find(marker) {
        let marker_start = start + found;
        let marker_end = marker_start + marker.len();
        let before = text[..marker_start].chars().next_back();
        let after_marker = text[marker_end..].chars().next();
        if before.is_some_and(|c| c.is_ascii_alphanumeric())
            || after_marker.is_some_and(|c| c.is_ascii_alphanumeric())
        {
            start = marker_end;
            continue;
        }

        // The separator must belong to this field. Allow an identifier suffix
        // (`secret_key`) and an optional closing quote, but abort at anything
        // else: `type="password" name="login"` must not classify `login` as a
        // password. Iterate by char so multibyte text cannot panic.
        let mut cursor = marker_end;
        let mut suffix = text[cursor..].char_indices();
        while let Some((offset, character)) = suffix.next() {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                cursor = marker_end + offset + character.len_utf8();
            } else {
                break;
            }
        }
        let mut separator_offset = None;
        let mut rest = text[cursor..].char_indices().peekable();
        while let Some(&(offset, character)) = rest.peek() {
            match character {
                ' ' | '\t' => {
                    rest.next();
                }
                '"' | '\'' | '`' => {
                    // A quote right after the field closes the name; the value
                    // separator may follow, but only whitespace may intervene.
                    rest.next();
                }
                '=' | ':' => {
                    separator_offset = Some(cursor + offset + character.len_utf8());
                    break;
                }
                _ => break,
            }
        }
        let Some(separator_offset) = separator_offset else {
            start = marker_end;
            continue;
        };

        let value = &text[separator_offset..];
        let value = value.trim_start_matches(|c: char| c.is_whitespace());
        let (value, quoted) = match value.chars().next() {
            Some(quote @ ('\'' | '"' | '`')) => {
                let body = &value[quote.len_utf8()..];
                let end = body.find(quote).unwrap_or(body.len());
                (&body[..end], true)
            }
            _ => (
                value
                    .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '}' | ')'))
                    .next()
                    .unwrap_or_default(),
                false,
            ),
        };
        let normalized = value.trim_matches(|c: char| matches!(c, '<' | '>' | '[' | ']'));
        let minimum_length = if quoted { 4 } else { 16 };
        if normalized.len() >= minimum_length
            && !normalized.contains('.')
            && !normalized.starts_with('$')
            && ![
                "your_credential",
                "your-token",
                "your_token",
                "your_api_key",
                "changeme",
                "change_me",
                "placeholder",
                "example",
                "redacted",
                "dummy",
                "none",
                "null",
                "todo",
                "xxx",
                "true",
                "false",
            ]
            .iter()
            .any(|placeholder| normalized.starts_with(placeholder))
        {
            return true;
        }
        start = marker_end;
    }
    false
}

#[cfg(test)]
mod publish_tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestRepo(PathBuf);

    impl TestRepo {
        fn new() -> Self {
            let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("rednow-publish-test-{}-{id}", std::process::id()));
            fs::create_dir(&path).unwrap();
            git(&path, &["init", "-q"]).unwrap();
            git(&path, &["config", "user.name", "Rednow Test"]).unwrap();
            git(
                &path,
                &["config", "user.email", "rednow-test@example.invalid"],
            )
            .unwrap();
            Self(path)
        }

        fn commit(&self, file: &str, contents: &str) {
            let path = self.0.join(file);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, contents).unwrap();
            git(&self.0, &["add", "--all"]).unwrap();
            git(&self.0, &["commit", "-qm", "local test commit"]).unwrap();
        }
    }

    impl Drop for TestRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn git(repo: &Path, args: &[&str]) -> Result<(), String> {
        let output = Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .map_err(|_| "git unavailable".to_string())?;
        if output.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).to_string())
        }
    }

    #[test]
    fn detached_head_is_rejected_by_symbolic_ref_check() {
        let repo = TestRepo::new();
        repo.commit("README.md", "safe content\n");
        git(&repo.0, &["checkout", "--detach", "-q"]).unwrap();

        let error = capture_publish_snapshot(&repo.0).unwrap_err();
        assert!(error.contains("detached"));
    }

    #[test]
    fn nested_subdirectory_is_not_a_publish_root() {
        let repo = TestRepo::new();
        repo.commit("nested/README.md", "safe content\n");
        let nested = repo.0.join("nested");

        let error = capture_publish_snapshot(&nested).unwrap_err();
        assert!(error.contains("nested"));
    }

    #[test]
    fn changed_branch_or_oid_invalidates_confirmation() {
        let repo = TestRepo::new();
        repo.commit("README.md", "first\n");
        let initial = capture_publish_snapshot(&repo.0).unwrap();
        git(&repo.0, &["switch", "-qc", "other-branch"]).unwrap();
        let switched = capture_publish_snapshot(&repo.0).unwrap();
        assert!(ensure_matches_confirmation(&switched, &initial.branch, &initial.oid).is_err());

        git(&repo.0, &["switch", "-q", &initial.branch]).unwrap();
        repo.commit("README.md", "second\n");
        let advanced = capture_publish_snapshot(&repo.0).unwrap();
        assert_eq!(advanced.branch, initial.branch);
        assert!(ensure_matches_confirmation(&advanced, &initial.branch, &initial.oid).is_err());
    }

    #[test]
    fn history_scanner_rejects_sensitive_paths_and_credential_values_without_echoing_them() {
        let repo = TestRepo::new();
        repo.commit(
            ".env.production",
            "SERVICE_PASSWORD=not-a-real-secret-value\n",
        );
        let snapshot = capture_publish_snapshot(&repo.0).unwrap();

        let error = scan_history_for_sensitive_content(&repo.0, &snapshot.oid).unwrap_err();
        assert!(error.contains("Sensitive files") || error.contains("Credential-like"));
        assert!(!error.contains("not-a-real-secret-value"));
        let publish_error = gh_publish_repo(
            repo.0.to_string_lossy().to_string(),
            "safe-name".to_string(),
            "private".to_string(),
            String::new(),
            snapshot.branch,
            snapshot.oid,
        )
        .unwrap_err();
        assert!(!publish_error.contains("not-a-real-secret-value"));
        assert!(
            publish_error.contains("Sensitive files") || publish_error.contains("Credential-like")
        );
        assert!(contains_credential_signal(b"API_TOKEN=sample-token-value"));
        assert!(!contains_credential_signal(b"API_TOKEN=your_token_here"));
        assert!(is_sensitive_path(b".ssh/id_ed25519"));
        assert!(!is_sensitive_path(b".env.example"));
    }

    #[test]
    fn credential_scanner_handles_unicode_and_unrelated_markup() {
        // A multibyte character at the old 64-byte lookahead boundary panicked.
        let unicode = "password — ünïcødé description with no credential at all, é".to_string();
        assert!(!contains_credential_signal(unicode.as_bytes()));

        // The separator belongs to `name`, so `login` is not a password value.
        assert!(!contains_credential_signal(
            br#"<input type="password" name="login">"#
        ));
        // A real assignment immediately after the field still matches.
        assert!(contains_credential_signal(
            b"password = 'actual-secret-value'"
        ));
        assert!(contains_credential_signal(
            b"client_secret=\"actual-secret-value\""
        ));
    }

    #[test]
    fn git_path_decoding_preserves_trailing_space_and_terminator() {
        let decoded = decode_git_path(b"/tmp/repo with space \n").unwrap();
        assert_eq!(decoded, PathBuf::from("/tmp/repo with space "));
        assert!(decode_git_path(b"\n").is_err());
    }

    #[test]
    fn history_scanner_checks_deleted_files_too() {
        let repo = TestRepo::new();
        repo.commit("config.txt", "API_KEY=historical-key-value\n");
        fs::remove_file(repo.0.join("config.txt")).unwrap();
        git(&repo.0, &["add", "--all"]).unwrap();
        git(&repo.0, &["commit", "-qm", "remove old config"]).unwrap();
        let snapshot = capture_publish_snapshot(&repo.0).unwrap();

        let error = scan_history_for_sensitive_content(&repo.0, &snapshot.oid).unwrap_err();
        assert!(error.contains("Credential-like"));
        assert!(!error.contains("historical-key-value"));
    }

    #[test]
    fn history_scanner_ignores_replace_refs_that_hide_original_objects() {
        let repo = TestRepo::new();
        repo.commit("config.txt", "API_KEY=historical-key-value\n");
        let original = String::from_utf8_lossy(
            &Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(&repo.0)
                .output()
                .unwrap()
                .stdout,
        )
        .trim()
        .to_string();

        fs::remove_file(repo.0.join("config.txt")).unwrap();
        git(&repo.0, &["add", "--all"]).unwrap();
        git(&repo.0, &["commit", "-qm", "remove old config"]).unwrap();
        let safe_tree = String::from_utf8_lossy(
            &Command::new("git")
                .args(["rev-parse", "HEAD^{tree}"])
                .current_dir(&repo.0)
                .output()
                .unwrap()
                .stdout,
        )
        .trim()
        .to_string();
        let replacement = Command::new("git")
            .args(["commit-tree", &safe_tree, "-m", "safe replacement"])
            .current_dir(&repo.0)
            .output()
            .unwrap();
        assert!(replacement.status.success());
        let replacement = String::from_utf8_lossy(&replacement.stdout)
            .trim()
            .to_string();
        git(&repo.0, &["replace", &original, &replacement]).unwrap();

        let error = scan_history_for_sensitive_content(&repo.0, &original).unwrap_err();
        assert!(error.contains("Credential-like"));
        assert!(!error.contains("historical-key-value"));
    }
}
