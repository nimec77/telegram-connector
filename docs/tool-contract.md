# Versioned tool output and migration

Since version 0.23.0, the stdio connector defaults to `[server] output_format = "json_v1"`.
Both MCP 2026-07-28 and the 2025-11-25 handshake support this output mode. Search
requests choose `format = "full" | "compact"` independently. Clients that parse
the historical stdio text can select `output_format = "legacy"` with either protocol.
See the [0.23.0 changelog](../CHANGELOG.md#0230---2026-10-31) for the default-output
and Rust API migration.

The hosted gateway uses MCP 2026-07-28 over Streamable HTTP and derives its catalog
from the OAuth token's scopes and the originating client's current grant. Its tool
results carry canonical structured JSON with matching text fallback. Hosted media may
include caller-scoped resource links, and live posts use the API's event stream.
The tool details below describe stdio. See the [hosted service contract](hosted-services.md)
for hosted inputs, permissions, media retrieval and errors.

## Envelope and errors

In canonical mode, the sixteen default stdio tools and the two optional sending
tools return one versioned JSON object in `structuredContent` and the same JSON
value in the first text content block. Success has required
`{"schema_version":"1","data":{...},"error":null}`; failure has required
`{"schema_version":"1","data":null,"error":{"code":"invalid_input","message":"...",
"retryable":false}}`. The version is a string, and exactly one of data/error is non-null.
Tool failures set MCP `isError:true`; successful partial batches set it false and retain
per-item failures in data. Each advertised outputSchema is the complete JSON Schema
2020-12 success/error union, including locally resolvable definitions.

Error codes are stable snake_case: invalid_input, rate_limited, timeout, unauthenticated,
unavailable, message_not_found, channel_not_found, ambiguous_channel, unsupported_peer,
unsupported_platform, desktop_open_failed, internal_error, all_channels_failed,
telegram_error, download_failed, no_visual_media, no_downloadable_media, media_too_large, payload_cap_reached,
premium_required, transcription_failed, voice_too_long, not_transcribable, response_too_large, duplicate_recovery_key,
recovery_capacity_reached, response_pending and response_unavailable. A rate-limit
error includes integer retry_after_seconds and is retryable; read timeouts are retryable.
Write errors add optional `delivery_state: "not_sent" | "unknown"`, omitted by existing
tools. Post-dispatch uncertainty is `delivery_unknown`, never a generic retryable timeout. Other
categories conservatively report false, without claiming arbitrary provider failures are
transient. Sending additionally uses sending_disabled, recipient_not_found, recipient_mismatch,
send_forbidden, invalid_reply_target, upload_source_invalid, unsupported_media, upload_failed,
send_capacity_reached and delivery_unknown. No application-level resend occurs. Canonical messages omit raw provider/auth/download
payloads. Typed argument decoding reports safe validation errors without exposing parser values.

Valid argument objects with missing required or invalid typed fields produce tool errors.
Missing/null arguments behave as an empty object: optional-only requests may succeed,
required-field requests fail. Non-object arguments, malformed call envelopes and unknown
tools remain JSON-RPC errors. Existing read scalar coercions and unknown-field acceptance remain
at the request boundary; new writes reject unknown fields at every object/variant level.
Known disabled send names refuse with a safe canonical sending_disabled/not_sent error.
See [sending](sending.md) for send-tool discovery, strict recipients, local media inputs
and typed receipts. Legacy reads remain supported; enabling legacy writes is invalid. Uncorrelated protocol errors retain the SDK’s permitted omitted id.

## IDs, dates and partial data

Channel/user IDs are positive decimal strings; message IDs, reply IDs, album message IDs
and channel cursors remain integers. IDs are never recursively rewritten by JSON key name.
Message data carries channel_id even in compact mode and a neutral peer_namespace
(user/chat/channel); bare numbers are not globally unique. Full results retain distinct
same-number namespaces. Compact headers that would conflate identities or conflicting
name/username observations return ambiguous_channel in both modes. Full output avoids
header hoisting; an unambiguous public username can identify an eligible channel when
available. Neither workaround makes a private ambiguous bare ID globally unique.

Numeric resolution excludes user peers, deduplicates repeated typed identities and scans
the entire bounded dialog traversal before accepting a match. Different eligible namespaces
with the same bare number fail closed. This may read more pages than the old first-match
lookup, under the same resolve deadline and account charge. No extra resolution RPC is
performed merely to fill output IDs. Search retains a username-resolved namespace through
SearchParams and applies it to the existing dialog traversal; numeric-only requests remain
unqualified. An incomplete search dialog traversal keeps the existing deadline partial
semantics and never starts message fetches from a provisional identity. Source identity remains available for all-missing
message batches and all-failed media batches.

Unscoped `search_messages` searches Telegram's available global index for the
authenticated account, which may include private conversations, groups and channels.
It does not guarantee exhaustive coverage of every accessible or public peer. Scoped
search retains subscribed-dialog eligibility. Only single-channel `channel_id` searches
support message-ID cursors; global and `channel_ids` results never include one. Global
pagination continues nonempty slices regardless of low IDs, short pages or absent
`next_rate`, using the actual last raw message for offsets. Empty pages and terminal
unsliced responses establish exhaustion. `has_more` requires a qualifying result refused
by limit/budget; an exact-limit page alone does not establish it. Page/raw counters include
actual fetched pages, including a terminal empty round trip.

Channel `is_subscribed` remains a conservative boolean: `true` means current positive
membership evidence (a dialog, public-search `my_results`, or authoritative username
response flags). `false` includes unknown membership, all minimal username observations
(including creator flags), left/deactivated peers, and forbidden observations. Public discovery
alone does not establish membership. Basic/full info and unmatched username batch
resolution use the same policy; full-info enrichment failures preserve the basic result.
No additional membership RPC or dialog traversal is performed to fill this field.

Dates serialize as RFC3339 UTC. Unknown counts and nullable base fields remain null;
optional enrichment fields are omitted when absent. Envelope data/error keys are always
present. Optional retry_after_seconds is omitted. Successful media entries carry an image
index; failed entries never do. Search retains partial/timed_out metadata, per-channel
errors, the absence of global/fan-out message cursors, text truncation and album metadata.
Transcription includes its resolved channel/namespace/message identity and preserves partial
text. Unavailable status observations remain explicit degraded data; unavailable replay or
corrupt stored JSON is a tool failure, not an empty/nullable success.

| Tool | Canonical data |
| --- | --- |
| check_mcp_status | Connection/cache observations, rates, media limits, counters and UTC session time |
| get_subscribed_channels, search_public_channels | channels, returned, nullable total/has_more |
| get_channel_info | Typed channel data |
| generate_message_link | Resolved channel identity, integer message_id and links |
| open_message_in_telegram | Successful launch result; real launch failure is a tool error |
| search_messages, get_recent_messages | Messages, headers, pagination/query metadata and typed channel errors |
| get_message_by_link | One message with explicit channel association |
| get_last_responses | Typed diagnostic entries with UTC dates and opaque stored JSON-RPC payloads |
| get_message_media, get_messages_media_batch | Ordered items plus requested/returned/failed and base64-budget summary |
| download_message_file | Resolved source, message ID, attachment type, MIME type, optional display filename, byte count, expiry and requested handles |
| transcribe_voice_message | Resolved identity, text, partial flag, media type and optional duration |
| get_messages_batch | Resolved source, messages, typed missing entries and optional omitted IDs |
| resolve_channels | Ordered identifier/channel-or-error outcomes and counts |
| get_channel_stats | String channel_id, numeric statistics and UTC sample bounds |

For the two preview tools, the first block is the JSON envelope. Image blocks and requested resource links follow.
`content_index` is a zero-based index into the actual MCP content array, so the first image
is index 1. JSON contains metadata
only; base64 occurs once in standard image blocks. Request order and every-ID accounting
remain intact. Existing no-image/shared-failure refund behavior and cancellation charging are
preserved. The two shared image CPU permits and nonblocking token-bound progress are reused.
Both media requests add defaulted `delivery`: `inline`, `resource`, `file`, or
`resource_and_file`. Non-inline canonical successes add `items[].artifact` describing
a processed JPEG, expiry and only requested resource/path handles. Each resource link
follows its image, with `resource_content_index` pointing into the actual content array.
All modes retain previews and per-item errors. Legacy output refuses non-inline delivery
before charging or RPCs. Enabled stores expose empty resource discovery and bounded
cache-only reads, with modern private cache hints and safe protocol error discriminators.
The separate canonical `download_message_file` tool returns metadata in the first
block, followed by a resource link when requested. Open `data.file_path` for a local
export or use `resources/read` with `data.resource_uri` for the original file bytes.
Successful original-file handles and their resource blobs are omitted from replay,
including when `include_binary` is true. [Media artifact configuration and limits](media-artifacts.md)

Desktop launch is bounded by ten seconds and tested with a fake launcher, not the real app.
Its annotation declares side effects; transcription is not advertised as harmless/idempotent
because it may consume Telegram quota. Other tools accurately advertise read-only behavior.

## Legacy and Rust compatibility

Legacy mode retains historical JSON text shapes, numeric legacy domain IDs and image/text
pair ordering; its tool metadata has no output schema or conflicting structured content.
Desktop execution failure retains historical success:false data in legacy mode. Correctness
fixes still apply: constructor-invalid domain deserialization, ambiguous numeric resolution,
invalid local references, corrupt replay and conflicting compact attribution are rejected.

Public direct McpServer tool methods remain legacy convenience adapters regardless of the
configured wire mode. The registered *_wire entrypoints use typed operations directly;
there is no stringify/parse conversion between the two modes. `with_output_format` rebuilds
instance metadata in both directions. Explicit ServerConfig controls serving; default
run_stdio preserves the builder’s mode. Other existing constructors/builders remain.

Intentional Rust API changes: Message/Channel and response headers retain optional internal
peer_namespace (excluded from legacy JSON); ChannelIdentity carries the known namespace;
SearchParams adds optional channel_namespace metadata from prior username resolution;
MessageBatch and MediaDownload carry resolved channel/namespace; media batches return an
outer MediaBatch with ordered outcomes; TranscriptionOutcome carries source/message IDs.
Resolution trait results use ChannelResolution<Error>, and typed SearchResponse/related DTOs
support generic per-item errors while retaining String defaults for legacy readers. The
ordinary From<SearchResult> path remains available. External trait implementations and
struct-literal fixtures must populate truthful identity metadata; absent identity is never
invented for canonical output. New Error variants affect exhaustive matches. Domain ID/name
Deserialize now delegates to the original constructors, preserving valid JSON types while
rejecting invalid values and normalizing channel-name whitespace. See [Rust API](rust-api.md).

## Serialized budgets and targeted recovery

Search/history (including fan-out) and message batches count the full serialized JSON-RPC
response, including identity metadata and the duplicated structured JSON/text fallback,
against `[limits] response_byte_budget` (default 40,000). Trimming preserves request order,
oldest-first removal, continuation metadata and the one-message floor. The floor permits
one oversized message only when metadata itself fits; metadata overflow returns
`response_too_large`. This accounting can return fewer messages than earlier releases.

Media uses independent per-image/batch base64 limits and a separate 65,536-byte cap on
serialized non-binary overhead. Exceeding it returns a small error, no images, and refunds
all no-image charges. Image data appears once in image blocks, outside JSON metadata.

Sending preflights complete worst-case receipt/error serialization against the real
request ID and protocol identity before account charging or RPCs. Upload bytes are
streamed from private local snapshots, outside the response/image binary budgets.
A lost/cancelled/missing recovery entry never establishes that a send did not happen;
there is no persisted outgoing queue or cross-restart idempotency guarantee.

Every tool except `get_last_responses` accepts an optional wire-only `recovery_key` of
1–128 printable ASCII characters. Use unique random keys. A key is reserved before
dispatch; duplicate pending/retained keys fail without account charges or Telegram RPCs.
Canonical recovery requires `recovery_keys: ["your-key"]` and returns only those selections,
in selection order. Pending keys return per-key `response_pending`; missing, expired,
evicted, cancelled or restarted results return `response_unavailable`. Key errors are data
inside a successful recovery call. Results are retained for up to ten minutes after
completion in the current process, subject to capacity eviction. Oversized payloads
remain explicit stubs with the original wire size.
All pending slots reject new reservations rather than evicting active work. Cancellation
makes its slot unavailable and evictable. Recovery responses are never retained.

Keys prevent accidental selection mistakes; they provide no authenticated isolation. Calls
without keys have no targeted guarantee. Unfiltered last-N remains available in legacy
wire mode and through the direct Rust diagnostic adapter. Binary is omitted from replay
by default, including `resources/read` blobs and embedded binary resources;
`include_binary:true` requests retained bytes explicitly. The diagnostic ring
and keyed reservations are each bounded by `[observability] response_buffer_size`, and each
stored payload uses `max_buffered_payload_bytes` plus fixed omission-stub overhead.
Shared `recovery_key` fields are advertised at the wire schema boundary, preserving direct
Rust request literals. `GetLastResponsesRequest` adds optional `recovery_keys`.

Production MCP media uses a lazy ordered pipeline with four process-wide raw slots sharing
80 MiB. Its configured download timeout is one deadline through resolution, fetch, capacity
waits, transfers and CPU work. Started workers retain raw and processing permits until exit,
even when their request is cancelled. Deadline partial batches keep completed images and
refund unsuccessful IDs. Source images are limited to 8192 pixels per side, 8,388,608 pixels
and a 64 MiB decoder allowance. The decoder allowance is not a process RSS bound: resize,
encoded output, allocator and codec overhead remain separate. Status exposes each limit.

Rust consumers may use `download_messages_media_pipeline` and `MediaBatch::into_stream`.
The existing collected batch method retains its signature and behavior; its caller owns
retained raw memory. MediaDownload adds optional `lease`; MediaBatch adds optional `stream`
and `deadline`. External struct-literal fixtures supply None for these fields. Production
consumers move leases with bytes into blocking work, rather than cloning retained inputs.
`MediaDownload` value equality ignores operational lease identity. The new trait method has
a compatibility default for third-party clients, which retain responsibility for I/O/memory
bounds. That pipeline migration required no dependency or lockfile update. The optional
artifact feature separately declares already-locked `getrandom` directly; see the
[dependency disposition](dependency-status.md#media-artifact-dependency-addendum).

On macOS, storage opens create new directories at 0700 and establish database/sidecar mode
0600 before SQLite can write credentials. Symlinks, hardlinks and nonregular entries are
refused. Canonical ancestry must be owned by the current user or root and exclude unprotected
group/other writes; root-owned sticky temporary ancestors are allowed above a session parent with no group/other writes. Access-granting directory
ACLs are rejected and file ACLs are cleared. Existing directory modes/ACLs are preserved.
Ownership/ACL utilities use captured output and bounded execution. Disposable tests cover
these cases and valid DB/WAL/SHM files; no real session was inspected or changed. Windows
ACL behavior remains unverified. Keyed recovery's historical written_at field records result
completion before delivery, while legacy diagnostic entries record observed stdout writes.

See [macOS validation](validation/2026-11-01-task8.md) for measured results and limitations.
The [artifact validation report](validation/2026-11-01-media-artifacts.md) covers
optional resource and file delivery.

## Validator dependency

The stdio crate uses jsonschema 0.61.2 as a dev dependency with default features
disabled. Tests build Draft202012 validators with explicit format checks and offline
reference handling. See the [workspace dependency inventory](dependency-status.md#final-workspace-dependency-check--2026-11-20)
for the current locked graph.

### Original validator adoption

Task 7 used jsonschema 0.60.2 (MIT, declared MSRV 1.85). That lock update added 37
package identities, left existing resolutions in place and retained the grammers
revision used at the time.

At adoption, fancy-regex 0.19.2 required bit-set 0.8, which required bit-vec 0.8.
Fraction 0.17, num 0.4 and num-rational 0.4 required num-bigint 0.4. Ahash 0.8,
jsonschema 0.60, jsonschema-value 0.60 and referencing 0.60 required getrandom 0.3.
Ahash 0.8 also required zerocopy 0.8. The highest declared MSRV among additions
was 1.87, supported by the selected nightly. Package-specific license declarations
covered borrow-or-share 0.2.4 (MIT-0) and foldhash 0.2.0 (Zlib). The root license
remained unassigned. See the [dated dependency snapshot](dependency-status.md#historical-migration--2026-10-31).
