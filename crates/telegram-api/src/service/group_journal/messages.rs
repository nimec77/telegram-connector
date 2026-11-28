//! Latest retained text per message, ordered by Telegram's numeric message ID.

use super::cursor::CursorScope;
use super::{GroupJournal, MAX_PAGE_BYTES, Stream, cursor, unavailable};
use crate::contracts::groups::Author;
use crate::service::storage::{RecordingStart, StorageError};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use libsql::{Connection, params};
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use telegram_core::UtcTimestamp;

#[derive(Serialize)]
pub(in crate::service) struct MessagePage {
    projection_version: String,
    messages: Vec<Message>,
    next_cursor: Option<String>,
    recording_started_at: Option<String>,
    retained_from: Option<String>,
    has_gap: bool,
    has_changes: bool,
}

#[derive(Serialize)]
struct Message {
    message_id: String,
    text: String,
    posted_at: Option<String>,
    edited_at: Option<String>,
    author: Option<Author>,
}

pub(in crate::service) enum MessagePageResult {
    Page(MessagePage),
    Expired,
    InvalidCursor,
}

fn split_cursor(value: &str) -> Option<(u64, &str)> {
    let (epoch, anchor) = value.split_once('~')?;
    let number: u64 = epoch.parse().ok()?;
    (epoch == number.to_string() && cursor::valid_cursor(anchor)).then_some((number, anchor))
}

pub(in crate::service) fn valid_message_cursor(value: &str) -> bool {
    value.len() <= 20 + 1 + cursor::encoded_len(19) && split_cursor(value).is_some()
}

impl GroupJournal {
    /// Page through the current retained projection below an exclusive, authenticated anchor.
    /// New arrivals above the anchor do not disturb pagination. Every subsequent read consults
    /// the current projection so edits and deletions also apply to already-issued cursors.
    pub(in crate::service) async fn messages(
        &self,
        generation: &str,
        owner_binding: &str,
        group: &str,
        start: RecordingStart,
        before: Option<&str>,
        limit: usize,
    ) -> Result<MessagePageResult, StorageError> {
        let (epoch, anchor) = match before {
            Some(value) => match split_cursor(value) {
                Some((epoch, anchor)) => (epoch, Some(anchor)),
                None => return Ok(MessagePageResult::InvalidCursor),
            },
            None => (start.epoch, None),
        };
        // Reader and adapter cursors have distinct signed purposes. The epoch also binds a
        // reader cursor to one owner opt-in, even when replay continues across re-selection.
        let scope_name = format!("reader:{epoch}:{group}");
        let scope = self.cursors.scoped(owner_binding, &scope_name);
        let cursor = match anchor {
            Some(token) => match scope.verify(token)? {
                Some(_) if epoch != start.epoch => return Ok(MessagePageResult::Expired),
                Some(cursor) => Some(cursor),
                None => return Ok(MessagePageResult::InvalidCursor),
            },
            None => None,
        };
        let db = self.db.lock().await;
        let stream = match self
            .preserving_retention(&db, generation, group, UtcTimestamp::now().unix_seconds())
            .await
        {
            Ok(stream) => Some(stream),
            Err(StorageError::Missing) if cursor.is_none() => None,
            Err(StorageError::Missing) => return Ok(MessagePageResult::Expired),
            Err(error) => return Err(error),
        };
        // This compares the whole retained recording, including off-page edits and gaps.
        // It grants no pagination or read authority. Empty recordings have distinct versions
        // even before the capture worker creates their journal streams.
        let state = serde_json::to_vec(&(
            generation,
            group,
            start.epoch,
            stream.as_ref().map(|s| (&s.id, s.base_seq, s.last_seq)),
        ))
        .map_err(unavailable)?;
        let mut page = MessagePage {
            projection_version: URL_SAFE_NO_PAD.encode(Sha256::digest(state)),
            messages: Vec::new(),
            next_cursor: None,
            recording_started_at: start
                .started_at
                .map(UtcTimestamp::from_unix_seconds)
                .transpose()
                .map_err(unavailable)?
                .map(UtcTimestamp::to_rfc3339_seconds),
            retained_from: None,
            has_gap: false,
            has_changes: false,
        };
        let Some(stream) = stream else {
            return Ok(MessagePageResult::Page(page));
        };
        let before_id = if let Some(cursor) = cursor {
            if cursor.stream_id != stream.id || cursor.seq <= stream.base_seq {
                return Ok(MessagePageResult::Expired);
            }
            // The original immutable entry remains an anchor even after its message was
            // edited/deleted. Only retention or replacement of its stream invalidates it.
            let mut rows = db
                .query(
                    "SELECT CAST(json_extract(change, '$.message_id') AS INTEGER)
                 FROM group_entries WHERE stream_id = ?1 AND seq = ?2",
                    params![stream.id.as_str(), cursor.seq],
                )
                .await
                .map_err(unavailable)?;
            rows.next()
                .await
                .map_err(unavailable)?
                .ok_or(StorageError::Unavailable)?
                .get::<i64>(0)
                .map_err(unavailable)?
        } else {
            i64::MAX
        };

        page.read_coverage(&db, &stream).await?;
        page.read_messages(&db, &stream, &scope, epoch, before_id, limit)
            .await?;
        Ok(MessagePageResult::Page(page))
    }
}

impl MessagePage {
    async fn read_coverage(
        &mut self,
        db: &Connection,
        stream: &Stream,
    ) -> Result<(), StorageError> {
        let mut rows = db.query(
            "SELECT (SELECT observed_at FROM group_entries WHERE stream_id = ?1 ORDER BY seq LIMIT 1),
                    EXISTS(SELECT 1 FROM group_entries WHERE stream_id = ?1 AND json_extract(change, '$.type') = 'gap')",
            [stream.id.as_str()],
        ).await.map_err(unavailable)?;
        let row = rows
            .next()
            .await
            .map_err(unavailable)?
            .ok_or(StorageError::Unavailable)?;
        self.retained_from = row.get(0).map_err(unavailable)?;
        self.has_gap = row.get::<i64>(1).map_err(unavailable)? != 0;
        self.has_changes = stream.last_seq > 0;
        Ok(())
    }

    async fn read_messages(
        &mut self,
        db: &Connection,
        stream: &Stream,
        scope: &CursorScope<'_>,
        epoch: u64,
        before_id: i64,
        limit: usize,
    ) -> Result<(), StorageError> {
        let limit = limit.clamp(1, 100);
        let mut rows = db
            .query(
                "SELECT m.message_id, m.latest_seq, e.change -> '$.text',
                    json_extract(a.change, '$.posted_at'), json_extract(e.change, '$.edited_at'),
                    COALESCE(json_extract(e.change, '$.author'), json_extract(a.change, '$.author'))
             FROM group_reader_messages m
             JOIN group_entries e ON e.stream_id = m.stream_id AND e.seq = m.latest_seq
             LEFT JOIN group_entries a ON a.stream_id = m.stream_id AND a.seq = m.added_seq
             WHERE m.stream_id = ?1 AND m.message_id < ?2 ORDER BY m.message_id DESC LIMIT ?3",
                params![
                    stream.id.as_str(),
                    before_id,
                    i64::try_from(limit + 1).map_err(unavailable)?
                ],
            )
            .await
            .map_err(unavailable)?;
        // Reserve the largest possible continuation. A serialized page fits even when the
        // caller requests a large count or Telegram text expands under JSON escaping.
        let mut bytes =
            serde_json::to_vec(&self).map_err(unavailable)?.len() + 21 + cursor::encoded_len(19);
        let mut last_seq = None;
        while let Some(row) = rows.next().await.map_err(unavailable)? {
            if self.messages.len() == limit {
                self.next_cursor = Some(format!(
                    "{epoch}~{}",
                    scope.issue(&stream.id, last_seq.ok_or(StorageError::Unavailable)?)?
                ));
                break;
            }
            let mut message = Message {
                message_id: row.get::<i64>(0).map_err(unavailable)?.to_string(),
                // Read the JSON string intact. SQLite scalar text extraction can truncate at NUL.
                text: serde_json::from_str(&row.get::<String>(2).map_err(unavailable)?)
                    .map_err(unavailable)?,
                posted_at: row.get(3).map_err(unavailable)?,
                edited_at: row.get(4).map_err(unavailable)?,
                author: row
                    .get::<Option<String>>(5)
                    .map_err(unavailable)?
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()
                    .map_err(unavailable)?,
            };
            let mut added_bytes = serde_json::to_vec(&message).map_err(unavailable)?.len() + 1;
            if bytes + added_bytes > MAX_PAGE_BYTES {
                if let Some(seq) = last_seq {
                    self.next_cursor = Some(format!("{epoch}~{}", scope.issue(&stream.id, seq)?));
                    break;
                }
                // Combining an independently bounded legacy edit and its original author
                // can exceed one page. Preserve the full current text in this rare case.
                message.author = None;
                added_bytes = serde_json::to_vec(&message).map_err(unavailable)?.len() + 1;
                if bytes + added_bytes > MAX_PAGE_BYTES {
                    return Err(StorageError::Unavailable);
                }
            }
            bytes += added_bytes;
            last_seq = Some(row.get::<i64>(1).map_err(unavailable)?);
            self.messages.push(message);
        }
        Ok(())
    }
}
