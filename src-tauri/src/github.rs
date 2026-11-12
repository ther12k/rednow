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
