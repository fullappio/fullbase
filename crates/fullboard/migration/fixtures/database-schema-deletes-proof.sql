-- Recette D1 du lot « suppression d'attributs et de colonnes de relation ».
-- Profil neuf : parity-schema-delete, fixtures database-schema-deletes-*.jsonl.
-- Bases : schema-delete-tables (TablesDB), schema-delete-legacy (Legacy).
-- Tables : sd-parents, sd-children, sd-legacy-items.
-- Départ : parent-a, c-000..c-599, legacy-a importés par records-sql.
--
-- Campagne (database-schema-deletes.json), dans l'ordre :
--   * relations créées par HTTP : children/parent oneToMany twoWay,
--     links/parents manyToMany twoWay, owner manyToOne oneWay.
--   * transaction : parent-a.children = c-000..c-599 et parent-a.links =
--     c-000..c-002 au commit, puis owner lié sur c-000..c-002.
--   * suppression de children : 204, puis répétition 204 pendant le travail,
--     les deux attributs deviennent 404 et les clés parent disparaissent des
--     600 lignes enfants.
--   * indexed reste refusé en 409 et l'index reste en place.
--   * suppression de owner (one-way) : seul owner disparaît.
--   * suppression de links : les jonctions et les deux attributs disparaissent.
--   * suppression de plain en Legacy : seul plain disparaît.
--
-- État final attendu :
--   sd-parents    : name, indexed (index by-indexed intact)
--   sd-children   : label
--   sd-legacy-items : kept
--   aucune ligne de schéma children/parent/links/parents/owner/plain.
--   données : 600 enfants avec label, aucune clé parent/owner/parents ;
--             parent-a avec name, aucune clé children/links ;
--             legacy-a avec kept, aucune clé plain.
--   aucune jonction, aucun job de schéma.
--   événements de suppression : children, owner, links (column.delete) et
--   plain (attribute.delete), un seul par attribut demandé, sans doublon pour
--   les attributs inverses.

-- 1. Attributs restants par collection.
-- Attendu : 2 lignes sd-parents, 1 ligne sd-children, 1 ligne sd-legacy-items.
SELECT collection_id,key,
       json_extract(definition,'$.type') AS type,
       json_extract(definition,'$.relationType') AS relation_type,
       json_extract(definition,'$.side') AS side,
       coalesce(json_extract(definition,'$.status'),'available') AS status
FROM platform_collection_schema
WHERE project_id='parity-schema-delete' AND kind='attribute'
ORDER BY collection_id,key;

-- 2. Aucun attribut de relation ni colonne supprimée ne subsiste.
-- Attendu : 0.
SELECT count(*) AS removed_attributes
FROM platform_collection_schema
WHERE project_id='parity-schema-delete' AND kind='attribute'
  AND key IN ('children','parent','links','parents','owner','plain');

-- 3. L'index dépendant de indexed est toujours présent.
-- Attendu : 1 ligne, attributes ["indexed"], status available.
SELECT key,json_extract(definition,'$.type') AS type,
       json_extract(definition,'$.attributes') AS attributes,
       coalesce(json_extract(definition,'$.status'),'available') AS status
FROM platform_collection_schema
WHERE project_id='parity-schema-delete' AND kind='index';

-- 4. Données restantes et clés relationnelles nettoyées.
-- Attendu : 602 lignes (600 c-*, parent-a, legacy-a), zéro clé
-- parent/owner/parents/children/links/plain, 600 labels, keep conservé.
SELECT collection_id,count(*) AS rows,
       sum(json_type(response,'$.parent') IS NOT NULL) AS parent_keys,
       sum(json_type(response,'$.owner') IS NOT NULL) AS owner_keys,
       sum(json_type(response,'$.parents') IS NOT NULL) AS parents_keys,
       sum(json_type(response,'$.children') IS NOT NULL) AS children_keys,
       sum(json_type(response,'$.links') IS NOT NULL) AS links_keys,
       sum(json_type(response,'$.plain') IS NOT NULL) AS plain_keys,
       sum(json_extract(response,'$.label') IS NOT NULL) AS labels,
       sum(json_extract(response,'$.kept') IS NOT NULL) AS kept
FROM platform_data_records
WHERE project_id='parity-schema-delete'
GROUP BY collection_id
ORDER BY collection_id;

-- 5. Détail des lignes survivantes.
-- Attendu : parent-a (name), legacy-a (keep), 600 enfants (label).
SELECT collection_id,id,
       json_extract(response,'$.name') AS name,
       json_extract(response,'$.label') AS label,
       json_extract(response,'$.kept') AS kept
FROM platform_data_records
WHERE project_id='parity-schema-delete'
  AND (id IN ('parent-a','legacy-a') OR id LIKE 'c-%')
ORDER BY collection_id,id
LIMIT 5;

SELECT count(*) AS surviving_children
FROM platform_data_records
WHERE project_id='parity-schema-delete' AND collection_id='sd-children';

-- 6. Aucune jonction manyToMany restante.
-- Attendu : 0.
SELECT count(*) AS junctions
FROM platform_record_relations
WHERE project_id='parity-schema-delete';

-- 7. Aucun job de schéma restant.
-- Attendu : 0.
SELECT count(*) AS schema_jobs
FROM platform_schema_jobs
WHERE project_id='parity-schema-delete';

-- 8. Un seul événement de suppression par attribut demandé.
-- Attendu : column.delete 3 (children, owner, links), attribute.delete 1 (plain).
-- Aucun événement pour parent, parents ni une deuxième fois pour children/links.
SELECT audit_event,json_extract(payload,'$.key') AS key,count(*) AS events
FROM platform_outbox
WHERE project_id='parity-schema-delete'
  AND audit_event IN ('column.delete','attribute.delete')
GROUP BY audit_event,key
ORDER BY audit_event,key;

SELECT count(*) AS delete_events
FROM platform_outbox
WHERE project_id='parity-schema-delete'
  AND audit_event IN ('column.delete','attribute.delete');

-- 9. Le payload de suppression ne cite que l'attribut demandé.
-- Attendu : children, links, owner, plain ; jamais parent ni parents.
SELECT json_extract(payload,'$.key') AS key
FROM platform_outbox
WHERE project_id='parity-schema-delete'
  AND audit_event IN ('column.delete','attribute.delete')
ORDER BY key;

-- 10. Aucun attribut de relation ne conserve un statut deleting.
-- Attendu : 0.
SELECT count(*) AS stuck_deleting
FROM platform_collection_schema
WHERE project_id='parity-schema-delete' AND kind='attribute'
  AND json_extract(definition,'$.status')='deleting';