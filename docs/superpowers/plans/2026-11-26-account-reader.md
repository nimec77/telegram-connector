# Account reader implementation plan

**Goal** — Ship the approved [account design](../specs/2026-11-26-account-reader-design.md) through the hosted API’s existing account page.

**Architecture** — Keep the Rust handler’s single HTML response for both entry points. Embed the responsive stylesheet, reader markup and two dependency-free browser scripts in the binary. Keep the established owner endpoints for settings and the existing browser-client read endpoints for history.

## Tasks

- [x] Exercise the account controller against fixture responses before changing its implementation. Cover link state, stale grant loads, save conflicts, joined pagination and session invalidation. Build the responsive shell, summary and editor in `account.html` and `account.js`.
- [x] Exercise channel discovery and history through the reader’s controls. Implement selection, bounded requests, independent older-page cursors, channel-local message IDs, partial responses and removal of stale data in `account-reader.js`.
- [x] Integrate the assets in the hosted page handler and include the Node tests in CI. Update the hosted guide with the browser client’s grant requirements.
- [x] Run the Node and Rust checks, exercise the composed page in a desktop and narrow browser, and review the branch.
