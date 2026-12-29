use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Result as SqliteResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::time::Duration;
use uuid::Uuid;

use crate::{
    config::ServerConfig,
    llm::{Attachment, ToolCall},
};

/// Build a safe FTS5 MATCH expression from raw user text.
///
/// User input passed directly to `MATCH` makes FTS5 raise query-syntax errors
/// for inputs like `"foo`, `NEAR(a b)`, `col:x` or a bare `*`, which surface as
/// server errors. Quote each whitespace-separated token (doubling any embedded
/// `"`) and OR them together, so any input becomes a valid literal query.
/// Trade-off: advanced FTS operators (prefix `*`, `AND`, column filters) are
/// treated as literal text. Returns None when there are no tokens.
fn fts_match_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split_whitespace()
        .map(|tok| format!("\"{}\"", tok.replace('"', "\"\"")))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" OR "))
    }
}

// Load sqlite-vec extension for memory vector search (must be called before opening any connection)
fn load_sqlite_vec_extension() {
    // SAFETY: `sqlite3_vec_init` is the official sqlite-vec entry point with the
    // sqlite3 auto-extension ABI. We only register it; SQLite invokes it later
    // when opening connections. The transmute matches rusqlite's RawExt signature.
    unsafe {
        use rusqlite::auto_extension::register_auto_extension;
        type RawExt = unsafe extern "C" fn(
            *mut rusqlite::ffi::sqlite3,
            *mut *mut std::ffi::c_char,
            *const rusqlite::ffi::sqlite3_api_routines,
        ) -> std::ffi::c_int;
        let init_fn =
            std::mem::transmute::<*const (), RawExt>(sqlite_vec::sqlite3_vec_init as *const ());
        if let Err(e) = register_auto_extension(init_fn) {
            tracing::warn!(error = %e, "Failed to load sqlite-vec extension; memory vector search disabled");
        }
    }
}

/// Represents a conversation in the database
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Conversation {
    pub id: String,
    pub title: String,
    pub created_at: i64,
    pub title_generated: bool,
    pub profile_name: Option<String>,
    pub last_message: Option<i64>,
    /// Internal worker conversations are stored for debugging but hidden from UI and deep sleep.
    #[serde(default)]
    pub internal: bool,
}

/// Represents a message in the database
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: i64,
    pub conversation_id: String,
    pub role: String,
    pub content: String,
    pub embedding: Option<Vec<f32>>,
    pub created_at: i64,
    pub tool_calls: Option<Vec<ToolCall>>,
    pub tool_call_id: Option<String>,
    pub tool_name: Option<String>,
    pub tool_status: Option<String>,
    pub tool_params_json: Option<Value>,
    pub tool_result_json: Option<Value>,
    pub reasoning_content: Option<String>, // For DeepSeek thinking/reasoning content
    #[serde(default)]
    pub is_summary: bool, // True if this message is a summary of previous messages
    #[serde(default)]
    #[allow(dead_code)] // Field used for serialization/storage
    pub is_summarized: bool, // True if this message has been summarized (should be excluded from LLM payload)
    pub summarized_message_ids: Option<Vec<i64>>, // IDs of messages that were summarized
    pub summarized_count: Option<usize>,          // Count of messages summarized
    /// JSON-serialized `Vec<Attachment>` for user messages with files; omit image `content` when persisted.
    #[serde(default)]
    pub attachments: Option<Vec<Attachment>>,
}

/// Represents a search snippet from FTS5
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snippet {
    pub conversation_id: String,
    pub content: String,
    pub timestamp: i64,
    pub rank: f64,
}

/// Vector search hit over chunked attachment text (same conversation only).
#[derive(Debug, Clone)]
pub struct AttachmentDocSearchHit {
    pub attachment_uid: String,
    pub file_name: String,
    pub chunk_index: i32,
    pub text: String,
    pub distance: f32,
}

/// A long-term memory entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: i64,
    pub content: String,
    pub category: Option<String>,
    pub importance: i32,
    pub created_at: i64,
    pub updated_at: Option<i64>,
}

/// A scheduled job (one-shot or recurring via cron)
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScheduledJob {
    pub id: String,
    pub conversation_id: Option<String>,
    pub run_at_utc_secs: i64,
    pub message: String,
    pub profile_name: Option<String>,
    pub title: Option<String>,
    pub status: String,
    pub created_at_utc_secs: i64,
    pub updated_at_utc_secs: i64,
    /// Why the last run failed.
    pub error_message: Option<String>,
    pub schedule: Option<String>,
    /// How `schedule` is read: `"local"` (server time) or, for old jobs that
    /// could not be converted, `"utc"`.
    pub schedule_tz: String,
    /// Planned runs are skipped while paused.
    pub paused: bool,
    /// Run at the next opportunity, whatever `run_at_utc_secs` says.
    pub run_now: bool,
    pub last_run_at_utc_secs: Option<i64>,
    /// `ok`, `stopped`, `skipped` or `failed`.
    pub last_run_status: Option<String>,
    /// Conversation used by the last (or current) run.
    pub last_conversation_id: Option<String>,
}

const SCHEDULED_JOB_COLUMNS: &str = "id, conversation_id, run_at_utc_secs, message, profile_name, title, status, created_at_utc_secs, updated_at_utc_secs, error_message, schedule, schedule_tz, paused, run_now, last_run_at_utc_secs, last_run_status, last_conversation_id";

fn scheduled_job_from_row(row: &rusqlite::Row<'_>) -> SqliteResult<ScheduledJob> {
    Ok(ScheduledJob {
        id: row.get(0)?,
        conversation_id: row.get(1)?,
        run_at_utc_secs: row.get(2)?,
        message: row.get(3)?,
        profile_name: row.get(4)?,
        title: row.get(5)?,
        status: row.get(6)?,
        created_at_utc_secs: row.get(7)?,
        updated_at_utc_secs: row.get(8)?,
        error_message: row.get(9)?,
        schedule: row.get(10)?,
        schedule_tz: row.get(11)?,
        paused: row.get(12)?,
        run_now: row.get(13)?,
        last_run_at_utc_secs: row.get(14)?,
        last_run_status: row.get(15)?,
        last_conversation_id: row.get(16)?,
    })
}

/// One indexed attachment text chunk plus its embedding vector.
pub struct AttachmentDocChunk<'a> {
    pub conversation_id: &'a str,
    pub attachment_uid: &'a str,
    pub file_name: &'a str,
    pub chunk_index: i32,
    pub text: &'a str,
    pub content_hash: &'a str,
    pub embedding: &'a [f32],
}

/// What a list of conversations shows of each one.
#[derive(Debug, Clone)]
pub struct ConversationListing {
    pub id: String,
    pub title: String,
    /// Unix time of the last message, or of the creation without one.
    pub updated_at: i64,
    pub internal: bool,
    /// The beginning of the last message.
    pub preview: Option<String>,
}

/// Number of pooled reader connections for SELECT-only methods.
const READER_CONNECTIONS: usize = 4;

/// One uploaded attachment tracked in the dedupe/cleanup index.
#[derive(Debug, Clone)]
pub struct UploadRecord {
    pub uid: String,
    /// Subdir under uploads/ where the file lives (conversation UUID string
    /// or `_no_conversation`).
    pub conversation_key: String,
    pub sha256: String,
    pub ext: String,
    pub original_name: String,
    pub size_bytes: i64,
    pub created_at: i64,
}

/// SQLite-based storage implementation.
///
/// Concurrency model: one dedicated writer connection (all mutations and
/// transactions serialize on its mutex — SQLite is single-writer anyway) plus
/// a small pool of reader connections handed out round-robin, so concurrent
/// reads don't queue behind each other or behind the writer (WAL mode).
/// Interior mutexes make this type `Sync`: share it behind a plain `Arc`,
/// no external lock needed.
pub struct SqliteStorage {
    write_conn: std::sync::Mutex<Connection>,
    read_conns: Box<[std::sync::Mutex<Connection>]>,
    next_reader: std::sync::atomic::AtomicUsize,
    /// Dimension of memory embeddings; None means vec search is disabled.
    embedding_dimension: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct SqliteSettings {
    pub wal_enabled: bool,
    pub wal_autocheckpoint: u32,
    pub busy_timeout_ms: u64,
    /// When Some, enables memory_vec table for vector search. Loads sqlite-vec extension.
    pub embedding_dimension: Option<usize>,
}

impl Default for SqliteSettings {
    fn default() -> Self {
        Self {
            wal_enabled: true,
            wal_autocheckpoint: 200,
            busy_timeout_ms: 5_000,
            embedding_dimension: None,
        }
    }
}

impl From<&ServerConfig> for SqliteSettings {
    fn from(cfg: &ServerConfig) -> Self {
        Self {
            wal_enabled: cfg.wal_enabled,
            wal_autocheckpoint: cfg.wal_autocheckpoint,
            busy_timeout_ms: cfg.sqlite_busy_timeout_ms,
            embedding_dimension: None,
        }
    }
}

impl SqliteStorage {
    /// Create a new SQLite storage instance with default settings.
    /// Convenience constructor used by tests and library consumers; the server
    /// uses `new_with_settings` directly.
    #[allow(dead_code)]
    pub fn new<P: AsRef<Path>>(db_path: P) -> SqliteResult<Self> {
        Self::new_with_settings(db_path, &SqliteSettings::default())
    }

    /// Create a new SQLite storage instance with explicit settings
    pub fn new_with_settings<P: AsRef<Path>>(
        db_path: P,
        settings: &SqliteSettings,
    ) -> SqliteResult<Self> {
        if settings.embedding_dimension.is_some() {
            load_sqlite_vec_extension();
        }
        let path = db_path.as_ref();
        let write_conn = Connection::open(path)?;
        Self::configure_connection(&write_conn, settings)?;
        let mut read_conns = Vec::with_capacity(READER_CONNECTIONS);
        for _ in 0..READER_CONNECTIONS {
            let rc = Connection::open(path)?;
            Self::configure_connection(&rc, settings)?;
            read_conns.push(std::sync::Mutex::new(rc));
        }
        let storage = Self {
            write_conn: std::sync::Mutex::new(write_conn),
            read_conns: read_conns.into_boxed_slice(),
            next_reader: std::sync::atomic::AtomicUsize::new(0),
            embedding_dimension: settings.embedding_dimension,
        };
        storage.init_database(settings.embedding_dimension)?;
        Ok(storage)
    }

    /// Guard on the single writer connection. All mutations and transactions
    /// must go through this so writes serialize on one connection.
    fn w(&self) -> std::sync::MutexGuard<'_, Connection> {
        // Poisoned mutex => a previous holder panicked mid-statement; the
        // connection itself is still usable (statements drop cleanly).
        self.write_conn.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Guard on a pooled reader connection (round-robin). SELECT-only methods.
    /// Nesting is safe up to READER_CONNECTIONS deep (each call takes the next
    /// pool slot); no current call path nests readers.
    fn r(&self) -> std::sync::MutexGuard<'_, Connection> {
        let idx = self
            .next_reader
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            % self.read_conns.len();
        self.read_conns[idx]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn configure_connection(conn: &Connection, settings: &SqliteSettings) -> SqliteResult<()> {
        if settings.wal_enabled {
            conn.pragma_update(None, "journal_mode", "WAL")?;
            conn.pragma_update(None, "wal_autocheckpoint", settings.wal_autocheckpoint)?;
        } else {
            conn.pragma_update(None, "journal_mode", "DELETE")?;
        }

        conn.busy_timeout(Duration::from_millis(settings.busy_timeout_ms))?;
        Ok(())
    }

    /// Initialize the database schema
    /// Create a vector table if missing. One built for another dimension is only
    /// reported: replacing it means re-embedding, which `--reorganize-memories` does.
    fn init_vec_table(conn: &Connection, table: &str, dim: usize) {
        let sql = format!("CREATE VIRTUAL TABLE IF NOT EXISTS {table} USING vec0(embedding float[{dim}])");
        if let Err(e) = conn.execute(&sql, []) {
            tracing::warn!(error = %e, dim, table, "Failed to create vector table");
            return;
        }
        let existing: SqliteResult<String> =
            conn.query_row("SELECT sql FROM sqlite_master WHERE name = ?1", params![table], |row| row.get(0));
        if existing.is_ok_and(|sql| !sql.contains(&format!("float[{dim}]"))) {
            tracing::warn!(
                table,
                dim,
                "Vector table was built with a different embedding size, so semantic search will fail. \
                 Run `cosmic_llm --reorganize-memories` to rebuild it for the current [embedding] model."
            );
        }
    }

    fn init_database(&self, embedding_dimension: Option<usize>) -> SqliteResult<()> {
        let conn = self.w();
        // Enable FTS5 extension (this is just a check, we don't need the results)
        let _: Vec<String> = conn
            .prepare("PRAGMA compile_options")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;

        // Create conversations table
        conn.execute(
            "CREATE TABLE IF NOT EXISTS conversations (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                title_generated INTEGER NOT NULL DEFAULT 0,
                profile_name TEXT,
                last_message INTEGER,
                internal INTEGER NOT NULL DEFAULT 0
            )",
            [],
        )?;

        // Migrate existing conversations: add profile_name column if it doesn't exist
        let _ = conn
            .execute("ALTER TABLE conversations ADD COLUMN profile_name TEXT", []);

        // Migrate existing conversations: add last_message column if it doesn't exist
        let _ = conn.execute(
            "ALTER TABLE conversations ADD COLUMN last_message INTEGER",
            [],
        );

        // Migrate existing conversations: add internal column if it doesn't exist
        let _ = conn.execute(
            "ALTER TABLE conversations ADD COLUMN internal INTEGER NOT NULL DEFAULT 0",
            [],
        );

        // Create messages table
        conn.execute(
            "CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                conversation_id TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                embedding BLOB,
                created_at INTEGER NOT NULL,
                tool_calls TEXT,
                tool_call_id TEXT,
                tool_name TEXT,
                tool_status TEXT,
                tool_params_json TEXT,
                tool_result_json TEXT,
                reasoning_content TEXT,
                FOREIGN KEY (conversation_id) REFERENCES conversations (id) ON DELETE CASCADE
            )",
            [],
        )?;

        // Migrate existing messages: add reasoning_content column if it doesn't exist
        let _ = conn
            .execute("ALTER TABLE messages ADD COLUMN reasoning_content TEXT", []);

        // Migrate existing messages: add summarization columns if they don't exist
        let _ = conn.execute(
            "ALTER TABLE messages ADD COLUMN is_summary INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE messages ADD COLUMN is_summarized INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE messages ADD COLUMN summarized_message_ids TEXT",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE messages ADD COLUMN summarized_count INTEGER",
            [],
        );

        let _ = conn
            .execute("ALTER TABLE messages ADD COLUMN attachments_json TEXT", []);

        // Create FTS5 virtual table for full-text search
        conn.execute(
            "CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
                conversation_id,
                content,
                content = 'messages',
                content_rowid = 'id'
            )",
            [],
        )?;

        // Create trigger to automatically index new messages into FTS5
        conn.execute(
            "CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
                INSERT INTO messages_fts(rowid, conversation_id, content)
                VALUES (new.id, new.conversation_id, new.content);
            END",
            [],
        )?;

        // Create trigger to update FTS5 when messages are updated
        conn.execute(
            "CREATE TRIGGER IF NOT EXISTS messages_au AFTER UPDATE ON messages BEGIN
                UPDATE messages_fts SET conversation_id = new.conversation_id, content = new.content
                WHERE rowid = new.id;
            END",
            [],
        )?;

        // Create trigger to delete from FTS5 when messages are deleted
        conn.execute(
            "CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
                DELETE FROM messages_fts WHERE rowid = old.id;
            END",
            [],
        )?;

        // Create indexes for better performance
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_messages_conversation_id ON messages(conversation_id)",
            [],
        )?;

        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_messages_created_at ON messages(created_at)",
            [],
        )?;

        // Finds the last message of a conversation without reading the others.
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_messages_conversation_created ON messages(conversation_id, created_at)",
            [],
        )?;

        // Scheduled jobs (cron + once)
        conn.execute(
            "CREATE TABLE IF NOT EXISTS scheduled_jobs (
                id TEXT PRIMARY KEY,
                conversation_id TEXT,
                run_at_utc_secs INTEGER NOT NULL,
                message TEXT NOT NULL,
                profile_name TEXT,
                title TEXT,
                status TEXT NOT NULL,
                created_at_utc_secs INTEGER NOT NULL,
                updated_at_utc_secs INTEGER NOT NULL,
                error_message TEXT,
                schedule TEXT
            )",
            [],
        )?;
        // Added later; "duplicate column" errors on current databases are fine.
        // Rows from before `schedule_tz` hold UTC schedules, hence the default.
        for column in [
            "schedule_tz TEXT NOT NULL DEFAULT 'utc'",
            "paused INTEGER NOT NULL DEFAULT 0",
            "run_now INTEGER NOT NULL DEFAULT 0",
            "last_run_at_utc_secs INTEGER",
            "last_run_status TEXT",
            "last_conversation_id TEXT",
        ] {
            let _ = conn.execute(&format!("ALTER TABLE scheduled_jobs ADD COLUMN {column}"), []);
        }

        // Long-term memory storage (ported from mcp_luna_memory)
        conn.execute(
            "CREATE TABLE IF NOT EXISTS memory (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                content TEXT NOT NULL,
                category TEXT,
                importance INTEGER DEFAULT 5,
                created_at INTEGER,
                updated_at INTEGER
            )",
            [],
        )?;

        // Migration: add updated_at column if missing (existing DBs)
        let _ = conn
            .execute("ALTER TABLE memory ADD COLUMN updated_at INTEGER", []);

        // Deep sleep state (key-value store for tracking progress)
        conn.execute(
            "CREATE TABLE IF NOT EXISTS deep_sleep_state (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            )",
            [],
        )?;

        // Which memories were recalled (injected) in which conversation
        conn.execute(
            "CREATE TABLE IF NOT EXISTS conversation_memory_recalls (
                conversation_id TEXT NOT NULL,
                memory_id INTEGER NOT NULL,
                recalled_at INTEGER NOT NULL,
                PRIMARY KEY (conversation_id, memory_id),
                FOREIGN KEY (memory_id) REFERENCES memory(id) ON DELETE CASCADE
            )",
            [],
        )?;
        let _ = conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_recalls_memory_id ON conversation_memory_recalls(memory_id)",
            [],
        );

        conn.execute(
            "CREATE TABLE IF NOT EXISTS message_memory_recalls (
                message_id INTEGER NOT NULL,
                memory_id INTEGER NOT NULL,
                recalled_at INTEGER NOT NULL,
                PRIMARY KEY (message_id, memory_id),
                FOREIGN KEY (message_id) REFERENCES messages(id) ON DELETE CASCADE,
                FOREIGN KEY (memory_id) REFERENCES memory(id) ON DELETE CASCADE
            )",
            [],
        )?;
        let _ = conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_message_recalls_message_id ON message_memory_recalls(message_id)",
            [],
        );

        // FTS5 virtual table for memory full-text search
        conn.execute(
            "CREATE VIRTUAL TABLE IF NOT EXISTS memory_fts USING fts5(
                content,
                content='memory',
                content_rowid='id'
            )",
            [],
        )?;

        // Trigger: auto-sync FTS index on memory insert
        conn.execute(
            "CREATE TRIGGER IF NOT EXISTS memory_ai AFTER INSERT ON memory BEGIN
                INSERT INTO memory_fts(rowid, content) VALUES (new.id, new.content);
            END",
            [],
        )?;

        // Trigger: auto-sync FTS index on memory delete
        conn.execute(
            "CREATE TRIGGER IF NOT EXISTS memory_ad AFTER DELETE ON memory BEGIN
                INSERT INTO memory_fts(memory_fts, rowid, content) VALUES('delete', old.id, old.content);
            END",
            [],
        )?;

        // Rebuild FTS index from content table (syncs pre-existing rows not covered by triggers)
        conn
            .execute("INSERT INTO memory_fts(memory_fts) VALUES('rebuild')", [])?;

        // Create memory_vec virtual table for vector search when embedding is enabled
        if let Some(dim) = embedding_dimension
            && dim > 0
        {
            Self::init_vec_table(&conn, "memory_vec", dim);

            // Chunked attachment text for semantic search (same embedding dimension as memory)
            conn.execute(
                "CREATE TABLE IF NOT EXISTS attachment_doc_chunk (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        conversation_id TEXT NOT NULL,
                        attachment_uid TEXT NOT NULL,
                        file_name TEXT NOT NULL,
                        chunk_index INTEGER NOT NULL,
                        text TEXT NOT NULL,
                        content_hash TEXT NOT NULL
                    )",
                [],
            )?;
            conn.execute(
                    "CREATE INDEX IF NOT EXISTS idx_attachment_chunk_conv ON attachment_doc_chunk(conversation_id)",
                    [],
                )?;
            conn.execute(
                    "CREATE INDEX IF NOT EXISTS idx_attachment_chunk_uid ON attachment_doc_chunk(conversation_id, attachment_uid)",
                    [],
                )?;

            Self::init_vec_table(&conn, "attachment_doc_vec", dim);
        }

        // Audit table for every LLM call (one row per HTTP round-trip).
        // Used by the UI / debugging to answer "why did this conversation
        // stop?" — see llm/observability.rs::LlmCallSpan.
        conn.execute(
            "CREATE TABLE IF NOT EXISTS llm_calls (
                call_id TEXT PRIMARY KEY,
                conversation_id TEXT,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                streaming INTEGER NOT NULL,
                started_at INTEGER NOT NULL,
                finished_at INTEGER NOT NULL,
                duration_ms INTEGER NOT NULL,
                ttfb_ms INTEGER,
                http_status INTEGER,
                request_id TEXT,
                messages_in INTEGER,
                tool_count INTEGER,
                context_tokens_estimate INTEGER,
                prompt_tokens INTEGER,
                completion_tokens INTEGER,
                total_tokens INTEGER,
                finish_reason TEXT,
                tool_calls_emitted INTEGER,
                bytes_in INTEGER,
                outcome TEXT NOT NULL,
                error_kind TEXT,
                error_message TEXT
            )",
            [],
        )?;
        // Cache of auxiliary-vision descriptions, keyed by image content hash,
        // so an image is described at most once.
        conn.execute(
            "CREATE TABLE IF NOT EXISTS image_descriptions (
                content_hash TEXT PRIMARY KEY,
                description TEXT NOT NULL,
                created_at INTEGER NOT NULL
            )",
            [],
        )?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_llm_calls_started_at ON llm_calls(started_at)",
            [],
        )?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_llm_calls_conv ON llm_calls(conversation_id, started_at)",
            [],
        )?;

        // Uploaded-attachment dedupe/cleanup index: O(1) content dedupe on
        // attach and per-conversation orphan cleanup on delete. Files uploaded
        // before this table existed are not indexed (they simply won't dedupe;
        // conversation deletion still removes them via directory removal).
        conn.execute(
            "CREATE TABLE IF NOT EXISTS uploads_index (
                uid TEXT PRIMARY KEY,
                conversation_key TEXT NOT NULL,
                sha256 TEXT NOT NULL,
                ext TEXT NOT NULL,
                original_name TEXT NOT NULL DEFAULT '',
                size_bytes INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL
            )",
            [],
        )?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_uploads_index_sha ON uploads_index(sha256, conversation_key)",
            [],
        )?;

        Ok(())
    }

    /// Insert one row into the LLM call audit log. Errors are logged but
    /// not propagated — the audit log must never break the LLM flow.
    pub fn insert_llm_call(&self, rec: &crate::llm::LlmCallRecord) -> SqliteResult<()> {
        let conn = self.w();
        conn.execute(
            "INSERT OR REPLACE INTO llm_calls (
                call_id, conversation_id, provider, model, streaming,
                started_at, finished_at, duration_ms, ttfb_ms,
                http_status, request_id, messages_in, tool_count,
                context_tokens_estimate, prompt_tokens, completion_tokens,
                total_tokens, finish_reason, tool_calls_emitted, bytes_in,
                outcome, error_kind, error_message
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9,
                ?10, ?11, ?12, ?13,
                ?14, ?15, ?16,
                ?17, ?18, ?19, ?20,
                ?21, ?22, ?23
            )",
            rusqlite::params![
                rec.call_id.to_string(),
                rec.conversation_id.map(|u| u.to_string()),
                rec.provider,
                rec.model,
                rec.streaming as i32,
                rec.started_at,
                rec.finished_at,
                rec.duration_ms as i64,
                rec.ttfb_ms.map(|v| v as i64),
                rec.http_status.map(|s| s as i64),
                rec.request_id,
                rec.messages_in as i64,
                rec.tool_count as i64,
                rec.context_tokens_estimate.map(|v| v as i64),
                rec.prompt_tokens.map(|v| v as i64),
                rec.completion_tokens.map(|v| v as i64),
                rec.total_tokens.map(|v| v as i64),
                rec.finish_reason,
                rec.tool_calls_emitted as i64,
                rec.bytes_in as i64,
                rec.outcome.as_str(),
                rec.error_kind,
                rec.error_message,
            ],
        )?;
        Ok(())
    }

    /// Latest provider-reported usage anchor for a conversation:
    /// `(prompt_tokens, context_tokens_estimate)` from the same call, used to
    /// correct the tokenizer estimate toward the provider's real count.
    pub fn latest_usage_anchor(&self, conversation_id: &str) -> SqliteResult<Option<(u32, u32)>> {
        let conn = self.r();
        let mut stmt = conn.prepare(
            "SELECT prompt_tokens, context_tokens_estimate
             FROM llm_calls
             WHERE conversation_id = ?1
               AND prompt_tokens IS NOT NULL
               AND context_tokens_estimate IS NOT NULL
               AND context_tokens_estimate > 0
             ORDER BY started_at DESC, finished_at DESC
             LIMIT 1",
        )?;
        let mut rows = stmt.query(rusqlite::params![conversation_id])?;
        if let Some(row) = rows.next()? {
            let prompt: i64 = row.get(0)?;
            let estimate: i64 = row.get(1)?;
            if prompt > 0 && estimate > 0 {
                return Ok(Some((prompt as u32, estimate as u32)));
            }
        }
        Ok(None)
    }

    /// Cached auxiliary-vision description for an image content hash.
    pub fn get_image_description(&self, content_hash: &str) -> SqliteResult<Option<String>> {
        let conn = self.r();
        let mut stmt = conn
            .prepare("SELECT description FROM image_descriptions WHERE content_hash = ?1")?;
        let mut rows = stmt.query(rusqlite::params![content_hash])?;
        if let Some(row) = rows.next()? {
            return Ok(Some(row.get(0)?));
        }
        Ok(None)
    }

    /// Store (or refresh) an image's cached description.
    pub fn upsert_image_description(
        &self,
        content_hash: &str,
        description: &str,
        created_at: i64,
    ) -> SqliteResult<()> {
        let conn = self.w();
        conn.execute(
            "INSERT INTO image_descriptions (content_hash, description, created_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(content_hash) DO UPDATE SET description = excluded.description,
                                                       created_at = excluded.created_at",
            rusqlite::params![content_hash, description, created_at],
        )?;
        Ok(())
    }

    /// Insert a new conversation with profile.
    pub fn insert_conversation_with_profile(
        &self,
        title: &str,
        profile_name: Option<&str>,
        internal: bool,
    ) -> SqliteResult<String> {
        let conn = self.w();
        let id = Uuid::new_v4().to_string();
        let created_at = Utc::now().timestamp();
        let internal_flag: i32 = if internal { 1 } else { 0 };

        conn.execute(
            "INSERT INTO conversations (id, title, created_at, title_generated, profile_name, last_message, internal) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, title, created_at, 0, profile_name, None::<i64>, internal_flag],
        )?;

        Ok(id)
    }

    /// Insert an internal (worker) conversation — hidden from UI and deep sleep.
    pub fn create_internal_conversation(
        &self,
        title: &str,
        profile_name: Option<&str>,
    ) -> SqliteResult<Uuid> {
        let id_str = self.insert_conversation_with_profile(title, profile_name, true)?;
        Uuid::parse_str(&id_str).map_err(|e| {
            rusqlite::Error::InvalidParameterName(format!("Invalid UUID: {}", e))
        })
    }

    /// Set whether a conversation is internal (transient / hidden from default history).
    pub fn set_conversation_internal(
        &self,
        conversation_id: &str,
        internal: bool,
    ) -> SqliteResult<bool> {
        let conn = self.w();
        let internal_flag: i32 = if internal { 1 } else { 0 };
        let changes = conn.execute(
            "UPDATE conversations SET internal = ?1 WHERE id = ?2",
            params![internal_flag, conversation_id],
        )?;
        Ok(changes > 0)
    }

    pub fn insert_message_with_metadata(
        &self,
        conversation_id: &str,
        role: &str,
        content: &str,
        embedding: Option<&[f32]>,
        metadata: &MessageMetadata<'_>,
    ) -> SqliteResult<i64> {
        let conn = self.w();
        let created_at = Utc::now().timestamp();

        // Convert embedding to bytes if provided
        let embedding_bytes = embedding.map(|emb| emb.iter()
                    .flat_map(|&f| f.to_le_bytes())
                    .collect::<Vec<u8>>());

        let tool_calls_json = if let Some(calls) = metadata.tool_calls {
            Some(
                serde_json::to_string(calls)
                    .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?,
            )
        } else {
            None
        };

        let tool_params_json = if let Some(params) = metadata.tool_params_json {
            Some(
                serde_json::to_string(params)
                    .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?,
            )
        } else {
            None
        };

        let tool_result_json = if let Some(result) = metadata.tool_result_json {
            Some(
                serde_json::to_string(result)
                    .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?,
            )
        } else {
            None
        };

        let attachments_json = if let Some(atts) = metadata.attachments {
            Some(
                serde_json::to_string(atts)
                    .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?,
            )
        } else {
            None
        };

        conn.execute(
            "INSERT INTO messages (conversation_id, role, content, embedding, created_at, tool_calls, tool_call_id, tool_name, tool_status, tool_params_json, tool_result_json, reasoning_content, is_summary, is_summarized, summarized_message_ids, summarized_count, attachments_json) 
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![
                conversation_id,
                role,
                content,
                embedding_bytes,
                created_at,
                tool_calls_json,
                metadata.tool_call_id,
                metadata.tool_name,
                metadata.tool_status,
                tool_params_json,
                tool_result_json,
                metadata.reasoning_content,
                0, // is_summary = false for regular messages
                0, // is_summarized = false for regular messages
                None::<String>, // summarized_message_ids
                None::<i64>, // summarized_count
                attachments_json,
            ],
        )?;

        let rowid = conn.last_insert_rowid();

        // Update conversation's last_message timestamp
        conn.execute(
            "UPDATE conversations SET last_message = ?1 WHERE id = ?2",
            params![created_at, conversation_id],
        )?;

        Ok(rowid)
    }

    /// Load all messages for a conversation
    pub fn load_conversation(&self, conversation_id: &str) -> SqliteResult<Vec<Message>> {
        let conn = self.r();
        let mut stmt = conn.prepare(
            "SELECT id, conversation_id, role, content, embedding, created_at, tool_calls, tool_call_id, tool_name, tool_status, tool_params_json, tool_result_json, reasoning_content, is_summary, is_summarized, summarized_message_ids, summarized_count, attachments_json
             FROM messages 
             WHERE conversation_id = ?1 
             ORDER BY created_at ASC"
        )?;

        let message_iter = stmt.query_map(params![conversation_id], |row| {
            let embedding_bytes: Option<Vec<u8>> = row.get(4)?;
            let embedding = embedding_bytes.map(|bytes| bytes
                        .as_chunks::<4>().0.iter()
                        .map(|chunk| f32::from_le_bytes(*chunk))
                        .collect());

            let tool_calls_json: Option<String> = row.get(6)?;
            let tool_calls = tool_calls_json
                .as_deref()
                .map(|json| {
                    serde_json::from_str(json).map_err(|err| {
                        tracing::warn!("Failed to deserialize tool_calls JSON: {}", err);
                        err
                    })
                })
                .transpose()
                .unwrap_or(None);

            let tool_params_json = Self::read_json_value(row.get(10)?);
            let tool_result_json = Self::read_json_value(row.get(11)?);
            let reasoning_content: Option<String> = row.get(12)?;

            // Read summarization fields
            let is_summary: i64 = row.get(13).unwrap_or(0);
            let is_summarized: i64 = row.get(14).unwrap_or(0);
            let summarized_message_ids_json: Option<String> = row.get(15)?;
            let summarized_message_ids = summarized_message_ids_json
                .as_deref()
                .and_then(|json| serde_json::from_str::<Vec<i64>>(json).ok());
            let summarized_count: Option<i64> = row.get(16)?;
            let summarized_count_usize = summarized_count.map(|c| c as usize);

            let attachments_json: Option<String> = row.get(17)?;
            let attachments = attachments_json
                .as_deref()
                .and_then(|json| serde_json::from_str::<Vec<Attachment>>(json).ok());

            Ok(Message {
                id: row.get(0)?,
                conversation_id: row.get(1)?,
                role: row.get(2)?,
                content: row.get(3)?,
                embedding,
                created_at: row.get(5)?,
                tool_calls,
                tool_call_id: row.get(7)?,
                tool_name: row.get(8)?,
                tool_status: row.get(9)?,
                tool_params_json,
                tool_result_json,
                reasoning_content,
                is_summary: is_summary != 0,
                is_summarized: is_summarized != 0,
                summarized_message_ids,
                summarized_count: summarized_count_usize,
                attachments,
            })
        })?;

        let mut messages = Vec::new();
        for message in message_iter {
            messages.push(message?);
        }

        Ok(messages)
    }

    /// Search messages using FTS5
    pub fn search_history(
        &self,
        query: &str,
        limit: usize,
        include_internal: bool,
    ) -> SqliteResult<Vec<Snippet>> {
        let conn = self.r();
        let sql = if include_internal {
            "SELECT 
                m.conversation_id,
                m.content,
                m.created_at,
                rank
             FROM messages_fts fts
             JOIN messages m ON fts.rowid = m.id
             WHERE messages_fts MATCH ?1
             ORDER BY rank
             LIMIT ?2"
        } else {
            "SELECT 
                m.conversation_id,
                m.content,
                m.created_at,
                rank
             FROM messages_fts fts
             JOIN messages m ON fts.rowid = m.id
             JOIN conversations c ON c.id = m.conversation_id
             WHERE messages_fts MATCH ?1 AND c.internal = 0
             ORDER BY rank
             LIMIT ?2"
        };
        let mut stmt = conn.prepare(sql)?;

        // Escape raw user input into a safe FTS5 MATCH expression (BUG-4):
        // unescaped FTS syntax (`"`, `NEAR(`, `col:`, `*`) used to error out.
        let Some(match_query) = fts_match_query(query) else {
            return Ok(Vec::new());
        };
        let snippet_iter = stmt.query_map(params![match_query, limit as i64], |row| {
            Ok(Snippet {
                conversation_id: row.get(0)?,
                content: row.get(1)?,
                timestamp: row.get(2)?,
                rank: row.get(3)?,
            })
        })?;

        let mut snippets = Vec::new();
        for snippet in snippet_iter {
            snippets.push(snippet?);
        }

        Ok(snippets)
    }

    /// Update conversation title
    pub fn update_title(&self, conversation_id: &str, title: &str) -> SqliteResult<bool> {
        let conn = self.w();
        let changes = conn.execute(
            "UPDATE conversations SET title = ?1 WHERE id = ?2",
            params![title, conversation_id],
        )?;

        Ok(changes > 0)
    }

    /// Update conversation profile
    pub fn update_profile(
        &self,
        conversation_id: &str,
        profile_name: Option<&str>,
    ) -> SqliteResult<bool> {
        let conn = self.w();
        let changes = conn.execute(
            "UPDATE conversations SET profile_name = ?1 WHERE id = ?2",
            params![profile_name, conversation_id],
        )?;

        Ok(changes > 0)
    }

    /// Replace the stored attachments JSON for a single message row. Used when
    /// auxiliary enrichment (e.g. vision descriptions) arrives after the user
    /// message was already persisted and acked to the client.
    pub fn update_message_attachments(
        &self,
        message_id: i64,
        attachments: &[Attachment],
    ) -> SqliteResult<bool> {
        let conn = self.w();
        let json = serde_json::to_string(attachments)
            .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?;
        let changes = conn.execute(
            "UPDATE messages SET attachments_json = ?1 WHERE id = ?2",
            params![json, message_id],
        )?;
        Ok(changes > 0)
    }

    /// Delete messages by IDs (used during summarization)
    pub fn delete_messages(&self, message_ids: &[i64]) -> SqliteResult<usize> {
        let conn = self.w();
        if message_ids.is_empty() {
            return Ok(0);
        }
        // Build placeholders for IN clause
        let placeholders: String = message_ids
            .iter()
            .map(|_| "?")
            .collect::<Vec<_>>()
            .join(",");

        let sql = format!("DELETE FROM messages WHERE id IN ({})", placeholders);
        let changes = conn
            .execute(&sql, rusqlite::params_from_iter(message_ids.iter()))?;

        Ok(changes)
    }

    /// Truncate conversation by rowid: delete all messages including and AFTER the specified rowid
    /// This is called from storage_wrapper after UUID matching
    pub fn truncate_conversation_by_rowid(
        &self,
        conversation_id: &str,
        target_rowid: i64,
    ) -> SqliteResult<usize> {
        let conn = self.w();
        tracing::debug!(
            "Truncating conversation {} from rowid {} (inclusive)",
            conversation_id,
            target_rowid
        );

        // Delete all messages in this conversation with id >= target_rowid
        // (since id is rowid and messages are inserted in order)
        let changes = conn.execute(
            "DELETE FROM messages WHERE conversation_id = ?1 AND id >= ?2",
            params![conversation_id, target_rowid],
        )?;

        tracing::debug!(
            "Deleted {} messages from rowid {} (inclusive)",
            changes,
            target_rowid
        );
        Ok(changes)
    }

    /// Perform summarization: mark old messages as summarized and insert summary
    pub fn perform_summarization(
        &self,
        conversation_id: &str,
        messages_to_summarize: &[Message],
        summary_content: &str,
        summary_created_at: i64,
    ) -> SqliteResult<()> {
        let conn = self.w();
        let transaction = conn.unchecked_transaction()?;

        // Collect IDs of messages to be marked as summarized
        let message_ids: Vec<i64> = messages_to_summarize.iter().map(|m| m.id).collect();
        let summarized_count = message_ids.len();

        if summarized_count == 0 {
            return Ok(());
        }

        let now = Utc::now().timestamp();

        // Mark messages as summarized instead of deleting them
        let placeholders: String = message_ids
            .iter()
            .map(|_| "?")
            .collect::<Vec<_>>()
            .join(",");
        let update_sql = format!(
            "UPDATE messages SET is_summarized = 1 WHERE id IN ({})",
            placeholders
        );
        transaction.execute(&update_sql, rusqlite::params_from_iter(message_ids.iter()))?;

        // Insert the summary message
        let summarized_ids_json = serde_json::to_string(&message_ids)
            .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?;

        transaction.execute(
            "INSERT INTO messages (conversation_id, role, content, created_at, is_summary, is_summarized, summarized_message_ids, summarized_count) 
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                conversation_id,
                "assistant",
                summary_content,
                summary_created_at,
                1, // is_summary = true
                0, // is_summarized = false (summary messages are not themselves summarized)
                summarized_ids_json,
                summarized_count as i64,
            ],
        )?;

        // Update conversation's last_message timestamp to now (when summary is created)
        transaction.execute(
            "UPDATE conversations SET last_message = ?1 WHERE id = ?2",
            params![now, conversation_id],
        )?;

        transaction.commit()?;
        Ok(())
    }

    /// Get conversation by ID
    pub fn get_conversation(&self, conversation_id: &str) -> SqliteResult<Option<Conversation>> {
        let conn = self.r();
        let mut stmt = conn
            .prepare("SELECT id, title, created_at, title_generated, profile_name, last_message, internal FROM conversations WHERE id = ?1")?;

        stmt.query_row(params![conversation_id], |row| {
            Ok(Conversation {
                id: row.get(0)?,
                title: row.get(1)?,
                created_at: row.get(2)?,
                title_generated: row.get::<_, i32>(3)? != 0,
                profile_name: row.get(4)?,
                last_message: row.get(5)?,
                internal: row.get::<_, i32>(6)? != 0,
            })
        })
        .optional()
    }

    /// List conversations with pagination (offset, limit).
    ///
    /// Reads only the beginning of each last message. Clients ask for the list
    /// after every reply, often for all of it: loading the messages took
    /// hundreds of MB that the allocator did not give back.
    pub fn list_conversations_paginated(
        &self,
        offset: Option<usize>,
        limit: Option<usize>,
        include_internal: bool,
    ) -> SqliteResult<Vec<ConversationListing>> {
        let conn = self.r();
        // Most recently updated first; conversations without messages at the end.
        let mut stmt = conn.prepare(
            "SELECT c.id, c.title, COALESCE(c.last_message, c.created_at), c.internal,
                    (SELECT substr(m.content, 1, 200) FROM messages m
                      WHERE m.conversation_id = c.id
                      ORDER BY m.created_at DESC, m.id DESC LIMIT 1)
             FROM conversations c
             WHERE ?1 OR c.internal = 0
             ORDER BY (c.last_message IS NULL), c.last_message DESC, c.created_at DESC
             LIMIT ?2 OFFSET ?3",
        )?;
        // As before, an offset counts only together with a limit. -1: no limit.
        let (limit, offset) = match limit {
            Some(limit) => (limit as i64, offset.unwrap_or(0) as i64),
            None => (-1, 0),
        };
        let rows = stmt.query_map(params![include_internal, limit, offset], |row| {
            Ok(ConversationListing {
                id: row.get(0)?,
                title: row.get(1)?,
                updated_at: row.get(2)?,
                internal: row.get::<_, i32>(3)? != 0,
                preview: row.get(4)?,
            })
        })?;
        rows.collect()
    }

    /// Delete a conversation and all its messages
    pub fn delete_conversation(&self, conversation_id: &str) -> SqliteResult<bool> {
        let conn = self.w();
        let changes = conn.execute(
            "DELETE FROM conversations WHERE id = ?1",
            params![conversation_id],
        )?;

        Ok(changes > 0)
    }

    /// Get conversations without generated titles (only those that have at least one message)
    pub fn get_conversations_without_title(&self) -> SqliteResult<Vec<Conversation>> {
        let conn = self.r();
        let mut stmt = conn.prepare(
            "SELECT c.id, c.title, c.created_at, c.title_generated, c.profile_name, c.last_message, c.internal
                 FROM conversations c
                 WHERE c.title_generated = 0
                   AND c.internal = 0
                   AND EXISTS (SELECT 1 FROM messages m WHERE m.conversation_id = c.id)
                 ORDER BY c.created_at ASC",
        )?;

        let conversation_iter = stmt.query_map([], |row| {
            Ok(Conversation {
                id: row.get(0)?,
                title: row.get(1)?,
                created_at: row.get(2)?,
                title_generated: row.get::<_, i32>(3)? != 0,
                profile_name: row.get(4)?,
                last_message: row.get(5)?,
                internal: row.get::<_, i32>(6)? != 0,
            })
        })?;

        let mut conversations = Vec::new();
        for conversation in conversation_iter {
            conversations.push(conversation?);
        }

        Ok(conversations)
    }

    /// Update conversation title and set title_generated flag
    pub fn update_conversation_title_and_flag(
        &self,
        conversation_id: &str,
        title: &str,
    ) -> SqliteResult<bool> {
        let conn = self.w();
        let changes = conn.execute(
            "UPDATE conversations SET title = ?1, title_generated = 1 WHERE id = ?2",
            params![title, conversation_id],
        )?;

        Ok(changes > 0)
    }

    // ── Long-term memory methods (ported from mcp_luna_memory) ──

    /// Store a memory entry. Returns the new entry with its assigned ID.
    pub fn store_memory(
        &self,
        content: &str,
        category: Option<&str>,
        importance: Option<i32>,
    ) -> SqliteResult<MemoryEntry> {
        let conn = self.w();
        let importance = importance.unwrap_or(5);
        let now = Utc::now().timestamp();
        conn.execute(
            "INSERT INTO memory (content, category, importance, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![content, category, importance, now, now],
        )?;
        let id = conn.last_insert_rowid();
        Ok(MemoryEntry {
            id,
            content: content.to_string(),
            category: category.map(std::string::ToString::to_string),
            importance,
            created_at: now,
            updated_at: Some(now),
        })
    }

    /// Search memory via FTS5 full-text search. Keywords are OR-joined.
    pub fn search_memory(
        &self,
        keywords: &[String],
        limit: usize,
    ) -> SqliteResult<Vec<MemoryEntry>> {
        self.search_memory_paginated(keywords, limit, 0)
    }

    /// Search memory via FTS5 with pagination. Results ordered by relevance, then last modified.
    pub fn search_memory_paginated(
        &self,
        keywords: &[String],
        limit: usize,
        offset: usize,
    ) -> SqliteResult<Vec<MemoryEntry>> {
        let conn = self.r();
        // Escape raw keywords into a safe FTS5 MATCH expression (BUG-4).
        let Some(fts_query) = fts_match_query(&keywords.join(" ")) else {
            return Ok(Vec::new());
        };
        let mut stmt = conn.prepare(
            "SELECT m.id, m.content, m.category, m.importance, m.created_at, m.updated_at
             FROM memory m
             JOIN memory_fts ON m.id = memory_fts.rowid
             WHERE memory_fts MATCH ?1
             ORDER BY bm25(memory_fts) ASC,
                      COALESCE(m.updated_at, m.created_at) DESC,
                      m.id DESC
             LIMIT ?2 OFFSET ?3",
        )?;
        let rows = stmt.query_map(params![fts_query, limit as i64, offset as i64], |row| {
            Ok(MemoryEntry {
                id: row.get(0)?,
                content: row.get(1)?,
                category: row.get(2)?,
                importance: row.get(3)?,
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
            })
        })?;
        rows.collect()
    }

    /// Search memory entries by category, ordered by importance then recency.
    pub fn search_memory_by_category(
        &self,
        category: &str,
        limit: usize,
    ) -> SqliteResult<Vec<MemoryEntry>> {
        let conn = self.r();
        let mut stmt = conn.prepare(
            "SELECT id, content, category, importance, created_at, updated_at
             FROM memory
             WHERE category = ?1
             ORDER BY importance DESC, created_at DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![category, limit as i64], |row| {
            Ok(MemoryEntry {
                id: row.get(0)?,
                content: row.get(1)?,
                category: row.get(2)?,
                importance: row.get(3)?,
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
            })
        })?;
        rows.collect()
    }

    /// Delete a memory entry by ID. Returns true if a row was deleted.
    pub fn delete_memory(&self, memory_id: i64) -> SqliteResult<bool> {
        let conn = self.w();
        if self.embedding_dimension.is_some() {
            let _ = conn.execute(
                "DELETE FROM memory_vec WHERE rowid = ?1",
                params![memory_id],
            );
        }
        let changes = conn
            .execute("DELETE FROM memory WHERE id = ?1", params![memory_id])?;
        Ok(changes > 0)
    }

    /// Insert a row into memory_vec (vector index). Call after store_memory when embedding is enabled.
    pub fn insert_memory_vec_row(&self, memory_id: i64, embedding: &[f32]) -> SqliteResult<()> {
        let conn = self.w();
        if self.embedding_dimension.is_none() {
            return Ok(());
        }
        let json = serde_json::to_string(embedding)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        conn.execute(
            "INSERT INTO memory_vec(rowid, embedding) VALUES (?1, ?2)",
            params![memory_id, json],
        )?;
        Ok(())
    }

    /// Update a row in memory_vec. Call after update_memory when embedding is enabled.
    pub fn update_memory_vec_row(&self, memory_id: i64, embedding: &[f32]) -> SqliteResult<()> {
        if self.embedding_dimension.is_none() {
            return Ok(());
        }
        {
            // Scoped: the write guard must be released before calling
            // insert_memory_vec_row, which takes it again (non-reentrant).
            let conn = self.w();
            let _ = conn.execute(
                "DELETE FROM memory_vec WHERE rowid = ?1",
                params![memory_id],
            );
        }
        self.insert_memory_vec_row(memory_id, embedding)
    }

    /// Replace the memory and attachment vector tables with empty ones of the configured
    /// dimension. Used when rebuilding the index; the embedded texts are kept.
    pub fn reset_vector_tables(&self) -> SqliteResult<()> {
        let Some(dim) = self.embedding_dimension else {
            return Ok(());
        };
        let mut conn = self.w();
        let tx = conn.transaction()?;
        for table in ["memory_vec", "attachment_doc_vec"] {
            tx.execute(&format!("DROP TABLE IF EXISTS {table}"), [])?;
            tx.execute(&format!("CREATE VIRTUAL TABLE {table} USING vec0(embedding float[{dim}])"), [])?;
        }
        tx.commit()
    }

    /// `(id, text)` of every indexed attachment chunk.
    pub fn list_attachment_doc_chunk_texts(&self) -> SqliteResult<Vec<(i64, String)>> {
        let conn = self.r();
        if self.embedding_dimension.is_none() {
            return Ok(Vec::new());
        }
        let mut stmt = conn.prepare("SELECT id, text FROM attachment_doc_chunk ORDER BY id")?;
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect()
    }

    /// Insert the vector of an existing attachment chunk.
    pub fn insert_attachment_doc_vec_row(&self, chunk_id: i64, embedding: &[f32]) -> SqliteResult<()> {
        let conn = self.w();
        if self.embedding_dimension.is_none() {
            return Ok(());
        }
        let json = serde_json::to_string(embedding)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        conn.execute(
            "INSERT INTO attachment_doc_vec(rowid, embedding) VALUES (?1, ?2)",
            params![chunk_id, json],
        )?;
        Ok(())
    }

    /// Search memories by vector similarity (KNN). Returns MemoryEntry sorted by distance.
    /// If max_distance is Some, only returns entries with distance <= max_distance.
    pub fn search_memory_by_vector(
        &self,
        embedding: &[f32],
        limit: usize,
        max_distance: Option<f32>,
    ) -> SqliteResult<Vec<MemoryEntry>> {
        let conn = self.r();
        if self.embedding_dimension.is_none() {
            return Ok(Vec::new());
        }

        let json = serde_json::to_string(embedding)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;

        let validated_max_distance = match max_distance {
            Some(dist) => {
                if !dist.is_finite() || !(0.0..=2.0).contains(&dist) {
                    tracing::warn!(
                        max_distance = dist,
                        "Invalid max_distance, ignoring filter (must be 0.0-2.0)"
                    );
                    None
                } else {
                    Some(dist)
                }
            }
            None => None,
        };

        // sqlite-vec's vec0 KNN requires `k = ?` (or a literal LIMIT). When we add a
        // `distance <= ?` filter, the planner does NOT pick up a parameterised `LIMIT ?` as
        // the k constraint and bails with: "A LIMIT or 'k = ?' constraint is required on vec0
        // knn queries.". Always use `k = ?2` so both code paths work.
        let sql = match validated_max_distance {
            Some(max_dist) => format!(
                "SELECT rowid, distance FROM memory_vec WHERE embedding MATCH ?1 AND k = ?2 AND distance <= {} ORDER BY distance",
                max_dist
            ),
            None => {
                "SELECT rowid, distance FROM memory_vec WHERE embedding MATCH ?1 AND k = ?2 ORDER BY distance".to_string()
            }
        };

        let mut stmt = conn.prepare(&sql)?;
        let rowids: Vec<i64> = stmt
            .query_map(params![json, limit as i64], |row| row.get::<_, i64>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        if rowids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = std::iter::repeat_n("?", rowids.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql2 = format!(
            "SELECT id, content, category, importance, created_at, updated_at FROM memory WHERE id IN ({})",
            placeholders
        );
        let mut stmt2 = conn.prepare(&sql2)?;
        let entries: Vec<MemoryEntry> = stmt2
            .query_map(rusqlite::params_from_iter(rowids.iter().copied()), |row| {
                Ok(MemoryEntry {
                    id: row.get(0)?,
                    content: row.get(1)?,
                    category: row.get(2)?,
                    importance: row.get(3)?,
                    created_at: row.get(4)?,
                    updated_at: row.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(entries)
    }

    /// Remove indexed chunks for one uploaded file (before re-index).
    pub fn delete_attachment_doc_chunks_for(
        &self,
        conversation_id: &str,
        attachment_uid: &str,
    ) -> SqliteResult<()> {
        let conn = self.w();
        if self.embedding_dimension.is_none() {
            return Ok(());
        }
        let mut stmt = conn.prepare(
            "SELECT id FROM attachment_doc_chunk WHERE conversation_id = ?1 AND attachment_uid = ?2",
        )?;
        let ids: Vec<i64> = stmt
            .query_map(params![conversation_id, attachment_uid], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for id in ids {
            let _ = conn
                .execute("DELETE FROM attachment_doc_vec WHERE rowid = ?1", params![id]);
        }
        conn.execute(
            "DELETE FROM attachment_doc_chunk WHERE conversation_id = ?1 AND attachment_uid = ?2",
            params![conversation_id, attachment_uid],
        )?;
        Ok(())
    }

    /// Insert one text chunk and its embedding row (rowid = chunk id).
    pub fn insert_attachment_doc_chunk(
        &self,
        chunk: AttachmentDocChunk<'_>,
    ) -> SqliteResult<()> {
        let conn = self.w();
        if self.embedding_dimension.is_none() {
            return Ok(());
        }
        conn.execute(
            "INSERT INTO attachment_doc_chunk (conversation_id, attachment_uid, file_name, chunk_index, text, content_hash) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                chunk.conversation_id,
                chunk.attachment_uid,
                chunk.file_name,
                chunk.chunk_index,
                chunk.text,
                chunk.content_hash
            ],
        )?;
        let rowid = conn.last_insert_rowid();
        let json = serde_json::to_string(chunk.embedding)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        conn.execute(
            "INSERT INTO attachment_doc_vec(rowid, embedding) VALUES (?1, ?2)",
            params![rowid, json],
        )?;
        Ok(())
    }

    /// Semantic search over attachment chunks in one conversation.
    pub fn search_attachment_chunks_by_vector(
        &self,
        conversation_id: &str,
        embedding: &[f32],
        limit: usize,
        max_distance: Option<f32>,
    ) -> SqliteResult<Vec<AttachmentDocSearchHit>> {
        let conn = self.r();
        if self.embedding_dimension.is_none() {
            return Ok(Vec::new());
        }

        let json = serde_json::to_string(embedding)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;

        let validated_max_distance = max_distance.filter(|&dist| !(!dist.is_finite() || !(0.0..=2.0).contains(&dist)));

        let fetch_limit = ((limit as i64).saturating_mul(8)).max(limit as i64);
        // See note in search_memory_by_vector: sqlite-vec needs `k = ?` (not `LIMIT ?`) when
        // a `distance` filter is present. Use `k = ?2` for both branches for consistency.
        let sql = match validated_max_distance {
            Some(max_dist) => format!(
                "SELECT rowid, distance FROM attachment_doc_vec WHERE embedding MATCH ?1 AND k = ?2 AND distance <= {} ORDER BY distance",
                max_dist
            ),
            None => {
                "SELECT rowid, distance FROM attachment_doc_vec WHERE embedding MATCH ?1 AND k = ?2 ORDER BY distance"
                    .to_string()
            }
        };

        let mut stmt = conn.prepare(&sql)?;
        let candidates: Vec<(i64, f32)> = stmt
            .query_map(params![json, fetch_limit], |row| {
                let dist: f64 = row.get(1)?;
                Ok((row.get::<_, i64>(0)?, dist as f32))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut hits = Vec::new();
        for (rowid, distance) in candidates {
            let row_result = conn.query_row(
                "SELECT attachment_uid, file_name, chunk_index, text FROM attachment_doc_chunk WHERE id = ?1 AND conversation_id = ?2",
                params![rowid, conversation_id],
                |row| {
                    Ok(AttachmentDocSearchHit {
                        attachment_uid: row.get(0)?,
                        file_name: row.get(1)?,
                        chunk_index: row.get(2)?,
                        text: row.get(3)?,
                        distance,
                    })
                },
            );
            if let Ok(h) = row_result {
                hits.push(h);
                if hits.len() >= limit {
                    break;
                }
            }
        }
        Ok(hits)
    }

    /// List all memory entries, ordered by importance then recency.
    pub fn list_memory(&self, limit: usize) -> SqliteResult<Vec<MemoryEntry>> {
        self.list_memory_paginated(limit, 0)
    }

    /// List memory entries with pagination (most recently modified first).
    pub fn list_memory_paginated(
        &self,
        limit: usize,
        offset: usize,
    ) -> SqliteResult<Vec<MemoryEntry>> {
        let conn = self.r();
        let mut stmt = conn.prepare(
            "SELECT id, content, category, importance, created_at, updated_at
             FROM memory
             ORDER BY COALESCE(updated_at, created_at) DESC, id DESC
             LIMIT ?1 OFFSET ?2",
        )?;
        let rows = stmt.query_map(params![limit as i64, offset as i64], |row| {
            Ok(MemoryEntry {
                id: row.get(0)?,
                content: row.get(1)?,
                category: row.get(2)?,
                importance: row.get(3)?,
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
            })
        })?;
        rows.collect()
    }

    /// Fetch a single memory entry by ID.
    pub fn get_memory_by_id(&self, memory_id: i64) -> SqliteResult<Option<MemoryEntry>> {
        let conn = self.r();
        let mut stmt = conn.prepare(
            "SELECT id, content, category, importance, created_at, updated_at
             FROM memory WHERE id = ?1",
        )?;
        let mut rows = stmt.query_map(params![memory_id], |row| {
            Ok(MemoryEntry {
                id: row.get(0)?,
                content: row.get(1)?,
                category: row.get(2)?,
                importance: row.get(3)?,
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
            })
        })?;
        rows.next().transpose()
    }

    /// Return (id, title) pairs for the given conversation IDs.
    pub fn get_conversation_titles(
        &self,
        ids: &[String],
    ) -> SqliteResult<Vec<(String, String)>> {
        let conn = self.r();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders: String = ids.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
        let sql = format!(
            "SELECT id, title FROM conversations WHERE id IN ({})",
            placeholders
        );
        let mut stmt = conn.prepare(&sql)?;
        let params: Vec<&dyn rusqlite::ToSql> =
            ids.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        let rows = stmt.query_map(params.as_slice(), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.collect()
    }

    /// Update a memory entry's content, category, importance, and set updated_at = now.
    pub fn update_memory(
        &self,
        memory_id: i64,
        content: &str,
        category: Option<&str>,
        importance: i32,
    ) -> SqliteResult<bool> {
        let conn = self.w();
        let now = Utc::now().timestamp();
        // Read old content first so we can properly delete the old FTS entry
        let old_content: Option<String> = conn
            .query_row(
                "SELECT content FROM memory WHERE id = ?1",
                params![memory_id],
                |row| row.get(0),
            )
            .ok();

        let changes = conn.execute(
            "UPDATE memory SET content = ?1, category = ?2, importance = ?3, updated_at = ?4 WHERE id = ?5",
            params![content, category, importance, now, memory_id],
        )?;
        if changes > 0 {
            // Manually sync FTS: delete old entry, insert new
            if let Some(old) = old_content {
                let _ = conn.execute(
                    "INSERT INTO memory_fts(memory_fts, rowid, content) VALUES('delete', ?1, ?2)",
                    params![memory_id, old],
                );
            }
            let _ = conn.execute(
                "INSERT INTO memory_fts(rowid, content) VALUES(?1, ?2)",
                params![memory_id, content],
            );
        }
        Ok(changes > 0)
    }

    /// Get a deep sleep state value by key.
    pub fn get_deep_sleep_state(&self, key: &str) -> SqliteResult<Option<String>> {
        let conn = self.r();
        let mut stmt = conn
            .prepare("SELECT value FROM deep_sleep_state WHERE key = ?1")?;
        let result = stmt.query_row(params![key], |row| row.get(0));
        match result {
            Ok(val) => Ok(Some(val)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Set a deep sleep state value (upsert).
    pub fn set_deep_sleep_state(&self, key: &str, value: &str) -> SqliteResult<()> {
        let conn = self.w();
        conn.execute(
            "INSERT INTO deep_sleep_state (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Get conversations that have at least one message with id > message_id.
    /// Returns up to `limit` conversations, ordered by oldest first (ASC) so the
    /// watermark advances naturally through the backlog.
    pub fn get_conversations_with_messages_after(
        &self,
        message_id: i64,
        limit: usize,
    ) -> SqliteResult<Vec<Conversation>> {
        let conn = self.r();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT c.id, c.title, c.created_at, c.title_generated, c.profile_name, c.last_message, c.internal
             FROM conversations c
             JOIN messages m ON m.conversation_id = c.id
             WHERE m.id > ?1 AND c.internal = 0
             ORDER BY c.last_message ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![message_id, limit as i64], |row| {
            Ok(Conversation {
                id: row.get(0)?,
                title: row.get(1)?,
                created_at: row.get(2)?,
                title_generated: row.get::<_, i32>(3)? != 0,
                profile_name: row.get(4)?,
                last_message: row.get(5)?,
                internal: row.get::<_, i32>(6)? != 0,
            })
        })?;
        rows.collect()
    }

    /// Record that the given memories were recalled (injected) in this conversation.
    pub fn record_memory_recalls(
        &self,
        conversation_id: &str,
        memory_ids: &[i64],
    ) -> SqliteResult<()> {
        let conn = self.w();
        if memory_ids.is_empty() {
            return Ok(());
        }
        let now = Utc::now().timestamp();
        let mut stmt = conn.prepare(
            "INSERT OR IGNORE INTO conversation_memory_recalls (conversation_id, memory_id, recalled_at) VALUES (?1, ?2, ?3)",
        )?;
        for &mid in memory_ids {
            stmt.execute(params![conversation_id, mid, now])?;
        }
        Ok(())
    }

    /// Latest persisted user message id in a conversation (for memory-recall attribution).
    pub fn get_latest_user_message_id(&self, conversation_id: &str) -> SqliteResult<Option<i64>> {
        let conn = self.r();
        let mut stmt = conn.prepare(
            "SELECT id FROM messages WHERE conversation_id = ?1 AND role = 'user' ORDER BY created_at DESC LIMIT 1",
        )?;
        let mut rows = stmt.query(params![conversation_id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(row.get(0)?))
        } else {
            Ok(None)
        }
    }

    /// Creation timestamp of the most recent stored message in a conversation,
    /// optionally excluding a specific row (e.g. the just-inserted triggering turn).
    /// Used for time-awareness context.
    pub fn get_last_message_created_at(
        &self,
        conversation_id: &str,
        exclude_rowid: Option<i64>,
    ) -> SqliteResult<Option<i64>> {
        let conn = self.r();
        let mut stmt = conn.prepare(
            "SELECT created_at FROM messages \
             WHERE conversation_id = ?1 AND (?2 IS NULL OR id != ?2) \
             ORDER BY created_at DESC LIMIT 1",
        )?;
        let mut rows = stmt.query(params![conversation_id, exclude_rowid])?;
        if let Some(row) = rows.next()? {
            Ok(Some(row.get(0)?))
        } else {
            Ok(None)
        }
    }

    /// Record which memories were recalled for a specific user message.
    pub fn record_message_memory_recalls(
        &self,
        message_id: i64,
        memory_ids: &[i64],
    ) -> SqliteResult<()> {
        let conn = self.w();
        if memory_ids.is_empty() {
            return Ok(());
        }
        let now = Utc::now().timestamp();
        let mut stmt = conn.prepare(
            "INSERT OR IGNORE INTO message_memory_recalls (message_id, memory_id, recalled_at) VALUES (?1, ?2, ?3)",
        )?;
        for &mid in memory_ids {
            stmt.execute(params![message_id, mid, now])?;
        }
        Ok(())
    }

    /// Batch-load recalled memories for the given user message ids.
    pub fn get_recalled_memories_for_messages(
        &self,
        message_ids: &[i64],
    ) -> SqliteResult<std::collections::HashMap<i64, Vec<MemoryEntry>>> {
        let conn = self.r();
        use std::collections::HashMap;
        if message_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let placeholders: String = (0..message_ids.len())
            .map(|_| "?")
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT mmr.message_id, m.id, m.content, m.category, m.importance, m.created_at, m.updated_at
             FROM message_memory_recalls mmr
             JOIN memory m ON m.id = mmr.memory_id
             WHERE mmr.message_id IN ({placeholders})
             ORDER BY mmr.message_id ASC, mmr.recalled_at ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let params: Vec<&dyn rusqlite::ToSql> = message_ids
            .iter()
            .map(|id| id as &dyn rusqlite::ToSql)
            .collect();
        let mut rows = stmt.query(params.as_slice())?;
        let mut map: HashMap<i64, Vec<MemoryEntry>> = HashMap::new();
        while let Some(row) = rows.next()? {
            let message_id: i64 = row.get(0)?;
            let entry = MemoryEntry {
                id: row.get(1)?,
                content: row.get(2)?,
                category: row.get(3)?,
                importance: row.get(4)?,
                created_at: row.get(5)?,
                updated_at: row.get(6)?,
            };
            map.entry(message_id).or_default().push(entry);
        }
        Ok(map)
    }

    /// Insert a scheduled job
    pub fn insert_scheduled_job(&self, job: &ScheduledJob) -> SqliteResult<()> {
        self.w().execute(
            &format!("INSERT INTO scheduled_jobs ({SCHEDULED_JOB_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)"),
            params![
                job.id,
                job.conversation_id,
                job.run_at_utc_secs,
                job.message,
                job.profile_name,
                job.title,
                job.status,
                job.created_at_utc_secs,
                job.updated_at_utc_secs,
                job.error_message,
                job.schedule,
                job.schedule_tz,
                job.paused,
                job.run_now,
                job.last_run_at_utc_secs,
                job.last_run_status,
                job.last_conversation_id,
            ],
        )?;
        Ok(())
    }

    pub fn get_scheduled_job(&self, id: &str) -> SqliteResult<Option<ScheduledJob>> {
        self.r()
            .query_row(
                &format!("SELECT {SCHEDULED_JOB_COLUMNS} FROM scheduled_jobs WHERE id = ?1"),
                params![id],
                scheduled_job_from_row,
            )
            .optional()
    }

    /// Save what the user can edit, plus status and next run. Returns false
    /// when the job is running (or gone).
    pub fn update_scheduled_job(&self, job: &ScheduledJob) -> SqliteResult<bool> {
        let changes = self.w().execute(
            "UPDATE scheduled_jobs SET conversation_id = ?2, run_at_utc_secs = ?3, message = ?4, profile_name = ?5, title = ?6, status = ?7, updated_at_utc_secs = ?8, schedule = ?9, schedule_tz = ?10, paused = ?11 WHERE id = ?1 AND status != 'running'",
            params![
                job.id,
                job.conversation_id,
                job.run_at_utc_secs,
                job.message,
                job.profile_name,
                job.title,
                job.status,
                job.updated_at_utc_secs,
                job.schedule,
                job.schedule_tz,
                job.paused,
            ],
        )?;
        Ok(changes > 0)
    }

    pub fn set_scheduled_job_paused(&self, id: &str, paused: bool, now_utc_secs: i64) -> SqliteResult<bool> {
        let changes = self.w().execute(
            "UPDATE scheduled_jobs SET paused = ?2, updated_at_utc_secs = ?3 WHERE id = ?1",
            params![id, paused, now_utc_secs],
        )?;
        Ok(changes > 0)
    }

    /// Make a job due immediately. Returns false when it is running (or gone).
    pub fn request_scheduled_job_run(&self, id: &str, now_utc_secs: i64) -> SqliteResult<bool> {
        let changes = self.w().execute(
            "UPDATE scheduled_jobs SET run_now = 1, status = 'pending', updated_at_utc_secs = ?2 WHERE id = ?1 AND status != 'running'",
            params![id, now_utc_secs],
        )?;
        Ok(changes > 0)
    }

    /// Get due scheduled jobs: planned time reached and not paused, or asked
    /// to run now.
    pub fn get_due_scheduled_jobs(
        &self,
        now_utc_secs: i64,
        limit: u32,
    ) -> SqliteResult<Vec<ScheduledJob>> {
        let conn = self.r();
        let mut stmt = conn.prepare(&format!(
            "SELECT {SCHEDULED_JOB_COLUMNS} FROM scheduled_jobs WHERE status = 'pending' AND (run_now = 1 OR (paused = 0 AND run_at_utc_secs <= ?1)) ORDER BY run_now DESC, run_at_utc_secs ASC LIMIT ?2",
        ))?;
        let rows = stmt.query_map(params![now_utc_secs, limit as i64], scheduled_job_from_row)?;
        rows.collect()
    }

    /// Mark job as running; returns true if the row was updated (idempotent take)
    pub fn set_scheduled_job_running(&self, id: &str, now_utc_secs: i64) -> SqliteResult<bool> {
        let changes = self.w().execute(
            "UPDATE scheduled_jobs SET status = 'running', run_now = 0, updated_at_utc_secs = ?1 WHERE id = ?2 AND status = 'pending'",
            params![now_utc_secs, id],
        )?;
        Ok(changes > 0)
    }

    /// Recover jobs left in 'running' state by a crash/restart: return them to
    /// 'pending' so the scheduler picks them up again (at-least-once
    /// semantics), also when the interrupted run was a "run now".
    /// Returns the number of recovered rows. Called once at startup.
    pub fn recover_stuck_running_jobs(&self, now_utc_secs: i64) -> SqliteResult<usize> {
        self.w().execute(
            "UPDATE scheduled_jobs SET status = 'pending', run_now = 1, updated_at_utc_secs = ?1, \
             error_message = 'recovered: server restarted while job was running' \
             WHERE status = 'running'",
            params![now_utc_secs],
        )
    }

    /// Remember the conversation a run uses.
    pub fn set_scheduled_job_conversation(&self, id: &str, conversation_id: &str) -> SqliteResult<()> {
        self.w().execute(
            "UPDATE scheduled_jobs SET last_conversation_id = ?2 WHERE id = ?1",
            params![id, conversation_id],
        )?;
        Ok(())
    }

    /// Record the end of a run and what the job does next.
    pub fn finish_scheduled_job(
        &self,
        id: &str,
        now_utc_secs: i64,
        status: &str,
        run_at_utc_secs: i64,
        last_run_status: &str,
        error_message: Option<&str>,
    ) -> SqliteResult<()> {
        self.w().execute(
            "UPDATE scheduled_jobs SET status = ?2, run_at_utc_secs = ?3, last_run_at_utc_secs = ?4, last_run_status = ?5, error_message = ?6, updated_at_utc_secs = ?4 WHERE id = ?1",
            params![id, status, run_at_utc_secs, now_utc_secs, last_run_status, error_message],
        )?;
        Ok(())
    }

    /// Delete a scheduled job by id. Returns true if a row was deleted.
    pub fn delete_scheduled_job(&self, id: &str) -> SqliteResult<bool> {
        let changes = self.w().execute("DELETE FROM scheduled_jobs WHERE id = ?1", params![id])?;
        Ok(changes > 0)
    }

    /// List scheduled jobs, optionally filtered by status: active ones first
    /// (soonest first), then finished ones (latest first).
    /// Pass `None` for status to return all statuses.
    pub fn list_scheduled_jobs(
        &self,
        status: Option<&str>,
        limit: usize,
    ) -> SqliteResult<Vec<ScheduledJob>> {
        let conn = self.r();
        let mut stmt = conn.prepare(&format!(
            "SELECT {SCHEDULED_JOB_COLUMNS} FROM scheduled_jobs WHERE (?1 IS NULL OR status = ?1) \
             ORDER BY status IN ('completed', 'failed'), \
             CASE WHEN status IN ('completed', 'failed') THEN -run_at_utc_secs ELSE run_at_utc_secs END \
             LIMIT ?2",
        ))?;
        let rows = stmt.query_map(params![status, limit as i64], scheduled_job_from_row)?;
        rows.collect()
    }

    /// Title of a conversation, `None` when it does not exist.
    pub fn conversation_title(&self, id: &str) -> SqliteResult<Option<String>> {
        self.r()
            .query_row("SELECT title FROM conversations WHERE id = ?1", params![id], |row| row.get(0))
            .optional()
    }

    /// Load the most recent `limit` messages from a conversation, skipping already-summarized
    /// messages (they are superseded by a summary message). Ordered oldest-first for readability.
    pub fn load_conversation_messages_limited(
        &self,
        conversation_id: &str,
        limit: usize,
    ) -> SqliteResult<Vec<Message>> {
        let conn = self.r();
        // Fetch the last `limit` rows DESC, then reverse so the caller gets oldest-first order.
        let mut stmt = conn.prepare(
            "SELECT id, conversation_id, role, content, embedding, created_at, tool_calls, tool_call_id, tool_name, tool_status, tool_params_json, tool_result_json, reasoning_content, is_summary, is_summarized, summarized_message_ids, summarized_count, attachments_json
             FROM messages
             WHERE conversation_id = ?1 AND is_summarized = 0
             ORDER BY created_at DESC
             LIMIT ?2",
        )?;
        let message_iter = stmt.query_map(params![conversation_id, limit as i64], |row| {
            let embedding_bytes: Option<Vec<u8>> = row.get(4)?;
            let embedding = embedding_bytes.map(|bytes| {
                bytes
                    .as_chunks::<4>().0.iter()
                    .map(|chunk| f32::from_le_bytes(*chunk))
                    .collect()
            });
            let tool_calls_json: Option<String> = row.get(6)?;
            let tool_calls = tool_calls_json
                .as_deref()
                .map(|json| serde_json::from_str(json).ok())
                .unwrap_or(None);
            let tool_params_json = Self::read_json_value(row.get(10)?);
            let tool_result_json = Self::read_json_value(row.get(11)?);
            let is_summary: i64 = row.get(13).unwrap_or(0);
            let is_summarized: i64 = row.get(14).unwrap_or(0);
            let summarized_message_ids_json: Option<String> = row.get(15)?;
            let summarized_message_ids = summarized_message_ids_json
                .as_deref()
                .and_then(|json| serde_json::from_str::<Vec<i64>>(json).ok());
            let summarized_count: Option<i64> = row.get(16)?;
            let attachments_json: Option<String> = row.get(17)?;
            let attachments = attachments_json
                .as_deref()
                .and_then(|json| serde_json::from_str::<Vec<Attachment>>(json).ok());
            Ok(Message {
                id: row.get(0)?,
                conversation_id: row.get(1)?,
                role: row.get(2)?,
                content: row.get(3)?,
                embedding,
                created_at: row.get(5)?,
                tool_calls,
                tool_call_id: row.get(7)?,
                tool_name: row.get(8)?,
                tool_status: row.get(9)?,
                tool_params_json,
                tool_result_json,
                reasoning_content: row.get(12)?,
                is_summary: is_summary != 0,
                is_summarized: is_summarized != 0,
                summarized_message_ids,
                summarized_count: summarized_count.map(|c| c as usize),
                attachments,
            })
        })?;
        let mut messages: Vec<Message> = message_iter.collect::<SqliteResult<_>>()?;
        messages.reverse();
        Ok(messages)
    }

    /// List conversations (metadata only, no messages), optionally filtered by a minimum
    /// `created_at` unix timestamp. Ordered by last_message DESC, created_at DESC.
    pub fn list_conversations_metadata(
        &self,
        limit: usize,
        after_date_secs: Option<i64>,
    ) -> SqliteResult<Vec<Conversation>> {
        let conn = self.r();
        let sql = "SELECT id, title, created_at, title_generated, profile_name, last_message, internal FROM conversations WHERE internal = 0 AND (?1 IS NULL OR created_at >= ?1) ORDER BY (last_message IS NULL), last_message DESC, created_at DESC LIMIT ?2";
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(params![after_date_secs, limit as i64], |row| {
            Ok(Conversation {
                id: row.get(0)?,
                title: row.get(1)?,
                created_at: row.get(2)?,
                title_generated: row.get::<_, i32>(3)? != 0,
                profile_name: row.get(4)?,
                last_message: row.get(5)?,
                internal: row.get::<_, i32>(6)? != 0,
            })
        })?;
        rows.collect()
    }
    /// Insert (or replace) an uploads-index row.
    pub fn insert_upload_record(&self, rec: &UploadRecord) -> SqliteResult<()> {
        let conn = self.w();
        conn.execute(
            "INSERT OR REPLACE INTO uploads_index (uid, conversation_key, sha256, ext, original_name, size_bytes, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                rec.uid,
                rec.conversation_key,
                rec.sha256,
                rec.ext,
                rec.original_name,
                rec.size_bytes,
                rec.created_at
            ],
        )?;
        Ok(())
    }

    /// Newest uploads-index row with the given content hash in one
    /// conversation subdir, for O(1) upload dedupe.
    pub fn find_upload_by_hash(
        &self,
        sha256: &str,
        conversation_key: &str,
    ) -> SqliteResult<Option<UploadRecord>> {
        let conn = self.r();
        let mut stmt = conn.prepare(
            "SELECT uid, conversation_key, sha256, ext, original_name, size_bytes, created_at
             FROM uploads_index WHERE sha256 = ?1 AND conversation_key = ?2
             ORDER BY created_at DESC LIMIT 1",
        )?;
        let mut rows = stmt.query_map(params![sha256, conversation_key], |row| {
            Ok(UploadRecord {
                uid: row.get(0)?,
                conversation_key: row.get(1)?,
                sha256: row.get(2)?,
                ext: row.get(3)?,
                original_name: row.get(4)?,
                size_bytes: row.get(5)?,
                created_at: row.get(6)?,
            })
        })?;
        rows.next().transpose()
    }

    /// The name a file had when it was uploaded.
    pub fn upload_name(&self, uid: &str) -> SqliteResult<Option<String>> {
        self.r()
            .query_row("SELECT original_name FROM uploads_index WHERE uid = ?1", params![uid], |row| row.get(0))
            .optional()
            .map(|name: Option<String>| name.filter(|n| !n.trim().is_empty()))
    }

    /// Whether any message still refers to an uploaded file.
    pub fn upload_in_use(&self, uid: &str) -> SqliteResult<bool> {
        self.r().query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE attachments_json IS NOT NULL AND instr(attachments_json, ?1) > 0)",
            params![uid],
            |row| row.get(0),
        )
    }

    /// Row id and attachments of every message that has any, optionally in
    /// one conversation only.
    pub fn messages_with_attachments(
        &self,
        conversation_id: Option<&str>,
    ) -> SqliteResult<Vec<(i64, Vec<crate::llm::Attachment>)>> {
        let conn = self.r();
        let mut stmt = conn.prepare(
            "SELECT id, attachments_json FROM messages WHERE attachments_json IS NOT NULL AND (?1 IS NULL OR conversation_id = ?1)",
        )?;
        let rows = stmt.query_map(params![conversation_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        Ok(rows
            .collect::<SqliteResult<Vec<_>>>()?
            .into_iter()
            .filter_map(|(id, json)| Some((id, serde_json::from_str(&json).ok()?)))
            .collect())
    }

    /// Remove an uploads-index row by uid.
    pub fn delete_upload_record(&self, uid: &str) -> SqliteResult<()> {
        let conn = self.w();
        conn.execute(
            "DELETE FROM uploads_index WHERE uid = ?1",
            params![uid],
        )?;
        Ok(())
    }

    /// Remove every uploads-index row for one conversation subdir.
    /// Returns the number of rows removed.
    pub fn delete_upload_records_for_conversation(
        &self,
        conversation_key: &str,
    ) -> SqliteResult<usize> {
        let conn = self.w();
        let n = conn.execute(
            "DELETE FROM uploads_index WHERE conversation_key = ?1",
            params![conversation_key],
        )?;
        Ok(n)
    }
}

#[derive(Default)]
pub struct MessageMetadata<'a> {
    pub tool_calls: Option<&'a [ToolCall]>,
    pub tool_call_id: Option<&'a str>,
    pub tool_name: Option<&'a str>,
    pub tool_status: Option<&'a str>,
    pub tool_params_json: Option<&'a Value>,
    pub tool_result_json: Option<&'a Value>,
    pub reasoning_content: Option<&'a str>, // For DeepSeek thinking/reasoning content
    pub attachments: Option<&'a [Attachment]>,
}


impl SqliteStorage {
    fn read_json_value(raw: Option<String>) -> Option<Value> {
        raw.and_then(|json| match serde_json::from_str(&json) {
            Ok(value) => Some(value),
            Err(err) => {
                tracing::warn!("Failed to deserialize JSON payload: {}", err);
                None
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_sqlite_storage() -> SqliteResult<()> {
        // Create a temporary database
        let temp_dir = std::env::temp_dir();
        let db_path = temp_dir.join("test_cosmic_llm.db");

        // Remove existing test database
        let _ = fs::remove_file(&db_path);

        // Create storage
        let storage = SqliteStorage::new(&db_path)?;

        // Test conversation creation
        let conv_id = storage.insert_conversation_with_profile("Test Conversation", None, false)?;
        assert!(!conv_id.is_empty());

        // Test message insertion
        storage.insert_message_with_metadata(
            &conv_id,
            "user",
            "Hello, world!",
            None,
            &MessageMetadata::default(),
        )?;
        storage.insert_message_with_metadata(
            &conv_id,
            "assistant",
            "Hi there!",
            None,
            &MessageMetadata::default(),
        )?;

        // Test loading conversation
        let messages = storage.load_conversation(&conv_id)?;
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[0].content, "Hello, world!");
        assert_eq!(messages[1].role, "assistant");
        assert_eq!(messages[1].content, "Hi there!");

        // Test search
        let snippets = storage.search_history("Hello", 10, false)?;
        assert_eq!(snippets.len(), 1);
        assert_eq!(snippets[0].content, "Hello, world!");

        // Test title update
        let updated = storage.update_title(&conv_id, "Updated Title")?;
        assert!(updated);

        // Test conversation retrieval
        let conversation = storage.get_conversation(&conv_id)?;
        let conv = conversation.ok_or_else(|| {
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERNAL),
                Some("Conversation should exist after update".to_string()),
            )
        })?;
        assert_eq!(conv.title, "Updated Title");

        // Test conversation listing
        let conversations = storage.list_conversations_paginated(None, None, false)?;
        assert_eq!(conversations.len(), 1);

        // Test conversation deletion
        let deleted = storage.delete_conversation(&conv_id)?;
        assert!(deleted);

        // Verify deletion
        let conversations_after = storage.list_conversations_paginated(None, None, false)?;
        assert_eq!(conversations_after.len(), 0);

        // Clean up
        let _ = fs::remove_file(&db_path);

        Ok(())
    }

    #[test]
    fn summarized_turns_remain_searchable_for_recovery() -> SqliteResult<()> {
        let temp_dir = std::env::temp_dir();
        let db_path = temp_dir.join("test_recovery_search.db");
        let _ = fs::remove_file(&db_path);

        let storage = SqliteStorage::new(&db_path)?;
        let conv_id = storage.insert_conversation_with_profile("Recovery", None, false)?;

        storage.insert_message_with_metadata(
            &conv_id,
            "user",
            "the deploy token is anthraxword",
            None,
            &MessageMetadata::default(),
        )?;
        storage.insert_message_with_metadata(
            &conv_id,
            "assistant",
            "noted",
            None,
            &MessageMetadata::default(),
        )?;

        let msgs = storage.load_conversation(&conv_id)?;
        let summary_at = msgs.last().unwrap().created_at + 1;
        storage.perform_summarization(&conv_id, &msgs, "compacted summary", summary_at)?;

        // The LLM payload view folds the summarized turns away...
        let payload = storage.load_conversation_messages_limited(&conv_id, 1000)?;
        assert!(
            payload.iter().all(|m| !m.content.contains("anthraxword")),
            "summarized turns must leave the payload"
        );

        // ...but FTS recovery still finds them, which the compaction recovery
        // pointer relies on (`search_history`).
        let hits = storage.search_history("anthraxword", 10, false)?;
        assert!(
            hits.iter().any(|s| s.content.contains("anthraxword")),
            "summarized turns must stay searchable for recovery"
        );

        let _ = fs::remove_file(&db_path);
        Ok(())
    }

    #[test]
    fn latest_usage_anchor_returns_newest_real_usage() -> SqliteResult<()> {        let temp_dir = std::env::temp_dir();
        let db_path = temp_dir.join("test_usage_anchor.db");
        let _ = fs::remove_file(&db_path);
        let storage = SqliteStorage::new(&db_path)?;
        let conv = uuid::Uuid::new_v4();
        let conv_str = conv.to_string();

        let rec = |started: i64, prompt: Option<u32>, estimate: Option<usize>| {
            crate::llm::LlmCallRecord {
                call_id: uuid::Uuid::new_v4(),
                conversation_id: Some(conv),
                provider: "anthropic".to_string(),
                model: "claude".to_string(),
                streaming: false,
                started_at: started,
                finished_at: started,
                duration_ms: 1,
                ttfb_ms: None,
                http_status: Some(200),
                request_id: None,
                messages_in: 1,
                tool_count: 0,
                context_tokens_estimate: estimate,
                prompt_tokens: prompt,
                completion_tokens: Some(1),
                total_tokens: prompt.map(|p| p + 1),
                finish_reason: Some("stop".to_string()),
                tool_calls_emitted: 0,
                bytes_in: 0,
                outcome: crate::llm::observability::CallOutcome::Success,
                error_kind: None,
                error_message: None,
            }
        };

        storage.insert_llm_call(&rec(100, Some(900), Some(1000)))?;
        storage.insert_llm_call(&rec(200, Some(1800), Some(2000)))?;
        // Newest has no estimate -> must be skipped for the anchor.
        storage.insert_llm_call(&rec(300, Some(9999), None))?;

        assert_eq!(storage.latest_usage_anchor(&conv_str)?, Some((1800, 2000)));

        let _ = fs::remove_file(&db_path);
        Ok(())
    }

    #[test]
    fn image_description_cache_roundtrip() -> SqliteResult<()> {
        let temp_dir = std::env::temp_dir();
        let db_path = temp_dir.join("test_image_desc_cache.db");
        let _ = fs::remove_file(&db_path);
        let storage = SqliteStorage::new(&db_path)?;

        assert_eq!(storage.get_image_description("hash-1")?, None);
        storage.upsert_image_description("hash-1", "a red square", 1)?;
        assert_eq!(
            storage.get_image_description("hash-1")?,
            Some("a red square".to_string())
        );
        // Upsert refreshes the cached description.
        storage.upsert_image_description("hash-1", "a blue circle", 2)?;
        assert_eq!(
            storage.get_image_description("hash-1")?,
            Some("a blue circle".to_string())
        );

        let _ = fs::remove_file(&db_path);
        Ok(())
    }

    #[test]
    fn test_embedding_storage() -> SqliteResult<()> {
        let temp_dir = std::env::temp_dir();
        let db_path = temp_dir.join("test_embeddings.db");
        let _ = fs::remove_file(&db_path);

        let storage = SqliteStorage::new(&db_path)?;
        let conv_id = storage.insert_conversation_with_profile("Embedding Test", None, false)?;

        // Test with embedding
        let embedding = vec![0.1, 0.2, 0.3, 0.4];
        storage.insert_message_with_metadata(
            &conv_id,
            "user",
            "Test with embedding",
            Some(&embedding),
            &MessageMetadata::default(),
        )?;

        let messages = storage.load_conversation(&conv_id)?;
        assert_eq!(messages.len(), 1);
        let msg_embedding = messages[0].embedding.as_ref().ok_or_else(|| {
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERNAL),
                Some("Message embedding should exist".to_string()),
            )
        })?;
        assert_eq!(msg_embedding, &embedding);

        let _ = fs::remove_file(&db_path);
        Ok(())
    }

    #[test]
    fn reset_vector_tables_switches_dimension_and_keeps_chunks() -> SqliteResult<()> {
        let db_path = std::env::temp_dir().join(format!("vec_dim_test_{}.db", Uuid::new_v4()));
        let open = |dim| {
            let settings = SqliteSettings { embedding_dimension: Some(dim), ..Default::default() };
            SqliteStorage::new_with_settings(&db_path, &settings)
        };
        let old = open(4)?;
        old.insert_memory_vec_row(1, &[0.0; 4])?;
        old.insert_attachment_doc_chunk(AttachmentDocChunk {
            conversation_id: "c",
            attachment_uid: "a",
            file_name: "f.txt",
            chunk_index: 0,
            text: "hello",
            content_hash: "h",
            embedding: &[0.0; 4],
        })?;
        drop(old);

        let new = open(3)?;
        assert!(new.insert_memory_vec_row(2, &[0.0; 3]).is_err(), "table still has the old dimension");
        new.reset_vector_tables()?;
        new.insert_memory_vec_row(1, &[0.0; 3])?;
        let chunks = new.list_attachment_doc_chunk_texts()?;
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].1, "hello");
        new.insert_attachment_doc_vec_row(chunks[0].0, &[0.0; 3])?;
        assert_eq!(new.search_attachment_chunks_by_vector("c", &[0.0; 3], 5, None)?.len(), 1);
        let _ = fs::remove_file(&db_path);
        Ok(())
    }

    #[test]
    fn wal_mode_enabled_when_requested() -> SqliteResult<()> {
        let db_path = std::env::temp_dir().join(format!("wal_mode_test_{}.db", Uuid::new_v4()));
        let settings = SqliteSettings {
            wal_enabled: true,
            wal_autocheckpoint: 5,
            busy_timeout_ms: 1_000,
            embedding_dimension: None,
        };
        let storage = SqliteStorage::new_with_settings(&db_path, &settings)?;
        let mode: String = storage
            .w()
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
        assert_eq!(mode.to_lowercase(), "wal");
        let _ = fs::remove_file(&db_path);
        Ok(())
    }

    #[test]
    fn test_internal_conversation_filtering() -> SqliteResult<()> {
        let temp_dir = std::env::temp_dir();
        let db_path = temp_dir.join("test_internal_conv.db");
        let _ = fs::remove_file(&db_path);

        let storage = SqliteStorage::new(&db_path)?;
        let public_id =
            storage.insert_conversation_with_profile("Public chat", None, false)?;
        let internal_id =
            storage.insert_conversation_with_profile("Transient chat", None, true)?;

        storage.insert_message_with_metadata(
            &public_id,
            "user",
            "public hello",
            None,
            &MessageMetadata::default(),
        )?;
        storage.insert_message_with_metadata(
            &internal_id,
            "user",
            "secret hello",
            None,
            &MessageMetadata::default(),
        )?;

        let default_list = storage.list_conversations_paginated(None, None, false)?;
        assert_eq!(default_list.len(), 1);
        assert_eq!(default_list[0].id, public_id);

        let all_list = storage.list_conversations_paginated(None, None, true)?;
        assert_eq!(all_list.len(), 2);

        assert_eq!(default_list[0].preview.as_deref(), Some("public hello"));
        storage.insert_message_with_metadata(
            &public_id,
            "assistant",
            &format!("newest {}", "ż".repeat(5000)),
            None,
            &MessageMetadata::default(),
        )?;
        let empty_id = storage.insert_conversation_with_profile("Empty", None, false)?;
        let list = storage.list_conversations_paginated(None, None, false)?;
        assert_eq!(list[0].id, public_id, "without messages comes last");
        let preview = list[0].preview.as_deref().unwrap();
        assert!(preview.starts_with("newest ż"));
        assert_eq!(preview.chars().count(), 200, "only the beginning is read");
        assert_eq!((list[1].id.as_str(), &list[1].preview), (empty_id.as_str(), &None));
        let page = storage.list_conversations_paginated(Some(1), Some(1), false)?;
        assert_eq!((page.len(), &page[0].id), (1, &empty_id));
        assert!(storage.delete_conversation(&empty_id)?);

        let public_search = storage.search_history("hello", 10, false)?;
        assert_eq!(public_search.len(), 1);
        assert_eq!(public_search[0].conversation_id, public_id);

        let all_search = storage.search_history("hello", 10, true)?;
        assert_eq!(all_search.len(), 2);

        assert!(storage.set_conversation_internal(&public_id, true)?);
        let after_mark = storage.list_conversations_paginated(None, None, false)?;
        assert!(after_mark.is_empty());

        assert!(storage.set_conversation_internal(&public_id, false)?);
        let after_unmark = storage.list_conversations_paginated(None, None, false)?;
        assert_eq!(after_unmark.len(), 1);

        let _ = fs::remove_file(&db_path);
        Ok(())
    }

    #[test]
    fn stuck_running_jobs_recovered_to_pending() -> SqliteResult<()> {
        let temp_dir = std::env::temp_dir();
        let db_path = temp_dir.join("test_sched_recover.db");
        let _ = fs::remove_file(&db_path);

        let storage = SqliteStorage::new(&db_path)?;
        let now = 1_700_000_000i64;

        let job = ScheduledJob {
            id: "job-stuck".to_string(),
            conversation_id: None,
            run_at_utc_secs: now - 60,
            message: "do the thing".to_string(),
            profile_name: None,
            title: None,
            status: "pending".to_string(),
            created_at_utc_secs: now - 120,
            updated_at_utc_secs: now - 120,
            error_message: None,
            schedule: None,
            ..ScheduledJob::default()
        };
        storage.insert_scheduled_job(&job)?;

        // Simulate the scheduler taking the job, then the process crashing.
        assert!(storage.set_scheduled_job_running(&job.id, now)?);
        assert!(storage
            .get_due_scheduled_jobs(now + 1000, 10)?
            .is_empty(), "running job must not be re-picked before recovery");

        // Startup recovery returns it to 'pending' so it can run again.
        let recovered = storage.recover_stuck_running_jobs(now + 1)?;
        assert_eq!(recovered, 1);
        let due = storage.get_due_scheduled_jobs(now + 1000, 10)?;
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, job.id);

        // Idempotent: nothing left to recover.
        assert_eq!(storage.recover_stuck_running_jobs(now + 2)?, 0);

        let _ = fs::remove_file(&db_path);
        Ok(())
    }

    #[test]
    fn fts_query_escapes_user_input() {
        assert_eq!(
            fts_match_query("hello world").as_deref(),
            Some("\"hello\" OR \"world\"")
        );
        assert_eq!(
            fts_match_query("say \"hi\"").as_deref(),
            Some("\"say\" OR \"\"\"hi\"\"\"")
        );
        assert_eq!(fts_match_query("NEAR(a b)").as_deref(), Some("\"NEAR(a\" OR \"b)\""));
        assert!(fts_match_query("   ").is_none());
        assert!(fts_match_query("").is_none());
    }

    #[test]
    fn search_with_fts_syntax_chars_does_not_error() -> SqliteResult<()> {
        let temp_dir = std::env::temp_dir();
        let db_path = temp_dir.join(format!("test_fts_escape_{}.db", std::process::id()));
        let _ = fs::remove_file(&db_path);

        let storage = SqliteStorage::new(&db_path)?;
        let conv = storage.insert_conversation_with_profile("FTS", None, false)?;
        storage.insert_message_with_metadata(
            &conv,
            "user",
            "hello world",
            None,
            &MessageMetadata::default(),
        )?;

        // These raw inputs used to raise FTS5 syntax errors; now they are
        // escaped into literal phrase queries and simply match nothing.
        for q in ["\"unbalanced", "NEAR(a b)", "*", "col:foo", "a\"b", "-x", "^y"] {
            let r = storage.search_history(q, 10, false);
            assert!(r.is_ok(), "query {q:?} errored: {:?}", r.err());
        }
        // Normal search still works.
        assert_eq!(storage.search_history("hello", 10, false)?.len(), 1);

        // Memory search path is escaped too.
        let r = storage.search_memory_paginated(&["\"weird".to_string(), "NEAR(a".to_string()], 10, 0);
        assert!(r.is_ok(), "memory search errored: {:?}", r.err());

        let _ = fs::remove_file(&db_path);
        Ok(())
    }
}
