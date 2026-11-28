# Recording discovery implementation plan

**Goal** — Give a direct read client a complete discovery snapshot and a cursor for each provable recording start.

**Design** — [Discovery contract](../specs/2026-11-28-recording-discovery.md). Use the existing Rust, Axum, SQLite and MTProto stack.

- [x] Test journal replay across opt-in, retention and restart. Persist the period boundary with selection and keep the existing journal page and cursor formats.
- [x] Exercise the HTTP contract through real browser recording and grant saves, two API clients, queued events, reselection, revocation and membership failures. Use typed synthetic Telegram fixtures.
- [x] Implement direct-only discovery, bounded membership probes and final revalidation. Check that incomplete membership evidence fails the request and repeated reads leave capture untouched.
- [x] Document the API, cursor recovery and a discovery-to-replay exchange in the OpenAPI contract and operator guide.
- [x] Review the integrated diff, run the hosted and workspace checks on macOS, and report verified behavior.
