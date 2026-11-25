-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT count(*) AS matching_legacy_records,
       sum(json_extract(response,'$.count') IS NOT 4+CAST(substr(id,8) AS INTEGER)%5) AS wrong_counters,
       sum((response -> '$.tokens') IS NOT CASE WHEN id='filter-139'
           THEN '["a","tail","late"]' ELSE '["a","tail"]' END) AS wrong_arrays
FROM platform_data_records
WHERE project_id='parity-bulk-red' AND database_id='bulk-legacy'
  AND collection_id='operator-filter-items';

SELECT project_id,database_id,id,json_extract(response,'$.tag') AS tag,
       response -> '$.count' AS counter,response -> '$.active' AS active,
       response -> '$.embeddings' AS embeddings
FROM platform_data_records
WHERE collection_id='operator-filter-items' AND database_id<>'bulk-legacy'
ORDER BY project_id,database_id,id;

SELECT project_id,event,json_extract(payload,'$."$id"') AS record_id,
       payload -> '$.count' AS counter,payload -> '$.tokens' AS tokens
FROM platform_outbox
WHERE coalesce(json_extract(payload,'$."$collectionId"'),json_extract(payload,'$."$tableId"'))='operator-filter-items'
ORDER BY id;

SELECT 'filtered_runs' AS stage,count(*) AS remaining FROM platform_record_operator_runs
UNION ALL
SELECT 'filtered_rows',count(*) FROM platform_record_operator_rows
UNION ALL
SELECT 'record_batch',count(*) FROM platform_record_batch;
