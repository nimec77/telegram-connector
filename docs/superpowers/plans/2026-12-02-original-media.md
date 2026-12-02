# Original media download implementation plan

Use test-driven implementation with independent work on the Telegram source, local connector and hosted transports. The [design](../specs/2026-12-02-original-media-design.md) specifies the wire behavior.

## Shared contract

`telegram_core::telegram::types::OriginalMediaFile` contains `channel_id`, `peer_namespace`, `media_type`, `mime_type: String`, `file_name: Option<String>`, `bytes: Vec<u8>` and `lease: Option<RawMediaLease>`. The local account operation is `download_file_by_reference(&str, i32, max_bytes: u64, cost: u32, &OperationContext)`. The hosted operation is `download_joined_file(ChannelId, i32, max_bytes: u64, cost: u32, &OperationContext)`. Both return the same original file. The source applies the smaller of the transport and Telegram download ceilings.

## Tasks

- [x] **Telegram source**. Add tests for document versus thumbnail selection, audio, unsupported media and transfer limits. Implement the typed file and bounded native download in the media client and account operations. Preserve compatibility defaults for existing client trait implementations. Run core media tests.
- [x] **Local connector**. Test `download_message_file` through the router and artifact read/export paths. Implement canonical discovery, request validation, charging, real MIME metadata and private storage with a generated filename. Keep binary bytes out of diagnostic and recovery buffers. Run the connector contract and artifact suites.
- [x] **Hosted API and MCP**. Test creation and retrieval of an original file, including access after grant changes, wrong callers, and oversized bodies. Expose `POST /v1/media/files` and a download handle. Advertise the delegated tool through the authorized catalog and expose a bounded typed blob through `resources/read`. Update the HTTP contract.
- [x] **Integration**. Exercise the offline wire entry points, update the usage guides and changelog, run the macOS workspace checks, and inspect the full diff.

## Review focus

Check full document bytes when a video also has a thumbnail, missing or misleading size metadata, publication after expiry, media type and filename safety, and consistent deadlines and grants on retrieval.
