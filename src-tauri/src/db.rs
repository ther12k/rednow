use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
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
}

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

    // Create tables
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
    .map_err(|e| format!("Failed to initialize database tables: {}", e))?;

    Ok(DbState {
        conn: Mutex::new(conn),
    })
}

#[tauri::command]
pub fn db_list_conversations(
    state: tauri::State<DbState>,
    workspace: String,
) -> Result<Vec<DbConversation>, String> {
    let conn = state.conn.lock().unwrap();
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

#[tauri::command]
pub fn db_get_messages(
    state: tauri::State<DbState>,
    conversation_id: String,
) -> Result<Vec<DbMessage>, String> {
    let conn = state.conn.lock().unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT id, conversation_id, sender, content, created_at
             FROM messages
             WHERE conversation_id = ?1
             ORDER BY created_at ASC",
        )
        .map_err(|e| e.to_string())?;

    let rows = stmt
        .query_map(params![conversation_id], |row| {
            Ok(DbMessage {
                id: row.get(0)?,
                conversation_id: row.get(1)?,
                sender: row.get(2)?,
                content: row.get(3)?,
                created_at: row.get(4)?,
            })
        })
        .map_err(|e| e.to_string())?;

    let mut list = Vec::new();
    for row in rows {
        if let Ok(msg) = row {
            list.push(msg);
        }
    }
    Ok(list)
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
    conversation_id: String,
) -> Result<(), String> {
    let conn = state.conn.lock().unwrap();
    conn.execute(
        "DELETE FROM messages WHERE conversation_id = ?1",
        params![conversation_id],
    )
    .map_err(|e| e.to_string())?;

    conn.execute(
        "DELETE FROM conversations WHERE id = ?1",
        params![conversation_id],
    )
    .map_err(|e| e.to_string())?;

    Ok(())
}

#[tauri::command]
pub fn db_get_setting(state: tauri::State<DbState>, key: String) -> Result<Option<String>, String> {
    let conn = state.conn.lock().unwrap();
    let mut stmt = conn
        .prepare("SELECT value FROM app_settings WHERE key = ?1")
        .map_err(|e| e.to_string())?;

    let mut rows = stmt.query(params![key]).map_err(|e| e.to_string())?;
    if let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let val: String = row.get(0).map_err(|e| e.to_string())?;
        Ok(Some(val))
    } else {
        Ok(None)
    }
}

#[tauri::command]
pub fn db_set_setting(
    state: tauri::State<DbState>,
    key: String,
    value: String,
) -> Result<(), String> {
    let conn = state.conn.lock().unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO app_settings (key, value) VALUES (?1, ?2)",
        params![key, value],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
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

pub fn db_get_agent_session_inner(
    db: &DbState,
    conversation_id: String,
    provider: String,
) -> Result<Option<String>, String> {
    let conn = db.conn.lock().unwrap();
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
