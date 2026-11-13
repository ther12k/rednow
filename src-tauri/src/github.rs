use serde::{Deserialize, Serialize};
use std::process::Command;

/// GitHub CLI integration — read-only surface. All operations shell out to
/// `gh` (Rednow's pattern: supervise existing CLIs), matching Wonder's
/// getGhStatus / getRepoPullRequests members. Publish/PR mutations stay out
/// until explicitly wired.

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

/// Wonder parity: `wonderDesktop.publishRepoToGithub` — create the GitHub
/// repo for a local workspace and push the current branch. The caller (UI)
/// must confirm name/visibility before invoking; this command re-validates
/// the preconditions so it can never silently overwrite anything:
/// existing remotes or zero history are refused.
#[tauri::command]
pub fn gh_publish_repo(
    repo_path: String,
    name: String,
    visibility: String,
    description: String,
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

    // Must be a git repo with at least one commit (gh --push needs history).
    let branch = {
        let out = Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(&repo_path)
            .output()
            .map_err(|e| format!("Not a git repository: {}", e))?;
        if !out.status.success() {
            return Err("Not a git repository (git rev-parse failed)".to_string());
        }
        let b = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if b == "detached" || b.is_empty() {
            return Err("HEAD is detached — checkout a branch before publishing".to_string());
        }
        b
    };
    let has_commit = Command::new("git")
        .args(["rev-parse", "--verify", "HEAD"])
        .current_dir(&repo_path)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !has_commit {
        return Err("No commits yet — make a commit before publishing".to_string());
    }

    // Never touch a workspace that already has an origin.
    let existing = Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(&repo_path)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if existing {
        return Err("A remote 'origin' already exists — refusing to publish over it".to_string());
    }

    let mut args = vec![
        "repo".to_string(),
        "create".to_string(),
        name.clone(),
        format!("--{}", visibility),
        "--source".to_string(),
        repo_path.clone(),
        "--remote".to_string(),
        "origin".to_string(),
        "--push".to_string(),
    ];
    let desc = description.trim().to_string();
    if !desc.is_empty() {
        args.push("--description".to_string());
        args.push(desc);
    }

    let str_args: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let output = Command::new("gh")
        .args(&str_args)
        .current_dir(&repo_path)
        .output()
        .map_err(|e| format!("Failed to run gh: {}", e))?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).to_string());
    }

    // Canonical repo info straight from GitHub.
    let repo = gh_repo_view(repo_path.clone())?
        .ok_or_else(|| "Repository created but could not be read back".to_string())?;

    Ok(GhPublishResult { repo, branch })
}
