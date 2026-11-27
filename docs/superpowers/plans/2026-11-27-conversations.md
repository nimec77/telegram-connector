# Hosted Conversations implementation plan

1. Add an owner-only searchable conversation directory with typed references, independent policy flags and registered application names. Exercise colliding IDs and search with the existing router fixture.
2. Project the per-group journal into bounded pages of retained messages. Cover mutations, gaps, expired cursors, recording windows and persisted selections.
3. Expose the projection to the first-party browser. Check membership and authorization on each read and cover browser-only, adapter-only and revoked access.
4. Replace the channel reader with a conversation picker and local controls. Exercise search, access changes, waiting, message text, refresh, older pages and stale responses with the controller tests.
5. Update the hosted guide and OpenAPI. Run the workspace and controller gates, inspect the account page in Chromium, capture screenshots, and distinguish linked-account observations from fixture evidence.
