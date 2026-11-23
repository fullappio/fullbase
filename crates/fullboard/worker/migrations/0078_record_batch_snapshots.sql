ALTER TABLE platform_record_batch ADD COLUMN changed INTEGER NOT NULL DEFAULT 1 CHECK (changed IN (0, 1));
ALTER TABLE platform_record_batch ADD COLUMN snapshot_matches INTEGER NOT NULL DEFAULT 1 CHECK (snapshot_matches IN (0, 1));
