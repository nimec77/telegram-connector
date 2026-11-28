# Group sender attribution implementation plan

> **For agentic workers:** Use Superpowers TDD and verification for the implementation and obtain a fresh review.

**Goal** — Return the captured original sender with each new text edit, including the first observation of a message.

**Spec** — [Sender attribution for captured group text](../specs/2026-11-28-group-sender-attribution.md)

- [x] Reproduce the missing edit author and cross-batch lookup in the hosted API's synthetic capture fixtures. Check two account generations sharing journal storage, typed peers, absent senders, updated profiles and immutable replay.
- [x] Extend `contracts/groups.rs` and the OpenAPI edit schema with an optional author. Preserve the exact legacy shape. Select the latest supplied author in `group_journal/messages.rs` with the retained addition as fallback. Exercise the JSON page budget with author data included.
- [x] Add bounded passive profile storage to `service/group_capture.rs` and its sender helper. Resolve both event kinds from `from_id` after the existing capture filters. Keep every entity in the current batch available even when the batch exceeds cache capacity.
- [x] Drive synthetic edit-only updates through the real journal and both authorized HTTP routes in `service/group_changes/tests.rs`. Cover both group namespaces and a decimal user ID greater than 2⁵³. Check stable replay and access controls.
- [x] Update the hosted service guide and changelog. Run the focused tests, repository gate and relevant hosted isolation checks on macOS. Inspect the diff and obtain an independent review before handing off the patch.
