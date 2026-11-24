-- Recette D1 du lot « écritures et effets de suppression des relations à sens unique ».
-- Profil neuf : parity-oneway, fixtures database-relationship-oneway-*.jsonl.
-- Base : oneway-tables. Tables : oneway-owners, oneway-pets.
-- Aucune relation dans les fixtures : les quatre relations sont créées par
-- database-relationship-oneway.json via la route schema.
--
-- Campagne (database-relationship-oneway.json) :
--   * oneway-pets.owner    manyToOne  twoWay=false, onDelete=restrict ;
--   * oneway-pets.keeper   manyToOne  twoWay=false, onDelete=setNull ;
--   * oneway-owners.links  manyToMany twoWay=false, onDelete=setNull ;
--   * oneway-owners.favorite oneToOne twoWay=false, onDelete=setNull.
--   * owner-restrict a pet-a.owner ; DELETE owner-restrict -> 403 immédiat ;
--     DELETE owner-restrict dans une transaction -> commit 403.
--   * owner-now a pet-a.keeper ; DELETE owner-now -> 204, keeper NULL immédiat.
--   * owner-later a pet-b.keeper ; DELETE owner-later dans une transaction
--     validée -> 204, keeper NULL différé.
--   * owner-links reçoit links=[pet-a] en immédiat, puis est supprimé : la
--     jonction doit disparaître.
--   * owner-keep reçoit links=[pet-a,pet-b,pet-c] dans une transaction validée
--     et survit : les trois jonctions différées sont créées.
--   * owner-favorite reçoit favorite=pet-a à la création, favorite=pet-b par
--     PATCH, est relu, puis supprimé.
--   * pet-b est supprimé immédiatement : sa jonction avec owner-keep doit
--     disparaître (nettoyage du côté enfant, attribut manyToMany déclaré sur
--     le pair).
--   * pet-c est supprimé dans une transaction validée : même nettoyage différé.
--
-- État final attendu :
--   oneway-owners : owner-keep uniquement.
--   oneway-pets   : pet-a uniquement, owner et keeper NULL.
--   une seule jonction : owners/links/owner-keep -> pets/ownersByLink/pet-a.
--   absents : owner-restrict, owner-now, owner-later, owner-links, owner-favorite,
--             pet-b, pet-c.

-- 1. Lignes restantes et clés scalaires.
-- Attendu : 2 lignes (owner-keep, pet-a).
--   pet-a.owner NULL, pet-a.keeper NULL.
--   Aucune clé virtuelle links/favorite stockée sur le pet.
--   owner-keep ne stocke pas links (manyToMany = jonction uniquement).
SELECT collection_id,id,coalesce(source_sequence,rowid) AS sequence,
       json_extract(response,'$.name') AS name,
       json_extract(response,'$.animal') AS animal,
       json_extract(response,'$.owner') AS owner,
       json_type(response,'$.owner') AS owner_type,
       json_extract(response,'$.keeper') AS keeper,
       json_type(response,'$.keeper') AS keeper_type,
       json_type(response,'$.links') AS links_type,
       json_type(response,'$.favorite') AS favorite_type
FROM platform_data_records
WHERE project_id='parity-oneway'
  AND collection_id IN ('oneway-owners','oneway-pets')
ORDER BY collection_id,sequence,id;

-- 2. Aucun lien scalaire orphelin pour les deux manyToOne à sens unique.
-- Attendu : 0. owner et keeper sont NULL partout.
SELECT count(*) AS scalar_links
FROM platform_data_records
WHERE project_id='parity-oneway' AND collection_id='oneway-pets'
  AND (json_type(response,'$.owner')='text' OR json_type(response,'$.keeper')='text');

-- 3. Jonction manyToMany à sens unique.
-- Attendu : 1 ligne, celle de owner-keep vers pet-a, avec la clé de l'attribut
-- parent (links) et le twoWayKey de la relation (ownersByLink) côté enfant.
-- Les jonctions vers pet-b (suppression immédiate) et pet-c (suppression
-- différée) ont été retirées du côté enfant.
SELECT parent_collection_id,parent_key,parent_id,
       child_collection_id,child_key,child_id
FROM platform_record_relations
WHERE project_id='parity-oneway'
ORDER BY parent_collection_id,parent_key,parent_id,child_id;

SELECT count(*) AS junction_links
FROM platform_record_relations
WHERE project_id='parity-oneway';

-- 4. Aucune jonction orpheline : ni parent ni enfant absent.
-- Attendu : 0. La jonction immédiate de owner-links a été nettoyée à sa
-- suppression, celles de pet-b et pet-c à la suppression des enfants, et la
-- jonction restante de owner-keep vers pet-a est valide.
SELECT count(*) AS orphan_junctions
FROM platform_record_relations AS relation
WHERE relation.project_id='parity-oneway'
  AND (
      NOT EXISTS (
          SELECT 1 FROM platform_data_records AS parent
          WHERE parent.project_id=relation.project_id
            AND parent.collection_id=relation.parent_collection_id
            AND parent.id=relation.parent_id
      )
      OR NOT EXISTS (
          SELECT 1 FROM platform_data_records AS child
          WHERE child.project_id=relation.project_id
            AND child.collection_id=relation.child_collection_id
            AND child.id=relation.child_id
      )
  );

-- 5. Une relation à sens unique ne crée que l'attribut parent.
-- Attendu : 4 lignes, toutes twoWay=0 et side=parent.
--   Aucun attribut ownersByPet, petsByKeeper, ownersByLink ou favoritedBy.
SELECT collection_id,key,
       json_extract(definition,'$.type') AS type,
       json_extract(definition,'$.relationType') AS relation_type,
       json_extract(definition,'$.relatedCollection') AS related_collection,
       json_extract(definition,'$.twoWay') AS two_way,
       json_extract(definition,'$.twoWayKey') AS two_way_key,
       json_extract(definition,'$.side') AS side,
       json_extract(definition,'$.onDelete') AS on_delete
FROM platform_collection_schema
WHERE project_id='parity-oneway' AND kind='attribute'
  AND json_extract(definition,'$.type')='relationship'
ORDER BY collection_id,key;

SELECT count(*) AS inverse_attributes
FROM platform_collection_schema
WHERE project_id='parity-oneway' AND kind='attribute'
  AND key IN ('ownersByPet','petsByKeeper','ownersByLink','favoritedBy');

-- 6. Événements row.* : les refus 403 n'émettent rien.
-- Attendu :
--   row.create : 9 (3 pets + 6 owners), 0 transactionnel, 0 realtime_only.
--   row.update : 7, dont 2 transactionnels (owner-keep.links et le pair pet-b)
--                et 2 realtime_only (détachements keeper de pet-a et pet-b).
--   row.delete : 7, dont 2 transactionnels (owner-later, pet-c).
SELECT audit_event,count(*) AS events,
       sum(transaction_position IS NOT NULL) AS transactional,
       sum(coalesce(realtime_only,0)) AS realtime_only
FROM platform_outbox
WHERE project_id='parity-oneway'
  AND audit_event IN ('row.create','row.update','row.delete')
GROUP BY audit_event
ORDER BY audit_event;

-- 7. Détachements setNull à sens unique : deux événements pair realtime-only.
-- Attendu : pet-a (immédiat) et pet-b (transactionnel), keeper JSON null,
-- $tableId texte, $collectionId absent, audit_resource vide.
SELECT id,event,audit_event,audit_resource,
       transaction_token,transaction_position,
       json_extract(payload,'$."$id"') AS row_id,
       json_extract(payload,'$."$databaseId"') AS database_id,
       json_extract(payload,'$."$tableId"') AS table_id,
       json_type(payload,'$."$tableId"') AS table_id_type,
       json_type(payload,'$."$collectionId"') AS collection_id_type,
       json_extract(payload,'$.keeper') AS keeper,
       json_type(payload,'$.keeper') AS keeper_type,
       json_extract(payload,'$.owner') AS owner,
       json_type(payload,'$.owner') AS owner_type
FROM platform_outbox
WHERE project_id='parity-oneway' AND realtime_only=1
ORDER BY id;

-- 8. Aucun événement de détachement ne conserve un id encore lié.
-- Attendu : 0.
SELECT count(*) AS peer_payloads_with_keeper_value
FROM platform_outbox
WHERE project_id='parity-oneway' AND realtime_only=1
  AND json_type(payload,'$.keeper') IN ('text','integer','real','array','object');

-- 9. Suppressions : aucune trace des refus restrict.
-- Attendu : 7 row.delete (owner-restrict, owner-now, owner-later, owner-links,
-- owner-favorite, pet-b, pet-c), deux transactionnelles ; owner-restrict une
-- seule fois.
SELECT json_extract(payload,'$."$id"') AS row_id,
       count(*) AS deletes,
       sum(transaction_position IS NOT NULL) AS transactional
FROM platform_outbox
WHERE project_id='parity-oneway' AND audit_event='row.delete'
GROUP BY row_id
ORDER BY row_id;

-- 10. Transactions : 3 commits, 1 échec restrict.
-- Attendu : committed 3 / 3 opérations (links, owner-later, pet-c) ;
--           failed 1 / 1 opération avec failure préfixé 'restrict'.
SELECT status,count(*) AS transactions,
       sum(operations) AS operations,
       sum(failure IS NOT NULL) AS with_failure,
       sum(failure LIKE 'restrict%') AS restrict_failures
FROM platform_transactions
WHERE project_id='parity-oneway'
GROUP BY status
ORDER BY status;

-- 11. Aucun événement rattaché à la transaction restrict échouée.
-- Attendu : 0.
SELECT count(*) AS events_on_failed_transactions
FROM platform_outbox AS event
JOIN platform_transactions AS tx
  ON (tx.project_id,tx.finalization_token)=(event.project_id,event.transaction_token)
WHERE event.project_id='parity-oneway' AND tx.status='failed';

-- 12. Résidus de plan et de relations de transaction.
-- Attendu : 0 partout (operations peut valoir 1 pour la restrict échouée si
-- son journal est conservé, comme dans database-relationship-deletes-proof.sql).
SELECT
  (SELECT count(*) FROM platform_transaction_relations
    WHERE project_id='parity-oneway') AS relations,
  (SELECT count(*) FROM platform_transaction_operations
    WHERE project_id='parity-oneway') AS operations,
  (SELECT count(*) FROM platform_transaction_views
    WHERE project_id='parity-oneway') AS views,
  (SELECT count(*) FROM platform_transaction_patches
    WHERE project_id='parity-oneway') AS patches,
  (SELECT count(*) FROM platform_transaction_baselines
    WHERE project_id='parity-oneway') AS baselines,
  (SELECT count(*) FROM platform_transaction_nested_specs
    WHERE project_id='parity-oneway') AS nested_specs,
  (SELECT count(*) FROM platform_record_delete_plan
    WHERE project_id='parity-oneway') AS delete_plan;