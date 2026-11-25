-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id, id, type, json_extract(response, '$.enabled') AS enabled
FROM platform_database_catalog
WHERE project_id IN ('parity-catalog-red', 'parity-catalog-blue')
ORDER BY project_id, id;

SELECT event, audit_event, audit_resource, actor_id,
       json_extract(payload, '$.type') AS database_type,
       json_extract(payload, '$.name') AS database_name
FROM platform_outbox
WHERE project_id = 'parity-catalog-red'
  AND audit_resource IN ('database/typed-new-doc', 'database/typed-new-vector')
ORDER BY id;
