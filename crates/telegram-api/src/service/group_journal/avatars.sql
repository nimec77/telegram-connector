-- Leave historical periods unproven until the selected capture activates.
ALTER TABLE group_recording_periods ADD COLUMN avatar_start_seq INTEGER
    CHECK (avatar_start_seq IS NULL OR (start_seq IS NULL AND avatar_start_seq >= 0));
PRAGMA user_version = 4;
