# Hosted Conversations reader

The owner can search Telegram memberships, choose one conversation by name, review the required access changes, and verify its messages in the same screen. The directory traverses joined dialogs with a bounded deadline and filters names before pagination. Typed identities distinguish basic groups, supergroups and broadcasts. Each row reports which read sources the service operator permits. Opening the directory has no side effects.

Channel history uses the existing browser read contract. Basic groups and eligible supergroups can use a browser-session endpoint that projects retained group changes into messages. Each request checks the current session, browser client's grant, linked generation, recording selection, operator ceiling and current Telegram membership. Projection applies edits and deletes, signals gaps and retention boundaries, and supports restarting an expired page. A newly selected group can explain when recording began. Existing selections with unknown start times retain that uncertainty.

The conversation panel offers separate browser and application permissions. It uses the existing generation- and revision-checked mutations and preserves unrelated permissions, including sending. Partial saves require reconciliation with current state before retry. The adapter continues to consume its existing replay API.
