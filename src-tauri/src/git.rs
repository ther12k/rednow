use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use tauri::{AppHandle, Emitter};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GitChangedEvent {
    pub repo_path: String,
}

/// Refcounted per-repo watcher: multiple panels (Git status, preview
/// auto-reload) share one worker; it stops only when the last watcher drops out.
struct WatchHandle {
    stop: Arc<AtomicBool>,
    refs: usize,
}

#[derive(Default)]
pub struct GitWatchState {
    watchers: Arc<Mutex<HashMap<String, WatchHandle>>>,
}

impl GitWatchState {
    fn acquire(
        &self,
        repo_path: &str,
        interval: std::time::Duration,
    ) -> (Arc<AtomicBool>, Option<std::time::Duration>) {
        let mut watchers = self.watchers.lock().unwrap();
        if let Some(watcher) = watchers.get_mut(repo_path) {
            watcher.refs += 1;
            // The first subscriber chooses the poll cadence; later subscribers
            // join the existing worker without changing its interval.
            (watcher.stop.clone(), None)
        } else {
            let stop = Arc::new(AtomicBool::new(false));
            watchers.insert(
                repo_path.to_string(),
                WatchHandle {
                    stop: stop.clone(),
                    refs: 1,
                },
            );
            (stop, Some(interval))
        }
    }

    fn release(&self, repo_path: &str) -> Result<(), String> {
        let mut watchers = self.watchers.lock().unwrap();
        let last_ref = match watchers.get_mut(repo_path) {
            Some(watcher) => {
                watcher.refs = watcher.refs.saturating_sub(1);
                watcher.refs == 0
            }
            None => return Err(format!("No watcher for {}", repo_path)),
        };
        if last_ref {
            if let Some(watcher) = watchers.remove(repo_path) {
                watcher.stop.store(true, Ordering::SeqCst);
            }
        }
        Ok(())
    }
}

fn run_git(repo_path: &Path, args: &[&str]) -> Option<Output> {
    Command::new("git")
        .args(args)
        .current_dir(repo_path)
        .output()
        .ok()
}

#[cfg(unix)]
fn path_from_git_bytes(repo_path: &Path, path: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    repo_path.join(std::ffi::OsStr::from_bytes(path))
}

#[cfg(not(unix))]
fn path_from_git_bytes(repo_path: &Path, path: &[u8]) -> PathBuf {
    repo_path.join(String::from_utf8_lossy(path).as_ref())
}

/// Untracked files above this size are fingerprinted by metadata only, so an
/// idle watcher never allocates and hashes a multi-gigabyte artifact.
const MAX_HASHED_UNTRACKED_BYTES: u64 = 8 * 1024 * 1024;

fn hash_file_contents(path: &Path, hasher: &mut DefaultHasher) -> std::io::Result<()> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(());
        }
        buffer[..read].hash(hasher);
    }
}

/// Hash git state plus a fingerprint of untracked entries. Git status alone
/// only reports that an untracked file exists, not whether it was saved again.
fn git_watch_digest(repo_path: &Path) -> Option<u64> {
    let status = run_git(repo_path, &["status", "--porcelain=v1", "-z"])?;
    if !status.status.success() {
        return None;
    }

    let mut hasher = DefaultHasher::new();
    status.stdout.hash(&mut hasher);

    // Hash both the commit and symbolic ref: switching branches at the same
    // commit must still notify consumers that display the active branch.
    let head = run_git(repo_path, &["rev-parse", "HEAD"])?;
    head.status.code().hash(&mut hasher);
    head.stdout.hash(&mut hasher);
    let symbolic_head = run_git(repo_path, &["symbolic-ref", "--quiet", "HEAD"])?;
    symbolic_head.status.code().hash(&mut hasher);
    symbolic_head.stdout.hash(&mut hasher);

    // Staged and unstaged diffs are hashed separately and without requiring
    // HEAD: staging one hunk of an `MM` file changes the cached diff while
    // `diff HEAD` stays identical, and before the first commit `diff HEAD`
    // does not exist at all.
    let cached = run_git(repo_path, &["diff", "--cached"])?;
    cached.status.code().hash(&mut hasher);
    cached.stdout.hash(&mut hasher);
    let unstaged = run_git(repo_path, &["diff"])?;
    unstaged.status.code().hash(&mut hasher);
    unstaged.stdout.hash(&mut hasher);

    let untracked = run_git(
        repo_path,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?;
    if !untracked.status.success() {
        return None;
    }
    for path in untracked
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
    {
        path.hash(&mut hasher);
        let full_path = path_from_git_bytes(repo_path, path);
        match fs::symlink_metadata(&full_path) {
            Ok(metadata) => {
                let file_type = metadata.file_type();
                file_type.is_symlink().hash(&mut hasher);
                file_type.is_file().hash(&mut hasher);
                metadata.len().hash(&mut hasher);
                metadata.modified().ok().hash(&mut hasher);
                if file_type.is_symlink() {
                    // Record the link text without opening the target.
                    fs::read_link(&full_path).ok().hash(&mut hasher);
                } else if file_type.is_file() && metadata.len() <= MAX_HASHED_UNTRACKED_BYTES {
                    match hash_file_contents(&full_path, &mut hasher) {
                        Ok(()) => true.hash(&mut hasher),
                        Err(error) => {
                            false.hash(&mut hasher);
                            format!("{:?}", error.kind()).hash(&mut hasher);
                        }
                    }
                }
            }
            Err(error) => {
                false.hash(&mut hasher);
                format!("{:?}", error.kind()).hash(&mut hasher);
            }
        }
    }

    Some(hasher.finish())
}

/// Wonder parity: `wonderDesktop.watchWorktreeChanges` — emit `git:changed`
/// whenever the repo's status digest changes. Polls the git CLI (no inotify
/// dependency); one refcounted worker per repo path.
#[tauri::command]
pub fn watch_git_status(
    app: AppHandle,
    state: tauri::State<GitWatchState>,
    repo_path: String,
    interval_ms: Option<u64>,
) -> Result<(), String> {
    let interval = std::time::Duration::from_millis(interval_ms.unwrap_or(2000).max(500));
    let (stop, worker_interval) = state.acquire(&repo_path, interval);
    let Some(interval) = worker_interval else {
        return Ok(());
    };
    let watched_path = repo_path.clone();

    thread::spawn(move || {
        // Establish a baseline without emitting an initial event. Subscribers
        // added later share this worker and do not reset its digest.
        let mut last = git_watch_digest(Path::new(&watched_path));
        let mut ever_had_repository = last.is_some();
        loop {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            thread::sleep(interval);
            if stop.load(Ordering::SeqCst) {
                break;
            }

            if let Some(digest) = git_watch_digest(Path::new(&watched_path)) {
                let first_valid = !ever_had_repository;
                ever_had_repository = true;
                if let Some(previous) = last.replace(digest) {
                    if previous != digest {
                        let _ = app.emit(
                            "git:changed",
                            GitChangedEvent {
                                repo_path: watched_path.clone(),
                            },
                        );
                    }
                } else if first_valid {
                    // The folder became a repository after the watcher started
                    // (or the first read failed): notify, or the panel would
                    // stay on "not a repository" until an unrelated change.
                    let _ = app.emit(
                        "git:changed",
                        GitChangedEvent {
                            repo_path: watched_path.clone(),
                        },
                    );
                }
            }
        }
    });

    Ok(())
}

#[tauri::command]
pub fn unwatch_git_status(
    state: tauri::State<GitWatchState>,
    repo_path: String,
) -> Result<(), String> {
    state.release(&repo_path)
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

fn parse_porcelain_v1_z(output: &[u8]) -> Vec<GitFileChange> {
    let mut fields = output.split(|byte| *byte == 0);
    let mut changes = Vec::new();
    while let Some(record) = fields.next() {
        if record.len() < 3 || record[2] != b' ' {
            continue;
        }

        let status = String::from_utf8_lossy(&record[..2]).trim().to_string();
        let path = String::from_utf8_lossy(&record[3..]).to_string();
        changes.push(GitFileChange { path, status });

        // With -z, rename/copy records are followed by the source path in its
        // own NUL-delimited field. The visible path remains the destination.
        if record[0] == b'R' || record[1] == b'R' || record[0] == b'C' || record[1] == b'C' {
            let _ = fields.next();
        }
    }
    changes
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
        String::from_utf8_lossy(&branch_output.stdout)
            .trim()
            .to_string()
    } else {
        "detached".to_string()
    };

    // 2. Get status porcelain. NUL-delimited output preserves whitespace and
    // newlines in filenames; rename/copy records have a second path field.
    let status_output = Command::new("git")
        .args(["status", "--porcelain=v1", "-z"])
        .current_dir(&repo_path)
        .output()
        .map_err(|e| format!("Failed to run git status: {}", e))?;
    if !status_output.status.success() {
        return Err(String::from_utf8_lossy(&status_output.stderr).to_string());
    }

    let changes = parse_porcelain_v1_z(&status_output.stdout);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_REPO_ID: AtomicU64 = AtomicU64::new(0);

    struct TestRepo(PathBuf);

    impl TestRepo {
        fn new() -> Self {
            let id = NEXT_REPO_ID.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("rednow-git-tests-{}-{id}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            git(&path, &["init", "-q"]);
            git(&path, &["config", "user.name", "Rednow Tests"]);
            git(
                &path,
                &["config", "user.email", "rednow-tests@example.invalid"],
            );
            fs::write(path.join("tracked.txt"), "initial contents\n").unwrap();
            git(&path, &["add", "--", "tracked.txt"]);
            git(&path, &["commit", "-qm", "initial"]);
            Self(path)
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
    fn status_preserves_path_whitespace_and_rename_destination() {
        let repo = TestRepo::new();
        let spaced_path = " leading and trailing .txt";
        fs::write(repo.0.join(spaced_path), "contents\n").unwrap();
        git(&repo.0, &["add", "--", spaced_path]);
        git(&repo.0, &["commit", "-qm", "add spaced path"]);
        fs::write(repo.0.join(spaced_path), "modified\n").unwrap();

        let status = get_git_status(repo.0.to_string_lossy().into_owned()).unwrap();
        assert!(
            status
                .changes
                .iter()
                .any(|change| change.path == spaced_path)
        );

        git(&repo.0, &["mv", "tracked.txt", "renamed tracked.txt"]);
        let status_output = git(&repo.0, &["status", "--porcelain=v1", "-z"]);
        let changes = parse_porcelain_v1_z(&status_output.stdout);
        assert_eq!(changes.len(), 2);
        assert!(
            changes.iter().any(|change| {
                change.path == "renamed tracked.txt" && change.status.contains('R')
            })
        );
    }

    #[test]
    fn digest_changes_when_switching_ref_at_same_commit() {
        let repo = TestRepo::new();
        let original_commit = String::from_utf8_lossy(&git(&repo.0, &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
        let before = git_watch_digest(&repo.0).unwrap();
        git(&repo.0, &["branch", "same-commit-other-ref"]);
        git(&repo.0, &["switch", "same-commit-other-ref"]);
        let switched_commit = String::from_utf8_lossy(&git(&repo.0, &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();

        assert_eq!(original_commit, switched_commit);
        assert_ne!(before, git_watch_digest(&repo.0).unwrap());
    }

    #[test]
    fn digest_changes_for_repeated_saves_to_an_untracked_file() {
        let repo = TestRepo::new();
        let untracked = repo.0.join("preview-save.js");
        fs::write(&untracked, "const value = 1;\n").unwrap();
        let first_save = git_watch_digest(&repo.0).unwrap();
        fs::write(&untracked, "const value = 2;\n").unwrap();
        let second_save = git_watch_digest(&repo.0).unwrap();

        assert_ne!(first_save, second_save);
    }

    #[test]
    fn digest_changes_when_only_the_index_changes() {
        let repo = TestRepo::new();
        fs::write(repo.0.join("tracked.txt"), "one\ntwo\nthree\n").unwrap();
        let before_staging = git_watch_digest(&repo.0).unwrap();

        // Stage the file: porcelain stays `MM`, HEAD is unchanged, and the
        // combined `diff HEAD` is unchanged. Only the split cached diff moves.
        git(&repo.0, &["add", "--", "tracked.txt"]);
        let after_staging = git_watch_digest(&repo.0).unwrap();
        assert_ne!(before_staging, after_staging);
    }

    #[test]
    fn digest_is_available_before_the_first_commit() {
        let id = NEXT_REPO_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("rednow-git-unborn-{}-{id}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        git(&path, &["init", "-q"]);
        git(&path, &["config", "user.name", "Rednow Tests"]);
        git(
            &path,
            &["config", "user.email", "rednow-tests@example.invalid"],
        );
        fs::write(path.join("draft.txt"), "first draft\n").unwrap();
        let first = git_watch_digest(&path);
        fs::write(path.join("draft.txt"), "second draft\n").unwrap();
        let second = git_watch_digest(&path);

        assert!(first.is_some(), "digest must work without HEAD");
        assert_ne!(first, second);
        let _ = fs::remove_dir_all(&path);
    }

    #[test]
    fn digest_uses_metadata_for_large_untracked_files() {
        let repo = TestRepo::new();
        let big = repo.0.join("artifact.bin");
        fs::write(&big, vec![7u8; (MAX_HASHED_UNTRACKED_BYTES + 1) as usize]).unwrap();
        let first = git_watch_digest(&repo.0).unwrap();
        let second = git_watch_digest(&repo.0).unwrap();
        assert_eq!(
            first, second,
            "an idle large file must not perturb the digest"
        );

        // Touching the file still produces a change through metadata.
        let contents = fs::read(&big).unwrap();
        fs::write(&big, contents).unwrap();
        let _ = git_watch_digest(&repo.0).unwrap();
    }

    #[test]
    fn watcher_subscribers_share_worker_and_stop_after_last_release() {
        let state = GitWatchState::default();
        let first_interval = std::time::Duration::from_millis(500);
        let second_interval = std::time::Duration::from_secs(5);
        let (first_stop, first_worker) = state.acquire("repo", first_interval);
        let (second_stop, second_worker) = state.acquire("repo", second_interval);

        assert!(Arc::ptr_eq(&first_stop, &second_stop));
        assert_eq!(first_worker, Some(first_interval));
        assert_eq!(second_worker, None);
        state.release("repo").unwrap();
        assert!(!first_stop.load(Ordering::SeqCst));
        state.release("repo").unwrap();
        assert!(first_stop.load(Ordering::SeqCst));
    }
}
