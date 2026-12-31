pub mod conversation_subscriptions;
pub mod context_pipeline;
pub mod dto;
mod handlers;
mod http;
mod mcp_api;
mod mcp_manage;
mod mcp_url_guard;
mod scheduled_api;
mod upload_policy;
mod websocket;

use crate::server::handlers::{run_scheduled_task, ServerContext};
use crate::services::{RunOutcome, ScheduleService};
use crate::storage::ScheduledJob;
use crate::{
    config::AppConfig,
    prompts::PromptManager,
    storage::{sqlite_storage_simple::SqliteSettings, Storage},
};
use agentic_loop::mcp_servers_registry::MCPServerRegistry;
use anyhow::{Context, Result};
use chrono::Utc;
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub struct ServerOptions {
    pub config_path: Option<PathBuf>,
}

pub fn run(options: ServerOptions) -> Result<()> {
    let runtime = tokio::runtime::Runtime::new().context("failed to create Tokio runtime")?;
    runtime.block_on(async move { launch(options).await })
}

async fn launch(options: ServerOptions) -> Result<()> {
    let config = Arc::new(load_config_or_default(options.config_path.as_ref()));
    config
        .server
        .validate_security()
        .map_err(|msg| anyhow::anyhow!(msg))?;
    warn_if_default_profile_unresolved(&config);
    // Only pairing needs it, so a mistake there doesn't stop the server.
    if let Err(e) = config.server.public_host() {
        tracing::warn!("{e} Pairing a phone will not work until this is fixed.");
    }

    let prompt_manager = load_prompt_manager(&config);
    let (sqlite_settings, embedding_provider) = build_sqlite_and_embedding_settings(&config);
    let storage = init_storage(sqlite_settings).await?;
    let llm_observer = init_llm_audit_writer(storage.clone());
    let mcp_registry = Arc::new(RwLock::new(MCPServerRegistry::new()));
    let mcp_config_store = Arc::new(load_mcp_config_store(&config));
    initialize_mcp_registry(&mcp_registry, &mcp_config_store.snapshot(), &config).await;

    // Token used to stop background work that spawns child processes (the MCP
    // retry loop) as soon as shutdown begins, so we never launch a fresh child
    // mid-teardown that would then be orphaned when the runtime drops.
    let mcp_shutdown = CancellationToken::new();

    let ctx = build_server_context(
        config,
        prompt_manager,
        storage,
        mcp_registry,
        mcp_config_store,
        embedding_provider,
        llm_observer,
    )?;

    spawn_background_workers(ctx.clone());

    // If some MCP servers failed at startup the server still runs (see
    // initialize_mcp_registry). The background retry loop retries failed
    // servers every MCP_RETRY_INTERVAL_SECS; it always runs, because a server
    // can also fail later (a failed restart after a tool-call timeout).
    let mcp_failed_count = { ctx.mcp_registry.read().await.failed_servers.len() };
    if mcp_failed_count > 0 {
        tracing::info!(
            count = mcp_failed_count,
            interval_secs = MCP_RETRY_INTERVAL_SECS,
            "Some MCP servers failed at startup; background retry loop will retry them"
        );
    }
    // Reads the live config each tick, so servers added at runtime are retried.
    spawn_mcp_retry_loop(
        ctx.mcp_registry.clone(),
        ctx.mcp_config_store.clone(),
        mcp_shutdown.clone(),
    );
    // Drop expired OAuth sign-ins (servers go back to needs_auth; pushed).
    mcp_api::spawn_oauth_prune_loop(ctx.clone(), mcp_shutdown.clone());

    let bind_addr = format!("{}:{}", ctx.config.server.host, ctx.config.server.port);
    if ctx.config.server.host.trim() == "0.0.0.0" || ctx.config.server.host.trim() == "::" {
        tracing::warn!(
            host = %ctx.config.server.host,
            "Server is binding on all interfaces; ensure api_key is strong and network exposure is intentional"
        );
    }
    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .context("failed to bind server")?;
    tracing::info!(address = %bind_addr, "Luna server listening (HTTP + WebSocket on /ws)");

    let app = http::create_http_router(ctx.clone());
    // Serve with connect info so the auth middleware can rate-limit failures
    // per client IP (brute-force slowdown on exposed interfaces).
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        // Shutdown requested: stop the MCP retry loop before draining so it
        // cannot spawn a fresh child process mid-teardown.
        mcp_shutdown.cancel();
    })
    .await
    .context("server error")?;

    // Sockets have drained; abort any in-flight agent runs so nothing keeps
    // writing to storage after shutdown (they would otherwise be killed
    // mid-write when the runtime drops, leaving incomplete tool tails).
    {
        let mut runs = ctx.active_agent_runs.write().await;
        for (conv_id, abort) in runs.drain() {
            tracing::info!(conversation_id = %conv_id, "Aborting active agent run for shutdown");
            abort.abort();
        }
    }
    // Shut MCP servers down explicitly while the runtime is still alive, so
    // rmcp's graceful stdio sequence (close stdin, 3s, SIGTERM, 3s, kill the
    // process group) can complete. Bounded overall; anything left is
    // SIGKILLed (whole process group) when the connections are dropped.
    {
        let registry = ctx.mcp_registry.clone();
        let grace = agentic_loop::mcp_connection::GRACEFUL_SHUTDOWN_TIMEOUT;
        let bound = grace + std::time::Duration::from_secs(2);
        // Detach the connections under a brief write lock, then shut them down
        // without holding the registry (in-flight calls keep their own handle
        // alive; the last drop SIGKILLs the process group).
        let conns = registry.write().await.take_connections();
        if tokio::time::timeout(bound, MCPServerRegistry::shutdown_connections(conns, grace))
            .await
            .is_err()
        {
            tracing::warn!(timeout_secs = bound.as_secs(), "MCP server shutdown timed out");
        }
    }
    tracing::info!("Luna server stopped");
    Ok(())
}

/// Resolves when the process is asked to stop: Ctrl-C (SIGINT) or SIGTERM
/// (systemd / containers). On non-Unix platforms only Ctrl-C is available.
async fn shutdown_signal() {
    let ctrl_c = async {
        match tokio::signal::ctrl_c().await {
            Ok(()) => {}
            Err(e) => {
                tracing::warn!(error = %e, "Failed to install Ctrl-C handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                let _ = sig.recv().await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "Failed to install SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("Shutdown signal received; draining in-flight requests...");
}

fn load_config_or_default(path: Option<&PathBuf>) -> AppConfig {
    load_config(path).unwrap_or_else(|err| {
        tracing::warn!("Failed to load config: {}. Falling back to defaults.", err);
        AppConfig::default()
    })
}

fn warn_if_default_profile_unresolved(config: &AppConfig) {
    if config.resolve_default_profile().is_none() {
        tracing::warn!(
            default = %config.default,
            "Default profile does not resolve (missing profile or model_preset). WebSocket connections will fail until config is fixed. See docs/sample_config.toml."
        );
    }
}

fn load_prompt_manager(config: &AppConfig) -> PromptManager {
    PromptManager::load_from_config(&config.prompts).unwrap_or_else(|err| {
        tracing::warn!("Failed to load prompts: {}", err);
        PromptManager::load_from_config(&crate::prompts::PromptConfig::default())
            .unwrap_or_else(|e| {
                tracing::error!(error = %e, "Failed to load default prompt config, using empty PromptManager");
                PromptManager {
                    system_prompt: None,
                }
            })
    })
}

fn build_sqlite_and_embedding_settings(
    config: &AppConfig,
) -> (SqliteSettings, Option<Arc<dyn crate::embeddings::EmbeddingProvider>>) {
    let mut sqlite_settings = SqliteSettings::from(&config.server);
    let embedding_provider = if config.embedding.is_active() {
        sqlite_settings.embedding_dimension = Some(config.embedding.dimensions);
        tracing::info!(
            dimensions = config.embedding.dimensions,
            "Embedding enabled for memory vector search"
        );
        match crate::embeddings::OpenAiEmbeddingProvider::from_config(&config.embedding) {
            Ok(p) => Some(p),
            Err(e) => {
                tracing::warn!(error = %e, "Failed to create embedding provider; memory recall disabled");
                sqlite_settings.embedding_dimension = None;
                None
            }
        }
    } else {
        None
    };
    (sqlite_settings, embedding_provider)
}

async fn init_storage(sqlite_settings: SqliteSettings) -> Result<Arc<Storage>> {
    // Fail fast. Silently falling back to a predictable temp-dir DB lets another
    // local user pre-create or symlink that path (data leak / corruption) and
    // masks real failures (e.g. disk full, bad permissions) as "lost history".
    // Surface the error and refuse to start instead.
    let storage = Storage::new_default_with_settings(sqlite_settings).map_err(|err| {
        anyhow::anyhow!(
            "Failed to open the SQLite database: {err}. Check the data directory \
             permissions and available disk space. Refusing to fall back to a \
             temp-dir database."
        )
    })?;

    Ok(Arc::new(storage))
}

fn init_llm_audit_writer(
    storage: Arc<Storage>,
) -> Arc<dyn crate::llm::LlmObserver> {
    let (tx, mut rx) =
        tokio::sync::mpsc::channel::<crate::llm::LlmCallRecord>(LLM_AUDIT_CHANNEL_CAP);
    let observer: Arc<dyn crate::llm::LlmObserver> =
        Arc::new(LlmCallAuditObserver { tx });

    tokio::spawn(async move {
        while let Some(record) = rx.recv().await {
            let storage_guard = storage.clone();
            if let Err(e) = storage_guard.insert_llm_call(&record) {
                tracing::warn!(
                    error = %e,
                    call_id = %record.call_id,
                    "Failed to persist llm_call audit row"
                );
            }
        }
        tracing::debug!("LLM audit writer channel closed; exiting");
    });

    observer
}

fn build_server_context(
    config: Arc<AppConfig>,
    prompt_manager: PromptManager,
    storage: Arc<Storage>,
    mcp_registry: Arc<RwLock<MCPServerRegistry>>,
    mcp_config_store: Arc<crate::config::mcp_store::McpConfigStore>,
    embedding_provider: Option<Arc<dyn crate::embeddings::EmbeddingProvider>>,
    llm_observer: Arc<dyn crate::llm::LlmObserver>,
) -> Result<Arc<ServerContext>> {
    crate::llm::set_llm_observer(llm_observer.clone());

    let oauth_cfg = &config.mcp_oauth;
    let mcp_oauth = Arc::new(agentic_loop::mcp_oauth::McpOAuthService::new(
        mcp_registry.clone(),
        // Share the registry's store (set in initialize_mcp_registry): one
        // instance means one mutex serializing writes to the file.
        mcp_registry
            .try_read()
            .ok()
            .and_then(|r| r.token_store())
            .unwrap_or_else(|| {
                agentic_loop::mcp_oauth::store::FileTokenStore::new(crate::config::MCPConfig::mcp_tokens_path())
            }),
        agentic_loop::mcp_oauth::OAuthServiceConfig {
            loopback_port: oauth_cfg.loopback_port,
            flow_ttl: std::time::Duration::from_secs(oauth_cfg.flow_ttl_secs.max(60)),
            client_name: "Luna".into(),
            app_redirect_uri: agentic_loop::mcp_oauth::APP_REDIRECT_URI.into(),
            public_base_url: Some(oauth_cfg.public_base_url.trim().to_string()).filter(|u| !u.is_empty()),
        },
    ));

    Ok(Arc::new(ServerContext {
        config: config.clone(),
        server_cfg: Arc::new(config.server.clone()),
        static_token: Uuid::new_v4().to_string(),
        auth_throttle: Arc::new(http::AuthThrottle::new(
            config.server.auth_rate_limit_max,
            config.server.auth_rate_limit_window_secs,
        )),
        prompt_manager,
        storage: storage.clone(),
        mcp_registry,
        mcp_oauth,
        mcp_config_store,
        subscriptions: Arc::new(conversation_subscriptions::ConversationSubscriptions::new()),
        schedule_service: Arc::new(ScheduleService::new(storage, &config.embedded_tools.time.local_timezone)),
        embedding_provider,
        active_agent_runs: Arc::new(RwLock::new(HashMap::new())),
        client_tools: Default::default(),
    }))
}

fn spawn_background_workers(ctx: Arc<ServerContext>) {
    if ctx.config.title_summary.title_generation_profile.is_some() {
        spawn_title_generation_thread(ctx.config.clone(), ctx.storage.clone());
    }
    spawn_scheduler_loop(ctx.clone());
    {
        let ctx = ctx.clone();
        tokio::task::spawn_blocking(move || {
            use crate::services::attachment_repair::repair_old_attachments;
            match repair_old_attachments(&ctx.storage, ctx.config.attachment_rag.inline_max_chars) {
                Ok(0) => {}
                Ok(n) => tracing::info!(messages = n, "Repaired attachments of older messages"),
                Err(e) => tracing::warn!(error = %e, "Failed to repair attachments of older messages"),
            }
        });
    }
    if ctx.config.deep_sleep.enabled {
        if ctx.config.deep_sleep.profile.is_some() {
            tracing::info!(
                profile = %ctx.config.deep_sleep.profile.as_deref().unwrap_or(""),
                interval_hours = ctx.config.deep_sleep.interval_hours,
                max_conversations = ctx.config.deep_sleep.max_conversations_per_run,
                "Deep Sleep: enabled, first check in {}s",
                DEEP_SLEEP_POLL_SECS
            );
            spawn_deep_sleep_loop(ctx);
        } else {
            tracing::warn!("Deep sleep is enabled but no profile configured -- skipping");
        }
    } else {
        tracing::info!("Deep Sleep: disabled (set [deep_sleep] enabled=true in config)");
    }
}

fn load_config(path: Option<&PathBuf>) -> Result<AppConfig, config::ConfigError> {
    if let Some(custom) = path {
        AppConfig::load_from_path(Some(custom))
    } else {
        AppConfig::load()
    }
}

/// `mcp_config.json` as a store. If it can't be loaded, the `[mcp]` table of
/// config.toml is served instead and editing from the apps is disabled (the
/// broken file is never overwritten).
fn load_mcp_config_store(config: &AppConfig) -> crate::config::mcp_store::McpConfigStore {
    use crate::config::mcp_store::McpConfigStore;
    let path = crate::config::MCPConfig::mcp_config_path();
    McpConfigStore::load(&path).unwrap_or_else(|err| {
        tracing::warn!("Failed to load external MCP config: {}", err);
        McpConfigStore::read_only(path, config.mcp.clone(), format!("mcp_config.json failed to load at startup ({err})"))
    })
}

/// Convert main app MCPConfig to agentic-loop MCPConfig
fn convert_mcp_config(config: &crate::config::MCPConfig) -> agentic_loop::mcp_config::MCPConfig {
    // Since both configs have identical structure, convert via JSON
    let json = serde_json::to_value(config).unwrap_or_default();
    serde_json::from_value(json).unwrap_or_else(|_| agentic_loop::mcp_config::MCPConfig::new())
}

/// Convert one server entry to the agentic-loop type (identical structure).
pub(crate) fn convert_mcp_server_config(
    config: &crate::config::MCPServerConfig,
) -> Option<agentic_loop::mcp_config::model::MCPServerConfig> {
    serde_json::to_value(config).ok().and_then(|v| serde_json::from_value(v).ok())
}

/// Point out MCP servers whose tools are now embedded: they still start, but
/// the embedded tools of the same name are used instead.
fn warn_replaced_mcp_servers(config: &crate::config::MCPConfig, app_config: &AppConfig) {
    let scopes: std::collections::HashSet<_> = crate::tools::enabled_tool_names(&app_config.embedded_tools)
        .into_iter()
        .filter_map(|tool| tool.scope)
        .collect();
    for scope in scopes {
        if config.servers.get(scope).is_some_and(|server| !server.disabled) {
            tracing::warn!(
                server = scope,
                "MCP server is replaced by embedded tools; remove it from mcp_config.json (keep its name in enabled_mcp)"
            );
        }
    }
}

/// Initialize MCP registry from config and log the connected servers (with
/// how many tools the default profile's tools policy enables).
async fn initialize_mcp_registry(
    registry: &Arc<RwLock<MCPServerRegistry>>,
    config: &crate::config::MCPConfig,
    app_config: &AppConfig,
) {
    warn_replaced_mcp_servers(config, app_config);
    // Convert to agentic-loop config type and connect servers
    let agentic_config = convert_mcp_config(config);
    {
        let mut guard = registry.write().await;
        // OAuth tokens for remote servers (next to mcp_config.json, 0600).
        guard.set_token_store(agentic_loop::mcp_oauth::store::FileTokenStore::new(
            crate::config::MCPConfig::mcp_tokens_path(),
        ));
        if let Err(err) = guard.initialize_from_config(&agentic_config).await {
            tracing::warn!("MCP registry init failed: {}", err);
        }
    }

    // Default profile's allow-set, for the log below only. Agent runs compute
    // their own allow-set from the registry at spawn time (so servers that
    // connect later are included); nothing is mutated on the registry.
    let default_allowed = match app_config.resolve_default_profile() {
        Some(resolved) => {
            match crate::tools_policy::compute_allowed_tool_names(registry, app_config, resolved.profile()).await {
                Ok(set) => set,
                Err(e) => {
                    tracing::warn!("Tools policy compute failed: {}; no tools allowed", e);
                    std::collections::HashSet::new()
                }
            }
        }
        None => std::collections::HashSet::new(),
    };

    // Log all connected servers and their tools
    {
        let guard = registry.read().await;
        let connected_count = guard.servers.len();
        let failed_count = guard.failed_servers.len();
        if connected_count > 0 {
            tracing::info!(count = connected_count, "Connected MCP servers:");
            for (server_name, tools) in guard.tools_by_server() {
                let tool_names: Vec<String> = tools.iter().map(|tool| tool.name.to_string()).collect();
                let enabled_count = tool_names
                    .iter()
                    .filter(|name| default_allowed.contains(name.as_str()))
                    .count();
                tracing::info!(
                    server = %server_name,
                    tool_count = tool_names.len(),
                    enabled_count = enabled_count,
                    tools = %tool_names.join(", ")
                );
            }
        } else {
            tracing::warn!("No MCP servers connected");
        }
        if failed_count > 0 {
            tracing::error!(count = failed_count, "Failed to connect to MCP servers:");
            for (server_name, error_msg) in guard.failed_servers.iter() {
                tracing::error!(
                    server = %server_name,
                    error = %error_msg,
                    "Failed to connect to MCP server"
                );
            }
        }
        tracing::info!(
            connected = connected_count,
            failed = failed_count,
            total = connected_count + failed_count,
            "MCP server initialization complete"
        );
    }
}

const SCHEDULER_INTERVAL_SECS: u64 = 45;
const SCHEDULER_BATCH_LIMIT: u32 = 10;
/// Maximum number of scheduled agent runs executing concurrently. Each can
/// take up to stream_timeout_secs; the cap prevents a burst of due jobs from
/// stacking unbounded LLM calls.
const SCHEDULER_MAX_CONCURRENT_JOBS: usize = 2;

fn spawn_scheduler_loop(ctx: Arc<ServerContext>) {
    tokio::spawn(async move {
        match ctx.schedule_service.migrate_legacy() {
            Ok(0) => {}
            Ok(n) => tracing::info!(count = n, "Scheduler: converted schedules to local time"),
            Err(e) => tracing::warn!(error = %e, "Scheduler: failed to convert old schedules"),
        }
        // Recover jobs left in 'running' by a previous crash/restart before
        // scheduling anything new, so they don't stay stuck forever.
        match ctx.storage.recover_stuck_running_jobs(Utc::now().timestamp()) {
            Ok(0) => {}
            Ok(n) => tracing::warn!(
                count = n,
                "Scheduler: recovered jobs stuck in 'running' after restart"
            ),
            Err(e) => tracing::warn!(error = %e, "Scheduler: failed to recover stuck jobs"),
        }

        let permits = Arc::new(tokio::sync::Semaphore::new(SCHEDULER_MAX_CONCURRENT_JOBS));
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(SCHEDULER_INTERVAL_SECS));
        interval.tick().await;
        loop {
            // "Run now" and edits wake the loop early.
            tokio::select! {
                _ = interval.tick() => {}
                () = ctx.schedule_service.woken() => {}
            }
            let now = Utc::now().timestamp();
            let jobs = match ctx.storage.get_due_scheduled_jobs(now, SCHEDULER_BATCH_LIMIT) {
                Ok(j) => j,
                Err(e) => {
                    tracing::warn!("Scheduler: failed to get due jobs: {}", e);
                    continue;
                }
            };
            for job in jobs {
                match ctx.storage.set_scheduled_job_running(&job.id, now) {
                    // Detached: a slow run must not delay the next tick. The
                    // semaphore bounds how many execute at once.
                    Ok(true) => {
                        tokio::spawn(run_and_record(ctx.clone(), job, permits.clone()));
                    }
                    Ok(false) => {}
                    Err(e) => {
                        tracing::warn!(job_id = %job.id, "Scheduler: failed to mark running: {}", e);
                    }
                }
            }
        }
    });
}

/// Run one job and record its outcome, whatever happens inside.
async fn run_and_record(ctx: Arc<ServerContext>, job: ScheduledJob, permits: Arc<tokio::sync::Semaphore>) {
    use futures::FutureExt;
    let _permit = permits.acquire_owned().await;
    let job_id = job.id.clone();
    // Catch panics so the row can't stay stuck in 'running'.
    let outcome = match std::panic::AssertUnwindSafe(run_scheduled_task(ctx.clone(), job)).catch_unwind().await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(e)) => RunOutcome::Failed(format!("{e:#}")),
        Err(_) => RunOutcome::Failed("Luna crashed while running this task".to_string()),
    };
    if !matches!(outcome, RunOutcome::Ok) {
        tracing::warn!(%job_id, ?outcome, "Scheduler: job did not complete");
    }
    if let Err(e) = ctx.schedule_service.finish(&job_id, outcome) {
        tracing::error!(%job_id, error = %e, "Scheduler: failed to record the outcome");
    }
}

/// How often the background loop retries failed MCP servers (failed at
/// startup, or after a failed restart). The loop runs until shutdown.
const MCP_RETRY_INTERVAL_SECS: u64 = 600; // 10 minutes

/// Background task that periodically reconnects failed MCP servers: those that
/// failed during startup and those moved to `failed_servers` later by a failed
/// restart (`MCPServerRegistry::restart_shared`). Always running (until
/// shutdown) so later failures are picked up too; with nothing to retry a tick
/// is one short registry read lock every `MCP_RETRY_INTERVAL_SECS`.
///
/// The (potentially slow) connect/handshake runs *outside* the registry lock via
/// `MCPServerRegistry::probe_servers`, so a hanging server cannot block tool
/// calls or the status endpoint; only the result commit takes a short write lock.
fn spawn_mcp_retry_loop(
    registry: Arc<RwLock<MCPServerRegistry>>,
    mcp_config_store: Arc<crate::config::mcp_store::McpConfigStore>,
    shutdown: CancellationToken,
) {
    tokio::spawn(async move {
        let mut interval =
            tokio::time::interval(std::time::Duration::from_secs(MCP_RETRY_INTERVAL_SECS));
        interval.tick().await; // consume the immediate first tick

        loop {
            tokio::select! {
                _ = shutdown.cancelled() => {
                    tracing::debug!("MCP retry loop: shutdown requested; stopping retries");
                    return;
                }
                _ = interval.tick() => {}
            }

            // The live config (servers added / edited from the apps included).
            let mcp_config = convert_mcp_config(&mcp_config_store.snapshot());
            // Collect the failed-but-retryable servers under a short read lock.
            let entries = {
                let guard = registry.read().await;
                guard.retryable_failed(&mcp_config)
            };
            if entries.is_empty() {
                // Keep running: a server can fail later (failed restart after
                // a tool-call timeout moves it to `failed_servers`).
                tracing::debug!("MCP retry loop: no retryable failed MCP servers; idle");
                continue;
            }

            let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
            tracing::info!(
                count = entries.len(),
                servers = %names.join(", "),
                "MCP retry loop: retrying failed MCP servers"
            );

            // Probe outside the lock; isolate panics so one bad child spawn
            // cannot kill the loop.
            let token_store = registry.read().await.token_store();
            use futures::FutureExt;
            let probes = match std::panic::AssertUnwindSafe(MCPServerRegistry::probe_servers_with_store(
                entries,
                token_store,
            ))
            .catch_unwind()
            .await
            {
                Ok(p) => p,
                Err(_) => {
                    tracing::error!("MCP retry loop: probe panicked; will retry next interval");
                    continue;
                }
            };

            // Commit results under a short write lock (map updates only).
            let recovered = {
                let mut guard = registry.write().await;
                guard.commit_probe_results(probes)
            };
            for name in &recovered {
                tracing::info!(server = %name, "MCP retry loop: recovered MCP server");
            }

            let remaining = {
                let guard = registry.read().await;
                guard.retryable_failed(&mcp_config).len()
            };
            if remaining == 0 {
                tracing::info!("MCP retry loop: all failed MCP servers recovered");
            }
        }
    });
}

/// Deep sleep background loop: checks every 5 minutes if a cycle is due.
const DEEP_SLEEP_POLL_SECS: u64 = 300; // 5 minutes

fn spawn_deep_sleep_loop(ctx: Arc<ServerContext>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(DEEP_SLEEP_POLL_SECS));
        interval.tick().await; // skip immediate first tick
        loop {
            interval.tick().await;

            let deep_sleep_cfg = &ctx.config.deep_sleep;

            // Check if due
            let is_due = {
                let guard = ctx.storage.clone();
                crate::services::deep_sleep_service::is_due(&guard, deep_sleep_cfg.interval_hours)
            };

            if !is_due {
                continue;
            }

            tracing::info!("Deep Sleep: cycle is due, starting...");

            // Build LLM client from the configured profile
            let profile_name = match &deep_sleep_cfg.profile {
                Some(name) => name.clone(),
                None => {
                    tracing::warn!("Deep Sleep: no profile configured, skipping");
                    continue;
                }
            };

            let resolved = match ctx.config.resolve_profile(&profile_name) {
                Some(r) => r,
                None => {
                    tracing::warn!(
                        profile = %profile_name,
                        "Deep Sleep: profile or preset not found, skipping"
                    );
                    continue;
                }
            };

            let profile_max_tokens = resolved.preset().max_tokens;
            let llm_client = crate::llm::build_llm_client(resolved.preset());

            if let Err(e) = crate::services::deep_sleep_service::run_deep_sleep_cycle(
                ctx.storage.clone(),
                deep_sleep_cfg,
                llm_client,
                ctx.embedding_provider.clone(),
                profile_max_tokens,
            )
            .await
            {
                tracing::error!(error = %e, "Deep Sleep: cycle failed");
            }
        }
    });
}

/// Background writer for the LLM call audit log.
///
/// `LlmCallSpan` finishes are synchronous (they fire from `Drop` too),
/// so we cannot acquire a `tokio::Mutex` lock from inside `record()`.
/// Instead, every record is pushed to a bounded channel and a single
/// background task drains it into SQLite. The channel is bounded so a stalled
/// writer cannot grow memory without limit; under sustained backpressure the
/// newest audit records are dropped with a warning (audit data is best-effort —
/// the LLM hot path must never depend on it).
struct LlmCallAuditObserver {
    tx: tokio::sync::mpsc::Sender<crate::llm::LlmCallRecord>,
}

/// Capacity of the bounded LLM-audit channel.
const LLM_AUDIT_CHANNEL_CAP: usize = 8192;

impl crate::llm::LlmObserver for LlmCallAuditObserver {
    fn record(&self, record: crate::llm::LlmCallRecord) {
        use tokio::sync::mpsc::error::TrySendError;
        match self.tx.try_send(record) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                tracing::warn!("LLM audit queue full; dropping audit record (best-effort log)");
            }
            Err(TrySendError::Closed(_)) => {
                tracing::warn!("LLM audit log receiver dropped; record lost");
            }
        }
    }
}

fn spawn_title_generation_thread(
    config: Arc<AppConfig>,
    storage: Arc<Storage>,
) {
    tokio::spawn(async move {
        let title_config = &config.title_summary;
        let sleep_duration = std::time::Duration::from_secs(title_config.summary_loop_sleep_seconds);

        loop {
            tokio::time::sleep(sleep_duration).await;

            // Get conversations without titles
            let conversation_ids = {
                let storage_guard = storage.clone();
                match storage_guard.get_conversations_without_title() {
                    Ok(ids) => ids,
                    Err(e) => {
                        tracing::warn!("Failed to get conversations without titles: {}", e);
                        continue;
                    }
                }
            };

            if conversation_ids.is_empty() {
                continue;
            }

            // Get the profile to use for title generation
            // This should always be Some since we only start the thread if profile is configured
            let profile_name = match &title_config.title_generation_profile {
                Some(name) => name,
                None => {
                    tracing::warn!("Title generation profile not configured, stopping thread");
                    break;
                }
            };

            let resolved = match config.resolve_profile(profile_name) {
                Some(r) => r.clone(),
                None => {
                    tracing::warn!(
                        profile_name = %profile_name,
                        "Title generation profile or preset not found, stopping thread"
                    );
                    break;
                }
            };

                // Generate title for each conversation
            for conversation_id in conversation_ids {
                let conversation_id_str = conversation_id.to_string();
                let preset = resolved.preset().clone();
                let summary_chars = title_config.summary_chars;
                let system_prompt = title_config.title_generation_system_prompt.clone();
                
                // Generate title using Storage wrapper method
                // Load messages first, then release lock before async LLM call
                let title_result = {
                    let messages = {
                        let storage_guard = storage.clone();
                        storage_guard.load_conversation_messages(&conversation_id_str)
                    };
                    
                    let messages = match messages {
                        Ok(msgs) => msgs,
                        Err(e) => {
                            tracing::warn!("Failed to load messages for conversation {}: {}", conversation_id, e);
                            continue;
                        }
                    };
                    
                    // Skip if there are no messages
                    if messages.is_empty() {
                        tracing::debug!("Skipping title generation for conversation {}: no messages", conversation_id);
                        continue;
                    }
                    
                    // Check if last message is older than 1 minute
                    if let Some(last_message) = messages.last() {
                        let last_message_time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(last_message.created_at as u64);
                        let now = std::time::SystemTime::now();
                        
                        if let Ok(duration_since_last_message) = now.duration_since(last_message_time) {
                            let one_minute = std::time::Duration::from_secs(60);
                            if duration_since_last_message < one_minute {
                                tracing::debug!(
                                    "Skipping title generation for conversation {}: last message is only {} seconds old",
                                    conversation_id,
                                    duration_since_last_message.as_secs()
                                );
                                continue;
                            }
                        }
                    }
                    
                    // Now call async function without holding the lock
                    use crate::storage::title_generation::generate_title_from_messages;
                    generate_title_from_messages(
                        messages,
                        &preset,
                        summary_chars,
                        &system_prompt,
                    ).await
                };

                match title_result {
                    Ok(title) => {
                        let storage_guard = storage.clone();
                        if let Err(e) = storage_guard.update_conversation_title_and_flag(&conversation_id, &title) {
                            tracing::warn!("Failed to update title for conversation {}: {}", conversation_id, e);
                        } else {
                            tracing::info!("Generated title for conversation {}: {}", conversation_id, title);
                        }
                    }
                    Err(e) => {
                        tracing::warn!("Failed to generate title for conversation {}: {}", conversation_id, e);
                    }
                }
            }
        }
    });
}


#[cfg(test)]
mod convert_mcp_config_tests {
    use super::convert_mcp_config;

    /// Tester-added (round C): the always-running MCP retry loop stops
    /// promptly when the shutdown token is cancelled (it releases its
    /// registry handle), even with a failed server waiting to be retried.
    #[tokio::test]
    async fn mcp_retry_loop_stops_promptly_on_shutdown() {
        use agentic_loop::mcp_servers_registry::MCPServerRegistry;
        let registry = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
        registry.write().await.failed_servers.insert("x".into(), "boom".into());
        let cfg: crate::config::MCPConfig =
            serde_json::from_str(r#"{"mcpServers":{"x":{"command":"false"}}}"#).unwrap();
        let store = std::sync::Arc::new(crate::config::mcp_store::McpConfigStore::with_config(
            std::env::temp_dir().join("luna_retry_loop_test_unused.json"),
            cfg,
        ));
        let token = tokio_util::sync::CancellationToken::new();
        super::spawn_mcp_retry_loop(registry.clone(), store, token.clone());
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(std::sync::Arc::strong_count(&registry), 2, "loop should hold the registry");
        let t = std::time::Instant::now();
        token.cancel();
        while std::sync::Arc::strong_count(&registry) > 1 {
            assert!(t.elapsed() < std::time::Duration::from_secs(1), "retry loop did not stop");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        eprintln!("retry loop stopped {:?} after cancel", t.elapsed());
    }

    /// Tester-added (PR1): `convert_mcp_config` silently returns an empty config
    /// on mismatch, so assert the real function keeps every new field.
    #[test]
    fn convert_preserves_remote_fields_and_does_not_fall_back_to_empty() {
        let user: crate::config::MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{
                "fs":{"command":"npx","args":["-y","pkg"],"serialize_calls":true},
                "c7":{"type":"streamable_http","url":"https://mcp.context7.com/mcp",
                      "headers":{"CONTEXT7_API_KEY":"k"},"display_name":"Context7"},
                "o":{"url":"https://o.example/mcp","disabled":true,
                     "auth":{"client_id":"id","client_secret":"s","scope":"r",
                             "client_metadata_url":"https://m.example/c.json"}}
            }}"#,
        )
        .unwrap();
        let engine = convert_mcp_config(&user);
        assert_eq!(engine.servers.len(), 3, "fell back to empty config?");
        let c7 = &engine.servers["c7"];
        assert_eq!(c7.url.as_deref(), Some("https://mcp.context7.com/mcp"));
        assert_eq!(c7.transport.as_deref(), Some("streamable_http"));
        assert_eq!(c7.headers["CONTEXT7_API_KEY"], "k");
        assert_eq!(c7.display_name.as_deref(), Some("Context7"));
        let o = &engine.servers["o"];
        assert!(o.disabled);
        let a = o.auth.as_ref().unwrap();
        assert_eq!(
            (a.client_id.as_deref(), a.client_secret.as_deref(), a.scope.as_deref(), a.client_metadata_url.as_deref()),
            (Some("id"), Some("s"), Some("r"), Some("https://m.example/c.json"))
        );
        assert_eq!(engine.servers["fs"].command.as_deref(), Some("npx"));
        assert!(engine.servers["fs"].serialize_calls);
        assert!(!c7.serialize_calls && !o.serialize_calls);
        // Default `false` is omitted when serialized (same attrs on both sides).
        let back = serde_json::to_value(&user).unwrap();
        assert_eq!(back["mcpServers"]["fs"]["serialize_calls"], true);
        assert!(back["mcpServers"]["c7"].get("serialize_calls").is_none());
        let engine_back = serde_json::to_value(&engine).unwrap();
        assert_eq!(engine_back["mcpServers"]["fs"]["serialize_calls"], true);
        assert!(engine_back["mcpServers"]["c7"].get("serialize_calls").is_none());
    }
}
