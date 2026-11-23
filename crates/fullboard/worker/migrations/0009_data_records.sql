ALTER TABLE platform_projects ADD COLUMN services TEXT NOT NULL DEFAULT '{}'
    CHECK (json_valid(services) AND json_type(services) = 'object');

ALTER TABLE platform_users ADD COLUMN membership_roles TEXT NOT NULL DEFAULT '[]'
    CHECK (json_valid(membership_roles) AND json_type(membership_roles) = 'array');

CREATE TABLE platform_data_records (
    project_id TEXT NOT NULL,
    database_id TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    id TEXT NOT NULL,
    source_sequence INTEGER,
    response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
    PRIMARY KEY (project_id, database_id, collection_id, id),
    FOREIGN KEY (project_id, database_id, collection_id)
        REFERENCES platform_collection_catalog (project_id, database_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_record_order
    ON platform_data_records (project_id, database_id, collection_id, source_sequence, id);

-- A record whose SQL literal exceeds the statement size limit is staged in
-- parts. The final upsert publishes it only once all parts are present.
CREATE TABLE platform_record_import_parts (
    project_id TEXT NOT NULL,
    database_id TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    id TEXT NOT NULL,
    digest TEXT NOT NULL,
    position INTEGER NOT NULL,
    fragment TEXT NOT NULL,
    PRIMARY KEY (project_id, database_id, collection_id, id, digest, position),
    FOREIGN KEY (project_id, database_id, collection_id)
        REFERENCES platform_collection_catalog (project_id, database_id, id) ON DELETE CASCADE
) STRICT;
