# Legacy author avatars implementation plan

> Use superpowers:executing-plans to implement this plan task by task.

**Goal** — Allow newly recorded messages to support author photos in legacy groups.

**Architecture** — Save the tail on the current recording period at capture
activation. Apply it in the shared evidence query for both HTTP routes.

**Tech stack** — Rust, Tokio, libSQL and the hosted loopback fixtures.

**Spec** — [Legacy author avatars](../specs/2026-12-13-legacy-author-avatars-design.md)

## Global Constraints

Keep replay and wire contracts intact. Use offline fixtures and no new
dependencies. Keep the 96 × 96 pixel and 32 KiB limits. No production changes.

## Review Focus

- A schema 3 journal with no restore marker must still recover.
- An append racing activation must lie entirely on one side of the cutoff.
- An edit alone must never rescue an old or expired addition in a legacy period.
- Restart must retain the boundary and account or epoch replacement must isolate it.
- A handle must stop working as soon as qualifying evidence disappears.

### Task 1: Establish and enforce the capture boundary

Paths below are relative to `crates/telegram-api/src/service/`.
Keep the `GroupJournal::avatar_authors` signature. Pass the selected epoch to
`GroupJournal::enable(&self, generation: &str, group: &str, epoch: u64) -> Result<bool, StorageError>`.

- [ ] Add regressions in `group_journal/avatar_tests.rs` for missing, exact,
  stale, expired and contradictory evidence, concurrent appends, restart,
  reselection and account replacement. Require `replay["state"] == "unknown"`.
- [ ] In `group_changes/avatar_tests.rs`, exercise upgraded capture, check
  `results[0]["status"] == "unavailable"` for history and exact author
  `"5"` on a fresh post, authenticated JPEG, deletion and hidden/absent photos.
- [ ] Run `cargo test --locked --offline -p telegram-api --lib avatar`.
  Expect new legacy messages to fail eligibility before the fix.
- [ ] Apply `group_journal/avatars.sql` in `group_journal.rs` for versions 0–3.
  Preserve restore state. Clear the column on replacement in
  `group_journal/periods.rs`. Pass epochs from both paths in `group_capture.rs`,
  update fixture calls in `group_journal/tests.rs` and `group_changes/tests.rs`,
  and set the missing cutoff only for the matching unknown period.
- [ ] In `group_journal/avatars.rs` apply the stricter original and latest
  evidence rule only when replay start is unknown. Document the waiting
  period and upgrade in `docs/hosted-services.md` and `CHANGELOG.md` at root.
- [ ] Repeat the avatar command and run
  `cargo test --locked --offline -p telegram-api --features service`.
  Expect all tests to pass. Run `CARGO_NET_OFFLINE=true just check` and
  `git diff --check`. Expect both to exit zero.
- [ ] Commit the scoped fix and tests together and obtain independent review.
