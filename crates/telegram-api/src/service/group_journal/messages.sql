-- Store positions only. Retention of all message content is owned by group_entries.
CREATE TABLE group_reader_messages (
    stream_id TEXT NOT NULL,
    message_id INTEGER NOT NULL,
    latest_seq INTEGER NOT NULL,
    added_seq INTEGER,
    PRIMARY KEY (stream_id, message_id),
    FOREIGN KEY (stream_id, latest_seq) REFERENCES group_entries(stream_id, seq) ON DELETE CASCADE
) WITHOUT ROWID, STRICT;
CREATE INDEX group_reader_latest ON group_reader_messages(stream_id, latest_seq);
CREATE INDEX group_reader_gaps ON group_entries(stream_id, seq)
    WHERE json_extract(change, '$.type') = 'gap';

-- Reconstruct the index from the retained part of a v1 journal at upgrade.
WITH positions AS (
    SELECT stream_id, CAST(json_extract(change, '$.message_id') AS INTEGER) AS message_id,
           MAX(seq) AS latest_seq,
           MAX(CASE WHEN json_extract(change, '$.type') = 'added' THEN seq END) AS added_seq,
           MAX(CASE WHEN json_extract(change, '$.type') = 'deleted' THEN seq ELSE 0 END) AS deleted_seq
    FROM group_entries WHERE json_extract(change, '$.type') != 'gap'
    GROUP BY stream_id, message_id
)
INSERT INTO group_reader_messages(stream_id, message_id, latest_seq, added_seq)
    SELECT p.stream_id, p.message_id, p.latest_seq, CASE WHEN p.added_seq > p.deleted_seq THEN p.added_seq END
    FROM positions p JOIN group_entries e ON e.stream_id = p.stream_id AND e.seq = p.latest_seq
    WHERE json_extract(e.change, '$.type') != 'deleted';

CREATE TRIGGER group_reader_text AFTER INSERT ON group_entries
WHEN json_extract(NEW.change, '$.type') IN ('added', 'edited')
BEGIN
    INSERT INTO group_reader_messages(stream_id, message_id, latest_seq, added_seq)
    VALUES (NEW.stream_id, CAST(json_extract(NEW.change, '$.message_id') AS INTEGER),
            NEW.seq, CASE WHEN json_extract(NEW.change, '$.type') = 'added' THEN NEW.seq END)
    ON CONFLICT(stream_id, message_id) DO UPDATE SET
        latest_seq = excluded.latest_seq, added_seq = COALESCE(excluded.added_seq, added_seq);
END;
CREATE TRIGGER group_reader_deleted AFTER INSERT ON group_entries
WHEN json_extract(NEW.change, '$.type') = 'deleted'
BEGIN
    DELETE FROM group_reader_messages WHERE stream_id = NEW.stream_id
        AND message_id = CAST(json_extract(NEW.change, '$.message_id') AS INTEGER);
END;
PRAGMA user_version = 2;
