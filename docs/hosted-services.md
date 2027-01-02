# Hosted Telegram services

The workspace includes the stateful `telegram-api` and the separate
`telegram-mcp-http` gateway. Run one API process per encrypted service data volume.
It owns account sessions, grants, rate limits, native update readers and uploads.
The gateway exposes HTTPS MCP through the edge and uses the API for each operation.
It can restart independently. Local `telegram-mcp` stdio installations keep their
own configuration and session.

The REST API uses `/v1` and an OpenAPI 3.1 document with contract version `v1`.
Hosted MCP uses the `2026-07-28` Streamable HTTP revision. Both wire versions are
independent of the workspace release number. [REST OpenAPI contract](../crates/telegram-api/openapi/v1.yaml) ·
[Stdio protocol versions](stdio-runtime.md)

## Direct Telegram authentication

Choose one mode per API process. Omitting `auth_mode` or setting it to
`"oidc"` uses the original provider, browser callback, discovery and gateway
routes described below. Missing OIDC settings or failed discovery stop startup.
A separate `"telegram"` instance serves the connector-owned sign-in page,
optional [public group joins](#join-selected-public-supergroups) and
personal supergroup writer. It has no public discovery, token exchange with an issuer,
recording, broad API, upload or MCP routes. It can verify an identity while all
sending is disabled. See the [OpenAPI operations](../crates/telegram-api/openapi/v1.yaml)
and [executable consumer examples](fixtures/telegram-auth/README.md).

### Start a disabled instance

Build `telegram-api` from this revision with `--features service`. Run it as a
separate service user with its own private JSON file, Telegram application
credentials and **fresh, empty, encrypted volume**. Substitute the fictional
application ID and hash locally. The API reads these two fields from the file.
Only `secret_env` names an environment variable in this example.

```json
{
  "auth_mode": "telegram",
  "listen": "127.0.0.1:3100",
  "telegram_auth": {
    "public_origin": "https://connect.example.org",
    "clients": {
      "taxmax-web": {
        "name": "TaxMax",
        "redirect_uri": "https://taxmax.example.org/api/writer/callback",
        "secret_env": "TAXMAX_CONNECTOR_CLIENT_SECRET"
      }
    }
  },
  "hosted": {
    "telegram": {"api_id": 12345, "api_hash": "REPLACE_WITH_PRIVATE_APP_HASH"},
    "data_root": "/var/lib/telegram-direct",
    "registered_clients": ["taxmax-web"],
    "group_text_clients": {"taxmax-web": []},
    "eligible_groups": [],
    "eligible_channels": [],
    "sending_enabled": false
  }
}
```

Generate each backend secret independently from at least 32 random bytes,
encoded as hex or unpadded base64url. Provision it in the backend and the API
service environment. Keep secrets out of command lines and frontend bundles.
Set the same client IDs in all three maps or lists. Reserve `telegram-owner`
for the internal account page. Use one canonical HTTPS origin without a
trailing slash and exact HTTPS callback URLs without user info, wildcard,
query or fragment. Omit all OIDC settings, its secret and the dispatch key.
Never provision another service's session or copy any recorder database.

Run `telegram-api /private/path/direct.json` and check `GET /readyz` for 204.
The process takes the exclusive root lock before checking the direct-mode
markers and [schema 6](#upgrade-the-direct-account-database). Existing OIDC
reader and writer roots remain on their own upgrade path. Investigate any
mixed or partially restored root before proceeding.

### Upgrade the direct account database

Before running v0.42.0, stop admissions, drain the direct API and verify a
consistent encrypted backup of the entire data root and its separate keys.
First startup migrates direct `accounts.db` from schema 5 to 6 under the root
lock, **even with joins disabled**. Existing registrations need no new settings.
Schema 6 requires both the existing `telegram-direct.v1` marker and an
independent `telegram-joins.v1` marker, an empty private regular file. Never
remove or edit either marker, restore individual files or copy a stale
`accounts.db` over current evidence. The migration adds join operations, an
account-wide join cooldown and a clock floor. Keep the clock synchronized.
An incompatible schema, incomplete ledger, damaged evidence or clock rollback
can block startup or further operations.

Earlier binaries refuse schema 6. To suspend joins, withdraw the join routes,
drain the API and remove `join_groups` before restarting on the same root.
Preserve both join and send history. Prefer fixing forward with writes disabled.
Only revert to an isolated pre-upgrade backup if no later operations, account
changes or revocations can be lost. Never overwrite newer evidence, restore
revoked sessions, delete unresolved rows or lower the database version.

### HTTPS edge and login

Use dedicated HTTPS origins. Terminate TLS at the trusted reverse proxy and
allow only that proxy to reach the loopback listener. Enforce host and path
allowlists, replace incoming `X-Real-IP` with the actual source, reject duplicate
credentials, disable cross-origin access, request retries and caching, and
suppress headers, bodies, query strings, identities and path parameters in logs.
Bound headers, concurrent connections, request duration and body size at the
edge. The application caps bodies at 16 KiB and uses `hosted.request_seconds`
(default 30). Preserve CSP, no-referrer, no-store, cookie and Retry-After headers.

| Edge | Allowed traffic |
| --- | --- |
| Public browser | GET `/account`, `/account.js`, `/account.css`, `/auth/telegram/start`. The account page calls the login, retain, decision, session, owner account, group picker, grant and unlink methods listed in OpenAPI. |
| Private backend | Basic-authenticated POST to `/v1/telegram/transactions`, `/v1/telegram/token`, `/v1/telegram/writer-eligibility`, `/v1/telegram/group-memberships` and `/v1/telegram/revoke` over TLS. No browser Origin or cookies. Keep all three group-send routes blocked throughout disabled acceptance. |
| Optional joins, private backend only | Basic-authenticated POST to `/v1/telegram/group-join-intents` and `/v1/telegram/group-join-status` over TLS. Reject browser traffic. |
| Optional joins, public browser | GET `/account/join` and `/account/join.js`, plus existing GET `/account.css` and `/v1/session`. Allow same-origin owner POST to `/v1/telegram/group-join-review` and `/v1/telegram/group-join-decision` with CSRF protection. |
| Internal health check | GET `/readyz`. Deny all other paths and methods. |

Keep both optional join route sets closed until separately approved. For these
routes reject all query strings, disable automatic retries at every hop and
forward JSON only for POST. Never send backend credentials to the public page.

A transaction is valid for five minutes. Opening the one-time link binds
the request to a host-only Secure, HttpOnly, SameSite=Lax attempt cookie and
returns 303 to the clean account URL. Opening the link does not contact Telegram.
The page reads the current step with same-origin fetch metadata. Every browser
mutation needs the exact Origin and session-bound `X-CSRF-Token`. Limit starts
to 12 per trusted source, four per browser, four completed proofs per owner
and 128 starts per registered client in five minutes, with at most 128 pending
attempts. Respect Telegram wait hints. Refreshing a page never requests a
second code. Pending requests, browser sessions and codes expire on restart.

On a desktop, choose QR and approve in a signed-in Telegram device. The server
renders the [Telegram QR token](https://core.telegram.org/api/qr-login) locally.
On one phone, open the same first-party page in a normal browser, enter a phone
number with country code, then the code delivered by Telegram and any required
two-step password. Unsupported delivery methods require a different supported
client or QR. See [Telegram client login](https://core.telegram.org/api/auth).
Never enter a code or password in TaxMax, a bot, a chat or a Mini App.

After Telegram proves a complete personal self, the connector rotates to a
separate owner cookie with a 15-minute maximum. Inspect the numeric ID before
approving. Identity-only approval retires the temporary session unless the user
explicitly kept it. A retained MTProto session permits broad account access.
Retaining it and approving a named backend for selected groups are separate
decisions. A second login verifies the previous active session before attaching
to it. Replacing an invalid one requires confirmation, retires the previous
generation and clears permissions. A mismatch gives a neutral error.

### Application handoff and revocation

The backend stores fresh state and an S256 verifier in the initiating website
session. Use `sign_in` only from a signed-out session. Use `connect` with the
current verified decimal Telegram ID for an existing user. Check state, callback
and browser session once before exchange. On denial handle `access_denied`.
On approval redeem the 60-second code once with the original callback and
verifier. Validate the returned ID again. Preserve independent administrator
role checks. See [OAuth security best practices](https://www.rfc-editor.org/rfc/rfc9700.html).
For a Mini App, [validate launch data](https://core.telegram.org/bots/webapps#validating-data-received-via-the-mini-app)
on the backend, use only the matching connection and open normal website
onboarding if unlinked. Keep launch data and credentials out of URLs.

`identity` returns an ID and empty groups. For persistent sign-in, send
`Prefer: persistent-session` once on the private `sign_in` transaction with
scope `identity`. Omit `Prefer` for all other transactions. Duplicate or
unrelated preferences return HTTP 400. The owner must keep the Telegram
session before approving sign-in and can decline without keeping it.
Allow the owner page to call `POST /v1/telegram/retain` even when sending is off.

A persistent identity exchange includes a private `session_binding`. Keep it
on the backend and out of browsers and logs. It grants no sending rights.
When the operator enables sending for that backend, the binding also allows
checks of membership in its permitted groups. This includes bindings issued
before v0.40.0. Inform existing users before enabling the private route.
Treat an identity response without a binding as a temporary sign-in.

To check a persistent login, send only `grant_type=session_status`,
`telegram_user_id` and `session_binding` as form fields to the same private
`POST /v1/telegram/token` endpoint with the original backend credentials.
The connector checks the binding locally before asking Telegram for the
current user. End the website session on `{"active":false}`. On a timeout,
malformed reply or non-200 response, deny access and preserve the session
for a later retry.

Browsers signed in through the same backend and retained connection share
a binding. The direct account database preserves it across restarts in the
`native_login` table. Unlinking or replacing the connection invalidates all
its bindings. If the owner ends the session in Telegram under **Settings →
Devices**, the connector detects revocation on the next live check. Caching
a positive result delays detection until the next check after the cache expires.

#### Check eligibility before writer consent

Before creating a writer transaction, the confidential backend can call
`POST /v1/telegram/writer-eligibility` in Telegram mode. For a separate result
for each permitted group, use [group-memberships](#check-each-permitted-group)
instead. Allow only the required POST paths on the private proxy.
Block both on public and browser routes.
Forward the backend's Basic credentials, JSON content type and body over TLS.
Preserve `Cache-Control: no-store` and `Retry-After`. Disable request logging,
caching and automatic retries. The request accepts no query, group list,
client ID, browser cookies or Origin.

Use the currently signed-in person's verified ID and the binding stored by
the same backend after persistent sign-in. A quick login alone cannot enable
sending. With no binding, offer a full retained Telegram connection first.
The backend may omit the binding to receive `connection_required` without a
Telegram call. The angle brackets below mark runtime values.

```http
POST /v1/telegram/writer-eligibility HTTP/1.1
Authorization: Basic <registered-backend-credentials>
Content-Type: application/json

{"telegram_user_id":"101","session_binding":"<private-43-character-binding>"}
```

| HTTP 200 response | Backend action |
| --- | --- |
| `{"status":"eligible","group_refs":["supergroup:42"],"complete":true}` | Offer a separate writer handoff. Keep normal account and role checks. |
| `{"status":"eligible","group_refs":["supergroup:42"],"complete":false}` | Only the listed groups are proven. Other memberships remain unresolved. |
| `{"status":"none","group_refs":[],"complete":true}` | All permitted groups returned negative evidence. Offer instructions to join a supported group and a manual recheck. |
| `{"status":"unknown","group_refs":[],"complete":false}` | No proven match and at least one unresolved lookup. Offer a retry, without claiming nonmembership. |
| `{"status":"connection_required","group_refs":[],"complete":false}` | A binding is missing, no longer current, or does not match this backend and owner. Offer a full retained sign-in. |

For either endpoint, discard all results on malformed replies, transport failures
and non-200 responses. Keep sending unavailable. HTTP 400 indicates malformed
input, 401 invalid backend authentication or browser credentials, 403 a disabled
writer policy or no permitted groups, and 413 an oversized body.
For HTTP 429, wait the number of seconds in `Retry-After`. For example,
`Retry-After: 12` accompanies `{"error":{"code":"rate_limited","retry_after_seconds":12}}`.
Retry 503 (`{"error":{"code":"unavailable"}}`) or 504
(`{"error":{"code":"timeout"}}`) later. Preserve the website login on lookup
failures and use `session_status` separately for login validity.

Neither check creates a login, transaction, grant, token, group join or send.
After a match, start the normal `connect` flow for the same ID
with scope `identity telegram.group_send`. The owner still chooses groups and
approves sending. The picker rechecks live membership and clears old selections
on retry. Cancellation posts `{"approve":false}` to the decision endpoint
and returns `error=access_denied` with the original state to the registered
callback. Consent and delivery each perform their own checks.

#### Check each permitted group

By default `POST /v1/telegram/group-memberships` accepts the same private
request and [shared error handling](#check-eligibility-before-writer-consent)
as `writer-eligibility`. The latter retains its v0.40.0 response shape.
Choose one check per attempt. Use only the backend's verified owner ID and
private binding. Never accept targets, usernames or invites from the caller.
The separate [joined-list mode](#check-the-owners-joined-group-list) requires
explicit permission and a fresh action from the owner.

```http
POST /v1/telegram/group-memberships HTTP/1.1
Authorization: Basic <registered-backend-credentials>
Content-Type: application/json

{"telegram_user_id":"101","session_binding":"<private-43-character-binding>"}
```

HTTP 200 with `status: ok` includes one row per permitted supergroup (1–20),
ordered lexicographically by typed `group_ref`. A failure limited to one target
preserves other proven results. For example, only the first group qualifies
for a separate writer handoff in this response.

```json
{
  "status": "ok",
  "complete": false,
  "groups": [
    {"group_ref": "supergroup:42", "membership": "member", "join_action": "none"},
    {"group_ref": "supergroup:43", "membership": "not_member", "join_action": "manual"},
    {"group_ref": "supergroup:44", "membership": "unavailable", "join_action": "manual", "reason": "unresolved_peer"}
  ]
}
```

| Membership | Reason | Join action | Backend action |
| --- | --- | --- | --- |
| `member` | Omitted | `none` | Membership is verified. Keep all consent and send checks. |
| `not_member` | Omitted | `manual` | Nonmembership is verified. Offer a manual recheck after the owner acts independently. |
| `unavailable` | `unresolved_peer`, `target_mismatch`, `access_denied` or `inconclusive` | `manual` | Verify the target and access independently. Never direct someone to join an unverified group. |
| `unavailable` | `upstream_unavailable` or `timeout` | `none` | Retry the lookup later. |

For `ok`, `complete` is true exactly when no row is `unavailable`. Reject
duplicate references and inconsistent rows. Claim no matches only if every
row is `not_member`. With no verified members and incomplete evidence,
membership remains unknown. Replace the previous result on each check.
No `join_action` value permits an automatic join.

With a missing, mismatched, revoked or replaced binding, HTTP 200 returns
`{"status":"connection_required","complete":false,"groups":[]}`. Offer a full
retained sign-in. Omitting the binding, for example `{"telegram_user_id":"101"}`,
produces this response without contacting Telegram. A malformed binding
returns HTTP 400. A shared identity, policy, rate or deadline failure cannot
produce partial results, even after a positive probe.

#### Check the owner's joined group list

Starting in v0.44.0, a registered backend can ask Connector to check the
signed-in owner's joined groups directly. The operator must enable
`"membership_joined_groups": true` in that backend's
`telegram_auth.clients.<id>` registration. This option defaults to false.
Keep the existing private TLS proxy, writer policy, permitted group IDs and
deployment ceiling. No new route, credentials, observer or database migration
is needed. Remove the option before reverting to an older binary.

**Obtain fresh permission for each check.** Show the owner which groups
will be checked and explain that Connector may read their full Telegram chat
list, including archived chats. Telegram may include other peers and top
messages. Connector discards message contents and keeps only temporary data
needed to traverse the list and match groups. The app receives only the
permitted membership results. This check never joins groups or grants sending
rights. An incomplete list can leave some results unknown.

Bind that approval to the signed-in browser, account, retained connection
and current selection policy. Consume it once before making the private
request. A login, an earlier check or approval of a six-page search does
not suffice. The literal `"v1"` attests the backend verified this action.
The backend enforces one-time use. Connector does not store a consent receipt.
Do not poll, replay, automatically retry, or silently fall back to a different
check. Obtain another approval before repeating a failed check.

```http
POST /v1/telegram/group-memberships HTTP/1.1
Authorization: Basic <registered-backend-credentials>
Content-Type: application/json

{"telegram_user_id":"101","session_binding":"<private-43-character-binding>","joined_groups_consent":"v1"}
```

Only the exact string `"v1"` selects this mode. A malformed marker or a
marker on `writer-eligibility` returns HTTP 400. An unapproved registration
returns 403. Omission preserves the previous behavior, including any
separately configured bounded discovery. The backend cannot supply targets.
Use the same response and error handling as for the other membership check.

The owner's group directory and this check share the SDK's
`Client::iter_dialogs` traversal. It requests the ordinary unfiltered list
with the folder selector omitted. Regular, pinned and archived conversations
can appear in the same page. The SDK chooses the offsets. Connector charges
one token per page and one per opening and closing identity check. There is
no fixed page cap. The original HTTP deadline, per-page timeout, traversal
timeout and account rate limit apply. Peer and update metadata stays in
memory for this walk. The retained sender makes the calls.

Only an actual joined supergroup dialog with the exact permitted typed ID
can establish membership. It needs no individual `channels.getChannels`
lookup, username or access hash. A title, migration hint or folder preview
cannot establish membership. Unknown coverage can never establish absence.
Preserve verified matches even when another result is `unavailable` with
reason `inconclusive`. Discard all rows on shared authentication, rate,
cancellation or request deadline errors. Keep writer eligibility, explicit
consent and live send-time checks separate.

After successful owner and binding revalidation, the
`telegram_group_check` event uses stage `joined_list` and includes only
coarse traversal evidence in `joined_list`. The boolean `paginated` indicates
a continuation was attempted. The boolean `complete` describes coverage of
the SDK list. The existing HTTP `complete` field describes whether all
permitted groups have a definite result. These can differ.

| `stop` | Meaning |
| --- | --- |
| `exhausted` | The SDK reached the end with consistent coverage. |
| `count_mismatch` | The reported total disagreed with the walk. |
| `archive_preview`, `collapsed_community` | An archive preview or collapsed community leaves some membership unverified. The directory can still show groups the SDK listed. |
| `invalid_page` | Missing or ambiguous peer metadata or an unexpected reply prevented reliable coverage. |
| `unsafe_offset` | Incomplete or ambiguous tail metadata made continuation unreliable. |
| `repeated` | A peer or pagination position repeated. |
| `upstream`, `timeout` | A page failed or the list ran out of time. |

This evidence contains no target references, names, chat counts, offsets,
hashes, credentials, messages or correlation keys. The separate bounded
discovery option and its row diagnostics apply to the original unmarked
requests.

#### Configure public group resolution

Both checks work with existing direct-mode configuration and retained
connections. Neither check needs a separate migration. Upgrade the direct API before
allowing the new private POST path or adding `group_usernames`. To improve
resolution on fresh sessions, optionally add this map to a registered
backend's entry in `telegram_auth.clients`. The following fictional entry
pins one public username to an independently verified typed ID.

```json
{
  "name": "Example backend",
  "redirect_uri": "https://app.example.org/callback",
  "secret_env": "EXAMPLE_CONNECTOR_CLIENT_SECRET",
  "group_usernames": {"supergroup:42": "example_public_group"}
}
```

Use up to 20 distinct canonical keys from this client's `hosted.group_text_clients`
list. Supply unique bare usernames of 1–32 ASCII letters, digits or underscores,
with no initial digit, `@`, URL or invite. The map never expands permissions.
Only targets within the current `hosted.eligible_groups` ceiling are checked.
Keep any private group out of the username map.

For each configured target, the connector calls `contacts.resolveUsername`
in the same retained session on every check. It requires a full, non-minimal
supergroup matching the exact pinned ID and a usable session-local
[peer reference](https://core.telegram.org/api/peers#access-hash) before
calling `channels.getChannels` for that target. A renamed, reassigned or
ambiguous username cannot redirect the lookup. Verify the pinned ID again
before changing a username. Without a mapping, the connector attempts one
targeted lookup using that account's cached reference or, if absent, the
pinned ID without a stored access hash.
For `group-memberships`, an unresolved peer, inaccessible private group or
ambiguous reply leaves membership unavailable. The older `writer-eligibility`
route defaults to its v0.40.0 aggregate behavior for unmapped targets, including
treating a private denial with a cached nonzero reference as ineligible. Use
the new route for individual membership claims. By default both routes use
only targeted reads. Neither imports invites or uses a bot or another login's
access hash.

Both checks verify the current retained generation, binding and live personal
identity before and after probing. Budget one account token per identity check
and per attempted Telegram lookup under one request deadline. Two targets
require up to four tokens without usernames or six with both usernames pinned.
The limiter refunds only unattempted checks. Smaller buckets may require a
refill within the deadline. By default the bounded stderr queue emits best-effort
`telegram_group_check` records with a fixed stage and outcome. An incomplete
result reports the first unresolved stage without identifying the target.
Keep identifiers, group names, usernames, credentials,
headers, request and response bodies and raw upstream errors out of telemetry.

#### Find permitted groups in the retained chat list

A new login may have no usable reference for a group even when the owner
belongs to it. Telegram [scopes access hashes to a login](https://core.telegram.org/api/peers#access-hash).
Starting in v0.43.0, the operator can enable a bounded fallback on the two
private membership checks. It can find a joined private supergroup without
a public username. It needs no observer account, link from the user, new
proxy route, database migration or extra grant.

**Off by default.** Upgrade the direct API first. After disclosing the list
access to affected owners and obtaining approval, set
`"membership_dialog_discovery": true` in the applicable
`telegram_auth.clients.<id>` registration and restart the API.
Omitting the field or setting it to `false` restores targeted-only checks.
Remove it before returning to an older binary that rejects unknown fields.

The backend cannot enable discovery in a request. Connector checks the
registration's permitted IDs first. It shares one list traversal among
unresolved or inaccessible IDs probed without a stored access hash or a
configured username. A failed cached reference or reassigned username never
falls back to the list. The opt-in also makes
`writer-eligibility` treat ambiguous access denials as unknown.

Telegram's [dialog pages](https://core.telegram.org/method/messages.getDialogs)
include other peers and top messages. Connector discards their contents.
It uses only the pagination coordinates needed to advance and the matching
group references in memory. It does not populate a peer cache, update
recording positions, call history or participant methods, or give the app
the list. The walk stops as soon as every target has an observation.

**Check consent before upgrading a deployment with discovery enabled.**
Starting in v0.43.1 the regular and [archive folders](https://core.telegram.org/api/folders)
share at most six pages of up to 100 dialogs each. Connector checks up to
three pages in each folder first. If one folder ends or cannot continue,
the other can use the remaining pages, up to five in either folder. When
both folders have more pages, each still gets three. If the current notice
promises a maximum of three pages per folder, update it and obtain consent
for the revised limit before using discovery. Otherwise keep discovery off.

Pagination starts with pinned chats included. Further pages exclude pins.
When the last dialog lacks a usable offset, Connector searches backward for
a single unpinned peer with a matching top message ID and date. A repeated
offset stops that folder. A rejected continuation can still leave the other
folder usable. Conflicting observations stay unresolved.

Only an exact channel-namespace dialog with a full supergroup record and
usable reference qualifies for a fresh `channels.getChannels` check in the
same session. The two observations must agree. A missing dialog, incomplete
walk, forbidden record or conflicting evidence cannot prove nonmembership.
Keep `unavailable` rows separate from verified results, including for a
private group outside the owner's list. A verified public username pinned
to the same ID can support a separate targeted check for a nonmember.
Membership alone grants no join or sending rights.

Budget one additional token per list page and one per attempted recheck.
Two unmapped targets cost four calls if the initial probes suffice, seven
when both are found on the first page and up to twelve over both folders.
The original HTTP deadline and shared rate limit still apply. Honor
`Retry-After` on HTTP 429. Never treat a failed check as an empty list.

##### Diagnose an incomplete check

For temporary troubleshooting, set `"membership_discovery_diagnostics": true`
on the same registration and restart the direct API. It has no effect when
discovery is disabled. Remove this field before returning to v0.43.0.
Neither setting is accepted in an HTTP request.

After the closing identity, permission and binding checks pass, the
`telegram_group_check` stderr event can include a `discovery` object.
Its `main` and `archive` fields describe why each folder stopped.

| Folder result | Meaning |
| --- | --- |
| `not_started`, `targets_found` | No page needed, or every target already had an observation. |
| `terminal` | Telegram returned a final page. |
| `page_budget` | The combined limit stopped a folder with a continuation. |
| `cursor_missing`, `no_progress`, `cursor_rejected` | The next offset was unusable, repeated or refused. |
| `not_modified`, `failed` | No usable page was returned or an upstream fault stopped the walk. |

Each entry in `discovery.rows` carries only a one-based `ordinal` in sorted
permitted-group order for that check, a `stage` and an `outcome`. A direct
probe or public-name lookup uses `direct` or `alias`. A list lookup uses
`not_seen`, `missing_hash`, `rejected_peer`, `conflict` or `recheck`.
The outcome is `verified` for either proven membership state or the
unavailable reason. A `not_seen` row cannot establish nonmembership even
when both folders returned final pages. The HTTP `complete` field continues
to describe the evidence for the requested groups.

Use the event transiently. Disable the option after diagnosis. Keep these
events out of long-term logs and analytics. Never attach identifiers,
chat counts, offsets, hashes, names, credentials, messages or raw errors.

#### Join selected public supergroups

In v0.42.0 a registered backend can ask the verified owner to review a
selection. Only the owner can authorize a join on the Connector's HTTPS page.
Membership reads retain their v0.41.0 behavior. No link, login, existing grant
or backend request constitutes consent. Joining can disclose membership or a
request to other people. It creates no login, writer grant, token or message.
The bounded diagnostics queue reports only the join HTTP stage and status
under `telegram_join_http`. A successful HTTP response alone cannot establish
membership. Never record the authorization URL, callback parameters, request
or response bodies, identities or group names.

**Operator setup.** Leave `telegram_auth.clients.<id>.join_groups` omitted or
set to `[]` to keep joins off. In an independently approved direct writer
deployment, verify each bare public username and numeric ID before configuring
them. This fictional registration illustrates two approved targets.

```json
{
  "name": "Example backend",
  "redirect_uri": "https://app.example.org/callback",
  "secret_env": "EXAMPLE_CONNECTOR_CLIENT_SECRET",
  "group_usernames": {"supergroup:42": "example_one", "supergroup:43": "example_two"},
  "join_groups": ["supergroup:42", "supergroup:43"]
}
```

Each of the 1–20 distinct canonical refs must be pinned in this client's
[`group_usernames`](#configure-public-group-resolution), listed in its
`hosted.group_text_clients` entry and allowed by the `hosted.eligible_groups`
ceiling. Invalid lists fail startup. The writer master switch
(`hosted.sending_enabled`) and stable `TELEGRAM_API_GROUP_SEND_KEY` are also
required for operation. Enable the two [join route sets](#https-edge-and-login)
only after reviewing these capabilities. Without verified pins, keep joins
off and offer a manual recheck.

Only public supergroups qualify. The pinned [layer 233 schema](https://codeberg.org/Lonami/grammers/src/commit/e61cf8585e1e9969ab81eda9fb4725a1500e2d86/grammers-tl-types/tl/api.tl)
shows that an ordinary `chatInvite` preview from
[`messages.checkChatInvite`](https://core.telegram.org/method/messages.checkChatInvite)
omits the numeric target ID. A matching title cannot establish the pin.
Private invitations remain manual. The Connector accepts no invite or foreign
access hash, never calls [`messages.importChatInvite`](https://core.telegram.org/method/messages.importChatInvite),
never pays, bypasses administrators or continues through a WebView.

**Create the intent.** Offer selection only for confirmed nonmembers of
independently enabled groups. Require a full retained sign-in first. The
backend takes the verified ID and binding from its own current session.
Persist the exact selection, a fresh `state` (32 random bytes in unpadded
base64url) and the operation ID against the initiating browser session before
POST. Use current Unix seconds, a hyphen and 16 random bytes as 32 lowercase
hex digits. New IDs can be up to 120 seconds old or 30 seconds ahead. Use
the exact registered callback. All values below are synthetic.

```http
POST /v1/telegram/group-join-intents HTTP/1.1
Authorization: Basic <registered-backend-credentials>
Content-Type: application/json

{
  "telegram_user_id": "101",
  "session_binding": "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8",
  "operation_id": "1798329600-6b8238aa3af34bbf9b04a1fa5851343c",
  "state": "ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8",
  "redirect_uri": "https://app.example.org/callback",
  "group_refs": ["supergroup:42", "supergroup:43"]
}
```

HTTP 201 returns the review URL and a five-minute expiry in Unix seconds.

```json
{
  "authorization_url": "https://connect.example.org/account/join#QEFCQ0RFRkdISUpLTE1OT1BRUlNUVVZXWFlaW1xdXl8",
  "expires_at": 1798329900
}
```

**Review and decide.** Open only the exact configured HTTPS origin and
`/account/join` path in the owner's browser. Keep the fragment out of storage,
logs and analytics. The page clears it from history, fetches `GET /v1/session`
and posts `{"intent":"<fragment>"}` to `/v1/telegram/group-join-review`.
If necessary, sign in separately at `/account` with the same retained account,
then return and review again before expiry. Replacing the connection invalidates
the request. Both browser POSTs require the owner cookie, exact Origin and
current `X-CSRF-Token`. Never relay these through the app.
After a throttled review the owner can try the read again once `Retry-After`
has elapsed. This never extends the original expiry.

The owner sees the app name and ID, Telegram user ID and each selected group's
typed ref, pinned username, verified title when actionable and proposed action.
Only `join` and `request_approval` can proceed. `already_member` and
`unavailable` stay inactive. The page submits
`{"confirmation":"<one-use-value>","approve":true}` to
`/v1/telegram/group-join-decision` only on an affirmative choice. Cancel sends
`approve: false` and performs no join. HTTP 200 returns `redirect_uri` with
`state` and `operation_id`. Decline adds `error=access_denied`. Verify the
initiating session, owner, state and ID once, including on decline. The
callback carries no authorization code or membership proof.

Before each write the Connector rechecks the owner, session generation,
binding and policy. It resolves the public username and checks membership
in that same session. The exact full supergroup ID, usable
[peer reference](https://core.telegram.org/api/peers#access-hash), title and
approval requirement must still match the review. Changed or unverified
targets are skipped. The Connector records dispatch durably before submitting
[`channels.joinChannel`](https://core.telegram.org/method/channels.joinChannel)
once through the [non-retrying sender](../vendor/grammers-mtsender/README.md).
Exactly-once delivery at Telegram cannot be guaranteed. Cancellation, expiry,
revocation or flood limits stop further submissions. Successes are never undone.

**Recover by status.** After the callback or any lost reply use the original
ID on the private backend. Never automatically repeat creation or a decision.

```http
POST /v1/telegram/group-join-status HTTP/1.1
Authorization: Basic <registered-backend-credentials>
Content-Type: application/json

{
  "telegram_user_id": "101",
  "session_binding": "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8",
  "operation_id": "1798329600-6b8238aa3af34bbf9b04a1fa5851343c"
}
```

HTTP 200 includes one row per originally selected ref in lexicographic order.
Check the operation ID and exact set of refs. Discard malformed replies,
duplicates, missing rows and extra targets. In this example the second group
still requires administrator approval.

```json
{
  "operation_id": "1798329600-6b8238aa3af34bbf9b04a1fa5851343c",
  "expires_at": 1798329900,
  "state": "finished",
  "groups": [
    {"group_ref": "supergroup:42", "outcome": "joined", "membership": "member"},
    {"group_ref": "supergroup:43", "outcome": "pending_approval", "membership": "not_member"}
  ]
}
```

`awaiting` means undecided, `approved` means work may be in progress, and
`declined` or `expired` ends an unapproved intent. These states return
`membership: not_checked`. Only `finished` triggers live membership checks.
Submissions have ended, but some groups can remain unresolved. Keep current
`member`, `not_member` or `unavailable` evidence separate from each outcome.

| Outcome | Consumer handling |
| --- | --- |
| `not_attempted` | No recorded dispatch. Check the operation state before offering any further action. |
| `dispatching` | Submission may have occurred. Check status later. |
| `joined`, `already_member` | Membership was confirmed. Use fresh evidence before separate writer consent. |
| `pending_approval` | Telegram RPC 400 `INVITE_REQUEST_SENT` records an administrator request. Wait for membership. |
| `delivery_unknown` | Submission or its effect is uncertain. Reconcile only by reading status. |
| `manual_required` | Unsupported continuation. Leave it to the owner in Telegram. |
| `unavailable` | Could not safely verify the target or action. Never redirect to an unverified group. |
| `refused` | Telegram refused the operation. Do not bypass restrictions. |
| `rate_limited` | Observe the account cooldown before checking again. |

An accepted join without verified membership is `delivery_unknown`. A negative
check immediately after an approval request leaves `pending_approval` intact.
Only verified membership resolves either to `joined`. Negative or inconclusive
evidence keeps these targets blocked even under a fresh ID. Restart expires
awaiting intents and finishes approved work, marking interrupted dispatches
`delivery_unknown`. Unresolved evidence survives expiry, unlink and restart.
Resolved operations remain available for 24 hours after settlement or the
end of an applicable account cooldown, whichever is later. Access requires
the original client, owner, binding, generation and policy. A policy or connection change
can make evidence inaccessible while an unresolved overlap still blocks new
requests for that account, including through other registered apps.

| HTTP error | Consumer handling |
| --- | --- |
| 400 or 413 | Correct malformed or oversized input. Reject unknown fields, empty selections, duplicates and caller-provided locators. |
| 401 or 403 | Check backend authentication, owner proof, current retained connection and policy. A mismatched binding returns 403. |
| 404 or 409 | Operation hidden, stale, replayed or overlapping. Changing the selection under an existing ID fails. Never infer that nothing was submitted. |
| 429 | Honor `Retry-After` in seconds. Flood waits apply across the owner's join operations, including finished status checks, and survive restart. |
| 503, 504 or lost response | Preserve the original ID. Check status later without resubmitting. |

Each HTTP call has one `hosted.request_seconds` budget. Dispatch also stops at
the earlier of owner and intent expiry. Budget one account token per Telegram
call. Review and a finished status each cost up to two identity checks plus
two reads per group. Allow up to eight calls per actionable group on approval,
including identity checks, resolution, submission and membership recheck.
Limit intent requests to 128 per client per five minutes. The ledger holds up
to 128 operations per owner and 10,000 per root. Avoid tight status polling.
Log only coarse stage and outcome categories, never IDs, group details,
URLs, credentials, headers, bodies or Telegram replies.

#### Manage sending access

In a separately approved writer deployment the master switch, stable dispatch key,
client group map and deployment ceiling must all permit sending. The user must
approve live joined supergroups. A successful `identity telegram.group_send`
exchange yields only the restricted writer scope, exact groups, generation and
revision. Use the [existing publication and recovery contract](#obtain-consent-and-send).
Store credentials encrypted per account and backend. One family per client and
generation has a five-minute access lifetime and a 30-day absolute limit.
Serialize refresh requests. Each rotation invalidates the previous access token.
Replaying a spent refresh token revokes the family. Reconnect on expiry, lost
refresh response or the 20,000-rotation cap. A changed grant invalidates the old
family. On restart, suspended, expired, removed or narrowed bindings lose access.

* Browser logout ends the owner session. Website logout separately ends the
  application session.
* Revoke an app's sending rights from the owner page by replacing its grant
  with an empty list and the expected generation and revision. The backend
  can also revoke its own access or refresh token. Both actions leave persistent
  sign-ins active. Empty revocations work while sending is off.
* Unlink retires the generation and removes all app access. The connector keeps
  uncertain sessions for bounded remote logout attempts for up to 24 hours.
  Retry delays start at 30 seconds and double up to an hour. A longer Telegram
  wait takes precedence within the retention window, including across restart.
  Check Telegram **Settings → Devices** and terminate any remaining session
  manually, including after abandoned sign-in, device revocation or a crash.

Rotate a backend secret by pausing new transactions, revoking existing families,
updating its secret on both sides and restarting the isolated API. Rotating a
Basic secret alone does not invalidate an issued bearer. For emergency removal,
withdraw private routes and disable the client ceiling before restart. Keep the
dispatch fingerprint key stable across ledger recovery. For rollback, withdraw
native routes, revoke backend access, unlink retained sessions, verify Devices
and restore the previous isolated, disabled OIDC writer with its original
configuration. Preserve newer receipt history. Never copy a previous ledger
over newer operations. The OIDC recorder and provider can remain unchanged.

## Identity provider and registrations

The following setup uses the default OIDC mode.

Use an HTTPS OpenID issuer with discovery, asymmetric JWT signing keys, authorization code with S256 PKCE and OAuth token exchange. Set distinct HTTPS resource identifiers for the API and the gateway, such as `https://service.example/v1` and `https://mcp.example/mcp`. The gateway requires the public `/mcp` path in its resource identifier. Access tokens use type `at+jwt`, an exclusive resource audience, and signed `iss`, `sub`, `client_id`, `scope`, `iat`, `exp` and `jti` claims. Pick `RS256`, `ES256` or `EdDSA` explicitly. Publish rotated keys under distinct `kid` values and overlap their availability until outstanding credentials expire. The signing key cache lasts five minutes and unknown-key refreshes are limited to one per five seconds. [JWT access tokens](https://www.rfc-editor.org/rfc/rfc9068.html)

| Registration | Provider configuration |
| --- | --- |
| Account page | Confidential browser client with an exact HTTPS callback at `/auth/callback`, Basic authentication at the token endpoint, an ID token for that browser client and an API-audience access token. Request `openid telegram.link telegram.read`. The page uses PKCE, state and nonce. |
| Direct API clients | Registered client IDs and their exact redirect URIs. Request the API resource and `telegram.read` or `telegram.send` as needed. |
| Remote MCP clients | Independently registered clients with their own redirect URIs. Follow the gateway's bearer challenge to `/.well-known/oauth-protected-resource/mcp`, then authorize at the listed issuer for the MCP resource. |
| Gateway | Confidential token-exchange client authenticated with HTTP Basic. Set `authority.gateway_actor` to this registration's client ID. Return `token_type` of `Bearer` and `issued_token_type` of `urn:ietf:params:oauth:token-type:access_token`. The API-audience bearer is valid for at most five minutes, bounded by the incoming credential's expiry. Set signed `act.sub` to the configured gateway actor and `client_id` to the originating client. Grant only the requested subset of its read/send scopes. |

The service maps accounts by verified issuer and subject. If the issuer uses pairwise subjects, configure `subject_claim` with a stable, issuer-signed user identifier present in the browser ID token and both audiences' access tokens. Check the same person and originating client survive an exchange. A mismatch refuses the request before the gateway calls the API. API and MCP discovery are public, and both resources send a metadata URL in a bearer challenge. [OIDC](https://openid.net/specs/openid-connect-core-1_0.html) · [Token exchange](https://www.rfc-editor.org/rfc/rfc8693.html) · [MCP authorization](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization)

## Start the processes

Download the `telegram-api` and `telegram-mcp-http` archives for your hosts from
the same [GitHub release](https://github.com/nimec77/telegram-connector/releases).
[Verify and extract each archive](../README.md#installation). Run each executable
with `--help` before configuring the services. Use its absolute path in place of
`./target/release/...` in the commands below.

To build from source, use separate builds from the workspace root with the
pinned toolchain and lockfile.

```sh
cargo build --locked --release -p telegram-api --features service
cargo build --locked --release -p telegram-mcp-http
```

Create a private API JSON file using your issuer registrations and Telegram application credentials. List the browser registration and each originating API or MCP client in `hosted.registered_clients`. Owners discover conversations from their linked Telegram account. New links start with empty client grants and zero groups selected for recording.

`hosted.eligible_channels` and `hosted.eligible_groups` are optional operator restrictions. Omit a field to let owners select from their joined conversations. An explicit empty array blocks that category. A populated array restricts access to those IDs or typed group references. JSON `null` is invalid. The channel list accepts up to 10,000 positive decimal ID strings without leading zeros. The group list accepts up to 20 typed references. Previously saved client grants can retain or remove excluded entries, but the service refuses new excluded selections. Record permissions for the intended AI-facing use separately from account and client grants. [Telegram API terms](https://core.telegram.org/api/terms) · [Content terms](https://telegram.org/tos/content-licensing)

```json
{
  "listen": "127.0.0.1:3000",
  "authority": {
    "issuer": "https://issuer.example",
    "api_audience": "https://service.example/v1",
    "mcp_audience": "https://mcp.example/mcp",
    "gateway_actor": "telegram-mcp-gateway",
    "algorithms": ["RS256"]
  },
  "browser_client_id": "telegram-account",
  "browser_callback": "https://service.example/auth/callback",
  "hosted": {
    "data_root": "/srv/telegram-private",
    "telegram": {"api_id": 12345, "api_hash": "REPLACE_WITH_PRIVATE_APP_HASH"},
    "registered_clients": ["telegram-account", "personal-reader", "remote-assistant"],
    "client_names": {"telegram-account":"Account browser","personal-reader":"Personal reader","remote-assistant":"Remote assistant"},
    "group_changes": {"retention_seconds": 86400, "retention_bytes": 67108864},
    "discovery_clients": [],
    "author_avatar_clients": [],
    "sending_enabled": false,
    "max_accounts": 64,
    "max_in_flight": 256,
    "idle_seconds": 300,
    "request_seconds": 30
  }
}
```

Provision `data_root` on encrypted persistent storage owned by the API service user. Keep the directory private (0700) and configuration/session files private (0600). The API takes an exclusive root lock, opens its SQLite metadata database and assigns a separate private MTProto session path per link generation. Store encrypted backups under the same controls. Exclude this volume from source control, static file serving and diagnostic archives. Inject the browser client secret as `TELEGRAM_API_OIDC_SECRET` through the service manager.

**Upgrading an existing deployment.** Earlier releases treated an omitted channel allowlist as empty. Set `"eligible_channels": []` before upgrading if you relied on omission to deny channel reads. Existing client grants continue to apply. In particular, a direct client's `all_joined` grant follows current Telegram membership when the ceiling is omitted. To keep recording a previously configured group, its account owner must explicitly select it for recording after upgrade. Existing journal entries remain subject to retention. Changes during a recording pause cannot be reconstructed from the journal.

Create a second private JSON file for the gateway. Use the same authority settings and inject the exchange client secret as `TELEGRAM_MCP_EXCHANGE_SECRET`. Set `api_origin` to a bare HTTPS origin or numeric loopback HTTP origin. The gateway adds the `/v1` paths itself. Both services bind loopback behind the edge.

```json
{
  "listen": "127.0.0.1:3001",
  "authority": {
    "issuer": "https://issuer.example",
    "api_audience": "https://service.example/v1",
    "mcp_audience": "https://mcp.example/mcp",
    "gateway_actor": "telegram-mcp-gateway",
    "algorithms": ["RS256"]
  },
  "api_origin": "http://127.0.0.1:3000",
  "timeout_seconds": 30
}
```

```sh
./target/release/telegram-api /etc/telegram-private/api.json
./target/release/telegram-mcp-http /etc/telegram-private/gateway.json
```

Run the commands as separate services. `GET /readyz` on the API returns 204 after initialization and 503 while draining. `GET /livez` on the gateway returns 204 without accessing a Telegram account. Per-account sessions open on demand. `hosted.max_in_flight` bounds concurrent API handlers (1–1,024). `hosted.max_accounts` bounds resident clients, including startup and shutdown (1–256). `idle_seconds` ranges from 1 to 3,600 and `request_seconds` from 1 to 120. Optional `hosted.rate_limiting` sets the policy shared by each account generation's direct and delegated callers. The gateway's configurable deadline is 1–120 seconds and includes verification, exchange, capability lookup and the API operation. The API bounds the local operation by credential expiry. A verified delegated caller can shorten that budget with `X-Telegram-Deadline-Unix-Ms`, for which the API subtracts 100 ms to allow for clock skew. Keep both service clocks synchronized.

On SIGINT or SIGTERM the API stops admission, ends account readers and senders even when requests hold leases, and gives the HTTP listener and account tasks one shared ten-second drain deadline. Clients must open fresh streams after a restart. Restart the gateway independently when its issuer settings or exchange secret change.

### Upgrade to group journal schema 4

The API automatically migrates the journal on open, even when thumbnail
reads are disabled. The v0.34.0 API accepts journals only through schema 3.
Before rollout, review schema 4 support in deployment checks,
including the TaxMax updater. Keep the existing checks in place until that
review is complete. The account and ride databases need no migration for this fix.

Stop the API and verify a consistent encrypted backup of the data root, including
the journal, cursor key and session checkpoints. Rehearse the upgrade and rollback
on a copy. To roll back, stop the new service and restore the matching pre-upgrade
data and binary together. Changing the version number alone is unsafe. Reconcile
any activity since the backup with downstream readers. After rollout, check
period IDs, replay state and saved cursors, then watch naturally arriving changes
for continued capture and duplicate events.

### HTTPS edge

Route the API hostname to port 3000 and the MCP hostname to port 3001. Preserve the registered public Host, HTTPS Origin, Authorization, Accept and MCP headers, and forward the matching protected-resource discovery paths. Replace the incoming `X-Real-IP` header at the trusted edge with the observed client IP for link admission. Keep callback and content request query strings, authorization, cookies, media handles, bodies, phone numbers, codes and passwords out of access logs. Set body and header timeouts on the edge. Allow a raw upload body only up to the selected service limit. Disable automatic upstream retries for mutations.

For an NGINX API server, the following locations illustrate settings for live streams, group changes and uploads inside a TLS virtual host. Configure downstream idle timeouts above the heartbeat interval wherever an intermediary observes the stream. Keep gzip, caching and response buffering disabled throughout the SSE path so disconnects and slow downstream writes reach the API. Configure the other API and MCP locations with the same no-retry and header policy. [NGINX proxy buffering and timeouts](https://nginx.org/en/docs/http/ngx_http_proxy_module.html) · [NGINX downstream send timeout](https://nginx.org/en/docs/http/ngx_http_core_module.html#send_timeout)

```nginx
location = /v1/events {
    proxy_pass http://127.0.0.1:3000;
    proxy_http_version 1.1;
    proxy_set_header Host $http_host;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_buffering off;
    proxy_cache off;
    proxy_next_upstream off;
    proxy_ignore_client_abort off;
    proxy_read_timeout 45s;
    send_timeout 10s;
    gzip off;
}

location ^~ /v1/groups/ {
    access_log off;
    proxy_pass http://127.0.0.1:3000;
    proxy_http_version 1.1;
    proxy_set_header Host $http_host;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_cache off;
    proxy_next_upstream off;
    proxy_read_timeout 45s;
}

location = /v1/uploads {
    proxy_pass http://127.0.0.1:3000;
    proxy_http_version 1.1;
    proxy_set_header Host $http_host;
    proxy_set_header X-Real-IP $remote_addr;
    client_max_body_size 100m;
    proxy_request_buffering off;
    proxy_next_upstream off;
}
```

## Link an account and grant a client access

Open `/account` and sign in via `/auth/start`. The callback establishes a Secure, HttpOnly, SameSite=Lax owner cookie and redirects to `/account`, where you can enter the Telegram phone number, code and optional two-step password. A link challenge lasts up to five minutes. The browser session lasts at most fifteen minutes and expires on process restart. Owner mutations require the HTTPS Origin, the session's `X-CSRF-Token` and `telegram.link`.

Open **Conversations** and search for a Telegram group or channel by name. Select it to read its messages or see which permission it needs. A supergroup appears once. Expand its details to find the typed peer reference and client IDs.

Under **Access and recording**, choose **Read in this browser** for the signed-in browser registration. Choose **Allow an application to read** and select the intended client to give that application access. For a supergroup, the application can receive Telegram history and recorded changes independently. Optional `hosted.client_names` entries provide display names for registered IDs. For a basic group, select **Start recording new messages** to capture future changes. Review and save the choices, then check the messages in the same panel. Sending is a separate grant in **Account settings**. Only the service operator can change deployment restrictions or the browser registration’s OAuth scopes.

Broadcasts and supergroups support Telegram history. Recorded groups can show retained message text, including edits and deletions. An empty new recording shows when it started. Selections upgraded from v0.29.0 can have an unknown start time. Gaps and expired entries limit the available history. Refresh to recheck access and read the current messages. If the recording changes while you are paging back, the reader returns to the latest page so it can apply edits and deletions.

The same-origin `GET /v1/account/conversations` accepts `q` (name substring), `offset` and `limit` (1–100). It returns the generation, matching total, typed peers, policy flags and registered clients. The existing `/v1/account/channels` and `/v1/account/groups` owner directories remain available. Directory access requires `telegram.link`. Reading content also requires `telegram.read` and the browser registration's own grant. For recorded text, request `GET /v1/account/groups/{group_ref}/messages` using the owner session.

To edit grants directly, read `GET /v1/account/grants/{client}` and then `PUT` to the same path. A new link starts with revision 0. Include the owner cookie, HTTPS Origin, CSRF token, current `generation` and returned `revision` as `expected_revision`. On HTTP 409, reload the current grant and review the changes.

```json
{"generation":"COPY_FROM_GRANT_RESPONSE","expected_revision":0,"read":{"kind":"channels","channel_ids":["42","73"]},"send_enabled":false}
```

Use `none`, selected `channels` or `all_joined` for the read grant. Delegated MCP reads require the explicit `channels` form. Both the owner grant and deployment eligibility must admit each channel, and Telegram membership and peer eligibility are checked by the operation. A missing and a foreign channel receive the same unavailable-resource response. Only clients also listed in `discovery_clients` can use public discovery, and results still pass through their effective channel grant. Direct and delegated operations use the same linked account's limiter. The process retains its budget across idle eviction and initializes it conservatively on restart. Replacing a grant invalidates that client's current preview and upload handles and ends its streams.

Unlink retires the active generation locally and invalidates its handles and streams. The API attempts remote logout while retirement is pending. If cleanup cannot complete within its one-day retention window, `manual_revocation` or `linked_with_manual_revocation` asks the owner to terminate the retired Telegram session in Telegram's Devices settings. A newer link uses a different generation.

## Read, preview and send

Use the API bearer in an Authorization header. Channel IDs are positive decimal strings and message IDs are positive channel-local integers. A history or search response can contain partial results. Inspect its continuation, timeout and per-channel errors. Batch responses distinguish missing message IDs from existing messages omitted to fit the response budget. The channel metadata, search, history, batch, stats, link and transcription contracts are in the [OpenAPI contract](../crates/telegram-api/openapi/v1.yaml).

`POST /v1/media/previews` accepts a channel, message IDs and an optional maximum dimension (default 1280 px, clamped to 64–2048). Successful items carry an opaque handle and JPEG metadata. An item can fail independently. Fetch a successful result at `GET /v1/media/{handle}` under the same caller and current grant. Handles expire within five minutes or at credential expiry. The MCP equivalents return `telegram-media://preview/{handle}` links that clients read using `resources/read`. Opening a link checks authorization again.

To download one full attachment, call `POST /v1/media/files` with a read-authorized
API bearer and the channel-local message ID.

```json
{"channel_id":"42","message_id":123}
```

The response includes `handle`, `mime_type`, `size_bytes` and an optional display
filename. Fetch `GET /v1/media/files/{handle}` with the same caller credentials
to receive the binary file. Original downloads support up to 6 MiB, subject to
the configured Telegram download limit. The handle expires within five minutes
or at credential expiry. Opening it checks the current grant and channel access.
MCP clients call `download_message_file` with the same arguments, then read the
returned `data.resource_uri` using `resources/read` and base64-decode the blob.

General-purpose sending requires `hosted.sending_enabled`, the originating client's account-generation `send_enabled` grant and an API or MCP credential with `telegram.send`. A send-only client can target any supported peer writable by that linked account, including a peer outside its read grant. Choose the recipient per call. Send plain text with `POST /v1/messages/send` or the MCP `send_message` tool.

```json
{"recipient":{"kind":"peer","namespace":"channel","id":"42"},"text":"Build complete."}
```

For media, stage raw bytes with `POST /v1/uploads` and a matching Content-Type. Supported image types are JPEG and PNG (10 MiB limit). Supported audio/video types are MPEG audio, M4A, AAC, Ogg voice and MP4 video (100 MiB limit). The API checks the observed byte count and media type, then returns `upload_handle`. Receiving, validating and retained uploads share a limit of two objects per caller and originating client, 128 objects across the service and 200 MiB of incoming upload data. Send staging has its own limit of two concurrent media snapshots and 200 MiB. A handle belongs to the caller, originating client, account generation and grant revision. It expires after five minutes. Grant changes and unlink cancel uploads still being accepted. On restart the API purges its private upload files under the data-root lock, including when sending is disabled. Use the same identity to submit `POST /v1/messages/send-media` or the MCP `send_media` tool.

```json
{"recipient":{"kind":"saved_messages"},"upload_handle":"REPLACE_WITH_RETURNED_HANDLE","media":{"kind":"image"},"caption":"Latest chart"}
```

A successful send returns the chosen recipient, UTC date and message ID. Read failures can be retried according to their code and `Retry-After`. For a send failure, inspect `error.delivery` in REST or `error.delivery_state` in MCP. `not_sent` confirms no delivery. `unknown` is nonretryable. After an interrupted response, confirm delivery in Telegram before deciding whether to send again.

## Personal supergroup writer

This optional API is for a confidential backend that confirms **one exact draft,
one destination and one personal account** with the person before each action.
Leave the monitoring deployment read-only. Use a separate API process, private
encrypted data root and session per linked person. Never copy an observer session
or its peer access data. The [OpenAPI contract](../crates/telegram-api/openapi/v1.yaml)
and [offline TaxMax examples](fixtures/group-sends/README.md) cover the five routes.
There is no corresponding gateway or stdio tool.

### Register and isolate the writer

1. Register the owner browser for linking and a **different** confidential direct
   client for the backend. Require the API resource, authorization code flow,
   S256 PKCE, one-time state and exact redirects. Issue only `telegram.group_send`
   among connector scopes to this client. Do not exchange these tokens. Verify
   the stable issuer and subject match the browser login, including any configured
   `subject_claim`. Protect each user's credentials separately on the backend.
   Keep them out of the browser, bot and Mini App.
2. Use an operator-controlled writer configuration. The following fictional
   fragment belongs inside `hosted`. Keep the existing Telegram, identity and
   data-root settings private. Omission of the map disables the capability.
   An empty group set suspends one registration while preserving its restriction.

   ```json
   {
     "registered_clients": ["telegram-account", "taxmax-group-writer"],
     "sending_enabled": true,
     "eligible_groups": ["supergroup:42"],
     "group_text_clients": {"taxmax-group-writer": ["supergroup:42"]},
     "group_send_generation_limit": 500,
     "group_send_instance_limit": 50000
   }
   ```

3. Supply `TELEGRAM_API_GROUP_SEND_KEY` through secret management. Generate at
   least 32 independent random bytes and encode them as hex. Keep the same value
   across restarts and protect its backup separately. The service checks a minimum
   length of 32 bytes and binds the key to the ledger. A missing or changed key
   blocks an enabled writer. Embedders call `HostedConfig::set_group_send_key`.
4. Check that the browser cannot obtain a send token and no broad clients or
   historic broad grants can write on this instance. A listed writer cannot use
   ordinary grants, reads, uploads, linking or delegated tools, even with an older
   token. The master switch also controls ordinary sending for other clients.
   Revoke old credentials and grants before removing or repurposing a client ID.
   Exclude request bodies, headers, addresses, path identifiers and OAuth data
   from access logs and traces. Disable automatic mutation retries at every hop.

### Obtain consent and send

Use the HTTPS owner page to link the account and select **Personal group messages**.
The owner sees that the server holds a broader Telegram session and that the app
can see the numeric Telegram ID and post as that user. Nothing starts selected.
The owner can review `GET /v1/account/group-send-grants/{client}` and PUT a full
replacement with generation and expected revision using the owner cookie, Origin
and CSRF header. The initial revision is zero. An empty replacement revokes access
and advances the revision, including when Telegram's directory is unavailable.
Each client can select up to 20 distinct canonical supergroups within the operator
map and any `eligible_groups` ceiling. Recording and reading remain separate.

Use one direct bearer in the Authorization header for the next three routes.
Omit cookies and query strings. Use JSON within the 16 KiB request cap.

| Call | Backend obligation |
| --- | --- |
| `GET /v1/group-sends/context` | Compare the consented `telegram_user_id` with the independently verified login ID. Invalidate a mismatched pairing. The snapshot provides the current generation, revision and permitted groups. |
| `POST /v1/group-sends` | Supply the confirmed operation ID, expected generation, revision, verified personal ID, one group and exact plain text. Omit the reply field for a root. A reply requires a positive integer message ID in this supergroup. |
| `GET /v1/group-sends/{operation_id}` | Recover an outcome under the same principal, client and generation with continued access to the original group. After any missing, malformed or timed-out response, query this endpoint even if no acknowledgement arrived. |

Before submission, persist one ID per confirmed intent across double clicks.
Use current Unix seconds, a hyphen and 32 lowercase hex digits from 16 random
bytes. New IDs must be at most 120 seconds old and at most 30 seconds ahead.
Check the verified ride, author and parent in the backend. Never trust a sender,
destination or reply supplied directly by an untrusted frontend. Use CSRF and
Origin checks, verify Mini App credentials and disable writes in preview.

The connector verifies the live session's own user ID, joined non-forum supergroup,
posting identity and reply target under a single deadline. It explicitly selects
self. Unsupported, ambiguous, paid or anonymous posting stays unavailable. No
media, formatting, previews, splitting or scheduled posting is available here.
Text must be nonblank and at most 4,096 UTF-16 units. The application is responsible
for asking the user to confirm each send.

#### Private supergroup sender checks

Both authentication modes use the same restricted writer. A successful
`channels.getSendAs` response must list the verified user exactly once and
allow that user to post. An empty list, a channel with the same numeric ID,
or an unmet Premium requirement cannot grant access. An eligible listed user
can explicitly override a channel default.

Only **400 `PEER_ID_INVALID` from `channels.getSendAs`** permits two additional
reads under the original deadline. The error alone proves neither membership
nor permission. For a joined private supergroup, the writer checks
`channels.getFullChannel` and `channels.getParticipant` for self. It requires
consistent group and account records, an active member, and an absent or
matching personal `default_send_as`. Administrator and creator rights must agree
and explicitly exclude anonymous posting. Public aliases, location or chat
links, forums, paid or restricted membership, text bans and conflicting or
incomplete evidence block this path. Insufficient evidence yields
`not_sent` with `send_forbidden`. Authentication, timeout and rate-limit
failures retain their own categories.

The initial `channels.getChannels` lookup must return exactly one group.
The `chats` list from `channels.getFullChannel` must include that supergroup.
Participant and reply lookups may omit it. In each of these three lists, the
writer ignores unrelated peers and accepts repeated records for the target
only if they are identical and pass the same checks against the initial group.
Duplicate personal identities still block dispatch.

On this path, a reply lookup that contradicts the verified group or personal
account also blocks dispatch, even if the parent message still exists.
The writer checks the reply target and rechecks authorization before a single
submission with explicit `InputPeerSelf`. It never changes the account default
or retries with another identity. A final 400 `SEND_AS_PEER_INVALID` yields
`not_sent` with `send_forbidden`. A final `PEER_ID_INVALID` leaves delivery
unknown. Neither restarts sender discovery.

**Live compatibility is unverified.** Keep the writer disabled for affected
groups pending an approved test. A short outgoing acknowledgement establishes
delivery only. Before rollout, independently read the exact acknowledged ID in
the sender's session and verify the group, text, reply target, expected user
in `from_id`, `out=true`, `post=false` and no author signature. Stop on refusal
or uncertainty. Never use ordinary sending as a substitute.

### Recover an outcome

| HTTP result | Action |
| --- | --- |
| 200, `sent` | Save the group, message ID, parent and UTC date. Wait for the independent observer before recognizing any ride action. |
| 202, `pending` | Keep the action disabled. Poll status using `Retry-After`. |
| Stored `not_sent` | Respect any wait hint. Only a new, explicit user action can start another operation. |
| 503, `delivery_unknown` | Stop. Reconcile with independent evidence. Never retry, generate a replacement ID or post through another path automatically. |
| 409 | The preconditions are stale or this ID was used for different input. Refresh context and check the original status. |
| 401, 403 or 404 | Check credentials, consent and generation. Denial, expiry or absence of evidence cannot establish non-delivery. |

A stored refusal might look like this.

```json
{"operation_id":"1798329600-6b8238aa3af34bbf9b04a1fa5851343c","error":{"code":"rate_limited","delivery":"not_sent","retryable":true,"retry_after_seconds":11}}
```

An interrupted dispatch can instead yield the following result.

```json
{"operation_id":"1798329600-6b8238aa3af34bbf9b04a1fa5851343c","error":{"code":"delivery_unknown","delivery":"unknown","retryable":false}}
```

Correlate receipt integers as decimal strings with the observer's group and message
ID. Verify personal author, local parent and the ride projection in either arrival
order. Keep a capture gap distinct from a parser rejection or an ambiguous send.
Text and time alone cannot establish delivery or selection.

### Migrate, suspend and recover the writer

Stop admissions and verify an encrypted consistent backup of the writer root and
key. Rehearse startup on a disposable copy. A nonempty restricted client map
migrates the hosted **accounts.db** from schema 3 to 4 under the exclusive root
lock. Existing links, broad grants and recording revisions survive. New restricted
consent starts empty. Readers without this map stay on their existing account
schema. The group journal has a separate schema 4 and unchanged migration policy.
Keep v3 binaries away from migrated roots.

The ledger binds each owner, client and operation to a keyed fingerprint of the
request. It stores minimal context and outcome evidence without drafts or tokens.
At most one application dispatch is allowed under a stable clock, private key and
single authoritative ledger. Never move the clock backward. A rollback behind
the recorded clock floor blocks writes. A forward jump can expire evidence early.
Terminal records expire after 24 hours. Each maintenance pass prunes at most 500.
Pending operations are never evicted for space. Full quotas return 429. Defaults
are 500 records per generation and 50,000 per instance. In-flight workers use
the configured admission bound, the original request deadline and up to 30 more
seconds for storage. Shutdown retains the shared ten-second drain limit. On
restart an abandoned reservation becomes `not_sent` and an orphaned dispatch
becomes `unknown`. There is no resend queue.

For a disconnect, revoke the app's grant and its OAuth credentials. Full unlink
retires the Telegram generation for all clients. Check Telegram Settings → Devices
for remaining sessions. To suspend the writer, stop admission, revoke grants and
tokens, drain, disable sending and retain restricted registrations with empty
lists. Preserve the ledger and key for reconciliation. Stop on any incorrect
sender or destination, suspected duplicate or data exposure. Fix forward with
writes disabled. Never restore an earlier ledger over later operations, revive
revoked sessions or roll back the reader journal to recover a writer.

## Consume live posts and recover a gap

Open `GET /v1/events?channel_id=42&channel_id=73` with an API bearer and `Accept: text/event-stream`. An owner page can also open a same-origin streaming fetch using its session cookie, a read scope and a grant for the browser client. The API verifies the configured Origin or the browser’s `Sec-Fetch-Site: same-origin` signal. Each distinct requested ID must be a permitted joined broadcast channel. Send credentials in headers. The API validates the entire subscription and captures each head before sending HTTP 200. It delivers ordinary new posts, including captionless media and individual album siblings. Cross-channel events arrive in observation order.

```text
event: ready
data: {"channels":[{"channel_id":"42","head_message_id":104},{"channel_id":"73","head_message_id":null}]}

event: post
data: {"channel_id":"42","message_id":106,"published_at":"2026-11-20T01:02:03Z","text":"New post","media":null}

event: interrupted
data: {"reason":"upstream_disconnected"}

```

`null` means Telegram confirmed an empty channel. Once ready, each channel emits new posts above its captured head. An ID jump alone gives no information about missed posts. Heartbeats are SSE comments. An interrupted frame is best effort. EOF, token expiry, membership loss, a changed grant, service drain or a slow consumer can end the connection. Treat every reconnect as a fresh subscription. The API stores neither consumer positions nor an event archive. The reader can observe a reported disconnection, malformed update or an unrecoverable difference. Upstream events that Telegram or the SDK silently omits cannot be signalled individually.

1. Persist a last-processed message ID per **linked account generation and channel** after processing succeeds. Track link replacement outside the stream using the generation in the owner grant response or an account-owner reset. Start at 0 for a first historical load or a replacement account link.
2. Open a fresh live subscription, read `ready` and begin buffering new posts with a client-side size bound. If the saved position on channel 42 is 100 and the captured head is 104, request `GET /v1/channels/42/messages?after_id=100&through_id=104&limit=100`. Skip channels with an empty or already-processed range.
3. The range is `saved < message_id <= head`. Pages are newest first. Keep both bounds fixed and pass each `next_before_id` as the following page's exclusive `before_id` until the response has no continuation. The inclusive upper bound also accepts 2147483647. Process the retrieved series in chronological order per channel before processing buffered live posts. Deduplicate by linked account generation, channel and message ID.
4. If the connection closes, the live buffer fills, or a partial/timeout response leaves coverage uncertain, restart at the last successfully persisted position. A history read can recover only messages still visible to the account.

Set stream limits under `hosted.events`. Closing the connection releases its account lease and queue reservations. `stalled_write_seconds` applies to writes from the API to its peer. The edge applies its own `send_timeout` to writes to the client. Verify stalled-client behavior through the deployed edge.

| Setting | Default | Accepted range |
| --- | --- | --- |
| `max_channels` (distinct per subscription) | 20 | 1–100 |
| `max_account_subscriptions` | 4 | 1–32 |
| `max_total_subscriptions` | 256 | 1–1,024 |
| `max_queue_items` (per subscriber) | 128 | 1–1,024 |
| `max_event_bytes` | 64 KiB | 80 bytes–1 MiB |
| `max_queue_bytes` (per subscriber) | 1 MiB | `max_event_bytes`–8 MiB |
| `max_total_queue_bytes` | 64 MiB | `max_queue_bytes`–256 MiB |
| `setup_seconds` | 30 | 1–120 |
| `heartbeat_seconds` | 15 | 1–60 |
| `stalled_write_seconds` | 10 | 1–60 |

## Read and replay group changes

For optional latency measurement from socket read through committed journal insertion, see [Group capture timing](group-capture-timing.md). The standard build can report reader timing without modifying the HTTP contract.

In **Account settings**, select up to 20 joined groups for **Record changes**. This is an account-wide choice for the current Telegram link. Separately, grant a registered client access to the groups whose journals it may read. Discovering a group or granting access to a client does not start recording. A fresh link starts with no selected groups.

For owner administration, list joined groups with `GET /v1/account/groups` using the same-origin owner session with `telegram.link`. The same numeric ID can identify different peers, so retain the typed reference, for example `chat:42` or `supergroup:42`. Read the recording selection with `GET /v1/account/recordings` and replace it with `PUT /v1/account/recordings` using the returned `generation`, `revision` as `expected_revision`, and the desired `group_refs`. Saving an empty array stops recording all groups for that link. The separate client grant also uses `group_refs`. Omitting it on a grant update preserves the existing grant. Channel read grants, including `all_joined`, do not grant journal access.

A supergroup has one entry in **Conversations**. Its channel ID selects ordinary message history. Its `supergroup:` reference selects recording and access to the change journal.

Capture runs while the service is active and the linked account is a member of a selected, eligible group. It continues without an HTTP reader. Applying a narrower group allowlist on restart removes excluded groups from the recording selection. If the operator permits one again, the owner can select it to start a fresh recording period. Set `max_accounts` to accommodate actively recording accounts and other concurrent users. Recording observes changes going forward. Importing historical messages is a separate operation.

Stopping a recording also removes replay access to that group's journal, including pending long polls. The client's grant and already retained journal entries remain. If the owner enables recording again, a fresh Telegram update position excludes changes from the stopped period. Older retained entries become readable again subject to authorization and the normal retention limits. An unlink retires the recording choices with the old generation.

### Recording connection keepalive

The standard `telegram-api` binary accepts
`hosted.group_changes.keepalive_interval_seconds`. Omission and an explicit
`60` both use the existing one-minute interval. Supply a JSON integer from
**5 through 60 seconds**. Startup rejects invalid values with the field name
and range, without printing the configuration.

For a five-second interval, merge this fragment into the existing recording
service configuration. Preserve the other `group_changes` fields and grants.

```json
{
  "hosted": {
    "group_changes": {
      "keepalive_interval_seconds": 5
    }
  }
}
```

Each hosted account uses one timer on its main Telegram connection. The
configured cadence starts when the account has a selected, eligible group
with confirmed membership. All recordings on that account share it.
Starting or stopping recording on an open account updates the timer. Losing
the last qualifying group restores 60 seconds. New main connections use the
current setting. Login, cleanup, local stdio, upload pools and other data
centers keep their normal cadence.

Telegram's disconnect delay stays at 75 seconds. The sender can receive
updates between pings. The interval is measured from the previous ping or
connection setup. A shorter interval can make one ping immediately due.
Only one timer ping can be waiting to go out. After a stall the sender
schedules the next ping from the completed frame write.
More frequent pings increase socket traffic and do not guarantee delivery
within five seconds. Keep the journal's 15-second long poll and the existing
membership and rate limits.

#### Verify and roll back

1. During an approved maintenance window, record service readiness, the two
   recording streams' saved cursors and current coverage. Install a compatible
   binary **before** adding the key. The published v0.36.0 binary predates
   this setting and rejects it. Keep one service instance on the original
   data root. No special build or database migration is needed for this setting.
2. Set the interval and restart the service. For a short verification window,
   set `TELEGRAM_API_CAPTURE_TIMING=1` on this API process before the restart.
   Confirm `GET /readyz` returns 204. In the
   [connection diagnostics](group-capture-timing.md#connection-and-http-counters),
   look for `recording: true`, `interval_seconds: 5` and successive
   `last_ping_spacing_ms` values near 5,000 for the same connection.
   The first ping on each socket has no spacing sample.
3. Resume each authorized reader from its own saved cursor. Check both
   streams for normal live additions and cursor progress as traffic arrives.
   Check recovery, gaps, reconnects, bytes, dropped reports and Telegram
   waits separately from HTTP 429 responses. An idle group can legitimately
   have an unchanged cursor. Remove the diagnostics flag after observation.
4. To revert, remove the interval key or set it to `60`, restart and check
   readiness, both streams and spacing near 60,000 ms. **Remove the key
   before downgrading** to a binary that rejects unknown fields. Keep the
   same journal and session data throughout.

### Discover readable recordings as a direct API client

An archive worker can discover recordings with its own registered direct API bearer
for the API resource (for example `https://service.example/v1`) with `telegram.read`.

```http
GET /v1/groups/recordings
Authorization: Bearer <API-access-token>
```

The response lists every group that the owner selected for recording, explicitly
granted to this client under `group_refs`, and that operator policy and current
membership allow. Groups appear in lexical order by their typed reference.
For example, `chat:42` and `supergroup:42` identify different groups.

To show Telegram group names, request `GET /v1/groups/recordings?include=title`
with the same bearer. Each readable group can include its current `title` from
the membership check. The API trims surrounding whitespace, limits titles to
256 Unicode characters and omits blank titles. Use `group_ref` as the display
fallback and keep it as the identity when a group is renamed. The default
request omits the `title` field.

HTTP 200 with `{"groups":[]}` means the intersection is empty. This can happen
when the owner saves new recording choices before updating the archive client's
grant. Reconcile removals only after a successful poll. Keep the previous
snapshot on error. Honor `Retry-After` on 429. Retry 503 when a reader is starting,
membership is inconclusive, or settings change during a poll. Retry 504 when
the request times out. HTTP 404 means the caller has no active account link.

Store each opaque `recording_period_id` alongside its `group_ref` and last
processed cursor. It stays stable over service restarts and changes to unrelated
groups. Deselecting and reselecting a group, even between polls, starts a new
period. Replacing the linked account also starts a new period. For a new period,
choose the first read according to `replay_start.state`.

- **`known`** gives the exact journal boundary at opt-in. Pass its `base_cursor`
  as `after`, including when the period has no events yet.
- **`truncated`** means retention removed part of this period. Record the
  coverage gap, then use the supplied `base_cursor` to resume at the earliest
  retained event. The page can be empty if all events have expired.
- **`unknown`** carries only the state. During upgrade the service can establish
  sequence zero when the existing journal proves that the group has never had
  an entry. Legacy streams with untagged history and replacement journals can
  lack proof of the boundary. Resume from a saved cursor if continuity is known,
  or use `start=earliest` and treat the imported history as potentially spanning
  several periods. For exact separation going forward, the owner can stop and
  reselect the group. Changes during the stopped interval are outside capture.

In this synthetic exchange, the archive first discovers the group after events
42 and 43 have already been recorded. The advertised cursor is still at 41.

```json
{
  "groups": [
    {
      "group_ref": "supergroup:42",
      "recording_period_id": "opaque-period-A",
      "replay_start": {
        "state": "known",
        "stream_id": "10000000-0000-4000-8000-000000000002",
        "base_seq": "41",
        "base_cursor": "opaque-journal-cursor-41"
      }
    }
  ]
}
```

Copy the returned `group_ref` into the path and URL-encode the returned opaque
`base_cursor` in the `after` parameter. Use the same bearer for the first read.

```http
GET /v1/groups/supergroup:42/changes?after=opaque-journal-cursor-41&limit=100&wait_ms=0
Authorization: Bearer <API-access-token>
```

```json
{
  "stream_id": "10000000-0000-4000-8000-000000000002",
  "base_seq": "41",
  "base_cursor": "opaque-journal-cursor-41",
  "entries": [
    {
      "seq": "42",
      "cursor": "opaque-journal-cursor-42",
      "observed_at": "2026-11-27T09:00:01Z",
      "change": {
        "type": "added",
        "message_id": "120",
        "posted_at": "2026-11-27T09:00:00Z",
        "author": {"kind":"user","user_id":"51","display_name":"Example User","username":null},
        "text": "Example message",
        "reply_kind": "none",
        "reply_to_message_id": null
      }
    },
    {
      "seq": "43",
      "cursor": "opaque-journal-cursor-43",
      "observed_at": "2026-11-27T09:00:03Z",
      "change": {
        "type": "edited",
        "message_id": "120",
        "edited_at": "2026-11-27T09:00:02Z",
        "author": {"kind":"user","user_id":"51","display_name":"Example User","username":null},
        "text": "Edited example message"
      }
    }
  ],
  "has_more": false
}
```

After processing both entries, save the last entry's cursor and use it for the
next read (`opaque-journal-cursor-43` here). Journal sequences are decimal
strings. Telegram update counters and message IDs have separate meanings.

Keep advancing the saved cursor while discovery reports the same period. An
HTTP 410 calls for rediscovery and reconciliation of any gap. A cursor identifies
a position in the group's journal, which can span several recording periods.
Periodic discovery lets the archive detect a newly selected period even when
its old cursor still works.

### Read and resume the journal

Send a bearer with the API audience and `telegram.read`:

```http
GET /v1/groups/supergroup:42/changes?start=earliest&limit=100&wait_ms=0
GET /v1/groups/supergroup:42/changes?after=<saved-cursor>&limit=100&wait_ms=15000
```

Save `stream_id` and `base_cursor` on the first read. Process the entries in sequence and save each entry's cursor after downstream processing succeeds. A retry replays retained entries with the same text and observation times. Use `has_more` to drain backlog. An empty poll returns the same boundary. The server returns at most 100 whole entries and 256 KiB of JSON per page. Changes cover text additions, edits, attributable deletions and coverage gaps.

New additions and edits include an `author` object for the original message sender,
even when recording began after the message was posted. The identity of the person
who edited the message is unspecified.

- A known Telegram user ID is an exact decimal string. Keep it as a string when processing
  large IDs. With only the ID, `kind` is `unknown` and both name fields are null.
- A user profile supplies the `user` or `bot` classification. Capture uses the sender's
  name, falling back to their username. For `kind: "user"`, the display name is an empty
  string when both are unavailable. When the update omits a profile, capture can reuse
  details observed earlier for that sender within the same linked account generation.
  The linked account's local session can still supply a bot or user classification
  after a cold start. Capture proceeds with the ID alone if no details are available.
- A Telegram name update can supply a name or active username before the bot
  classification is known. In that case `kind` remains `unknown`. A public rename
  preserves a saved contact's local display name. Capture uses passive Telegram
  updates and local session metadata. It keeps up to 4,096 peer profiles in
  memory per capture worker.
- Anonymous or chat senders have `kind: "chat"` and a null `user_id`. A known chat title
  can supply the display name. When Telegram supplies no reliable sender, `kind` is
  `unknown` and all three identity fields are null.

Replay returns the author saved with each change, including after a profile rename.
Older saved edits omit `author`. The account's retained-message reader uses the author
from the latest change, including an edit recorded on its own. For an older edit
without `author`, the reader uses the retained addition's author when available and
otherwise returns null. A legacy edit whose text and original author together exceed
the reader's page budget also returns a null author.

An authorized HTTP 410 has `error.code` set to `cursor_expired` and includes the current `stream_id`, `base_cursor` and `base_seq`. Reconcile missed coverage before adopting that boundary. A journal `gap` entry reports uncertainty during Telegram capture, including reconnects. Telegram may omit intermediate changes during an outage. For 429, honor `Retry-After`. Retry transient failures from the saved cursor. Unknown groups and groups you cannot access both return 404.

The journal retains up to 24 hours or 64 MiB of encoded entries per group by default. Configure `group_changes.retention_seconds` and `group_changes.retention_bytes` to change those limits. Keep the private journal and cursor key on the persistent encrypted data root. SQLite storage also includes metadata and indexes. Treat journal files and backups as sensitive message data and keep request queries and payloads out of service and proxy logs.

### Read current author thumbnails

To opt in, set `hosted.author_avatar_clients` to a subset of
`hosted.registered_clients`, for example `["personal-reader"]`. Omission or
`[]` disables both routes. Use a direct API bearer with `telegram.read`.
Owner cookies and delegated MCP credentials cannot authorize these reads.
Both routes require an active link, an explicit group grant, an eligible
group selected for recording and current membership.

Batch visible messages by typed `group_ref`. Send only `message_ids`, with
1–20 distinct decimal strings from `"1"` to `"2147483647"` without leading zeros.
The API derives the original sender from each message. It accepts no user IDs,
usernames or URLs as lookup keys.

```http
POST /v1/groups/supergroup:42/author-avatars
Authorization: Bearer <API-access-token>
Content-Type: application/json

{"message_ids":["120","121"]}
```

Results follow request order. Repeated authors share a handle within the batch.
The following example uses fictional values.

```json
{
  "results": [
    {
      "message_id": "120",
      "status": "available",
      "author_id": "51",
      "version": "opaque-version",
      "handle": "abcdefghijklmnopqrstuvwxyz012345",
      "expires_at_unix": 1795770300
    },
    {"message_id": "121", "status": "unavailable"}
  ]
}
```

The journal must confirm that a retained message belongs to the current recording
period and identify a user or bot. A legacy edit can use an original author retained
in that period.

If discovery reports `replay_start.state` as `unknown`, keep the group selected.
When capture confirms membership, the API saves the current journal position
once for thumbnail lookups. Only messages added after that position can qualify.
An edit to an older message is insufficient. Both the addition and latest change
must still be retained. Show initials until a qualifying message and a visible
photo are available. Restarts preserve this position. The recording period,
replay state and consumer cursors stay unchanged.

Deleted or expired messages, chat senders and ambiguous identities yield
`unavailable`. Capture must have observed photo metadata since startup and
still hold it in memory. Both requests check current visibility with Telegram.
Hidden, personal, changed or uncertain photos and failed individual lookups
leave that author without a thumbnail. For a photo hosted outside the account's
home Telegram data center, only the inline thumbnail in the confirmed profile
is eligible. It may be lower resolution or absent.

These reads use the account's rate budget and reserve one token per selected
recording for the next membership sweep. Each request checks membership. Each
distinct candidate costs one profile check and a cache miss can also spend
the configured media download cost (at least one token). A GET checks the
profile again. The API limits photo work to four concurrent operations, waits
up to two seconds per author in a batch and remembers failures for ten seconds.
It honors Telegram flood waits without retrying the failed operation.
These reads never scan history, enumerate members, send messages or change
journal entries, cursors or checkpoints.

Compare `author_id` as an exact string with the stored author for that group
and message. On a match, use the returned handle with the same caller and client.

```http
GET /v1/groups/supergroup:42/author-avatars/abcdefghijklmnopqrstuvwxyz012345
Authorization: Bearer <API-access-token>
```

GET returns a re-encoded JPEG up to 96 pixels per side and 32 KiB. Both
responses use `Cache-Control: private, no-store`. Treat `version` as opaque.
The 32-character base64url handle expires at `expires_at_unix` (Unix seconds),
at most five minutes after issue or sooner at credential expiry. Eviction or
restart can invalidate it earlier. The link generation, grant revision,
group, recording period, retained author evidence and photo must still match.

HTTP 400 indicates a malformed group reference, invalid JSON, extra fields or
invalid message IDs. POST bodies over 16 KiB return 413. Missing or invalid
credentials return 401. A disabled feature or unlisted client returns 403.
Unknown or inaccessible groups and unavailable handles return 404. Honor
`Retry-After` on 429. On service or membership failures (503) and timeouts
(504), keep showing messages and titles with initials.

**Panel integration.** Keep handles and API credentials on the server. Use a
private authenticated connection to the API. Exclude handle-bearing paths,
request and response bodies and credentials from service and proxy logs.
Serve images from the panel origin only after checking the session's access
to that view, with `img-src 'self'` and private, non-storable responses. Keep
the ride database read-only. For expired rows, a newer authorized message from
the same group and exact author can supply a thumbnail. Otherwise use initials,
including on older connectors, access failures or identity mismatches.
Never substitute a private sign-in photo.

## Hosted MCP client

POST to `/mcp` with the `2026-07-28` Streamable HTTP binding. The gateway is
stateless and accepts JSON request bodies up to 64 KiB. Send the MCP-audience
bearer, `Content-Type: application/json`, `Accept: application/json, text/event-stream`,
`MCP-Protocol-Version: 2026-07-28` and `Mcp-Method: tools/list` with this request
body. For a tool call, use `Mcp-Method: tools/call` and set `Mcp-Name` to the
same name as `params.name`. Browser-originated requests must match the public
gateway origin. [MCP Streamable HTTP](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http)

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "tools/list",
  "params": {
    "_meta": {
      "io.modelcontextprotocol/protocolVersion": "2026-07-28",
      "io.modelcontextprotocol/clientInfo": {"name": "example-client", "version": "1"},
      "io.modelcontextprotocol/clientCapabilities": {}
    }
  }
}
```

`tools/list` reflects current grants, and every call rechecks them before
submitting its API operation. Read `structuredContent` or its matching first
text block. Media downloads can add resource links after that block. Continuous
subscriptions use the API's SSE endpoint.

## Installation verification

The workspace acceptance used a loopback issuer, Telegram fixtures and disposable
SQLite roots. A local NGINX TLS smoke test exercised the example location blocks,
including buffering, disconnect propagation and the upload limit. The API's socket
stall deadline passed a separate TCP fixture. A production identity provider,
live Telegram and the deployed edge's downstream stall behavior still need
installation verification. [Hosted acceptance evidence](validation/2026-11-20-workspace-services.md)

For a live thumbnail check, use only an authorized test deployment and a
project-owned test group. Compare two retained messages from one consenting
author who never signed in to the panel. Verify one shared handle, JPEG limits
and unchanged replay. Check that another client cannot fetch the image and
that a photo change, grant revocation or expiry blocks the old handle. Verify
initials when access is missing and inspect proxy logs for accidental disclosure.
