# Direct Telegram sign-in for TaxMax

Run the [consumer and fake connector](loopback.py) with Python 3.10 or newer
from the connector root. It only uses the standard library.

```sh
python3 docs/fixtures/telegram-auth/loopback.py
python3 docs/fixtures/group-sends/loopback.py
```

Each example opens a temporary HTTP listener on `127.0.0.1`. The fictional
HTTPS origins in [contract.json](contract.json) are compared as strings.
No request leaves the loopback interface. The script generates its own client
secret, S256 verifier, state, references, cookies, authorization codes,
access and refresh tokens. No Telegram credentials or server are needed.
All counts describe a simulation. The single ambiguous publication makes
one simulated Telegram send and one status lookup. The other six scenarios
each make zero sends. Each test reports its simulated remote logout count.

## Which part runs where

* **TaxMax backend** — `Backend` represents one server-side browser session.
  A signed-out browser starts `sign_in`. A signed-in user starts `connect`,
  supplying the already verified account ID from the server session. Use
  HTTP Basic on the private transaction, token and revoke endpoints over
  HTTPS. Keep a fresh state and verifier in the initiating session. Pass
  only the returned single-use browser link to the browser. Never record
  complete request targets, authorization headers, bodies or callback URLs.
* **Connector** — The simulated `Browser` stands in for the connector page.
  In production navigate to the returned URL and let the connector handle
  its own cookies, CSRF, Telegram approval, retention decision and group
  permissions. The backend never polls a login, receives QR data, requests
  a password or handles Telegram login codes. The phone fallback belongs
  exclusively to that standalone page.
* **Callback** — Validate the exact registered callback, the initiating
  session, its unchanged sign-in state and the single-use state. Consume
  the state before exchanging a code. Reject denial, account mismatch,
  stale attempts and malformed or duplicate parameters. A transaction lasts
  five minutes and a code lasts 60 seconds. Redeem promptly using the
  original S256 verifier and exact redirect URI. Redirect the browser away
  from the callback immediately after handling it.
* **Site session** — Only `identity` can authenticate a new website session.
  Regenerate the session ID and retain the site's normal administrator checks.
  An identity-only result contains no writer credentials. A successful
  `connect` must match the existing account. Never switch it implicitly.
  This consumer asks for writing separately after sign-in.
* **Mini App** — Verify Telegram launch data on the backend first. The same
  verified ID can use the existing per-account connection. If missing, open
  onboarding in a normal browser, verify the same TaxMax login and refresh
  connection status on return. Keep launch data, credentials and Telegram
  login challenges out of URLs, the Mini App and bot. The example injects a
  previously verified ID and checks that another user cannot submit.

## Exercised cases

| Case | Expected behavior |
| --- | --- |
| Signed out | Reject a missing state, another browser and a wrong verifier. Consume one valid code. Reject repeated exchange and repeated callback. |
| Already signed in, sending disabled | Confirm the same ID. Reject writer enrollment. |
| Denial | Return the fixed denial and state. Establish no site session. |
| Another account scans | Refuse the mismatch, keep the original site user and retire the temporary login. |
| Explicit writer consent | Retain the session separately, approve one named group, rotate once, check the sender, recover a lost reply, remove the group, then unlink. |
| Spent refresh reused | Revoke the family, including the newer access credential. |
| Backend disconnect | Revoke twice using an older token. The rotated token loses access and the retained Telegram session remains. |

The [sample JSON](contract.json) contains request fragments and fictional
results. `Backend.begin` supplies the callback, state, S256 challenge and
method. The writer result omits the two fresh credentials that the fixture
adds at runtime. Store them encrypted per account and client on the backend.
Serialize refreshes, rotate before five-minute access expiry and reconnect
at the 30-day absolute limit. Keep website logout, app disconnect and Telegram
unlink distinct. Use Telegram Settings → Devices if remote termination fails.

The example reuses the [group-send data](../group-sends/contract.json) with
the new grant revision and generation. Show the verified account, destination,
exact text and immutable reply parent before each deliberate send. Persist
one operation ID per confirmed intent. Recover by status only after a lost
response. Require independent evidence of group, message, personal author
and reply parent before recognizing a ride action. Recording runs separately.

## Boundaries

The simulated connector handles one test account and registration at a time.
It omits real Telegram, TLS enforcement, a browser cookie jar, durable storage
and service-side quotas. Its immediate fake QR approval and logout stand in
for the actual asynchronous operations. Never deploy this fixture.
Run real Rust router and storage checks separately using offline mocks.

```sh
cargo test --locked --offline -p telegram-api --features service --test telegram_handoff
cargo test --locked --offline -p telegram-api --features service --lib telegram_auth::tests
cargo test --locked --offline -p telegram-api --features service --lib storage::direct_tests
```

See the [direct-mode guide](../../hosted-services.md#direct-telegram-authentication) and
[HTTP contract](../../../crates/telegram-api/openapi/v1.yaml) for configuration,
operational limits and deployment precautions.
