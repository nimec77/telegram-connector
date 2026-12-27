# Telegram MCP Connector

Telegram MCP Connector provides account-scoped Telegram reads, previews and
opt-in text and media sending over MTProto. Run `telegram-mcp` locally over
stdio, or deploy the hosted HTTPS API and HTTP MCP gateway. The hosted API
also streams live channel posts over SSE.

Current package version: [0.37.0](CHANGELOG.md#0370---2026-12-27).

[Download a binary](https://github.com/nimec77/telegram-connector/releases) ·
[Choose your platform](#installation) · [Build from source](#build-from-source)

The stdio connector supports MCP **2026-07-28** and **2025-11-25**. The HTTP
gateway supports MCP **2026-07-28**. Stdio tools default to versioned JSON
with advertised output schemas and support historical text output through
`output_format = "legacy"`. The HTTP gateway returns canonical responses and
advertises tools according to the caller's current grants. [Output contract](docs/tool-contract.md)

## Features

- **Opt-in sending** — plain text, photos, audio, prepared voice notes and videos to
  channels/groups, private chats and Saved Messages, with bounded local upload roots
  and explicit delivery outcomes; see the [sending guide](docs/sending.md)

- **Real-time Telegram access** over MTProto — search the account’s available global index, one
  subscribed channel, or a fan-out of up to 20 subscribed channels
- **Recent history by time window** (no search query needed), with media-type filtering,
  date ranges, album collapsing, and drift-free pagination cursors
- **Media retrieval** — get JPEG previews or download the full video, audio recording,
  voice note, or document attached to a message. [Original file downloads](docs/media-artifacts.md#download-an-original-file)
- **Voice transcription** via Telegram's server-side API (requires Telegram Premium;
  `check_mcp_status` reports `data.premium` when the cached observation is known)
- **Channel tools** — subscribed-channel listing, public directory search, batch identifier
  resolution, per-channel posting/engagement stats
- **Deep linking** — `https://t.me` / `tg://` links, plus opening messages directly in
  Telegram Desktop (macOS)
- **Built-in token-bucket rate limiter**, secure credential handling (`secrecy`), and daily
  rotated file logging

## Architecture

| Package | Location | Responsibility |
| --- | --- | --- |
| `telegram-connector` | [crates/telegram-connector](crates/telegram-connector) | Builds the local `telegram-mcp` stdio binary and exports the `telegram_connector` Rust library. |
| `telegram-core` | [crates/telegram-core](crates/telegram-core) | Owns Telegram sessions, account operations, charging and native channel updates for stdio and the hosted API. |
| `telegram-api` | [crates/telegram-api](crates/telegram-api) | Links hosted accounts and serves scoped HTTPS operations, media and live SSE. |
| `telegram-mcp-http` | [crates/telegram-mcp-http](crates/telegram-mcp-http) | Serves remote MCP at `/mcp` and delegates operations to the hosted API. |

All four packages live under `crates/` and share one lockfile at the virtual
workspace root. The stdio crate is the default Cargo member.
[Workspace specification](docs/workspace-specification.md) · [Supported Rust API](docs/rust-api.md)

## Prerequisites

- **Rust** — only for source builds. `rust-toolchain.toml` pins nightly-2026-12-09 with rustfmt and clippy
- **Telegram account** with phone number, and API credentials from https://my.telegram.org
- **Telegram Desktop** — only for the `open_message_in_telegram` tool (macOS only)

## Installation

Open [GitHub Releases](https://github.com/nimec77/telegram-connector/releases).
For local use with Codex or another MCP client, download **`telegram-mcp`**.
For a [hosted deployment](docs/hosted-services.md), download **`telegram-api`**
and **`telegram-mcp-http`** from the same release. Each program has its own
`.tar.gz` archive. If a version has no binary assets, [build from source](#build-from-source).

Run `uname -sm` in a native terminal to pick the filename ending.

| System | `uname -sm` | Archive ending |
| --- | --- | --- |
| macOS on Apple Silicon | `Darwin arm64` | `-macos-arm64.tar.gz` |
| Linux on Intel or AMD | `Linux x86_64` | `-linux-x86_64.tar.gz` |

The [v0.33.6 release](https://github.com/nimec77/telegram-connector/releases/tag/v0.33.6)
also includes Intel Mac (`macos-x86_64`) and ARM64 Linux (`linux-arm64`)
downloads. For newer versions on those systems, [build from source](#build-from-source).

The build hosts use macOS 15 and Ubuntu 22.04 (glibc). Older systems and
musl distributions such as Alpine are unverified. The macOS builds lack
Developer ID signing and notarization. If your Mac blocks the download,
use the source build or follow your organization's software policy.

Download `SHA256SUMS` from the same release. In the download directory, set
`archive` to the exact filename you downloaded. Run the checksum command for
your system and compare the full digest with that filename's entry in `SHA256SUMS`.

```sh
archive=telegram-mcp-vX.Y.Z-macos-arm64.tar.gz
shasum -a 256 "$archive"    # macOS
sha256sum "$archive"       # Linux
```

Only continue if the digest matches. For the local connector, extract and
check the program without credentials.

```sh
tar -xzf "$archive"
cd "${archive%.tar.gz}"
./telegram-mcp --help
```

Move the extracted directory to a permanent location and follow
[Configuration](#configuration) and [Authenticate](#authenticate).
Use the absolute path to the extracted binary in your MCP client.

### Build from source

Build the local stdio connector from a tagged checkout.

```bash
git clone --branch v0.37.0 --single-branch https://github.com/nimec77/telegram-connector.git
cd telegram-connector
cargo build --locked --release -p telegram-connector  # target/release/telegram-mcp
```

For a Cargo-managed installation, run this from the repository root.

```bash
cargo install --locked --path crates/telegram-connector
```

Get API credentials at https://my.telegram.org → "API development tools" → create an
application → note `api_id` and `api_hash`.

### Configuration

Configuration is resolved from `--config <FILE>`, then `TELEGRAM_MCP_CONFIG`, then the
platform default below. Session and log defaults use the same platform directory;
a custom config-file path does not move them. See [config.example.toml](config.example.toml)
for all settings. Explicit TOML paths are used as written: use an absolute path or
`${HOME}` expansion rather than `~`.

| Platform | Config path |
|----------|-------------|
| Linux | `~/.config/telegram-connector/config.toml` |
| macOS | `~/Library/Application Support/telegram-connector/config.toml` |
| Windows | `%APPDATA%\telegram-connector\config\config.toml` |

```toml
[telegram]
api_id = 12345678
api_hash = "your_api_hash_here"
phone_number = "+1234567890"
# session_file = "/absolute/path/to/session.bin"

[search]
# deadline_seconds = 20          # Wall-clock budget for a search accumulation loop (1–3600).
                                 # On expiry the search returns what it has, with
                                 # query_metadata.timed_out/partial set — never an error.

[rate_limiting]
# max_tokens = 60
# refill_rate = 2.0                # Tokens per second; must be > 0.
# media_download_cost = 3        # Token cost for a single media download.

[limits]
# response_byte_budget = 40000           # Byte cap per message-stream response; over-budget
                                         # pages drop trailing messages and set has_more.
# media_batch_max_total_bytes = 8388608  # Cap (8 MiB) on a media batch's total base64 image
                                         # payload; images are downscaled progressively.

[logging]
# level = "info"                 # trace, debug, info, warn, error
# format = "compact"             # compact, pretty, json
# file_enabled = true            # File logging: always JSON, daily rotation
# file_path = "/absolute/path/to/logs/"
# max_log_days = 7

[server]
# output_format = "json_v1"       # Default; use "legacy" for historical text responses.
# shutdown_timeout_seconds = 5
# max_request_bytes = 1048576     # Incoming frame cap, including its newline.
# max_in_flight_requests = 16     # Nonwaiting admission, including pending stdout writes.
```

Configuration string values support `${NAME}` environment expansion, including basic,
literal and multiline TOML strings: `api_hash = "${TELEGRAM_API_HASH}"`. TOML escapes
are decoded first; inserted quotes, backslashes, newlines and TOML-looking text remain
exact string data. Replacement values are never expanded recursively. Comments, keys
and table names are not expanded. Bare whole placeholders in string or unknown fields
also remain string data: environment values supply final data, without extra TOML quotes.

For numeric and boolean settings, a whole placeholder is converted to the destination
type: `api_id = "${TELEGRAM_API_ID}"` and `api_id = ${TELEGRAM_API_ID}` both work.
The replacement must be one valid TOML scalar of the right type and range, without
comments or trailing assignments. Credentials and paths remain strings even when their
values contain only digits; ordinary quoted numeric literals are not coerced. These rules
correct earlier source-text substitution that could interpret replacement data as TOML,
expand inline comments or keys, and unquote numeric-looking strings. Missing variables
and invalid configuration report original source locations without exposing values.
`api_id` is always required; `api_hash` and `phone_number` are required for `--setup`
and can be omitted when serving with an authenticated session.

### Authenticate

From the extracted local connector directory, run the command below.
For a source build, substitute `./target/release/telegram-mcp` from the
repository root. For a Cargo install, use `telegram-mcp` on your PATH.

```bash
./telegram-mcp --setup
```

Connects to Telegram, sends a verification code to your Telegram app, prompts for it (and
your 2FA cloud password if enabled), then saves the session for future runs.

## Usage

Start the server (communicates via JSON-RPC over stdio):

```bash
./telegram-mcp
```

```
Options:
  -s, --setup                Run interactive setup to authenticate
      --session-file <FILE>  Path to session file (overrides config)
  -c, --config <FILE>        Path to configuration file
  -h, --help                 Print help
  -V, --version              Print version
```

### Connect Codex

After authenticating with `--setup`, merge this table into `~/.codex/config.toml`,
replacing both paths with absolute paths:

```toml
[mcp_servers.telegram]
command = "/absolute/path/to/telegram-mcp"
args = ["--config", "/absolute/path/to/telegram-connector-config.toml"]
startup_timeout_sec = 120
tool_timeout_sec = 180
```

Restart the Codex session and check `/mcp` for the active server. Startup allows
one `resolve_secs` budget each for authorization and best-effort Premium lookup
(up to 60 seconds with defaults), plus bounded optional media-root setup; the
120-second startup budget leaves headroom. The 180-second tool timeout covers media
sending and transcription totals of up to 120 seconds with default limits.
See [the configuration example](.codex/config.toml.example) and
[Codex development guide](docs/codex.md) for CLI registration, project setup,
and recommended tools. These settings follow the
[official Codex MCP documentation](https://learn.chatgpt.com/docs/extend/mcp?surface=cli).

Other MCP clients can launch the same binary with the same `--config` argument
over stdio using their own MCP configuration format.

## MCP Tools

This catalog describes the local stdio connector. See the operator guide for the grant-filtered hosted MCP catalog. [Hosted services](docs/hosted-services.md)

Required parameters are marked `*`. Tool schemas are self-describing over MCP; this table
summarizes the default `json_v1` output. Legacy mode retains historical text shapes.
There are 16 default tools. In canonical mode, enabling the private artifact store adds
`download_message_file`. Enabling sending adds two send tools.

| Tool | Purpose | Key parameters |
|------|---------|----------------|
| `check_mcp_status` | Report cached authorization/Premium observations, live rate-limiter token budget/costs, and configured media limits; performs no Telegram RPCs. | (none) |
| `get_subscribed_channels` | List subscribed channels with genuine `total` and `has_more`; one token per call, with a total history timeout. | `limit`, `offset` |
| `get_channel_info` | Get details for one channel; `include_full` adds `description`/`member_count`/`last_message_date`. Both paths cost 1 token total. | `channel_identifier`*, `include_full` |
| `generate_message_link` | Build shareable `https://t.me/...` and `tg://` links for a message (public vs. members-only `t.me/c/...` forms). | `channel_id`*, `message_id`*, `include_tg_protocol` |
| `open_message_in_telegram` | Open a message directly in Telegram Desktop (macOS only; errors elsewhere). | `channel_id`*, `message_id`*, `use_tg_protocol` |
| `search_messages` | Search messages globally, in one channel, or fanned out over up to 20 channels, with time windows and media-type filtering. | `query` (required unless `media_filter` set), `channel_id`, `channel_ids`, `hours_back`, `limit`, `media_filter`, `from_date`, `to_date`, `collapse_albums`, `before_id`, `after_id`, `max_text_length`, `format` (`full`/`compact`) |
| `get_recent_messages` | Fetch recent channel history by time window without a query (history iteration, not search); same response shape as `search_messages`. | `channel_id` (required unless `channel_ids` set), `channel_ids`, `hours_back`, `limit`, `media_filter`, `from_date`, `to_date`, `collapse_albums`, `before_id`, `after_id`, `max_text_length`, `format` |
| `get_message_by_link` | Resolve a t.me message link straight to the full message object (costs 1 token). | `link`* (`https://t.me/username/12345`, `https://t.me/c/channel_id/12345`, `t.me/username/12345`) |
| `get_last_responses` | Recover only explicit caller keys in json_v1; last-N remains a legacy diagnostic. Images are omitted unless requested. No Telegram RPCs. | `recovery_keys` (required in json_v1), `n` (legacy), `include_binary` |
| `get_message_media` | Return a message's photo (or video thumbnail) as an MCP image content block (JPEG, downscaled) plus a JSON metadata text block. | `channel_id`*, `message_id`*, `max_dimension` (longest side px, clamped 64–2048), `delivery` (see [media artifacts](docs/media-artifacts.md)) |
| `download_message_file` (opt-in) | Download one original attachment. Returns file metadata and a private MCP resource link or local file path. | `channel_id`*, `message_id`*, `delivery` (default `resource`, also `file` or `resource_and_file`) |
| `get_messages_media_batch` | Fetch photos/thumbnails for up to 10 messages from one channel in one call; returns a JSON envelope followed by indexed image blocks (legacy mode retains image/metadata pairs). | `channel_id`*, `message_ids`* (1–10, deduped), `max_dimension`, `delivery` |
| `transcribe_voice_message` | Transcribe a voice message or video note via Telegram's server-side API (requires Telegram Premium; costs 5 tokens by default). | `channel_id`*, `message_id`*, `timeout_seconds` (default cap 120; configurable in `[transcription]`) |
| `search_public_channels` | Search Telegram's public directory (`contacts.search`) for channels/groups beyond your subscriptions. | `query`*, `limit` |
| `get_messages_batch` | Fetch up to 50 specific messages from one channel in one RPC — the designated path to re-fetch full untruncated text. | `channel_id`*, `message_ids`* (1–50, deduped), `max_text_length` |
| `resolve_channels` | Batch-resolve up to 20 identifiers (numeric ID, `@username`, or exact subscribed-chat title) to full channel entities, with per-entry errors. | `identifiers`* (1–20) |
| `get_channel_stats` | Posting-rate and engagement summary (posts/day, median views, media/album share) over a bounded recent-history sample. | `channel_id`*, `days_back` (max 30; sweep also capped at 500 messages) |
| `send_message` (opt-in) | Immediately send plain text as the authenticated account; typed sent/not-sent/unknown outcome. | `recipient`*, `text`*, `silent`, `link_preview`, reply/topic IDs, `recovery_key` |
| `send_media` (opt-in) | Stream one prepared local image/audio/voice/video snapshot and caption; no arbitrary paths or URL fetch. | `recipient`*, `source`*, `media`*, `caption`, `silent`, reply/topic IDs, `recovery_key` |

Every tool except `get_last_responses` also accepts the optional wire-only `recovery_key`.

See [sending](docs/sending.md) for enablement, qualified recipients, metadata, limits
and safe recovery after uncertain delivery.

### Behavior notes

- **Tool output migration:** canonical tools use a versioned JSON envelope in
  `structuredContent` and matching text: `schema_version: "1"`, with exactly one of
  `data` or `error` non-null. Channel/user IDs are decimal strings; message IDs remain
  integers. Tool errors carry stable codes and set `isError: true`; partial successes
  retain per-item errors. Set `[server] output_format = "legacy"` to retain historical
  text shapes. This setting is independent of MCP protocol negotiation. See the
  [contract and migration guide](docs/tool-contract.md) for schemas, media indices,
  compatibility changes, serialized budgets and keyed recovery.
- **Channel identity:** bare numeric IDs that match distinct eligible Telegram peer
  namespaces fail with `ambiguous_channel`. Use an unambiguous public username where
  available. Numeric lookup scans the bounded dialog traversal before accepting a match.
- **Rate-limit costs:** search/history/channel-list/info/link calls cost 1 token; media
  downloads default 3; transcription defaults 5. `check_mcp_status` and
  `get_last_responses` are free. Local validation precedes acquisition. Channel-info
  resolution and optional full enrichment share one operation charge.
- **Account observations:** status reads cached authorization/Premium values. Startup
  refreshes them using bounded RPCs; authorization transport failures are errors and
  preserve prior observations. Premium lookup failure is nonfatal and preserves its last
  successful value. Status omits `premium` if no observation is available.
  Transcription refreshes an unknown Premium
  cache only after acquiring its operation charge; a cached non-Premium result rejects
  without charge. Attempted account RPCs are not refunded.
- **Transcription deadline:** `timeout_seconds` is one total budget after token
  acquisition, including cold account lookup, peer resolution, message validation,
  the initial transcription RPC, sleeps and polls. Configured RPC caps still apply.
  Expiry before the first transcription state returns a timeout error; after a state
  exists, it returns the latest text with `partial: true`. Completions at or after
  expiry cannot replace that partial. Cancellation stops scheduling further RPCs.
- **Channel listing:** `limit` defaults to 20 and accepts 1–500. One `history_secs` budget
  covers the entire dialog walk across all pages; timeout returns an error.
- **Fan-out token cost:** `channel_ids` fan-out atomically acquires one token per deduped
  channel; `get_messages_media_batch` acquires `media_download_cost × ids` up front and
  refunds ids that produced no image (whole-call failure refunds all but 1 token).
- **Global search scope:** omitting both `channel_id` and `channel_ids` searches
  Telegram’s available global index for the authenticated account. Results may include
  private conversations, groups and channels; this does not guarantee an exhaustive
  search of every accessible or public peer. Single-channel eligibility is unchanged.
- **Pagination:** single-channel responses with more data carry
  `next_cursor: {"before_id": ...}` — pass it back as `before_id` for drift-free older
  pages; global search reports `has_more` without a cursor; cursors are rejected in
  `channel_ids` scope.
- **Media ordering:** in `json_v1`, the JSON envelope is content block 0; images follow.
  Successful items reference their actual zero-based `content_index` (the first image
  is 1); failed items have no image index. Legacy mode retains image/metadata pairs
  followed by the batch summary.
- **Runtime bounds:** incoming frames default to 1 MiB and at most 16 requests are
  admitted without waiting. These limits are separate from account tokens and output
  budgets. Cancellation, optional token-bound progress, and bounded EOF/signal shutdown
  are described in the [stdio runtime guide](docs/stdio-runtime.md).
- **Byte budgets:** search/history and message batches count the complete serialized
  JSON-RPC response, including the structured envelope and matching JSON fallback, against
  `[limits] response_byte_budget` (default 40 000). Oldest messages are dropped with honest
  pagination; batches list existing budget-dropped IDs in `omitted_ids`. One oversized
  message survives when metadata fits; metadata-only overflow returns `response_too_large`.
  Media has independent base64 limits and a 65 536-byte non-binary overhead cap.
- **Targeted recovery:** supply a unique `recovery_key` (1–128 printable ASCII characters)
  before a recoverable call, then select it with `get_last_responses.recovery_keys`. Keys
  expire ten minutes after completion, capacity eviction or restart. Pending/unavailable
  results are explicit. Keys prevent accidental mixing and provide no authentication.
- **Media memory and deadlines:** production MCP shares four raw-buffer slots and an
  80 MiB raw reservation allowance across calls, plus two image workers. The configured
  download timeout covers setup, queues, transfer and processing. Source images must fit
  8192 pixels per side, 8 388 608 pixels total and a 64 MiB decoder allowance. Decode/resize
  and allocator memory are separate from raw admission; see status and the validation report.
- **Session files on macOS:** newly created session directories use 0700; the database,
  WAL/SHM and journal use 0600. Session/sidecar symlinks, hardlinks, nonregular files and
  unprotected writable or untrusted canonical ancestors are refused before SQLite opens
  them. Root-owned sticky temporary ancestors are allowed above a session parent with
  no group/other writes. Access-granting directory ACLs are rejected; session-file ACLs
  are cleared. Existing directory modes/ACLs are preserved.
- **Partial results:** `search_messages` sets `query_metadata.timed_out`/`partial` (never an
  error) when `[search] deadline_seconds` expires; a deadline-truncated result does not set
  `has_more`.
- **Text truncation:** texts longer than `max_text_length` (default 2000) are cut with
  `text_truncated: true` + `text_full_length`; refetch via `get_messages_batch` with a large
  `max_text_length`.
- **Multi-channel fan-out:** up to 20 channels, 4 concurrent, merged newest-first and
  truncated to `limit`; per-channel failures land in `channel_errors` and only an
  all-channel failure errors the call.
- **Album collapsing (default on):** `limit` counts posts, not raw messages; the `album`
  object describes only siblings present in the result set, so filters/windows can leave
  partial or invisible albums.
- **Free enrichment everywhere:** `forwarded_from`, `link` permalinks, reactions, and
  video/audio/document/poll metadata are derived with no extra API calls, identically across
  all message-returning tools.
- **Unsubscribed channels:** `search_public_channels` results are only reachable by their
  public `@username` — numeric-id follow-up requires joining first, and username-less
  results can't be drilled into at all.

## Troubleshooting

- **"Session expired"** — run `--setup` with the same `--config` and any
  `--session-file` override used by the server so authentication targets the right session.
- **"Invalid phone number format"** — use international format with country code
  (`+1234567890`).
- **"2FA password required"** — enter the Telegram *cloud* password at the setup prompt, not
  a local passcode.
- **"Failed to connect to Telegram"** — check internet, verify `api_id`/`api_hash`, or wait
  out a Telegram outage.
- **"Rate limited"** — wait the reported `retry_after_seconds`, reduce request frequency, or
  raise `refill_rate` in config.
- **Server not responding** — confirm the binary is running (`ps aux | grep telegram-mcp`),
  verify stdio isn't blocked, check the logs.
- **"Config file not found"** — put `config.toml` in the platform config dir (see table
  above), or pass `--config` / set `TELEGRAM_MCP_CONFIG`.
- **Tool not found** — verify the tool name, restart the MCP client after config changes,
  and check `/mcp` in Codex.

## Hosted services

The default hosted mode uses OIDC. A separate API instance can offer
[direct Telegram sign-in](docs/hosted-services.md#direct-telegram-authentication)
for a website and its restricted personal writer. It needs a fresh private root
and no external issuer. Sending stays off by default. Try the
[offline consumer fixture](docs/fixtures/telegram-auth/README.md) without credentials.

For OIDC, run `telegram-api` and `telegram-mcp-http` as separate services. The API
owns the hosted sessions, account grants and live channel feed. The gateway
exchanges caller credentials for scoped API access. The operator guide
covers issuer registration, private storage, TLS termination, upload quotas
and reconnect recovery. [Hosted operator guide](docs/hosted-services.md)

Open **Conversations** on `/account` to search joined groups and channels by name,
review browser and application access, and read messages. Basic groups show text
from their retained recordings. Supergroups and broadcast channels support Telegram history. Operator allowlists are optional. Before upgrading from
0.28.0, review the [configuration and recording migration](docs/hosted-services.md#start-the-processes).

Use the [binary downloads](#installation) or build each service from source.

```bash
cargo build --locked --release -p telegram-api
cargo build --locked --release -p telegram-mcp-http
```

## Development

```bash
just check          # formatting, all-target Clippy, tests/doctests and warning-free docs
cargo test --workspace --locked # offline fixtures and mocks
```

Use `just` to list recipes. With cached dependencies, add `--offline` to Cargo commands.
Local agent validation runs on macOS; Linux setup and validation are owner-managed if
needed. Existing CI retains its configured Linux/macOS matrix.

Start Codex in the repository to load [AGENTS.md](AGENTS.md) and discover the repository
skills in `.agents/skills/`.

## Documentation

| Guide | Contents |
| --- | --- |
| [Hosted services](docs/hosted-services.md) / [OpenAPI](crates/telegram-api/openapi/v1.yaml) | Hosted setup, owner-managed access, channel history, group recording and live SSE |
| [Workspace acceptance](docs/validation/2026-11-20-workspace-services.md) | Integration evidence and installation checks |
| [Hosted account acceptance](docs/validation/2026-11-26-hosted-account.md) | Browser workflows, recording migration, and 0.29.0 validation |
| [Hosted grant verification](docs/formal-verification.md) | Optional Lean proofs and offline comparison with Rust |
| [Output contract and migration](docs/tool-contract.md) | JSON envelopes, schemas, typed errors, IDs, media ordering and legacy mode |
| [Sending](docs/sending.md) | Opt-in text/media, local upload roots, exact destinations, delivery truth and recovery |
| [Stdio runtime](docs/stdio-runtime.md) | Protocol negotiation, admission, cancellation, progress, shutdown and offline probes |
| [Codex development](docs/codex.md) | Repository workflow, client setup and the version-bump skill |
| [Rust manual](docs/rust-style.md) / [API inventory](docs/rust-api.md) | Coding rules, supported interfaces and Rust compatibility changes |
| [Maintenance](docs/maintenance.md) / [dependency snapshot](docs/dependency-status.md) | Toolchain, configured CI/security checks and dependency policy |
| [Final acceptance](docs/validation/2026-11-01-final-acceptance.md) | Evidence for all ten completed roadmap tasks and validation limits |
| [Media artifacts and DeepSeek Harness](docs/media-artifacts.md) | Optional cached resources/file export, setup, lifetime and client prerequisites |
| [Project memory](docs/memory.md) | Current state and durable implementation decisions |
