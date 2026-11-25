-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id,database_id,id,json_extract(response,'$.tag') AS tag,
       response -> '$.count' AS counter,response -> '$.tokens' AS tokens,
       response -> '$.ranks' AS ranks,response -> '$.active' AS active,
       response -> '$.fraction' AS fraction,response -> '$.eventAt' AS event_at,
       response -> '$.descriptor.method' AS descriptor
FROM platform_data_records
WHERE collection_id='operator-items'
ORDER BY project_id,database_id,id;

SELECT json_extract(payload,'$."$databaseId"') AS database_id,
       json_extract(payload,'$."$id"') AS record_id,audit_event,
       payload -> '$.count' AS counter
FROM platform_outbox
WHERE project_id='parity-bulk-red'
  AND coalesce(json_extract(payload,'$."$collectionId"'),json_extract(payload,'$."$tableId"'))='operator-items'
ORDER BY platform_outbox.id;

SELECT count(*) AS staged_rows FROM platform_record_batch;
