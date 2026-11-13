use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub children: Option<Vec<FileEntry>>,
}

const IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    ".svelte-kit",
    ".cache",
    ".zcode",
    "__pycache__",
    ".venv",
];

pub fn scan_dir(dir: &Path, depth: usize, max_depth: usize) -> Vec<FileEntry> {
    if depth > max_depth {
        return Vec::new();
    }

    let mut entries = Vec::new();
    if let Ok(read_dir) = fs::read_dir(dir) {
        let mut raw_entries: Vec<_> = read_dir.filter_map(|e| e.ok()).collect();
        // Sort directories first, then alphabetical
        raw_entries.sort_by(|a, b| {
            let a_is_dir = a.file_type().map(|t| t.is_dir()).unwrap_or(false);
            let b_is_dir = b.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if a_is_dir != b_is_dir {
                b_is_dir.cmp(&a_is_dir)
            } else {
                a.file_name().cmp(&b.file_name())
            }
        });

        for entry in raw_entries {
            let path = entry.path();
            let file_name = entry.file_name().to_string_lossy().to_string();

            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);

            if is_dir && IGNORED_DIRS.contains(&file_name.as_str()) {
                continue;
            }

            let size = if is_dir {
                0
            } else {
                entry.metadata().map(|m| m.len()).unwrap_or(0)
            };

            let children = if is_dir {
                Some(scan_dir(&path, depth + 1, max_depth))
            } else {
                None
            };

            entries.push(FileEntry {
                name: file_name,
                path: path.to_string_lossy().to_string(),
                is_dir,
                size,
                children,
            });
        }
    }
    entries
}

#[tauri::command]
pub fn list_files(root: String, max_depth: Option<usize>) -> Result<Vec<FileEntry>, String> {
    let path = PathBuf::from(&root);
    if !path.exists() {
        return Err(format!("Path does not exist: {}", root));
    }
    let depth_limit = max_depth.unwrap_or(4);
    Ok(scan_dir(&path, 0, depth_limit))
}

#[tauri::command]
pub fn read_file_content(path: String) -> Result<String, String> {
    fs::read_to_string(&path).map_err(|e| format!("Failed to read file {}: {}", path, e))
}

#[tauri::command]
pub fn write_file_content(path: String, content: String) -> Result<(), String> {
    if let Some(parent) = Path::new(&path).parent() {
        if !parent.exists() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    fs::write(&path, content).map_err(|e| format!("Failed to write file {}: {}", path, e))
}

#[tauri::command]
pub fn create_file_or_dir(path: String, is_dir: bool) -> Result<(), String> {
    let p = Path::new(&path);
    if is_dir {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    } else {
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(p, "").map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub fn delete_entry(path: String) -> Result<(), String> {
    let p = Path::new(&path);
    if p.is_dir() {
        fs::remove_dir_all(p).map_err(|e| e.to_string())
    } else {
        fs::remove_file(p).map_err(|e| e.to_string())
    }
}

/// Wonder parity: `wonderDesktop.cloneRepo` — clone a git URL into
/// `parent_dir/<name>` and return the target path. Async so slow network
/// clones never block the main thread. Derives the folder name from the
/// URL (last segment, .git stripped); refuses to touch existing targets.
#[tauri::command]
pub async fn clone_repository(url: String, parent_dir: String) -> Result<String, String> {
    let url = url.trim().to_string();
    if url.is_empty() {
        return Err("Repository URL cannot be empty".to_string());
    }

    let name = url
        .trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()
        .unwrap_or("")
        .trim_end_matches(".git")
        .to_string();
    if name.is_empty()
        || name.len() > 100
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err("Could not derive a valid folder name from that URL".to_string());
    }

    let parent = PathBuf::from(&parent_dir);
    if !parent.is_dir() {
        return Err(format!("Destination folder does not exist: {}", parent_dir));
    }
    let target = parent.join(&name);
    if target.exists() {
        return Err(format!("Target already exists: {}", target.display()));
    }

    let target_str = target.to_string_lossy().to_string();
    let url_clone = url.clone();
    let output = tauri::async_runtime::spawn_blocking(move || {
        std::process::Command::new("git")
            .args(["clone", &url_clone, &target_str])
            .output()
    })
    .await
    .map_err(|e| format!("Clone task failed: {}", e))?
    .map_err(|e| format!("Failed to run git clone: {}", e))?;

    if !output.status.success() {
        // Remove any partial clone before reporting
        let _ = fs::remove_dir_all(&target);
        return Err(format!(
            "Clone failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    Ok(target.to_string_lossy().to_string())
}
