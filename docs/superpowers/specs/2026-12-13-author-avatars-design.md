# Group author thumbnails

TaxMax can display a permitted current photo next to a recorded author without
requiring that person to sign in. Initials are always a valid fallback. This
change covers the hosted direct API only. The panel, login, ride storage,
deployment and MCP contracts stay independent.

## Approaches

Putting a photo in each change would persist expiring capabilities and couple
recording to Telegram downloads. Attachment previews authorize a different
resource. Use a separate opt-in batch and authenticated read as proposed.
Checking observed photos against Telegram at read time costs extra calls but
avoids returning a hidden or replaced photo when the update stream is stale.

## Access and identity

Default the hosted `author_avatar_clients` allowlist to empty. Both routes
require a registered, listed direct API client with `telegram.read`, an active
generation, explicit group grant, eligible selected recording and current
membership. Recheck the grant revision and selection under the existing
transition lock before responding. Never hold that lock or capture state over
image work. No sends, history walks, member lists or new replay entries.

POST `/v1/groups/{group_ref}/author-avatars` accepts only `message_ids`, 1–20
distinct canonical positive decimal i32 strings. Use the retained-message index,
including the original author for a legacy edit when known, inside the proven
current period. Deleted, expired, ambiguous, chat and unknown authors are
unavailable. Match user and bot IDs exactly. Group by author within a request.
Return ordered `results` containing `message_id` and `status`. Only an
`available` item adds `author_id`, `version`, `handle`, `expires_at_unix`.

## Privacy and capacity

Keep photo identities in the existing per-generation bounded sender cache.
Follow [Telegram's partial profile rules](https://core.telegram.org/constructor/user)
independently of name updates. Treat absent, removed, personal and uncertain
photos as unavailable. Confirm the exact current photo using the observed
message context. Fetch only the small photo, re-encode off the executor, and
cap the JPEG at 96 pixels per side and 32 KiB. Charge the linked limiter for
each operation and preserve one membership check per selected recording.
Honor flood waits across photo requests on the account. Limit batch photo
work to six seconds and each candidate to two seconds under the request and
download deadlines. Share four slots, two CPU workers and a 256-entry cache.
Cache misses for ten seconds. Never retry a failed download in the request.

Use [message context](https://core.telegram.org/api/min) when confirming
profiles. A [personal photo](https://core.telegram.org/constructor/userProfilePhoto)
is ineligible. Opening a new data center connection can block the shared
sender. Use the [small profile file](https://core.telegram.org/api/files#downloading-files)
at the home data center and only the freshly confirmed inline thumbnail
elsewhere. A missing or malformed image leaves initials in place.

GET `/v1/groups/{group_ref}/author-avatars/{handle}` returns JPEG only while
the issuing principal, client, generation, revision, group, recording epoch,
retained evidence, sender and current photo still match. Random handles live
in bounded process memory for at most five minutes or until credential expiry.
Recheck Telegram visibility before serving. Changed photos invalidate old
handles. Responses are private and non-storable. Suppress credentials, hashes,
URLs, bytes and handles in diagnostics.

## Verification

Exercise raw updates, retention and recording transitions, same-ID groups,
partial failures, JPEG budgets, authorization, revocation and expiry with
synthetic fixtures. Check replay and the workspace gate. A live trial needs
an authorized test deployment and a designated project-owned group.
