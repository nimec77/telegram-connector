# Author thumbnails for recordings with an unknown start

An upgrade can leave a selected recording with an unknown replay start.
SQLite propagates that missing value through the sequence cutoff, so even
new messages cannot support a thumbnail. TaxMax should be able to use
future messages without losing existing recordings, cursors or checkpoints.

## Approaches

Use the persistent boundary recommended in the diagnosis. An in-memory
cutoff would make quiet authors wait for another post after every restart.
Reselection would interrupt capture and change the recording period.

## Design

Journal schema 4 adds a nullable avatar cutoff to the existing period row.
The stream identifies the account generation and typed group. Replacing
the period clears the cutoff and deleting the stream removes the row.
Migration leaves all cutoffs unset, including for already restored journals.

At initial capture or later membership confirmation, match the committed
selection epoch under the capture lock. In the journal transaction shared
with stream activation, save the committed tail once for an unknown start.
Appending an entire batch and establishing the cutoff must serialize.
Restart reuses it. Leave replay discovery and gap handling unchanged.

The common lookup for issuance and download keeps the proven-period rules.
For an unknown period, require a matching cutoff and a retained original
addition and latest event strictly after both that cutoff and retention.
Reject missing or conflicting evidence. Keep all existing sender, grant,
membership, photo visibility, expiry and size checks. No new logs or RPCs.

Before deployment, coordinate schema checks with the TaxMax updater and
rehearse a verified backup and rollback on a copy. Live verification needs
a consenting test author. Observe only natural traffic in the pilot groups.
