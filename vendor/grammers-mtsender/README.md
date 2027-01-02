# Local grammers sender patch

The source and both licenses come from the [pinned Codeberg tree](https://codeberg.org/Lonami/grammers/src/commit/e61cf8585e1e9969ab81eda9fb4725a1500e2d86/grammers-mtsender).
The root Cargo patch replaces just this crate for the whole graph, including
`grammers-client`. This remains an external dependency. It has no independent
workspace, release version or lockfile.

The manifest uses the same revision for the upstream sibling dependencies,
spells out the inherited tracing dependency and omits upstream test dependencies.
The local changes let a pool update its home connection's existing timer and
observe connection activity without exposing requests or responses. The
standard interval is 60 seconds and the disconnect delay remains 75 seconds.

Connector submits a bare `channels.joinChannel` once through `raw_invoke_in_dc`
to bypass the pool's RPC retry policy. The sender also suppresses MTProto
bad-message retransmission for that constructor, including container errors.
The caller treats the dropped reply as uncertain and can only reconcile by
reading membership. Do not wrap this RPC in another TL constructor. The
loopback test `bad_message_recovery_never_resubmits_a_public_join` covers
codes 16, 17 and 48 and checks ordinary read recovery on the same socket.

The additive `SenderPoolHandle::dialog_requests` constructor creates a local
request channel for one SDK dialog iterator. It starts no runner and opens no
connection. Its receiver accepts only a typed `messages.getDialogs` request.
Connector can therefore admit each SDK page on the account limiter and use
the retained sender's one-shot read path. Dropping the traversal closes the
channel. Existing pool construction, invocation, retry and connection handling
remain unchanged. The SDK chooses the folder and pagination coordinates.

## Reviewing a refresh

Export the approved commit into an empty temporary directory from a clean
Codeberg clone. Compare its `grammers-mtsender/src` with this directory's
`src` using `git diff --no-index`. Review the manifest, both upstream license
files and NOTICE separately. Never edit Cargo's checkout. Move all workspace,
test and vendor pins together. Recheck the separate socket timestamp overlay
and the revision in the dependency checker against the same commit.

After reviewing every file, compute the distribution digest from the root.

```sh
python3 -B -c 'from scripts.check_dependency_policy import SENDER_ROOT, sender_digest; print(sender_digest(SENDER_ROOT))'
```

Update `grammers_mtsender_sha256` in `dependency-policy.json` only after review.
The policy checks the exact path, name, version, digest, Git revision alignment
and external license declaration. Run `just policy-test`,
`python3 scripts/check_dependency_policy.py --offline`, `just check` and the
[hosted builds](../../docs/conventions.md#hosted-verification). Confirm
`cargo tree --locked --offline --workspace -i grammers-mtsender` shows a
single sender for the client and core. When upstream supports the required
behavior, migrate to the reviewed upstream revision and remove this patch,
its policy entry and the diagnostic builder's overlay step together.
