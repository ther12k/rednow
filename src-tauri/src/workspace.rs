use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static CLONE_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static SAVE_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static SAVE_LOCK: Mutex<()> = Mutex::new(());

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

fn workspace_root(path: &str) -> Result<PathBuf, String> {
    let root =
        fs::canonicalize(path).map_err(|e| format!("Cannot open workspace {}: {}", path, e))?;
    if !root.is_dir() {
        return Err(format!("Workspace is not a directory: {}", path));
    }
    fs::read_dir(&root).map_err(|e| format!("Cannot read workspace {}: {}", path, e))?;
    Ok(root)
}

// Windows canonicalization uses extended-length paths, which many CLI tools do
// not accept. Keep their normal absolute spelling when passing the root to UI.
fn workspace_display_path(path: &Path) -> String {
    let value = path.to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        if let Some(unc) = value.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{}", unc);
        }
        if let Some(normal) = value.strip_prefix(r"\\?\") {
            return normal.to_string();
        }
    }
    value
}

fn resolved_file_token(path: &Path) -> Result<String, String> {
    path.to_str()
        .ok_or("Cannot edit a file whose resolved path is not valid Unicode")?;
    Ok(workspace_display_path(path))
}

fn existing_workspace_file(root: &Path, path: &Path) -> Result<PathBuf, String> {
    let candidate = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    let resolved = fs::canonicalize(&candidate)
        .map_err(|e| format!("Cannot access file {}: {}", candidate.display(), e))?;
    if !resolved.starts_with(root) || !resolved.is_file() {
        return Err(format!(
            "File is not inside the workspace: {}",
            candidate.display()
        ));
    }
    Ok(resolved)
}

#[derive(Debug, Serialize)]
pub struct WorkspaceListing {
    path: String,
    files: Vec<FileEntry>,
}

#[tauri::command(async)]
pub fn open_workspace(
    db: tauri::State<crate::db::DbState>,
    root: String,
    max_depth: Option<usize>,
) -> Result<WorkspaceListing, String> {
    let path = workspace_root(&root)?;
    let display_path = workspace_display_path(&path);
    if path.to_str().is_some() {
        crate::db::migrate_workspace_history(&db, &path, &display_path)?;
    }
    Ok(WorkspaceListing {
        path: display_path,
        files: scan_dir(&path, 0, max_depth.unwrap_or(4)),
    })
}

#[tauri::command]
pub fn list_files(root: String, max_depth: Option<usize>) -> Result<Vec<FileEntry>, String> {
    let path = workspace_root(&root)?;
    Ok(scan_dir(&path, 0, max_depth.unwrap_or(4)))
}

#[tauri::command]
pub fn read_file_content(path: String) -> Result<String, String> {
    fs::read_to_string(&path).map_err(|e| format!("Failed to read file {}: {}", path, e))
}

#[derive(Debug, Serialize)]
pub struct WorkspaceFile {
    content: String,
    resolved_path: String,
}

#[tauri::command]
pub fn read_workspace_file(workspace: String, path: String) -> Result<WorkspaceFile, String> {
    let root = workspace_root(&workspace)?;
    let file = existing_workspace_file(&root, Path::new(&path))?;
    let resolved_path = resolved_file_token(&file)?;
    let content =
        fs::read_to_string(&file).map_err(|e| format!("Failed to read file {}: {}", path, e))?;
    Ok(WorkspaceFile {
        content,
        resolved_path,
    })
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum FileSaveResult {
    Saved,
    Conflict { current_content: String },
}

struct TemporarySave(Option<PathBuf>);

impl Drop for TemporarySave {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

fn prepare_temporary_save(parent: &Path) -> Result<(fs::File, TemporarySave), String> {
    for _ in 0..100 {
        let id = SAVE_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(".rednow-save-{}-{}.tmp", std::process::id(), id));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => return Ok((file, TemporarySave(Some(path)))),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("Cannot create temporary save file: {}", error)),
        }
    }
    Err("Cannot allocate a temporary save file".to_string())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
type ExtendedAttributes = Option<std::collections::BTreeMap<std::ffi::OsString, Vec<u8>>>;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn filesystem_lacks_xattrs(error: &std::io::Error) -> bool {
    error
        .raw_os_error()
        .is_some_and(|code| code == libc::ENOTSUP || code == libc::EOPNOTSUPP)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_xattr_data(
    mut read: impl FnMut(*mut libc::c_void, usize) -> libc::ssize_t,
) -> std::io::Result<Vec<u8>> {
    for _ in 0..4 {
        let size = read(std::ptr::null_mut(), 0);
        if size < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let size = size as usize;
        if size > 16 * 1024 * 1024 {
            return Err(std::io::Error::other(
                "Extended attribute data exceeds the 16 MiB save limit",
            ));
        }
        if size == 0 {
            return Ok(Vec::new());
        }
        let mut data = vec![0; size];
        let count = read(data.as_mut_ptr().cast(), data.len());
        if count >= 0 && (count as usize) <= data.len() {
            data.truncate(count as usize);
            return Ok(data);
        }
        if count >= 0 {
            return Err(std::io::Error::other("Invalid extended attribute size"));
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ERANGE) {
            return Err(error);
        }
    }
    Err(std::io::Error::other(
        "Extended attributes changed repeatedly",
    ))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn xattr_name(name: &std::ffi::OsStr) -> std::io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(name.as_bytes()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "Invalid attribute name")
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn get_extended_attribute(file: &fs::File, name: &std::ffi::OsStr) -> std::io::Result<Vec<u8>> {
    use std::os::fd::AsRawFd;
    let name = xattr_name(name)?;
    read_xattr_data(|buffer, size| {
        // SAFETY: the file and name remain valid, and buffer is null for a size
        // query or points to size writable bytes for the duration of the call.
        unsafe {
            #[cfg(target_os = "linux")]
            {
                libc::fgetxattr(file.as_raw_fd(), name.as_ptr(), buffer, size)
            }
            #[cfg(target_os = "macos")]
            {
                libc::fgetxattr(file.as_raw_fd(), name.as_ptr(), buffer, size, 0, 0)
            }
        }
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn set_extended_attribute(
    file: &fs::File,
    name: &std::ffi::OsStr,
    value: &[u8],
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let name = xattr_name(name)?;
    // SAFETY: the file, name, and value are valid for the duration of the call.
    let result = unsafe {
        #[cfg(target_os = "linux")]
        {
            libc::fsetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        }
        #[cfg(target_os = "macos")]
        {
            libc::fsetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                0,
            )
        }
    };
    if result < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn remove_extended_attribute(file: &fs::File, name: &std::ffi::OsStr) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let name = xattr_name(name)?;
    // SAFETY: the file and name are valid for the duration of the call.
    let result = unsafe {
        #[cfg(target_os = "linux")]
        {
            libc::fremovexattr(file.as_raw_fd(), name.as_ptr())
        }
        #[cfg(target_os = "macos")]
        {
            libc::fremovexattr(file.as_raw_fd(), name.as_ptr(), 0)
        }
    };
    if result < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn extended_attributes(file: &fs::File) -> Result<ExtendedAttributes, String> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStringExt;
    let names = read_xattr_data(|buffer, size| {
        // SAFETY: the file remains valid and buffer is null for a size query or
        // points to size writable bytes for the duration of the call.
        unsafe {
            #[cfg(target_os = "linux")]
            {
                libc::flistxattr(file.as_raw_fd(), buffer.cast(), size)
            }
            #[cfg(target_os = "macos")]
            {
                libc::flistxattr(file.as_raw_fd(), buffer.cast(), size, 0)
            }
        }
    });
    let names = match names {
        Ok(names) => names,
        Err(error) if filesystem_lacks_xattrs(&error) => return Ok(None),
        Err(error) => return Err(format!("Cannot inspect extended attributes: {}", error)),
    };
    if !names.is_empty() && names.last() != Some(&0) {
        return Err("Invalid extended attribute list".to_string());
    }
    let mut attributes = std::collections::BTreeMap::new();
    for name in names
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let name = std::ffi::OsString::from_vec(name.to_vec());
        let value = get_extended_attribute(file, &name)
            .map_err(|error| format!("Cannot read extended attribute {:?}: {}", name, error))?;
        attributes.insert(name, value);
    }
    Ok(Some(attributes))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn preserve_extended_attributes(
    source: &fs::File,
    temporary: &fs::File,
) -> Result<ExtendedAttributes, String> {
    let original = extended_attributes(source)?;
    let inherited = extended_attributes(temporary)?;
    match (&original, &inherited) {
        (None, None) => return Ok(original),
        (Some(original), Some(inherited)) => {
            for name in inherited
                .keys()
                .filter(|name| !original.contains_key(*name))
            {
                remove_extended_attribute(temporary, name).map_err(|error| {
                    format!(
                        "Cannot remove inherited extended attribute {:?}: {}",
                        name, error
                    )
                })?;
            }
            for (name, value) in original {
                if inherited.get(name) != Some(value) {
                    set_extended_attribute(temporary, name, value).map_err(|error| {
                        format!("Cannot preserve extended attribute {:?}: {}", name, error)
                    })?;
                }
            }
        }
        _ => return Err("Cannot preserve extended attributes across filesystems".to_string()),
    }
    if extended_attributes(temporary)? != original {
        return Err("Extended attributes could not be preserved".to_string());
    }
    Ok(original)
}

#[tauri::command]
pub fn write_file_content(
    workspace: String,
    path: String,
    content: String,
    expected_content: String,
    expected_resolved_path: String,
) -> Result<FileSaveResult, String> {
    let _guard = SAVE_LOCK
        .lock()
        .map_err(|_| "File save lock is unavailable")?;
    let root = workspace_root(&workspace)?;
    let file = existing_workspace_file(&root, Path::new(&path))?;
    if resolved_file_token(&file)? != expected_resolved_path {
        return Err("File target changed since opening; copy your edits and reopen it".to_string());
    }
    let mut source = fs::File::open(&file).map_err(|e| format!("Cannot read {}: {}", path, e))?;
    let mut current = String::new();
    source
        .read_to_string(&mut current)
        .map_err(|e| format!("Cannot read {}: {}", path, e))?;
    if current != expected_content {
        return Ok(FileSaveResult::Conflict {
            current_content: current,
        });
    }

    // Do not bypass a read-only file merely because its directory is writable.
    OpenOptions::new()
        .write(true)
        .open(&file)
        .map_err(|e| format!("Cannot write {}: {}", path, e))?;
    let metadata = source.metadata().map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() > 1 {
            return Err("Cannot atomically save a file with multiple hard links".to_string());
        }
    }
    let permissions = metadata.permissions();
    let parent = file.parent().ok_or("File has no parent directory")?;
    let (mut temporary, mut temporary_path) = prepare_temporary_save(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let temporary_metadata = temporary.metadata().map_err(|e| e.to_string())?;
        if metadata.uid() != temporary_metadata.uid() || metadata.gid() != temporary_metadata.gid()
        {
            return Err("Cannot atomically save without changing file ownership".to_string());
        }
    }
    temporary
        .write_all(content.as_bytes())
        .map_err(|e| format!("Cannot write temporary file: {}", e))?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let original_attributes = preserve_extended_attributes(&source, &temporary)?;
    temporary
        .set_permissions(permissions)
        .map_err(|e| format!("Cannot preserve file permissions: {}", e))?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if extended_attributes(&temporary)? != original_attributes {
        return Err("File permissions changed the preserved extended attributes".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let temporary_metadata = temporary.metadata().map_err(|e| e.to_string())?;
        if temporary_metadata.mode() & 0o7777 != metadata.mode() & 0o7777 {
            return Err("Cannot preserve file permissions".to_string());
        }
    }
    temporary
        .sync_all()
        .map_err(|e| format!("Cannot sync temporary file: {}", e))?;
    drop(temporary);

    // Recheck after writing the temporary file. This detects changes made
    // during preparation, although another process can still race the rename.
    if existing_workspace_file(&root, Path::new(&path))? != file {
        return Err("File path changed while saving; save again after reviewing it".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let current_metadata = fs::metadata(&file).map_err(|e| e.to_string())?;
        if current_metadata.dev() != metadata.dev()
            || current_metadata.ino() != metadata.ino()
            || current_metadata.uid() != metadata.uid()
            || current_metadata.gid() != metadata.gid()
            || current_metadata.nlink() != metadata.nlink()
            || current_metadata.mode() != metadata.mode()
        {
            return Err("File identity or permissions changed while saving; reopen it".to_string());
        }
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if extended_attributes(&source)? != original_attributes {
        return Err("File extended attributes changed while saving; save again".to_string());
    }
    let current = fs::read_to_string(&file).map_err(|e| format!("Cannot read {}: {}", path, e))?;
    if current != expected_content {
        return Ok(FileSaveResult::Conflict {
            current_content: current,
        });
    }
    let temp_file = temporary_path
        .0
        .as_ref()
        .ok_or("Temporary save file is unavailable")?;
    fs::rename(temp_file, &file).map_err(|e| format!("Cannot replace {}: {}", path, e))?;
    temporary_path.0 = None;
    Ok(FileSaveResult::Saved)
}

#[tauri::command]
pub fn create_file_or_dir(workspace: String, path: String, is_dir: bool) -> Result<String, String> {
    let root = workspace_root(&workspace)?;
    let relative = Path::new(&path);
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
    {
        return Err("Enter a relative path inside the workspace".to_string());
    }
    let target = root.join(relative);
    let parent = target.parent().ok_or("Entry has no parent directory")?;
    let parent = fs::canonicalize(parent)
        .map_err(|e| format!("Parent directory does not exist or is inaccessible: {}", e))?;
    if !parent.starts_with(&root) || !parent.is_dir() {
        return Err("Parent directory is not inside the workspace".to_string());
    }
    let name = target.file_name().ok_or("Entry has no name")?;
    let target = parent.join(name);
    if is_dir {
        fs::create_dir(&target).map_err(|e| format!("Cannot create directory: {}", e))?;
    } else {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|e| format!("Cannot create file: {}", e))?;
    }
    Ok(workspace_display_path(&target))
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

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    mod xattr {
        use std::ffi::OsStr;
        use std::fs::File;
        use std::io;
        use std::path::Path;

        pub fn set(path: &Path, name: &str, value: &[u8]) -> io::Result<()> {
            super::set_extended_attribute(&File::open(path)?, OsStr::new(name), value)
        }

        pub fn get(path: &Path, name: &str) -> io::Result<Option<Vec<u8>>> {
            let file = File::open(path)?;
            match super::get_extended_attribute(&file, OsStr::new(name)) {
                Ok(value) => Ok(Some(value)),
                #[cfg(target_os = "linux")]
                Err(error) if error.raw_os_error() == Some(libc::ENODATA) => Ok(None),
                #[cfg(target_os = "macos")]
                Err(error) if error.raw_os_error() == Some(libc::ENOATTR) => Ok(None),
                Err(error) => Err(error),
            }
        }
    }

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

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    fn resolved(path: &Path) -> String {
        workspace_display_path(&fs::canonicalize(path).unwrap())
    }

    #[test]
    fn opening_a_file_as_a_workspace_is_rejected() {
        let workspace = TestDir::new();
        let file = workspace.0.join("file.txt");
        fs::write(&file, "keep").unwrap();
        assert!(workspace_root(&text(&file)).is_err());
    }

    #[test]
    fn creating_an_existing_file_never_truncates_it() {
        let workspace = TestDir::new();
        let file = workspace.0.join("file.txt");
        fs::write(&file, "important data").unwrap();
        assert!(create_file_or_dir(text(&workspace.0), "file.txt".into(), false).is_err());
        assert_eq!(fs::read_to_string(file).unwrap(), "important data");
    }

    #[test]
    fn creating_an_entry_rejects_traversal_and_missing_parents() {
        let workspace = TestDir::new();
        assert!(create_file_or_dir(text(&workspace.0), "../outside".into(), false).is_err());
        assert!(create_file_or_dir(text(&workspace.0), "missing/file".into(), false).is_err());
        assert!(!workspace.0.join("missing").exists());
    }

    #[test]
    fn saving_a_changed_file_requires_a_new_confirmation() {
        let workspace = TestDir::new();
        let file = workspace.0.join("file.txt");
        fs::write(&file, "agent's changes").unwrap();
        let result = write_file_content(
            text(&workspace.0),
            text(&file),
            "editor's changes".into(),
            "original".into(),
            resolved(&file),
        )
        .unwrap();
        assert_eq!(
            result,
            FileSaveResult::Conflict {
                current_content: "agent's changes".into()
            }
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "agent's changes");

        let result = write_file_content(
            text(&workspace.0),
            text(&file),
            "editor's changes".into(),
            "agent's changes".into(),
            resolved(&file),
        )
        .unwrap();
        assert_eq!(result, FileSaveResult::Saved);
        assert_eq!(fs::read_to_string(&file).unwrap(), "editor's changes");
        assert!(!fs::read_dir(&workspace.0).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".rednow-save-")
        }));
    }

    #[test]
    fn saving_a_deleted_or_external_file_is_rejected() {
        let workspace = TestDir::new();
        let outside = TestDir::new();
        let file = outside.0.join("outside.txt");
        fs::write(&file, "keep").unwrap();
        assert!(
            write_file_content(
                text(&workspace.0),
                text(&file),
                "replace".into(),
                "keep".into(),
                resolved(&file)
            )
            .is_err()
        );
        let missing = workspace.0.join("deleted.txt");
        assert!(
            write_file_content(
                text(&workspace.0),
                text(&missing),
                "replace".into(),
                "old".into(),
                text(&missing)
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(file).unwrap(), "keep");
        assert!(!missing.exists());
    }

    #[cfg(unix)]
    #[test]
    fn file_operations_reject_symlinks_outside_the_workspace() {
        use std::os::unix::fs::symlink;
        let workspace = TestDir::new();
        let outside = TestDir::new();
        let file = outside.0.join("outside.txt");
        fs::write(&file, "keep").unwrap();
        symlink(&file, workspace.0.join("file-link")).unwrap();
        symlink(&outside.0, workspace.0.join("dir-link")).unwrap();
        assert!(
            read_workspace_file(text(&workspace.0), text(&workspace.0.join("file-link"))).is_err()
        );
        assert!(create_file_or_dir(text(&workspace.0), "dir-link/new.txt".into(), false).is_err());
        assert!(!outside.0.join("new.txt").exists());
        assert_eq!(fs::read_to_string(file).unwrap(), "keep");
    }

    #[cfg(unix)]
    #[test]
    fn saving_retargeted_symlink_does_not_overwrite_the_new_target() {
        use std::os::unix::fs::symlink;
        let workspace = TestDir::new();
        let original = workspace.0.join("original.txt");
        let other = workspace.0.join("other.txt");
        let link = workspace.0.join("link.txt");
        fs::write(&original, "same").unwrap();
        fs::write(&other, "same").unwrap();
        symlink(&original, &link).unwrap();
        let opened = read_workspace_file(text(&workspace.0), text(&link)).unwrap();
        fs::remove_file(&link).unwrap();
        symlink(&other, &link).unwrap();

        let result = write_file_content(
            text(&workspace.0),
            text(&link),
            "edited".into(),
            opened.content,
            opened.resolved_path,
        );
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(original).unwrap(), "same");
        assert_eq!(fs::read_to_string(other).unwrap(), "same");
    }

    #[cfg(unix)]
    #[test]
    fn non_unicode_symlink_targets_are_not_opened_or_overwritten() {
        use std::os::unix::ffi::OsStringExt;
        use std::os::unix::fs::symlink;
        let workspace = TestDir::new();
        let original = workspace.0.join("original.txt");
        let invalid = workspace
            .0
            .join(std::ffi::OsString::from_vec(b"target-\xff".to_vec()));
        let link = workspace.0.join("link.txt");
        fs::write(&original, "same").unwrap();
        fs::write(&invalid, "same").unwrap();
        symlink(&original, &link).unwrap();
        let opened = read_workspace_file(text(&workspace.0), text(&link)).unwrap();
        fs::remove_file(&link).unwrap();
        symlink(&invalid, &link).unwrap();

        assert!(read_workspace_file(text(&workspace.0), text(&link)).is_err());
        assert!(
            write_file_content(
                text(&workspace.0),
                text(&link),
                "edited".into(),
                opened.content,
                opened.resolved_path,
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(original).unwrap(), "same");
        assert_eq!(fs::read_to_string(invalid).unwrap(), "same");
    }

    #[cfg(unix)]
    #[test]
    fn atomic_save_does_not_break_hard_links() {
        let workspace = TestDir::new();
        let file = workspace.0.join("original.txt");
        let link = workspace.0.join("link.txt");
        fs::write(&file, "old").unwrap();
        fs::hard_link(&file, &link).unwrap();
        assert!(
            write_file_content(
                text(&workspace.0),
                text(&file),
                "new".into(),
                "old".into(),
                resolved(&file),
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(file).unwrap(), "old");
        assert_eq!(fs::read_to_string(link).unwrap(), "old");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn unavailable_xattr_syscall_is_not_treated_as_an_unsupported_filesystem() {
        assert!(!filesystem_lacks_xattrs(
            &std::io::Error::from_raw_os_error(libc::ENOSYS)
        ));
        assert!(filesystem_lacks_xattrs(&std::io::Error::from_raw_os_error(
            libc::ENOTSUP
        )));
        assert!(filesystem_lacks_xattrs(&std::io::Error::from_raw_os_error(
            libc::EOPNOTSUPP
        )));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn oversized_extended_attributes_fail_without_allocating() {
        let error = read_xattr_data(|_, _| 16 * 1024 * 1024 + 1).unwrap_err();
        assert!(error.to_string().contains("16 MiB"));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn atomic_save_preserves_extended_attributes() {
        let workspace = TestDir::new();
        let file = workspace.0.join("file.txt");
        fs::write(&file, "old").unwrap();
        if let Err(error) = xattr::set(&file, "user.rednow-test", b"metadata") {
            if filesystem_lacks_xattrs(&error) {
                return;
            }
            panic!("Cannot set test extended attribute: {}", error);
        }
        assert_eq!(
            write_file_content(
                text(&workspace.0),
                text(&file),
                "new".into(),
                "old".into(),
                resolved(&file),
            )
            .unwrap(),
            FileSaveResult::Saved
        );
        assert_eq!(
            xattr::get(&file, "user.rednow-test").unwrap(),
            Some(b"metadata".to_vec())
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn atomic_save_preserves_posix_access_acl() {
        use std::os::unix::fs::PermissionsExt;
        let workspace = TestDir::new();
        let file = workspace.0.join("acl.txt");
        fs::write(&file, "old").unwrap();
        let mut acl = 2u32.to_le_bytes().to_vec();
        for (tag, permissions, id) in [
            (1u16, 6u16, u32::MAX),
            (2, 4, 12345),
            (4, 4, u32::MAX),
            (16, 4, u32::MAX),
            (32, 0, u32::MAX),
        ] {
            acl.extend_from_slice(&tag.to_le_bytes());
            acl.extend_from_slice(&permissions.to_le_bytes());
            acl.extend_from_slice(&id.to_le_bytes());
        }
        if let Err(error) = xattr::set(&file, "system.posix_acl_access", &acl) {
            if filesystem_lacks_xattrs(&error) {
                return;
            }
            panic!("Cannot set test ACL: {}", error);
        }
        let mode = fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(
            write_file_content(
                text(&workspace.0),
                text(&file),
                "new".into(),
                "old".into(),
                resolved(&file),
            )
            .unwrap(),
            FileSaveResult::Saved
        );
        assert_eq!(
            xattr::get(&file, "system.posix_acl_access").unwrap(),
            Some(acl)
        );
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode(), mode);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn save_metadata_removes_inherited_extra_attributes() {
        let workspace = TestDir::new();
        let original_path = workspace.0.join("original.txt");
        let temporary_path = workspace.0.join("temporary.txt");
        fs::write(&original_path, "old").unwrap();
        fs::write(&temporary_path, "new").unwrap();
        if let Err(error) = xattr::set(&original_path, "user.original", b"keep") {
            if filesystem_lacks_xattrs(&error) {
                return;
            }
            panic!("Cannot set test extended attribute: {}", error);
        }
        xattr::set(&temporary_path, "user.extra", b"remove").unwrap();
        let original = fs::File::open(&original_path).unwrap();
        let temporary = fs::File::open(&temporary_path).unwrap();
        preserve_extended_attributes(&original, &temporary).unwrap();
        assert_eq!(
            xattr::get(&temporary_path, "user.original").unwrap(),
            Some(b"keep".to_vec())
        );
        assert_eq!(xattr::get(&temporary_path, "user.extra").unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_save_preserves_permissions_and_internal_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let workspace = TestDir::new();
        let file = workspace.0.join("script.sh");
        let link = workspace.0.join("link.sh");
        fs::write(&file, "old").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o750)).unwrap();
        symlink(&file, &link).unwrap();
        assert_eq!(
            write_file_content(
                text(&workspace.0),
                text(&link),
                "new".into(),
                "old".into(),
                resolved(&file),
            )
            .unwrap(),
            FileSaveResult::Saved
        );
        assert!(fs::symlink_metadata(link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
        assert_eq!(
            fs::metadata(file).unwrap().permissions().mode() & 0o777,
            0o750
        );
    }
}
