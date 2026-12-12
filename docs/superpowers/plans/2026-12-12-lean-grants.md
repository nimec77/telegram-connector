# Hosted grants implementation plan

> Use Superpowers executing-plans for the pilot and an independent final review.

**Goal** — Prove hosted channel policy invariants and test Rust correspondence.

**Architecture** — An independent Lean model emits deterministic JSON traces.
An opt-in Rust test replays them through the hosted API with synthetic peers.

**Tech stack** — Lean 4.36.0, Lake, Rust nightly and the existing API test fixtures.

**Spec** — [Hosted channel grants](../specs/2026-12-12-lean-grants-design.md)

## Global constraints

Keep the model outside Cargo. No production changes, real credentials, external
runtime requests, new Cargo dependencies or changes to the default check.

## Review focus

- Empty and omitted allowlists must give distinct results.
- Delegated credentials do not inherit all joined channels.
- Rejected mixed edits must preserve the entire previous grant and revision.
- An old generation must conflict even when the revision matches.
- A proof hole or empty conformance run must fail verification.

### Task 1: Verify channel access and owner grant edits

**Files** — Add `verification/{lean-toolchain,lakefile.toml,lake-manifest.json,Telegram.lean,Main.lean}`,
`verification/Telegram/{Authorization,Grants}.lean` and `docs/formal-verification.md`.
Register `crates/telegram-api/src/service/accounts/lean_grants.rs` from the
adjacent `tests.rs`. Update `justfile`, `.gitignore`, `README.md` and `docs/conventions.md`.

**Interfaces** — `grant_cases` writes a JSON array of ceilings and edit steps
with expected HTTP status, stored grant, revision and direct/delegated IDs.
The ignored Rust test consumes the output of this executable.

- [x] Exercise omitted/empty ceilings, delegated AllJoined, rejection of
  a mixed edit, stale versions and removal followed by re-addition in Lean.
  Check that an incorrect decision fails the corresponding case.
- [x] Define the access predicate and edit transition, prove monotonicity,
  exclusion and preservation through lists of edits. Run `just verify-lean`.
  Require kernel checks and disallow unapproved axioms, including proof holes.
- [x] Generate traces over five ceilings and replay them with the real owner
  route and channel listing. Confirm a wrong expectation fails, then run
  `just verify-conformance` and require a nonempty successful comparison.
- [x] Document the boundaries and check the diff. Run `CARGO_NET_OFFLINE=true just check`.
  Commit the verified pilot locally and run the conformance recipe again.
