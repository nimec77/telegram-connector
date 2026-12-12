//! Supported MCP composition and tool entry points.
//!
//! Direct Rust tool calls keep the wire-oriented request wrappers and string
//! errors. Transport progress/cancellation context exists only when run through
//! the protocol runtime. Prefer [`McpServer`] builders for embedding.

use crate::config::defaults::{
    default_media_batch_max_total_bytes, default_response_byte_budget,
    default_transcription_default_timeout, default_transcription_max_timeout,
};
use crate::config::{ObservabilityConfig, RateLimitConfig, ServerConfig};
use crate::mcp::observability::{ResponseBuffer, SessionMetrics};
use crate::mcp::tools::{
    GenerateLinkRequest, GetChannelInfoRequest, GetChannelStatsRequest, GetChannelsRequest,
    GetLastResponsesRequest, GetMessageByLinkRequest, GetMessageMediaRequest,
    GetMessagesBatchRequest, GetMessagesMediaBatchRequest, GetRecentMessagesRequest,
    OpenMessageRequest, ResolveChannelsRequest, SearchPublicChannelsRequest, SearchRequest,
    TranscribeVoiceMessageRequest,
};
use crate::rate_limiter::RateLimiterTrait;
use crate::telegram::TelegramClientTrait;
use rmcp::handler::server::common::RequestId;
use rmcp::handler::server::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CacheScope, CallToolResult, Implementation, InitializeResult, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ServerHandler, tool, tool_handler, tool_router};
use std::sync::Arc;
use std::time::{Duration, Instant};
use telegram_core::operations::{AccountLimits, AccountOperations};

mod impl_send;

/// One MCP service sharing a client, limiter and session diagnostics through `Arc`.
///
/// Construction/builders perform no RPCs or account charges. Builders consume
/// `self`; the artifact builder validates its settings and initializes private storage.
/// Other builders do not validate complete configuration: use the public configuration
/// validators before applying hand-built or directly deserialized settings.
/// Clones share client/limiter/metrics/replay/artifact handles. Replacing observability on
/// one clone creates a fresh replay buffer for that clone, retaining its metrics.
///
/// Tool calls validate locally before acquisition and RPC. Fan-out charges each
/// deduplicated channel attempted, including failures, without refunds. Media
/// batches instead refund unproduced images after a successful shared fetch;
/// a whole shared resolve/fetch failure retains at most one token of the charge. Message
/// pagination is per channel; response byte trimming can prove `has_more` and
/// produce a continuation cursor. Search deadline partials use explicit metadata,
/// not fabricated pagination. Batch tools preserve per-item failures.
///
/// Status/replay are local diagnostics. Other tools may make Telegram RPCs;
/// `open_message_in_telegram` additionally launches the OS URL handler. Most
/// methods return serialized JSON/string errors; media methods return content
/// blocks. String errors preserve established wire behavior rather than exposing
/// the complete typed error domain to MCP callers.
pub struct McpServer<T: TelegramClientTrait, R: RateLimiterTrait> {
    sending_config: Option<Arc<crate::sending::SendingRuntimeConfig>>,
    outgoing_store: Option<Arc<crate::sending::staging::StagingStore>>,
    telegram_client: Arc<T>,
    rate_limiter: Arc<R>,
    metrics: Arc<SessionMetrics>,
    response_buffer: Arc<ResponseBuffer>,
    slow_write_threshold: Duration,
    media_download_cost: u32,
    download_timeout_seconds: u64,
    transcription_cost: u32,
    transcription_default_timeout_secs: u32,
    transcription_max_timeout_secs: u32,
    response_byte_budget: usize,
    account_limits: AccountLimits,
    media_batch_max_total_bytes: usize,
    output_format: crate::config::OutputFormat,
    desktop_launcher: Arc<dyn desktop::DesktopLauncher>,
    media_artifacts: Option<Arc<crate::mcp::artifacts::ArtifactStore>>,
    media_artifacts_config: crate::config::MediaArtifactsConfig,
    tool_router: ToolRouter<Self>,
}

impl<T: TelegramClientTrait, R: RateLimiterTrait> Clone for McpServer<T, R> {
    fn clone(&self) -> Self {
        Self {
            sending_config: self.sending_config.as_ref().map(Arc::clone),
            outgoing_store: self.outgoing_store.as_ref().map(Arc::clone),
            telegram_client: Arc::clone(&self.telegram_client),
            rate_limiter: Arc::clone(&self.rate_limiter),
            metrics: Arc::clone(&self.metrics),
            response_buffer: Arc::clone(&self.response_buffer),
            slow_write_threshold: self.slow_write_threshold,
            media_download_cost: self.media_download_cost,
            download_timeout_seconds: self.download_timeout_seconds,
            transcription_cost: self.transcription_cost,
            transcription_default_timeout_secs: self.transcription_default_timeout_secs,
            transcription_max_timeout_secs: self.transcription_max_timeout_secs,
            response_byte_budget: self.response_byte_budget,
            account_limits: self.account_limits,
            media_batch_max_total_bytes: self.media_batch_max_total_bytes,
            output_format: self.output_format,
            desktop_launcher: Arc::clone(&self.desktop_launcher),
            media_artifacts: self.media_artifacts.as_ref().map(Arc::clone),
            media_artifacts_config: self.media_artifacts_config.clone(),
            tool_router: self.tool_router.clone(),
        }
    }
}

impl<T: TelegramClientTrait + 'static, R: RateLimiterTrait + 'static> McpServer<T, R> {
    /// Construct an inert service with default budgets and fresh diagnostics.
    /// Session ownership and network tasks belong to the supplied client.
    pub fn new(telegram_client: Arc<T>, rate_limiter: Arc<R>) -> Self {
        let observability = ObservabilityConfig::default();
        let rate_limits = RateLimitConfig::default();
        let mut server = Self {
            sending_config: None,
            outgoing_store: None,
            telegram_client,
            rate_limiter,
            metrics: Arc::new(SessionMetrics::new()),
            response_buffer: Arc::new(ResponseBuffer::new(
                observability.response_buffer_size,
                observability.max_buffered_payload_bytes,
            )),
            slow_write_threshold: Duration::from_millis(observability.slow_write_threshold_ms),
            media_download_cost: rate_limits.media_download_cost,
            download_timeout_seconds: telegram_core::config::defaults::default_download_secs(),
            transcription_cost: rate_limits.transcription_cost,
            transcription_default_timeout_secs: default_transcription_default_timeout(),
            transcription_max_timeout_secs: default_transcription_max_timeout(),
            response_byte_budget: default_response_byte_budget() as usize,
            account_limits: AccountLimits::default(),
            media_batch_max_total_bytes: default_media_batch_max_total_bytes() as usize,
            output_format: crate::config::OutputFormat::JsonV1,
            desktop_launcher: Arc::new(desktop::SystemLauncher),
            media_artifacts: None,
            media_artifacts_config: Default::default(),
            tool_router: Self::tool_router(),
        };
        server.refresh_tool_router();
        server
    }

    /// Set the overall search budget, including limiter admission and resolution.
    #[must_use]
    pub fn with_search_timeout(mut self, timeout: Duration) -> Self {
        self.account_limits.search_timeout = timeout;
        self
    }

    /// Set the overall budget for a history or batch request.
    #[must_use]
    pub fn with_history_timeout(mut self, timeout: Duration) -> Self {
        self.account_limits.history_timeout = timeout;
        self
    }

    /// Set the shared deadline for media admission, download and rendering.
    #[must_use]
    pub fn with_download_timeout_seconds(mut self, seconds: u64) -> Self {
        self.download_timeout_seconds = seconds;
        self
    }

    fn account_operations(&self) -> AccountOperations<T, R> {
        AccountOperations::new(
            Arc::clone(&self.telegram_client),
            Arc::clone(&self.rate_limiter),
            self.account_limits,
        )
    }

    /// Initialize optional private media storage without Telegram RPCs.
    ///
    /// # Errors
    /// Rejects invalid settings and unavailable or non-private storage with safe errors.
    pub async fn with_media_artifacts(
        mut self,
        config: &crate::config::MediaArtifactsConfig,
    ) -> Result<Self, crate::error::Error> {
        config.validate().map_err(|_| {
            crate::error::Error::InvalidInput("Invalid media artifact configuration".into())
        })?;
        self.media_artifacts = if config.enabled {
            let root = config
                .root
                .clone()
                .or_else(|| {
                    directories::ProjectDirs::from("", "", "telegram-connector")
                        .map(|dirs| dirs.config_dir().join("media-artifacts"))
                })
                .ok_or(crate::error::Error::ArtifactUnavailable)?;
            Some(
                crate::mcp::artifacts::ArtifactStore::try_new(crate::mcp::artifacts::StoreConfig {
                    root,
                    ttl: Duration::from_secs(config.ttl_seconds),
                    max_entries: config.max_entries,
                    max_bytes: config.max_total_bytes,
                })
                .await
                .map_err(|_| crate::error::Error::ArtifactUnavailable)?,
            )
        } else {
            None
        };
        self.media_artifacts_config = config.clone();
        self.refresh_tool_router();
        Ok(self)
    }

    /// Select the application output mode, independently of protocol negotiation.
    /// Existing direct tool methods remain legacy convenience adapters.
    #[must_use = "this builder returns the configured server"]
    pub fn with_output_format(mut self, format: crate::config::OutputFormat) -> Self {
        self.output_format = format;
        self.refresh_tool_router();
        self
    }

    /// Apply `[observability]` settings, replacing the replay buffer with an empty
    /// one. Existing cloned handles still refer to their previous buffer.
    #[must_use = "this builder returns the configured server"]
    pub fn with_observability(mut self, config: &ObservabilityConfig) -> Self {
        self.response_buffer = Arc::new(ResponseBuffer::new(
            config.response_buffer_size,
            config.max_buffered_payload_bytes,
        ));
        self.slow_write_threshold = Duration::from_millis(config.slow_write_threshold_ms);
        self
    }

    /// Set the rate-limiter cost charged per get_message_media call
    /// (`[rate_limiting] media_download_cost`, default 3).
    #[must_use = "this builder returns the configured server"]
    pub fn with_media_download_cost(mut self, cost: u32) -> Self {
        self.media_download_cost = cost;
        self
    }

    /// Set the rate-limiter cost charged per transcribe_voice_message call
    /// (`[rate_limiting] transcription_cost`, default 5).
    #[must_use = "this builder returns the configured server"]
    pub fn with_transcription_cost(mut self, cost: u32) -> Self {
        self.transcription_cost = cost;
        self
    }

    /// Set the transcription `timeout_seconds` bounds: the default applied when a
    /// request omits it, and the max it is clamped to (`[transcription]`, AD-6).
    #[must_use = "this builder returns the configured server"]
    pub fn with_transcription_timeouts(mut self, default_secs: u32, max_secs: u32) -> Self {
        self.transcription_default_timeout_secs = default_secs;
        self.transcription_max_timeout_secs = max_secs;
        self
    }

    /// Set the serialized-response byte cap for message-stream tools
    /// (`[limits] response_byte_budget`, default 40 000).
    #[must_use = "this builder returns the configured server"]
    pub fn with_response_byte_budget(mut self, bytes: u64) -> Self {
        self.response_byte_budget = bytes as usize;
        self
    }

    /// Set the total base64 payload cap for `get_messages_media_batch`
    /// (`[limits] media_batch_max_total_bytes`, default 8 MiB).
    #[must_use = "this builder returns the configured server"]
    pub fn with_media_batch_max_total_bytes(mut self, bytes: u64) -> Self {
        self.media_batch_max_total_bytes = bytes as usize;
        self
    }

    #[cfg(test)]
    pub(crate) fn media_download_cost(&self) -> u32 {
        self.media_download_cost
    }

    #[cfg(test)]
    pub(crate) fn transcription_cost(&self) -> u32 {
        self.transcription_cost
    }

    #[cfg(test)]
    pub(crate) fn response_byte_budget(&self) -> usize {
        self.response_byte_budget
    }

    #[cfg(test)]
    pub(crate) fn media_batch_max_total_bytes(&self) -> usize {
        self.media_batch_max_total_bytes
    }

    #[cfg(test)]
    pub(crate) fn transcription_default_timeout_secs(&self) -> u32 {
        self.transcription_default_timeout_secs
    }

    #[cfg(test)]
    pub(crate) fn transcription_max_timeout_secs(&self) -> u32 {
        self.transcription_max_timeout_secs
    }

    /// Session metrics handle (shared with the transport; used for shutdown logging).
    pub fn metrics(&self) -> Arc<SessionMetrics> {
        Arc::clone(&self.metrics)
    }

    /// Shared response replay handle. Enabled snapshots may report unavailable
    /// storage; use fallible snapshots rather than compatibility emptiness getters.
    pub fn response_buffer(&self) -> Arc<ResponseBuffer> {
        Arc::clone(&self.response_buffer)
    }

    fn refresh_tool_router(&mut self) {
        self.tool_router = Self::tool_router();
        if self.output_format != crate::config::OutputFormat::JsonV1
            || self.media_artifacts.is_none()
        {
            self.tool_router.map.remove("download_message_file");
        }
        if !self.sending_enabled() {
            self.tool_router
                .map
                .retain(|name, _| !impl_send::send_name(name));
        }
        if self.output_format == crate::config::OutputFormat::Legacy {
            for route in self.tool_router.map.values_mut() {
                route.attr.output_schema = None;
            }
        }
    }

    /// `tools/list` payload with SEP-2549 cache hints. The tool list is static
    /// per build, so clients may cache it for an hour; Private scope because
    /// this is a single-user (per-session-file) server.
    pub(crate) fn tools_list_result(&self) -> ListToolsResult {
        ListToolsResult::with_all_items(self.tool_router.list_all())
            .with_ttl_ms(3_600_000)
            .with_cache_scope(CacheScope::Private)
    }

    /// `tools_list_result()`, with the SEP-2549 cache hints stripped for
    /// clients that didn't negotiate MCP 2026-07-28 or later. Mirrors the
    /// `supports_cache_hints` gate in `#[tool_handler]`'s own default
    /// `list_tools` (rmcp-macros' `tool_handler.rs`): legacy-handshake and
    /// pre-2026-07-28 clients don't know `ttlMs`/`cacheScope` exist, so the
    /// reference behavior withholds them rather than sending fields the
    /// client can't interpret.
    pub(crate) fn tools_list_result_for(
        &self,
        protocol_version: Option<rmcp::model::ProtocolVersion>,
    ) -> ListToolsResult {
        let result = self.tools_list_result();
        let supports_cache_hints = protocol_version
            .is_some_and(|version| version >= rmcp::model::ProtocolVersion::V_2026_07_28);
        if supports_cache_hints {
            result
        } else {
            ListToolsResult {
                ttl_ms: None,
                cache_scope: None,
                ..result
            }
        }
    }

    /// Serve one stdio connection with bounded admission and graceful shutdown.
    /// Reserve stdout for MCP messages for the entire call. The shutdown future
    /// must register/await a trigger; signal handling is not installed implicitly.
    ///
    /// # Errors
    /// Returns invalid runtime limits, I/O, SDK initialization/task failures or
    /// shutdown-trigger errors after cleanup; see [`Self::run_io`].
    pub async fn run_stdio_with_shutdown<F>(
        self,
        config: ServerConfig,
        shutdown: F,
    ) -> anyhow::Result<()>
    where
        F: Future<Output = std::io::Result<()>> + Send,
    {
        self.run_io((tokio::io::stdin(), tokio::io::stdout()), config, shutdown)
            .await
    }

    /// Serve an injectable byte stream using the production protocol runtime.
    ///
    /// EOF/shutdown starts one absolute drain budget shared by operations and
    /// pending output and explicit artifact-store closure. Normal EOF/signal closes
    /// the shared store, including retained clones, using only the first drain
    /// deadline's remaining time. Zero/expired grace skips closure; I/O failures
    /// leave best-effort Drop cleanup and bounded stale-root fallback.
    /// Cancellation drops async work, but cannot abort already
    /// running blocking image processing. Embedders own runtime/process teardown.
    /// Production bootstrap handlers are local and nonblocking; the generic
    /// runtime does not promise to interrupt arbitrary blocking custom handlers.
    /// See `docs/stdio-runtime.md` for framing, bootstrap stall and delivery races.
    ///
    /// # Errors
    /// Invalid server limits fail before input is read. Transport I/O, SDK setup/
    /// task and shutdown-future errors propagate after owned protocol cleanup.
    pub async fn run_io<I, O, F>(
        self,
        io: (I, O),
        config: ServerConfig,
        shutdown: F,
    ) -> anyhow::Result<()>
    where
        I: tokio::io::AsyncRead + Unpin + Send + 'static,
        O: tokio::io::AsyncWrite + Unpin + Send + 'static,
        F: Future<Output = std::io::Result<()>> + Send,
    {
        let server = self.with_output_format(config.output_format);
        server.validate_sending_mode()?;
        let runtime = crate::mcp::runtime::Runtime::try_new(
            config,
            server.metrics(),
            server.response_buffer(),
            server.slow_write_threshold,
        )?;
        let artifacts = server.media_artifacts.as_ref().map(Arc::clone);
        let outgoing = server.outgoing_store.as_ref().map(Arc::clone);
        let drain_deadline = runtime.drain_deadline();
        if let Some(store) = &outgoing {
            store.bind_runtime_deadline(drain_deadline.clone())?;
        }
        let result = runtime.serve(server, io, shutdown).await;
        if let Some(store) = outgoing {
            let deadline = drain_deadline
                .get()
                .unwrap_or_else(tokio::time::Instant::now);
            let _ = store.stop_admission(deadline);
            if tokio::time::Instant::now() < deadline {
                match tokio::time::timeout_at(deadline, store.close(deadline)).await {
                    Ok(Ok(())) => {}
                    _ => tracing::warn!(
                        "Outgoing staging cleanup did not complete within the original shutdown budget"
                    ),
                }
            }
        }
        if result.is_ok()
            && let Some(store) = artifacts
            && let Some(deadline) = drain_deadline.get()
            && tokio::time::Instant::now() < deadline
        {
            // This is the original EOF/signal budget, never a new shutdown grace.
            let close = crate::mcp::runtime::image_job(move || store.close());
            match tokio::time::timeout_at(deadline, close).await {
                Ok(Ok(Ok(()))) => {}
                Ok(Ok(Err(_))) | Ok(Err(_)) => {
                    return Err(crate::error::Error::ArtifactUnavailable.into());
                }
                Err(_) => {
                    tracing::warn!("Media artifact closure exceeded the remaining shutdown budget")
                }
            }
        }
        result.map_err(Into::into)
    }

    /// Serve stdio until EOF with default bounded runtime settings.
    /// This does not install OS signal handlers; use [`Self::run_stdio_with_shutdown`]
    /// for a trigger. The same I/O/lifecycle errors and teardown limits apply.
    ///
    /// # Errors
    /// Returns runtime setup, transport I/O, or SDK/task failures after cleanup,
    /// as described by [`Self::run_stdio_with_shutdown`].
    pub async fn run_stdio(self) -> anyhow::Result<()> {
        let config = ServerConfig {
            output_format: self.output_format,
            ..ServerConfig::default()
        };
        self.run_stdio_with_shutdown(config, std::future::pending())
            .await
    }
}

// Typed `*_data` operations live in themed sibling modules. `impl_legacy`
// adapts them for existing direct Rust methods; registered wire methods call
// typed operations directly. The complete router remains visible to rmcp.
mod desktop;
mod impl_channels;
mod impl_discovery;
mod impl_legacy;
mod impl_links;
mod impl_media;
mod impl_message_batch;
mod impl_original_file;
mod impl_recovery;
mod impl_resolve;
mod impl_resources;
mod impl_search;
mod impl_stats;
mod impl_status;

#[tool_router]
impl<T: TelegramClientTrait + 'static, R: RateLimiterTrait + 'static> McpServer<T, R> {
    #[tool(name = "download_message_file", description = "Download the full original Telegram attachment, including video and audio. A photo returns the largest downloadable still. Request a private resource (default, up to 6 MiB), a local file, or both. File delivery requires explicit export permission. Charged media_download_cost tokens.",
        input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<crate::mcp::tools::types::original_file::DownloadMessageFileRequest>().expect("request schema is an object")),
        output_schema = crate::mcp::tools::types::contract::output_schema::<crate::mcp::tools::types::original_file::DownloadedFile>(),
        annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true))]
    async fn download_message_file_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
    ) -> CallToolResult {
        use crate::mcp::tools::types::contract::{decode, render};
        let invocation = ToolInvocation::start("download_message_file", id);
        let result = async { self.download_message_file_data(decode(arguments)?).await }.await;
        render(self.output_format, invocation.finish(result))
    }

    #[tool(name = "send_message", description = "Send plain text immediately as the authenticated Telegram account. Requires enabled canonical sending. One recipient; use a unique recovery_key. Unknown delivery must not be automatically retried. Telegram applies ordinary channel posting identity; no sender override is offered.",
        input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<crate::mcp::tools::types::sending::SendMessageRequest>().expect("request schema is an object")),
        output_schema = crate::mcp::tools::types::contract::send_output_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = true))]
    async fn send_message_wire(&self, arguments: rmcp::model::JsonObject) -> CallToolResult {
        self.send_message_wire_impl(arguments).await
    }
    #[tool(name = "send_media", description = "Send one local image, audio, prepared Ogg/Opus voice note or MP4 video immediately as the authenticated account. Paths are relative to configured connector-host roots. Supply duration and video dimensions; no codec discovery or transcoding. Requires enabled canonical sending; use a unique recovery_key and do not automatically retry unknown delivery. Telegram applies ordinary channel posting identity; no sender override is offered.",
        input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<crate::mcp::tools::types::sending::SendMediaRequest>().expect("request schema is an object")),
        output_schema = crate::mcp::tools::types::contract::send_output_schema(),
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = true))]
    async fn send_media_wire(&self, arguments: rmcp::model::JsonObject) -> CallToolResult {
        self.send_media_wire_impl(arguments).await
    }
    // ========================================================================
    // MCP Tools
    // ========================================================================

    /// Tool 1: check_mcp_status - Health check and diagnostics
    /// Legacy direct adapter; configured output mode affects registered MCP calls only.
    ///
    /// # Errors
    /// Returns legacy text for invalid inputs, unavailable state, refused admission,
    /// operation/timeout failures or serialization failure. Partial per-item outcomes
    /// remain successful data; status observations retain explicit unavailability.
    pub async fn check_mcp_status(&self, id: RequestId) -> Result<String, String> {
        let inv = ToolInvocation::start("check_mcp_status", id);
        tracing::info!(
            tool = inv.tool,
            request_id = %inv.request_id,
            "Tool invocation started"
        );
        inv.finish(self.check_mcp_status_impl().await)
    }

    /// Tool 2: get_subscribed_channels - List user's Telegram channels with pagination
    /// Legacy direct adapter; configured output mode affects registered MCP calls only.
    ///
    /// # Errors
    /// Returns legacy text for invalid inputs, unavailable state, refused admission,
    /// operation/timeout failures or serialization failure. Partial per-item outcomes
    /// remain successful data; status observations retain explicit unavailability.
    pub async fn get_subscribed_channels(
        &self,
        Parameters(request): Parameters<GetChannelsRequest>,
        id: RequestId,
    ) -> Result<String, String> {
        let inv = ToolInvocation::start("get_subscribed_channels", id);
        tracing::info!(
            tool = inv.tool,
            request_id = %inv.request_id,
            limit = ?request.limit,
            offset = ?request.offset,
            "Tool invocation started"
        );
        inv.finish(self.get_subscribed_channels_impl(request).await)
    }

    /// Tool 3: get_channel_info - Get detailed information about a Telegram channel
    /// Legacy direct adapter; configured output mode affects registered MCP calls only.
    ///
    /// # Errors
    /// Returns legacy text for invalid inputs, unavailable state, refused admission,
    /// operation/timeout failures or serialization failure. Partial per-item outcomes
    /// remain successful data; status observations retain explicit unavailability.
    pub async fn get_channel_info(
        &self,
        Parameters(request): Parameters<GetChannelInfoRequest>,
        id: RequestId,
    ) -> Result<String, String> {
        let inv = ToolInvocation::start("get_channel_info", id);
        tracing::info!(
            tool = inv.tool,
            request_id = %inv.request_id,
            channel_identifier = %request.channel_identifier,
            "Tool invocation started"
        );
        inv.finish(self.get_channel_info_impl(request).await)
    }

    /// Tool 4: generate_message_link - Generate deep links for a Telegram message
    /// Legacy direct adapter; configured output mode affects registered MCP calls only.
    ///
    /// # Errors
    /// Returns legacy text for invalid inputs, unavailable state, refused admission,
    /// operation/timeout failures or serialization failure. Partial per-item outcomes
    /// remain successful data; status observations retain explicit unavailability.
    pub async fn generate_message_link(
        &self,
        Parameters(request): Parameters<GenerateLinkRequest>,
        id: RequestId,
    ) -> Result<String, String> {
        let inv = ToolInvocation::start("generate_message_link", id);
        tracing::info!(
            tool = inv.tool,
            request_id = %inv.request_id,
            channel_id = %request.channel_id,
            message_id = request.message_id,
            include_tg_protocol = ?request.include_tg_protocol,
            "Tool invocation started"
        );
        inv.finish(self.generate_message_link_impl(request).await)
    }

    /// Tool 5: open_message_in_telegram - Open message in Telegram Desktop (macOS)
    /// Legacy direct adapter; configured output mode affects registered MCP calls only.
    ///
    /// # Errors
    /// Returns legacy text for invalid inputs, unavailable state, refused admission,
    /// operation/timeout failures or serialization failure. Partial per-item outcomes
    /// remain successful data; status observations retain explicit unavailability.
    pub async fn open_message_in_telegram(
        &self,
        Parameters(request): Parameters<OpenMessageRequest>,
        id: RequestId,
    ) -> Result<String, String> {
        let inv = ToolInvocation::start("open_message_in_telegram", id);
        tracing::info!(
            tool = inv.tool,
            request_id = %inv.request_id,
            channel_id = %request.channel_id,
            message_id = request.message_id,
            use_tg_protocol = ?request.use_tg_protocol,
            "Tool invocation started"
        );
        inv.finish(self.open_message_in_telegram_impl(request).await)
    }

    /// Tool 6: search_messages - Search messages in account global or channel scope
    /// Legacy direct adapter; configured output mode affects registered MCP calls only.
    ///
    /// # Errors
    /// Returns legacy text for invalid inputs, unavailable state, refused admission,
    /// operation/timeout failures or serialization failure. Partial per-item outcomes
    /// remain successful data; status observations retain explicit unavailability.
    pub async fn search_messages(
        &self,
        Parameters(request): Parameters<SearchRequest>,
        id: RequestId,
    ) -> Result<String, String> {
        let inv = ToolInvocation::start("search_messages", id);
        tracing::info!(
            tool = inv.tool,
            request_id = %inv.request_id,
            query = %request.query,
            channel_id = ?request.channel_id,
            channel_ids = ?request.channel_ids,
            hours_back = ?request.hours_back,
            limit = ?request.limit,
            media_filter = ?request.media_filter,
            "Tool invocation started"
        );
        inv.finish(self.search_messages_impl(request).await)
    }

    /// Tool 7: get_recent_messages - Get recent messages from a channel by time window
    /// Legacy direct adapter; configured output mode affects registered MCP calls only.
    ///
    /// # Errors
    /// Returns legacy text for invalid inputs, unavailable state, refused admission,
    /// operation/timeout failures or serialization failure. Partial per-item outcomes
    /// remain successful data; status observations retain explicit unavailability.
    pub async fn get_recent_messages(
        &self,
        Parameters(request): Parameters<GetRecentMessagesRequest>,
        id: RequestId,
    ) -> Result<String, String> {
        let inv = ToolInvocation::start("get_recent_messages", id);
        tracing::info!(
            tool = inv.tool,
            request_id = %inv.request_id,
            channel_id = ?request.channel_id,
            channel_ids = ?request.channel_ids,
            hours_back = ?request.hours_back,
            limit = ?request.limit,
            media_filter = ?request.media_filter,
            "Tool invocation started"
        );
        inv.finish(self.get_recent_messages_impl(request).await)
    }

    /// Tool 8: get_message_by_link - Get a specific message by its t.me link
    /// Legacy direct adapter; configured output mode affects registered MCP calls only.
    ///
    /// # Errors
    /// Returns legacy text for invalid inputs, unavailable state, refused admission,
    /// operation/timeout failures or serialization failure. Partial per-item outcomes
    /// remain successful data; status observations retain explicit unavailability.
    pub async fn get_message_by_link(
        &self,
        Parameters(request): Parameters<GetMessageByLinkRequest>,
        id: RequestId,
    ) -> Result<String, String> {
        let inv = ToolInvocation::start("get_message_by_link", id);
        tracing::info!(
            tool = inv.tool,
            request_id = %inv.request_id,
            link = %request.link,
            "Tool invocation started"
        );
        inv.finish(self.get_message_by_link_impl(request).await)
    }

    /// Tool 9: get_last_responses - Recover recently written responses
    /// Legacy direct adapter; configured output mode affects registered MCP calls only.
    ///
    /// # Errors
    /// Returns legacy text for invalid inputs, unavailable state, refused admission,
    /// operation/timeout failures or serialization failure. Partial per-item outcomes
    /// remain successful data; status observations retain explicit unavailability.
    pub async fn get_last_responses(
        &self,
        Parameters(request): Parameters<GetLastResponsesRequest>,
        id: RequestId,
    ) -> Result<String, String> {
        let inv = ToolInvocation::start("get_last_responses", id);
        tracing::info!(
            tool = inv.tool,
            request_id = %inv.request_id,
            n = ?request.n,
            "Tool invocation started"
        );
        inv.finish(self.get_last_responses_impl(request).await)
    }

    /// Tool 10: get_message_media - Return a message's photo (or video thumbnail) as an image
    /// Legacy direct adapter; configured output mode affects registered MCP calls only.
    ///
    /// # Errors
    /// Returns legacy text for invalid inputs, unavailable state, refused admission,
    /// operation/timeout failures or serialization failure. Partial per-item outcomes
    /// remain successful data; status observations retain explicit unavailability.
    pub async fn get_message_media(
        &self,
        Parameters(request): Parameters<GetMessageMediaRequest>,
        id: RequestId,
    ) -> Result<CallToolResult, String> {
        let inv = ToolInvocation::start("get_message_media", id);
        tracing::info!(
            tool = inv.tool,
            request_id = %inv.request_id,
            channel_id = %request.channel_id,
            message_id = request.message_id,
            max_dimension = ?request.max_dimension,
            "Tool invocation started"
        );
        inv.finish(self.get_message_media_impl(request).await)
    }

    /// Tool 11: transcribe_voice_message - Transcribe a voice/video-note message to text
    /// Legacy direct adapter; configured output mode affects registered MCP calls only.
    ///
    /// # Errors
    /// Returns legacy text for invalid inputs, unavailable state, refused admission,
    /// operation/timeout failures or serialization failure. Partial per-item outcomes
    /// remain successful data; status observations retain explicit unavailability.
    pub async fn transcribe_voice_message(
        &self,
        Parameters(request): Parameters<TranscribeVoiceMessageRequest>,
        id: RequestId,
    ) -> Result<String, String> {
        let inv = ToolInvocation::start("transcribe_voice_message", id);
        tracing::info!(
            tool = inv.tool,
            request_id = %inv.request_id,
            channel_id = %request.channel_id,
            message_id = request.message_id,
            timeout_seconds = ?request.timeout_seconds,
            "Tool invocation started"
        );
        inv.finish(self.transcribe_voice_message_impl(request).await)
    }

    /// Tool 12: search_public_channels - Discover public channels/groups by keyword
    /// Legacy direct adapter; configured output mode affects registered MCP calls only.
    ///
    /// # Errors
    /// Returns legacy text for invalid inputs, unavailable state, refused admission,
    /// operation/timeout failures or serialization failure. Partial per-item outcomes
    /// remain successful data; status observations retain explicit unavailability.
    pub async fn search_public_channels(
        &self,
        Parameters(request): Parameters<SearchPublicChannelsRequest>,
        id: RequestId,
    ) -> Result<String, String> {
        let inv = ToolInvocation::start("search_public_channels", id);
        tracing::info!(
            tool = inv.tool,
            request_id = %inv.request_id,
            query = %request.query,
            limit = ?request.limit,
            "Tool invocation started"
        );
        inv.finish(self.search_public_channels_impl(request).await)
    }

    /// Tool 13: get_messages_batch - Fetch up to 50 specific messages in one call
    /// Legacy direct adapter; configured output mode affects registered MCP calls only.
    ///
    /// # Errors
    /// Returns legacy text for invalid inputs, unavailable state, refused admission,
    /// operation/timeout failures or serialization failure. Partial per-item outcomes
    /// remain successful data; status observations retain explicit unavailability.
    pub async fn get_messages_batch(
        &self,
        Parameters(request): Parameters<GetMessagesBatchRequest>,
        id: RequestId,
    ) -> Result<String, String> {
        let inv = ToolInvocation::start("get_messages_batch", id);
        tracing::info!(
            tool = inv.tool,
            request_id = %inv.request_id,
            channel_id = %request.channel_id,
            ids = request.message_ids.len(),
            "Tool invocation started"
        );
        inv.finish(self.get_messages_batch_impl(request).await)
    }

    /// Tool 14: resolve_channels - Batch-resolve ids/usernames/titles to channels
    /// Legacy direct adapter; configured output mode affects registered MCP calls only.
    ///
    /// # Errors
    /// Returns legacy text for invalid inputs, unavailable state, refused admission,
    /// operation/timeout failures or serialization failure. Partial per-item outcomes
    /// remain successful data; status observations retain explicit unavailability.
    pub async fn resolve_channels(
        &self,
        Parameters(request): Parameters<ResolveChannelsRequest>,
        id: RequestId,
    ) -> Result<String, String> {
        let inv = ToolInvocation::start("resolve_channels", id);
        tracing::info!(
            tool = inv.tool,
            request_id = %inv.request_id,
            identifiers = request.identifiers.len(),
            "Tool invocation started"
        );
        inv.finish(self.resolve_channels_impl(request).await)
    }

    /// Tool 15: get_channel_stats - Posting-rate and engagement statistics
    /// Legacy direct adapter; configured output mode affects registered MCP calls only.
    ///
    /// # Errors
    /// Returns legacy text for invalid inputs, unavailable state, refused admission,
    /// operation/timeout failures or serialization failure. Partial per-item outcomes
    /// remain successful data; status observations retain explicit unavailability.
    pub async fn get_channel_stats(
        &self,
        Parameters(request): Parameters<GetChannelStatsRequest>,
        id: RequestId,
    ) -> Result<String, String> {
        let inv = ToolInvocation::start("get_channel_stats", id);
        tracing::info!(
            tool = inv.tool,
            request_id = %inv.request_id,
            channel_id = %request.channel_id,
            days_back = ?request.days_back,
            "Tool invocation started"
        );
        inv.finish(self.get_channel_stats_impl(request).await)
    }

    /// Tool 16: get_messages_media_batch - Return several messages' images in one call
    /// Legacy direct adapter; configured output mode affects registered MCP calls only.
    ///
    /// # Errors
    /// Returns legacy text for invalid inputs, unavailable state, refused admission,
    /// operation/timeout failures or serialization failure. Partial per-item outcomes
    /// remain successful data; status observations retain explicit unavailability.
    pub async fn get_messages_media_batch(
        &self,
        Parameters(request): Parameters<GetMessagesMediaBatchRequest>,
        id: RequestId,
    ) -> Result<CallToolResult, String> {
        let inv = ToolInvocation::start("get_messages_media_batch", id);
        tracing::info!(
            tool = inv.tool,
            request_id = %inv.request_id,
            channel_id = %request.channel_id,
            requested = request.message_ids.len(),
            max_dimension = ?request.max_dimension,
            "Tool invocation started"
        );
        inv.finish(self.get_messages_media_batch_impl(request).await)
    }
    #[tool(description = "Check MCP connection status, rate limiter state, and session counters", name = "check_mcp_status", input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_empty_input()), output_schema = crate::mcp::tools::types::contract::output_schema::<crate::mcp::tools::StatusResponse>(), annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true))]
    async fn check_mcp_status_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
    ) -> CallToolResult {
        let invocation = ToolInvocation::start("check_mcp_status", id);
        let result: Result<crate::mcp::tools::StatusResponse, crate::error::Error> = async {
            let _ = arguments;
            self.check_mcp_status_data().await
        }
        .await;
        crate::mcp::tools::types::contract::render(self.output_format, invocation.finish(result))
    }

    #[tool(description = "List user's subscribed Telegram channels with pagination support", name = "get_subscribed_channels", input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<GetChannelsRequest>().expect("request schema is an object")), output_schema = crate::mcp::tools::types::contract::output_schema::<crate::mcp::tools::ChannelsResponse>(), annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true))]
    async fn get_subscribed_channels_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
    ) -> CallToolResult {
        let invocation = ToolInvocation::start("get_subscribed_channels", id);
        let result: Result<crate::mcp::tools::ChannelsResponse, crate::error::Error> = async {
            let request: GetChannelsRequest =
                crate::mcp::tools::types::contract::decode(arguments)?;
            self.get_subscribed_channels_data(request).await
        }
        .await;
        crate::mcp::tools::types::contract::render(self.output_format, invocation.finish(result))
    }

    #[tool(description = "Get detailed information about a Telegram channel by username or ID", name = "get_channel_info", input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<GetChannelInfoRequest>().expect("request schema is an object")), output_schema = crate::mcp::tools::types::contract::output_schema::<crate::telegram::types::Channel>(), annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true))]
    async fn get_channel_info_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
    ) -> CallToolResult {
        let invocation = ToolInvocation::start("get_channel_info", id);
        let result: Result<crate::telegram::types::Channel, crate::error::Error> = async {
            let request: GetChannelInfoRequest =
                crate::mcp::tools::types::contract::decode(arguments)?;
            self.get_channel_info_data(request).await
        }
        .await;
        crate::mcp::tools::types::contract::render(self.output_format, invocation.finish(result))
    }

    #[tool(
        description = "Generate shareable deep links for a Telegram message (accepts channel ID or username; public channels get https://t.me/<username> links)"
    , name = "generate_message_link", input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<GenerateLinkRequest>().expect("request schema is an object")), output_schema = crate::mcp::tools::types::contract::output_schema::<crate::mcp::tools::MessageLinkResponse>(), annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true))]
    async fn generate_message_link_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
    ) -> CallToolResult {
        let invocation = ToolInvocation::start("generate_message_link", id);
        let result: Result<crate::mcp::tools::MessageLinkResponse, crate::error::Error> = async {
            let request: GenerateLinkRequest =
                crate::mcp::tools::types::contract::decode(arguments)?;
            self.generate_message_link_data(request).await
        }
        .await;
        crate::mcp::tools::types::contract::render(self.output_format, invocation.finish(result))
    }

    #[tool(
        description = "Open a specific message in Telegram Desktop application (macOS only; accepts channel ID or username)"
    , name = "open_message_in_telegram", input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<OpenMessageRequest>().expect("request schema is an object")), output_schema = crate::mcp::tools::types::contract::output_schema::<crate::mcp::tools::OpenMessageResponse>(), annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = true))]
    async fn open_message_in_telegram_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
    ) -> CallToolResult {
        let invocation = ToolInvocation::start("open_message_in_telegram", id);
        let result: Result<crate::mcp::tools::OpenMessageResponse, crate::error::Error> = async {
            let request: OpenMessageRequest =
                crate::mcp::tools::types::contract::decode(arguments)?;
            self.open_message_in_telegram_data(request).await
        }
        .await;
        crate::mcp::tools::types::contract::render(self.output_format, invocation.finish(result))
    }

    #[tool(
        description = "Search Telegram's available global index for the authenticated account, \
                       which may include private conversations, groups and channels. This is \
                       not an exhaustive search of every accessible or public peer. Scope with \
                       channel_id or channel_ids to search eligible subscribed channels. Only \
                       single-channel channel_id searches support before_id/after_id cursor \
                       pagination; global and channel_ids searches have no message-ID cursor. \
                       A search that exceeds its configured deadline returns the results \
                       gathered so far with query_metadata.timed_out and .partial set, never \
                       an error."
    , name = "search_messages", input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<SearchRequest>().expect("request schema is an object")), output_schema = crate::mcp::tools::types::contract::output_schema::<crate::mcp::tools::SearchResponse<crate::error::Error>>(), annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true))]
    async fn search_messages_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
        context: RequestContext<RoleServer>,
    ) -> CallToolResult {
        let cursor = if arguments
            .get("channel_id")
            .is_some_and(|value| !value.is_null())
            && arguments
                .get("channel_ids")
                .is_none_or(|value| value.is_null())
        {
            crate::mcp::tools::shaping::CursorPolicy::SingleChannel
        } else {
            crate::mcp::tools::shaping::CursorPolicy::Unavailable
        };
        let invocation = ToolInvocation::start("search_messages", id);
        let result: Result<
            crate::mcp::tools::SearchResponse<crate::error::Error>,
            crate::error::Error,
        > = async {
            let request: SearchRequest = crate::mcp::tools::types::contract::decode(arguments)?;
            self.search_messages_data(
                request,
                crate::mcp::tools::shaping::BudgetMode::Wire,
                context.ct,
            )
            .await
        }
        .await;
        crate::mcp::tools::wire_budget::search(
            self.output_format,
            invocation.finish(result),
            self.response_byte_budget,
            cursor,
        )
    }

    #[tool(
        description = "Get recent messages from one channel - or fan out over up to 20 channels via channel_ids - by time window (no search query needed)"
    , name = "get_recent_messages", input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<GetRecentMessagesRequest>().expect("request schema is an object")), output_schema = crate::mcp::tools::types::contract::output_schema::<crate::mcp::tools::SearchResponse<crate::error::Error>>(), annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true))]
    async fn get_recent_messages_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
        context: RequestContext<RoleServer>,
    ) -> CallToolResult {
        let cursor = if arguments
            .get("channel_id")
            .is_some_and(|value| !value.is_null())
            && arguments
                .get("channel_ids")
                .is_none_or(|value| value.is_null())
        {
            crate::mcp::tools::shaping::CursorPolicy::SingleChannel
        } else {
            crate::mcp::tools::shaping::CursorPolicy::Unavailable
        };
        let invocation = ToolInvocation::start("get_recent_messages", id);
        let result: Result<
            crate::mcp::tools::SearchResponse<crate::error::Error>,
            crate::error::Error,
        > = async {
            let request: GetRecentMessagesRequest =
                crate::mcp::tools::types::contract::decode(arguments)?;
            self.get_recent_messages_data(
                request,
                crate::mcp::tools::shaping::BudgetMode::Wire,
                context.ct,
            )
            .await
        }
        .await;
        crate::mcp::tools::wire_budget::search(
            self.output_format,
            invocation.finish(result),
            self.response_byte_budget,
            cursor,
        )
    }

    #[tool(
        description = "Get a specific Telegram message by its t.me link (e.g. https://t.me/swodki/575403)"
    , name = "get_message_by_link", input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<GetMessageByLinkRequest>().expect("request schema is an object")), output_schema = crate::mcp::tools::types::contract::output_schema::<crate::mcp::tools::MessageResponse>(), annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true))]
    async fn get_message_by_link_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
    ) -> CallToolResult {
        let invocation = ToolInvocation::start("get_message_by_link", id);
        let result: Result<crate::mcp::tools::MessageResponse, crate::error::Error> = async {
            let request: GetMessageByLinkRequest =
                crate::mcp::tools::types::contract::decode(arguments)?;
            self.get_message_by_link_data(request).await
        }
        .await;
        crate::mcp::tools::types::contract::render(self.output_format, invocation.finish(result))
    }

    #[tool(
        description = "Recover caller-selected recovery_keys in json_v1 without Telegram RPCs or token charges. Keys identify pending, retained or unavailable results; image bytes are omitted unless requested. Unfiltered last-N is a legacy diagnostic only."
    , name = "get_last_responses", input_schema = rmcp::handler::server::common::schema_for_input::<GetLastResponsesRequest>().expect("request schema is an object"), output_schema = crate::mcp::tools::types::contract::output_schema::<crate::mcp::tools::LastResponsesResponse>(), annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true))]
    async fn get_last_responses_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
    ) -> CallToolResult {
        let invocation = ToolInvocation::start("get_last_responses", id);
        let result: Result<crate::mcp::tools::LastResponsesResponse, crate::error::Error> = async {
            let request: GetLastResponsesRequest =
                crate::mcp::tools::types::contract::decode(arguments)?;
            if self.output_format == crate::config::OutputFormat::JsonV1
                && request.recovery_keys.is_none()
            {
                return Err(crate::error::Error::InvalidInput(
                    "recovery_keys are required in json_v1".into(),
                ));
            }
            self.get_last_responses_data(request).await
        }
        .await;
        crate::mcp::tools::types::contract::render(self.output_format, invocation.finish(result))
    }

    #[tool(
        description = "Get a message's photo (or the thumbnail of its video/animation/video note) as an image the model can see, plus a JSON metadata block. Photos are downscaled (max_dimension, default 1280) and re-encoded as JPEG. Heavier than a search: charged media_download_cost rate-limit tokens. For more than one image, use get_messages_media_batch instead of looping this tool."
    , name = "get_message_media", input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<GetMessageMediaRequest>().expect("request schema is an object")), output_schema = crate::mcp::tools::types::contract::output_schema::<crate::mcp::tools::types::media_contract::MediaOutput>(), annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true))]
    async fn get_message_media_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
    ) -> CallToolResult {
        let invocation = ToolInvocation::start("get_message_media", id);
        let result: Result<
            crate::mcp::tools::types::media_contract::MediaOutput,
            crate::error::Error,
        > = async {
            let request: GetMessageMediaRequest =
                crate::mcp::tools::types::contract::decode(arguments)?;
            self.get_message_media_data(request).await
        }
        .await;
        crate::mcp::tools::types::contract::render(self.output_format, invocation.finish(result))
    }

    #[tool(
        description = "Transcribe a voice message or video note (round video) to text using Telegram's server-side transcription (no local ML). REQUIRES Telegram Premium on the connected account; check_mcp_status reports `premium`. Charged transcription_cost rate-limit tokens (more than a search). Returns partial text with partial=true if the wait times out."
    , name = "transcribe_voice_message", input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<TranscribeVoiceMessageRequest>().expect("request schema is an object")), output_schema = crate::mcp::tools::types::contract::output_schema::<crate::mcp::tools::TranscribeVoiceMessageResponse>(), annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = true))]
    async fn transcribe_voice_message_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
    ) -> CallToolResult {
        let invocation = ToolInvocation::start("transcribe_voice_message", id);
        let result: Result<crate::mcp::tools::TranscribeVoiceMessageResponse, crate::error::Error> =
            async {
                let request: TranscribeVoiceMessageRequest =
                    crate::mcp::tools::types::contract::decode(arguments)?;
                self.transcribe_voice_message_data(request).await
            }
            .await;
        crate::mcp::tools::types::contract::render(self.output_format, invocation.finish(result))
    }

    #[tool(
        description = "Search Telegram's public directory for channels and groups by keyword (not limited to your subscriptions). is_subscribed: true is reliable; false is best-effort (the already-subscribed side of the result set is server-capped and prefix-matched). To go deeper on a result that has a real @username, call get_channel_info with that username."
    , name = "search_public_channels", input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<SearchPublicChannelsRequest>().expect("request schema is an object")), output_schema = crate::mcp::tools::types::contract::output_schema::<crate::mcp::tools::ChannelsResponse>(), annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true))]
    async fn search_public_channels_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
    ) -> CallToolResult {
        let invocation = ToolInvocation::start("search_public_channels", id);
        let result: Result<crate::mcp::tools::ChannelsResponse, crate::error::Error> = async {
            let request: SearchPublicChannelsRequest =
                crate::mcp::tools::types::contract::decode(arguments)?;
            self.search_public_channels_data(request).await
        }
        .await;
        crate::mcp::tools::types::contract::render(self.output_format, invocation.finish(result))
    }

    #[tool(
        description = "Fetch up to 50 specific messages from one channel by id in a single call. Deleted or missing ids are reported per-id in `missing` instead of failing the batch. The designated way to re-fetch full text after text_truncated, and to verify or deduplicate specific posts without N round trips."
    , name = "get_messages_batch", input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<GetMessagesBatchRequest>().expect("request schema is an object")), output_schema = crate::mcp::tools::types::contract::output_schema::<crate::mcp::tools::MessagesBatchResponse>(), annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true))]
    async fn get_messages_batch_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
        context: RequestContext<RoleServer>,
    ) -> CallToolResult {
        let invocation = ToolInvocation::start("get_messages_batch", id);
        let result: Result<crate::mcp::tools::MessagesBatchResponse, crate::error::Error> = async {
            let request: GetMessagesBatchRequest =
                crate::mcp::tools::types::contract::decode(arguments)?;
            self.get_messages_batch_data(
                request,
                crate::mcp::tools::shaping::BudgetMode::Wire,
                context.ct,
            )
            .await
        }
        .await;
        crate::mcp::tools::wire_budget::batch(
            self.output_format,
            invocation.finish(result),
            self.response_byte_budget,
        )
    }

    #[tool(
        description = "Batch-resolve up to 20 channel identifiers (numeric ID, @username, or exact title of a subscribed chat) to full channel entities in one call. Use for full entities (subscriber counts, flags) and title-only private chats; forward sources already arrive named in forwarded_from. Failures are reported per-identifier."
    , name = "resolve_channels", input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<ResolveChannelsRequest>().expect("request schema is an object")), output_schema = crate::mcp::tools::types::contract::output_schema::<crate::mcp::tools::ResolveChannelsResponse<crate::error::Error>>(), annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true))]
    async fn resolve_channels_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
    ) -> CallToolResult {
        let invocation = ToolInvocation::start("resolve_channels", id);
        let result: Result<
            crate::mcp::tools::ResolveChannelsResponse<crate::error::Error>,
            crate::error::Error,
        > = async {
            let request: ResolveChannelsRequest =
                crate::mcp::tools::types::contract::decode(arguments)?;
            self.resolve_channels_data(request).await
        }
        .await;
        crate::mcp::tools::types::contract::render(self.output_format, invocation.finish(result))
    }

    #[tool(
        description = "Compute posting statistics for one channel from a bounded history sample (default 7 days, max 30, capped at 500 messages): album-collapsed post count, posts/day, median views, media and album share. sample.complete is false when the cap cut the window short. No content classification."
    , name = "get_channel_stats", input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<GetChannelStatsRequest>().expect("request schema is an object")), output_schema = crate::mcp::tools::types::contract::output_schema::<crate::telegram::types::ChannelStats>(), annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true))]
    async fn get_channel_stats_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
    ) -> CallToolResult {
        let invocation = ToolInvocation::start("get_channel_stats", id);
        let result: Result<crate::telegram::types::ChannelStats, crate::error::Error> = async {
            let request: GetChannelStatsRequest =
                crate::mcp::tools::types::contract::decode(arguments)?;
            self.get_channel_stats_data(request).await
        }
        .await;
        crate::mcp::tools::types::contract::render(self.output_format, invocation.finish(result))
    }

    #[tool(
        description = "Get photos (or video/animation/video-note thumbnails) of up to 10 messages from ONE channel. Default json_v1 output starts with one JSON envelope, followed by image blocks referenced by data.items[].content_index; failed items contain typed errors and no image index. Legacy output interleaves each image with its JSON metadata and ends with a batch summary whose failed array lists unsuccessful IDs. One channel resolution and one fetch round trip serve the whole batch. Deleted IDs, absent visual media, payload-cap exhaustion and download/processing failures are reported per item; shared resolution/fetch failures fail the call. Completed batches charge media_download_cost tokens per image returned."
    , name = "get_messages_media_batch", input_schema = crate::mcp::tools::types::contract::recoverable_schema(rmcp::handler::server::common::schema_for_input::<GetMessagesMediaBatchRequest>().expect("request schema is an object")), output_schema = crate::mcp::tools::types::contract::output_schema::<crate::mcp::tools::types::media_contract::MediaOutput>(), annotations(read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = true))]
    async fn get_messages_media_batch_wire(
        &self,
        arguments: rmcp::model::JsonObject,
        id: RequestId,
    ) -> CallToolResult {
        let invocation = ToolInvocation::start("get_messages_media_batch", id);
        let result: Result<
            crate::mcp::tools::types::media_contract::MediaOutput,
            crate::error::Error,
        > = async {
            let request: GetMessagesMediaBatchRequest =
                crate::mcp::tools::types::contract::decode(arguments)?;
            self.get_messages_media_batch_data(request).await
        }
        .await;
        crate::mcp::tools::types::contract::render(self.output_format, invocation.finish(result))
    }
}

// Implement ServerHandler trait with tool capabilities.
// The #[tool_handler] macro fills in any of call_tool/list_tools/get_tool
// not already defined below; list_tools is defined manually here to attach
// SEP-2549 cache hints (ttlMs/cacheScope), so the macro leaves it alone.
#[tool_handler(router = self.tool_router)]
impl<T: TelegramClientTrait + 'static, R: RateLimiterTrait + 'static> ServerHandler
    for McpServer<T, R>
{
    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        let id = context.id.clone();
        let version = context.protocol_version();
        crate::mcp::runtime::scope_response(
            id,
            version,
            self.call_tool_with_recovery(request, context),
        )
        .await
    }

    fn supported_protocol_versions(
        &self,
    ) -> std::borrow::Cow<'static, [rmcp::model::ProtocolVersion]> {
        std::borrow::Cow::Borrowed(crate::mcp::runtime::SUPPORTED_VERSIONS)
    }

    fn get_info(&self) -> InitializeResult {
        let server_info = Implementation::new("telegram-mcp", env!("CARGO_PKG_VERSION"));
        let capabilities = if self.media_artifacts.is_some() {
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build()
        } else {
            ServerCapabilities::builder().enable_tools().build()
        };

        InitializeResult::new(capabilities)
            .with_protocol_version(rmcp::model::ProtocolVersion::V_2025_11_25)
            .with_server_info(server_info)
            .with_instructions("Telegram MCP Connector - Search Russian Telegram channels")
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ListResourcesResult, rmcp::ErrorData> {
        self.resources_list_for(context.protocol_version())
    }
    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ListResourceTemplatesResult, rmcp::ErrorData> {
        self.resource_templates_for(context.protocol_version())
    }
    async fn read_resource(
        &self,
        request: rmcp::model::ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ReadResourceResponse, rmcp::ErrorData> {
        self.read_artifact_resource(request.uri, context.protocol_version())
            .await
            .map(Into::into)
    }

    // Defining list_tools here (instead of relying on #[tool_handler]'s default)
    // lets us attach SEP-2549 cache hints; the macro skips generating a method
    // that's already present on the impl block, so call_tool/get_tool are
    // still macro-generated as usual. The hints are gated on the negotiated
    // protocol version (tools_list_result_for), matching the macro's own
    // default list_tools.
    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, rmcp::ErrorData> {
        if request.is_some_and(|params| params.cursor.is_some()) {
            return Err(rmcp::ErrorData::invalid_params(
                "Invalid tools/list cursor",
                None,
            ));
        }
        Ok(self.tools_list_result_for(context.protocol_version()))
    }
}

/// Guard binding a tool invocation's name, request id, and start time so the
/// `#[tool]` wrappers don't re-derive them or repeat the tool name in the
/// completion log. Each wrapper does `let inv = ToolInvocation::start(name, id)`,
/// emits its per-tool "started" line via `inv.tool`/`inv.request_id`, then
/// returns `inv.finish(self.<tool>_impl(..).await)` to log the symmetric
/// completed/failed line with the elapsed duration (AD-3).
struct ToolInvocation {
    tool: &'static str,
    request_id: String,
    started: Instant,
}

impl ToolInvocation {
    fn start(tool: &'static str, id: RequestId) -> Self {
        Self {
            tool,
            request_id: id.0.to_string(),
            started: Instant::now(),
        }
    }

    fn finish<T, E>(self, result: Result<T, E>) -> Result<T, E> {
        log_tool_outcome(self.tool, &self.request_id, self.started, &result);
        result
    }
}

/// Log the symmetric completion entry for a tool invocation.
fn log_tool_outcome<T, E>(tool: &str, request_id: &str, started: Instant, result: &Result<T, E>) {
    let duration_ms = started.elapsed().as_millis() as u64;
    match result {
        Ok(_) => {
            tracing::info!(
                tool = %tool,
                request_id = %request_id,
                duration_ms,
                "Tool invocation completed"
            );
        }
        Err(_) => {
            tracing::warn!(
                tool = %tool,
                request_id = %request_id,
                duration_ms,
                "Tool invocation failed"
            );
        }
    }
}

// Tests are in the tests/ subdirectory
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
