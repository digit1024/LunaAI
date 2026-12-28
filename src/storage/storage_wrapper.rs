use chrono::{DateTime, Utc};
use rusqlite::Result as SqliteResult;
use std::path::Path;
use tracing;
use uuid::Uuid;

use super::conversation_storage::{Conversation as FileConversation, StoredMessage};
use super::sqlite_storage_simple::{MessageMetadata, ScheduledJob, SqliteSettings, SqliteStorage};

/// Deterministic pseudo-UUID for a message rowid:
/// `00000000-0000-0000-0000-{rowid:012x}`. Single canonical rowid<->UUID
/// mapping shared by storage and server code (previously duplicated inline
/// in four places).
pub fn rowid_to_message_uuid(rowid: i64) -> Uuid {
    let hex_id = format!("{:012x}", rowid.min(0xffffffffffff));
    let uuid_str = format!("00000000-0000-0000-0000-{hex_id}");
    Uuid::parse_str(&uuid_str).unwrap_or_else(|_| Uuid::new_v4())
}

/// Inverse of [`rowid_to_message_uuid`]: extract the rowid from the last UUID
/// group. Returns None when the last group is not 12 hex digits.
pub fn message_uuid_to_rowid(id: &Uuid) -> Option<i64> {
    let s = id.to_string();
    let suffix = s.rsplit('-').next()?;
    if suffix.len() == 12 {
        i64::from_str_radix(suffix, 16).ok()
    } else {
        None
    }
}

/// Wrapper that provides compatibility with the existing file-based storage API
pub struct Storage {
    sqlite: SqliteStorage,
}

impl Storage {
    /// Create a new storage instance with custom SQLite settings
    pub fn new_with_settings<P: AsRef<Path>>(
        db_path: P,
        settings: SqliteSettings,
    ) -> SqliteResult<Self> {
        let sqlite = SqliteStorage::new_with_settings(db_path, &settings)?;
        Ok(Self { sqlite })
    }

    pub fn new_default_with_settings(settings: SqliteSettings) -> SqliteResult<Self> {
        let db_path = Self::default_db_path();
        Self::new_with_settings(db_path, settings)
    }

    fn default_db_path() -> std::path::PathBuf {
        dirs::data_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("cosmic_llm")
            .join("conversations.db")
    }

    /// Create a new conversation with profile
    pub fn create_conversation_with_profile(
        &self,
        title: String,
        profile_name: Option<&str>,
        internal: bool,
    ) -> SqliteResult<Uuid> {
        let id_str = self
            .sqlite
            .insert_conversation_with_profile(&title, profile_name, internal)?;
        Uuid::parse_str(&id_str)
            .map_err(|e| rusqlite::Error::InvalidParameterName(format!("Invalid UUID: {}", e)))
    }

    /// Create an internal worker conversation (hidden from UI and deep sleep).
    pub fn create_internal_conversation(
        &self,
        title: String,
        profile_name: Option<&str>,
    ) -> SqliteResult<Uuid> {
        self.sqlite
            .create_internal_conversation(&title, profile_name)
    }

    /// Get a conversation by ID
    pub fn get_conversation(&self, id: &Uuid) -> SqliteResult<Option<FileConversation>> {
        let id_str = id.to_string();
        if let Some(db_conv) = self.sqlite.get_conversation(&id_str)? {
            let messages = self.sqlite.load_conversation(&id_str)?;

            let stored_messages: Vec<StoredMessage> = messages
                .into_iter()
                .map(|msg| StoredMessage {
                    // Deterministic UUID from rowid ensures stable IDs across loads
                    id: rowid_to_message_uuid(msg.id),
                    role: msg.role,
                    content: msg.content,
                    timestamp: DateTime::from_timestamp(msg.created_at, 0).unwrap_or_else(Utc::now),
                    tool_calls: msg.tool_calls,
                    tool_call_id: msg.tool_call_id,
                    tool_name: msg.tool_name,
                    tool_status: msg.tool_status,
                    tool_params_json: msg.tool_params_json.clone(),
                    tool_result_json: msg.tool_result_json.clone(),
                    reasoning_content: msg.reasoning_content.clone(),
                    is_summary: msg.is_summary,
                    is_summarized: msg.is_summarized,
                    summarized_count: msg.summarized_count,
                    attachments: msg.attachments.clone(),
                })
                .collect();

            let updated_at_secs = db_conv.last_message.unwrap_or(db_conv.created_at);
            let conversation = FileConversation {
                id: *id,
                title: db_conv.title,
                created_at: DateTime::from_timestamp(db_conv.created_at, 0)
                    .unwrap_or_else(Utc::now),
                updated_at: DateTime::from_timestamp(updated_at_secs, 0).unwrap_or_else(Utc::now),
                messages: stored_messages,
                turns: Vec::new(), // Turns are not yet migrated to SQLite
                profile_name: db_conv.profile_name.clone(),
                internal: db_conv.internal,
            };

            Ok(Some(conversation))
        } else {
            Ok(None)
        }
    }

    /// List conversations with pagination
    pub fn list_conversations_paginated(
        &self,
        offset: Option<usize>,
        limit: Option<usize>,
        include_internal: bool,
    ) -> SqliteResult<Vec<FileConversation>> {
        let db_conversations =
            self.sqlite
                .list_conversations_paginated(offset, limit, include_internal)?;
        let mut conversations = Vec::new();

        for db_conv in db_conversations {
            let id = Uuid::parse_str(&db_conv.id).map_err(|e| {
                rusqlite::Error::InvalidParameterName(format!("Invalid UUID: {}", e))
            })?;

            let messages = self.sqlite.load_conversation(&db_conv.id)?;
            let stored_messages: Vec<StoredMessage> = messages
                .into_iter()
                .map(|msg| StoredMessage {
                    // Deterministic UUID from rowid ensures stable IDs across loads
                    id: rowid_to_message_uuid(msg.id),
                    role: msg.role,
                    content: msg.content,
                    timestamp: DateTime::from_timestamp(msg.created_at, 0).unwrap_or_else(Utc::now),
                    tool_calls: msg.tool_calls,
                    tool_call_id: msg.tool_call_id,
                    tool_name: msg.tool_name,
                    tool_status: msg.tool_status,
                    tool_params_json: msg.tool_params_json.clone(),
                    tool_result_json: msg.tool_result_json.clone(),
                    reasoning_content: msg.reasoning_content.clone(),
                    is_summary: msg.is_summary,
                    is_summarized: msg.is_summarized,
                    summarized_count: msg.summarized_count,
                    attachments: msg.attachments.clone(),
                })
                .collect();

            let updated_at_secs = db_conv.last_message.unwrap_or(db_conv.created_at);
            let conversation = FileConversation {
                id,
                title: db_conv.title,
                created_at: DateTime::from_timestamp(db_conv.created_at, 0)
                    .unwrap_or_else(Utc::now),
                updated_at: DateTime::from_timestamp(updated_at_secs, 0).unwrap_or_else(Utc::now),
                messages: stored_messages,
                turns: Vec::new(), // Turns are not yet migrated to SQLite
                profile_name: db_conv.profile_name.clone(),
                internal: db_conv.internal,
            };

            conversations.push(conversation);
        }

        Ok(conversations)
    }

    /// Update conversation title
    pub fn update_conversation_title(&self, id: &Uuid, title: String) -> SqliteResult<bool> {
        let id_str = id.to_string();
        self.sqlite.update_title(&id_str, &title)
    }

    /// Update conversation profile
    pub fn update_conversation_profile(
        &self,
        id: &Uuid,
        profile_name: Option<&str>,
    ) -> SqliteResult<bool> {
        let id_str = id.to_string();
        self.sqlite.update_profile(&id_str, profile_name)
    }

    /// Set whether a conversation is internal (transient).
    pub fn set_conversation_internal(&self, id: &Uuid, internal: bool) -> SqliteResult<bool> {
        let id_str = id.to_string();
        self.sqlite.set_conversation_internal(&id_str, internal)
    }

    /// Add a message to a conversation. Returns the new message's ID (as Uuid, same format as in get_conversation).
    pub fn add_message_to_conversation(
        &self,
        conversation_id: &Uuid,
        role: String,
        content: String,
    ) -> SqliteResult<Uuid> {
        self.add_message_with_metadata(
            conversation_id,
            role,
            content,
            None,
            MessageMetadata::default(),
        )
    }

    /// Add a message with metadata. Returns the new message's ID (as Uuid).
    pub fn add_message_with_metadata(
        &self,
        conversation_id: &Uuid,
        role: String,
        content: String,
        embedding: Option<&[f32]>,
        metadata: MessageMetadata<'_>,
    ) -> SqliteResult<Uuid> {
        let id_str = conversation_id.to_string();
        let rowid = self
            .sqlite
            .insert_message_with_metadata(&id_str, &role, &content, embedding, &metadata)?;
        Ok(rowid_to_message_uuid(rowid))
    }

    /// Delete a conversation
    /// Delete messages by database row ids (e.g. incomplete tool-tail repair).
    pub fn delete_messages(&self, message_ids: &[i64]) -> SqliteResult<usize> {
        self.sqlite.delete_messages(message_ids)
    }

    /// Replace the stored attachments of a message (e.g. after vision
    /// descriptions arrived post-persist). `message_id` is the rowid.
    pub fn update_message_attachments(
        &self,
        message_id: i64,
        attachments: &[crate::llm::Attachment],
    ) -> SqliteResult<bool> {
        self.sqlite
            .update_message_attachments(message_id, attachments)
    }

    pub fn delete_conversation(&self, conversation_id: &Uuid) -> SqliteResult<bool> {
        let id_str = conversation_id.to_string();
        self.sqlite.delete_conversation(&id_str)
    }

    /// Truncate conversation: delete all messages up to and including the specified message
    pub fn truncate_conversation(
        &self,
        conversation_id: &Uuid,
        message_id: &Uuid,
    ) -> SqliteResult<usize> {
        let conv_id_str = conversation_id.to_string();
        let msg_id_str = message_id.to_string();

        tracing::debug!(
            "Truncating conversation {} at message {}",
            conv_id_str,
            msg_id_str
        );

        // Load all messages to find which one matches the UUID
        // (UUIDs are generated from i64 rowid in get_conversation)
        let messages = self.sqlite.load_conversation(&conv_id_str)?;

        tracing::debug!("Loaded {} messages from conversation", messages.len());

        // Find the target message by matching UUID
        // Since UUIDs are generated from i64 rowid, we need to convert each message's rowid to UUID
        // and compare with the target message_id
        let target_msg = messages
            .iter()
            .find(|msg| rowid_to_message_uuid(msg.id) == *message_id);

        if let Some(target) = target_msg {
            // Use the rowid directly for deletion
            let target_rowid = target.id;
            tracing::info!(
                "Found target message with rowid: {}, timestamp: {}",
                target_rowid,
                target.created_at
            );

            // Delete all messages including and AFTER this one using the sqlite method
            let changes = self
                .sqlite
                .truncate_conversation_by_rowid(&conv_id_str, target_rowid)?;

            tracing::info!(
                "Deleted {} messages from rowid {} (inclusive)",
                changes,
                target_rowid
            );
            Ok(changes)
        } else {
            tracing::warn!(
                "Message with UUID {} not found in conversation {} (checked {} messages)",
                msg_id_str,
                conv_id_str,
                messages.len()
            );

            // Debug: log all message IDs to help troubleshoot
            for (idx, msg) in messages.iter().enumerate() {
                let id_str = msg.id.to_string();
                let uuid_str = match Uuid::parse_str(&id_str) {
                    Ok(uuid) => uuid.to_string(),
                    Err(_) => format!("<invalid-uuid:{}>", id_str),
                };
                tracing::debug!("  Message {}: rowid={}, uuid={}", idx, msg.id, uuid_str);
            }

            Ok(0)
        }
    }

    /// Search conversation history
    pub fn search_history(
        &self,
        query: &str,
        limit: usize,
        include_internal: bool,
    ) -> SqliteResult<Vec<super::sqlite_storage_simple::Snippet>> {
        self.sqlite
            .search_history(query, limit, include_internal)
    }

    /// Load the most recent `limit` messages from a conversation (oldest-first order).
    pub fn load_conversation_messages_limited(
        &self,
        conversation_id: &str,
        limit: usize,
    ) -> SqliteResult<Vec<super::sqlite_storage_simple::Message>> {
        self.sqlite
            .load_conversation_messages_limited(conversation_id, limit)
    }

    /// List conversations (metadata only — no messages loaded), optionally filtered by
    /// a minimum creation date expressed as a unix timestamp.
    pub fn list_conversations_metadata(
        &self,
        limit: usize,
        after_date_secs: Option<i64>,
    ) -> SqliteResult<Vec<super::sqlite_storage_simple::Conversation>> {
        self.sqlite.list_conversations_metadata(limit, after_date_secs)
    }

    /// List scheduled jobs, optionally filtered by status (pass `None` for all statuses).
    pub fn list_scheduled_jobs(
        &self,
        status: Option<&str>,
        limit: usize,
    ) -> SqliteResult<Vec<super::sqlite_storage_simple::ScheduledJob>> {
        self.sqlite.list_scheduled_jobs(status, limit)
    }

    /// Get conversations without generated titles
    pub fn get_conversations_without_title(&self) -> SqliteResult<Vec<Uuid>> {
        let db_conversations = self.sqlite.get_conversations_without_title()?;
        let mut conversation_ids = Vec::new();

        for db_conv in db_conversations {
            let id = Uuid::parse_str(&db_conv.id).map_err(|e| {
                rusqlite::Error::InvalidParameterName(format!("Invalid UUID: {}", e))
            })?;
            conversation_ids.push(id);
        }

        Ok(conversation_ids)
    }

    /// Update conversation title and set title_generated flag
    pub fn update_conversation_title_and_flag(&self, id: &Uuid, title: &str) -> SqliteResult<bool> {
        let id_str = id.to_string();
        self.sqlite
            .update_conversation_title_and_flag(&id_str, title)
    }

    /// Load messages for a conversation (exposed for title generation)
    pub fn load_conversation_messages(
        &self,
        conversation_id: &str,
    ) -> SqliteResult<Vec<super::sqlite_storage_simple::Message>> {
        self.sqlite.load_conversation(conversation_id)
    }

    /// Perform summarization: delete old messages and insert summary
    pub fn perform_summarization(
        &self,
        conversation_id: &str,
        messages_to_summarize: &[super::sqlite_storage_simple::Message],
        summary_content: &str,
        summary_created_at: i64,
    ) -> SqliteResult<()> {
        self.sqlite.perform_summarization(
            conversation_id,
            messages_to_summarize,
            summary_content,
            summary_created_at,
        )
    }

    // ── Long-term memory methods ──

    /// Store a memory entry
    pub fn store_memory(
        &self,
        content: &str,
        category: Option<&str>,
        importance: Option<i32>,
    ) -> SqliteResult<super::sqlite_storage_simple::MemoryEntry> {
        self.sqlite.store_memory(content, category, importance)
    }

    /// Search memory via FTS5
    pub fn search_memory(
        &self,
        keywords: &[String],
        limit: usize,
    ) -> SqliteResult<Vec<super::sqlite_storage_simple::MemoryEntry>> {
        self.sqlite.search_memory(keywords, limit)
    }

    /// Search memory via FTS5 with pagination.
    pub fn search_memory_paginated(
        &self,
        keywords: &[String],
        limit: usize,
        offset: usize,
    ) -> SqliteResult<Vec<super::sqlite_storage_simple::MemoryEntry>> {
        self.sqlite.search_memory_paginated(keywords, limit, offset)
    }

    /// Search memory by category
    pub fn search_memory_by_category(
        &self,
        category: &str,
        limit: usize,
    ) -> SqliteResult<Vec<super::sqlite_storage_simple::MemoryEntry>> {
        self.sqlite.search_memory_by_category(category, limit)
    }

    /// Delete a memory entry by ID
    pub fn delete_memory(&self, memory_id: i64) -> SqliteResult<bool> {
        self.sqlite.delete_memory(memory_id)
    }

    /// List all memory entries
    pub fn list_memory(
        &self,
        limit: usize,
    ) -> SqliteResult<Vec<super::sqlite_storage_simple::MemoryEntry>> {
        self.sqlite.list_memory(limit)
    }

    /// List memory entries with pagination.
    pub fn list_memory_paginated(
        &self,
        limit: usize,
        offset: usize,
    ) -> SqliteResult<Vec<super::sqlite_storage_simple::MemoryEntry>> {
        self.sqlite.list_memory_paginated(limit, offset)
    }

    /// Fetch a single memory entry by ID.
    pub fn get_memory_by_id(
        &self,
        memory_id: i64,
    ) -> SqliteResult<Option<super::sqlite_storage_simple::MemoryEntry>> {
        self.sqlite.get_memory_by_id(memory_id)
    }

    /// Return (id, title) pairs for the given conversation IDs.
    pub fn get_conversation_titles(
        &self,
        ids: &[String],
    ) -> SqliteResult<Vec<(String, String)>> {
        self.sqlite.get_conversation_titles(ids)
    }

    /// Update a memory entry
    pub fn update_memory(
        &self,
        memory_id: i64,
        content: &str,
        category: Option<&str>,
        importance: i32,
    ) -> SqliteResult<bool> {
        self.sqlite
            .update_memory(memory_id, content, category, importance)
    }

    /// Insert a row into memory_vec (vector index). Call after store_memory when embedding is enabled.
    pub fn insert_memory_vec_row(&self, memory_id: i64, embedding: &[f32]) -> SqliteResult<()> {
        self.sqlite.insert_memory_vec_row(memory_id, embedding)
    }

    /// Update a row in memory_vec. Call after update_memory when embedding is enabled.
    pub fn update_memory_vec_row(&self, memory_id: i64, embedding: &[f32]) -> SqliteResult<()> {
        self.sqlite.update_memory_vec_row(memory_id, embedding)
    }

    /// Search memories by vector similarity (KNN).
    /// If max_distance is Some, only returns entries with distance <= max_distance.
    pub fn search_memory_by_vector(
        &self,
        embedding: &[f32],
        limit: usize,
        max_distance: Option<f32>,
    ) -> SqliteResult<Vec<super::sqlite_storage_simple::MemoryEntry>> {
        self.sqlite
            .search_memory_by_vector(embedding, limit, max_distance)
    }

    /// Empty the vector tables and give them the configured dimension.
    pub fn reset_vector_tables(&self) -> SqliteResult<()> {
        self.sqlite.reset_vector_tables()
    }

    /// `(id, text)` of every indexed attachment chunk.
    pub fn list_attachment_doc_chunk_texts(&self) -> SqliteResult<Vec<(i64, String)>> {
        self.sqlite.list_attachment_doc_chunk_texts()
    }

    /// Insert the vector of an existing attachment chunk.
    pub fn insert_attachment_doc_vec_row(&self, chunk_id: i64, embedding: &[f32]) -> SqliteResult<()> {
        self.sqlite.insert_attachment_doc_vec_row(chunk_id, embedding)
    }

    pub fn delete_attachment_doc_chunks_for(
        &self,
        conversation_id: &str,
        attachment_uid: &str,
    ) -> SqliteResult<()> {
        self.sqlite
            .delete_attachment_doc_chunks_for(conversation_id, attachment_uid)
    }

    pub fn insert_attachment_doc_chunk(
        &self,
        chunk: super::sqlite_storage_simple::AttachmentDocChunk<'_>,
    ) -> SqliteResult<()> {
        self.sqlite.insert_attachment_doc_chunk(chunk)
    }

    pub fn search_attachment_chunks_by_vector(
        &self,
        conversation_id: &str,
        embedding: &[f32],
        limit: usize,
        max_distance: Option<f32>,
    ) -> SqliteResult<Vec<super::sqlite_storage_simple::AttachmentDocSearchHit>> {
        self.sqlite
            .search_attachment_chunks_by_vector(conversation_id, embedding, limit, max_distance)
    }

    /// Get a deep sleep state value
    pub fn get_deep_sleep_state(&self, key: &str) -> SqliteResult<Option<String>> {
        self.sqlite.get_deep_sleep_state(key)
    }

    /// Set a deep sleep state value (upsert)
    pub fn set_deep_sleep_state(&self, key: &str, value: &str) -> SqliteResult<()> {
        self.sqlite.set_deep_sleep_state(key, value)
    }

    /// Get conversations that have messages after a given message ID
    pub fn get_conversations_with_messages_after(
        &self,
        message_id: i64,
        limit: usize,
    ) -> SqliteResult<Vec<super::sqlite_storage_simple::Conversation>> {
        self.sqlite
            .get_conversations_with_messages_after(message_id, limit)
    }

    /// Record memories recalled (injected) in this conversation
    pub fn record_memory_recalls(
        &self,
        conversation_id: &str,
        memory_ids: &[i64],
    ) -> SqliteResult<()> {
        self.sqlite
            .record_memory_recalls(conversation_id, memory_ids)
    }

    pub fn get_latest_user_message_id(
        &self,
        conversation_id: &str,
    ) -> SqliteResult<Option<i64>> {
        self.sqlite.get_latest_user_message_id(conversation_id)
    }

    /// Creation timestamp of the most recent stored message, excluding an optional row.
    pub fn get_last_message_created_at(
        &self,
        conversation_id: &str,
        exclude_rowid: Option<i64>,
    ) -> SqliteResult<Option<i64>> {
        self.sqlite
            .get_last_message_created_at(conversation_id, exclude_rowid)
    }

    pub fn record_message_memory_recalls(
        &self,
        message_id: i64,
        memory_ids: &[i64],
    ) -> SqliteResult<()> {
        self.sqlite
            .record_message_memory_recalls(message_id, memory_ids)
    }

    pub fn get_recalled_memories_for_messages(
        &self,
        message_ids: &[i64],
    ) -> SqliteResult<std::collections::HashMap<i64, Vec<super::sqlite_storage_simple::MemoryEntry>>>
    {
        self.sqlite.get_recalled_memories_for_messages(message_ids)
    }

    /// Insert a scheduled job
    pub fn insert_scheduled_job(&self, job: &ScheduledJob) -> SqliteResult<()> {
        self.sqlite.insert_scheduled_job(job)
    }

    /// Insert one row into the LLM call audit log.
    pub fn insert_llm_call(&self, rec: &crate::llm::LlmCallRecord) -> SqliteResult<()> {
        self.sqlite.insert_llm_call(rec)
    }

    /// Latest provider-reported usage anchor for a conversation.
    pub fn latest_usage_anchor(&self, conversation_id: &str) -> SqliteResult<Option<(u32, u32)>> {
        self.sqlite.latest_usage_anchor(conversation_id)
    }

    /// Cached auxiliary-vision description for an image content hash.
    pub fn get_image_description(&self, content_hash: &str) -> SqliteResult<Option<String>> {
        self.sqlite.get_image_description(content_hash)
    }

    /// Store (or refresh) an image's cached description.
    pub fn upsert_image_description(
        &self,
        content_hash: &str,
        description: &str,
        created_at: i64,
    ) -> SqliteResult<()> {
        self.sqlite
            .upsert_image_description(content_hash, description, created_at)
    }

    /// Get due scheduled jobs
    pub fn get_due_scheduled_jobs(
        &self,
        now_utc_secs: i64,
        limit: u32,
    ) -> SqliteResult<Vec<ScheduledJob>> {
        self.sqlite.get_due_scheduled_jobs(now_utc_secs, limit)
    }

    /// Mark scheduled job as running
    pub fn set_scheduled_job_running(&self, id: &str, now_utc_secs: i64) -> SqliteResult<bool> {
        self.sqlite.set_scheduled_job_running(id, now_utc_secs)
    }

    /// Recover jobs stuck in 'running' after a crash/restart (back to 'pending').
    /// Returns the number of recovered rows.
    pub fn recover_stuck_running_jobs(&self, now_utc_secs: i64) -> SqliteResult<usize> {
        self.sqlite.recover_stuck_running_jobs(now_utc_secs)
    }

    pub fn get_scheduled_job(&self, id: &str) -> SqliteResult<Option<ScheduledJob>> {
        self.sqlite.get_scheduled_job(id)
    }

    /// Save an edited job; false when it is running (or gone).
    pub fn update_scheduled_job(&self, job: &ScheduledJob) -> SqliteResult<bool> {
        self.sqlite.update_scheduled_job(job)
    }

    pub fn set_scheduled_job_paused(&self, id: &str, paused: bool, now_utc_secs: i64) -> SqliteResult<bool> {
        self.sqlite.set_scheduled_job_paused(id, paused, now_utc_secs)
    }

    /// Make a job due immediately; false when it is running (or gone).
    pub fn request_scheduled_job_run(&self, id: &str, now_utc_secs: i64) -> SqliteResult<bool> {
        self.sqlite.request_scheduled_job_run(id, now_utc_secs)
    }

    /// Remember the conversation a run uses.
    pub fn set_scheduled_job_conversation(&self, id: &str, conversation_id: &str) -> SqliteResult<()> {
        self.sqlite.set_scheduled_job_conversation(id, conversation_id)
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
        self.sqlite
            .finish_scheduled_job(id, now_utc_secs, status, run_at_utc_secs, last_run_status, error_message)
    }

    /// Title of a conversation, `None` when it does not exist.
    pub fn conversation_title(&self, id: &str) -> SqliteResult<Option<String>> {
        self.sqlite.conversation_title(id)
    }

    /// Delete a scheduled job by id
    pub fn delete_scheduled_job(&self, id: &str) -> SqliteResult<bool> {
        self.sqlite.delete_scheduled_job(id)
    }

    // ── Uploads dedupe/cleanup index ──

    /// Insert (or replace) an uploads-index row.
    pub fn insert_upload_record(
        &self,
        rec: &super::sqlite_storage_simple::UploadRecord,
    ) -> SqliteResult<()> {
        self.sqlite.insert_upload_record(rec)
    }

    /// Find the newest upload with the given content hash in a conversation subdir.
    pub fn find_upload_by_hash(
        &self,
        sha256: &str,
        conversation_key: &str,
    ) -> SqliteResult<Option<super::sqlite_storage_simple::UploadRecord>> {
        self.sqlite.find_upload_by_hash(sha256, conversation_key)
    }

    /// The name a file had when it was uploaded.
    pub fn upload_name(&self, uid: &str) -> SqliteResult<Option<String>> {
        self.sqlite.upload_name(uid)
    }

    /// Whether any message still refers to an uploaded file.
    pub fn upload_in_use(&self, uid: &str) -> SqliteResult<bool> {
        self.sqlite.upload_in_use(uid)
    }

    /// Row id and attachments of every message that has any.
    pub fn messages_with_attachments(
        &self,
        conversation_id: Option<&str>,
    ) -> SqliteResult<Vec<(i64, Vec<crate::llm::Attachment>)>> {
        self.sqlite.messages_with_attachments(conversation_id)
    }

    /// Remove an uploads-index row by uid.
    pub fn delete_upload_record(&self, uid: &str) -> SqliteResult<()> {
        self.sqlite.delete_upload_record(uid)
    }

    /// Remove every uploads-index row for one conversation subdir.
    pub fn delete_upload_records_for_conversation(
        &self,
        conversation_key: &str,
    ) -> SqliteResult<usize> {
        self.sqlite
            .delete_upload_records_for_conversation(conversation_key)
    }
}

// NOTE: no `impl Default for Storage` on purpose. The previous Default silently
// fell back to a predictable temp-dir database (and process::exit on failure),
// which could split data across databases and is a local symlink/pre-create
// risk. Callers must construct Storage explicitly and handle the error
// (see server::init_storage, which now fails fast).
