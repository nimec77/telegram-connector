# Direct Telegram authentication acceptance — 2026-12-27

This is offline macOS arm64 evidence for the connector branch based on
`9984f660632262f3bf12cd2d5630f97ad966e7a4` (v0.37.0). The implementation
commits are `b3ad1a0` (Telegram client), `2913294` (browser), `85cf201`
(hosted API and storage) and `8b3f7a9` (binary tests). The release version
and production settings have not changed.

## Checks

The Rust toolchain was `nightly-2026-12-09`. All Cargo runs used the locked
graph and offline resolution after caching the new MIT-licensed, dependency-free
`qrcodegen` 1.8.0 renderer. It is optional under the API service feature.
The Codeberg pins and local sender patch are unchanged.

| Command | Result |
| --- | --- |
| `cargo test --locked --offline -p telegram-api --features service` | 203 library tests passed, one optional Lean case ignored. Integration binaries passed 3 lifecycle, 4 mode, 2 keepalive and 2 handoff cases. Two lifecycle helpers run through parent tests. |
| `cargo test --locked --offline -p telegram-core --lib personal_group_send` | 11 passed |
| `cargo test --locked --offline -p telegram-mcp-http --test mcp_http` | 14 passed, one subprocess entry point exercised by its parent |
| `node --test crates/telegram-api/tests/account_*.cjs` | 72 passed on Node 26.15.1 |
| `cargo test --locked --offline -p telegram-api --features service --test auth_modes` | 4 passed |
| `cargo test --locked --offline -p telegram-api --features service --test telegram_handoff` | 2 passed |
| `cargo test --locked --offline -p telegram-api --lib telegram_auth::tests` | 15 passed against a real Rust router with simulated Telegram I/O |
| `python3 docs/fixtures/telegram-auth/loopback.py` | 7 passed on Python 3.14.11. One simulated publication, one recovery lookup, five simulated logouts |
| `python3 docs/fixtures/group-sends/loopback.py` | 1 passed |
| `CARGO_NET_OFFLINE=true just check` | Formatting, all-target Clippy with warnings denied, 1,540 Rust test and doctest passes, 18 ignored entries, warning-free rustdoc |
| `cargo build --locked --offline --release -p telegram-api --features service` | Passed |
| `cargo build --locked --offline --release -p telegram-mcp-http` | Passed |
| `cargo tree --locked --offline -p telegram-mcp-http -e normal,build,features --prefix none` | No API service feature, grammers, SQLite, libSQL, QR renderer, telegram-core or stdio connector |
| `python3 scripts/check_dependency_policy.py --offline` | Passed for 436 external packages |
| `git diff --check` | Passed |

The total counts successful test harness entries, including subprocesses.
Ignored entries cover isolated child entry points, optional Lean conformance,
manual performance measurements and two test-helper documentation examples.
A YAML parse checked duplicate keys, local references, 53 paths and 60 unique
operations. All nine native-only paths resolved. Sample request and result
field names agree with the [consumer fixtures](../fixtures/telegram-auth/README.md).

## Comparison with v0.37.0

A temporary Git archive of the base revision ran the offline locked workspace
tests and the Node account suite. All 1,488 passing Rust harness entries and 62
passing controller tests appeared in the branch results, compared by test name
and multiplicity. Both Rust runs had 18 ignored entries. The branch added 52
passing Rust results and 10 passing browser cases. The existing tests cover
OIDC discovery and authentication, challenges, headers, scopes, owner grants,
delegation, both MCP catalogs, journal cursors and recording keepalives.
The stdio and gateway source trees, vendor patch, scripts and packaging
workflows have no changes against the baseline. Release builds here cover
the local hosted binaries only. No cross-platform archives were published.

## What was exercised

- An isolated production binary omitted OIDC variables, opened a fresh direct
  root and served requests with zero connections to the counting issuer socket.
  The legacy binary path required its secret and attempted discovery against a
  deliberately failing loopback TLS peer. Neither failure selected direct mode.
- Signed OIDC and delegated tokens, raw IDs, forged launch data, cookies on
  writer requests, wrong PKCE, wrong client, expired proofs, stale generations,
  positional consent and a different account scanning a connection QR were
  refused. Racing code exchanges yielded one success. Refresh replay revoked
  the winning family. Login and handoff subprocess output with `RUST_LOG=trace`
  was checked for sensitive sentinels. The fixture uses mocked Telegram I/O.
- A disposable headless Chrome profile loaded the account assets against a
  numeric loopback fake with the page CSP. A scripted QR selection sent the
  expected Origin, secure cookie and CSRF header without a referrer. Node
  controller tests exercised the other UI transitions. Telegram transport
  tests supplied scripted responses for QR update, expiry, DC migration,
  phone delivery and optional two-step verification.
- A verified temporary login can finish identity-only without retaining an
  active session. Repeat proof keeps a valid generation. Explicit replacement
  first retires the invalid generation and removes its grant. Cancellation
  after authorization preserves logout material. Retry scheduling survives
  restart, respects flood waits and ends at the 24-hour limit. Browser logout,
  app disconnect and unlink are independent.
- The independent review led to regression tests for account change, named
  consent fields, anonymous page limits, in-flight capacity, login charging,
  failed startup, logout scheduling, redaction and stale completion after
  unlink. Revocation before enqueue blocked submission. Losing the response
  after submission left one dispatch across restart and status lookup.

## Consumer handoff and limits

Use the [disabled setup and rollback guide](../hosted-services.md#direct-telegram-authentication)
and the [OpenAPI contract](../../crates/telegram-api/openapi/v1.yaml).
Inspect the contract changes with
`git diff 9984f66 HEAD -- crates/telegram-api/openapi/v1.yaml`.
Retain the existing website role checks, Mini App launch verification, per-user
credential isolation and independent observer checks for personal authorship.

No live Telegram login, QR scan, phone delivery, Telegram Devices revocation,
real group membership, publication, production TLS proxy, hosted issuer, TaxMax
website or Mini App was exercised. Real-device single-phone acceptance is open.
Linux validation is owner-managed. No release, deployment, session migration,
provider administration or external group activity occurred. Any later login
requires separate authorization and an approved account. Any later publication
also requires explicit approval and an exact designated project supergroup.
