# Group capture timing

Use this diagnostic to locate delays between the Telegram post timestamp, completion of a local socket read, the shared account reader and the group journal. It runs inside the existing hosted API. Group selection, checkpoint order, journal schema and the HTTP response stay unchanged. No Telegram RPCs or subscriptions are added.

## Choose the boundary

| Build | With TELEGRAM_API_CAPTURE_TIMING=1 |
|---|---|
| Standard `telegram-api` | Reader dequeue, append, insertion and commit. Socket fields are null because the pinned SDK does not expose a receive timestamp. |
| Diagnostic `telegram-api` | The same fields plus the UTC and monotonic clocks at the end of the socket read that completed the update. |

Reporting is off by default. Only the exact value `1` enables the reporter at journal open. In the diagnostic build the SDK attaches a read stamp even when logging is off. Use the standard executable for ordinary operation.

## Build and verify locally

Use the repository toolchain, a populated Cargo cache and a local Git checkout containing the exact grammers commit pinned in Cargo.toml. Run from the connector root.

```sh
python3 scripts/build_socket_timing.py /path/to/grammers
python3 -B -m unittest scripts.test_capture_timing
```

The [builder](../scripts/build_socket_timing.py) exports the pinned Git tree into a disposable directory, applies the [socket timing patch](../scripts/probes/grammers-socket-timing.patch), and builds a copy of this workspace against those local paths. The only extra test dependency is the same already-locked transport package. All Cargo invocations are locked and offline. The original checkout, lockfile and Cargo dependency cache remain unmodified. If the SDK pin changes, review the hook before using it again.

The [loopback fixture](../scripts/probes/socket_timing.rs) splits a synthetic chat update across reads. It checks that the real socket reader timestamps the completing read. It uses a fixture decoder and never logs into Telegram. The script also checks the sender queue type, reader attribution and group journal behavior. The last line prints the executable path reported by Cargo, including any configured target triple. Add `--release` for an optimized host build. A host build is only for a compatible operating system and architecture. This diagnostic is separate from published release artifacts.

## Bounded observation

Plan the activation and rollback with the operator. Use one service instance on the original account data. Keep the original executable, settings and an appropriate backup. Record the version, host clock synchronization, expected group recording state, initial cursors and service health. Use the approved maintenance mechanism for any executable or environment change. Each restart can interrupt capture. Never start a second reader on the same data root.

Opt in for a short, representative window. The API emits one JSON line on stderr for each new text addition still present when its transaction commits, subject to the limits below. The diagnostic excludes edits, duplicate deliveries, deletions, filtered messages and gaps. Confirm that live samples include socket timestamps when running the diagnostic executable. Check for data loss and recovery activity before drawing conclusions. Restrict access to timing logs as operational metadata.

For a unit whose stderr goes to the system journal, substitute the actual unit, namespace and UTC window. Use a single source window without duplicate exports.

```sh
journalctl -u telegram-api.service --since '10 minutes ago' -o cat --no-pager \
  | python3 scripts/summarize_capture_timing.py
```

The summarizer accepts plain diagnostic lines and systemd JSON with a string `MESSAGE`. It reports only aggregate values. Use at most 200,000 timing records per window. Keep test and production logs separate. After observation remove the opt-in, restore the original executable, and verify health, group positions and coverage markers. Keep sending and unrelated service settings unchanged.

## Reading the results

| Field | Interpretation |
|---|---|
| `stream`, `seq`, `observed_at` | Join a committed addition to a worker receipt using the first 16 lower-case hex digits of SHA-256 of the stream UUID, the original decimal source position and the unchanged connector observation timestamp. A broker sequence is a different counter. |
| `source`, `recovering` | Live, common difference, channel difference, or unattributed. The recovery flag identifies startup catch-up. A later difference can have this flag set to false. |
| `socket_read_at`, `posted_to_socket_ms` | UTC at completion of the native read and signed age against the Telegram date. Includes upstream delivery, OS buffering and runtime scheduling. The Telegram timestamp has whole-second precision. |
| `dequeued_at`, `posted_to_dequeue_ms` | UTC and signed age when the connector takes the envelope from the existing bounded SDK queue. |
| `socket_to_dequeue_us` | SDK unpacking, decoding, dispatch and queue wait, measured together. |
| `dequeue_to_append_us` | Membership work, update sequencing, sender classification and any earlier work in the batch up to journal append. |
| `append_to_insert_us`, `insert_at` | Time waiting for the journal and preparing the transaction through this entry's insertion boundary, plus its UTC timestamp. |
| `insert_to_commit_us` | Time from this entry's insertion boundary through the commit of the entire transaction, including later entries and retention work. |
| `dropped_before` | Timing samples skipped by the batch limit or dropped when the queue was full since the last successful timing enqueue, across all accounts sharing the journal. |

Use only `source=live` samples with the relevant fields present. Null means unavailable. The report counts common and channel differences separately and leaves their socket fields empty. A live batch containing a previously buffered addition without a corresponding group, message and update position in the current envelope is conservatively unattributed. A repeated envelope may reflect redelivery. The marker describes the read that supplied the matching envelope and cannot establish first network arrival in the presence of retries. Envelopes larger than the attribution bound of 4,096 updates are also unattributed.

Local intervals use the monotonic clock. Signed post ages can be negative with clock skew. Quantiles from different stages do not add. If post-to-socket age dominates, investigate delivery upstream of the reader. If socket-to-dequeue dominates, inspect SDK processing and reader backlogs. If dequeue-to-append dominates, inspect membership and capture work. If insertion or commit dominates, inspect storage contention.

For each group batch the reporter keeps the newest 256 retained additions. Earlier retained additions count toward `dropped_before`. Entries pruned in the same transaction never count as drops. Timing samples and stream counters share a bounded queue of 256 records. A background thread writes to stderr so a slow sink cannot block capture or shutdown. A full queue drops samples. A failed writer, process exit, or journal rate limiting may also lose the tail of a window. Compare unique stream positions against the committed additions before interpreting coverage. No message body, raw stream UUID, account, group or sender identity, Telegram message ID, cursor, credential or raw update is serialized.
