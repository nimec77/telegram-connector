# Group author avatars implementation plan

**Goal** — Deliver the [hosted API design](../specs/2026-12-13-author-avatars-design.md)
with isolated Telegram I/O and no schema or replay migration.

## Global Constraints

Use the pinned nightly and existing dependencies. Test behavior before implementation.
Keep network calls outside capture, charge each operation and respect deadlines.
Use synthetic fixtures. Keep private data out of output and logs. Paths below under
`service/` are relative to `crates/telegram-api/src/`.

## Review Focus

- Same numeric group and message IDs in distinct namespaces must never collide.
- Legacy edits must not recover an author from outside the proven period.
- A minimal update can clear a photo without replacing the name.
- Small JPEG inputs must still lose embedded metadata.
- A revoked and restored grant must never restore an old handle.

### Task 1: Telegram photo operations

**Files** — `crates/telegram-core/src/telegram/client.rs`, `client/ops_avatars.rs`,
`crates/telegram-core/src/operations/preview.rs` and sibling tests.

- [x] Test denied, mismatched and personal photos, stalled RPCs and re-encoding
  a fitting JPEG. Run `cargo test --offline --locked -p telegram-core --features image-preview avatar`
  and observe failure.
- [x] Implement `TelegramClient::author_photo(group: PeerId, message_id: i32, user_id: i64)`
  returning a fallible optional `AuthorPhoto` from Telegram message context.
  `download_author_avatar(&AuthorPhoto)` returns bounded JPEG bytes. Keep the
  two limiter charges in the calling service. Rerun the tests to green.

### Task 2: Retained sender projection

**Files** — `service/group_journal.rs`, `service/group_journal/avatars.rs` and tests.

- [x] Test cross-group collisions, deletion, retention, legacy edits, contradictory
  authors and period changes. Run `cargo test --offline --locked -p telegram-api --lib avatar`
  before and after implementation.
- [x] Add `GroupJournal::avatar_authors(&self, generation: &str, group: &str,
  epoch: u64, ids: &[i32]) -> Result<HashMap<i32, (i64, AuthorKind)>, StorageError>`
  using retained indexed positions and the matching period start.

### Task 3: Passive photo metadata

**Files** — `service/group_capture.rs`, `service/group_capture/senders.rs` and tests.

- [x] Test minimal, full, contact override, rename and removal observations using
  raw user fixtures. Run the same API test filter and confirm missing behavior.
- [x] Add a shared photo identity to the bounded cache. Expose a short snapshot
  through `Capture` and recheck it after remote work. Rerun API tests.

### Task 4: Direct client routes and lifecycle

**Files** — `service.rs`, `service/accounts.rs`, `service/author_avatars.rs`,
its cache, `service/group_changes.rs`, `service/group_changes/avatar_tests.rs`
and `crates/telegram-core/src/rate_limiter.rs`.

- [x] Use the loopback issuer, seeded account and a synthetic photo source to test
  opt-in, strict validation, rejection of browser/delegation, batch order, deduplication,
  partial timeout, stale identity, expiry and revocation. Observe the failing route.
- [x] Connect tasks 1–3 under direct read authorization and membership checks.
  Bound work and store handles in memory. Compare the exact recording and grant
  at publication and read. Reserve membership tokens atomically before each
  charge, including during concurrent recording edits. Rerun the API tests,
  expecting all to pass.

### Task 5: Publish the contract and verify

- [x] Update `crates/telegram-api/openapi/v1.yaml`, `docs/hosted-services.md`
  and `CHANGELOG.md`. Document both routes and the client fallback.
- [x] Check OpenAPI, run the offline workspace gate, verify gateway isolation and
  review the diff independently. Commit scoped files after successful checks.
