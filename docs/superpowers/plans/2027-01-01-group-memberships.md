# Read-only group memberships implementation plan

**Goal** — Give a registered direct backend per-group evidence for its verified retained
owner. Keep the aggregate writer eligibility response and all consent checks intact.

**Architecture** — Scope optional public usernames to the registering client and its
permitted supergroups. Validate raw Telegram responses in the same account session.
Share admission, owner checks, binding checks and expiry handling between both routes.
Keep bounded diagnostics independent of private request fields.

**Stack** — Rust, Tokio, Axum, pinned grammers, SQLite and OpenAPI 3.1.

## Review focus

Never trust a renamed alias, borrowed peer hash, ambiguous denial or stale generation.
Keep target-local failures separate from global authentication, deadline and flood errors.
No dialog scans, joins, invitation handling, new grants, sending or unrelated upgrades.

## Tasks

- [x] Run offline failing route and configuration tests. Validate group_usernames with
  existing username and supergroup rules and reject duplicates, collisions and malformed input.
- [x] Exercise the serialized member lookup with cold and warm synthetic references.
  In telegram-core, resolve only pinned public names and validate the target independently
  before a single membership RPC. Cover swapped IDs, private denials, incomplete rows and waits.
- [x] Implement the bounded private group-memberships route in telegram-api. Share the
  direct authorization checks and budget with writer-eligibility. Verify mixed evidence,
  stale authority, no rights or state changes, redaction and legacy response shapes.
- [x] Document examples, configuration and the private-only proxy route. Validate the
  schemas, run the offline workspace gate and obtain independent review.
- [ ] Archive the plan, bump the four members to 0.41.0 and verify release metadata.
  Merge, verify the tag and release builds, compare public downloads and clean only merged work.
