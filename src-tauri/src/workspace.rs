use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static CLONE_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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
    let parent = fs::canonicalize(&parent)
        .map_err(|_| "Destination folder cannot be resolved".to_string())?;
    let url_clone = url.clone();
    let output = tauri::async_runtime::spawn_blocking(move || {
        clone_into_unique_staging(&url_clone, &parent, &name)
    })
    .await
    .map_err(|_| "Clone task failed".to_string())??;

    Ok(output.to_string_lossy().to_string())
}

fn path_entry_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn create_private_directory(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        // A shared destination can have inherited read ACLs. Create the
        // staging directory, then restrict it to the current user before any
        // repository data is written into it.
        fs::create_dir(path)?;
        restrict_to_current_user(path)
    }
}

#[cfg(not(unix))]
fn restrict_to_current_user(path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;

    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;
    const SDDL_REVISION_1: u32 = 1;

    #[repr(C)]
    struct Acl {
        revision: u8,
        size: u16,
        ace_count: u16,
        reserved: u16,
    }

    unsafe extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string_security_descriptor: *const u16,
            revision: u32,
            security_descriptor: *mut *mut std::ffi::c_void,
            security_descriptor_size: *mut u32,
        ) -> i32;
        fn SetSecurityInfo(
            handle: *mut std::ffi::c_void,
            object_type: u32,
            security_information: u32,
            owner: *mut std::ffi::c_void,
            group: *mut std::ffi::c_void,
            dacl: *mut Acl,
            sacl: *mut Acl,
        ) -> u32;
        fn LocalFree(memory: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    }

    // Owner and SYSTEM only; no inherited entries.
    let sddl: Vec<u16> = "D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)\0"
        .encode_utf16()
        .collect();
    // Directories need FILE_FLAG_BACKUP_SEMANTICS, and SetSecurityInfo needs
    // WRITE_DAC; plain File::open with GENERIC_READ would fail on both counts.
    const READ_CONTROL: u32 = 0x0002_0000;
    const WRITE_DAC: u32 = 0x0004_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    use std::os::windows::fs::OpenOptionsExt;
    let file_handle = fs::OpenOptions::new()
        .access_mode(READ_CONTROL | WRITE_DAC)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let handle = file_handle.as_raw_handle() as *mut std::ffi::c_void;

    let mut descriptor: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut size = 0u32;
    let converted = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            &mut size,
        )
    };
    if converted == 0 {
        return Err(std::io::Error::last_os_error());
    }

    // The DACL lives inside the descriptor. Locate it through GetSecurityDescriptorDacl.
    unsafe extern "system" {
        fn GetSecurityDescriptorDacl(
            security_descriptor: *mut std::ffi::c_void,
            dacl_present: *mut i32,
            dacl: *mut *mut Acl,
            dacl_defaulted: *mut i32,
        ) -> i32;
    }
    let mut present = 0;
    let mut dacl: *mut Acl = std::ptr::null_mut();
    let mut defaulted = 0;
    let parsed =
        unsafe { GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) };
    if parsed == 0 || present == 0 {
        unsafe { LocalFree(descriptor) };
        return Err(std::io::Error::last_os_error());
    }

    // SE_FILE_OBJECT = 1
    let status = unsafe {
        SetSecurityInfo(
            handle,
            1,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null_mut(),
        )
    };
    unsafe { LocalFree(descriptor) };
    if status != 0 {
        return Err(std::io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
}

/// Exercise the destination's no-replace rename on empty directories before a
/// long clone. The probe itself is rolled back; only an unsupported filesystem
/// or rename API produces an error.
fn probe_no_replace_support(parent: &Path) -> Result<(), String> {
    let probe_source = create_clone_staging_dir(parent)?;
    let probe_target = parent.join(format!(
        ".rednow-probe-target-{}-{}",
        std::process::id(),
        CLONE_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = rename_without_replacement(&probe_source, &probe_target);
    match result {
        Ok(()) => {
            let _ = fs::remove_dir(&probe_target);
            Ok(())
        }
        Err(error) => {
            let _ = fs::remove_dir(&probe_source);
            Err(format!(
                "This destination cannot install a clone without replacing existing files: {}",
                error
            ))
        }
    }
}

fn create_clone_staging_dir(parent: &Path) -> Result<PathBuf, String> {
    for _ in 0..32 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let counter = CLONE_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let staging = parent.join(format!(
            ".rednow-clone-{}-{nanos}-{counter}",
            std::process::id()
        ));
        match create_private_directory(&staging) {
            Ok(()) => return Ok(staging),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err("Could not create a temporary clone directory".to_string()),
        }
    }
    Err("Could not allocate a unique temporary clone directory".to_string())
}

fn clone_into_unique_staging(url: &str, parent: &Path, name: &str) -> Result<PathBuf, String> {
    let target = parent.join(name);
    if path_entry_exists(&target) {
        return Err(format!("Target already exists: {}", target.display()));
    }

    // Discover an unsupported no-replace rename before transferring data: a
    // failure after a full clone would delete all the downloaded work.
    probe_no_replace_support(parent)?;

    let staging_root = create_clone_staging_dir(parent)?;
    let staged_repo = staging_root.join("repository");
    let result = (|| {
        let output = std::process::Command::new("git")
            .args(["clone", "--"])
            .arg(url)
            .arg(&staged_repo)
            .output()
            .map_err(|_| "Failed to run git clone".to_string())?;
        if !output.status.success() {
            return Err("Clone failed; repository data was not installed".to_string());
        }

        rename_without_replacement(&staged_repo, &target).map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                format!("Target already exists: {}", target.display())
            } else {
                "Could not safely install the cloned repository".to_string()
            }
        })?;
        Ok(target.clone())
    })();

    // The staging directory was created exclusively by this call. Never clean
    // up the destination: another process may have created it after preflight.
    let _ = fs::remove_dir_all(&staging_root);
    result
}

#[cfg(target_os = "linux")]
fn rename_without_replacement(source: &Path, target: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::raw::{c_char, c_int, c_uint};
    use std::os::unix::ffi::OsStrExt;

    const AT_FDCWD: c_int = -100;
    const RENAME_NOREPLACE: c_uint = 1;
    unsafe extern "C" {
        fn renameat2(
            olddirfd: c_int,
            oldpath: *const c_char,
            newdirfd: c_int,
            newpath: *const c_char,
            flags: c_uint,
        ) -> c_int;
    }

    let source = CString::new(source.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let target = CString::new(target.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    // RENAME_NOREPLACE is atomic: a concurrent destination is never replaced.
    let result = unsafe {
        renameat2(
            AT_FDCWD,
            source.as_ptr(),
            AT_FDCWD,
            target.as_ptr(),
            RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(target_os = "macos")]
fn rename_without_replacement(source: &Path, target: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::raw::{c_char, c_int, c_uint};
    use std::os::unix::ffi::OsStrExt;

    const RENAME_EXCL: c_uint = 0x0000_0004;
    unsafe extern "C" {
        fn renamex_np(oldpath: *const c_char, newpath: *const c_char, flags: c_uint) -> c_int;
    }

    let source = CString::new(source.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let target = CString::new(target.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let result = unsafe { renamex_np(source.as_ptr(), target.as_ptr(), RENAME_EXCL) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn rename_without_replacement(source: &Path, target: &Path) -> std::io::Result<()> {
    // std::fs::rename passes MOVEFILE_REPLACE_EXISTING, which can replace an
    // empty directory on FileRenameInfoEx-capable systems. Call MoveFileExW
    // without that flag so a destination created after preflight fails
    // instead of being silently replaced.
    const MOVEFILE_WRITE_THROUGH: u32 = 0x0000_0008;
    unsafe extern "system" {
        fn MoveFileExW(
            existing_file_name: *const u16,
            new_file_name: *const u16,
            flags: u32,
        ) -> i32;
    }

    use std::os::windows::ffi::OsStrExt;
    let source: Vec<u16> = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let target: Vec<u16> = target
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let result = unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), MOVEFILE_WRITE_THROUGH) };
    if result != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn rename_without_replacement(_source: &Path, _target: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

#[cfg(test)]
mod clone_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            loop {
                let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir()
                    .join(format!("rednow-clone-test-{}-{id}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("failed to create test directory: {error}"),
                }
            }
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn git(repo: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn clone_installs_a_local_repository_from_staging() {
        let parent = TestDir::new();
        let source = parent.0.join("source");
        fs::create_dir(&source).unwrap();
        git(&source, &["init", "-q"]);
        git(&source, &["config", "user.name", "Rednow Tests"]);
        git(
            &source,
            &["config", "user.email", "rednow-tests@example.invalid"],
        );
        fs::write(source.join("README.md"), "local clone test\n").unwrap();
        git(&source, &["add", "--", "README.md"]);
        git(&source, &["commit", "-qm", "initial"]);

        let target =
            clone_into_unique_staging(source.to_str().unwrap(), &parent.0, "cloned").unwrap();

        assert_eq!(target, parent.0.join("cloned"));
        assert_eq!(
            fs::read_to_string(target.join("README.md")).unwrap(),
            "local clone test\n"
        );
        assert!(!fs::read_dir(&parent.0).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".rednow-clone-")
        }));
    }

    #[test]
    fn failed_clone_cleans_only_its_staging_directory() {
        let parent = TestDir::new();
        let sentinel = parent.0.join("keep-me.txt");
        fs::write(&sentinel, "untouched").unwrap();

        let error = clone_into_unique_staging(
            "/a/path/that/does/not/exist/rednow-clone-test.git",
            &parent.0,
            "rednow-clone-test",
        )
        .unwrap_err();

        assert!(error.contains("Clone failed"));
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "untouched");
        let remaining: Vec<_> = fs::read_dir(&parent.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(remaining, vec![sentinel.file_name().unwrap()]);
    }

    #[test]
    fn concurrent_target_collision_is_never_replaced_or_removed() {
        let parent = TestDir::new();
        let staging_root = create_clone_staging_dir(&parent.0).unwrap();
        let staged_repo = staging_root.join("repository");
        fs::create_dir(&staged_repo).unwrap();
        fs::write(staged_repo.join("cloned.txt"), "clone").unwrap();

        let target = parent.0.join("repo");
        fs::create_dir(&target).unwrap();
        let sentinel = target.join("owned-by-other-process.txt");
        fs::write(&sentinel, "preserve").unwrap();

        let error = rename_without_replacement(&staged_repo, &target).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "preserve");
        assert!(staged_repo.join("cloned.txt").exists());
        fs::remove_dir_all(&staging_root).unwrap();
    }

    #[test]
    fn empty_destination_created_concurrently_is_not_replaced() {
        let parent = TestDir::new();
        let staging_root = create_clone_staging_dir(&parent.0).unwrap();
        let staged_repo = staging_root.join("repository");
        fs::create_dir(&staged_repo).unwrap();

        let target = parent.0.join("repo");
        fs::create_dir(&target).unwrap();

        // An empty destination must fail the same way a nonempty one does on
        // every platform; replacement of even an empty directory is data loss.
        let error = rename_without_replacement(&staged_repo, &target).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(target.is_dir());
        assert!(staged_repo.is_dir());
        fs::remove_dir_all(&staging_root).unwrap();
    }

    #[test]
    fn destination_support_is_probed_and_rolled_back() {
        let parent = TestDir::new();
        probe_no_replace_support(&parent.0).unwrap();
        let leftovers: Vec<_> = fs::read_dir(&parent.0)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name())
            .collect();
        assert!(
            leftovers.is_empty(),
            "probe must not leave files behind: {:?}",
            leftovers
        );
    }
}
