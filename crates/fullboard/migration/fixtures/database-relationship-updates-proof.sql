-- Recette D1 du lot « modifications d'attributs de relation ».
-- Profil neuf : parity-relationship, fixtures database-relationship-*.jsonl.
-- Base : relation-tables. Tables : relation-parents, relation-children.
-- Départ : parent-a, child-a, child-b (aucune relation).
--
-- Campagne (database-relationship-updates.json) :
--   * relation two-way oneToMany children/parent, onDelete restrict ;
--   * parent-a lié à child-a et child-b ;
--   * renommage de parent en owner : les deux attributs changent de clé
--     réciproque et la valeur scalaire child.*.parent devient child.*.owner ;
--   * onDelete setNull sur children : la valeur est répercutée sur owner ;
--   * doublon label, clé invalide et onDelete d'une relation one-way refusés ;
--   * renommage d'une relation one-way oneWayChildren -> oneWayOffspring.
--
-- Les index d'une relation sont refusés par la référence à la création ; la
-- réécriture des métadonnées d'index du lot Rust se vérifie donc sur une
-- collection importée qui en contient déjà un (requête 3, vide sur ce profil).
--
-- État final attendu :
--   relation-parents  : name, children (twoWayKey owner, setNull),
--                       oneWayOffspring (one-way, restrict)
--   relation-children : label, owner (twoWayKey children, setNull)
--   child-a et child-b : owner = parent-a, aucune clé parent stockée
--   événements        : 2 column.create, 3 column.update, 1 row.update

-- 1. Attributs de relation et clés réciproques.
-- Attendu : children/owner deux-way avec onDelete setNull ; oneWayOffspring
-- sans réciproque, onDelete restrict.
SELECT collection_id,key,
       json_extract(definition,'$.type') AS type,
       json_extract(definition,'$.status') AS status,
       json_extract(definition,'$.relatedCollection') AS related_collection,
       json_extract(definition,'$.relationType') AS relation_type,
       json_extract(definition,'$.twoWay') AS two_way,
       json_extract(definition,'$.twoWayKey') AS two_way_key,
       json_extract(definition,'$.onDelete') AS on_delete,
       json_extract(definition,'$.side') AS side
FROM platform_collection_schema
WHERE project_id='parity-relationship' AND kind='attribute'
ORDER BY collection_id,key;

-- 2. Les anciennes clés ne survivent pas dans le schéma.
-- Attendu : 0 ligne pour parent et oneWayChildren.
SELECT count(*) AS stale_keys
FROM platform_collection_schema
WHERE project_id='parity-relationship' AND kind='attribute'
  AND key IN ('parent','oneWayChildren');

-- 3. Un index importé qui référence l'ancienne clé suivrait le renommage.
-- Attendu sur un import qui en contient un : attributes [..., owner, ...],
-- status et lengths conservés, aucune perte de ligne d'index. Le profil de ce
-- manifeste n'en crée pas, la requête doit donc être vide ici.
SELECT key,
       json_extract(definition,'$.status') AS status,
       json_extract(definition,'$.attributes') AS attributes,
       json_extract(definition,'$.columns') AS columns
FROM platform_collection_schema
WHERE project_id='parity-relationship' AND kind='index'
ORDER BY key;

-- 4. Valeurs stockées déplacées et clé virtuelle absente du payload.
-- Attendu : child-a et child-b portent owner = parent-a, parent est NULL ;
-- aucune ligne ne stocke children ni oneWayOffspring.
SELECT id,
       json_extract(response,'$.label') AS label,
       json_extract(response,'$.parent') AS parent,
       json_type(response,'$.parent') AS parent_type,
       json_extract(response,'$.owner') AS owner,
       json_type(response,'$.children') AS children_type,
       json_type(response,'$.oneWayChildren') AS one_way_children_type,
       json_type(response,'$.oneWayOffspring') AS one_way_offspring_type
FROM platform_data_records
WHERE project_id='parity-relationship'
ORDER BY collection_id,id;

-- 5. Un seul événement par mutation acceptée, aucun pour les refus.
-- Attendu : column.create = 2, column.update = 3, row.update = 1. Les refus
-- doublon, clé invalide et one-way onDelete n'ajoutent aucune ligne.
SELECT audit_event,count(*) AS events
FROM platform_outbox
WHERE project_id='parity-relationship'
GROUP BY audit_event ORDER BY audit_event;

-- 6. Les modifications de relation sont synchrones : aucun job résiduel.
-- Attendu : schema_jobs = 0, relationships = 3, jonctions = 0.
SELECT (SELECT count(*) FROM platform_schema_jobs WHERE project_id='parity-relationship') AS schema_jobs,
       (SELECT count(*) FROM platform_collection_schema
         WHERE project_id='parity-relationship' AND kind='attribute'
           AND json_extract(definition,'$.type')='relationship') AS relationships,
       (SELECT count(*) FROM platform_record_relations WHERE project_id='parity-relationship') AS junctions;