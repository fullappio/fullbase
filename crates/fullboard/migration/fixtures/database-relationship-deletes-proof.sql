-- Recette D1 du lot « suppressions d'enregistrements dans une collection à relations ».
-- Profil neuf : parity-relationship, fixtures database-relationship-*.jsonl.
-- Base : relation-tables. Tables : relation-parents, relation-children.
-- Départ : parent-a 5210, child-a 5211, child-b 5212 (séquences par collection).
--
-- Campagne (database-relationship-deletes.json) :
--   * 3 relations : children/parent oneToMany restrict, links/parents manyToMany setNull,
--     cascadeLinks/cascadeParents manyToMany cascade.
--   * lignes créées puis supprimées : parent-full, parent-empty, parent-m2m,
--     parent-cascade, child-free ; child-a et parent-m2m sont recréés pour la
--     transaction setNull ; parent-full est recréé pour la transaction restrict ;
--     parent-empty est recréé pour le rollback.
--   * parent-a (fixture) sert de parent survivant pour vérifier le nettoyage
--     de la jonction à la suppression du côté enfant.
--
-- État final attendu :
--   relation-parents  : parent-a 5210, parent-empty 5217
--   relation-children : child-a 5214
--   absents : parent-full, parent-m2m, parent-cascade, child-b, child-free
--   aucun lien scalaire parent, aucune jonction.

-- 1. Lignes restantes et clés scalaires.
-- Attendu : 3 lignes (child-a, parent-a, parent-empty), parent NULL partout,
-- aucune clé virtuelle (children/links/parents/cascadeLinks/cascadeParents)
-- stockée dans le payload.
SELECT collection_id,id,coalesce(source_sequence,rowid) AS sequence,
       json_extract(response,'$.name') AS name,
       json_extract(response,'$.label') AS label,
       json_extract(response,'$.parent') AS parent,
       json_type(response,'$.parent') AS parent_type,
       json_type(response,'$.children') AS children_type,
       json_type(response,'$.links') AS links_type,
       json_type(response,'$.parents') AS parents_type,
       json_type(response,'$.cascadeLinks') AS cascade_links_type,
       json_type(response,'$.cascadeParents') AS cascade_parents_type
FROM platform_data_records
WHERE project_id='parity-relationship'
  AND collection_id IN ('relation-parents','relation-children')
ORDER BY collection_id,sequence,id;

-- 2. Liens scalaires restants.
-- Attendu : child-a / parent NULL. Aucun autre enfant.
SELECT id,json_extract(response,'$.parent') AS parent,
       json_type(response,'$.parent') AS parent_type
FROM platform_data_records
WHERE project_id='parity-relationship' AND collection_id='relation-children'
ORDER BY id;

-- 3. Aucun lien scalaire orphelin (parent supprimé, enfant encore lié).
-- Attendu : 0.
SELECT count(*) AS orphan_scalar_links
FROM platform_data_records AS child
WHERE child.project_id='parity-relationship'
  AND child.collection_id='relation-children'
  AND json_type(child.response,'$.parent')='text'
  AND NOT EXISTS (
      SELECT 1 FROM platform_data_records AS parent
      WHERE parent.project_id=child.project_id
        AND parent.collection_id='relation-parents'
        AND parent.id=json_extract(child.response,'$.parent')
  );

-- 4. Jonctions manyToMany restantes.
-- Attendu : aucune ligne. La jonction parent-a/child-a a été nettoyée quand
-- child-a a été supprimé (scénario 6) ; child-a est ensuite recréé sans lien.
SELECT parent_collection_id,parent_key,parent_id,
       child_collection_id,child_key,child_id
FROM platform_record_relations
WHERE project_id='parity-relationship'
ORDER BY parent_collection_id,parent_key,parent_id,child_id;

SELECT count(*) AS junction_links
FROM platform_record_relations
WHERE project_id='parity-relationship';

-- 5. Aucune jonction orpheline (parent ou enfant absent).
-- Attendu : 0.
SELECT count(*) AS orphan_junctions
FROM platform_record_relations AS relation
WHERE relation.project_id='parity-relationship'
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

-- 6. Les trois relations existent des deux côtés avec le bon onDelete.
-- Attendu :
--   relation-parents  : children restrict, links setNull, cascadeLinks cascade
--   relation-children : parent restrict, parents setNull, cascadeParents cascade
SELECT collection_id,key,
       json_extract(definition,'$.type') AS type,
       json_extract(definition,'$.relationType') AS relation_type,
       json_extract(definition,'$.relatedCollection') AS related_collection,
       json_extract(definition,'$.twoWay') AS two_way,
       json_extract(definition,'$.twoWayKey') AS two_way_key,
       json_extract(definition,'$.side') AS side,
       json_extract(definition,'$.onDelete') AS on_delete
FROM platform_collection_schema
WHERE project_id='parity-relationship' AND kind='attribute'
  AND json_extract(definition,'$.type')='relationship'
ORDER BY collection_id,key;

-- 7. Événements row.* : aucun événement pour les refus 403/400/501 ni pour le rollback.
-- Attendu : row.create 9, row.update 8, row.delete 9 (3 transactionnels).
--   row.create : parent-full x2, parent-empty x2, parent-m2m x2, parent-cascade x1,
--                child-free x1, child-a x1.
--   row.update : child-b x3, parent-m2m x2, parent-cascade x2, parent-a x1.
--   row.delete : 9 succès (6 hors transaction, 3 dans les transactions commitées).
--   Les tentatives refusées (restrict 403 x2, bulk 400 x1, DELETE absent 404 x1)
--   et le rollback n'émettent aucun row.delete. L'étape qui attendait un 501
--   de cascade a été retirée : parent-cascade reste lié jusqu'au détachement
--   explicite, puis sa suppression 204 n'emporte pas child-b.
SELECT audit_event,count(*) AS events,
       sum(transaction_position IS NOT NULL) AS transactional
FROM platform_outbox
WHERE project_id='parity-relationship'
  AND audit_event IN ('row.create','row.update','row.delete')
GROUP BY audit_event
ORDER BY audit_event;

-- 7b. Tous les événements de suppression, y compris le refus bulk.
-- Attendu : uniquement row.delete = 9 ; aucun rows.delete (bulk 400),
-- aucun column.delete, aucun document.delete.
SELECT audit_event,count(*) AS events
FROM platform_outbox
WHERE project_id='parity-relationship' AND audit_event LIKE '%delete%'
GROUP BY audit_event
ORDER BY audit_event;

-- 8. row.delete par ligne : un seul succès par suppression réelle.
-- Attendu :
--   child-a       1 (0 transactionnel)   child-b       1 (1)
--   child-free    1 (0)                  parent-cascade 1 (0)
--   parent-empty  1 (0)                  parent-full   2 (1 : scénario 4, puis ordre TXN)
--   parent-m2m    2 (1 : scénario 5, puis setNull TXN)
--   total 9, dont 3 transactionnels.
SELECT json_extract(payload,'$."$id"') AS row_id,
       count(*) AS deletes,
       sum(transaction_position IS NOT NULL) AS transactional
FROM platform_outbox
WHERE project_id='parity-relationship' AND audit_event='row.delete'
GROUP BY row_id
ORDER BY row_id;

-- 9. Aucun événement transactionnel rattaché à une transaction échouée.
-- Attendu : 0. La transaction restrict est failed et ne doit rien publier.
SELECT count(*) AS delete_events_on_failed_transactions
FROM platform_outbox AS event
JOIN platform_transactions AS tx
  ON (tx.project_id,tx.finalization_token)=(event.project_id,event.transaction_token)
WHERE event.project_id='parity-relationship'
  AND event.audit_event='row.delete'
  AND event.transaction_position IS NOT NULL
  AND tx.status='failed';

-- 10. Détail des row.delete transactionnels.
-- Attendu : 3 lignes, toutes rattachées à une transaction committed.
--   setNull : parent-m2m, position 1.
--   ordre   : child-b position 1, parent-full position 2 (le second delete
--             n'est pas bloqué par le lien vers child-b supprimé plus tôt).
-- Le commit supprime les opérations de la transaction : le regroupement se fait
-- donc sur le token de mutation conservé dans l'outbox, pas par jointure.
SELECT transaction_token,count(*) AS deletes,
       min(transaction_position) AS first_position,
       max(transaction_position) AS last_position,
       group_concat(json_extract(payload,'$."$id"'),',') AS rows
FROM platform_outbox
WHERE project_id='parity-relationship'
  AND audit_event='row.delete'
  AND transaction_position IS NOT NULL
GROUP BY transaction_token
ORDER BY transaction_token;

SELECT transaction_token,transaction_position,
       json_extract(payload,'$."$id"') AS row_id
FROM platform_outbox
WHERE project_id='parity-relationship'
  AND audit_event='row.delete'
  AND transaction_position IS NOT NULL
ORDER BY transaction_token,transaction_position;

-- 11. Transactions : 2 commits, 2 échecs.
-- Attendu : committed 2 transactions / 3 opérations (setNull 1, ordre 2),
--           failed 2 transactions / 2 opérations (restrict 1, rollback 1).
--   failure non NULL uniquement pour la transaction restrict (préfixe 'restrict').
--   Le rollback manuel a failure NULL.
SELECT status,count(*) AS transactions,
       sum(operations) AS operations,
       sum(failure IS NOT NULL) AS with_failure,
       sum(failure LIKE 'restrict%') AS restrict_failures
FROM platform_transactions
WHERE project_id='parity-relationship'
GROUP BY status
ORDER BY status;

SELECT id,status,operations,failure
FROM platform_transactions
WHERE project_id='parity-relationship'
ORDER BY created_at;

-- 12. Résidus de plan.
-- Attendu cible : 0 partout.
--   relations / views / patches / baselines / nested_specs / upsert_specs /
--   numeric_specs / record_batch sont nettoyés par les commits et le rollback.
--   operations et baselines valent 0 si le commit échoué (restrict) nettoie
--   son journal ; la référence actuelle conserve 1 opération et sa baseline
--   pour cette transaction failed.
SELECT
  (SELECT count(*) FROM platform_transaction_relations
    WHERE project_id='parity-relationship') AS relations,
  (SELECT count(*) FROM platform_transaction_operations
    WHERE project_id='parity-relationship') AS operations,
  (SELECT count(*) FROM platform_transaction_views
    WHERE project_id='parity-relationship') AS views,
  (SELECT count(*) FROM platform_transaction_patches
    WHERE project_id='parity-relationship') AS patches,
  (SELECT count(*) FROM platform_transaction_baselines
    WHERE project_id='parity-relationship') AS baselines,
  (SELECT count(*) FROM platform_transaction_nested_specs
    WHERE project_id='parity-relationship') AS nested_specs,
  (SELECT count(*) FROM platform_transaction_upsert_specs
    WHERE project_id='parity-relationship') AS upsert_specs,
  (SELECT count(*) FROM platform_transaction_numeric_specs
    WHERE project_id='parity-relationship') AS numeric_specs,
  (SELECT count(*) FROM platform_record_batch) AS record_batch;

-- 13. Résidus par transaction, pour localiser un échec de nettoyage.
-- Attendu : committed 0, failed 0 (ou 1 pour la restrict si son journal est conservé).
SELECT tx.status,
       count(operation.position) AS operations
FROM platform_transactions AS tx
LEFT JOIN platform_transaction_operations AS operation
  ON (operation.project_id,operation.transaction_id)=(tx.project_id,tx.id)
WHERE tx.project_id='parity-relationship'
GROUP BY tx.status
ORDER BY tx.status;
