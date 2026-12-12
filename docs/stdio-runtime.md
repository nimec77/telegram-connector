# Stdio runtime contract

The `telegram-mcp` stdio binary supports MCP 2026-07-28 and the legacy 2025-11-25
handshake. Modern clients can send `tools/list` or `tools/call` as their first
request. Each modern request supplies `protocolVersion` and `clientCapabilities`
in `params._meta` under the `io.modelcontextprotocol/` prefix. Client identity is
optional and scoped to the request. Legacy clients send `initialize` with
2025-11-25, followed by `notifications/initialized`.

The stdio runtime uses crates.io rmcp 3.13.0 with default features disabled.
[SDK dependency](dependency-status.md#published-rmcp-sdk)

The separately deployed `telegram-mcp-http` gateway uses only the 2026-07-28
Streamable HTTP binding. See the [hosted MCP client guide](hosted-services.md#hosted-mcp-client).

Modern complete tools/list results identify the server in result metadata. Tool
lists retain one-hour/private caching hints; discovery uses zero/private hints.
Optional extensions, elicitation and changing tool lists remain unadvertised.
Resources are advertised only when [media artifacts](media-artifacts.md) are enabled.
The opt-in resource read handler retrieves cached processed JPEGs; resource and template
listings remain empty. Disabled resources are unavailable. Prompt handlers and their
empty listings retain the SDK defaults.

## Limits and errors

The `[server]` settings apply to the production and injectable I/O paths:

| Setting | Default | Accepted range |
| --- | --- | --- |
| max_request_bytes | 1048576 | 1..=16777216 |
| max_in_flight_requests | 16 | 1..=1024 |
| shutdown_timeout_seconds | 5 | 0..=3600 |

Input size includes the frame's newline. Oversized frames are discarded through
that newline and return -32600; later valid frames can still be processed. This
limit does not constrain output images or recovery responses. Invalid JSON returns
-32700; malformed envelopes return -32600 with a readable valid ID when possible.
When an ID cannot be read, the error response omits the `id` key, following the dated
[MCP 2026-07-28 error contract](https://modelcontextprotocol.io/specification/2026-07-28/basic#error-responses)
and [MCP 2025-11-25 error contract](https://modelcontextprotocol.io/specification/2025-11-25/basic#error-responses).
The SDK encoding is retained; generic non-MCP clients requiring explicit `id: null`
are outside these supported dated contracts.
Unknown methods return -32601. Unknown tools, unissued `tools/list` cursors, and
malformed `tools/call` envelope fields return -32602. Omit unused optional call
fields such as `arguments`, `inputResponses`, and `requestState`. Typed tool
argument failures on valid argument objects become `isError:true` tool results
with the configured canonical or legacy output. The application output format is
independent of protocol negotiation. See the [output contract](tool-contract.md).

Admission is nonwaiting. An overload or draining rejection returns application
code 1001 before tool dispatch or account token acquisition. Numeric and string
request IDs have distinct accounting identities. Up to 16 protocol-error writes
can wait behind stdout backpressure, so cancellations remain readable; exceeding
that error queue closes the connection with a transport error. Admission state and the protocol-error write queue have finite bounds.

## Cancellation, progress and shutdown

Cancellation drops the operation future and releases its accounting without
counting a delivered response. Progress requires the caller's token and reports
strictly increasing phase counts using static messages without message/media
content. Progress makes one nonblocking enqueue attempt into the SDK’s bounded peer queue;
saturated queues drop optional updates without spending the application deadline. Direct Rust tool-method calls have
no wire progress context. Queued results/progress are suppressed after cancellation,
and completion closes the notification gate before releasing the writer. A frame
whose bytes have already started writing is committed and finishes if cancellation
races; clients must handle that protocol-defined delivery race. Only transport
shutdown interrupts a partially written frame, after which the connection ends.

An owned 8 KiB reader pump detects physical EOF independently of SDK bootstrap
writes when it can drain the input. A full bounded buffer can hide EOF behind unread
bytes, so bootstrap response writes also have a separate stall limit of
`max(1 second, shutdown_timeout_seconds)`, including writer-lock wait. On expiry the
runtime closes the connection, cancels pending operations and joins the input pump.
This startup resource limit applies even if EOF has not yet been observed; it does
not enlarge the input buffer or replace SDK negotiation. EOF starts one absolute configured drain deadline;
complete frames already buffered remain admissible until consumed EOF. OS signals
close admission immediately without restarting an existing EOF deadline.
Accepted operations and output writes may finish within it. Idle shutdown is
immediate. Deadline expiry cancels remaining operation futures and pending writes;
SDK cleanup and the input-pump task are awaited. Signal registration and transport failures propagate after
cleanup. The fixed 100 ms shutdown sleep is gone.

Image processing runs off the async executor with two process-wide permits.
A permit stays inside each started blocking closure until it finishes, even if its
request is cancelled. Cancellation stops scheduling further work; it cannot forcibly
abort a started CPU job. The CLI explicitly owns Tokio and releases the runtime after
protocol cleanup without indefinitely waiting for a platform blocking stdin read.
Library embedders must likewise own their runtime/process termination policy.

Bootstrap discover/initialize handlers must remain local and nonblocking. The
production handlers perform no Telegram RPCs. Custom asynchronous bootstrap
extensions are not a supported runtime guarantee: retaining the SDK bootstrap
protects legacy negotiation and request isolation instead of duplicating them.
The input pump and bootstrap write-stall guard cover actual product bootstrap
output blocked at EOF, including input larger than the pump capacity. A zero-grace
configuration still initializes normally; observed EOF/signals cancel immediately,
but detecting a blocked bootstrap with hidden EOF can take up to one second.

## Custom handler request identity

Each admitted operation has an immutable internal SDK identity; the adapter restores
external request IDs and progress tokens on the wire and in recovery payloads.
Ordinary tool handlers receive the external `RequestContext.id`.

The product does not advertise subscriptions. For custom `subscriptions/listen`
handlers using the injectable runtime, `SubscriptionContext` retains the internal
SDK lifecycle identity in its request context ID. The SDK constructs that
context internally and uses the ID for subscription acknowledgements and sink correlation.
Retrieve the external ID through the public, nonserialized extension instead:

```rust,ignore
context.request_context().extensions
    .get::<rmcp::service::OriginatingRequestId>()
    .map(|id| &id.0)
```

The adapter translates subscription wire fields and suppresses cancelled queued
notifications, preserving external identity across reused IDs.

## Offline verification and probe

[The stdio protocol tests](../crates/telegram-connector/src/mcp/tests/protocol_stdio.rs)
and sibling files drive raw NDJSON through the same runtime, framing and instrumentation
as production. They use mocks or test-only protocol handlers, never Telegram credentials.
The extra handlers used to verify MRTR and subscriptions do not change advertised
production capabilities.

The `offline_mcp_fixture` example exposes deterministic echo/wait tools by default
and shares production runtime/signal handling. With `--typed-tools` or
`--legacy-typed-tools`, it runs the connector routes with an inert Telegram client.
It reads no Telegram configuration or session.

```sh
cargo build --locked --offline -p telegram-connector --example offline_mcp_fixture
python3 scripts/test_stdio_process.py target/debug/examples/offline_mcp_fixture
python3 scripts/test_mcp_probe.py target/debug/examples/offline_mcp_fixture
```

The process check leaves stdin open during idle and pending SIGTERM shutdown, which
reproduces Tokio's macOS blocking-stdin lifecycle issue. This check uses POSIX signals.
Local agent checks run on macOS; Linux validation is owner-managed if needed, and Windows
runtime behavior remains unverified. See the [validation policy](memory.md#key-decisions).

`mcp_probe.py --protocol modern BINARY CALLS_JSON` sends discovery and per-request
metadata. Add `--skip-discovery` to exercise direct modern calls. `--protocol legacy`
uses the explicit 2025-11-25 handshake. Response reads and child cleanup are bounded;
stray stdout fails verification. A real connector binary still requires its usual
authenticated session, and real tool calls spend their normal account rate tokens.
