mod agent;
mod bleed;
mod craft;
mod db;
mod design_scratch;
mod devserver;
mod git;
mod github;
mod system;
mod terminal;
mod workspace;
mod worktree;

use agent::AgentState;
use craft::CraftState;
use devserver::DevServerState;
use git::GitWatchState;
use tauri::Manager;
use terminal::TerminalState;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let db_state = db::init_db().expect("failed to initialize sqlite database");

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(bleed::plugin())
        .manage(bleed::Bleed::from_env())
        .manage(db_state)
        .manage(TerminalState::default())
        .manage(GitWatchState::default())
        .manage(AgentState::default())
        .manage(DevServerState::default())
        .manage(CraftState::default())
        .setup(|app| {
            if cfg!(debug_assertions) {
                app.handle().plugin(
                    tauri_plugin_log::Builder::default()
                        .level(log::LevelFilter::Info)
                        .build(),
                )?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            // Workspace commands
            workspace::open_workspace,
            workspace::list_files,
            workspace::read_file_content,
            workspace::read_workspace_file,
            workspace::write_file_content,
            workspace::create_file_or_dir,
            workspace::delete_entry,
            workspace::clone_repository,
            // System commands (reveal + notifications)
            system::reveal_in_file_manager,
            system::show_system_notification,
            // Git commands
            git::get_git_status,
            git::get_git_diff,
            git::git_list_branches,
            git::git_get_log,
            // GitHub (read-only, via gh)
            github::gh_status,
            github::gh_repo_view,
            github::gh_list_prs,
            github::gh_publish_repo,
            // Git status watching
            git::watch_git_status,
            git::unwatch_git_status,
            // Worktree commands
            worktree::list_worktrees,
            worktree::list_secret_candidates,
            worktree::create_worktree,
            worktree::remove_worktree,
            worktree::revert_worktree_changes,
            worktree::rename_worktree_branch,
            worktree::sync_worktree,
            // Dev Server & Preview commands
            devserver::detect_dev_servers,
            devserver::start_dev_server,
            devserver::stop_dev_server,
            devserver::get_dev_server_logs,
            devserver::get_dev_server_snapshot,
            devserver::list_dev_server_snapshots,
            devserver::open_external_url,
            // Terminal PTY commands
            terminal::pty_spawn,
            terminal::pty_write,
            terminal::pty_resize,
            terminal::pty_kill,
            terminal::list_pty_sessions,
            terminal::get_pty_output_cursor,
            terminal::get_pty_snapshot,
            // Agent commands
            agent::detect_agent_providers,
            agent::list_agent_models,
            agent::agent_run_prompt,
            agent::agent_get_runtime_state,
            agent::agent_cancel,
            agent::agent_respond_approval,
            // Craft Anything RE engine commands
            craft::detect_craft_anything,
            craft::craft_tool_run,
            craft::craft_tool_stop,
            craft::craft_runtime_snapshot,
            craft::craft_list_commands,
            craft::preview_capture,
            craft::cancel_preview_capture,
            // Database commands
            db::db_list_conversations,
            db::db_create_conversation,
            db::db_get_messages,
            db::db_save_message,
            db::db_delete_conversation,
            db::db_get_setting,
            db::db_set_setting,
            db::db_get_review_setting,
            db::db_compare_and_swap_review_setting,
            db::db_get_recent_workspaces,
            db::db_record_workspace,
            db::db_get_agent_session,
            db::db_set_agent_session,
            db::db_get_approval_policy,
            db::db_set_approval_policy,
            db::db_list_approval_policies,
            // Workspace memory notes
            db::memory_list_notes,
            db::memory_create_note,
            db::memory_update_note,
            db::memory_delete_note,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                app.state::<bleed::Bleed>().cancel();
                app.state::<AgentState>().shutdown();
                app.state::<CraftState>().shutdown();
                app.state::<DevServerState>().shutdown();
                app.state::<TerminalState>().shutdown();
            }
        });
}
