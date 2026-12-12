# Hosted channel grants in Lean

Prove how the deployment allowlist, client grant and credential kind compose,
and how edits preserve exclusions over time. Use a pinned, standalone Lean 4
package under `verification/`. An executable model lets a Rust test compare
the actual hosted routes with the specification without putting Lean in any
production dependency graph. Rust extraction and native integration are outside
this pilot.

For a fixed operator ceiling, account generation and client, model valid,
canonical channel IDs, direct and delegated credentials, the three read grant
variants and revisioned edits. Prove that tightening eligibility cannot expand
access, delegated reads require explicit grants, excluded IDs stay unreadable,
and removed excluded entries stay absent through arbitrary edits. Stale
generations and revisions leave state unchanged. Reject an entire edit if
any new channel is excluded. Stored legacy exclusions can survive other edits.

Generate synthetic edit sequences in Lean. Replay them against disposable
hosted storage, the existing local issuer and fixture Telegram channels.
Compare HTTP outcomes, persisted revision and grant, and both clients' visible
IDs after each attempt. Include omitted, empty, partial and full allowlists.
Keep the proof check and comparison opt-in through `just verify-lean` and
`just verify-conformance`. Reject incomplete proofs. No changes to `just check`,
runtime behavior, Cargo dependencies or credentials.

The proofs apply to the model. Differential tests sample its correspondence
with Rust. Membership, identity verification, storage atomicity under concurrency,
invalid input parsing, group recording, sends and overflow are outside the proof.
