-- Recette D1 du lot « suppression d'une collection ou table liée ».
-- Profil neuf : parity-collection-delete, fixtures collection-deletes-*.jsonl.
-- Base : collection-delete-tables (TablesDB).
-- Tables : cd-parents (supprimée), cd-children, cd-peers, cd-unrelated.
-- Départ : parent-a, parent-b, child-a, child-b, peer-a, unrelated-a importés
-- par records-sql, puis quatre attributs de relation créés par HTTP.
--
-- Campagne (database-collection-deletes.json), dans l'ordre :
--   * children/parent oneToMany twoWay et links/parents manyToMany twoWay sur
--     cd-parents, owner manyToOne oneWay sur cd-peers vers cd-parents, et
--     other manyToOne oneWay sur cd-unrelated vers cd-peers.
--   * child-a.parent = parent-a, parent-a.links = [child-a] (une jonction),
--     peer-a.owner = parent-a et unrelated-a.other = peer-a.
--   * DELETE de cd-parents : 204. Une répétition répond 404 table_not_found.
--     La collection, sa réponse, ses attributs, ses index, ses séquences et ses
--     lignes disparaissent. Les attributs inverses parent/parents et l'attribut
--     one-way owner sont retirés de leurs collections avec leurs clés stockées ;
--     la jonction manyToMany est supprimée.
--   * cd-children et cd-peers survivent avec leurs lignes ; la relation
--     cd-unrelated.other vers cd-peers et sa valeur restent intactes.
--
-- État final attendu :
--   catalogue    : cd-children, cd-peers, cd-unrelated, sans cd-parents.
--   schéma       : label (cd-children), note (cd-peers), plain et other
--                  (cd-unrelated). Aucun index, aucune ligne vers cd-parents.
--   données      : child-a, child-b, peer-a, unrelated-a. Aucune clé parent,
--                  parents, owner ni links ; unrelated-a garde other = peer-a.
--   jonctions    : 0. Séquences : 3, sans cd-parents. Jobs, fragments et cache : 0.
--   événement    : un seul table.delete, payload pris avant le nettoyage avec
--                  les trois colonnes et l'index by-name de cd-parents.

-- 1. Catalogue restant.
-- Attendu : 3 lignes, cd-children, cd-peers et cd-unrelated.
SELECT id, json_extract(response, '$.name') AS name
FROM platform_collection_catalog
WHERE project_id = 'parity-collection-delete'
ORDER BY id;

-- 2. La collection supprimée n'a plus de ligne de catalogue.
-- Attendu : 0.
SELECT count(*) AS deleted_catalog_rows
FROM platform_collection_catalog
WHERE project_id = 'parity-collection-delete' AND id = 'cd-parents';

-- 3. Schéma restant.
-- Attendu : 4 attributs, aucun index, aucune ligne pour cd-parents.
SELECT collection_id, kind, key,
       json_extract(definition, '$.type') AS type,
       json_extract(definition, '$.relatedCollection') AS related_collection
FROM platform_collection_schema
WHERE project_id = 'parity-collection-delete'
ORDER BY collection_id, kind, key;

-- 4. Aucun attribut de relation ne pointe encore vers la collection supprimée.
-- Attendu : 0.
SELECT count(*) AS dangling_relations
FROM platform_collection_schema
WHERE project_id = 'parity-collection-delete'
  AND json_extract(definition, '$.relatedCollection') = 'cd-parents';

-- 5. Aucune ligne de schéma orpheline.
-- Attendu : 0.
SELECT count(*) AS orphan_schema
FROM platform_collection_schema AS s
LEFT JOIN platform_collection_catalog AS c
  ON (c.project_id, c.database_id, c.id) = (s.project_id, s.database_id, s.collection_id)
WHERE s.project_id = 'parity-collection-delete' AND c.id IS NULL;

-- 6. Données restantes, clés de relation nettoyées.
-- Attendu : 4 lignes. Aucune clé parent/parents/owner/links ; child-a et
-- child-b gardent leur label, peer-a son note, unrelated-a son plain et
-- other = peer-a.
SELECT collection_id, id,
       json_extract(response, '$.label') AS label,
       json_extract(response, '$.note') AS note,
       json_extract(response, '$.plain') AS plain,
       json_extract(response, '$.other') AS other,
       json_type(response, '$.parent') IS NOT NULL AS parent_key,
       json_type(response, '$.parents') IS NOT NULL AS parents_key,
       json_type(response, '$.owner') IS NOT NULL AS owner_key,
       json_type(response, '$.links') IS NOT NULL AS links_key
FROM platform_data_records
WHERE project_id = 'parity-collection-delete'
ORDER BY collection_id, id;

-- 7. Les lignes de la collection supprimée ont disparu.
-- Attendu : 0.
SELECT count(*) AS deleted_rows
FROM platform_data_records
WHERE project_id = 'parity-collection-delete' AND collection_id = 'cd-parents';

-- 8. Aucune clé de relation ne subsiste sur les lignes survivantes.
-- Attendu : 4 clés parent_key, parents_key, owner_key et links_key à 0,
-- 1 other conservé.
SELECT sum(json_type(response, '$.parent') IS NOT NULL) AS parent_keys,
       sum(json_type(response, '$.parents') IS NOT NULL) AS parents_keys,
       sum(json_type(response, '$.owner') IS NOT NULL) AS owner_keys,
       sum(json_type(response, '$.links') IS NOT NULL) AS links_keys,
       sum(json_type(response, '$.other') IS NOT NULL) AS other_keys
FROM platform_data_records
WHERE project_id = 'parity-collection-delete';

-- 9. Aucune jonction manyToMany ne subsiste.
-- Attendu : 0.
SELECT count(*) AS junctions
FROM platform_record_relations
WHERE project_id = 'parity-collection-delete';

-- 10. Les séquences de la collection supprimée sont parties avec elle.
-- Attendu : 3 lignes (cd-children, cd-peers, cd-unrelated), aucune cd-parents.
SELECT collection_id, last_sequence
FROM platform_record_sequences
WHERE project_id = 'parity-collection-delete'
ORDER BY collection_id;

-- 11. Aucun job de schéma, fragment d'import ni cache de liste ne survit.
-- Attendu : 0, 0, 0.
SELECT (SELECT count(*) FROM platform_schema_jobs
        WHERE project_id = 'parity-collection-delete') AS schema_jobs,
       (SELECT count(*) FROM platform_record_import_parts
        WHERE project_id = 'parity-collection-delete') AS import_parts,
       (SELECT count(*) FROM platform_list_cache
        WHERE project_id = 'parity-collection-delete') AS list_cache;

-- 12. Un seul événement de suppression, payload pris avant le nettoyage.
-- Attendu : 1 ligne, event databases.collection-delete-tables.tables.cd-parents.delete,
-- audit_resource database/collection-delete-tables/table/cd-parents,
-- table_id cd-parents, 3 colonnes et 1 index by-name.
SELECT audit_event, event, audit_resource,
       json_extract(payload, '$."$id"') AS table_id,
       json_array_length(payload, '$.columns') AS columns,
       json_array_length(payload, '$.indexes') AS indexes,
       json_extract(payload, '$.indexes[0].key') AS index_key
FROM platform_outbox
WHERE project_id = 'parity-collection-delete' AND audit_event = 'table.delete'
ORDER BY id;

SELECT count(*) AS delete_events
FROM platform_outbox
WHERE project_id = 'parity-collection-delete' AND audit_event = 'table.delete';

-- 13. Aucune ligne de données orpheline.
-- Attendu : 0.
SELECT count(*) AS orphan_rows
FROM platform_data_records AS r
LEFT JOIN platform_collection_catalog AS c
  ON (c.project_id, c.database_id, c.id) = (r.project_id, r.database_id, r.collection_id)
WHERE r.project_id = 'parity-collection-delete' AND c.id IS NULL;