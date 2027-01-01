# Writer eligibility implementation plan

**Goal** — Check whether to offer a writer handoff before asking a person to sign in again.

**Architecture** — A direct-only Basic-authenticated POST accepts a verified ID and the
backend's retained binding. It checks the same active owner and allowed supergroups with
bounded, targeted Telegram reads. The consent picker retains its independent checks.

**Stack** — Rust, Tokio, Axum, SQLite, vanilla JS and Node tests.

**Spec** — Connector portion of the approved sending-onboarding handoff, 2027-01-01.

## Constraints and review focus

No access by ID alone, unrelated dialog reads, new grants, sends, login mutations or joins.
Keep the private route off public proxies. Check cold peer caches, mismatched owners, revocation
during a lookup, mixed evidence, and stale browser responses. Use offline fixtures only.

## Tasks

- [x] Exercise POST /v1/telegram/writer-eligibility through the direct loopback router in
  crates/telegram-api/src/service/telegram_auth/tests/eligibility.rs before adding the route.
  Expect 401 for browser credentials, 403 for disabled policy, 400 for invalid fields and
  connection_required for a missing or stale binding. Run the telegram-api eligibility tests.
- [x] In crates/telegram-core/src/telegram/client/ops_groups.rs add a single-target
  supergroup probe returning GroupMembership without dialog fallback. Test cold, incomplete,
  contradictory and negative evidence. Retain the existing discovery path for other callers.
- [x] Implement the contract in crates/telegram-api/src/contracts/telegram_auth.rs and
  service/telegram_auth/eligibility.rs. Reuse the private client check, binding comparison,
  owner lookup and account limiter. Test 0/1/2 matches, partial and unknown responses,
  revocation, replacement, identity changes, timeout and absence of authorization effects.
- [x] Test then update service/telegram_auth/account.html and account.js for empty, retry,
  cancel and upstream failure states in both languages. Run node --test crates/telegram-api/tests/account_*.cjs.
- [x] Document exact JSON, proxy boundary, retry handling and retained connection requirement
  in crates/telegram-api/openapi/v1.yaml, docs/hosted-services.md and CHANGELOG.md.
- [ ] Run the offline workspace gate, independently review changes and commit. Archive this
  plan in history when merging. Verify release metadata, workflows and downloads before cleanup.
