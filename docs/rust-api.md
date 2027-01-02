# Rust API surface and compatibility policy

This inventory covers the exported Rust surface of the 0.29 workspace. Prefer the
supported facades for new integrations. Transitional paths remain callable and
compatibility-sensitive. “Internal” refers to private or crate-visible code. Public
DTO field literals remain possible. Removals, added enum variants and changes to required
fields or types need an explicit Rust compatibility note even if JSON stays identical.
The application release, hosted REST `v1`, the stdio `json_v1` output contract and
the dated MCP protocol revisions version separate interfaces. [Hosted services](hosted-services.md) ·
[Stdio tool contract](tool-contract.md) · [Stdio protocol versions](stdio-runtime.md)

## Supported facade and actual consumers

The `telegram-mcp` binary uses public library imports from the `telegram_connector`
crate. It uses the root `Cli`, `Config`, `RateLimiter`, `TelegramClientTrait` and
`logging` exports, plus the `McpServer` builders, metrics and serving methods.
Interactive setup uses `telegram::auth::interactive_auth` and the concrete client
login and session APIs. [Stdio entry point](../crates/telegram-connector/src/main.rs)
The workspace extraction preserves the connector's existing public paths. An
integration fixture exercises those imports and an external read-only trait
implementation. [Public compatibility fixture](../crates/telegram-connector/tests/public_compatibility.rs)

| Supported surface | Scope and preferred imports |
| --- | --- |
| Crate root | `Cli`, `Config`, `ObservabilityConfig`, `ServerConfig`, `MediaArtifactsConfig`, `Error`, `MessageLink`, `RateLimiter`, `RateLimiterTrait`, `TelegramClient`, `TelegramClientTrait` and `UtcTimestamp` are canonical conveniences. |
| `config` | `Config`, `TelegramConfig`, `TimeoutConfig`, `SearchConfig`, `RateLimitConfig`, `TranscriptionConfig`, `LimitsConfig`, `LoggingConfig`, `ObservabilityConfig`, `ServerConfig`, `OutputFormat`, `MediaArtifactsConfig` and `SendingConfig`. Fields and validation/loading methods remain public. |
| `mcp::McpServer` and `mcp::server::McpServer` | Inert construction, consuming `with_*` builders (optional artifact initialization writes private disk state), metrics/replay handles, stdio/injected I/O and existing tool methods. Direct tools retain legacy adapters and string errors/content blocks; registered wire entrypoints select the configured typed contract. |
| `telegram::{TelegramClient, TelegramClientTrait}` | Production client and intentionally substitutable, unsealed client seam. Concrete `new`, `client`, `session`, `session_path`, `request_login_code`, `check_password` stay available. |
| `telegram::types` | All domain facade exports: IDs/names, account/channel/message/album/link-preview/reaction entities, media metadata and outcomes, query/history parameters/results, stats and transcription data. This includes `MediaDownload`, metadata types and `SizeCandidate` even when not reexported directly by `telegram`. |
| `rate_limiter` | Production limiter and unsealed limiter trait, including the defaulted fallible snapshot extension for existing implementers. |
| `error` | `Error` and `StateUnavailable`; typed library failures, with fixed safe component identities for interrupted state. |
| `link` | `ChannelRef`, `parse_telegram_link`, `MessageLink`; pure parsing/building, without resolution or URL launching. |
| `cli`, `logging`, `telegram::auth` | CLI argument data, process-global tracing setup/retention/redaction, interactive terminal setup. These have application side effects described below. |
| `mcp::runtime` and `mcp::runtime::process` | `Runtime`, `RuntimeError`, `SUPPORTED_VERSIONS` and the process helpers `run` and `shutdown_signal`. Configurable transport/lifecycle support under the bounded product bootstrap contract. |
| `mcp::observability` | `SessionMetrics`, `InFlightRequest`, `WriteObservation`, `ResponseBuffer`, `ResponseSnapshot`, `BufferedResponse`, `InstrumentedTransport`, `GET_LAST_RESPONSES_TOOL`, `OVERSIZED_PAYLOAD_STUB`; shared diagnostic handles with fallible storage access. |

## Workspace type ownership

The root manifest defines the virtual workspace and selects `telegram-connector`
as its default member. The stdio package lives at `crates/telegram-connector`.

| Cargo package (Rust crate) | Library surface |
| --- | --- |
| `telegram-connector` (`telegram_connector`) | Preserves the existing facade paths and type identity for core-owned values. Owns application configuration loading, interactive setup and the stdio tooling and transport. |
| `telegram-core` (`telegram_core`) | Owns the Telegram client, domain values, account configuration, rates, attachment snapshots, deadlines, charged operations and native channel streams. Use this crate directly to embed Telegram operations without the stdio transport. Enable `image-preview` for the bounded JPEG operations. |
| `telegram-api` (`telegram_api`) | `contracts` exposes the REST wire DTOs. Enable `schemas` for their supported schemars derives and `identity` for credential verification. The default `service` feature enables the stateful HTTP service and account storage. Use `default-features = false` for a contracts-only dependency. |
| `telegram-mcp-http` (`telegram_mcp_http`) | Exposes `router` to assemble the stateless hosted MCP gateway from a credential verifier, API origin, exchange secret and timeout. The production gateway uses the API crate's contracts, identity and schema features. |

`telegram_api::service::router` assembles the browser sign-in and session routes.
`hosted_router` opens the private data root and returns the complete router plus a
cancellation token. Use `serve_hosted` for the production hosted listener and the shared
listener and account-task shutdown deadline. These service construction paths can
open persistent state and start background work. [Hosted operator guide](hosted-services.md)

In 0.29.0, `HostedConfig.eligible_channels` and `HostedConfig.eligible_groups`
changed from `HashSet<String>` to `Option<HashSet<String>>`. Rust applications
constructing this DTO use `None` for unrestricted operator eligibility and
`Some(HashSet::new())` to deny all members of that category. Existing populated
sets become `Some(set)`. JSON omission corresponds to `None`. Explicit JSON
`null` is rejected. This changes the omission behavior of older hosted configurations.
Existing client grants keep their scope, and group capture requires a separate
owner recording selection. [Migration guide](hosted-services.md#start-the-processes)

### Recording keepalive compatibility

The standard workspace build supplies a [reviewed sender override](../vendor/grammers-mtsender/README.md).
The hosted API's `service` feature enables `telegram-core/recording-keepalive`.
External Cargo workspaces embedding the hosted service or explicitly enabling
that core feature must include the following patch in their **own root**
manifest. Adjust the relative path to the same connector checkout as the crates.
Cargo applies patches from the consuming workspace. Ordinary core and stdio
consumers can keep using the existing constructors without this feature.

```toml
[patch."https://codeberg.org/Lonami/grammers"]
grammers-mtsender = { path = "telegram-connector/vendor/grammers-mtsender" }
```

Rust literals for `telegram_api::service::GroupChangesConfig` now need
`keepalive_interval_seconds: 60` or `..Default::default()`. JSON callers may
omit the key. The new `TelegramClient::new_with_recording_control` constructor
accepts one `HomeKeepalive` per client. The API retains that control across
membership and recording changes. [Operator settings](hosted-services.md#recording-connection-keepalive)

## Charged operations and channel posts

`telegram_core::operations::AccountOperations` binds a client and limiter.
Reuse one facade and limiter for an account. Pass an `OperationContext` with
one absolute Tokio deadline and a cancellation token. Search, recent history
and batches return typed domain results. For a concrete `TelegramClient`,
`AccountOperations::history_range` fetches an authorized joined channel or
supergroup's history in descending message ID order. The caller admits the channel
to its local scope before calling. Empty ranges skip Telegram and each nonempty
attempt charges one token before any RPC.

`AccountOperations::list_groups` lists joined basic groups and supergroups in
SDK dialog order, charging each page under one history deadline. The same
SDK traversal serves `TelegramClient::joined_group_memberships_with_coverage`
for a verified owner with fresh list consent. An incomplete walk preserves
uncontradicted matches and leaves unproven memberships unknown. The typed
`peer_namespace` distinguishes overlapping numeric IDs. The concrete client
also exposes membership checks and Telegram update-position sampling for group
recording.

The core also owns charged channel metadata, directory queries, links,
transcription, media admission and sends. Local operations preserve
numeric and username references. Hosted reads use the verified joined
channel identity and hosted sends supply a final dispatch gate. Transport
adapters handle response framing, image delivery and private upload staging.

`AccountOperations::download_file_by_reference` and `download_joined_file`
return `telegram::types::OriginalMediaFile`. Keep its raw-memory lease with the
bytes while writing or processing them. Existing client implementations inherit
a default failure for the new `TelegramClientTrait::download_message_file` and
`JoinedMediaSource::joined_file` methods until they implement original downloads.
Exhaustive matches on the core `Error`, stdio `mcp::tools::types::contract::ErrorCode`,
and hosted `contracts::ErrorCode` must handle `NoDownloadableMedia`.

Open a streaming client with `TelegramClient::new_with_streams`, then construct
`AccountStreams` using the account's same client and limiter. Share a
`StreamBudget` across account readers to cap queued and in-flight encoded bytes.
Call `subscribe_channel_posts` with distinct broadcast channel IDs and a setup
context. The returned `ChannelSubscription` yields `ChannelEvent::Ready` with
per-channel heads, individual `Post` events and an `Interrupted` event when
available. Drop the subscription to unregister. For transports using
`next_queued`, retain the returned event until the write completes or is
abandoned so its queue reservation follows the bytes. Observe
`membership_lost()` while writing. Close the reader before closing or replacing
its Telegram sender. Reader failure requires a fresh client and sender once the
previous sender closes.

Durable observers passed to `AccountStreams::with_observer` can update their
recording selection using the defaulted `UpdateObserver::channel_updates` method.
The defaulted `started_at` and `observe_from` hooks provide the reader's
checkpoint and the starting position of a recovered difference. Existing
implementations can retain their `started` and `observe` methods. The hosted
journal uses these boundaries to exclude updates from periods without recording
consent. Stream-enabled clients leave journal checkpoint advancement to the
shared reader.

After an interruption or EOF, subscribe again and buffer live posts while
recovering history. Set `HistoryIdRange.after_id` to the last processed ID
(`None` for an initial load), `through_id` to the new captured head and
`before_id` to `None` for the first page. Skip channels with an empty head or
range. The lower bound is exclusive and the captured head is inclusive. Keep
both fixed while passing each `HistoryIdPage.next_before_id` as the next
exclusive `before_id`. Inspect `partial` and `timed_out` before advancing the
stored position. REST expresses the same interval in query parameters and
accepts `after_id=0` for an open lower bound. [Live and history recovery](hosted-services.md#consume-live-posts-and-recover-a-gap)

## UTC timestamp migration

Telegram message dates, search bounds, account observations, send results, and
MCP response timestamps now use `telegram_connector::UtcTimestamp` in Rust.
Construct it from a whole Unix second with `UtcTimestamp::from_unix_seconds`,
parse an RFC 3339 string with `str::parse`, or obtain the current value with
`UtcTimestamp::now`. The existing JSON date-time schema, UTC strings, and legacy
rendering of timestamps are preserved.

## Transitional compatibility paths

| Retained path | Reason and constraints |
| --- | --- |
| `telegram::client`, `telegram::trait_def` | Original client/trait paths, including binary imports. Prefer facade imports for new callers. The mock generated under `cfg(test)` is not an external library API. |
| `telegram::types::{account,entities,ids,media,names,params,stats,transcription}` | Existing nested domain paths, including pure `stats::compute_stats`. Prefer the `types` facade where it exposes the item; nested paths are retained. |
| `mcp::tools` and `tools::types::{requests,responses}` | All request/response exports and convenience reexports remain. The deliberate `pub use types::*` is a facade exception, not a general production-import prelude. Schema and wire coercion belong at this boundary. |
| `mcp::tools::types::serde_helpers` | `flexible_opt_enum`, `flexible_opt_int`, `flexible_i64`, `flexible_string`, `flexible_opt_string`, `flexible_opt_bool`; serde coercion failures remain boundary errors, not strict domain construction. |
| `mcp::tools::helpers` and helper reexports | `parse_channel_id`, `parse_message_id`, `dedupe_and_validate_ids`, `json_response`; pure helpers retain string errors. Dedupe preserves first-seen order, then checks cap, positive sign and message wire range. Empty input is left for tool validation. JSON serialization can fail for arbitrary caller serializers. |
| `mcp::tools::image` | `MAX_BASE64_LEN`, `ProcessedImage`, `process_image`; synchronous CPU pipeline, no RPC/charge. Never upscales; fitting JPEG passes through unchanged, other inputs become JPEG and bounded shrink attempts enforce the base64 cap. Decode/encode failure is `DownloadFailed`; source-limit rejection is `ImageLimitExceeded`; exhausted shrinking is `PayloadCapExceeded`. Async consumers own bounded blocking offload. |
| `telegram::converters` | `convert_peer_to_channel`, `convert_discovered_peer`, `convert_media_filter`, `convert_media_to_type`, `extract_audio_duration`, `extract_audio_info`, `extract_document_info`, `extract_poll_info`, `extract_video_info`, `select_size_candidate`, `size_candidates`. Pure helpers are coupled to pinned grammers/TL types; absence/unsupported metadata uses `Option` where specified. |
| `telegram::transcription::TranscriptionDeadline` | Required in the public client trait signature. `new` starts one absolute Tokio budget after validation/acquisition; copies do not renew it. Zero expires immediately before any production stage; `instant` is absolute and `timeout_secs` retains the requested diagnostic budget. Internal polling/guards stay private. |
| `telegram::timeout` | Retained empty public module. `with_timeout` remains crate-private; no general timeout helper is newly published. |

The `config` facade explicitly reexports its stable types; private `types`, `loading` and
`validation` siblings own representation, loading/CLI overrides and validation respectively.
Splitting inherent impls preserves all method paths. The crate-visible image floor remains
`config::MIN_IMAGE_BASE64_BYTES`. The default path resolver stays private to loading; `Config::selected_path` exposes
the effective explicit/environment/platform selection without opening it.

The stdio facade keeps configuration implementation, MCP fan-out and response
shaping, transport internals and Telegram/client implementation helpers outside
its supported surface. Core exposes some helpers under `#[doc(hidden)]` for
workspace use. Test-only helpers and mocks are outside the supported external API.

## Validated domain deserialization

`ChannelId`, `MessageId` and `UserId` deserialize positive JSON integers through their
existing constructors. `Username` validates nonempty Unicode alphanumeric/underscore
content and its 32-byte bound. `ChannelName` trims surrounding whitespace and rejects
blank names. Valid numeric/string JSON forms and public constructor paths are unchanged.
Rejecting previously accepted constructor-invalid values and normalizing channel-name
whitespace are intentional compatibility changes in the canonical-contract migration.
Flexible scalar coercion remains at the MCP request boundary.

## Errors, deadlines and partial results

The production client returns typed `Error`; the MCP boundary preserves established strings
and tool content. Configuration/application setup keep their contextual `anyhow` edge.
String payloads in `Error` are not a universal redaction mechanism; callers must exclude
secrets. Authentication discards arbitrary upstream payloads. No implicit retries are added.
Custom trait implementations own their own timeout/storage behavior: the generic server
does not impose production client RPC budgets on an arbitrary replacement implementation.

| Operation | Production bounds and failure/partial contract |
| --- | --- |
| Channel resolution/basic identity | Resolve/dialog stage budgets; invalid/missing references, RPC errors and stage timeouts fail. No join or membership mutation. |
| Full channel info | Basic resolution failures fail. Optional full-info (resolve budget) and newest-message peek (history budget) degrade to basic info on errors/timeouts. Non-channel peers skip channel-specific full-info. |
| Subscribed channels | One history budget for the entire dialog walk, even for small pages. `total` is the full count; failure discards the page rather than inventing a partial total. Last-message dates come from dialog envelopes without extra RPCs. |
| Public directory search | Search budget; empty query, timeout or API failure errors. `is_subscribed: false` is best effort because Telegram caps own-dialog matches. |
| Message search | Outer search timeout plus cooperative accumulation deadline. Cooperative expiry returns gathered messages with `timed_out/partial`; outer timeout or API failure errors. A deadline does not prove `has_more`. |
| History / specific message / message batch | Separate bounded resolution and history fetch stages. History has no cooperative search deadline. Deleted, absent or unrepresentable single messages error; batch slots go to `missing_ids`, preserving request order. Whole RPC/timeout failure errors. |
| Visual media | Production MCP uses one configured MediaDeadline across resolution, shared fetch, raw-capacity waits, transfers and processing; configured stage caps also apply. Reported and streamed byte caps both apply. Single failures error. Shared batch resolve/fetch failures error; subsequent timeout/missing/oversize failures remain ordered per-ID outcomes. Collected Rust consumers own retained raw memory. |
| Transcription | One explicit absolute deadline across resolution, validation, initial RPC and polling, plus internal stage bounds. Before any state, expiry errors; afterwards expiry or transient poll failure returns latest partial text. Telegram quota/Premium/length failures remain typed; transcription may consume upstream quota. |
| Batch channel resolution | One bounded dialog walk, then separately bounded unmatched username RPCs. Shared walk failure errors; missing, ambiguous and per-username RPC failures stay in ordered entries. |
| Stats | Bounded resolution/history sweep; cap returns `sample.complete = false`, timeout/API failure errors. Caller clamps days, and zero days is invalid. |
| Account refresh | Authorization and Premium use separate resolve budgets. Authorization failure preserves cached observations and errors. Premium failure retains the last observation and still returns status. Cached status is local and free. |

Pagination uses channel-scoped exclusive bounds (`after_id < id < before_id`); a message ID
is not globally unique. Global search rejects cursors. Multi-channel MCP calls preserve
per-channel cursors/errors. Message count/byte truncation proves a continuation only when
a qualifying message is known beyond the retained page; deadline partial metadata is a
separate signal. Albums describe only siblings present in the result window, not a claim
of whole-album completeness.

MCP input validation precedes account acquisition, and every RPC follows acquisition.
Protocol in-flight admission is independent and rejects overload before tool dispatch.
Fan-out charges every deduplicated channel attempted and never refunds failed channels.
Media batches refund every unproduced image after a successful shared fetch, potentially
the entire charge. A whole shared resolution/fetch failure instead retains at most one
token of the original charge; this is distinct from fan-out. The limiter trait's refund
is best effort and cannot reopen unavailable state. Direct client calls bypass account charging. MCP
message output and media base64 budgets remain distinct from input frame and download caps.

## Unavailable state and legacy information loss

Poisoned protected contents are never recovered/read. Atomic counters and independent
healthy locks remain useful. Prefer fallible/explicit observations for new consumers:

| API | Preferred explicit result | Legacy fallback retained |
| --- | --- | --- |
| `RateLimiter` / `RateLimiterTrait` | `try_available_tokens -> Result<f64, StateUnavailable>` | `available_tokens` returns conservative `0.0`, conflating exhaustion and unavailable. Trait default wraps the old getter; fallible external stores must override it. Production acquire fails closed, including zero cost. |
| `SessionMetrics` recording | `try_record_request`; `observe_response_written -> WriteObservation` with independent request/timestamp results | `record_request` discards correlation failure but advances the atomic count. `record_response_written` omits unavailable identity, conflating it with ordinary unmatched response. |
| `SessionMetrics` snapshots | `try_last_write_age_secs -> Result<Option<u64>, _>`; `try_abandoned_requests -> Result<Vec<_>, _>` | `last_write_age_secs` returns `None` on unavailable, conflating no writes with failure. `abandoned_requests` returns empty on unavailable. |
| `ResponseBuffer` | `try_push`, `try_snapshot -> ResponseSnapshot`, `try_len` | `push` refuses unavailable storage without a result; `last` returns empty, `len` zero, `is_empty` true. Those omit untrusted replay and conflate unavailable with empty. |

`WriteObservation.request` is `Ok(None)` for ordinary unmatched responses and `Err` for
unavailable correlation. Timestamp failure does not prevent independent correlation, or
vice versa. `ResponseSnapshot.responses` and `buffered` come from one lock acquisition.
Disabled replay is successfully empty; poisoned enabled replay returns the fixed typed
unavailable identity, including from the replay tool. Recovery excludes its own responses,
stubs oversized bodies, and omits binary blocks unless explicitly requested.

The S2 Rust compatibility changes remain intentional: `Error::Unavailable` is a new enum
variant; `StateUnavailable` and the explicit observation APIs are additive.
`RateLimiterStatus.tokens` changed from `f64` to `Option<f64>` and gained
`unavailable: Option<String>`; `StatusResponse` gained
`last_response_write_unavailable: Option<String>`. Downstream exhaustive matches and DTO
struct literals may need changes. Healthy token JSON remains numeric and new reasons are
omitted when absent. Unavailable tokens are null with a reason. Null last-write age without
a reason means before-first-write; with a reason it means unavailable. Rust compatibility
and healthy MCP wire compatibility must be reviewed separately.

## Side effects, examples and enforcement

`Config::load_from` selects the explicit path, otherwise `TELEGRAM_MCP_CONFIG`, otherwise
the platform default. Failure to read that selected path errors without fallback. It expands
`${VAR}` once without changing process environment and validates operational sub-configs
without authenticating. Parsing TOML directly supplies defaults but skips
expansion/validation. The loader discards TOML parser payloads and non-Unicode environment
values from every error chain, keeping safe position/variable identity; read paths may
appear in errors. `auth_credentials` intentionally exposes borrowed secret strings to the
caller, who must not log them. CLI overrides only mutate the in-memory session path.

`TelegramClient::new` creates directories, opens/migrates SQLite storage and spawns the sender
runner; it has no aggregate construction timeout and does not prompt. Low-level `client()`
and `session()` are upstream-coupled escape hatches that bypass connector wrappers.
Interactive auth waits for user input without a timer and can write terminal prompts/hints;
each login RPC has a resolve deadline. Keep setup separate from MCP stdout serving.
`logging::init` reads `RUST_LOG`, creates optional daily files and installs global tracing;
already-installed tracing is accepted. Native setup suppresses payload-bearing rmcp/grammers
diagnostics independently of RUST_LOG, including spawned workers; connector metadata logs
remain. Embedders that install their own subscriber own the corresponding payload filters.
Retention deletes only owned dated regular log files
by modification age, best effort, and leaves foreign files untouched.

The seven infallible server builders are inert and consume `self`; validate configuration
before applying them. They carry useful `must_use` messages. The added
`async with_media_artifacts(self, &MediaArtifactsConfig) -> Result<Self, Error>` consumes
the server and, when enabled, creates/verifies its private artifact root and process lock
and starts weakly owned cleanup. Initialization is asynchronous and fallible; disabled config
performs no filesystem initialization. `Result` already warns when discarded. Existing
builder names, signatures and return types remain unchanged. Established
fallible `ChannelId`, `MessageId`, `UserId`, `Username`, `ChannelName` and `TelegramClient`
`new` methods retain their names for compatibility; new fallible constructors prefer
`try_new`. Constructor validation is unchanged; the five wrappers' legacy derived
`Deserialize` now validates through constructors as described above.
No extra aliases or conversion traits were added without a caller need. Internal album/cursor
modes do not change the public request/domain boolean fields or response JSON.
`with_observability` creates a new empty replay buffer, so old cloned handles remain old;
metrics stay shared. Serving reserves stdout for MCP, owns protocol cleanup, and reports
setup, I/O, SDK/task and signal-trigger errors after cleanup. Shutdown has one drain budget;
started blocking CPU work cannot be force-aborted. Generic custom blocking/asynchronous
bootstrap handlers are outside the production guarantee. The precise contract, bootstrap
write stall guard and runtime/process ownership are in [stdio-runtime.md](stdio-runtime.md).

Crate rustdoc contains runnable domain and in-memory configuration examples and a compiled
generic composition function. Run `cargo run --offline --locked -p telegram-connector --example inert_server`
from the workspace root for an external-crate example that composes the inert builders with an example-local
inert trait implementation and reads status without RPCs, session files or credentials.
`offline_mcp_fixture` remains the separate protocol/process fixture. No fake client is added
to the production API. The old ignored `parse_channel_id` doctest now runs.

`missing_docs` is enabled on completed leaves: config, error, link, domain IDs/names and
observability buffer/metrics. It is intentionally not a blanket crate-wide deny. Existing
constructor names and existing builder signatures stay compatible. The optional artifact
feature adds `Config.media_artifacts`, defaulted request `delivery`, successful media
item `artifact`, and status artifact metadata; downstream Rust struct literals must supply
the new fields and exhaustive `Error` matches must cover `ArtifactTooLarge` and `ArtifactUnavailable`.
`MediaDelivery` and artifact configuration/status DTOs are public. `MediaArtifact` is
an internal canonical wire representation in the crate-private `media_contract` module,
not an externally importable DTO. Store representations also remain crate-private.
JSON defaults stay inline and omit absent handles.
See [media artifacts](media-artifacts.md) for store side effects, cleanup and protocol errors.
Cargo now enables `clippy::wildcard_imports`, `clippy::missing_errors_doc`, and
`clippy::return_self_not_must_use` across project targets; no blanket pedantic/restriction
group or per-function lint suppression is used. `must_use_candidate` remains advisory.
Project targets forbid unsafe code, including tests/examples under the all-target check;
dependency internals remain outside that policy. Retained `logging::cleanup_old_logs`
currently returns only `Ok`, skipping filesystem failures best effort; its `Result`
signature remains compatible and the error contract documents that fact.

`just check` and CI run warning-free
`RUSTDOCFLAGS="-D warnings" cargo doc --workspace --locked --no-deps` and
`cargo test --workspace --locked`, including doctests. `just check-docs` also
runs `cargo test --workspace --locked --doc`. Use `--offline` locally when
dependencies are cached. [Workspace acceptance evidence](validation/2026-11-20-workspace-services.md)


## Numeric channel resolution migration

Bare numeric channel references now scan the complete bounded dialog traversal and reject
matches across distinct basic-group/channel namespaces. Repeated observations of the same
typed identity are deduplicated, and user peers are excluded. This can fetch more dialog
pages than the previous first-match lookup, under the same resolve deadline and operation
charge. An unambiguous public username remains available where the target has one; private
colliding peers cannot be safely addressed by the existing bare-number language.

Channel now carries optional internal `peer_namespace` metadata, omitted from legacy JSON.
External Rust constructors/trait fixtures must populate it for namespace-aware resolution;
legacy deserialization leaves it unknown rather than inventing an identity. Error gains
MessageNotFound, ChannelNotFound, AmbiguousChannel and UnsupportedPeer variants. Existing
missing-message Display text remains compatible; typed classification is now precise.


## Canonical contract Rust changes

The intentional Task 7 migration preserves direct legacy tool method signatures, but adds
identity metadata to public domain/result structs and changes batch media and resolution
trait results. New `config::OutputFormat` and `ServerConfig.output_format` select wire mode;
new `with_output_format` is consuming and must-use. Domain/legacy serializers do not globally
switch numeric IDs to strings. The concrete canonical DTO boundary owns that conversion.
See [the contract migration](tool-contract.md#legacy-and-rust-compatibility) for exact fields,
trait changes, enum match implications and the remaining Task 8 stage boundary.


SearchParams now carries optional neutral channel_namespace metadata from an already-resolved
username. The existing search dialog pass uses it to distinguish same-number eligible peers;
bare numeric requests leave it None and fail closed. This is an intentional Rust struct-literal
addition, not a new MCP request field or identifier syntax. The shared selector covers direct
resolution, batch resolution and the search operation's own dialog loop under existing budgets.

## Task 8 media and recovery migration

`GetLastResponsesRequest` adds optional `recovery_keys`; canonical wire calls require explicit
selection. Other recovery-key arguments are wire-only and leave Rust request fields intact.
`LastResponsesResponse` adds internal keyed outcomes. New Error variants cover output,
recovery and decoded-image limits, affecting exhaustive downstream matches.

`MediaDownload` adds optional operational `lease`; `MediaBatch` adds optional `stream` and
`deadline`. External fixtures populate these fields (None for collected inert data). Consume
new lazy batches with `into_stream`, preserving the lease while bytes wait/process. Value
equality compares payload/metadata and ignores lease identity. `MediaDeadline::try_new` and
its `run` share one absolute budget; copies never renew it.

`TelegramClientTrait::download_messages_media_pipeline` has a collected compatibility default.
The production client overrides it with process-wide raw admission and an ordered window.
The established collected method remains available; the embedding caller owns retained raw
memory and must not infer the MCP pipeline guarantee for collected/cloned inputs. Custom
client implementations retain their own network/memory responsibility.

`TelegramConfig::validate_media_limits` rejects caps outside 1..=80 MiB. Production construction
also checks this cap before opening storage. Image processing rejects source dimensions over
8192, area over 8,388,608 pixels or decoded allocation over 64 MiB, with ImageLimitExceeded.
Status reports raw, processing, decoding, base64 and non-binary overhead limits separately.


## Opt-in sending API

`config::SendingConfig`, `sending::SendingRuntimeConfig`, `telegram::sending::SendDeadline`
and `telegram::types::sending` describe the new outgoing contract. The public client seam
adds defaulted `send_message(&SendText, SendDeadline) -> Result<SentMessage, SendFailure>`
and `send_media(&PreparedMediaSend, SendDeadline) -> Result<SentMessage, SendFailure>`;
read-only implementers remain source-compatible and refuse those operations by default.
Production overrides both. Direct Rust callers own write authorization and charging;
MCP dispatch/data operations independently enforce enablement and canonical output.

`McpServer::with_sending(self, SendingRuntimeConfig)` is an async fallible consuming
builder. Construct settings with `SendingRuntimeConfig::try_from_config(&config, &path)`
after CLI session overrides, supplying the actual selected config path. Disabled/text-only
settings create no outgoing storage; enabled media settings verify existing source roots
and a separate private empty staging root. Server clones share that store. `run_io` and
stdio serving close it under the original runtime drain deadline.

`StagedUpload`/`StagedReader` are opaque public seam types. There is no arbitrary-path
snapshot constructor. A snapshot exposes bounded submitted size/MIME/name facts and one
verified AsyncRead; owned filesystem jobs and completed buffers retain its lease. Public
`PreparedMediaSend` fields are revalidated before client RPCs. Uploads use temporary public
sender pools sharing the authenticated session, each supervised by an owned current-thread
runtime. Caller cancellation or the original operation deadline tears down the complete
vendor task set before admission releases, including stalled connection initialization. Final sends remain one-shot raw submissions on the
original pool, without changing read retry policy.

`SendFailure` is distinct from existing `Error`: unknown delivery fixes the category/state
and retryability, and all source chains are redacted. Its MCP conversion adds optional
`ToolError.delivery_state`, omitted for existing errors. No legacy string convenience
sending adapters are added. See [the operation guide](sending.md).

Rust compatibility notes: `Config.sending`, `TimeoutConfig.{send_secs,upload_send_secs}`,
`RateLimitConfig.{send_message_cost,send_media_cost}`, `StatusResponse.sending` and
`ToolError.delivery_state` add fields for Rust struct-literal consumers. New ErrorCode
variants require exhaustive-match updates. JSON config defaults preserve existing files;
existing legacy read output shapes remain supported. New strict wire DTOs live in
`mcp::tools::types::sending` and do not weaken strict domain identities. Send deadlines
start before staging, reject zero/clock overflow and never renew on stage changes;
`TranscriptionDeadline` retains its existing compatibility contract.
