-- Cached list responses (`ttl`). Each row holds either the documents of one
-- list response or its total, so each half expires on its own TTL. The key
-- hashes the project, database, collection, family, caller roles, caller
-- privilege, exact query list, includeTotal, schema revision, and the
-- collection's permissions/documentSecurity: a schema or permission change
-- moves every caller to new keys, and record writes intentionally leave rows
-- in place so lists can serve stale data until the TTL elapses.

CREATE TABLE platform_list_cache (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    cache_key TEXT NOT NULL,
    database_id TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    family TEXT NOT NULL CHECK (family IN ('legacy', 'tablesdb', 'documentsdb', 'vectorsdb')),
    kind TEXT NOT NULL CHECK (kind IN ('documents', 'total')),
    privileged INTEGER NOT NULL CHECK (privileged IN (0, 1)),
    roles TEXT NOT NULL CHECK (json_valid(roles) AND json_type(roles) = 'array'),
    documents TEXT CHECK (documents IS NULL OR (json_valid(documents) AND json_type(documents) = 'array')),
    total INTEGER CHECK (total IS NULL OR total >= 0),
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, cache_key),
    CHECK (
        (kind = 'documents' AND documents IS NOT NULL AND total IS NULL)
        OR (kind = 'total' AND total IS NOT NULL AND documents IS NULL)
    )
) STRICT;

CREATE INDEX platform_list_cache_expiry ON platform_list_cache (expires_at_ms);