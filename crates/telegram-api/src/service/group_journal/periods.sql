-- One boundary per stream. Retiring a generation also retires its period metadata.
CREATE TABLE IF NOT EXISTS group_recording_periods (
    stream_id TEXT PRIMARY KEY REFERENCES group_streams(id) ON DELETE CASCADE,
    epoch INTEGER NOT NULL,
    start_seq INTEGER,
    awaiting_capture INTEGER NOT NULL CHECK (awaiting_capture IN (0, 1))
) WITHOUT ROWID, STRICT;
-- Keep the origin of an interrupted migration until all selected accounts have
-- had their boundaries restored. A newly created journal may replace lost data.
CREATE TABLE IF NOT EXISTS group_period_restore (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    legacy INTEGER NOT NULL CHECK (legacy IN (0, 1))
) STRICT;
PRAGMA user_version = 3;
