# Recording keepalives — offline acceptance, 27 December 2026

Tested `12bcfd6e2958736e6ffcf6b4a901fda05b453013` against the merged
`v0.36.0` baseline on macOS arm64 with `nightly-2026-12-09`. This work
leaves the published binaries and VPS1 unchanged. The released v0.36.0
binary rejects the new key. See the [restart and rollback procedure](../hosted-services.md#recording-connection-keepalive).

## Changes

| Area | Files and behavior |
| --- | --- |
| Hosted configuration | `crates/telegram-api/src/main.rs`, `service/group_changes.rs`, `service/accounts.rs` and `service/group_capture.rs` validate 5–60 seconds and use one home-connection controller while confirmed recordings exist. |
| Observability | API `service.rs`, `service/diagnostics.rs`, `service/diagnostics/connection.rs` and `service/group_journal/timing.rs` count socket activity, Telegram errors and actual HTTP 429 responses through the opt-in bounded queue. [Counters](../group-capture-timing.md#connection-and-http-counters) |
| Client | `crates/telegram-core/src/telegram/client.rs` and its `lifecycle.rs` and `reader_session.rs` preserve the checkpoint-aware session wrapper and existing constructors. [Embedding notes](../rust-api.md#recording-keepalive-compatibility) |
| Distribution | Workspace, API and core manifests, root lockfile, [vendor source and licenses](../../vendor/grammers-mtsender/README.md), `dependency-policy.json`, `scripts/check_dependency_policy.py`, `scripts/build_socket_timing.py` and `scripts/probes/grammers-socket-timing.patch` keep the ordinary and optional diagnostic builds aligned. |
| Regression coverage | Both crates' `tests/recording_keepalive.rs`, API body, capture and diagnostics tests, core session tests and Python policy and probe fixtures. |
| Guides | Changelog, hosted services, capture timing, maintenance, project memory and Rust API compatibility. |

The Codeberg HEAD query returned HTTP 429. The patch uses the cached,
immutable `e61cf8585e1e9969ab81eda9fb4725a1500e2d86` tree. Only the sender
is vendored. It remains an external licensed package with a checked source
digest. A fresh Git export resolved four workspace members and one copy
of each of the eight grammers packages. The lockfile changes the sender
source and adds the already pinned transport to the core's test graph.
There are no version or database schema changes.

## Evidence

- `CARGO_NET_OFFLINE=true just check` passed formatting, all-target Clippy,
  1,487 tests with 18 ignored entries, and warning-free documentation.
  Counts exclude the nested filtered child-process run.
- Eight sender loopback tests exercised actual sockets under paused time,
  including first and subsequent pings, independent accounts and secondary
  DCs, unsolicited updates, cancellation, reconnects, RPC classification
  and a delayed write. The encoded disconnect delay remained 75 seconds.
- Hosted tests exercised invalid configuration redaction, multiple groups,
  start, stop, membership loss and rejoin, replacement clients, queue drops,
  and admission 429s. Existing journal, grant and send tests passed.
- `just security` passed fresh audit, cargo-deny and the full 435-package
  external metadata check. 35 dependency policy tests, 19 release tests,
  five timing tool tests and 62 browser controller tests passed.
- Separate locked offline release builds of all four members passed. The
  production gateway excluded the stateful API, Telegram SDK, SQLite, core
  and stdio connector. All three local macOS archives passed the packaging
  smoke tests with the upstream notices. External Cargo checks covered plain
  core and stdio consumers and a hosted consumer with the root patch.
- The optional socket timing build passed 13 reader and 102 group tests.
  Its temporary upstream manifests emitted Cargo lint-inheritance and
  redundant-homepage warnings. The normal workspace gate was clean.

Review exposed a stalled-write burst, lost reconnect attribution on client
replacement and a missing patch in separate Cargo roots. Regression checks
reproduced these issues before the fixes. A ping now rearms on complete
frame write. Reconnect markers are bounded to 512 per process and can lose
dormant entries under heavy churn. Standalone core and stdio builds do not
require the extension.

No live Telegram, Linux or deployment tests ran. Offline timing cannot
predict message latency, bandwidth or rate limits on the VPS. Check both
recordings and their cursor progress during any separately approved rollout.
