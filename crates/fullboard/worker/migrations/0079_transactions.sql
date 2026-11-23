CREATE TABLE platform_transactions (
    project_id TEXT NOT NULL REFERENCES platform_projects(id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    database_type TEXT CHECK (database_type IN ('legacy', 'tablesdb', 'documentsdb', 'vectorsdb')),
    owner_id TEXT,
    status TEXT NOT NULL CHECK (status IN ('pending','committing','committed','rolled_back','failed')),
    operations INTEGER NOT NULL DEFAULT 0 CHECK (operations >= 0),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    finalization_token TEXT,
    failure TEXT,
    PRIMARY KEY (project_id,id)
) STRICT;

CREATE INDEX platform_transactions_owner ON platform_transactions (project_id,owner_id,database_type);

CREATE TABLE platform_transaction_operations (
    project_id TEXT NOT NULL,
    transaction_id TEXT NOT NULL,
    position INTEGER NOT NULL CHECK(position > 0),
    token TEXT NOT NULL,
    database_id TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    record_id TEXT NOT NULL,
    database_type TEXT NOT NULL,
    schema_revision TEXT NOT NULL,
    action TEXT NOT NULL,
    payload TEXT NOT NULL CHECK(json_valid(payload) AND json_type(payload)='object'),
    PRIMARY KEY(project_id,transaction_id,position),
    FOREIGN KEY(project_id,transaction_id) REFERENCES platform_transactions(project_id,id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_transaction_record ON platform_transaction_operations (project_id,transaction_id,database_id,collection_id,record_id);
