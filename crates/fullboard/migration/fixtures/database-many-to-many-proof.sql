-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT collection_id,key,
       json_extract(definition,'$.relationType') AS relation_type,
       json_extract(definition,'$.side') AS side,
       json_extract(definition,'$.twoWayKey') AS two_way_key
FROM platform_collection_schema
WHERE project_id='parity-relationship' AND kind='attribute'
  AND json_extract(definition,'$.type')='relationship'
ORDER BY collection_id,key;

SELECT parent_collection_id,parent_key,parent_id,child_collection_id,child_key,child_id
FROM platform_record_relations
WHERE project_id='parity-relationship'
ORDER BY parent_id,child_id;

SELECT id,
       json_type(response,'$.links') AS links_type,
       json_type(response,'$.parents') AS parents_type
FROM platform_data_records
WHERE project_id='parity-relationship'
ORDER BY id;

SELECT audit_event,count(*) AS events
FROM platform_outbox
WHERE project_id='parity-relationship'
GROUP BY audit_event ORDER BY audit_event;

SELECT (SELECT count(*) FROM platform_schema_jobs WHERE project_id='parity-relationship') AS schema_jobs,
       (SELECT count(*) FROM platform_record_relations WHERE project_id='parity-relationship') AS links,
       (SELECT count(*) FROM platform_collection_schema
         WHERE project_id='parity-relationship' AND kind='attribute'
           AND json_extract(definition,'$.relationType')='manyToMany') AS many_to_many_attributes;
