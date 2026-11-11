use serde::{Deserialize, Serialize};
use std::process::Command;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GitFileChange {
    pub path: String,
    pub status: String, // "M", "A", "D", "??" etc.
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GitStatus {
    pub branch: String,
    pub is_clean: bool,
    pub changes: Vec<GitFileChange>,
}

#[tauri::command]
pub fn get_git_status(repo_path: String) -> Result<GitStatus, String> {
    // 1. Get branch
    let branch_output = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(&repo_path)
        .output()
        .map_err(|e| format!("Failed to run git: {}", e))?;

    let branch = if branch_output.status.success() {
        String::from_utf8_lossy(&branch_output.stdout).trim().to_string()
    } else {
        "detached".to_string()
    };

    // 2. Get status porcelain
    let status_output = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&repo_path)
        .output()
        .map_err(|e| format!("Failed to run git status: {}", e))?;

    let mut changes = Vec::new();
    if status_output.status.success() {
        let stdout = String::from_utf8_lossy(&status_output.stdout);
        for line in stdout.lines() {
            let line = line.trim();
            if line.len() > 3 {
                let status = line[..2].trim().to_string();
                let file_path = line[3..].trim().to_string();
                changes.push(GitFileChange {
                    path: file_path,
                    status,
                });
            }
        }
    }

    let is_clean = changes.is_empty();

    Ok(GitStatus {
        branch,
        is_clean,
        changes,
    })
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GitBranch {
    pub name: String,
    pub is_current: bool,
}

/// Wonder parity: `wonderDesktop.getRepoLocalBranches`.
#[tauri::command]
pub fn git_list_branches(repo_path: String) -> Result<Vec<GitBranch>, String> {
    let current = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(&repo_path)
        .output()
        .map_err(|e| format!("Failed to run git: {}", e))
        .and_then(|o| {
            if o.status.success() {
                Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
            } else {
                Err(String::from_utf8_lossy(&o.stderr).to_string())
            }
        })
        .unwrap_or_default();

    let output = Command::new("git")
        .args(["for-each-ref", "refs/heads", "--format=%(refname:short)"])
        .current_dir(&repo_path)
        .output()
        .map_err(|e| format!("Failed to run git for-each-ref: {}", e))?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).to_string());
    }

    let branches = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .map(|name| GitBranch {
            is_current: *name == current,
            name: name.to_string(),
        })
        .collect();

    Ok(branches)
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GitCommit {
    pub hash: String,
    pub short: String,
    pub author: String,
    pub date: String,
    pub message: String,
}

/// Wonder parity: `wonderDesktop.worktreeCommitState` — recent commits for the panel.
#[tauri::command]
pub fn git_get_log(repo_path: String, limit: Option<u32>) -> Result<Vec<GitCommit>, String> {
    let n = limit.unwrap_or(20).to_string();
    let output = Command::new("git")
        .args([
            "log",
            &format!("-n{}", n),
            "--pretty=format:%H%x1f%h%x1f%an%x1f%aI%x1f%s",
        ])
        .current_dir(&repo_path)
        .output()
        .map_err(|e| format!("Failed to run git log: {}", e))?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).to_string());
    }

    let commits = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|l| {
            let mut parts = l.split('\u{1f}');
            Some(GitCommit {
                hash: parts.next()?.to_string(),
                short: parts.next()?.to_string(),
                author: parts.next()?.to_string(),
                date: parts.next()?.to_string(),
                message: parts.next()?.to_string(),
            })
        })
        .collect();

    Ok(commits)
}

#[tauri::command]
pub fn get_git_diff(repo_path: String, file_path: Option<String>) -> Result<String, String> {
    let mut args = vec!["diff"];
    let file_str;
    if let Some(ref f) = file_path {
        file_str = f.clone();
        args.push("--");
        args.push(&file_str);
    }

    let output = Command::new("git")
        .args(&args)
        .current_dir(&repo_path)
        .output()
        .map_err(|e| format!("Failed to run git diff: {}", e))?;

    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).to_string())
    }
}
