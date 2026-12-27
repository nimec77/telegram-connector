# Personal supergroup sending — offline acceptance, 27 December 2026

**Scope.** Connector-only changes on `feat/personal-group-sends`, starting at
`78c64c2c5db394474e9fc4968f84e77ab6dcfcdc`. The tested implementation and
consumer fixtures are at `b4608541829c5eb23211cefc274260e4f3ff721a`. This evidence was written afterward.
All four packages remain at 0.35.0. No service was upgraded, no remote branch
was updated and no Telegram message was sent.

**Environment.** macOS 27.3.1 arm64, `nightly-2026-12-09`, rustc
1.102.0-nightly (3839a756d), Cargo 1.102.0-nightly (17f7fa48a), Node
26.15.1 and Python 3.14.11. Locked grammers revision
`e61cf8585e1e9969ab81eda9fb4725a1500e2d86`, libSQL 0.10.0 and
rmcp 3.13.0. The only lockfile change is the API's direct use of the
already locked HMAC 0.13.0 under its service feature.

## Verification

The baseline passed one hosted send test and 33 core tests matching `send_`.
All checks below used cached dependencies, temporary private roots, disposable
identity keys and synthetic Telegram responses.

| Check | Observed result |
| --- | --- |
| `cargo test --locked --offline -p telegram-api --features service --lib service::sends::tests` | Existing generic text/media and final-gate test passed |
| `cargo test --locked --offline -p telegram-core --lib send_` | 44 passed |
| `cargo test --locked --offline -p telegram-api --features service` | 158 library and 3 lifecycle tests passed, 3 ignored entries |
| `cargo test --locked --offline -p telegram-mcp-http --test mcp_http` | 14 passed, 1 ignored process entry |
| `node --test crates/telegram-api/tests/account_*.cjs` | 62 passed |
| `CARGO_NET_OFFLINE=true just check` | Formatting, all-target Clippy with warnings denied, workspace tests and warning-free rustdoc passed |
| Separate locked offline release builds | `telegram-api --features service` and `telegram-mcp-http` passed |
| `cargo tree --locked --offline -p telegram-mcp-http -e normal,build,features --prefix none` | API identity and schemas only. No API service, grammers, libSQL, SQLite, core or stdio connector |
| `python3 docs/fixtures/group-sends/loopback.py` | Nine consumer scenarios passed with a local synthetic issuer |
| OpenAPI and Git | Parsed YAML, resolved local references, compared fixtures, checked both error variants and ran `git diff --check` against the baseline |

The workspace gate recorded **1,467 passed, 0 failed and 18 ignored**. These
totals exclude nested child-process output to avoid counting the same lifecycle
fixture twice. The API, core and stdio libraries passed 158,
555 and 718 tests respectively. Integration, example and documentation tests
also passed. Ignore markers include explicitly invoked subprocess fixtures.

## Safety properties exercised

- Signed direct API tokens were checked for audience, expiry, delegation,
  caller, mixed scope and cookie exclusion. An existing broad grant and bearer
  did not unlock ordinary routes for the restricted client. The gateway rejected
  the scope for listing and invocation. No tools were added.
- A disposable schema 3 account database retained the old grants and
  recording choices through schema 4 migration. Reader-only startup stayed at
  schema 3. Owner tests covered separate consent, revision races, excluded
  groups, stale forms, mismatched identities, restart and relink.
- Personal sends passed through the hosted registry, limiter, membership checks
  and final authorization gate with simulated Telegram I/O. Tests
  covered explicit self, non-forum membership, exact replies, wrong peer or
  sender, ambiguous acknowledgements and conservative refusal handling.
  The cold path covered exhausted account slots and no-charge replay. Successful
  fixtures used seeded clients. These checks provide no live startup latency data.
- Revocation or unlink before the gate prevented submission. A grant change
  after enqueue hid the receipt while preserving the stored outcome. Shutdown,
  deadline, expiry and connection loss were exercised on both sides. A lost
  HTTP response followed by duplicate POST, GET and restart yielded one counted
  first poll. Recording revision and the independent observer page stayed unchanged.
- Storage tests exercised quotas, operation freshness, exact-input conflicts,
  clock rollback, lost keys, failed dispatch markers and finalization, process
  restart at each boundary and bounded pruning. A trace-level environment run
  of the 28 group-send API tests emitted no sentinel draft, bearer, cookie,
  loopback address or test group reference in captured output. This covers the
  test process only. External proxies and deployed logging remain untested.

## Failures corrected during development

A large generated Telegram future overflowed the debug test thread stack.
Boxing it reduced the measured completion future from 237,888 to 5,576 bytes.
Tests then passed at default stack size. A failed marker transaction initially
returned a conflict and stranded a reservation. Finalization now consults
the durable state before classifying that interruption. One intermediate
test process exited on SIGKILL for an undetermined reason. Isolated and full reruns passed.

Independent review of `b3a27b5` identified duplicate replay under worker
saturation or unrelated consent changes and an incomplete HTTP 401 schema.
Regression checks reproduced both issues. The corrected implementation
reserves capacity only for fresh operations and documents both credential
and stored refusal bodies. Further checks reject positional JSON arrays
for both write routes and exercise cold account capacity. The final fixes
were verified by tests and the workspace gate.

## Limits and handoff

The feature defaults off. A listed client is restricted even while suspended.
A writer needs a separate stable secret and an exclusive encrypted root.
The pilot permits 20 supergroups per registration, 4,096 UTF-16 units and a
16 KiB JSON body. New operation IDs allow 120 seconds of age and 30 seconds
of future skew. Terminal evidence lasts 24 hours. The defaults are 500 rows
per generation and 50,000 per instance, with at most 500 pruned per pass.
The default request deadline is 30 seconds. Worker finalization can use 30
additional seconds within the shared shutdown policy. At most one application
dispatch assumes one preserved ledger and a trustworthy clock.

[Operator instructions](../hosted-services.md#personal-supergroup-writer) ·
[OpenAPI](../../crates/telegram-api/openapi/v1.yaml) ·
[Machine-readable examples](../fixtures/group-sends/contract.json) ·
[Consumer check](../fixtures/group-sends/README.md)

To extract the API changes, run the following from the connector root.

```sh
git diff 78c64c2 b4608541829c5eb23211cefc274260e4f3ff721a -- crates/telegram-api/openapi/v1.yaml
```

**Live acceptance remains separate.** No Linux validation, production OAuth,
real Telegram peer checks, client integration, ride recognition or deployment
was attempted. A separately authorized test would need two personal accounts,
a separate read-only observer and a project-owned non-forum supergroup. Verify
one root, two exact replies, observed authors and parents, deduplication after
loss, revocation and relink. Keep external pilot groups out of acceptance.
