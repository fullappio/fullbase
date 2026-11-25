-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id, database_id, id, json_extract(response, '$.name') AS name,
       json_extract(response, '$.dimension') AS dimension
FROM platform_collection_catalog
WHERE project_id IN ('parity-catalog-red', 'parity-catalog-blue')
ORDER BY project_id, database_id, id;

SELECT collection_id, kind, key
FROM platform_collection_schema
WHERE project_id = 'parity-catalog-red'
ORDER BY collection_id, kind, position;

SELECT audit_event, audit_resource, actor_id,
       json_extract(payload, '$.dimension') AS dimension,
       json_extract(payload, '$.attributes[0].size') AS embedding_size,
       json_extract(payload, '$.indexes[0].key') AS index_key
FROM platform_outbox
WHERE project_id = 'parity-catalog-red' AND audit_resource IN (
    'database/typed-shared-doc/collection/typed-collection-new-doc',
    'database/typed-shared-vector/collection/typed-collection-new-vector'
)
ORDER BY id;
