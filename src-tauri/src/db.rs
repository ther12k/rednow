use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct DbState {
    pub conn: Mutex<Connection>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DbConversation {
    pub id: String,
    pub workspace: String,
    pub title: String,
    pub provider: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct DbMessage {
    pub id: String,
    pub conversation_id: String,
    pub sender: String,
    pub content: String,
    pub created_at: i64,
    // Legacy messages have no associated run.
    pub run_id: Option<String>,
    pub run_status: Option<String>,
    pub run_provider: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct DbMessagePage {
    pub(crate) messages: Vec<DbMessage>,
    pub(crate) before: Option<i64>,
}

const MESSAGE_PAGE_SIZE: usize = 60;

fn current_timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn init_db() -> Result<DbState, String> {
    let data_dir = dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rednow");

    fs::create_dir_all(&data_dir).map_err(|e| e.to_string())?;
    let db_path = data_dir.join("rednow.db");

    let conn = Connection::open(&db_path).map_err(|e| format!("Failed to open db: {}", e))?;

    initialize_schema(&conn)?;

    Ok(DbState {
        conn: Mutex::new(conn),
    })
}

// Additive migration: existing conversations and messages are left untouched.
// Back up the database before upgrading and deploy the bundled UI and backend
// together: an older UI still writes its own copies of run messages. On rollback,
// keep the new table (older versions ignore it); recover from a backup rather
// than dropping run records or assuming this migration is reversible.
fn initialize_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS conversations (
            id TEXT PRIMARY KEY,
            workspace TEXT NOT NULL,
            title TEXT NOT NULL,
            provider TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS messages (
            id TEXT PRIMARY KEY,
            conversation_id TEXT NOT NULL,
            sender TEXT NOT NULL,
            content TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS agent_runs (
            run_id TEXT PRIMARY KEY,
            conversation_id TEXT NOT NULL,
            workspace TEXT NOT NULL,
            provider TEXT NOT NULL,
            user_message_id TEXT NOT NULL UNIQUE,
            agent_message_id TEXT NOT NULL UNIQUE,
            status TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE INDEX IF NOT EXISTS agent_runs_conversation_idx
            ON agent_runs(conversation_id);

        CREATE INDEX IF NOT EXISTS messages_conversation_idx
            ON messages(conversation_id);

        CREATE TABLE IF NOT EXISTS agent_output_chunks (
            message_id TEXT NOT NULL,
            byte_offset INTEGER NOT NULL,
            chunk TEXT NOT NULL,
            PRIMARY KEY (message_id, byte_offset)
        ) WITHOUT ROWID;

        CREATE TABLE IF NOT EXISTS recent_workspaces (
            path TEXT PRIMARY KEY,
            last_opened INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS app_settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS agent_sessions (
            conversation_id TEXT PRIMARY KEY,
            provider TEXT NOT NULL,
            session_id TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS approval_policies (
            workspace TEXT NOT NULL,
            kind TEXT NOT NULL,
            decision TEXT NOT NULL,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (workspace, kind)
        );

        CREATE TABLE IF NOT EXISTS memory_notes (
            id TEXT PRIMARY KEY,
            workspace TEXT NOT NULL,
            title TEXT NOT NULL,
            content TEXT NOT NULL,
            tags TEXT NOT NULL DEFAULT '',
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        ",
    )
    .map_err(|e| format!("Failed to initialize database tables: {}", e))
}

pub(crate) fn migrate_workspace_history(
    db: &DbState,
    canonical: &Path,
    workspace: &str,
) -> Result<(), String> {
    let candidates = {
        let conn = db.conn.lock().map_err(|_| "Database lock unavailable")?;
        (|| -> rusqlite::Result<Vec<String>> {
            let mut stmt = conn.prepare(
                "SELECT workspace FROM conversations WHERE workspace <> ?1
                 UNION SELECT workspace FROM agent_runs WHERE workspace <> ?1
                 UNION SELECT workspace FROM memory_notes WHERE workspace <> ?1
                 UNION SELECT path FROM recent_workspaces WHERE path <> ?1",
            )?;
            stmt.query_map([workspace], |row| row.get::<_, String>(0))?
                .collect()
        })()
        .map_err(|error| format!("Could not find workspace history: {error}"))?
    };
    // Verify aliases without holding the database lock during filesystem I/O.
    let aliases: Vec<_> = candidates
        .into_iter()
        .filter(|legacy| fs::canonicalize(legacy).is_ok_and(|path| path == canonical))
        .collect();
    if aliases.is_empty() {
        return Ok(());
    }

    let mut conn = db.conn.lock().map_err(|_| "Database lock unavailable")?;
    (|| -> rusqlite::Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for legacy in aliases {
            // IDs are independent of the workspace key, so existing and legacy
            // rows can coexist. Messages, output chunks and sessions keep their IDs.
            for sql in [
                "UPDATE conversations SET workspace = ?1 WHERE workspace = ?2",
                "UPDATE agent_runs SET workspace = ?1 WHERE workspace = ?2",
                "UPDATE memory_notes SET workspace = ?1 WHERE workspace = ?2",
                "INSERT INTO recent_workspaces (path, last_opened)
                 SELECT ?1, last_opened FROM recent_workspaces WHERE path = ?2
                 ON CONFLICT(path) DO UPDATE SET last_opened = MAX(last_opened, excluded.last_opened)",
                "DELETE FROM recent_workspaces WHERE path = ?2",
            ] {
                tx.execute(sql, params![workspace, legacy])?;
            }
        }
        tx.commit()
    })()
    .map_err(|error| format!("Could not migrate workspace history: {error}"))
}

#[tauri::command]
pub fn db_list_conversations(
    state: tauri::State<DbState>,
    workspace: String,
) -> Result<Vec<DbConversation>, String> {
    list_conversations_inner(&state, &workspace)
}

fn list_conversations_inner(db: &DbState, workspace: &str) -> Result<Vec<DbConversation>, String> {
    let conn = db.conn.lock().map_err(|_| "Database lock unavailable")?;
    let mut stmt = conn
        .prepare(
            "SELECT id, workspace, title, provider, created_at, updated_at
             FROM conversations
             WHERE workspace = ?1
             ORDER BY updated_at DESC",
        )
        .map_err(|e| e.to_string())?;

    let rows = stmt
        .query_map(params![workspace], |row| {
            Ok(DbConversation {
                id: row.get(0)?,
                workspace: row.get(1)?,
                title: row.get(2)?,
                provider: row.get(3)?,
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
            })
        })
        .map_err(|e| e.to_string())?;

    let mut list = Vec::new();
    for row in rows {
        if let Ok(conv) = row {
            list.push(conv);
        }
    }
    Ok(list)
}

#[tauri::command]
pub fn db_create_conversation(
    state: tauri::State<DbState>,
    id: String,
    workspace: String,
    title: String,
    provider: String,
) -> Result<DbConversation, String> {
    let conn = state.conn.lock().unwrap();
    let now = current_timestamp();

    conn.execute(
        "INSERT INTO conversations (id, workspace, title, provider, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
        params![id, workspace, title, provider, now],
    )
    .map_err(|e| e.to_string())?;

    Ok(DbConversation {
        id,
        workspace,
        title,
        provider,
        created_at: now,
        updated_at: now,
    })
}

/// Create both messages and the run record atomically before a worker starts.
/// The session lookup is part of the same transaction, so failure cannot start
/// an unrecorded turn or silently discard the provider's resume state.
pub(crate) fn start_agent_run(
    db: &DbState,
    run_id: &str,
    conversation_id: &str,
    workspace: &str,
    provider: &str,
    prompt: &str,
) -> Result<Option<String>, String> {
    let mut conn = db.conn.lock().map_err(|_| "Database lock unavailable")?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?1 AND workspace = ?2)",
            params![conversation_id, workspace],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if !exists {
        return Err("Conversation does not belong to the selected workspace".to_string());
    }

    let session = tx
        .query_row(
            "SELECT session_id FROM agent_sessions WHERE conversation_id = ?1 AND provider = ?2",
            params![conversation_id, provider],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let now = current_timestamp();
    let user_message_id = format!("run-user-{run_id}");
    let agent_message_id = format!("run-agent-{run_id}");
    tx.execute(
        "INSERT INTO agent_runs (run_id, conversation_id, workspace, provider, user_message_id,
                                 agent_message_id, status, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'running', ?7, ?7)",
        params![
            run_id,
            conversation_id,
            workspace,
            provider,
            user_message_id,
            agent_message_id,
            now
        ],
    )
    .map_err(|e| format!("Failed to start agent run: {e}"))?;
    tx.execute(
        "INSERT INTO messages (id, conversation_id, sender, content, created_at)
         VALUES (?1, ?2, 'user', ?3, ?4), (?5, ?2, 'agent', '', ?4)",
        params![
            user_message_id,
            conversation_id,
            prompt,
            now,
            agent_message_id
        ],
    )
    .map_err(|e| format!("Failed to save agent run messages: {e}"))?;
    tx.execute(
        "UPDATE conversations SET updated_at = ?1 WHERE id = ?2",
        params![now, conversation_id],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(session)
}

/// Persist only the unwritten suffix; run status and output commit together.
pub(crate) fn update_agent_run(
    db: &DbState,
    run_id: &str,
    conversation_id: &str,
    message_id: &str,
    byte_offset: usize,
    suffix: &str,
    status: &str,
) -> Result<(), String> {
    let mut conn = db.conn.lock().map_err(|_| "Database lock unavailable")?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let now = current_timestamp();
    let updated = tx
        .execute(
            "UPDATE agent_runs SET status = ?1, updated_at = ?2
             WHERE run_id = ?3 AND conversation_id = ?4 AND agent_message_id = ?5
             AND EXISTS (SELECT 1 FROM messages WHERE id = ?5 AND conversation_id = ?4 AND sender = 'agent')",
            params![status, now, run_id, conversation_id, message_id],
        )
        .map_err(|e| e.to_string())?;
    if updated != 1 {
        return Err("Agent run is no longer available".to_string());
    }
    if !suffix.is_empty() {
        tx.execute(
            "INSERT INTO agent_output_chunks (message_id, byte_offset, chunk) VALUES (?1, ?2, ?3)",
            params![message_id, byte_offset, suffix],
        ).map_err(|e| e.to_string())?;
    }
    if status != "running" {
        tx.execute(
            "UPDATE conversations SET updated_at = ?1 WHERE id = ?2",
            params![now, conversation_id],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())
}

#[tauri::command(async)]
pub fn db_get_messages(
    state: tauri::State<DbState>,
    conversation_id: String,
    before: Option<i64>,
) -> Result<DbMessagePage, String> {
    get_message_page(&state, &conversation_id, before)
}

pub(crate) fn get_message_page(
    state: &DbState,
    conversation_id: &str,
    before: Option<i64>,
) -> Result<DbMessagePage, String> {
    let conn = state.conn.lock().map_err(|_| "Database lock unavailable")?;
    let mut stmt = conn
        .prepare(
            "WITH page AS (
                SELECT rowid, id, conversation_id, sender, content, created_at FROM messages
                WHERE conversation_id = ?1 AND rowid < COALESCE(?2, 9223372036854775807)
                ORDER BY rowid DESC LIMIT ?3
             )
             SELECT m.id, m.conversation_id, m.sender, m.content || COALESCE((
                    SELECT group_concat(chunk, '') FROM (
                        SELECT chunk FROM agent_output_chunks WHERE message_id = m.id ORDER BY byte_offset
                    )), ''), m.created_at,
                    COALESCE(u.run_id, a.run_id), COALESCE(u.status, a.status),
                    COALESCE(u.provider, a.provider), m.rowid
             FROM page m
             LEFT JOIN agent_runs u ON u.user_message_id = m.id AND u.conversation_id = m.conversation_id
             LEFT JOIN agent_runs a ON a.agent_message_id = m.id AND a.conversation_id = m.conversation_id
             ORDER BY m.rowid DESC",
        )
        .map_err(|e| e.to_string())?;

    let rows = stmt
        .query_map(params![conversation_id, before, MESSAGE_PAGE_SIZE + 1], |row| {
            Ok((row.get::<_, i64>(8)?, DbMessage {
                id: row.get(0)?,
                conversation_id: row.get(1)?,
                sender: row.get(2)?,
                content: row.get(3)?,
                created_at: row.get(4)?,
                run_id: row.get(5)?,
                run_status: row.get(6)?,
                run_provider: row.get(7)?,
            }))
        })
        .map_err(|e| e.to_string())?;

    let mut list = Vec::new();
    for row in rows {
        list.push(row.map_err(|e| e.to_string())?);
    }
    let has_older = list.len() > MESSAGE_PAGE_SIZE;
    list.truncate(MESSAGE_PAGE_SIZE);
    let before = if has_older { list.last().map(|(id, _)| *id) } else { None };
    Ok(DbMessagePage {
        messages: list.into_iter().rev().map(|(_, message)| message).collect(),
        before,
    })
}

#[cfg(test)]
fn get_messages_inner(state: &DbState, conversation_id: &str) -> Result<Vec<DbMessage>, String> {
    get_message_page(state, conversation_id, None).map(|page| page.messages)
}

#[tauri::command]
pub fn db_save_message(
    state: tauri::State<DbState>,
    id: String,
    conversation_id: String,
    sender: String,
    content: String,
) -> Result<(), String> {
    let conn = state.conn.lock().unwrap();
    let now = current_timestamp();

    conn.execute(
        "INSERT OR REPLACE INTO messages (id, conversation_id, sender, content, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, conversation_id, sender, content, now],
    )
    .map_err(|e| e.to_string())?;

    // Update conversation timestamp
    let _ = conn.execute(
        "UPDATE conversations SET updated_at = ?1 WHERE id = ?2",
        params![now, conversation_id],
    );

    Ok(())
}

#[tauri::command]
pub fn db_delete_conversation(
    state: tauri::State<DbState>,
    agent: tauri::State<crate::agent::AgentState>,
    conversation_id: String,
) -> Result<(), String> {
    agent.with_deletable_conversation(&conversation_id, || {
        let mut conn = state.conn.lock().map_err(|_| "Database lock unavailable")?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM agent_output_chunks WHERE message_id IN
             (SELECT id FROM messages WHERE conversation_id = ?1)",
            params![conversation_id],
        )
        .map_err(|e| e.to_string())?;
        for table in ["messages", "agent_sessions", "agent_runs"] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE conversation_id = ?1"),
                params![conversation_id],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.execute(
            "DELETE FROM conversations WHERE id = ?1",
            params![conversation_id],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())
    })
}

#[tauri::command]
pub fn db_get_setting(state: tauri::State<DbState>, key: String) -> Result<Option<String>, String> {
    get_setting(&state.conn.lock().unwrap(), &key)
}

fn get_setting(conn: &Connection, key: &str) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT value FROM app_settings WHERE key = ?1",
        [key],
        |row| row.get(0),
    )
    .optional()
    .map_err(|e| e.to_string())
}

const REVIEW_SETTING_PREFIX: &str = "review-comments:v1:";

#[tauri::command]
pub fn db_set_setting(
    state: tauri::State<DbState>,
    key: String,
    value: String,
) -> Result<(), String> {
    if key.starts_with(REVIEW_SETTING_PREFIX) {
        return Err("Review comments require a revision-checked write".into());
    }
    let conn = state.conn.lock().unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO app_settings (key, value) VALUES (?1, ?2)",
        params![key, value],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ReviewSetting {
    revision: u32,
    comments: Vec<serde_json::Value>,
}

fn read_review_setting(conn: &Connection, key: &str) -> Result<ReviewSetting, String> {
    if !key.starts_with(REVIEW_SETTING_PREFIX) {
        return Err("Invalid review setting key".into());
    }
    match get_setting(conn, key)? {
        None => Ok(ReviewSetting {
            revision: 0,
            comments: vec![],
        }),
        Some(raw) => {
            let value: serde_json::Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
            match value {
                // The first checked write upgrades a legacy array in place.
                serde_json::Value::Array(comments) => Ok(ReviewSetting {
                    revision: 0,
                    comments,
                }),
                other => serde_json::from_value(other).map_err(|e| e.to_string()),
            }
        }
    }
}

fn compare_and_swap_review_setting(
    conn: &mut Connection,
    key: &str,
    expected_revision: u32,
    comments: Vec<serde_json::Value>,
) -> Result<bool, String> {
    // Acquire SQLite's writer lock before reading so other connections cannot
    // change the record between the revision check and the write.
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let current = read_review_setting(&tx, key)?;
    if current.revision != expected_revision {
        return Ok(false);
    }
    let revision = expected_revision
        .checked_add(1)
        .ok_or("Review revision exhausted")?;
    let value =
        serde_json::to_string(&ReviewSetting { revision, comments }).map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(true)
}

#[tauri::command]
pub fn db_get_review_setting(
    state: tauri::State<DbState>,
    key: String,
) -> Result<ReviewSetting, String> {
    read_review_setting(&state.conn.lock().unwrap(), &key)
}

#[tauri::command]
pub fn db_compare_and_swap_review_setting(
    state: tauri::State<DbState>,
    key: String,
    expected_revision: u32,
    comments: Vec<serde_json::Value>,
) -> Result<bool, String> {
    compare_and_swap_review_setting(
        &mut state.conn.lock().unwrap(),
        &key,
        expected_revision,
        comments,
    )
}

#[tauri::command]
pub fn db_get_recent_workspaces(state: tauri::State<DbState>) -> Result<Vec<String>, String> {
    let conn = state.conn.lock().unwrap();
    let mut stmt = conn
        .prepare("SELECT path FROM recent_workspaces ORDER BY last_opened DESC LIMIT 10")
        .map_err(|e| e.to_string())?;

    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?;

    let mut list = Vec::new();
    for row in rows {
        if let Ok(p) = row {
            list.push(p);
        }
    }
    Ok(list)
}

#[tauri::command]
pub fn db_record_workspace(state: tauri::State<DbState>, path: String) -> Result<(), String> {
    let conn = state.conn.lock().unwrap();
    let now = current_timestamp();
    conn.execute(
        "INSERT OR REPLACE INTO recent_workspaces (path, last_opened) VALUES (?1, ?2)",
        params![path, now],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

// ---- Agent session persistence (for --resume continuity, per conversation) ----

#[tauri::command]
pub fn db_get_agent_session(
    state: tauri::State<DbState>,
    conversation_id: String,
    provider: String,
) -> Result<Option<String>, String> {
    let conn = state.conn.lock().unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT session_id FROM agent_sessions WHERE conversation_id = ?1 AND provider = ?2",
        )
        .map_err(|e| e.to_string())?;
    let mut rows = stmt
        .query(params![conversation_id, provider])
        .map_err(|e| e.to_string())?;
    if let Some(row) = rows.next().map_err(|e| e.to_string())? {
        Ok(Some(row.get::<_, String>(0).map_err(|e| e.to_string())?))
    } else {
        Ok(None)
    }
}

#[tauri::command]
pub fn db_set_agent_session(
    state: tauri::State<DbState>,
    conversation_id: String,
    provider: String,
    session_id: String,
) -> Result<(), String> {
    let conn = state.conn.lock().unwrap();
    let now = current_timestamp();
    conn.execute(
        "INSERT OR REPLACE INTO agent_sessions (conversation_id, provider, session_id, updated_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![conversation_id, provider, session_id, now],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

// ---- Approval-kind policies (allow / refuse per workspace+kind, remembered) ----

#[tauri::command]
pub fn db_get_approval_policy(
    state: tauri::State<DbState>,
    workspace: String,
    kind: String,
) -> Result<Option<String>, String> {
    let conn = state.conn.lock().unwrap();
    let mut stmt = conn
        .prepare("SELECT decision FROM approval_policies WHERE workspace = ?1 AND kind = ?2")
        .map_err(|e| e.to_string())?;
    let mut rows = stmt
        .query(params![workspace, kind])
        .map_err(|e| e.to_string())?;
    if let Some(row) = rows.next().map_err(|e| e.to_string())? {
        Ok(Some(row.get::<_, String>(0).map_err(|e| e.to_string())?))
    } else {
        Ok(None)
    }
}

#[tauri::command]
pub fn db_set_approval_policy(
    state: tauri::State<DbState>,
    workspace: String,
    kind: String,
    decision: String,
) -> Result<(), String> {
    let conn = state.conn.lock().unwrap();
    let now = current_timestamp();
    conn.execute(
        "INSERT OR REPLACE INTO approval_policies (workspace, kind, decision, updated_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![workspace, kind, decision, now],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
pub fn db_list_approval_policies(
    state: tauri::State<DbState>,
    workspace: String,
) -> Result<Vec<(String, String)>, String> {
    let conn = state.conn.lock().unwrap();
    let mut stmt = conn
        .prepare("SELECT kind, decision FROM approval_policies WHERE workspace = ?1")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![workspace], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|e| e.to_string())?;
    let mut list = Vec::new();
    for row in rows {
        if let Ok(pair) = row {
            list.push(pair);
        }
    }
    Ok(list)
}

// ---- Workspace memory notes (Wonder parity: listMemoryProjects/readMemoryPage) ----

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct MemoryNote {
    pub id: String,
    pub workspace: String,
    pub title: String,
    pub content: String,
    pub tags: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[tauri::command]
pub fn memory_list_notes(
    state: tauri::State<DbState>,
    workspace: String,
) -> Result<Vec<MemoryNote>, String> {
    memory_list_notes_inner(state.inner(), workspace, 100)
}

#[tauri::command]
pub fn memory_create_note(
    state: tauri::State<DbState>,
    id: String,
    workspace: String,
    title: String,
    content: String,
    tags: String,
) -> Result<MemoryNote, String> {
    let conn = state.conn.lock().unwrap();
    let now = current_timestamp();
    conn.execute(
        "INSERT INTO memory_notes (id, workspace, title, content, tags, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
        params![id, workspace, title, content, tags, now],
    )
    .map_err(|e| e.to_string())?;

    Ok(MemoryNote {
        id,
        workspace,
        title,
        content,
        tags,
        created_at: now,
        updated_at: now,
    })
}

#[tauri::command]
pub fn memory_update_note(
    state: tauri::State<DbState>,
    id: String,
    workspace: String,
    title: String,
    content: String,
    tags: String,
) -> Result<(), String> {
    let conn = state.conn.lock().unwrap();
    let now = current_timestamp();
    let updated = conn
        .execute(
            "UPDATE memory_notes SET title = ?3, content = ?4, tags = ?5, updated_at = ?6
             WHERE id = ?1 AND workspace = ?2",
            params![id, workspace, title, content, tags, now],
        )
        .map_err(|e| e.to_string())?;
    if updated == 0 {
        return Err("Memory note not found in workspace".to_string());
    }
    Ok(())
}

#[tauri::command]
pub fn memory_delete_note(
    state: tauri::State<DbState>,
    id: String,
    workspace: String,
) -> Result<(), String> {
    let conn = state.conn.lock().unwrap();
    let deleted = conn
        .execute(
            "DELETE FROM memory_notes WHERE id = ?1 AND workspace = ?2",
            params![id, workspace],
        )
        .map_err(|e| e.to_string())?;
    if deleted == 0 {
        return Err("Memory note not found in workspace".to_string());
    }
    Ok(())
}

// ---- Inner helpers (callable from other modules without tauri::State wrapper) ----

pub fn memory_list_notes_inner(
    db: &DbState,
    workspace: String,
    limit: usize,
) -> Result<Vec<MemoryNote>, String> {
    let conn = db.conn.lock().map_err(|e| e.to_string())?;
    let mut stmt = conn
        .prepare(
            "SELECT id, workspace, title, content, tags, created_at, updated_at
             FROM memory_notes WHERE workspace = ?1 ORDER BY updated_at DESC LIMIT ?2",
        )
        .map_err(|e| e.to_string())?;

    let rows = stmt
        .query_map(params![workspace, limit as i64], |row| {
            Ok(MemoryNote {
                id: row.get(0)?,
                workspace: row.get(1)?,
                title: row.get(2)?,
                content: row.get(3)?,
                tags: row.get(4)?,
                created_at: row.get(5)?,
                updated_at: row.get(6)?,
            })
        })
        .map_err(|e| e.to_string())?;

    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

pub fn db_get_approval_policy_inner(
    db: &DbState,
    workspace: String,
    kind: String,
) -> Result<Option<String>, String> {
    let conn = db.conn.lock().unwrap();
    let mut stmt = conn
        .prepare("SELECT decision FROM approval_policies WHERE workspace = ?1 AND kind = ?2")
        .map_err(|e| e.to_string())?;
    let mut rows = stmt
        .query(params![workspace, kind])
        .map_err(|e| e.to_string())?;
    if let Some(row) = rows.next().map_err(|e| e.to_string())? {
        Ok(Some(row.get::<_, String>(0).map_err(|e| e.to_string())?))
    } else {
        Ok(None)
    }
}

pub fn db_set_approval_policy_inner(
    db: &DbState,
    workspace: String,
    kind: String,
    decision: String,
) -> Result<(), String> {
    let conn = db.conn.lock().unwrap();
    let now = current_timestamp();
    conn.execute(
        "INSERT OR REPLACE INTO approval_policies (workspace, kind, decision, updated_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![workspace, kind, decision, now],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn test_database() -> DbState {
    let conn = Connection::open_in_memory().unwrap();
    initialize_schema(&conn).unwrap();
    DbState {
        conn: Mutex::new(conn),
    }
}

#[cfg(test)]
mod review_setting_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn review_revision_rejects_stale_writers_on_separate_connections() {
        let mut first = Connection::open("file:rednow-review-cas?mode=memory&cache=shared").unwrap();
        let mut second = Connection::open("file:rednow-review-cas?mode=memory&cache=shared").unwrap();
        initialize_schema(&first).unwrap();
        let key = "review-comments:v1:project:42";
        assert_eq!(read_review_setting(&first, key).unwrap().revision, 0);
        first
            .execute(
                "INSERT INTO app_settings (key, value) VALUES (?1, ?2)",
                params![key, r#"[{"id":"legacy"}]"#],
            )
            .unwrap();
        let legacy = read_review_setting(&first, key).unwrap();
        let stale = read_review_setting(&second, key).unwrap();
        assert_eq!(legacy.revision, 0);
        assert_eq!(legacy.comments, vec![json!({"id": "legacy"})]);
        assert_eq!(stale.revision, legacy.revision);
        assert_eq!(stale.comments, legacy.comments);

        let mut first_comments = legacy.comments;
        first_comments.push(json!({"id": "first"}));
        assert!(
            compare_and_swap_review_setting(&mut first, key, legacy.revision, first_comments.clone())
                .unwrap()
        );
        let mut stale_comments = stale.comments;
        stale_comments.push(json!({"id": "second"}));
        assert!(
            !compare_and_swap_review_setting(&mut second, key, stale.revision, stale_comments)
                .unwrap()
        );
        let latest = read_review_setting(&second, key).unwrap();
        assert_eq!(latest.revision, 1);
        assert_eq!(latest.comments, first_comments);

        let mut merged = latest.comments;
        merged.push(json!({"id": "second"}));
        assert!(
            compare_and_swap_review_setting(&mut second, key, latest.revision, merged.clone())
                .unwrap()
        );
        let committed = read_review_setting(&first, key).unwrap();
        assert_eq!(committed.revision, 2);
        assert_eq!(committed.comments, merged);
    }
}

#[cfg(test)]
mod agent_run_tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::thread;

    fn add_conversation(db: &DbState, id: &str, workspace: &str) {
        db.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO conversations (id, workspace, title, provider, created_at, updated_at)
             VALUES (?1, ?2, 'Chat', 'Claude Code', 1, 1)",
                params![id, workspace],
            )
            .unwrap();
    }

    #[test]
    fn additive_migration_preserves_legacy_messages_and_is_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE conversations (id TEXT PRIMARY KEY, workspace TEXT NOT NULL, title TEXT NOT NULL,
                provider TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
             CREATE TABLE messages (id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL, sender TEXT NOT NULL,
                content TEXT NOT NULL, created_at INTEGER NOT NULL);
             INSERT INTO conversations VALUES ('old', '/old', 'Old', 'Claude Code', 1, 1);
             INSERT INTO messages VALUES ('old-message', 'old', 'user', 'legacy', 1);",
        ).unwrap();
        initialize_schema(&conn).unwrap();
        initialize_schema(&conn).unwrap();
        let db = DbState {
            conn: Mutex::new(conn),
        };
        let messages = get_messages_inner(&db, "old").unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content, "legacy");
        assert_eq!(messages[0].run_id, None);
        assert_eq!(messages[0].run_status, None);
        assert_eq!(messages[0].run_provider, None);
    }

    #[test]
    fn workspace_history_migration_merges_aliases_without_losing_records() {
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let scratch =
            Scratch(std::env::temp_dir().join(format!("rednow-{}", uuid::Uuid::new_v4())));
        let project = scratch.0.join("project");
        let other = scratch.0.join("separate-project");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir(&other).unwrap();
        let workspace = project.to_str().unwrap();
        let canonical = fs::canonicalize(&project).unwrap();
        let trailing = format!("{workspace}/");
        let dot = format!("{workspace}/.");
        let missing = format!("{workspace}/deleted-worktree");
        let db = test_database();
        let keys = [
            ("current", workspace),
            ("legacy", &trailing),
            ("dot", &dot),
            ("missing", &missing),
            ("other", other.to_str().unwrap()),
        ];
        for (id, key) in keys {
            add_conversation(&db, id, key);
            db.conn.lock().unwrap().execute(
                "INSERT INTO memory_notes (id, workspace, title, content, created_at, updated_at)
                 VALUES (?1, ?2, 'Same title', ?1, 1, 1)",
                params![id, key],
            ).unwrap();
        }
        start_agent_run(
            &db,
            "legacy-run",
            "legacy",
            &trailing,
            "Claude Code",
            "retained prompt",
        )
        .unwrap();
        update_agent_run(
            &db,
            "legacy-run",
            "legacy",
            "run-agent-legacy-run",
            0,
            "retained output",
            "completed",
        )
        .unwrap();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO agent_sessions VALUES ('legacy', 'Claude Code', 'retained-session', 1)",
                [],
            ).unwrap();
            conn.execute(
                "INSERT INTO recent_workspaces VALUES (?1, 5), (?2, 10), (?3, 3)",
                params![workspace, trailing, dot],
            )
            .unwrap();
            conn.execute_batch(
                "CREATE TRIGGER fail_workspace_migration BEFORE UPDATE ON memory_notes
                 BEGIN SELECT RAISE(ABORT, 'test failure'); END;",
            )
            .unwrap();
        }
        assert!(migrate_workspace_history(&db, &canonical, workspace).is_err());
        assert_eq!(
            list_conversations_inner(&db, &trailing).unwrap()[0].id,
            "legacy"
        );
        db.conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_workspace_migration")
            .unwrap();

        for _ in 0..2 {
            migrate_workspace_history(&db, &canonical, workspace).unwrap();
            let mut chats: Vec<_> = list_conversations_inner(&db, workspace)
                .unwrap()
                .into_iter()
                .map(|chat| chat.id)
                .collect();
            chats.sort();
            assert_eq!(chats, ["current", "dot", "legacy"]);
            let mut notes: Vec<_> = memory_list_notes_inner(&db, workspace.into(), 100)
                .unwrap()
                .into_iter()
                .map(|note| note.content)
                .collect();
            notes.sort();
            assert_eq!(notes, chats);
        }
        assert_eq!(
            list_conversations_inner(&db, &missing).unwrap()[0].id,
            "missing"
        );
        assert_eq!(
            list_conversations_inner(&db, other.to_str().unwrap()).unwrap()[0].id,
            "other"
        );
        let messages = get_messages_inner(&db, "legacy").unwrap();
        assert_eq!(messages[0].content, "retained prompt");
        assert_eq!(messages[1].content, "retained output");
        assert_eq!(
            start_agent_run(&db, "resumed", "legacy", workspace, "Claude Code", "next")
                .unwrap()
                .as_deref(),
            Some("retained-session")
        );
        let conn = db.conn.lock().unwrap();
        let run_key: String = conn
            .query_row(
                "SELECT workspace FROM agent_runs WHERE run_id = 'legacy-run'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(run_key, workspace);
        let recent: (String, i64, i64) = conn
            .query_row(
                "SELECT path, last_opened, (SELECT COUNT(*) FROM recent_workspaces)
             FROM recent_workspaces WHERE path = ?1",
                [workspace],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(recent, (workspace.into(), 10, 1));
    }

    #[test]
    fn reopening_database_preserves_interrupted_partial_output() {
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = std::env::temp_dir().join(format!(
            "rednow-agent-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let scratch = Scratch(dir);
        let path = scratch.0.join("test.sqlite");
        {
            let conn = Connection::open(&path).unwrap();
            initialize_schema(&conn).unwrap();
            let db = DbState {
                conn: Mutex::new(conn),
            };
            add_conversation(&db, "a", "/a");
            start_agent_run(&db, "r", "a", "/a", "Rednow Assistant", "hi").unwrap();
            update_agent_run(&db, "r", "a", "run-agent-r", 0, "partial output", "running").unwrap();
        }
        let conn = Connection::open(&path).unwrap();
        initialize_schema(&conn).unwrap();
        let db = DbState {
            conn: Mutex::new(conn),
        };
        let messages = get_messages_inner(&db, "a").unwrap();
        assert_eq!(messages[1].content, "partial output");
        // A second process might still own the worker, so startup does not
        // rewrite this to "interrupted" without an interprocess ownership lock.
        assert_eq!(messages[1].run_status.as_deref(), Some("running"));
    }

    #[test]
    fn start_is_atomic_scoped_and_resumes_only_the_matching_provider() {
        let db = test_database();
        add_conversation(&db, "a", "/a");
        add_conversation(&db, "b", "/b");
        db.conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO agent_sessions VALUES ('a', 'Claude Code', 'saved-session', 1)",
                [],
            )
            .unwrap();

        assert!(start_agent_run(&db, "wrong", "a", "/b", "Claude Code", "hello").is_err());
        assert!(get_messages_inner(&db, "a").unwrap().is_empty());
        assert_eq!(
            start_agent_run(&db, "run-1", "a", "/a", "Claude Code", "hello")
                .unwrap()
                .as_deref(),
            Some("saved-session")
        );
        assert_eq!(
            start_agent_run(&db, "run-2", "b", "/b", "Rednow Assistant", "other").unwrap(),
            None
        );
        assert!(start_agent_run(&db, "run-1", "b", "/b", "Claude Code", "duplicate").is_err());
        let messages = get_messages_inner(&db, "a").unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(
            (&*messages[0].sender, &*messages[0].content),
            ("user", "hello")
        );
        assert_eq!((&*messages[1].sender, &*messages[1].content), ("agent", ""));
        assert!(
            messages
                .iter()
                .all(|m| m.run_id.as_deref() == Some("run-1"))
        );
        assert!(
            messages
                .iter()
                .all(|m| m.run_status.as_deref() == Some("running"))
        );
        assert!(
            messages
                .iter()
                .all(|m| m.run_provider.as_deref() == Some("Claude Code"))
        );
        assert_eq!(get_messages_inner(&db, "b").unwrap().len(), 2);
    }

    #[test]
    fn updates_are_bound_to_run_and_conversation_and_commit_together() {
        let db = test_database();
        add_conversation(&db, "a", "/a");
        add_conversation(&db, "b", "/b");
        start_agent_run(&db, "r", "a", "/a", "Rednow Assistant", "hi").unwrap();
        assert!(update_agent_run(&db, "r", "b", "run-agent-r", 0, "wrong", "completed").is_err());
        update_agent_run(&db, "r", "a", "run-agent-r", 0, "partial", "running").unwrap();
        let before = get_messages_inner(&db, "a").unwrap();
        assert_eq!(before[1].content, "partial");
        assert_eq!(before[1].run_status.as_deref(), Some("running"));
        update_agent_run(&db, "r", "a", "run-agent-r", 7, " output", "cancelled").unwrap();
        let after = get_messages_inner(&db, "a").unwrap();
        assert_eq!(after[1].content, "partial output");
        assert_eq!(after[1].run_status.as_deref(), Some("cancelled"));
        assert!(get_messages_inner(&db, "b").unwrap().is_empty());
    }

    #[test]
    fn missing_message_rolls_back_terminal_status() {
        let db = test_database();
        add_conversation(&db, "a", "/a");
        start_agent_run(&db, "r", "a", "/a", "Rednow Assistant", "hi").unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute("DELETE FROM messages WHERE id = 'run-agent-r'", [])
            .unwrap();
        assert!(update_agent_run(&db, "r", "a", "run-agent-r", 0, "lost", "failed").is_err());
        let conn = db.conn.lock().unwrap();
        let status: String = conn
            .query_row(
                "SELECT status FROM agent_runs WHERE run_id = 'r'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(status, "running");
    }

    #[test]
    fn output_storage_only_writes_each_new_suffix() {
        let db = test_database();
        add_conversation(&db, "a", "/a");
        start_agent_run(&db, "r", "a", "/a", "Rednow Assistant", "hello").unwrap();
        for i in 0..256 {
            update_agent_run(&db, "r", "a", "run-agent-r", i * 3, "abc", "running").unwrap();
        }
        update_agent_run(&db, "r", "a", "run-agent-r", 768, "", "completed").unwrap();
        assert_eq!(get_messages_inner(&db, "a").unwrap()[1].content, "abc".repeat(256));
        let conn = db.conn.lock().unwrap();
        let stored: (i64, i64, i64) = conn.query_row(
            "SELECT count(*), sum(length(chunk)),
                    (SELECT length(content) FROM messages WHERE id = 'run-agent-r')
             FROM agent_output_chunks WHERE message_id = 'run-agent-r'", [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
        assert_eq!(stored, (256, 768, 0));
    }

    #[test]
    fn message_pages_are_bounded_stable_and_conversation_scoped() {
        let db = test_database();
        add_conversation(&db, "a", "/a");
        add_conversation(&db, "b", "/b");
        for i in 0..75 {
            start_agent_run(&db, &format!("r{i}"), "a", "/a", "Rednow Assistant", "hello").unwrap();
        }
        start_agent_run(&db, "other", "b", "/b", "Rednow Assistant", "other").unwrap();

        let latest = get_message_page(&db, "a", None).unwrap();
        assert_eq!(latest.messages.len(), MESSAGE_PAGE_SIZE);
        assert_eq!(latest.messages.last().unwrap().id, "run-agent-r74");
        start_agent_run(&db, "new", "a", "/a", "Rednow Assistant", "new").unwrap();
        let older = get_message_page(&db, "a", latest.before).unwrap();
        let oldest = get_message_page(&db, "a", older.before).unwrap();
        assert_eq!(older.messages.len(), MESSAGE_PAGE_SIZE);
        assert_eq!(oldest.messages.len(), 30);
        assert!(oldest.before.is_none());
        let all: Vec<_> = [oldest, older, latest].into_iter().flat_map(|page| {
            page.messages.into_iter().map(|message| message.id)
        }).collect();
        let expected: Vec<_> = (0..75)
            .flat_map(|i| [format!("run-user-r{i}"), format!("run-agent-r{i}")])
            .collect();
        assert_eq!(all, expected);
    }

    #[test]
    fn concurrent_duplicate_run_ids_never_replace_an_existing_turn() {
        let db = Arc::new(test_database());
        add_conversation(&db, "a", "/a");
        let barrier = Arc::new(Barrier::new(4));
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let db = db.clone();
                let barrier = barrier.clone();
                thread::spawn(move || {
                    barrier.wait();
                    start_agent_run(&db, "same", "a", "/a", "Rednow Assistant", "once").is_ok()
                })
            })
            .collect();
        assert_eq!(
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .filter(|success| *success)
                .count(),
            1
        );
        assert_eq!(get_messages_inner(&db, "a").unwrap().len(), 2);
    }
}

#[cfg(test)]
mod memory_tests {
    use super::*;

    fn memory_db() -> DbState {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE memory_notes (
                id TEXT PRIMARY KEY,
                workspace TEXT NOT NULL,
                title TEXT NOT NULL,
                content TEXT NOT NULL,
                tags TEXT NOT NULL DEFAULT '',
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );",
        )
        .unwrap();
        DbState {
            conn: Mutex::new(conn),
        }
    }

    #[test]
    fn memory_list_returns_empty_only_for_a_valid_empty_query() {
        let db = memory_db();
        assert!(
            memory_list_notes_inner(&db, "/project".to_string(), 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn memory_list_surfaces_unavailable_table_errors() {
        let db = DbState {
            conn: Mutex::new(Connection::open_in_memory().unwrap()),
        };
        assert!(memory_list_notes_inner(&db, "/project".to_string(), 10).is_err());
    }

    #[test]
    fn memory_list_is_scoped_to_the_requested_workspace() {
        let db = memory_db();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO memory_notes (id, workspace, title, content, tags, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, '', 1, 1), (?5, ?6, ?7, ?8, '', 2, 2)",
                params!["a", "/project-a", "A", "note A", "b", "/project-b", "B", "note B"],
            )
            .unwrap();
        }

        let notes = memory_list_notes_inner(&db, "/project-a".to_string(), 10).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].workspace, "/project-a");
        assert_eq!(notes[0].title, "A");
    }
}
