# Checking hosted channel grants with Lean

Use these optional checks when changing channel eligibility, read grants or
owner updates. The [operator guide](hosted-services.md#link-an-account-and-grant-a-client-access)
describes the policy. Production binaries and `just check` use the existing Rust toolchain.

## Run the checks

Install [Elan](https://lean-lang.org/install/manual/) and make sure `lake` is on
your path. On macOS, `brew install elan-init` provides both. From the workspace
root, run either recipe.

```sh
just verify-lean          # Check the theorems, axiom dependencies and examples
just verify-conformance   # Also build the model and compare with the hosted API
```

Elan uses the [pinned Lean version](../verification/lean-toolchain) inside
`verification/`. The first run can download the toolchain. The package uses
only the libraries shipped with Lean. With Lean installed and Cargo dependencies
cached, run `CARGO_NET_OFFLINE=true just verify-conformance`. This needs local
loopback sockets for the fixture issuer and API. It uses disposable storage and
synthetic Telegram data. No Telegram account or credentials are required.

## What is proved

Consider a client with an explicit grant for channels 10 and 2. If an operator
restricts the deployment to 10, the owner can save the existing grant and
the client can read only 10. Once the owner removes 2, no sequence of owner
edits can add it back while that restriction holds. Widening the allowlist
changes the premise of this guarantee.

The [authorization model](../verification/Telegram/Authorization.lean) proves
three properties of the channel policy for an otherwise authorized caller.

- Tightening the operator allowlist cannot expand the channels allowed under
  a fixed grant and credential kind.
- An excluded channel fails the policy check even if it remains stored.
- A delegated credential passes exactly for eligible, explicitly granted IDs.
  Only direct credentials can use `all_joined`.

The [edit model](../verification/Telegram/Grants.lean) proves five properties
for a single account generation and client under a fixed allowlist.

- A stale generation or revision produces a conflict and preserves the snapshot.
- Any rejection preserves the whole snapshot.
- A current edit whose additions are eligible stores the requested grant and
  increments the revision exactly once.
- An excluded ID in the resulting explicit grant had to be there previously.
- An absent excluded ID stays absent across any finite list of edits.

[Telegram.lean](../verification/Telegram.lean) checks concrete examples and
audits the named theorems' transitive axiom dependencies against Lean's
[standard axioms](https://lean-lang.org/doc/reference/latest/ValidatingProofs/).
Warnings are errors. Add new required theorems to that audit.

## How the comparison works

[Main.lean](../verification/Main.lean) emits JSON for the omitted allowlist
and every subset of two joined channels. Each trace starts at revision 1
with both IDs explicitly granted. It applies 14 attempted edits, including
stale requests, removals, mixed permitted and excluded additions, and
switches among all three grant variants. Inspect the generated cases with
`cd verification && lake exe grant_cases`.

The [Rust fixture](../crates/telegram-api/src/service/accounts/lean_grants.rs)
replays each trace through the owner HTTP route. After each attempt it checks
the status, persisted grant and revision, then calls the channel list route
with direct and delegated credentials. On disagreement, use the ceiling,
zero-based step and requested grant in the assertion to reproduce it.
Review the intended policy before changing either implementation.

The proofs cover the Lean definitions. The comparison tests a finite sample
of the Rust behavior. It assumes valid channel IDs in sorted, deduplicated
lists within service limits, an active link, verified credentials and joined
channels. Generations are compared for equality and revisions use unbounded
natural numbers. Input normalization, integer overflow, identity verification,
live membership, concurrent storage operations, group recordings and sending
remain outside these proofs.
