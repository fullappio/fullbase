-- Recette D1 du premier niveau d'imbrication.
-- Le manifeste database-nested-relationships.json couvre aussi deux niveaux depuis l'extension
-- profonde : exécuter database-nested-relationships-depth-proof.sql pour les lignes, les liens
-- et les compteurs de ce profil. Les requêtes ci-dessous restent valables pour le niveau un.
SELECT id,json_extract(response,'$.label') AS label,json_extract(response,'$.parent') AS parent,
       json_type(response,'$.children') AS children_type
FROM platform_data_records
WHERE project_id='parity-relationship' AND collection_id='relation-children'
ORDER BY id;

SELECT id,json_extract(response,'$.name') AS name,json_type(response,'$.children') AS children_type
FROM platform_data_records
WHERE project_id='parity-relationship' AND collection_id='relation-parents'
ORDER BY id;

SELECT count(*) AS nested_children,
       sum(id='nested-b') AS explicit_children,
       sum(id<>'nested-b') AS generated_children,
       sum(json_extract(response,'$.parent')='parent-nested') AS linked_children
FROM platform_data_records
WHERE project_id='parity-relationship' AND collection_id='relation-children'
  AND json_extract(response,'$.parent')='parent-nested';

SELECT audit_event,count(*) AS events
FROM platform_outbox
WHERE project_id='parity-relationship'
GROUP BY audit_event ORDER BY audit_event;

SELECT (SELECT count(*) FROM platform_schema_jobs WHERE project_id='parity-relationship') AS schema_jobs,
       (SELECT count(*) FROM platform_data_records
         WHERE project_id='parity-relationship' AND collection_id='relation-parents'
           AND json_type(response,'$.children') IS NOT NULL) AS parent_children_rows;
