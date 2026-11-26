# Hosted account acceptance — 2026-11-26

Release `v0.29.0` points to `3379ec2df3032861b7e3ad0999d102f4a55eb8c7`.
The account reader was integrated at `01929c8` and owner conversation discovery
and recording at `027d89b`. The original designs and completed implementation
plans are preserved in those commits.

## macOS release verification

The pinned `nightly-2026-10-31` toolchain and locked dependencies were used.

| Check | Result |
| --- | --- |
| `CARGO_NET_OFFLINE=true just check` | Formatting, strict all-target Clippy, 1,334 Rust tests passed, 17 existing ignored entries, warning-free rustdoc |
| `node --test crates/telegram-api/tests/account_*.cjs` | 44 passed, 0 failed |
| Version documentation check | Passed for 0.29.0 |
| Locked Cargo metadata and lockfile comparison | Four matching workspace versions, unchanged external entries and Git pins |

The hosted API release build also passed on the merged 0.28.0-versioned feature
source before the metadata-only bump. The release check then ran on the 0.29.0
workspace.

## Hosted browser and API evidence

Independent browser verification used Chromium on macOS, a loopback issuer,
disposable owner sessions and offline Telegram response fixtures.

- Both `/` and `/account` served the same hosted page. Browser sign-in completed
  OIDC with PKCE and a Secure, HttpOnly cookie. Actual grant updates required
  CSRF and the current generation and revision.
- Channel history displayed a real message from the Rust read fixture. The
  initial nonempty channel directory in that particular integration was stubbed.
  Separate UI scenarios exercised mixed-channel ordering, overlapping message IDs,
  independent cursors, revoked access, partial responses and session expiry.
- The owner-discovery browser fixture exercised the served Rust routes without
  browser route mocks. Named channel and group choices respected operator
  exclusions. It independently granted a client access to `supergroup:77` and
  selected `chat:77` for recording, then stopped recording without changing the
  client grant. Unseen excluded IDs were rejected and the 20-group recording
  limit was enforced in the UI. Desktop and narrow mobile layouts were inspected.
- A database at schema version 2 retained its revision-7 grant and existing
  journal entry after upgrade. Replay returned 404 before the owner selected
  the group, succeeded after opt-in, and returned 404 again after opt-out.
- With omitted allowlists, the fixture listed four eligible channels and three
  eligible groups. Direct `all_joined` returned four channels, and delegated
  `all_joined` returned zero. With explicit empty arrays, the owner directories
  still displayed the names with eligibility false. Both read lists were empty,
  and new grant and recording selections returned 404.

Automated Rust regressions cover consent revision checks, stopped-period
exclusion, restart, membership validation, reader checkpoints and independent
client grants. Node regressions cover recording and grant edits, directory
pagination, concurrent responses, account replacement and authorization-version
changes while reading history.

## Verification limits

The tests used local fixtures. Live Telegram access, a production identity
provider and deployed account operation have yet to be validated. Linux
deployment verification remains owner-managed.
