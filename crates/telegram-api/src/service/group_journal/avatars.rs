//! Retained evidence for group author thumbnails.

use super::{GroupJournal, StorageError, load_stream, unavailable};
use crate::contracts::groups::{Author, AuthorKind};
use grammers_client::session::types::PeerId;
use libsql::params;
use std::collections::HashMap;
use telegram_core::UtcTimestamp;

impl GroupJournal {
    /// Resolve a validated batch without pruning the journal or moving replay boundaries.
    pub(in crate::service) async fn avatar_authors(
        &self,
        generation: &str,
        group: &str,
        epoch: u64,
        ids: &[i32],
    ) -> Result<HashMap<i32, (i64, AuthorKind)>, StorageError> {
        let db = self.db.lock().await;
        let mut stream = match load_stream(&db, generation, group).await {
            Ok(stream) => stream,
            Err(StorageError::Missing) => return Ok(HashMap::new()),
            Err(error) => return Err(error),
        };
        self.apply_retention(&db, &mut stream, UtcTimestamp::now().unix_seconds())
            .await?;

        // A known period can use a standalone attributed edit. An avatar-only
        // cutoff requires the retained addition too, even for attributed edits.
        // With neither boundary the cutoff stays NULL. Check the original JSON
        // strings too, since the reader index casts message IDs to integers.
        // CROSS JOIN keeps the small batch outside the reader's primary-key probes.
        let mut rows = db
            .query(
                "WITH period AS (
                     SELECT stream_id, start_seq,
                            max(coalesce(start_seq, avatar_start_seq), ?3) AS cutoff
                     FROM group_recording_periods WHERE stream_id = ?1 AND epoch = ?2
                 )
                 SELECT m.message_id, e.change -> '$.author', a.change -> '$.author'
                 FROM period p
                 CROSS JOIN json_each(?4) requested
                 CROSS JOIN group_reader_messages m
                     ON m.stream_id = p.stream_id AND m.message_id = requested.value
                 JOIN group_entries e ON e.stream_id = m.stream_id AND e.seq = m.latest_seq
                 LEFT JOIN group_entries a ON a.stream_id = m.stream_id AND a.seq = m.added_seq
                     AND m.added_seq > p.cutoff AND (p.start_seq IS NULL OR m.added_seq != m.latest_seq)
                 WHERE m.latest_seq > p.cutoff
                     AND (p.start_seq IS NOT NULL OR a.change ->> '$.type' = 'added')
                     AND e.change -> '$.message_id' = json_quote(CAST(m.message_id AS TEXT))
                     AND (a.change IS NULL OR
                          a.change -> '$.message_id' = json_quote(CAST(m.message_id AS TEXT)))",
                params![
                    stream.id,
                    i64::try_from(epoch).map_err(unavailable)?,
                    stream.base_seq,
                    serde_json::to_string(ids).map_err(unavailable)?,
                ],
            )
            .await
            .map_err(unavailable)?;
        let mut authors = HashMap::new();
        while let Some(row) = rows.next().await.map_err(unavailable)? {
            let id = row.get::<i32>(0).map_err(unavailable)?;
            let latest = row.get::<Option<String>>(1).map_err(unavailable)?;
            let original = row.get::<Option<String>>(2).map_err(unavailable)?;
            if let Some(author) = resolve_author(latest.as_deref(), original.as_deref()) {
                authors.insert(id, author);
            }
        }
        Ok(authors)
    }
}

fn resolve_author(latest: Option<&str>, original: Option<&str>) -> Option<(i64, AuthorKind)> {
    // Only a legacy edit omitting its author may use the original alone.
    let author = identity(latest.or(original)?)?;
    if latest.is_some()
        && let Some(original) = original
        && identity(original) != Some(author)
    {
        return None;
    }
    Some(author)
}

fn identity(json: &str) -> Option<(i64, AuthorKind)> {
    let author: Author = serde_json::from_str(json).ok()?;
    if !matches!(author.kind, AuthorKind::User | AuthorKind::Bot) {
        return None;
    }
    let raw = author.user_id?;
    let id = raw.parse::<i64>().ok()?;
    PeerId::user(id)?;
    (id.to_string() == raw).then_some((id, author.kind))
}
