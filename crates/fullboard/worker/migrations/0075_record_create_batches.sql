-- Staged rows exist only within the D1 transaction that creates the records.
CREATE TABLE platform_record_create_batch (
    token TEXT NOT NULL,
    position INTEGER NOT NULL CHECK (position >= 0),
    id TEXT NOT NULL,
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    first_sequence INTEGER,
    rejection TEXT,
    PRIMARY KEY (token, position)
) STRICT;
