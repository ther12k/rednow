use std::path::Path;
use std::process::Command;

/// Wonder parity: `wonderDesktop.openWorktreeIn` / `revealThreadRepo` —
/// open the OS file manager at the entry's containing directory.
#[tauri::command]
pub fn reveal_in_file_manager(path: String) -> Result<(), String> {
    // Reveal the containing directory; most managers land on a plain dir fine.
    let target = Path::new(&path);
    let dir = if target.is_dir() {
        target.to_path_buf()
    } else {
        target
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| target.to_path_buf())
    };

    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("explorer");
        c.arg(dir);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(&dir);
        c
    };
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(&dir);
        c
    };

    cmd.spawn()
        .map_err(|e| format!("Failed to reveal {}: {}", dir.display(), e))?;
    Ok(())
}

/// Wonder parity: `wonderDesktop.showSystemNotification` (used for agent-done,
/// mirroring their onAgentCompletionSound attention flow). Shells out to the
/// platform notifier — no plugin dependency, matching Rednow's light core.
#[tauri::command]
pub fn show_system_notification(title: String, body: String) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        Command::new("notify-send")
            .arg(&title)
            .arg(&body)
            .spawn()
            .map_err(|e| format!("notify-send unavailable: {}", e))?;
    }

    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "display notification {:?} with title {:?}",
            body.replace('\\', "\\\\").replace('"', "\\\""),
            title.replace('\\', "\\\\").replace('"', "\\\"")
        );
        Command::new("osascript")
            .arg("-e")
            .arg(&script)
            .spawn()
            .map_err(|e| format!("osascript unavailable: {}", e))?;
    }

    #[cfg(target_os = "windows")]
    {
        // No built-in CLI notifier; skip silently rather than fail the run.
        let _ = (title, body);
    }

    Ok(())
}
