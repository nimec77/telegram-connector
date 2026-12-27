# TaxMax group-send fixtures

Run the consumer example from the connector root with Python 3.10 or later.

```sh
python3 docs/fixtures/group-sends/loopback.py
```

The script starts an ephemeral HTTP server on `127.0.0.1`. Its fake issuer
returns a disposable opaque bearer at `POST /fixture/token`. A simulated
connector checks that bearer, serves context, accepts one action and answers
status lookups. The script needs no credentials, installed packages, running
services or Telegram access. It closes the server after each case.

One test exercises nine cases. It counts requests and checks the result of
each case. A different linked account prevents submission. Success, rate
limiting, uncertainty and conflict each produce one POST. A pending operation,
a lost response or an incomplete receipt leads to one GET by operation ID.
An unavailable lookup leaves delivery unresolved. The script never resubmits.

For the real connector router and signed issuer fixtures, run the offline
Rust group-send tests separately on the configured development machine.

```sh
cargo test --locked --offline -p telegram-api --features service --lib group_send
```

## Reusing the data

[contract.json](contract.json) contains fictional, independent examples.

* `passenger_context` and `root` belong to the passenger. The root omits the
  reply field. The fixture assumes Telegram assigned it message 812.
* `owner_replacement` is an owner action on the driver's account. `context`
  and `reply` show the resulting consent and the driver's reply to 812.
  The backend must compare the verified login ID with context before sending.
* Each entry of `responses` provides an HTTP status, selected headers and a
  JSON body for an alternative outcome of that reply. Conflict indicates a
  stale precondition or changed request. For a rate limit, respect the wait
  hint and require a new user action. Never retry an ambiguous send.
* `observer` pairs a reader's group reference with one added change. Join the
  receipt to the change using group and decimal message ID. Check the personal
  author against the verified driver and the local parent against the confirmed
  root. Either event can arrive first. A receipt alone cannot establish a ride
  or recover a missing recording.

The timestamps and IDs in the file are fixed examples. The script substitutes
a fresh operation ID for each simulated action. A real backend must persist
one ID per confirmed action before submission, reuse it across double clicks
and query its status after transport loss. The fake issuer does no OAuth
verification. Production registration, linking, consent and deployment are
covered in the [hosted service guide](../../hosted-services.md).
