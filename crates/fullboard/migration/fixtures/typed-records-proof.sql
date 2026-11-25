-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id, database_id, collection_id, id,
       json_extract(response, '$.name') AS name,
       json_extract(response, '$.details.active') AS active
FROM platform_data_records
WHERE project_id IN ('parity-catalog-red', 'parity-catalog-blue')
ORDER BY project_id, database_id, collection_id, id;

SELECT o.project_id, o.event, o.audit_event,
       json_extract(o.payload, '$.details.score') AS score,
       json_extract(o.payload, '$.embeddings') AS embeddings,
       json_extract(o.payload, '$.metadata.count') AS metadata_count,
       a.parent_acl, a.child_security, a.resource_version IS NOT NULL AS snapshot_present
FROM platform_outbox o
LEFT JOIN platform_realtime_acl a ON a.outbox_id = o.id
WHERE o.project_id IN ('parity-catalog-red', 'parity-catalog-blue')
  AND (o.event LIKE 'documentsdb.%' OR o.event LIKE 'vectorsdb.%')
ORDER BY o.id;
