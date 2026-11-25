-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id, database_id, id, source_sequence,
       json_type(response, '$.retired') AS retired_type,
       json_extract(response, '$.title') AS title,
       json_extract(response, '$.tag') AS tag,
       json_extract(response, '$.metadata.kind') AS metadata_kind,
       json_extract(response, '$."$permissions"') AS permissions
FROM platform_data_records
WHERE project_id IN ('parity-bulk-red', 'parity-bulk-blue')
ORDER BY project_id, database_id, source_sequence;

SELECT o.project_id, o.actor_id, o.event, o.audit_event, o.audit_resource,
       json_extract(o.payload, '$."$sequence"') AS sequence,
       json_extract(o.payload, '$."$updatedAt"') AS updated_at,
       a.resource_version IS NOT NULL AS snapshot_present
FROM platform_outbox o
LEFT JOIN platform_realtime_acl a ON a.outbox_id = o.id
WHERE o.project_id IN ('parity-bulk-red', 'parity-bulk-blue')
ORDER BY o.id;
