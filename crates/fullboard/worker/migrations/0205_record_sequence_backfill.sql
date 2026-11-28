-- Record pages in sequence order without sorting the whole collection.
--
-- A record's sequence is `coalesce(source_sequence, rowid)`, which no index can
-- carry (SQLite refuses `rowid` in an index expression), so every list page
-- sorted the whole collection in a temporary B-tree: a page cost the size of
-- the collection. Every write path already sets `source_sequence`; this
-- migration gives the rows that predate it (imports, early seeds) their rowid,
-- which is the sequence they already had, and keeps future inserts filled, so
-- `source_sequence` alone is the sequence and the list orders by
-- `platform_record_order` (0009).
UPDATE platform_data_records SET source_sequence = rowid WHERE source_sequence IS NULL;

CREATE TRIGGER platform_record_sequence_default
AFTER INSERT ON platform_data_records
WHEN NEW.source_sequence IS NULL
BEGIN
    UPDATE platform_data_records SET source_sequence = NEW.rowid WHERE rowid = NEW.rowid;
END;
