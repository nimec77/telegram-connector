# Owner conversation discovery implementation plan

Implement the approved [owner discovery design](../specs/2026-11-26-owner-conversation-discovery.md) in the hosted account page and shared Telegram operations.

- [x] Exercise omitted, empty and populated operator policies against real hosted authorization paths and keep direct and delegated grants distinct.
- [x] Add bounded, membership-aware Telegram group enumeration with typed peer identity. Serve joined names and operator eligibility through the authenticated owner API.
- [x] Persist per-generation recording choices with optimistic concurrency. Integrate selection with background workers, journals, replay authorization, restart, and account retirement.
- [x] Add named group and channel choices and independent recording controls to account settings. Cover empty states, pagination, conflicts and stale responses.
- [x] Verify the contracts, upgrade instructions, hosted UI, workspace gate and release build on macOS.
