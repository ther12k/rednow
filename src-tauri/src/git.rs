use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use tauri::{AppHandle, Emitter};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GitChangedEvent {
    pub repo_path: String,
}

/// Refcounted per-repo watcher: multiple panels (Git status, preview
/// auto-reload) can watch the same repo; the thread stops only when the
/// last watcher drops out.
struct WatchHandle {
    stop: Arc<AtomicBool>,
    refs: usize,
}

#[derive(Default)]
pub struct GitWatchState {
    watchers: Arc<Mutex<HashMap<String, WatchHandle>>>,
}

/// Wonder parity: `wonderDesktop.watchWorktreeChanges` — emit `git:changed`
/// whenever the repo's status digest changes. Polls the git CLI (no inotify
/// dependency); one watcher per repo path, refcounted, re-watching restarts
/// the poll thread with fresh parameters.
#[tauri::command]
pub fn watch_git_status(
    app: AppHandle,
    state: tauri::State<GitWatchState>,
    repo_path: String,
    interval_ms: Option<u64>,
) -> Result<(), String> {
    let flag = Arc::new(AtomicBool::new(false));
    {
        let mut map = state.watchers.lock().unwrap();
        match map.get_mut(&repo_path) {
            Some(h) => {
                // Fresh thread/interval for the new subscriber; keep refcount.
                h.stop.store(true, Ordering::SeqCst);
                h.stop = flag.clone();
                h.refs += 1;
            }
            None => {
                map.insert(
                    repo_path.clone(),
                    WatchHandle {
                        stop: flag.clone(),
                        refs: 1,
                    },
                );
            }
        }
    }

    let stop = flag.clone();
    let interval = std::time::Duration::from_millis(interval_ms.unwrap_or(2000).max(500));
    let watched_path = repo_path.clone();

    thread::spawn(move || {
        let mut last: Option<u64> = None;
        loop {
            if stop.load(Ordering::SeqCst) {
                break;
            }

            // Digest porcelain status + HEAD identity + diff text, so branch
            // switches, clean commits and further edits to already-modified
            // files all change the hash (status text alone misses them).
            let digest = (|| -> Option<u64> {
                let status = Command::new("git")
                    .args(["status", "--porcelain"])
                    .current_dir(&watched_path)
                    .output()
                    .ok()?;
                if !status.status.success() {
                    return None;
                }
                let mut hasher = DefaultHasher::new();
                status.stdout.hash(&mut hasher);
                if let Some(head) = Command::new("git")
                    .args(["rev-parse", "HEAD"])
                    .current_dir(&watched_path)
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                {
                    head.stdout.hash(&mut hasher);
                }
                if let Some(diff) = Command::new("git")
                    .args(["diff", "HEAD"])
                    .current_dir(&watched_path)
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                {
                    diff.stdout.hash(&mut hasher);
                }
                Some(hasher.finish())
            })();

            if let Some(d) = digest {
                if last.replace(d) != Some(d) {
                    let _ = app.emit(
                        "git:changed",
                        GitChangedEvent {
                            repo_path: watched_path.clone(),
                        },
                    );
                }
            }

            thread::sleep(interval);
        }
    });

    Ok(())
}

#[tauri::command]
pub fn unwatch_git_status(state: tauri::State<GitWatchState>, repo_path: String) -> Result<(), String> {
    let mut map = state.watchers.lock().unwrap();
    let last_ref = match map.get_mut(&repo_path) {
        Some(h) => {
            h.refs = h.refs.saturating_sub(1);
            h.refs == 0
        }
        None => return Err(format!("No watcher for {}", repo_path)),
    };
    if last_ref {
        if let Some(h) = map.remove(&repo_path) {
            h.stop.store(true, Ordering::SeqCst);
        }
    }
    Ok(())
}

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
