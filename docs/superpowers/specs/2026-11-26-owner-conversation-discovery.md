# Owner conversation discovery and group recording

The account page obtains current joined conversation names from Telegram, including basic groups and supergroups with distinct typed references. Membership makes a conversation discoverable. The owner selects channels and group journal access per client, and separately selects up to 20 groups to record for the linked account.

An omitted operator allowlist permits owner selection across that category. A supplied array is a ceiling, including the empty array. Valid scopes, the active account generation, client grants, current Telegram membership and operation-specific checks still apply. The account directories show restricted entries as unavailable choices. New accounts and existing configured groups start with no recording selection. Existing grants and journal retention survive upgrade.

Recording choices survive restarts for the same account link. Removing a choice stops capture and replay access. Relinking creates a fresh selection. Generation and revision checks protect edits across account replacement and concurrent owner sessions.
