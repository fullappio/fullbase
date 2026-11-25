-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT collection_id,key,
       json_extract(definition,'$.relationType') AS relation_type,
       json_extract(definition,'$.side') AS side,
       json_extract(definition,'$.twoWayKey') AS two_way_key
FROM platform_collection_schema
WHERE project_id='parity-relationship' AND kind='attribute'
  AND json_extract(definition,'$.type')='relationship'
ORDER BY collection_id,key;

SELECT id,
       json_extract(response,'$.label') AS label,
       json_extract(response,'$.owner') AS owner,
       json_type(response,'$.owner') AS owner_type,
       json_type(response,'$.ownedChildren') AS owned_children_type
FROM platform_data_records
WHERE project_id='parity-relationship'
ORDER BY id;

SELECT audit_event,count(*) AS events
FROM platform_outbox
WHERE project_id='parity-relationship'
GROUP BY audit_event ORDER BY audit_event;

SELECT (SELECT count(*) FROM platform_schema_jobs WHERE project_id='parity-relationship') AS schema_jobs,
       (SELECT count(*) FROM platform_collection_schema
         WHERE project_id='parity-relationship' AND kind='attribute'
           AND json_extract(definition,'$.type')='relationship') AS relationship_attributes,
       (SELECT count(*) FROM platform_data_records
         WHERE project_id='parity-relationship' AND json_type(response,'$.ownedChildren') IS NOT NULL) AS virtual_side_rows;
