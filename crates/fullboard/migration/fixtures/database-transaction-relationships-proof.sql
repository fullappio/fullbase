-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT collection_id,id,
       json_extract(response,'$."$sequence"') AS sequence,
       json_extract(response,'$.label') AS label,
       json_extract(response,'$.name') AS name,
       json_extract(response,'$.parent') AS parent,
       json_type(response,'$.parent') AS parent_type,
       json_type(response,'$.children') AS children_type,
       json_type(response,'$.links') AS links_type,
       json_type(response,'$.parents') AS parents_type
FROM platform_data_records
WHERE project_id='parity-relationship'
ORDER BY collection_id,id;

SELECT parent_collection_id,parent_key,parent_id,child_collection_id,child_key,child_id
FROM platform_record_relations
WHERE project_id='parity-relationship'
ORDER BY parent_id,child_id;

SELECT collection_id,count(*) AS relationship_attributes
FROM platform_collection_schema
WHERE project_id='parity-relationship' AND kind='attribute'
  AND json_extract(definition,'$.type')='relationship'
GROUP BY collection_id ORDER BY collection_id;

SELECT audit_event,count(*) AS events,sum(transaction_position IS NOT NULL) AS transactional
FROM platform_outbox
WHERE project_id='parity-relationship'
GROUP BY audit_event ORDER BY audit_event;

SELECT count(*) AS events,sum(transaction_position IS NOT NULL) AS transactional_events
FROM platform_outbox
WHERE project_id='parity-relationship';

SELECT count(*) AS payloads_with_virtual_relations
FROM platform_outbox
WHERE project_id='parity-relationship'
  AND (json_type(payload,'$.children') IS NOT NULL
    OR json_type(payload,'$.links') IS NOT NULL
    OR json_type(payload,'$.parents') IS NOT NULL);

SELECT count(*) AS transactions,sum(status='committed') AS committed,sum(status='failed') AS failed,
       sum(operations) AS operations
FROM platform_transactions
WHERE project_id='parity-relationship';

SELECT (SELECT count(*) FROM platform_transaction_operations WHERE project_id='parity-relationship') AS operations,
       (SELECT count(*) FROM platform_transaction_views WHERE project_id='parity-relationship') AS views,
       (SELECT count(*) FROM platform_transaction_patches WHERE project_id='parity-relationship') AS patches,
       (SELECT count(*) FROM platform_transaction_upsert_specs WHERE project_id='parity-relationship') AS upsert_specs,
       (SELECT count(*) FROM platform_transaction_relations WHERE project_id='parity-relationship') AS relations,
       (SELECT count(*) FROM platform_schema_jobs WHERE project_id='parity-relationship') AS schema_jobs,
       (SELECT count(*) FROM platform_data_records
         WHERE project_id='parity-relationship' AND id='bulk-relation') AS bulk_relation;

SELECT (SELECT count(*) FROM platform_data_records WHERE project_id='parity-relationship') AS documents,
       (SELECT count(*) FROM platform_data_records
         WHERE project_id='parity-relationship' AND json_type(response,'$.parent')='text') AS scalar_links,
       (SELECT count(*) FROM platform_data_records
         WHERE project_id='parity-relationship'
           AND (json_type(response,'$.children') IS NOT NULL
             OR json_type(response,'$.links') IS NOT NULL
             OR json_type(response,'$.parents') IS NOT NULL)) AS virtual_keys,
       (SELECT count(*) FROM platform_record_relations WHERE project_id='parity-relationship') AS junction_links,
       (SELECT count(*) FROM platform_collection_schema
         WHERE project_id='parity-relationship' AND kind='attribute'
           AND json_extract(definition,'$.type')='relationship') AS relationship_attributes;
