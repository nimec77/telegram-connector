# Consent-bound public group joins implementation plan

**Goal** — Let an owner approve exactly one selection of independently allowed,
verified public supergroups. Keep membership, writer consent and sending independent.

**Architecture** — Registered backends request intents and read receipts. An
owner-only page reviews the pinned targets and exchanges its single-use capability
for a confirmation tied to the session. A separate SQLite ledger records each
boundary before a gated, one-shot Telegram operation. The account transition guard
never spans network I/O. Read-only checks reconcile uncertain and pending results.

**Stack** — Rust, Axum, Tokio, SQLite, pinned grammers layer 233, HTML and JS.

## Constraints and review focus

Default off, public pins only, no invite import, paid flow or automatic WebView.
No live data or deployment. Verify private request bounds, owner session expiry,
stale bindings, competing operation IDs, restart and partial delivery. Preserve
prior reads, grants, memberships, credentials and existing deployment data.

## Tasks

- [x] Test the direct-only routes, strict join policy and exact selection before implementation.
- [x] Implement the public target proof and one-shot transport in telegram-core, test
  serialized requests and prevent lower-level replay of rejected join messages.
- [x] Add a durable per-target join ledger in telegram-api with migration, recovery,
  overlap and cooldown tests.
- [x] Wire backend creation, owner review, CSRF decision and private status in
  service/telegram_auth. Cover denial, simultaneous confirmation, revocation and errors.
- [x] Verify the bilingual page and document configuration, rollback, state transitions
  and the OpenAPI contract. Run the macOS gate and independent review.
- [ ] Archive this plan in Git, release the validated revision and verify downloads
  before cleaning only the merged feature branch.
