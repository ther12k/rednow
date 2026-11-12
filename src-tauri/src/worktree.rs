use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct WorktreeInfo {
    pub path: String,
    pub head: String,
    pub branch: String,
    pub is_bare: bool,
    pub is_current: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct CreateWorktreeResult {
    pub success: bool,
    pub worktree: WorktreeInfo,
    pub copied_secrets: Vec<String>,
}

#[tauri::command]
pub fn list_worktrees(repo_path: String) -> Result<Vec<WorktreeInfo>, String> {
    let output = Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(&repo_path)
        .output()
        .map_err(|e| format!("Failed to list worktrees: {}", e))?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).to_string());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut worktrees = Vec::new();
    let mut current_path = String::new();
    let mut current_head = String::new();
    let mut current_branch = String::new();
    let mut is_bare = false;

    for line in stdout.lines() {
        let line = line.trim();
        if line.starts_with("worktree ") {
            if !current_path.is_empty() {
                worktrees.push(WorktreeInfo {
                    path: current_path.clone(),
                    head: current_head.clone(),
                    branch: current_branch.clone(),
                    is_bare,
                    is_current: current_path == repo_path,
                });
                current_head.clear();
                current_branch.clear();
                is_bare = false;
            }
            current_path = line.trim_start_matches("worktree ").trim().to_string();
        } else if line.starts_with("HEAD ") {
            current_head = line.trim_start_matches("HEAD ").trim().to_string();
        } else if line.starts_with("branch ") {
            let full_ref = line.trim_start_matches("branch ").trim();
            current_branch = full_ref.trim_start_matches("refs/heads/").to_string();
        } else if line == "bare" {
            is_bare = true;
        } else if line == "detached" {
            current_branch = "(detached HEAD)".to_string();
        }
    }

    if !current_path.is_empty() {
        worktrees.push(WorktreeInfo {
            path: current_path.clone(),
            head: current_head,
            branch: current_branch,
            is_bare,
            is_current: current_path == repo_path,
        });
    }

    Ok(worktrees)
}

#[tauri::command]
pub fn list_secret_candidates(repo_path: String) -> Result<Vec<String>, String> {
    let p = Path::new(&repo_path);
    if !p.exists() {
        return Ok(Vec::new());
    }

    let secret_names = [
        ".env",
        ".env.local",
        ".env.development",
        ".env.test",
        ".env.production",
    ];

    let mut found = Vec::new();
    for name in &secret_names {
        if p.join(name).is_file() {
            found.push(name.to_string());
        }
    }

    Ok(found)
}

#[tauri::command]
pub fn create_worktree(
    repo_path: String,
    branch_name: String,
    worktree_name: String,
    copy_secrets: bool,
) -> Result<CreateWorktreeResult, String> {
    let repo_dir = PathBuf::from(&repo_path);
    let target_dir = repo_dir
        .join(".rednow")
        .join("worktrees")
        .join(&worktree_name);

    if target_dir.exists() {
        return Err(format!(
            "Target worktree directory already exists: {}",
            target_dir.display()
        ));
    }

    if let Some(parent) = target_dir.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    // Run git worktree add -b <branch_name> <target_dir> HEAD
    let output = Command::new("git")
        .args([
            "worktree",
            "add",
            "-b",
            &branch_name,
            &target_dir.to_string_lossy(),
            "HEAD",
        ])
        .current_dir(&repo_path)
        .output()
        .map_err(|e| format!("Failed to create worktree: {}", e))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).to_string();
        return Err(format!("Git worktree add error: {}", err));
    }

    let mut copied_secrets = Vec::new();
    if copy_secrets {
        if let Ok(candidates) = list_secret_candidates(repo_path.clone()) {
            for sec in candidates {
                let src = repo_dir.join(&sec);
                let dst = target_dir.join(&sec);
                if src.exists() && fs::copy(&src, &dst).is_ok() {
                    copied_secrets.push(sec);
                }
            }
        }
    }

    let worktree_info = WorktreeInfo {
        path: target_dir.to_string_lossy().to_string(),
        head: "HEAD".to_string(),
        branch: branch_name,
        is_bare: false,
        is_current: false,
    };

    Ok(CreateWorktreeResult {
        success: true,
        worktree: worktree_info,
        copied_secrets,
    })
}

#[tauri::command]
pub fn remove_worktree(
    repo_path: String,
    worktree_path: String,
    force: bool,
) -> Result<(), String> {
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&worktree_path);

    let output = Command::new("git")
        .args(&args)
        .current_dir(&repo_path)
        .output()
        .map_err(|e| format!("Failed to remove worktree: {}", e))?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).to_string());
    }

    Ok(())
}

/// Wonder parity: `wonderDesktop.revertWorktreeChanges` — discard uncommitted
/// changes in a worktree. Without paths: hard reset + clean (full revert);
/// with paths: per-path revert. Selections are literal (GIT_LITERAL_PATHSPECS)
/// so a name like `file[1].txt` can never glob-match its neighbors, and
/// `checkout HEAD --` restores both index and worktree so staged edits are
/// discarded too. Untracked selections (checkout rejects them) fall through
/// to `clean`.
#[tauri::command]
pub fn revert_worktree_changes(
    worktree_path: String,
    paths: Option<Vec<String>>,
) -> Result<(), String> {
    let run = |args: &[&str]| -> Result<(), String> {
        let output = Command::new("git")
            .args(args)
            .env("GIT_LITERAL_PATHSPECS", "1")
            .current_dir(&worktree_path)
            .output()
            .map_err(|e| format!("Failed to run git {}: {}", args[0], e))?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).to_string());
        }
        Ok(())
    };

    match paths.as_deref() {
        Some(ps) if !ps.is_empty() => {
            for p in ps {
                // Tracked (incl. staged): restore index+worktree from HEAD.
                if run(&["checkout", "HEAD", "--", p]).is_ok() {
                    continue;
                }
                // Untracked: remove from disk. A staged-but-new file is left
                // alone by clean (it's in the index) and reported honestly.
                run(&["clean", "-fd", "--", p]).map_err(|e| {
                    format!(
                        "Could not revert '{}': not in HEAD and clean failed: {}",
                        p.trim(),
                        e
                    )
                })?;
            }
            Ok(())
        }
        _ => {
            run(&["reset", "--hard", "HEAD"])?;
            run(&["clean", "-fd"])
        }
    }
}

/// Wonder parity: `wonderDesktop.renameWorktreeBranch` — rename the branch
/// checked out in this worktree.
#[tauri::command]
pub fn rename_worktree_branch(worktree_path: String, new_name: String) -> Result<(), String> {
    let name = new_name.trim();
    if name.is_empty() {
        return Err("Branch name cannot be empty".to_string());
    }

    let output = Command::new("git")
        .args(["branch", "-m", name])
        .current_dir(&worktree_path)
        .output()
        .map_err(|e| format!("Failed to run git branch: {}", e))?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).to_string());
    }

    Ok(())
}

/// Wonder parity: `wonderDesktop.syncWorktree` — fast-forward pull.
#[tauri::command]
pub fn sync_worktree(worktree_path: String) -> Result<String, String> {
    let output = Command::new("git")
        .args(["pull", "--ff-only"])
        .current_dir(&worktree_path)
        .output()
        .map_err(|e| format!("Failed to run git pull: {}", e))?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).to_string());
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}
