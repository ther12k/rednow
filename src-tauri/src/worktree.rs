use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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
/// so a name like `file[1].txt` can never glob-match its neighbors. Tracked
/// paths restore index and worktree; untracked paths are removed from disk.
#[tauri::command]
pub fn revert_worktree_changes(
    worktree_path: String,
    paths: Option<Vec<String>>,
) -> Result<(), String> {
    let run = |args: &[&str]| -> Result<Output, String> {
        let output = Command::new("git")
            .args(args)
            .env("GIT_LITERAL_PATHSPECS", "1")
            .current_dir(&worktree_path)
            .output()
            .map_err(|e| format!("Failed to run git {}: {}", args[0], e))?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).to_string());
        }
        Ok(output)
    };

    match paths.as_deref() {
        Some([]) => Ok(()),
        Some(ps) => {
            for path in ps {
                if path.is_empty() {
                    return Err("Cannot revert an empty path".to_string());
                }

                // Non-overlay restore of the index and worktree for everything
                // inside the selected path. Unlike `checkout -- <path>`, this
                // also handles directories that mix committed and staged-new
                // children: both become untracked or restored, never left
                // staged. On an unborn HEAD, `reset` empties the index entry.
                let reset = Command::new("git")
                    .args(["reset", "--quiet", "--", path])
                    .env("GIT_LITERAL_PATHSPECS", "1")
                    .current_dir(&worktree_path)
                    .output()
                    .map_err(|e| format!("Failed to run git reset: {}", e))?;
                if !reset.status.success() {
                    return Err(format!(
                        "Could not restore path '{}': {}",
                        path,
                        String::from_utf8_lossy(&reset.stderr).trim()
                    ));
                }

                let indexed = run(&["ls-files", "-z", "--", path])?;
                let in_head = Command::new("git")
                    .args(["ls-tree", "-r", "--name-only", "-z", "HEAD", "--", path])
                    .env("GIT_LITERAL_PATHSPECS", "1")
                    .current_dir(&worktree_path)
                    .output()
                    .map_err(|e| format!("Failed to run git ls-tree: {}", e))?;
                // An unborn HEAD has no tree to compare against; treat it as
                // empty rather than failing a purely untracked selection.
                let head_missing = !in_head.status.success()
                    && Command::new("git")
                        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
                        .current_dir(&worktree_path)
                        .output()
                        .map(|probe| !probe.status.success())
                        .unwrap_or(false);
                if !in_head.status.success() && !head_missing {
                    return Err(String::from_utf8_lossy(&in_head.stderr).to_string());
                }

                if !in_head.stdout.is_empty() || !indexed.stdout.is_empty() {
                    // Re-materialize tracked content from the restored index.
                    let checkout = Command::new("git")
                        .args(["checkout", "--", path])
                        .env("GIT_LITERAL_PATHSPECS", "1")
                        .current_dir(&worktree_path)
                        .output()
                        .map_err(|e| format!("Failed to run git checkout: {}", e))?;
                    if !checkout.status.success() {
                        return Err(format!(
                            "Could not restore tracked path '{}': {}",
                            path,
                            String::from_utf8_lossy(&checkout.stderr).trim()
                        ));
                    }
                }

                // This also removes untracked children of selected directories.
                run(&["clean", "-fd", "--", path]).map_err(|error| {
                    format!("Could not remove untracked path '{}': {}", path, error)
                })?;
            }
            Ok(())
        }
        None => {
            run(&["reset", "--hard", "HEAD"])?;
            run(&["clean", "-fd"])?;
            Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_REPO_ID: AtomicU64 = AtomicU64::new(0);

    struct TestRepo(PathBuf);

    impl TestRepo {
        fn new() -> Self {
            let id = NEXT_REPO_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("rednow-worktree-tests-{}-{id}", std::process::id()));
            fs::create_dir_all(path.join("selected")).unwrap();
            git(&path, &["init", "-q"]);
            git(&path, &["config", "user.name", "Rednow Tests"]);
            git(
                &path,
                &["config", "user.email", "rednow-tests@example.invalid"],
            );
            fs::write(path.join("tracked.txt"), "initial contents\n").unwrap();
            fs::write(path.join("selected/tracked.txt"), "selected contents\n").unwrap();
            git(&path, &["add", "--all"]);
            git(&path, &["commit", "-qm", "initial"]);
            Self(path)
        }

        fn path_string(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }
    }

    impl Drop for TestRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn git(repo: &Path, args: &[&str]) -> Output {
        let output = Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    #[test]
    fn empty_selected_paths_are_a_noop() {
        let repo = TestRepo::new();
        fs::write(repo.0.join("tracked.txt"), "modified\n").unwrap();
        fs::write(repo.0.join("untracked.txt"), "keep me\n").unwrap();

        revert_worktree_changes(repo.path_string(), Some(Vec::new())).unwrap();

        assert_eq!(
            fs::read_to_string(repo.0.join("tracked.txt")).unwrap(),
            "modified\n"
        );
        assert!(repo.0.join("untracked.txt").exists());
    }

    #[test]
    fn staged_new_selection_removes_file_and_index_but_not_unrelated_files() {
        let repo = TestRepo::new();
        fs::write(repo.0.join("new-staged.txt"), "staged new\n").unwrap();
        git(&repo.0, &["add", "--", "new-staged.txt"]);
        fs::write(repo.0.join("unrelated.txt"), "leave alone\n").unwrap();

        revert_worktree_changes(repo.path_string(), Some(vec!["new-staged.txt".to_string()]))
            .unwrap();

        assert!(!repo.0.join("new-staged.txt").exists());
        assert!(repo.0.join("unrelated.txt").exists());
        assert_eq!(
            String::from_utf8_lossy(&git(&repo.0, &["status", "--porcelain"]).stdout).trim(),
            "?? unrelated.txt"
        );
        assert!(
            !Command::new("git")
                .args(["ls-files", "--error-unmatch", "--", "new-staged.txt"])
                .current_dir(&repo.0)
                .output()
                .unwrap()
                .status
                .success()
        );
    }

    #[test]
    fn selected_directory_removes_untracked_children_only_within_it() {
        let repo = TestRepo::new();
        fs::write(repo.0.join("selected/untracked-child.txt"), "remove\n").unwrap();
        fs::write(repo.0.join("outside-untracked.txt"), "keep\n").unwrap();

        revert_worktree_changes(repo.path_string(), Some(vec!["selected".to_string()])).unwrap();

        assert!(!repo.0.join("selected/untracked-child.txt").exists());
        assert!(repo.0.join("outside-untracked.txt").exists());
        assert_eq!(
            fs::read_to_string(repo.0.join("selected/tracked.txt")).unwrap(),
            "selected contents\n"
        );
    }

    #[test]
    fn selected_mixed_directory_leaves_nothing_staged() {
        let repo = TestRepo::new();
        fs::write(repo.0.join("selected/staged-new.txt"), "new\n").unwrap();
        git(&repo.0, &["add", "--", "selected/staged-new.txt"]);
        fs::write(repo.0.join("selected/tracked.txt"), "modified\n").unwrap();

        revert_worktree_changes(repo.path_string(), Some(vec!["selected".to_string()])).unwrap();

        assert!(!repo.0.join("selected/staged-new.txt").exists());
        assert_eq!(
            fs::read_to_string(repo.0.join("selected/tracked.txt")).unwrap(),
            "selected contents\n"
        );
        let status = git(&repo.0, &["status", "--porcelain"]);
        assert!(
            String::from_utf8_lossy(&status.stdout).trim().is_empty(),
            "nothing may remain staged or modified: {}",
            String::from_utf8_lossy(&status.stdout)
        );
    }

    #[test]
    fn selected_untracked_revert_works_before_the_first_commit() {
        let id = NEXT_REPO_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("rednow-wt-unborn-{}-{id}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        git(&path, &["init", "-q"]);
        git(&path, &["config", "user.name", "Rednow Tests"]);
        git(
            &path,
            &["config", "user.email", "rednow-tests@example.invalid"],
        );
        fs::write(path.join("draft.txt"), "unsaved work\n").unwrap();

        revert_worktree_changes(
            path.to_string_lossy().to_string(),
            Some(vec!["draft.txt".to_string()]),
        )
        .unwrap();

        assert!(!path.join("draft.txt").exists());
        let _ = fs::remove_dir_all(&path);
    }

    #[test]
    fn literal_pathspec_does_not_match_neighboring_names() {
        let repo = TestRepo::new();
        fs::write(repo.0.join("file[1].txt"), "initial\n").unwrap();
        fs::write(repo.0.join("file1.txt"), "initial\n").unwrap();
        git(&repo.0, &["add", "--", "file[1].txt", "file1.txt"]);
        git(&repo.0, &["commit", "-qm", "add bracket names"]);
        fs::write(repo.0.join("file[1].txt"), "selected modification\n").unwrap();
        fs::write(repo.0.join("file1.txt"), "unrelated modification\n").unwrap();

        revert_worktree_changes(repo.path_string(), Some(vec!["file[1].txt".to_string()])).unwrap();

        assert_eq!(
            fs::read_to_string(repo.0.join("file[1].txt")).unwrap(),
            "initial\n"
        );
        assert_eq!(
            fs::read_to_string(repo.0.join("file1.txt")).unwrap(),
            "unrelated modification\n"
        );
    }
}
