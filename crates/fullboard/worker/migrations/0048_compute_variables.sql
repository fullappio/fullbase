CREATE TABLE platform_compute_variables (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id TEXT NOT NULL,
    resource_kind TEXT NOT NULL CHECK(resource_kind IN ('function','site')),
    resource_id TEXT NOT NULL,
    resource_sequence TEXT NOT NULL,
    id TEXT NOT NULL,
    key TEXT NOT NULL COLLATE NOCASE CHECK(key<>''),
    description TEXT NOT NULL DEFAULT '',
    secret INTEGER NOT NULL CHECK(secret IN (0,1)),
    value TEXT,
    sealed TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    revision TEXT NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    CHECK ((secret=1 AND value IS NULL) OR (secret=0 AND value IS NOT NULL AND sealed IS NULL)),
    CHECK (sealed IS NULL OR (json_valid(sealed) AND json_type(sealed)='object')),
    UNIQUE(project_id,id),
    UNIQUE(project_id,resource_kind,resource_id,resource_sequence,key),
    FOREIGN KEY(project_id,resource_kind,resource_id,resource_sequence)
        REFERENCES platform_compute_resources(project_id,kind,id,source_sequence) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_compute_variables_by_resource
    ON platform_compute_variables(project_id,resource_kind,resource_id,resource_sequence,sequence);

CREATE VIEW platform_compute_variable_views AS
SELECT project_id,resource_kind,resource_id,resource_sequence,sequence,id AS cursor_key,1 AS eligible,
       json_object('$id',id,'$createdAt',created_at,'$updatedAt',updated_at,'key',key,'description',description,
          'secret',json(CASE WHEN secret=1 THEN 'true' ELSE 'false' END),
          'value',CASE WHEN secret=0 THEN value END,'resourceType',resource_kind,'resourceId',resource_id) AS response
FROM platform_compute_variables;

INSERT INTO platform_compute_variables
   (project_id,resource_kind,resource_id,resource_sequence,id,key,description,secret,value,created_at,updated_at)
SELECT r.project_id,r.kind,r.id,r.source_sequence,json_extract(v.value,'$."$id"'),json_extract(v.value,'$.key'),
       coalesce(json_extract(v.value,'$.description'),''),
       coalesce(json_extract(v.value,'$.secret'),0)=1,
       CASE WHEN coalesce(json_extract(v.value,'$.secret'),0)<>1 THEN coalesce(json_extract(v.value,'$.value'),'') END,
       coalesce(json_extract(v.value,'$."$createdAt"'),''),
       coalesce(json_extract(v.value,'$."$updatedAt"'),'')
FROM platform_compute_resources r JOIN json_each(r.document,'$.vars') v
WHERE json_extract(v.value,'$."$id"')<>'' AND json_extract(v.value,'$.key')<>''
ORDER BY r.rowid, v.key;
