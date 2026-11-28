# Sender attribution for captured group text

TaxMax reads the hosted group change journal. An edit may be the first observation after the owner starts recording. Both additions and edits should identify the original sender from Telegram's message `from_id`. Only the author attached at ingestion follows the event through replay.

Keep the existing `GroupAuthor` representation. An explicit unknown author distinguishes a newly captured message with no sender from a legacy edit with no author field. An identified user without a profile retains its positive decimal ID. Chat and channel senders use the chat kind and have no user ID.

The session peer cache can supply bot classification and lacks names and usernames. Keep a bounded history of observed sender profiles on each capture instance, which belongs to one linked account generation. Apply batch entities and ordered name updates using Telegram's rules for minimal profiles, public usernames and saved contacts. Use the local SDK session as a best-effort fallback for classification. Cache eviction or a cold start can reduce the available profile information.

The retained-message query uses the latest change's author when present, and otherwise uses the retained addition. Display the known ID or the appropriate unknown/chat label in the account's recorded-message view when profile text is unavailable. Keep the existing cursor, byte limits, access checks and deletion/gap handling. The change requires no storage migration.

Telegram gives full user entities precedence for names over later minimal entities. Standalone name updates carry name and username changes independently of bot classification. Accounts with collectible handles expose them in an ordered list. [User profile fields](https://core.telegram.org/constructor/user) · [Name updates](https://core.telegram.org/constructor/updateUserName) · [Collectible usernames](https://core.telegram.org/api/fragment)
