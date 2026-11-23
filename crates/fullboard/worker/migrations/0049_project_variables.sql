CREATE TABLE platform_compute_variables_next (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id TEXT NOT NULL REFERENCES platform_projects(id) ON DELETE CASCADE,
    resource_kind TEXT NOT NULL CHECK(resource_kind IN ('function','site','project')),
    compute_kind TEXT GENERATED ALWAYS AS (nullif(resource_kind,'project')) VIRTUAL,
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
    CHECK (
        (resource_kind='project' AND resource_id='' AND resource_sequence='') OR
        (resource_kind<>'project' AND resource_id<>'' AND resource_sequence<>'')
    ),
    FOREIGN KEY(project_id,compute_kind,resource_id,resource_sequence)
        REFERENCES platform_compute_resources(project_id,kind,id,source_sequence) ON DELETE CASCADE
) STRICT;

INSERT INTO platform_compute_variables_next(
    sequence,project_id,resource_kind,resource_id,resource_sequence,id,key,description,
    secret,value,sealed,created_at,updated_at,revision
)
SELECT sequence,project_id,resource_kind,resource_id,resource_sequence,id,key,description,
       secret,value,sealed,created_at,updated_at,revision
FROM platform_compute_variables;

DROP VIEW platform_compute_variable_views;
DROP TABLE platform_compute_variables;
ALTER TABLE platform_compute_variables_next RENAME TO platform_compute_variables;

CREATE INDEX platform_compute_variables_by_resource
    ON platform_compute_variables(project_id,resource_kind,resource_id,resource_sequence,sequence);

CREATE VIEW platform_compute_variable_views AS
SELECT project_id,resource_kind,resource_id,resource_sequence,sequence,id AS cursor_key,1 AS eligible,
       json_object('$id',id,'$createdAt',created_at,'$updatedAt',updated_at,'key',key,'description',description,
          'secret',json(CASE WHEN secret=1 THEN 'true' ELSE 'false' END),
          'value',CASE WHEN secret=0 THEN value END,'resourceType',resource_kind,'resourceId',resource_id) AS response
FROM platform_compute_variables;
