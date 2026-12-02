# Original media downloads

Add a single-message `download_message_file` tool that retrieves a Telegram attachment byte for byte. It accepts `channel_id` and `message_id`. Video, round video, animations, music, voice recordings, stickers and generic documents use the full document. For photos, Telegram can supply its largest downloadable still variant. A message with no downloadable attachment produces a typed error.

## Approaches

Overloading the preview tools would make their image indices, JPEG processing, batch budgets and legacy wire formats depend on a new mode. A separate tool gives the caller an explicit choice to spend the transfer budget on the whole attachment. Single-file requests are sufficient for this change.

Local canonical clients use the existing opt-in private artifact store, with `delivery` selecting `resource` (default), `file` or `resource_and_file`. Generated paths are independent of the Telegram filename. Existing file-export permissions, TTL, quotas, redaction and the 6 MiB resource read limit apply. Reject a resource-only request that could never be read. File mode supports the configured raw-download limit within the store quota.

Hosted clients request one caller-bound handle and fetch its bytes using the existing authorization and quota model. Use a 6 MiB ceiling for hosted originals that can be read through MCP, and preserve the existing JPEG preview limits. Carry the validated MIME type and safe optional display filename in metadata. Treat arbitrary bytes as attachments on HTTP. Recheck ownership, grant, and channel access on access to a handle.

Every path validates before charging, bounds download bytes on both declared and actual length, and shares the existing absolute download deadline and raw memory admission. Binary content stays outside JSON metadata, logs and response recovery.
