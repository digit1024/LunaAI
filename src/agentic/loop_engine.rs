use super::protocol::{AgentUpdate, PlannedTool, RunContext};
use super::tool_definitions::{
    upsert_tool_definition, schedule_task_tool_definition, cancel_scheduled_task_tool_definition,
    list_scheduled_tasks_tool_definition, publish_image_tool_definition,
    store_memory_tool_definition, search_memory_tool_definition,
    search_memory_by_category_tool_definition, delete_memory_tool_definition,
    read_attachment_tool_definition, search_attachment_chunks_tool_definition, vision_analyze_tool_definition,
    search_history_tool_definition, list_conversations_tool_definition,
    get_conversation_messages_tool_definition, spawn_worker_tool_definition,
};
use crate::llm::{ChatStreamEvent, LlmClient, LlmError, Message, Role, ToolCall, ToolResult};
use crate::mcp::conversions::{tool_call_to_params, tools_to_definitions};
use crate::services::{ScheduleService, ScheduleTaskRequest};
use crate::tools::EmbeddedToolRegistry;
use agentic_loop::mcp_servers_registry::MCPServerRegistry;
use anyhow::{Context, Result};
use futures::StreamExt;
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio::time::{timeout, Duration};

/// Bounded exponential backoff for transient LLM errors (DeepSeek 429 / 500
/// / 503 per their docs). Honors `Retry-After` when the provider sent one;
/// otherwise grows the wait as `BASE * 2^(attempt-1)` capped at `MAX`, with
/// up to 25% jitter sourced from the system clock so we don't synchronise
/// retries across concurrent runs.
const LLM_RETRY_MAX_ATTEMPTS: u32 = 4;
const LLM_RETRY_BASE_MS: u64 = 1_000;
const LLM_RETRY_MAX_MS: u64 = 30_000;

/// Maximum number of times we'll re-roll a streaming turn when the
/// provider returns `EmptyToolCallsCompletion` (DeepSeek's phantom
/// tool-calls bug). Cap kept low so a genuinely stuck model doesn't
/// ping-pong forever — one extra attempt fixes it virtually every time.
const MAX_EMPTY_COMPLETION_RETRIES: u32 = 2;

fn backoff_delay(attempt: u32, retry_after: Option<Duration>) -> Duration {
    if let Some(hint) = retry_after {
        // Cap any provider hint so a misbehaving server can't park us for
        // hours. 60s is more than enough for any realistic rate-limit
        // window we'd want to wait through inline.
        return hint.min(Duration::from_secs(60));
    }
    let shift = attempt.saturating_sub(1).min(16);
    let exp = LLM_RETRY_BASE_MS.saturating_mul(1u64 << shift);
    let capped = exp.min(LLM_RETRY_MAX_MS);
    let jitter_window = (capped / 4).max(1);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let jitter_ms = nanos % jitter_window;
    Duration::from_millis(capped.saturating_add(jitter_ms))
}

/// Run `op` with bounded exponential-backoff retries on transient LLM
/// errors. Terminal errors (auth, malformed request, parse, truncation)
/// bubble up immediately so we don't burn retries on something that will
/// never succeed.
async fn with_llm_retry<T, F, Fut>(mut op: F) -> Result<T, LlmError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, LlmError>>,
{
    let mut attempt: u32 = 0;
    loop {
        attempt += 1;
        match op().await {
            Ok(v) => return Ok(v),
            Err(e) => match e.transient_retry_after() {
                Some(retry_after) if attempt < LLM_RETRY_MAX_ATTEMPTS => {
                    let delay = backoff_delay(attempt, retry_after);
                    tracing::warn!(
                        attempt = attempt,
                        max_attempts = LLM_RETRY_MAX_ATTEMPTS,
                        backoff_ms = delay.as_millis() as u64,
                        retry_after_hint_ms = retry_after.map(|d| d.as_millis() as u64).unwrap_or(0),
                        error = %e,
                        "LLM call hit transient error; backing off before retry"
                    );
                    tokio::time::sleep(delay).await;
                    continue;
                }
                _ => return Err(e),
            },
        }
    }
}

fn vision_err(message: &str) -> ToolResult {
    ToolResult {
        content: message.to_string(),
        is_error: true,
    }
}

/// Find an uploaded attachment `{uid}.{ext}` in the conversation dir (or the
/// pre-conversation fallback dir).
async fn resolve_uploaded_attachment(
    uploads_base: &std::path::Path,
    conversation: Option<uuid::Uuid>,
    uid: &str,
) -> Option<std::path::PathBuf> {
    // Shared, symlink-rejecting implementation (SMELL-1).
    crate::uploads::find_scoped(uploads_base, conversation.as_ref(), uid).await
}

/// One part of a long text, from `offset` or from just before `find`.
fn attachment_part(text: &str, offset: usize, find: Option<&str>) -> Result<String, String> {
    const PART: usize = 20_000;
    const CONTEXT: usize = 500;
    let chars: Vec<char> = text.chars().collect();
    let total = chars.len();
    if offset >= total {
        return Err(format!("offset {offset} is past the end of the file ({total} characters)"));
    }
    let start = match find {
        None => offset,
        Some(find) => {
            // Per character, so that positions stay aligned with `chars`.
            let lower = |c: &char| c.to_lowercase().next().unwrap_or(*c);
            let needle: Vec<char> = find.chars().map(|c| lower(&c)).collect();
            let haystack: Vec<char> = chars[offset..].iter().map(lower).collect();
            let hit = haystack
                .windows(needle.len())
                .position(|w| w == needle)
                .ok_or_else(|| format!("'{find}' does not occur after character {offset}"))?;
            (offset + hit).saturating_sub(CONTEXT).max(offset)
        }
    };
    let end = (start + PART).min(total);
    let part: String = chars[start..end].iter().collect();
    let more = if end < total { format!("; continue with offset {end}") } else { "; end of file".into() };
    Ok(format!("[Characters {start}-{end} of {total}{more}]\n{part}"))
}

/// Resolve a workspace path and require it to stay within `root`.
fn resolve_workspace_path(root: &std::path::Path, raw: &str) -> Option<std::path::PathBuf> {
    let root = root.canonicalize().ok()?;
    let candidate = std::path::Path::new(raw);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    let canon = joined.canonicalize().ok()?;
    canon.starts_with(&root).then_some(canon)
}

/// Confinement check for `publish_image`: true when the canonicalized
/// `source_canon` lies inside the uploads dir or the `files.root` root.
/// Roots that do not exist / fail to canonicalize are treated as non-matching.
/// Pure (no I/O beyond canonicalizing the roots) so it is unit-testable.
fn publish_source_in_allowed_root(
    cfg: &crate::config::AppConfig,
    source_canon: &std::path::Path,
) -> bool {
    [cfg.uploads_dir(), cfg.files_root()]
        .iter()
        .any(|root| {
            std::fs::canonicalize(root)
                .map(|rc| source_canon.starts_with(&rc))
                .unwrap_or(false)
        })
}

fn is_publishable_image_extension(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg"
    )
}

fn parse_spawn_worker_args(
    tool_call: &ToolCall,
    run_context: Option<&RunContext>,
    app_config: Option<&crate::config::AppConfig>,
) -> Result<(String, String, u32), ToolResult> {
    let Some(parent_ctx) = run_context else {
        return Err(ToolResult {
            content: "spawn_worker requires run context".to_string(),
            is_error: true,
        });
    };

    // Depth cap: a worker's own runs carry depth = parent + 1. Enforce before
    // doing any other work so runaway nesting is refused cheaply.
    let agentic = app_config.map(|c| &c.agentic);
    let max_depth = agentic.map(|c| c.max_worker_depth).unwrap_or(0);
    let child_depth = parent_ctx.depth.saturating_add(1);
    if child_depth > max_depth {
        return Err(ToolResult {
            content: format!(
                "spawn_worker: maximum worker nesting depth ({max_depth}) reached; \
                 cannot spawn a worker from within a worker."
            ),
            is_error: true,
        });
    }

    let params = &tool_call.parameters;
    let task = params
        .get("task")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let Some(task) = task else {
        return Err(ToolResult {
            content: "spawn_worker requires non-empty 'task'".to_string(),
            is_error: true,
        });
    };

    let profile_name = if let Some(override_name) = params
        .get("profile")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some(cfg) = app_config else {
            return Err(ToolResult {
                content: "spawn_worker requires app configuration to resolve profile".to_string(),
                is_error: true,
            });
        };
        if !cfg.profiles.contains_key(override_name) {
            return Err(ToolResult {
                content: format!("spawn_worker: profile '{}' is not configured", override_name),
                is_error: true,
            });
        }
        // Allowlist gate: by default (worker_profiles = None) a worker may only
        // run under the parent's own profile — the model cannot escalate to a
        // more privileged profile's tools policy. An explicit allowlist (even
        // empty) is required to permit named overrides.
        match &cfg.agentic.worker_profiles {
            None => {
                if override_name != parent_ctx.profile_name {
                    return Err(ToolResult {
                        content: format!(
                            "spawn_worker: profile override '{override_name}' is not permitted. \
                             By default workers may only use the current profile ('{}'). \
                             List allowed profiles in [agentic].worker_profiles to override.",
                            parent_ctx.profile_name
                        ),
                        is_error: true,
                    });
                }
            }
            Some(allowed) => {
                if !allowed.iter().any(|p| p == override_name) {
                    return Err(ToolResult {
                        content: format!(
                            "spawn_worker: profile '{override_name}' is not in [agentic].worker_profiles"
                        ),
                        is_error: true,
                    });
                }
            }
        }
        override_name.to_string()
    } else {
        parent_ctx.profile_name.clone()
    };

    Ok((task, profile_name, child_depth))
}

pub struct AgenticLoop {
    pub mcp_registry: Arc<RwLock<MCPServerRegistry>>,
    pub llm_client: Arc<dyn LlmClient>,
    pub schedule_service: Option<Arc<ScheduleService>>,
    pub storage: Option<Arc<crate::storage::Storage>>,
    pub app_config: Option<Arc<crate::config::AppConfig>>,
    pub embedded_tools: EmbeddedToolRegistry,
    pub tool_call_timeout_secs: u64,
    /// MCP servers already reported as needing a sign-in during the current
    /// run (one `McpAuthRequired` per server per run). Reset by
    /// [`process_message`](Self::process_message).
    auth_notified: std::sync::Mutex<std::collections::HashSet<String>>,
}

/// Tool result given to the model when an MCP server needs a sign-in.
pub(crate) fn auth_required_tool_result(display_name: &str) -> ToolResult {
    ToolResult {
        content: format!(
            "Tool unavailable: the user must sign in to {display_name} first. Tell the user and stop \
             using this server's tools until they confirm."
        ),
        is_error: true,
    }
}

impl AgenticLoop {
    pub fn new(
        mcp_registry: Arc<RwLock<MCPServerRegistry>>,
        llm_client: Arc<dyn LlmClient>,
        schedule_service: Option<Arc<ScheduleService>>,
        tool_call_timeout_secs: u64,
    ) -> Self {
        Self {
            mcp_registry,
            llm_client,
            schedule_service,
            storage: None,
            app_config: None,
            // Replaced in `with_app_config`; no skills folder is known yet.
            embedded_tools: EmbeddedToolRegistry::from_config(&crate::config::EmbeddedToolsConfig {
                skills: crate::config::SkillsToolConfig { enabled: false, folder: None },
                ..Default::default()
            }),
            tool_call_timeout_secs,
            auth_notified: std::sync::Mutex::new(std::collections::HashSet::new()),
        }
    }

    pub fn with_storage(mut self, storage: Arc<crate::storage::Storage>) -> Self {
        self.storage = Some(storage);
        self
    }

    pub fn with_app_config(mut self, app_config: Arc<crate::config::AppConfig>) -> Self {
        self.embedded_tools = EmbeddedToolRegistry::from_config(&app_config.embedded_tools);
        self.app_config = Some(app_config);
        self
    }

    /// Build the list of available tools for this run.
    ///
    /// MCP tools and internal tools are both filtered by the run's `allowed_tool_names`
    /// (snapshotted from the profile policy at task spawn). The shared `MCPServerRegistry`
    /// is treated as a passive catalogue — its `tools_white_list` is intentionally not
    /// consulted, so concurrent profile switches in other sessions cannot leak tools into
    /// or out of this run.
    ///
    /// When `run_context` is `None` (legacy callers without a policy snapshot), all
    /// connected MCP tools and internal tools are exposed — preserving the previous
    /// permissive default for that path.
    async fn build_available_tools(
        &self,
        run_context: &Option<RunContext>,
    ) -> Result<Vec<crate::llm::ToolDefinition>> {
        let allow = |name: &str| -> bool {
            run_context
                .as_ref()
                .map(|r| r.allowed_tool_names.contains(name))
                .unwrap_or(true)
        };
        // Snapshot read only (no connection lock awaited); guard dropped
        // right after.
        let tools = self
            .mcp_registry
            .read()
            .await
            .get_all_tools()
            .await
            .context("Failed to get MCP tools")?;
        let mut defs = Vec::new();
        for d in tools_to_definitions(&tools) {
            if !allow(&d.name) {
                continue;
            }
            upsert_tool_definition(&mut defs, d);
        }
        for d in self.embedded_tools.definitions() {
            if !allow(&d.name) {
                continue;
            }
            upsert_tool_definition(&mut defs, d);
        }
        if allow("schedule_task") {
            upsert_tool_definition(&mut defs, schedule_task_tool_definition());
        }
        if allow("cancel_scheduled_task") {
            upsert_tool_definition(&mut defs, cancel_scheduled_task_tool_definition());
        }
        if self.storage.is_some() && allow("list_scheduled_tasks") {
            upsert_tool_definition(&mut defs, list_scheduled_tasks_tool_definition());
        }
        if allow("publish_image") {
            upsert_tool_definition(&mut defs, publish_image_tool_definition());
        }
        if self.storage.is_some() {
            if allow("store_memory") {
                upsert_tool_definition(&mut defs, store_memory_tool_definition());
            }
            if allow("search_memory") {
                upsert_tool_definition(&mut defs, search_memory_tool_definition());
            }
            if allow("search_memory_by_category") {
                upsert_tool_definition(&mut defs, search_memory_by_category_tool_definition());
            }
            if allow("delete_memory") {
                upsert_tool_definition(&mut defs, delete_memory_tool_definition());
            }
            if self.app_config.is_some() && allow("read_attachment") {
                upsert_tool_definition(&mut defs, read_attachment_tool_definition());
            }
            if allow("search_attachment_chunks") {
                upsert_tool_definition(&mut defs, search_attachment_chunks_tool_definition());
            }
            if self.app_config.is_some() && allow("vision_analyze") {
                upsert_tool_definition(&mut defs, vision_analyze_tool_definition());
            }
            if allow("search_history") {
                upsert_tool_definition(&mut defs, search_history_tool_definition());
            }
            if allow("list_conversations") {
                upsert_tool_definition(&mut defs, list_conversations_tool_definition());
            }
            if allow("get_conversation_messages") {
                upsert_tool_definition(&mut defs, get_conversation_messages_tool_definition());
            }
            if allow("spawn_worker") {
                upsert_tool_definition(&mut defs, spawn_worker_tool_definition());
            }
        }
        if let Some(client_tools) = run_context.as_ref().and_then(|r| r.client_tools.as_ref()) {
            for d in client_tools.definitions() {
                upsert_tool_definition(&mut defs, d.clone());
            }
        }
        tracing::debug!(tool_count = defs.len(), "Enabled tools");
        Ok(defs)
    }

    /// Whether the current run is permitted to call `tool_name`. Used to reject MCP calls
    /// the model invents/hallucinates outside the snapshotted allow-set (defense in depth).
    fn is_tool_allowed(run_context: Option<&RunContext>, tool_name: &str) -> bool {
        match run_context {
            Some(ctx) => ctx.allowed_tool_names.contains(tool_name),
            None => true,
        }
    }

    pub async fn process_message(
        &mut self,
        messages: Vec<Message>,
        agent_tx: Option<tokio::sync::mpsc::Sender<AgentUpdate>>,
        run_context: Option<RunContext>,
    ) -> Result<String> {
        // Propagate conversation_id into LLM clients via task-local so the
        // call-span observability layer can tag every record without
        // changing the LlmClient trait signature.
        let conv_id = run_context.as_ref().and_then(|c| c.conversation_id);
        self.auth_notified.lock().unwrap_or_else(|p| p.into_inner()).clear();
        crate::llm::CONVERSATION_ID
            .scope(conv_id, self.process_message_inner(messages, agent_tx, run_context))
            .await
    }

    async fn process_message_inner(
        &mut self,
        mut messages: Vec<Message>,
        agent_tx: Option<tokio::sync::mpsc::Sender<AgentUpdate>>,
        run_context: Option<RunContext>,
    ) -> Result<String> {
        // Fix 3: counter of consecutive empty-tool-calls completions for
        // *this* turn. Resets to 0 whenever a turn streams to completion
        // (regardless of outcome) so a long conversation that hits an
        // occasional empty completion much later doesn't run out of
        // retries.
        let mut empty_completion_retries: u32 = 0;
        let max_turns = self
            .app_config
            .as_ref()
            .map(|c| c.agentic.max_turns)
            .unwrap_or(crate::config::default_agentic_max_turns());
        let mut turn: u32 = 0;
        'turn: loop {
            turn += 1;
            if turn > max_turns {
                let msg = format!(
                    "Agentic loop stopped: reached the maximum of {max_turns} turns for a single run."
                );
                tracing::warn!(max_turns, "Agentic loop turn cap reached");
                if let Some(tx) = agent_tx.as_ref() {
                    let _ = tx.send(AgentUpdate::ModelError { error: msg.clone() }).await;
                }
                return Ok(msg);
            }
            let available_tools = self.build_available_tools(&run_context).await?;

            // P0c: wrap the initial call in bounded backoff so DeepSeek
            // rate-limit / overload responses (429 / 500 / 503) don't kill
            // the conversation. We retry the *call setup* only — once
            // streaming has started and content has been delta'd to the
            // UI, retrying would re-emit content and confuse the user.
            let llm_client = self.llm_client.clone();
            let tools_for_call = available_tools.clone();
            let messages_for_call = messages.clone();
            let stream_result = with_llm_retry(|| {
                let messages = messages_for_call.clone();
                let tools = tools_for_call.clone();
                let client = llm_client.clone();
                async move {
                    client
                        .send_message_stream_with_tools(messages, tools, None, None)
                        .await
                }
            })
            .await;

            let mut stream = match stream_result {
                Ok(stream) => stream,
                Err(LlmError::Config(e)) => {
                    tracing::warn!(
                        "Tool streaming unsupported for backend, falling back to non-streaming mode: {}",
                        e
                    );
                    return self.process_non_streaming(messages, agent_tx, run_context).await;
                }
                Err(LlmError::StreamTruncated { bytes_read, last_event_age_ms, reason }) => {
                    tracing::error!(
                        bytes_read = bytes_read,
                        last_event_age_ms = last_event_age_ms,
                        reason = %reason,
                        "Provider truncated the stream mid-response; treating as a real error instead of silent completion"
                    );
                    if let Some(tx) = agent_tx.as_ref() {
                        let _ = tx.send(AgentUpdate::ModelError {
                            error: format!(
                                "Provider closed the connection mid-stream ({reason}). Bytes received: {bytes_read}."
                            ),
                        }).await;
                    }
                    return Err(anyhow::anyhow!(
                        "stream truncated by provider after {bytes_read} bytes: {reason}"
                    ));
                }
                Err(LlmError::LengthTruncated { partial_tool_calls, .. }) => {
                    tracing::error!(
                        partial_tool_calls = partial_tool_calls,
                        "Model hit max_tokens before producing any usable output"
                    );
                    if let Some(tx) = agent_tx.as_ref() {
                        let _ = tx.send(AgentUpdate::ModelError {
                            error: format!(
                                "Model hit max_tokens before producing any usable output ({} partial tool call(s) dropped). Consider raising max_tokens.",
                                partial_tool_calls
                            ),
                        }).await;
                    }
                    return Err(anyhow::anyhow!(
                        "model output truncated by length limit before any usable output"
                    ));
                }
                Err(LlmError::CredentialRenewal { retry_after, message }) => {
                    // The subscription token expired and renewing it (or
                    // re-reading the vendor login) didn't help within the retry
                    // budget. Tell the user which command fixes it.
                    tracing::error!(
                        retry_after_ms = retry_after.map(|d| d.as_millis() as u64).unwrap_or(0),
                        "LLM call exhausted retries on a credential that needs renewing: {}",
                        message
                    );
                    if let Some(tx) = agent_tx.as_ref() {
                        let _ = tx.send(AgentUpdate::ModelError {
                            error: format!(
                                "Subscription login needs refreshing (retried {} times): {}. Re-run the vendor sign-in on the server (`claude login`, `codex login`, `gemini`) — no restart needed.",
                                LLM_RETRY_MAX_ATTEMPTS, message
                            ),
                        }).await;
                    }
                    return Err(anyhow::anyhow!(
                        "LLM call exhausted retries on credential renewal: {}",
                        message
                    ));
                }
                Err(LlmError::RateLimited { retry_after, message })
                | Err(LlmError::ServerBusy { retry_after, message, .. }) => {
                    // We're here because retries were exhausted; surface
                    // the final transient error as a terminal one for this
                    // turn so the UI doesn't hang silently.
                    tracing::error!(
                        retry_after_ms = retry_after.map(|d| d.as_millis() as u64).unwrap_or(0),
                        "LLM call exhausted retries on transient error: {}",
                        message
                    );
                    if let Some(tx) = agent_tx.as_ref() {
                        let _ = tx.send(AgentUpdate::ModelError {
                            error: format!(
                                "Provider rate-limited / overloaded and didn't recover after {} retries: {}",
                                LLM_RETRY_MAX_ATTEMPTS, message
                            ),
                        }).await;
                    }
                    return Err(anyhow::anyhow!(
                        "LLM call exhausted retries on transient error: {}",
                        message
                    ));
                }
                Err(LlmError::EmptyToolCallsCompletion { partial_tool_calls }) => {
                    // Reachable only for backends where the initial
                    // `.await` itself yields this error (currently only
                    // the non-streaming path; defensive here for symmetry).
                    tracing::error!(
                        partial_tool_calls = partial_tool_calls,
                        "Initial LLM call exhausted retries on empty tool-calls completion"
                    );
                    if let Some(tx) = agent_tx.as_ref() {
                        let _ = tx.send(AgentUpdate::ModelError {
                            error: format!(
                                "Provider returned empty tool-calls completion ({} partial tool call(s) dropped) and didn't recover after retries.",
                                partial_tool_calls
                            ),
                        }).await;
                    }
                    return Err(anyhow::anyhow!(
                        "empty tool-calls completion not recovered after retries"
                    ));
                }
                Err(e) => {
                    tracing::error!(error = %e, "LLM streaming call failed");
                    if let Some(tx) = agent_tx.as_ref() {
                        let _ = tx.send(AgentUpdate::ModelError {
                            error: format!("Model communication failed: {}", e),
                        }).await;
                    }
                    return Err(e).context("LLM call failed");
                }
            };

            if let Some(tx) = agent_tx.as_ref() {
                let _ = tx.send(AgentUpdate::AssistantStreamingStarted).await;
            }

            let run_context_clone = run_context.clone();
            let mut assistant_response = String::new();
            let mut reasoning_content = String::new();
            let mut planned_tools: Vec<ToolCall> = Vec::new();
            let mut seq: u64 = 0;

            while let Some(event) = stream.next().await {
                match event {
                    Ok(ChatStreamEvent::Content(chunk)) => {
                        if chunk.is_empty() {
                            continue;
                        }
                        assistant_response.push_str(&chunk);
                        seq += 1;
                        if let Some(tx) = agent_tx.as_ref() {
                            let _ = tx.send(AgentUpdate::AssistantDelta {
                                text_chunk: chunk,
                                seq,
                            }).await;
                        }
                    }
                    Ok(ChatStreamEvent::Reasoning(chunk)) => {
                        if !chunk.is_empty() {
                            reasoning_content.push_str(&chunk);
                            // Send reasoning content delta during streaming
                            if let Some(tx) = agent_tx.as_ref() {
                                let _ = tx.send(AgentUpdate::ReasoningContentDelta {
                                    chunk: chunk.clone(),
                                }).await;
                            }
                        }
                    }
                    Ok(ChatStreamEvent::ToolCall(tool_call)) => {
                        if let Some(tx) = agent_tx.as_ref() {
                            let planned = PlannedTool {
                                id: tool_call.id.clone(),
                                name: tool_call.name.clone(),
                                params_json: serde_json::to_string(&tool_call.parameters)
                                    .unwrap_or_default(),
                            };
                            let _ = tx.send(AgentUpdate::ToolPlanned {
                                plan_items: vec![planned],
                            }).await;
                        }
                        planned_tools.push(tool_call);
                    }
                    Err(LlmError::StreamTruncated { bytes_read, last_event_age_ms, reason }) => {
                        tracing::error!(
                            bytes_read = bytes_read,
                            last_event_age_ms = last_event_age_ms,
                            reason = %reason,
                            partial_chars = assistant_response.len(),
                            "Stream truncated mid-response"
                        );
                        if let Some(tx) = agent_tx.as_ref() {
                            let _ = tx.send(AgentUpdate::ModelError {
                                error: format!(
                                    "Provider dropped the connection after {} bytes ({reason}). Partial response: {} chars.",
                                    bytes_read,
                                    assistant_response.len()
                                ),
                            }).await;
                        }
                        return Err(anyhow::anyhow!(
                            "stream truncated by provider after {bytes_read} bytes: {reason}"
                        ));
                    }
                    Err(LlmError::LengthTruncated { partial_tool_calls, .. }) => {
                        // Reached end-of-stream with finish_reason=length
                        // and no usable output. Surface as a specific
                        // error rather than letting the loop terminate
                        // with an empty assistant turn.
                        tracing::error!(
                            partial_tool_calls = partial_tool_calls,
                            partial_chars = assistant_response.len(),
                            "Model hit max_tokens before producing usable output"
                        );
                        if let Some(tx) = agent_tx.as_ref() {
                            let _ = tx.send(AgentUpdate::ModelError {
                                error: format!(
                                    "Model hit max_tokens before producing usable output ({} partial tool call(s) dropped). Consider raising max_tokens.",
                                    partial_tool_calls
                                ),
                            }).await;
                        }
                        return Err(anyhow::anyhow!(
                            "model output truncated by length limit before any usable output"
                        ));
                    }
                    Err(LlmError::EmptyToolCallsCompletion { partial_tool_calls }) => {
                        // Fix 3: DeepSeek's phantom-tool-calls bug. The
                        // provider claimed it would call a tool but
                        // emitted no usable output. Re-roll the turn iff
                        // we haven't sent any content / tool plan to the
                        // UI yet (otherwise retrying would duplicate UI).
                        let nothing_sent_to_ui =
                            assistant_response.is_empty() && planned_tools.is_empty();
                        if nothing_sent_to_ui
                            && empty_completion_retries < MAX_EMPTY_COMPLETION_RETRIES
                        {
                            empty_completion_retries += 1;
                            let delay = backoff_delay(empty_completion_retries, None);
                            tracing::warn!(
                                attempt = empty_completion_retries,
                                max_attempts = MAX_EMPTY_COMPLETION_RETRIES,
                                partial_tool_calls = partial_tool_calls,
                                backoff_ms = delay.as_millis() as u64,
                                reasoning_chars = reasoning_content.len(),
                                "Provider returned empty tool-calls completion; re-rolling the turn"
                            );
                            tokio::time::sleep(delay).await;
                            continue 'turn;
                        }

                        tracing::error!(
                            partial_tool_calls = partial_tool_calls,
                            attempts_used = empty_completion_retries,
                            nothing_sent_to_ui = nothing_sent_to_ui,
                            "Empty tool-calls completion not recovered (retries exhausted or content/tools already streamed)"
                        );
                        if let Some(tx) = agent_tx.as_ref() {
                            let _ = tx.send(AgentUpdate::ModelError {
                                error: format!(
                                    "Provider returned empty tool-calls completion ({} partial tool call(s) dropped) and didn't recover after {} retries. Check llm_call logs with target=llm.body for the captured response body.",
                                    partial_tool_calls, empty_completion_retries
                                ),
                            }).await;
                        }
                        return Err(anyhow::anyhow!(
                            "empty tool-calls completion not recovered after {} retries",
                            empty_completion_retries
                        ));
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "Streaming event error");
                        if let Some(tx) = agent_tx.as_ref() {
                            let _ = tx.send(AgentUpdate::ModelError {
                                error: format!("Streaming error: {}", e),
                            }).await;
                        }
                        return Err(e).context("Streaming error");
                    }
                }
            }

            // Stream finished without an EmptyToolCallsCompletion retry —
            // any further empty completion on a *later* turn deserves its
            // own fresh retry budget, so reset here.
            empty_completion_retries = 0;

            if let Some(tx) = agent_tx.as_ref() {
                let _ = tx.send(AgentUpdate::AssistantComplete {
                    full_text: assistant_response.clone(),
                    reasoning_content: if reasoning_content.is_empty() { None } else { Some(reasoning_content.clone()) },
                }).await;
            }

            if planned_tools.is_empty() {
                // P0b: guard against "reasoning-only" / empty completions.
                // DeepSeek-reasoner sometimes emits reasoning_content but
                // no text and no tool calls; previously this was reported
                // as ConversationComplete with an empty final_text and
                // the conversation silently died. Now we surface it as a
                // real ModelError so the user actually sees the failure.
                if assistant_response.is_empty() {
                    let reason = if !reasoning_content.is_empty() {
                        "reasoning-only output with no text or tool calls"
                    } else {
                        "no text and no tool calls"
                    };
                    tracing::error!(
                        reasoning_chars = reasoning_content.len(),
                        "Model produced empty completion: {}",
                        reason
                    );
                    if let Some(tx) = agent_tx.as_ref() {
                        let _ = tx.send(AgentUpdate::ModelError {
                            error: format!(
                                "Model produced no actionable output ({}). The conversation has been stopped.",
                                reason
                            ),
                        }).await;
                    }
                    return Err(anyhow::anyhow!(
                        "model produced empty completion: {}",
                        reason
                    ));
                }

                if let Some(tx) = agent_tx.as_ref() {
                    let _ = tx.send(AgentUpdate::ConversationComplete {
                        final_text: assistant_response.clone(),
                    }).await;
                }
                return Ok(assistant_response);
            }

            let mut assistant_msg = Message::new_with_tool_calls(
                Role::Assistant,
                assistant_response.clone(),
                planned_tools.clone(),
            );
            assistant_msg.reasoning_content = if reasoning_content.is_empty() { None } else { Some(reasoning_content.clone()) };
            messages.push(assistant_msg);

            for tool_call in planned_tools {
                if let Some(tx) = agent_tx.as_ref() {
                    let _ = tx.send(AgentUpdate::ToolStarted {
                        tool_call_id: tool_call.id.clone(),
                        name: tool_call.name.clone(),
                        params_json: serde_json::to_string(&tool_call.parameters)
                            .unwrap_or_default(),
                    }).await;
                }

                let result = self.run_tool_call(&tool_call, run_context_clone.as_ref(), agent_tx.as_ref()).await;

                if let Some(tx) = agent_tx.as_ref() {
                    let _ = tx.send(AgentUpdate::ToolResult {
                        tool_call_id: tool_call.id.clone(),
                        name: tool_call.name.clone(),
                        result_json: result.content.clone(),
                    }).await;
                }

                messages.push(Message::new_tool_result(
                    tool_call.id.clone(),
                    result.content,
                    result.is_error,
                ));
            }
        }
    }

    /// Run one planned tool call: policy check, then internal, embedded or MCP
    /// dispatch. Shared by the streaming and non-streaming loops.
    async fn run_tool_call(
        &self,
        tool_call: &ToolCall,
        run_context: Option<&RunContext>,
        agent_tx: Option<&tokio::sync::mpsc::Sender<AgentUpdate>>,
    ) -> ToolResult {
        let name = tool_call.name.as_str();
        // Checked against the policy when the run started.
        if let Some(client_tools) = run_context.and_then(|r| r.client_tools.as_ref())
            && client_tools.has(name)
        {
            return client_tools.call(tool_call).await;
        }
        if !Self::is_tool_allowed(run_context, name) {
            tracing::warn!(
                tool = %name,
                "Rejecting tool call: not in run's allowed_tool_names (policy violation)"
            );
            return ToolResult {
                content: format!("Tool '{name}' is not allowed by the current profile's tools policy."),
                is_error: true,
            };
        }
        if crate::tools_policy::INTERNAL_TOOL_NAMES.contains(&name) {
            let limit = self.internal_tool_timeout(name);
            match timeout(limit, self.dispatch_internal_tool(tool_call, run_context)).await {
                Ok(Some(r)) => return r,
                // Name is in INTERNAL_TOOL_NAMES but the chain did not
                // handle it (defensive): fall through to the MCP path.
                Ok(None) => {}
                Err(_) => {
                    tracing::error!(tool = %name, timeout_secs = limit.as_secs(), "Internal tool call timed out");
                    return ToolResult {
                        content: format!("Internal tool '{name}' timed out after {}s", limit.as_secs()),
                        is_error: true,
                    };
                }
            }
        } else {
            let limit = Duration::from_secs(self.tool_call_timeout_secs);
            if let Some(r) = self.embedded_tools.dispatch(tool_call, limit).await {
                return r;
            }
        }
        self.execute_tool_with_retry(tool_call.clone(), agent_tx).await
    }

    /// Per-call timeout for internal tools. `spawn_worker` gets the (longer)
    /// worker timeout; everything else uses the standard tool-call timeout.
    /// Internal tools previously ran with NO timeout at all (only MCP tools
    /// went through `execute_tool_with_retry`).
    fn internal_tool_timeout(&self, name: &str) -> Duration {
        if name == "spawn_worker" {
            Duration::from_secs(
                self.app_config
                    .as_ref()
                    .map(|c| c.agentic.worker_timeout_secs)
                    .unwrap_or(self.tool_call_timeout_secs),
            )
        } else {
            Duration::from_secs(self.tool_call_timeout_secs)
        }
    }

    /// Single dispatch chain for the built-in internal tools, shared by the
    /// streaming and non-streaming loops. Returns None when `tool_call` is not
    /// an internal tool (callers then fall through to embedded/MCP dispatch).
    /// Callers wrap this in `internal_tool_timeout`.
    async fn dispatch_internal_tool(
        &self,
        tool_call: &ToolCall,
        run_context: Option<&RunContext>,
    ) -> Option<ToolResult> {
        if tool_call.name == "schedule_task" {
            Some(self.execute_schedule_task(tool_call, run_context).await)
        } else if tool_call.name == "cancel_scheduled_task" {
            Some(self.execute_cancel_scheduled_task(tool_call).await)
        } else if tool_call.name == "list_scheduled_tasks" {
            Some(self.execute_list_scheduled_tasks(tool_call).await)
        } else if tool_call.name == "list_conversations" {
            Some(self.execute_list_conversations(tool_call).await)
        } else if tool_call.name == "get_conversation_messages" {
            Some(self.execute_get_conversation_messages(tool_call).await)
        } else if tool_call.name == "store_memory"
            || tool_call.name == "search_memory"
            || tool_call.name == "search_memory_by_category"
            || tool_call.name == "delete_memory"
        {
            Some(self.execute_memory_tool(tool_call, run_context).await)
        } else if tool_call.name == "read_attachment" {
            Some(self.execute_read_attachment(tool_call, run_context).await)
        } else if tool_call.name == "search_attachment_chunks" {
            Some(
                self.execute_attachment_search_tool(tool_call, run_context)
                    .await,
            )
        } else if tool_call.name == "vision_analyze" {
            Some(
                self.execute_vision_analyze_tool(tool_call, run_context)
                    .await,
            )
        } else if tool_call.name == "search_history" {
            Some(self.execute_search_history_tool(tool_call).await)
        } else if tool_call.name == "publish_image" {
            Some(self.execute_publish_image(tool_call, run_context).await)
        } else if tool_call.name == "spawn_worker" {
            match parse_spawn_worker_args(tool_call, run_context, self.app_config.as_deref()) {
                Ok((task, profile_name, child_depth)) => Some(
                    Box::pin(crate::agentic::spawn_worker::execute_spawn_worker(
                        self.app_config.clone(),
                        self.storage.clone(),
                        self.mcp_registry.clone(),
                        self.tool_call_timeout_secs,
                        task,
                        profile_name,
                        child_depth,
                    ))
                    .await,
                ),
                Err(tool_result) => Some(tool_result),
            }
        } else {
            None
        }
    }

    async fn execute_memory_tool(&self, tool_call: &ToolCall, run_context: Option<&RunContext>) -> ToolResult {
        let Some(storage) = &self.storage else {
            return ToolResult {
                content: "Memory tools are not available (no storage)".to_string(),
                is_error: true,
            };
        };
        let params = &tool_call.parameters;
        let guard = storage.clone();

        match tool_call.name.as_str() {
            "store_memory" => {
                let content = params.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string();
                if content.is_empty() {
                    return ToolResult { content: "store_memory requires non-empty 'content'".to_string(), is_error: true };
                }
                let category = params.get("category").and_then(|v| v.as_str());
                let importance = params.get("importance").and_then(serde_json::Value::as_i64).map(|v| v as i32);
                match guard.store_memory(&content, category, importance) {
                    Ok(entry) => {
                        // Insert into memory_vec when embedding provider is configured
                        if let Some(ctx) = run_context
                            && let Some(provider) = &ctx.embedding_provider
                            && let Ok(embedding) = provider.embed(&content).await
                            && let Err(e) = guard.insert_memory_vec_row(entry.id, &embedding)
                        {
                            tracing::warn!(error = %e, "Failed to insert memory vector");
                        }
                        ToolResult {
                            content: serde_json::to_string(&entry).unwrap_or_else(|_| format!("Stored memory (id: {})", entry.id)),
                            is_error: false,
                        }
                    }
                    Err(e) => ToolResult { content: format!("Failed to store memory: {}", e), is_error: true },
                }
            }
            "search_memory" => {
                let keywords: Vec<String> = params.get("keywords")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                if keywords.is_empty() {
                    return ToolResult { content: "search_memory requires non-empty 'keywords'".to_string(), is_error: true };
                }
                match guard.search_memory(&keywords, 10) {
                    Ok(entries) => ToolResult {
                        content: serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_string()),
                        is_error: false,
                    },
                    Err(e) => ToolResult { content: format!("Failed to search memory: {}", e), is_error: true },
                }
            }
            "search_memory_by_category" => {
                let category = params.get("category").and_then(|v| v.as_str()).unwrap_or("");
                if category.is_empty() {
                    return ToolResult { content: "search_memory_by_category requires non-empty 'category'".to_string(), is_error: true };
                }
                match guard.search_memory_by_category(category, 50) {
                    Ok(entries) => ToolResult {
                        content: serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_string()),
                        is_error: false,
                    },
                    Err(e) => ToolResult { content: format!("Failed to search memory by category: {}", e), is_error: true },
                }
            }
            "delete_memory" => {
                let memory_id = params.get("memory_id").and_then(serde_json::Value::as_i64).unwrap_or(0);
                if memory_id == 0 {
                    return ToolResult { content: "delete_memory requires non-zero 'memory_id'".to_string(), is_error: true };
                }
                match guard.delete_memory(memory_id) {
                    Ok(true) => ToolResult {
                        content: format!("Memory {} deleted.", memory_id),
                        is_error: false,
                    },
                    Ok(false) => ToolResult {
                        content: format!("No memory found with id {}.", memory_id),
                        is_error: false,
                    },
                    Err(e) => ToolResult { content: format!("Failed to delete memory: {}", e), is_error: true },
                }
            }
            _ => ToolResult {
                content: format!("Unknown memory tool: {}", tool_call.name),
                is_error: true,
            },
        }
    }

    async fn execute_search_history_tool(&self, tool_call: &ToolCall) -> ToolResult {
        let Some(storage) = &self.storage else {
            return ToolResult {
                content: "search_history requires storage".to_string(),
                is_error: true,
            };
        };
        let params = &tool_call.parameters;
        let query = params.get("query").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if query.is_empty() {
            return ToolResult {
                content: "search_history requires a non-empty 'query'".to_string(),
                is_error: true,
            };
        }
        let limit = params
            .get("limit")
            .and_then(serde_json::Value::as_u64)
            .map(|n| (n as usize).min(100))
            .unwrap_or(20);

        let guard = storage.clone();
        match guard.search_history(&query, limit, false) {
            Ok(snippets) if snippets.is_empty() => ToolResult {
                content: "No conversations found matching your search.".to_string(),
                is_error: false,
            },
            Ok(snippets) => {
                let lines: Vec<String> = snippets
                    .into_iter()
                    .map(|s| {
                        let ts = chrono::DateTime::from_timestamp(s.timestamp, 0)
                            .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string())
                            .unwrap_or_else(|| "unknown time".to_string());
                        format!(
                            "conversation_id: {}\ntime: {}\ncontent: {}\nrelevance_rank: {:.3}",
                            s.conversation_id, ts, s.content, s.rank
                        )
                    })
                    .collect();
                ToolResult {
                    content: lines.join("\n\n---\n\n"),
                    is_error: false,
                }
            }
            Err(e) => ToolResult {
                content: format!("search_history failed: {}", e),
                is_error: true,
            },
        }
    }

    async fn execute_list_scheduled_tasks(&self, tool_call: &ToolCall) -> ToolResult {
        let Some(storage) = &self.storage else {
            return ToolResult {
                content: "list_scheduled_tasks requires storage".to_string(),
                is_error: true,
            };
        };
        let params = &tool_call.parameters;
        let status_input = params.get("status").and_then(|v| v.as_str()).unwrap_or("pending");
        let status_filter: Option<&str> = if status_input == "all" { None } else { Some(status_input) };
        let limit = params
            .get("limit")
            .and_then(serde_json::Value::as_u64)
            .map(|n| (n as usize).min(100))
            .unwrap_or(20);

        let guard = storage.clone();
        match guard.list_scheduled_jobs(status_filter, limit) {
            Ok(jobs) if jobs.is_empty() => ToolResult {
                content: format!("No scheduled tasks found (status: {}).", status_input),
                is_error: false,
            },
            Ok(jobs) => {
                let lines: Vec<String> = jobs
                    .into_iter()
                    .map(|j| {
                        let run_at = match &self.schedule_service {
                            Some(svc) => format!(
                                "{} ({})",
                                svc.local_iso(j.run_at_utc_secs).replace('T', " "),
                                svc.timezone()
                            ),
                            None => chrono::DateTime::from_timestamp(j.run_at_utc_secs, 0)
                                .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string())
                                .unwrap_or_else(|| "unknown time".to_string()),
                        };
                        let mut parts = vec![
                            format!("id: {}", j.id),
                            format!("status: {}", if j.paused { "paused" } else { j.status.as_str() }),
                            format!("run_at: {}", run_at),
                            format!("message: {}", j.message),
                        ];
                        if j.schedule.is_some() {
                            let text = self.schedule_service.as_ref().map(|svc| svc.describe(&j));
                            parts.push(format!("schedule: {}", text.or(j.schedule.clone()).unwrap_or_default()));
                        }
                        if let Some(title) = &j.title {
                            parts.push(format!("title: {}", title));
                        }
                        if let Some(profile) = &j.profile_name {
                            parts.push(format!("profile: {}", profile));
                        }
                        if let Some(err) = &j.error_message {
                            parts.push(format!("error: {}", err));
                        }
                        parts.join("\n")
                    })
                    .collect();
                ToolResult {
                    content: lines.join("\n\n---\n\n"),
                    is_error: false,
                }
            }
            Err(e) => ToolResult {
                content: format!("list_scheduled_tasks failed: {}", e),
                is_error: true,
            },
        }
    }

    async fn execute_list_conversations(&self, tool_call: &ToolCall) -> ToolResult {
        let Some(storage) = &self.storage else {
            return ToolResult {
                content: "list_conversations requires storage".to_string(),
                is_error: true,
            };
        };
        let params = &tool_call.parameters;
        let limit = params
            .get("limit")
            .and_then(serde_json::Value::as_u64)
            .map(|n| (n as usize).min(100))
            .unwrap_or(20);

        let after_date_secs: Option<i64> = params
            .get("after_date")
            .and_then(|v| v.as_str())
            .and_then(|s| {
                // Accept full ISO 8601 or date-only strings
                chrono::DateTime::parse_from_rfc3339(s)
                    .map(|dt| dt.timestamp())
                    .ok()
                    .or_else(|| {
                        chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
                            .ok()
                            .map(|d| {
                                d.and_hms_opt(0, 0, 0)
                                    .map(|dt| {
                                        chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(
                                            dt,
                                            chrono::Utc,
                                        )
                                        .timestamp()
                                    })
                                    .unwrap_or(0)
                            })
                    })
            });

        let guard = storage.clone();
        match guard.list_conversations_metadata(limit, after_date_secs) {
            Ok(convs) if convs.is_empty() => ToolResult {
                content: "No conversations found.".to_string(),
                is_error: false,
            },
            Ok(convs) => {
                let lines: Vec<String> = convs
                    .into_iter()
                    .map(|c| {
                        let created = chrono::DateTime::from_timestamp(c.created_at, 0)
                            .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string())
                            .unwrap_or_else(|| "unknown".to_string());
                        let last_active = c
                            .last_message
                            .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0))
                            .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string())
                            .unwrap_or_else(|| "no messages".to_string());
                        let title = if c.title.is_empty() { "(untitled)" } else { &c.title };
                        let profile = c.profile_name.as_deref().unwrap_or("default");
                        format!(
                            "id: {}\ntitle: {}\ncreated: {}\nlast_active: {}\nprofile: {}",
                            c.id, title, created, last_active, profile
                        )
                    })
                    .collect();
                ToolResult {
                    content: lines.join("\n\n---\n\n"),
                    is_error: false,
                }
            }
            Err(e) => ToolResult {
                content: format!("list_conversations failed: {}", e),
                is_error: true,
            },
        }
    }

    async fn execute_get_conversation_messages(&self, tool_call: &ToolCall) -> ToolResult {
        let Some(storage) = &self.storage else {
            return ToolResult {
                content: "get_conversation_messages requires storage".to_string(),
                is_error: true,
            };
        };
        let params = &tool_call.parameters;
        let conversation_id = params
            .get("conversation_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let Some(conv_id) = conversation_id else {
            return ToolResult {
                content: "get_conversation_messages requires non-empty 'conversation_id'".to_string(),
                is_error: true,
            };
        };
        let limit = params
            .get("limit")
            .and_then(serde_json::Value::as_u64)
            .map(|n| (n as usize).min(200))
            .unwrap_or(50);

        let guard = storage.clone();
        match guard.load_conversation_messages_limited(&conv_id, limit) {
            Ok(messages) if messages.is_empty() => ToolResult {
                content: format!("No messages found for conversation {}.", conv_id),
                is_error: false,
            },
            Ok(messages) => {
                const MAX_CONTENT_LEN: usize = 2000;
                let lines: Vec<String> = messages
                    .into_iter()
                    .filter_map(|m| {
                        // Skip pure tool-result noise (tool role with no user-visible content)
                        // but keep user/assistant/summary messages.
                        let ts = chrono::DateTime::from_timestamp(m.created_at, 0)
                            .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string())
                            .unwrap_or_else(|| "unknown".to_string());

                        let label = if m.is_summary {
                            format!("[summary] {}", ts)
                        } else if m.role == "tool" {
                            let name = m.tool_name.as_deref().unwrap_or("tool");
                            format!("[tool: {}] {}", name, ts)
                        } else {
                            format!("[{}] {}", m.role, ts)
                        };

                        let body = if m.content.len() > MAX_CONTENT_LEN {
                            let mut cut = MAX_CONTENT_LEN;
                            while cut > 0 && !m.content.is_char_boundary(cut) {
                                cut -= 1;
                            }
                            format!("{}… (truncated)", &m.content[..cut])
                        } else {
                            m.content.clone()
                        };

                        if body.trim().is_empty() {
                            None
                        } else {
                            Some(format!("{}\n{}", label, body))
                        }
                    })
                    .collect();

                if lines.is_empty() {
                    return ToolResult {
                        content: format!("Conversation {} has no displayable messages.", conv_id),
                        is_error: false,
                    };
                }

                ToolResult {
                    content: lines.join("\n\n---\n\n"),
                    is_error: false,
                }
            }
            Err(e) => ToolResult {
                content: format!("get_conversation_messages failed: {}", e),
                is_error: true,
            },
        }
    }

    async fn execute_publish_image(
        &self,
        tool_call: &ToolCall,
        run_context: Option<&RunContext>,
    ) -> ToolResult {
        let Some(ctx) = run_context else {
            return ToolResult {
                content: "publish_image requires run context (conversation_id)".to_string(),
                is_error: true,
            };
        };
        let Some(conv_id) = ctx.conversation_id else {
            return ToolResult {
                content: "publish_image requires an active conversation".to_string(),
                is_error: true,
            };
        };

        let params = &tool_call.parameters;
        let path_str = params
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if path_str.is_empty() {
            return ToolResult {
                content: "publish_image requires non-empty 'path'".to_string(),
                is_error: true,
            };
        }

        let source = std::path::Path::new(path_str);
        let Some(ext) = source
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| is_publishable_image_extension(e))
        else {
            return ToolResult {
                content: "publish_image: path must be an image file (jpg, jpeg, png, gif, webp, bmp, or svg)"
                    .to_string(),
                is_error: true,
            };
        };

        match tokio::fs::metadata(source).await {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => {
                return ToolResult {
                    content: "publish_image: path is not a file".to_string(),
                    is_error: true,
                };
            }
            Err(e) => {
                return ToolResult {
                    content: format!("publish_image: cannot read path: {}", e),
                    is_error: true,
                };
            }
        }

        // Confine source reads to the uploads dir and the `@file:` root: the
        // model must not be able to expose arbitrary images from disk
        // (screenshots, photos, renamed sensitive files) via the web-served
        // static dir. Escape hatch: [agentic].publish_image_unrestricted_sources.
        let unrestricted = self
            .app_config
            .as_ref()
            .map(|c| c.agentic.publish_image_unrestricted_sources)
            .unwrap_or(false);
        if !unrestricted {
            let source_canon = match tokio::fs::canonicalize(source).await {
                Ok(p) => p,
                Err(e) => {
                    return ToolResult {
                        content: format!("publish_image: cannot resolve path: {}", e),
                        is_error: true,
                    };
                }
            };
            // No app config => no roots to confine against => reject (safe default).
            let allowed = self
                .app_config
                .as_ref()
                .map(|cfg| publish_source_in_allowed_root(cfg, &source_canon))
                .unwrap_or(false);
            if !allowed {
                tracing::warn!(
                    path = %source.display(),
                    "publish_image: rejected source outside uploads/files root"
                );
                return ToolResult {
                    content: "publish_image: source path must be inside the uploads directory \
                              or the configured files root ([files].root; default HOME). Set \
                              [agentic].publish_image_unrestricted_sources=true to override."
                        .to_string(),
                    is_error: true,
                };
            }
        }

        let static_base = match self.app_config.as_ref() {
            Some(cfg) => cfg.static_dir(),
            None => crate::config::AppConfig::default().static_dir(),
        };
        if let Err(e) = tokio::fs::create_dir_all(&static_base).await {
            return ToolResult {
                content: format!("publish_image: failed to prepare static dir: {}", e),
                is_error: true,
            };
        }
        let static_base_canon = match tokio::fs::canonicalize(&static_base).await {
            Ok(p) => p,
            Err(e) => {
                return ToolResult {
                    content: format!("publish_image: failed to resolve static dir: {}", e),
                    is_error: true,
                };
            }
        };

        let conv_dir = static_base.join(conv_id.to_string());
        if let Err(e) = tokio::fs::create_dir_all(&conv_dir).await {
            return ToolResult {
                content: format!("publish_image: failed to create conversation dir: {}", e),
                is_error: true,
            };
        }
        let conv_dir_canon = match tokio::fs::canonicalize(&conv_dir).await {
            Ok(p) => p,
            Err(e) => {
                return ToolResult {
                    content: format!("publish_image: failed to resolve conversation dir: {}", e),
                    is_error: true,
                };
            }
        };
        if !conv_dir_canon.starts_with(&static_base_canon) {
            return ToolResult {
                content: "publish_image: destination outside static dir".to_string(),
                is_error: true,
            };
        }

        let dest_name = format!("{}.{}", uuid::Uuid::new_v4(), ext);
        let dest = conv_dir.join(&dest_name);
        if let Err(e) = tokio::fs::copy(source, &dest).await {
            return ToolResult {
                content: format!("publish_image: copy failed: {}", e),
                is_error: true,
            };
        }

        let dest_canon = match tokio::fs::canonicalize(&dest).await {
            Ok(p) => p,
            Err(e) => {
                let _ = tokio::fs::remove_file(&dest).await;
                return ToolResult {
                    content: format!("publish_image: failed to verify copied file: {}", e),
                    is_error: true,
                };
            }
        };
        if !dest_canon.starts_with(&static_base_canon) {
            let _ = tokio::fs::remove_file(&dest).await;
            return ToolResult {
                content: "publish_image: copied file escaped static dir".to_string(),
                is_error: true,
            };
        }

        let marker = format!("luna-static:{}/{}", conv_id, dest_name);
        let alt = params
            .get("alt")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("image");
        let markdown = format!("![{alt}]({marker})");
        let json = serde_json::json!({
            "marker": marker,
            "markdown": markdown,
        });
        ToolResult {
            content: json.to_string(),
            is_error: false,
        }
    }

    async fn execute_schedule_task(
        &self,
        tool_call: &ToolCall,
        run_context: Option<&RunContext>,
    ) -> ToolResult {
        let Some(svc) = &self.schedule_service else {
            return ToolResult {
                content: "schedule_task is not available (no schedule service)".to_string(),
                is_error: true,
            };
        };
        let Some(ctx) = run_context else {
            return ToolResult {
                content: "schedule_task requires run context (conversation_id and profile_name)".to_string(),
                is_error: true,
            };
        };
        let params = &tool_call.parameters;
        let run_at = params.get("run_at").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let message = params.get("message").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let schedule = params.get("schedule").and_then(|v| v.as_str()).map(String::from);
        let new_conversation = params.get("new_conversation").and_then(serde_json::Value::as_bool).unwrap_or(false);
        let title = params.get("title").and_then(|v| v.as_str()).map(String::from);

        if message.is_empty() {
            return ToolResult {
                content: "schedule_task requires non-empty 'message'".to_string(),
                is_error: true,
            };
        }

        // Cap pending jobs (SEC-7): a prompt-injected or runaway model must not
        // be able to install unbounded future autonomous runs. Both a
        // per-conversation and a global ceiling are enforced.
        const MAX_PENDING_PER_CONVERSATION: usize = 25;
        const MAX_PENDING_TOTAL: usize = 100;
        if let Some(storage) = &self.storage {
            let guard = storage.clone();
            if let Ok(jobs) = guard.list_scheduled_jobs(Some("pending"), MAX_PENDING_TOTAL + 1) {
                if jobs.len() > MAX_PENDING_TOTAL {
                    return ToolResult {
                        content: format!(
                            "schedule_task: too many pending scheduled tasks ({} > {MAX_PENDING_TOTAL}); cancel some first",
                            jobs.len()
                        ),
                        is_error: true,
                    };
                }
                let conv = ctx.conversation_id.map(|c| c.to_string());
                let mine = jobs.iter().filter(|j| j.conversation_id == conv).count();
                if mine >= MAX_PENDING_PER_CONVERSATION {
                    return ToolResult {
                        content: format!(
                            "schedule_task: this conversation already has {mine} pending scheduled tasks (max {MAX_PENDING_PER_CONVERSATION}); cancel some first"
                        ),
                        is_error: true,
                    };
                }
            }
        }

        match svc
            .schedule_task(ScheduleTaskRequest {
                conversation_id: ctx.conversation_id,
                message,
                run_at,
                schedule,
                profile_name: Some(ctx.profile_name.clone()),
                title,
                new_conversation,
            })
            .await
        {
            Ok(job) => {
                let schedule_desc = job
                    .schedule
                    .as_ref()
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("once"))
                    .map(|_| format!(", recurring: {}", svc.describe(&job)))
                    .unwrap_or_default();
                let run_at_local = format!(
                    "{} ({})",
                    svc.local_iso(job.run_at_utc_secs).replace('T', " "),
                    svc.timezone()
                );
                ToolResult {
                    content: format!(
                        "Scheduled for {} (id: {}){}",
                        run_at_local,
                        job.id,
                        schedule_desc
                    ),
                    is_error: false,
                }
            }
            Err(e) => ToolResult {
                content: format!("Failed to schedule: {}", e),
                is_error: true,
            },
        }
    }

    async fn execute_cancel_scheduled_task(&self, tool_call: &ToolCall) -> ToolResult {
        let Some(svc) = &self.schedule_service else {
            return ToolResult {
                content: "cancel_scheduled_task is not available (no schedule service)".to_string(),
                is_error: true,
            };
        };
        let job_id = tool_call
            .parameters
            .get("job_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if job_id.is_empty() {
            return ToolResult {
                content: "cancel_scheduled_task requires non-empty 'job_id'".to_string(),
                is_error: true,
            };
        }
        match svc.cancel_scheduled_task(job_id).await {
            Ok(true) => ToolResult {
                content: format!("Scheduled task {} has been cancelled.", job_id),
                is_error: false,
            },
            Ok(false) => ToolResult {
                content: format!(
                    "No scheduled task found with id '{}'. It may have already run or been cancelled.",
                    job_id
                ),
                is_error: false,
            },
            Err(e) => ToolResult {
                content: format!("Failed to cancel scheduled task: {}", e),
                is_error: true,
            },
        }
    }

    /// Sign-in gate for an MCP tool call. Returns the "sign in first" tool
    /// result when the server providing `tool_call` needs a sign-in
    /// (`needs_auth` / `auth_expired` state), or, with `failed`, when the
    /// call itself was rejected as unauthorized. Emits `McpAuthRequired`
    /// once per server per run. `None`: not a sign-in problem (or the tool
    /// no longer routes to a server).
    async fn auth_gate(
        &self,
        tool_call: &ToolCall,
        agent_tx: Option<&tokio::sync::mpsc::Sender<AgentUpdate>>,
        failed: bool,
    ) -> Option<ToolResult> {
        use agentic_loop::mcp_servers_registry::model::AuthState;
        let (server, display_name, state) = {
            let reg = self.mcp_registry.read().await;
            let (server, _) = reg.connection_for_tool(&tool_call.name)?;
            let display_name = reg
                .server_config(&server)
                .and_then(|c| c.display_name.clone())
                .filter(|d| !d.trim().is_empty())
                .unwrap_or_else(|| server.clone());
            let state = reg.auth_state(&server);
            (server, display_name, state)
        };
        let status = match state {
            Some(AuthState::NeedsAuth { .. }) => "needs_auth",
            Some(AuthState::AuthExpired { .. }) => "auth_expired",
            // A connected server that rejected the session.
            _ if failed => "auth_expired",
            _ => return None,
        };
        let first = self
            .auth_notified
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(server.clone());
        tracing::info!(server = %server, tool = %tool_call.name, status, notify = first, "MCP tool call needs a sign-in");
        if first && let Some(tx) = agent_tx {
            let _ = tx
                .send(AgentUpdate::McpAuthRequired {
                    server,
                    display_name: display_name.clone(),
                    tool: tool_call.name.clone(),
                    status: status.to_string(),
                })
                .await;
        }
        Some(auth_required_tool_result(&display_name))
    }

    async fn execute_tool_with_retry(
        &self,
        tool_call: ToolCall,
        agent_tx: Option<&tokio::sync::mpsc::Sender<AgentUpdate>>,
    ) -> ToolResult {
        // A server waiting for a sign-in can't serve the call: tell the
        // model (and the user, via the chat card) instead of calling,
        // retrying or restarting it.
        if let Some(r) = self.auth_gate(&tool_call, agent_tx, false).await {
            return r;
        }
        let mut attempt: u8 = 0;
        let max_retries: u8 = 2;
        let per_call_timeout = Duration::from_secs(self.tool_call_timeout_secs);

        /// Result of one attempt that didn't succeed.
        enum CallOutcome {
            /// Routing / connection / tool error.
            Failed(agentic_loop::error::AgenticLoopError),
            /// Timed out before the call was sent (queued or waiting for
            /// the connection): no restart.
            NotDispatched,
            /// Sent to `server_name`'s session `generation`, then timed out;
            /// `permit` is still held for the restart decision.
            TimedOut {
                server_name: String,
                generation: u64,
                permit: agentic_loop::mcp_connection::CallPermit,
            },
        }

        loop {
            attempt += 1;
            let tool_name = tool_call.name.clone();
            // Dispatch phase, bounded by `per_call_timeout` and never a
            // reason to restart: route under a short registry read lock, wait
            // for the server's call permit (the `serialize_calls` queue),
            // then take a handle on the *current* session. No registry or
            // connection lock is held while the call itself runs.
            let dispatch = async {
                let routed = self.mcp_registry.read().await.connection_for_tool(&tool_name);
                let Some((server_name, conn)) = routed else {
                    return Err(agentic_loop::error::AgenticLoopError::MCPConnectionError(format!(
                        "Tool '{}' not found in any MCP server",
                        tool_name
                    )));
                };
                // Keep these as separate statements: the connection read
                // guard must be released before waiting for the permit, or a
                // queued call would block the restart's write lock.
                let permit_source = conn.read().await.call_handle()?;
                let permit = permit_source.acquire().await;
                let handle = conn.read().await.call_handle()?;
                Ok((server_name, permit, handle))
            };
            let outcome = match timeout(per_call_timeout, dispatch).await {
                Err(_) => CallOutcome::NotDispatched,
                Ok(Err(e)) => CallOutcome::Failed(e),
                Ok(Ok((server_name, permit, handle))) => {
                    // Only the call itself is timed from here on.
                    let params = tool_call_to_params(&tool_call);
                    let call = handle.call_tool_permitted(&permit, tool_name, params.arguments.unwrap_or_default());
                    let result = timeout(per_call_timeout, call).await;
                    match result {
                        Ok(Ok(sdk_result)) => return ToolResult::from(&sdk_result),
                        Ok(Err(e)) => CallOutcome::Failed(e),
                        Err(_) => CallOutcome::TimedOut {
                            server_name,
                            generation: handle.generation(),
                            permit,
                        },
                    }
                }
            };
            match outcome {
                CallOutcome::Failed(agentic_loop::error::AgenticLoopError::MCPAuthRequired(msg)) => {
                    // Rejected as unauthorized: no retry, no restart.
                    if let Some(r) = self.auth_gate(&tool_call, agent_tx, true).await {
                        return r;
                    }
                    tracing::info!(tool = %tool_call.name, reason = %msg, "MCP tool call needs a sign-in (server no longer routed)");
                    return ToolResult {
                        content: "Tool unavailable: the user must sign in to this tool's server first. Tell the \
                                  user and stop using this server's tools until they confirm."
                            .to_string(),
                        is_error: true,
                    };
                }
                CallOutcome::Failed(e) => {
                    if let Some(tx) = agent_tx {
                        let _ = tx.send(AgentUpdate::ToolError {
                            tool_call_id: tool_call.id.clone(),
                            name: tool_call.name.clone(),
                            error: e.to_string(),
                            retryable: attempt <= max_retries,
                        }).await;
                    }
                    if attempt > max_retries {
                        return ToolResult {
                            content: format!("Error: {}", e),
                            is_error: true,
                        };
                    }
                }
                CallOutcome::NotDispatched | CallOutcome::TimedOut { .. } => {
                    // A dispatched call that timed out: the MCP child process
                    // is very likely wedged (mid-request, stdio buffers stale,
                    // etc.), so restart the session that handled it before
                    // either retrying or returning the timeout. Skipped if the
                    // session already changed (another caller's timeout
                    // restarted it). The registry lock is only held for
                    // lookups, never across the restart; a failed restart
                    // marks the server failed (background retry picks it up).
                    // The call permit is held until the decision is made, so
                    // with `serialize_calls` the next queued call isn't sent
                    // to a server that may still be busy with this one.
                    let restart_note = match outcome {
                        CallOutcome::TimedOut { server_name, generation, permit } => {
                            // Detached task: if this agent run is aborted
                            // mid-restart, the restart (and `mark_failed` on
                            // failure) still completes instead of leaving the
                            // server half-restarted. The permit moves with it,
                            // so queued calls wait for the outcome either way.
                            let registry = self.mcp_registry.clone();
                            let name = server_name.clone();
                            let restarted = tokio::spawn(async move {
                                let r = agentic_loop::mcp_servers_registry::MCPServerRegistry::restart_shared(
                                    &registry,
                                    &name,
                                    Some(generation),
                                )
                                .await;
                                drop(permit);
                                r
                            })
                            .await
                            .unwrap_or_else(|e| {
                                Err(agentic_loop::error::AgenticLoopError::MCPConnectionError(format!(
                                    "MCP restart task failed: {e}"
                                )))
                            });
                            match restarted {
                                Ok(false) => {
                                    tracing::info!(
                                        server = %server_name,
                                        tool = %tool_call.name,
                                        "MCP tool call timed out; server already restarted by another call"
                                    );
                                    format!(" (MCP server '{}' was already restarted)", server_name)
                                }
                                Ok(true) => {
                                    tracing::warn!(
                                        server = %server_name,
                                        tool = %tool_call.name,
                                        timeout_secs = self.tool_call_timeout_secs,
                                        "MCP tool call timed out; restarted server"
                                    );
                                    format!(" (restarted MCP server '{}')", server_name)
                                }
                                Err(e) => {
                                    tracing::error!(
                                        server = %server_name,
                                        tool = %tool_call.name,
                                        error = %e,
                                        "Failed to restart MCP server after tool-call timeout"
                                    );
                                    format!(" (failed to restart MCP server '{}': {})", server_name, e)
                                }
                            }
                        }
                        _ => {
                            // Never dispatched: still queued behind other
                            // calls (`serialize_calls`) or waiting for the
                            // server's connection (e.g. mid-restart by another
                            // caller), so there is no session of ours to
                            // restart.
                            tracing::warn!(
                                tool = %tool_call.name,
                                "Tool-call timeout before the call reached an MCP server; not restarting"
                            );
                            " (call not dispatched: MCP server busy; not restarted)".to_string()
                        }
                    };

                    let err_msg = format!("Timeout after {:?}{}", per_call_timeout, restart_note);
                    if let Some(tx) = agent_tx {
                        let _ = tx.send(AgentUpdate::ToolError {
                            tool_call_id: tool_call.id.clone(),
                            name: tool_call.name.clone(),
                            error: err_msg.clone(),
                            retryable: attempt <= max_retries,
                        }).await;
                    }
                    if attempt > max_retries {
                        return ToolResult {
                            content: format!("Timeout{}", restart_note),
                            is_error: true,
                        };
                    }
                }
            }
        }
    }

    async fn process_non_streaming(
        &mut self,
        mut messages: Vec<Message>,
        agent_tx: Option<tokio::sync::mpsc::Sender<AgentUpdate>>,
        run_context: Option<RunContext>,
    ) -> Result<String> {
        let max_turns = self
            .app_config
            .as_ref()
            .map(|c| c.agentic.max_turns)
            .unwrap_or(crate::config::default_agentic_max_turns());
        let mut turn: u32 = 0;
        loop {
            turn += 1;
            if turn > max_turns {
                let msg = format!(
                    "Agentic loop stopped: reached the maximum of {max_turns} turns for a single run."
                );
                tracing::warn!(max_turns, "Agentic loop turn cap reached (non-streaming)");
                if let Some(tx) = agent_tx.as_ref() {
                    let _ = tx.send(AgentUpdate::ModelError { error: msg.clone() }).await;
                }
                return Ok(msg);
            }
            let available_tools = self.build_available_tools(&run_context).await?;

            // P0c: same bounded-backoff retry as the streaming path.
            let llm_client = self.llm_client.clone();
            let tools_for_call = available_tools.clone();
            let messages_for_call = messages.clone();
            let response_result = with_llm_retry(|| {
                let messages = messages_for_call.clone();
                let tools = tools_for_call.clone();
                let client = llm_client.clone();
                async move {
                    client
                        .send_message_with_tools(messages, tools, None, None)
                        .await
                }
            })
            .await;

            let response = match response_result {
                Ok(resp) => resp,
                Err(LlmError::StreamTruncated { bytes_read, last_event_age_ms, reason }) => {
                    tracing::error!(
                        bytes_read = bytes_read,
                        last_event_age_ms = last_event_age_ms,
                        reason = %reason,
                        "Non-streaming call truncated"
                    );
                    if let Some(tx) = agent_tx.as_ref() {
                        let _ = tx.send(AgentUpdate::ModelError {
                            error: format!("Provider truncated the response ({reason})."),
                        }).await;
                    }
                    return Err(anyhow::anyhow!(
                        "non-streaming call truncated: {reason}"
                    ));
                }
                Err(LlmError::LengthTruncated { partial_tool_calls, .. }) => {
                    tracing::error!(
                        partial_tool_calls = partial_tool_calls,
                        "Model hit max_tokens before producing any usable output (non-streaming)"
                    );
                    if let Some(tx) = agent_tx.as_ref() {
                        let _ = tx.send(AgentUpdate::ModelError {
                            error: "Model hit max_tokens before producing any usable output. Consider raising max_tokens.".to_string(),
                        }).await;
                    }
                    return Err(anyhow::anyhow!(
                        "model output truncated by length limit before any usable output"
                    ));
                }
                Err(LlmError::CredentialRenewal { retry_after, message }) => {
                    tracing::error!(
                        retry_after_ms = retry_after.map(|d| d.as_millis() as u64).unwrap_or(0),
                        "Non-streaming LLM call exhausted retries on a credential that needs renewing: {}",
                        message
                    );
                    if let Some(tx) = agent_tx.as_ref() {
                        let _ = tx.send(AgentUpdate::ModelError {
                            error: format!(
                                "Subscription login needs refreshing (retried {} times): {}. Re-run the vendor sign-in on the server (`claude login`, `codex login`, `gemini`) — no restart needed.",
                                LLM_RETRY_MAX_ATTEMPTS, message
                            ),
                        }).await;
                    }
                    return Err(anyhow::anyhow!(
                        "LLM call exhausted retries on credential renewal: {}",
                        message
                    ));
                }
                Err(LlmError::RateLimited { retry_after, message })
                | Err(LlmError::ServerBusy { retry_after, message, .. }) => {
                    tracing::error!(
                        retry_after_ms = retry_after.map(|d| d.as_millis() as u64).unwrap_or(0),
                        "Non-streaming LLM call exhausted retries on transient error: {}",
                        message
                    );
                    if let Some(tx) = agent_tx.as_ref() {
                        let _ = tx.send(AgentUpdate::ModelError {
                            error: format!(
                                "Provider rate-limited / overloaded and didn't recover after {} retries: {}",
                                LLM_RETRY_MAX_ATTEMPTS, message
                            ),
                        }).await;
                    }
                    return Err(anyhow::anyhow!(
                        "LLM call exhausted retries on transient error: {}",
                        message
                    ));
                }
                Err(LlmError::EmptyToolCallsCompletion { partial_tool_calls }) => {
                    // Fix 3 / non-streaming: with_llm_retry already
                    // retried this up to LLM_RETRY_MAX_ATTEMPTS via
                    // transient_retry_after. If we're here, the provider
                    // is genuinely stuck and we should surface a clear
                    // error to the user.
                    tracing::error!(
                        partial_tool_calls = partial_tool_calls,
                        max_attempts = LLM_RETRY_MAX_ATTEMPTS,
                        "Non-streaming LLM call exhausted retries on empty tool-calls completion"
                    );
                    if let Some(tx) = agent_tx.as_ref() {
                        let _ = tx.send(AgentUpdate::ModelError {
                            error: format!(
                                "Provider returned empty tool-calls completion ({} partial tool call(s) dropped) and didn't recover after {} retries. Check llm_call logs with target=llm.body for the captured response body.",
                                partial_tool_calls, LLM_RETRY_MAX_ATTEMPTS
                            ),
                        }).await;
                    }
                    return Err(anyhow::anyhow!(
                        "empty tool-calls completion not recovered after {} retries",
                        LLM_RETRY_MAX_ATTEMPTS
                    ));
                }
                Err(e) => {
                    tracing::error!(error = %e, "Non-streaming LLM call failed");
                    if let Some(tx) = agent_tx.as_ref() {
                        let _ = tx.send(AgentUpdate::ModelError {
                            error: format!("Model communication failed: {}", e),
                        }).await;
                    }
                    return Err(e).context("LLM call failed");
                }
            };

            if let Some(tx) = agent_tx.as_ref() {
                let _ = tx.send(AgentUpdate::AssistantStreamingStarted).await;
                if !response.content.is_empty() {
                    let _ = tx.send(AgentUpdate::AssistantDelta {
                        text_chunk: response.content.clone(),
                        seq: 1,
                    }).await;
                }
                let _ = tx.send(AgentUpdate::AssistantComplete {
                    full_text: response.content.clone(),
                    reasoning_content: response.reasoning_content.clone(),
                }).await;
            }

            if response.tool_calls.is_empty() {
                // P0b: same empty-completion guard as the streaming path.
                if response.content.is_empty() {
                    let reason = if response
                        .reasoning_content
                        .as_ref()
                        .map(|s| !s.is_empty())
                        .unwrap_or(false)
                    {
                        "reasoning-only output with no text or tool calls"
                    } else {
                        "no text and no tool calls"
                    };
                    tracing::error!(
                        reasoning_chars = response
                            .reasoning_content
                            .as_ref()
                            .map(std::string::String::len)
                            .unwrap_or(0),
                        "Model produced empty completion (non-streaming): {}",
                        reason
                    );
                    if let Some(tx) = agent_tx.as_ref() {
                        let _ = tx.send(AgentUpdate::ModelError {
                            error: format!(
                                "Model produced no actionable output ({}). The conversation has been stopped.",
                                reason
                            ),
                        }).await;
                    }
                    return Err(anyhow::anyhow!(
                        "model produced empty completion: {}",
                        reason
                    ));
                }

                if let Some(tx) = agent_tx.as_ref() {
                    let _ = tx.send(AgentUpdate::ConversationComplete {
                        final_text: response.content.clone(),
                    }).await;
                }
                return Ok(response.content);
            }

            if let Some(tx) = agent_tx.as_ref() {
                let plan_items: Vec<PlannedTool> = response
                    .tool_calls
                    .iter()
                    .map(|tc| PlannedTool {
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        params_json: serde_json::to_string(&tc.parameters).unwrap_or_default(),
                    })
                    .collect();
                if !plan_items.is_empty() {
                    let _ = tx.send(AgentUpdate::ToolPlanned { plan_items }).await;
                }
            }

            let mut assistant_msg = Message::new_with_tool_calls(
                Role::Assistant,
                response.content.clone(),
                response.tool_calls.clone(),
            );
            assistant_msg.reasoning_content = response.reasoning_content.clone();
            messages.push(assistant_msg);

            for tool_call in response.tool_calls {
                if let Some(tx) = agent_tx.as_ref() {
                    let _ = tx.send(AgentUpdate::ToolStarted {
                        tool_call_id: tool_call.id.clone(),
                        name: tool_call.name.clone(),
                        params_json: serde_json::to_string(&tool_call.parameters)
                            .unwrap_or_default(),
                    }).await;
                }

                let result = self.run_tool_call(&tool_call, run_context.as_ref(), agent_tx.as_ref()).await;

                if let Some(tx) = agent_tx.as_ref() {
                    let _ = tx.send(AgentUpdate::ToolResult {
                        tool_call_id: tool_call.id.clone(),
                        name: tool_call.name.clone(),
                        result_json: result.content.clone(),
                    }).await;
                }

                messages.push(Message::new_tool_result(
                    tool_call.id.clone(),
                    result.content,
                    result.is_error,
                ));
            }
        }
    }

    async fn execute_vision_analyze_tool(
        &self,
        tool_call: &ToolCall,
        run_context: Option<&RunContext>,
    ) -> ToolResult {
        let Some(config) = self.app_config.as_deref() else {
            return vision_err("vision_analyze requires app configuration");
        };
        let Some(storage) = &self.storage else {
            return vision_err("vision_analyze requires storage");
        };
        let Some(client) = config.vision_client() else {
            return vision_err("vision_analyze requires [vision] enabled with a profile");
        };

        let attachment_id = tool_call
            .parameters
            .get("attachment_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let path_param = tool_call
            .parameters
            .get("path")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let instruction = tool_call
            .parameters
            .get("instruction")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let path = if let Some(uid) = attachment_id {
            let conv = run_context.and_then(|c| c.conversation_id);
            match resolve_uploaded_attachment(&config.uploads_dir(), conv, uid).await {
                Some(p) => p,
                None => return vision_err(&format!("no uploaded attachment found for id '{uid}'")),
            }
        } else if let Some(raw) = path_param {
            match resolve_workspace_path(&config.files_root(), raw) {
                Some(p) => p,
                None => return vision_err("path is outside the allowed root or not found"),
            }
        } else {
            return vision_err("vision_analyze requires 'attachment_id' or 'path'");
        };

        let Some(path_str) = path.to_str().map(str::to_string) else {
            return vision_err("path is not valid UTF-8");
        };
        let attachment = match crate::llm::file_utils::create_attachment(&path_str) {
            Ok(a) => a,
            Err(e) => return vision_err(&format!("failed to read attachment: {e}")),
        };
        if !attachment.mime_type.starts_with("image/") {
            return vision_err("vision_analyze only supports image files");
        }

        match crate::services::vision::describe_cached(
            storage,
            &client,
            config,
            &attachment,
            instruction,
        )
        .await
        {
            Ok(description) => ToolResult {
                content: serde_json::json!({
                    "file_name": attachment.file_name,
                    "description": description,
                })
                .to_string(),
                is_error: false,
            },
            Err(e) => vision_err(&format!("vision_analyze failed: {e}")),
        }
    }

    async fn execute_read_attachment(&self, tool_call: &ToolCall, run_context: Option<&RunContext>) -> ToolResult {
        let error = |e: String| ToolResult { content: format!("read_attachment: {e}"), is_error: true };
        let (Some(config), Some(conversation)) =
            (self.app_config.as_deref(), run_context.and_then(|c| c.conversation_id))
        else {
            return error("requires an active conversation".into());
        };
        let params = &tool_call.parameters;
        let id = params.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
        let Some(path) = resolve_uploaded_attachment(&config.uploads_dir(), Some(conversation), id).await else {
            return error(format!("there is no attached file with id '{id}'"));
        };
        let offset = params.get("offset").and_then(serde_json::Value::as_u64).unwrap_or(0) as usize;
        let find = params.get("find").and_then(|v| v.as_str()).map(str::trim).filter(|f| !f.is_empty());
        match tokio::task::spawn_blocking(move || crate::llm::extract::text(&path)).await {
            Ok(Ok(text)) => match attachment_part(&text, offset, find) {
                Ok(content) => ToolResult { content, is_error: false },
                Err(e) => error(e),
            },
            Ok(Err(e)) => error(e),
            Err(_) => error("the file could not be processed".into()),
        }
    }

    async fn execute_attachment_search_tool(
        &self,
        tool_call: &ToolCall,
        run_context: Option<&RunContext>,
    ) -> ToolResult {
        let Some(storage) = &self.storage else {
            return ToolResult {
                content: "search_attachment_chunks requires storage".to_string(),
                is_error: true,
            };
        };
        let Some(ctx) = run_context else {
            return ToolResult {
                content: "search_attachment_chunks requires run context".to_string(),
                is_error: true,
            };
        };
        let Some(conv) = ctx.conversation_id else {
            return ToolResult {
                content: "search_attachment_chunks requires an active conversation".to_string(),
                is_error: true,
            };
        };
        let Some(provider) = ctx.embedding_provider.as_ref() else {
            return ToolResult {
                content: "search_attachment_chunks requires embedding to be enabled (same setup as memory vector search).".to_string(),
                is_error: true,
            };
        };
        let query = tool_call
            .parameters
            .get("query")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if query.is_empty() {
            return ToolResult {
                content: "search_attachment_chunks requires non-empty 'query'".to_string(),
                is_error: true,
            };
        }
        let emb = match provider.embed(query).await {
            Ok(e) => e,
            Err(e) => {
                return ToolResult {
                    content: format!("embedding failed: {}", e),
                    is_error: true,
                };
            }
        };
        let guard = storage.clone();
        match guard.search_attachment_chunks_by_vector(
            &conv.to_string(),
            &emb,
            ctx.attachment_rag.search_limit,
            ctx.attachment_rag.max_distance,
        ) {
            Ok(hits) => {
                #[derive(serde::Serialize)]
                struct HitSer {
                    attachment_uid: String,
                    file_name: String,
                    chunk_index: i32,
                    text: String,
                    distance: f32,
                }
                let payload: Vec<HitSer> = hits
                    .into_iter()
                    .map(|h| HitSer {
                        attachment_uid: h.attachment_uid,
                        file_name: h.file_name,
                        chunk_index: h.chunk_index,
                        text: h.text,
                        distance: h.distance,
                    })
                    .collect();
                ToolResult {
                    content: serde_json::to_string(&payload).unwrap_or_else(|_| "[]".to_string()),
                    is_error: false,
                }
            }
            Err(e) => ToolResult {
                content: format!("search failed: {}", e),
                is_error: true,
            },
        }
    }
}

#[cfg(test)]
mod client_tools_tests {
    use super::*;
    use crate::services::client_tools::{ClientToolBroker, ClientToolMessage, ClientTools, PhoneOffer, PHONE};

    fn run(client_tools: Option<ClientTools>) -> RunContext {
        RunContext {
            conversation_id: None,
            profile_name: "p".into(),
            allowed_tool_names: std::collections::HashSet::new(),
            embedding_provider: None,
            attachment_rag: Default::default(),
            depth: 0,
            client_tools: client_tools.map(Arc::new),
        }
    }

    /// Listed and carried out only in a run whose message offered it. Workers
    /// and scheduled tasks have no offer.
    #[tokio::test]
    async fn phone_tools_belong_to_the_run_that_offered_them() {
        let registry = Arc::new(RwLock::new(MCPServerRegistry::new()));
        let llm = crate::llm::build_llm_client(&crate::config::ModelPreset::default());
        let lp = AgenticLoop::new(registry, llm, None, 5);
        let call = ToolCall {
            id: "1".into(),
            name: PHONE.into(),
            parameters: serde_json::json!({"action": "timer", "value": "1m"}),
        };

        let without = run(None);
        assert!(!lp.build_available_tools(&Some(without.clone())).await.unwrap().iter().any(|d| d.name == PHONE));
        assert!(lp.run_tool_call(&call, Some(&without), None).await.is_error);

        let broker = Arc::new(ClientToolBroker::default());
        let connection = uuid::Uuid::new_v4();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let policy = crate::config::ToolsPolicy { enabled_tools: vec!["*".into()], ..Default::default() };
        let offer = PhoneOffer { actions: vec!["timer".into()], read: Vec::new() };
        let send = Box::new(move |m| tx.try_send(m).is_ok());
        let with = run(ClientTools::new(broker.clone(), connection, send, &offer, &policy));
        assert!(lp.build_available_tools(&Some(with.clone())).await.unwrap().iter().any(|d| d.name == PHONE));

        let phone = async {
            let Some(ClientToolMessage::Call { call_id, params, .. }) = rx.recv().await else { panic!("no call") };
            assert_eq!(params["value"], "1m");
            broker.complete(connection, &call_id, "done".into(), false);
        };
        let (result, ()) = tokio::join!(lp.run_tool_call(&call, Some(&with), None), phone);
        assert_eq!((result.content.as_str(), result.is_error), ("done", false));
    }
}

#[cfg(test)]
mod mcp_auth_tests {
    use super::*;
    use agentic_loop::mcp::Tool;
    use agentic_loop::mcp_config::model::MCPServerConfig;
    use agentic_loop::mcp_connection::MCPConnection;
    use agentic_loop::mcp_servers_registry::model::AuthState;

    /// A registered (never connected) remote server listing `tool`.
    fn register(reg: &mut MCPServerRegistry, name: &str, display: Option<&str>, tool: &str) -> Arc<RwLock<MCPConnection>> {
        let cfg = MCPServerConfig {
            url: Some("http://127.0.0.1:1/mcp".into()),
            display_name: display.map(str::to_string),
            ..Default::default()
        };
        let conn = MCPConnection::new(name.into(), cfg.clone());
        *conn.tools_handle().write().unwrap() = Arc::new(vec![Tool::new(tool.to_string(), "d", serde_json::Map::new())]);
        let handle = reg.insert_connection(name.into(), conn);
        reg.server_configs.insert(name.into(), cfg);
        handle
    }

    fn call(name: &str) -> ToolCall {
        ToolCall { id: format!("id-{name}"), name: name.into(), parameters: serde_json::json!({}) }
    }

    /// Auth-expired / needs-auth servers: friendly tool result, no call /
    /// retry / restart, one `McpAuthRequired` per server per run; the
    /// expired server's cached tools stay listed for the model.
    #[tokio::test]
    async fn sign_in_required_result_and_single_event_per_server() {
        let mut reg = MCPServerRegistry::new();
        let notion = register(&mut reg, "notion", Some("Notion"), "notion_search");
        notion.read().await.auth_expired_handle().store(true, std::sync::atomic::Ordering::Relaxed);
        register(&mut reg, "linear", None, "linear_issues");
        reg.set_auth_state("linear", AuthState::NeedsAuth { challenge: None });
        let registry = Arc::new(RwLock::new(reg));
        let llm = crate::llm::build_llm_client(&crate::config::ModelPreset::default());
        let lp = AgenticLoop::new(registry.clone(), llm, None, 5);
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);

        for _ in 0..3 {
            let r = tokio::time::timeout(Duration::from_secs(2), lp.execute_tool_with_retry(call("notion_search"), Some(&tx)))
                .await
                .expect("no call / retry / timeout path");
            assert!(r.is_error);
            assert!(r.content.contains("must sign in to Notion first"), "{}", r.content);
        }
        let r = lp.execute_tool_with_retry(call("linear_issues"), Some(&tx)).await;
        assert!(r.is_error && r.content.contains("sign in to linear first"), "{}", r.content);
        drop(tx);

        let mut events = Vec::new();
        while let Some(u) = rx.recv().await {
            events.push(u);
        }
        let auth: Vec<(String, String, String, String)> = events
            .iter()
            .filter_map(|u| match u {
                AgentUpdate::McpAuthRequired { server, display_name, tool, status } => {
                    Some((server.clone(), display_name.clone(), tool.clone(), status.clone()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            auth,
            vec![
                ("notion".into(), "Notion".into(), "notion_search".into(), "auth_expired".into()),
                ("linear".into(), "linear".into(), "linear_issues".into(), "needs_auth".into()),
            ]
        );
        assert_eq!(events.len(), 2, "no ToolError / retries: {events:?}");

        // Not restarted: same session, still registered.
        let reg = registry.read().await;
        assert!(Arc::ptr_eq(&reg.servers["notion"], &notion));
        assert_eq!(notion.read().await.generation(), 0);
        drop(reg);

        // The expired server's cached tools are still offered to the model.
        let defs = lp.build_available_tools(&None).await.unwrap();
        assert!(defs.iter().any(|d| d.name == "notion_search"));

        // A new run notifies again (the per-run set is reset by process_message).
        lp.auth_notified.lock().unwrap().clear();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        lp.execute_tool_with_retry(call("notion_search"), Some(&tx)).await;
        drop(tx);
        assert!(matches!(rx.recv().await, Some(AgentUpdate::McpAuthRequired { .. })));
    }

    /// Healthy servers are not gated.
    #[tokio::test]
    async fn connected_server_is_not_gated() {
        let mut reg = MCPServerRegistry::new();
        register(&mut reg, "ok", None, "ok_tool");
        let registry = Arc::new(RwLock::new(reg));
        let llm = crate::llm::build_llm_client(&crate::config::ModelPreset::default());
        let lp = AgenticLoop::new(registry, llm, None, 5);
        assert!(lp.auth_gate(&call("ok_tool"), None, false).await.is_none());
        // An unauthorized call on it is reported as a sign-in problem.
        let r = lp.auth_gate(&call("ok_tool"), None, true).await.unwrap();
        assert!(r.is_error && r.content.contains("sign in to ok first"));
    }
}

#[cfg(test)]
mod vision_tool_tests {
    use super::*;

    #[tokio::test]
    async fn resolves_uploaded_attachment_by_uid() {
        let base = std::env::temp_dir().join(format!("luna_vt_{}", std::process::id()));
        let conv = uuid::Uuid::new_v4();
        let dir = base.join(conv.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let uid = "11111111-2222-3333-4444-555555555555";
        std::fs::write(dir.join(format!("{uid}.png")), b"x").unwrap();

        assert!(resolve_uploaded_attachment(&base, Some(conv), uid).await.is_some());
        assert!(resolve_uploaded_attachment(&base, Some(conv), "nope").await.is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn workspace_path_must_stay_in_root() {
        let root = std::env::temp_dir().join(format!("luna_wp_{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.png"), b"x").unwrap();

        assert!(resolve_workspace_path(&root, "a.png").is_some());
        assert!(resolve_workspace_path(&root, "../etc/passwd").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn publish_source_confined_to_files_root() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();

        let allowed_root = std::env::temp_dir().join(format!("luna_pub_ok_{pid}_{n}"));
        let outside_root = std::env::temp_dir().join(format!("luna_pub_out_{pid}_{n}"));
        std::fs::create_dir_all(&allowed_root).unwrap();
        std::fs::create_dir_all(&outside_root).unwrap();
        std::fs::write(allowed_root.join("in.png"), b"x").unwrap();
        std::fs::write(outside_root.join("out.png"), b"x").unwrap();

        let mut cfg = crate::config::AppConfig::default();
        cfg.files.root = Some(allowed_root.to_string_lossy().to_string());

        let inside = std::fs::canonicalize(allowed_root.join("in.png")).unwrap();
        let outside = std::fs::canonicalize(outside_root.join("out.png")).unwrap();

        assert!(publish_source_in_allowed_root(&cfg, &inside));
        assert!(!publish_source_in_allowed_root(&cfg, &outside));

        let _ = std::fs::remove_dir_all(&allowed_root);
        let _ = std::fs::remove_dir_all(&outside_root);
    }

    #[test]
    fn spawn_worker_args_enforce_profile_and_depth_limits() {
        use crate::agentic::protocol::RunContext;
        use crate::config::AttachmentRagConfig;
        use crate::llm::ToolCall;

        let mut cfg = crate::config::AppConfig::default();
        cfg.profiles
            .insert("coding".to_string(), crate::config::LlmProfile::default());

        let run_ctx = |profile: &str, depth: u32| RunContext {
            conversation_id: None,
            profile_name: profile.to_string(),
            allowed_tool_names: std::collections::HashSet::new(),
            embedding_provider: None,
            attachment_rag: AttachmentRagConfig::default(),
            depth,
            client_tools: None,
        };
        let call = |params: serde_json::Value| ToolCall {
            id: "t".to_string(),
            name: "spawn_worker".to_string(),
            parameters: params,
        };
        let parent = run_ctx("openai", 0);

        // Default: no override -> parent profile, depth incremented.
        let (task, profile, depth) = parse_spawn_worker_args(
            &call(serde_json::json!({"task": "x"})),
            Some(&parent),
            Some(&cfg),
        )
        .unwrap();
        assert_eq!((task.as_str(), profile.as_str(), depth), ("x", "openai", 1));

        // Default (worker_profiles unset): override to another profile rejected.
        let err = parse_spawn_worker_args(
            &call(serde_json::json!({"task": "x", "profile": "coding"})),
            Some(&parent),
            Some(&cfg),
        )
        .unwrap_err();
        assert!(err.is_error && err.content.contains("not permitted"), "{err:?}");

        // Override to the SAME profile is allowed (effective no-op).
        let (_, profile, _) = parse_spawn_worker_args(
            &call(serde_json::json!({"task": "x", "profile": "openai"})),
            Some(&parent),
            Some(&cfg),
        )
        .unwrap();
        assert_eq!(profile, "openai");

        // Unknown profile rejected regardless of allowlist.
        let err = parse_spawn_worker_args(
            &call(serde_json::json!({"task": "x", "profile": "nope"})),
            Some(&parent),
            Some(&cfg),
        )
        .unwrap_err();
        assert!(err.content.contains("not configured"), "{err:?}");

        // Explicit allowlist: listed profiles allowed, others (even the parent's) not.
        cfg.agentic.worker_profiles = Some(vec!["coding".to_string()]);
        let (_, profile, _) = parse_spawn_worker_args(
            &call(serde_json::json!({"task": "x", "profile": "coding"})),
            Some(&parent),
            Some(&cfg),
        )
        .unwrap();
        assert_eq!(profile, "coding");
        assert!(parse_spawn_worker_args(
            &call(serde_json::json!({"task": "x", "profile": "openai"})),
            Some(&parent),
            Some(&cfg),
        )
        .is_err());

        // Depth cap: parent already at depth 1 with max_worker_depth 1 -> rejected.
        let nested = run_ctx("openai", 1);
        let err = parse_spawn_worker_args(
            &call(serde_json::json!({"task": "x"})),
            Some(&nested),
            Some(&cfg),
        )
        .unwrap_err();
        assert!(err.content.contains("nesting depth"), "{err:?}");

        // max_worker_depth = 0 disables workers entirely.
        cfg.agentic.max_worker_depth = 0;
        assert!(parse_spawn_worker_args(
            &call(serde_json::json!({"task": "x"})),
            Some(&parent),
            Some(&cfg),
        )
        .is_err());
    }
}

#[cfg(test)]
mod attachment_part_tests {
    use super::attachment_part;

    #[test]
    fn parts_cover_the_file() {
        let text = format!("{}Needle Żółw{}", "a".repeat(30_000), "b".repeat(10));
        let first = attachment_part(&text, 0, None).unwrap();
        assert!(first.starts_with("[Characters 0-20000 of 30021; continue with offset 20000]"), "{}", &first[..80]);
        assert!(attachment_part(&text, 20_000, None).unwrap().contains("end of file"));
        let found = attachment_part(&text, 0, Some("needle żółw")).unwrap();
        assert!(found.starts_with("[Characters 29500-30021"), "{}", &found[..60]);
        assert!(attachment_part(&text, 0, Some("missing")).is_err());
        assert!(attachment_part(&text, 30_021, None).is_err());
    }
}
