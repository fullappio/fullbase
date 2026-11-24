-- Recette D1 du lot « cascade réelle lors d'une suppression relationnelle » (Lot 2).
-- Profil neuf : parity-cascade, fixtures cascade-*.jsonl.
-- À exécuter après le scénario HTTP, sur un état D1 migré qui contient
-- platform_record_delete_plan. Les résultats ci-dessous sont les attentes du lot.
-- Base : cascade-tables. Tables : cascade-roots, cascade-middles, cascade-leaves,
-- cascade-nodes.
--
-- Le lot remplace le 501 des paires en cascade par une fermeture réelle :
--   roots.children  oneToMany  cascade  -> middles.root
--   roots.links     manyToMany cascade  -> leaves.parents
--   middles.children oneToMany cascade  -> leaves.middle
--   middles.blocks   oneToMany restrict -> leaves.blockedBy
--   nodes.children   oneToMany cascade  -> nodes.parent (auto-relation)
-- Les paires supprimées en cascade ne publient aucun événement : seul l'appel
-- DELETE explicite (immédiat ou opération de transaction) écrit un row.delete.
-- Le plan persisté de suppression ne survit ni à un commit, ni à un rollback,
-- ni à un échec.
--
-- Campagne (database-relationship-cascades.json) :
--   r1 -> m1 -> l1, plus l2 lié par links : 3 descendants supprimés en cascade.
--   r2 -> m2 -> l3 et l4 bloqué par m2.blocks restrict : refus 403, tout survit.
--   r3 (delete user:cascade-owner) -> m3 (read any) : DELETE session 401, tout survit.
--   r4 -> m4 -> l5 : DELETE différé puis commit, cascade appliquée.
--   r5 -> m5 : DELETE différé puis rollback, aucune écriture.
--   r6 -> m6 : r6 supprimable par l'utilisateur, m6 non ; commit 401.
--   r7 -> m7 : m7 supprimé immédiatement avant le commit ; r7 supprimé au commit.
--   r8 -> m8 : r8 supprimé immédiatement avant le commit ; commit 409 conflit.
--   s1 <- s2 (auto-relation) : s1 supprimé, s2 en cascade.
--
-- Précisions de comptage :
--   * la spécification compte 5 row.delete (r1, r4, r7, r8, m7) sur les tables
--     en cascade ; l'auto-relation ajoute la suppression primaire de s1, soit
--     6 row.delete au total (section 9 + 9b) ;
--   * les deux PATCH de préparation (r1 links l2, m2 blocks l4) émettent deux
--     row.update immédiats. La cascade elle-même n'émet aucun row.update : la
--     section 11 isole donc 0 update de fermeture de paires, et la section 11b
--     inventorie les deux PATCH hors cascade.
--
-- État final attendu :
--   cascade-roots   : r2, r3, r5, r6
--   cascade-middles : m2, m3, m5, m6
--   cascade-leaves  : l3, l4
--   cascade-nodes   : aucune ligne
--   absents : r1, m1, l1, l2, r4, m4, l5, m7, r7, r8, m8, s1, s2

-- 1. Lignes restantes et clés scalaires.
-- Attendu : 10 lignes.
--   roots   : r2, r3, r5, r6 sans clé scalaire.
--   middles : m2.root=r2, m3.root=r3, m5.root=r5, m6.root=r6.
--   leaves  : l3.middle=m2, l3.blockedBy NULL ; l4.middle NULL, l4.blockedBy=m2.
--   nodes   : aucune.
-- Les clés virtuelles (children, blocks, links, parents) ne sont jamais
-- stockées dans le payload. parent est la clé scalaire des nœuds.
SELECT collection_id,id,coalesce(source_sequence,rowid) AS sequence,
       json_extract(response,'$.root') AS root,
       json_extract(response,'$.middle') AS middle,
       json_extract(response,'$.blockedBy') AS blocked_by,
       json_extract(response,'$.note') AS note,
       json_type(response,'$.children') AS children_type,
       json_type(response,'$.blocks') AS blocks_type,
       json_type(response,'$.links') AS links_type,
       json_type(response,'$.parents') AS parents_type,
       json_type(response,'$.parent') AS parent_type
FROM platform_data_records
WHERE project_id='parity-cascade'
  AND collection_id IN ('cascade-roots','cascade-middles','cascade-leaves','cascade-nodes')
ORDER BY collection_id,sequence,id;

-- 2. Liens scalaires des lignes survivantes.
-- Attendu :
--   cascade-middles : m2->r2, m3->r3, m5->r5, m6->r6 (4 liens).
--   cascade-leaves  : l3->m2 (middle), l4->m2 (blockedBy) ; les deux autres
--                     clés sont NULL (2 liens).
--   cascade-nodes   : aucun lien (parent NULL partout, mais aucune ligne).
SELECT collection_id,id,
       json_extract(response,'$.root') AS root,
       json_extract(response,'$.middle') AS middle,
       json_extract(response,'$.blockedBy') AS blocked_by,
       json_extract(response,'$.parent') AS parent
FROM platform_data_records
WHERE project_id='parity-cascade'
  AND collection_id IN ('cascade-middles','cascade-leaves','cascade-nodes')
ORDER BY collection_id,id;

-- 3. Aucun lien scalaire orphelin (parent supprimé, enfant encore lié).
-- Attendu : 0. La cascade supprime les enfants, elle ne les détache pas en
-- laissant une clé pointant vers une ligne absente.
SELECT count(*) AS orphan_scalar_links
FROM platform_data_records AS child
WHERE child.project_id='parity-cascade'
  AND (
      (child.collection_id='cascade-middles'
       AND json_type(child.response,'$.root')='text'
       AND NOT EXISTS (
           SELECT 1 FROM platform_data_records AS parent
           WHERE parent.project_id=child.project_id
             AND parent.collection_id='cascade-roots'
             AND parent.id=json_extract(child.response,'$.root')))
      OR (child.collection_id='cascade-leaves'
          AND json_type(child.response,'$.middle')='text'
          AND NOT EXISTS (
              SELECT 1 FROM platform_data_records AS parent
              WHERE parent.project_id=child.project_id
                AND parent.collection_id='cascade-middles'
                AND parent.id=json_extract(child.response,'$.middle')))
      OR (child.collection_id='cascade-leaves'
          AND json_type(child.response,'$.blockedBy')='text'
          AND NOT EXISTS (
              SELECT 1 FROM platform_data_records AS parent
              WHERE parent.project_id=child.project_id
                AND parent.collection_id='cascade-middles'
                AND parent.id=json_extract(child.response,'$.blockedBy')))
      OR (child.collection_id='cascade-nodes'
          AND json_type(child.response,'$.parent')='text'
          AND NOT EXISTS (
              SELECT 1 FROM platform_data_records AS parent
              WHERE parent.project_id=child.project_id
                AND parent.collection_id='cascade-nodes'
                AND parent.id=json_extract(child.response,'$.parent')))
  );

-- 4. Jonctions manyToMany restantes.
-- Attendu : aucune ligne. Le lien r1/l2 a été supprimé quand r1 et l2 ont été
-- supprimés en cascade ; aucun autre lien links/parents n'a été créé.
SELECT parent_collection_id,parent_key,parent_id,
       child_collection_id,child_key,child_id
FROM platform_record_relations
WHERE project_id='parity-cascade'
ORDER BY parent_collection_id,parent_key,parent_id,child_id;

SELECT count(*) AS junction_links
FROM platform_record_relations
WHERE project_id='parity-cascade';

-- 5. Aucune jonction orpheline (parent ou enfant absent).
-- Attendu : 0.
SELECT count(*) AS orphan_junctions
FROM platform_record_relations AS relation
WHERE relation.project_id='parity-cascade'
  AND (
      NOT EXISTS (
          SELECT 1 FROM platform_data_records AS parent
          WHERE parent.project_id=relation.project_id
            AND parent.collection_id=relation.parent_collection_id
            AND parent.id=relation.parent_id)
      OR NOT EXISTS (
          SELECT 1 FROM platform_data_records AS child
          WHERE child.project_id=relation.project_id
            AND child.collection_id=relation.child_collection_id
            AND child.id=relation.child_id)
  );

-- 6. Plan persisté de suppression relationnelle.
-- Attendu : 0 ligne. Le plan du DELETE différé r4 est consommé par le commit,
-- ceux de r5/r6/r8 sont effacés par le rollback ou l'échec du commit, et les
-- cascades immédiates ne laissent aucun résidu.
SELECT count(*) AS delete_plan_rows
FROM platform_record_delete_plan
WHERE project_id='parity-cascade';

SELECT * FROM platform_record_delete_plan
WHERE project_id='parity-cascade'
LIMIT 5;

-- 7. Les cinq relations existent des deux côtés avec le bon onDelete.
-- Attendu : 10 attributs.
--   cascade-leaves   : blockedBy restrict, middle cascade, parents cascade
--   cascade-middles  : blocks restrict, children cascade, root cascade
--   cascade-nodes    : children cascade, parent cascade
--   cascade-roots    : children cascade, links cascade
SELECT collection_id,key,
       json_extract(definition,'$.type') AS type,
       json_extract(definition,'$.relationType') AS relation_type,
       json_extract(definition,'$.relatedCollection') AS related_collection,
       json_extract(definition,'$.twoWay') AS two_way,
       json_extract(definition,'$.twoWayKey') AS two_way_key,
       json_extract(definition,'$.side') AS side,
       json_extract(definition,'$.onDelete') AS on_delete
FROM platform_collection_schema
WHERE project_id='parity-cascade' AND kind='attribute'
  AND json_extract(definition,'$.type')='relationship'
ORDER BY collection_id,key;

-- 8. Inventaire des événements d'écriture.
-- Attendu : row.create 23, row.update 2, row.delete 6.
--   row.create : les 23 créations de la campagne (r1..r8, m1..m8, l1..l5,
--                s1, s2).
--   row.update : les deux PATCH de préparation seulement (r1 links l2 et
--                m2 blocks l4), aucun update dû à la cascade.
--   row.delete : 6 primaires (voir section 9) ; aucune paire en cascade.
SELECT audit_event,count(*) AS events,
       sum(transaction_position IS NOT NULL) AS transactional
FROM platform_outbox
WHERE project_id='parity-cascade'
  AND audit_event IN ('row.create','row.update','row.delete')
GROUP BY audit_event
ORDER BY audit_event;

-- 9. row.delete des cinq lignes attendues par la spécification du lot.
-- Attendu : 5 au total, dont 2 transactionnels.
--   r1 1/0, r4 1/1 (commit TX), r7 1/1 (commit TX), r8 1/0, m7 1/0.
-- r8 et m7 sont les suppressions immédiates des scénarios 11 et 12.
SELECT json_extract(payload,'$."$id"') AS row_id,
       count(*) AS deletes,
       sum(transaction_position IS NOT NULL) AS transactional
FROM platform_outbox
WHERE project_id='parity-cascade'
  AND audit_event='row.delete'
  AND json_extract(payload,'$."$id"') IN ('r1','r4','r7','r8','m7')
GROUP BY row_id
ORDER BY row_id;

-- 9b. Auto-relation : s1 est une sixième suppression primaire, hors des cinq
-- lignes de cascade-roots comptées ci-dessus.
-- Attendu : s1 1/0.
SELECT json_extract(payload,'$."$id"') AS row_id,
       count(*) AS deletes,
       sum(transaction_position IS NOT NULL) AS transactional
FROM platform_outbox
WHERE project_id='parity-cascade'
  AND audit_event='row.delete'
  AND json_extract(payload,'$."$id"')='s1'
GROUP BY row_id;

-- 10. Aucune suppression d'une paire en cascade.
-- Attendu : 0. m1, l1, l2, m4, l5 et m8 sont supprimés par la fermeture de
-- paires et s2 par l'auto-relation ; aucun ne publie de row.delete.
SELECT count(*) AS cascade_pair_deletes
FROM platform_outbox
WHERE project_id='parity-cascade'
  AND audit_event='row.delete'
  AND json_extract(payload,'$."$id"') IN ('m1','l1','l2','m4','l5','m8','s2');

-- 11. Aucune mise à jour émise par la cascade.
-- Attendu : cascade_updates 0. Le plan de suppression n'effectue que des
-- DELETE ; il ne réécrit jamais un pair pour fermer un lien.
SELECT count(*) AS cascade_updates
FROM platform_outbox
WHERE project_id='parity-cascade'
  AND audit_event='row.update'
  AND (transaction_position IS NOT NULL
       OR json_extract(payload,'$."$id"') IN ('m1','l1','l2','m4','l5','m7','m8','s1','s2'));

-- 11b. Inventaire brut des row.update (hors cascade) pour situer les deux PATCH.
-- Attendu : r1 1/0 et m2 1/0, soit 2 updates non transactionnels.
SELECT json_extract(payload,'$."$id"') AS row_id,
       count(*) AS updates,
       sum(transaction_position IS NOT NULL) AS transactional
FROM platform_outbox
WHERE project_id='parity-cascade' AND audit_event='row.update'
GROUP BY row_id
ORDER BY row_id;

-- 12. Aucun événement de suppression rattaché à une transaction échouée.
-- Attendu : 0. Les transactions r5/r6/r8 sont failed et ne publient rien.
SELECT count(*) AS delete_events_on_failed_transactions
FROM platform_outbox AS event
JOIN platform_transactions AS tx
  ON (tx.project_id,tx.finalization_token)=(event.project_id,event.transaction_token)
WHERE event.project_id='parity-cascade'
  AND event.audit_event='row.delete'
  AND event.transaction_position IS NOT NULL
  AND tx.status='failed';

-- 12b. Les deux suppressions transactionnelles sont rattachées à un commit.
-- Attendu : 2 lignes sur des transactions committed (r4 et r7).
SELECT transaction_token,count(*) AS deletes,
       min(transaction_position) AS first_position,
       group_concat(json_extract(payload,'$."$id"'),',') AS rows
FROM platform_outbox
WHERE project_id='parity-cascade'
  AND audit_event='row.delete'
  AND transaction_position IS NOT NULL
GROUP BY transaction_token
ORDER BY transaction_token;

-- 13. Transactions : 2 commits, 3 échecs, 5 opérations.
-- Attendu :
--   committed : 2 transactions, 2 opérations, failure NULL.
--   failed    : 3 transactions, 3 opérations ; 1 sans failure (rollback r5),
--               1 unauthorized (r6), 1 conflict (r8).
SELECT status,count(*) AS transactions,
       sum(operations) AS operations,
       sum(failure IS NULL) AS without_failure,
       sum(failure='unauthorized') AS unauthorized_failures,
       sum(failure='conflict') AS conflict_failures
FROM platform_transactions
WHERE project_id='parity-cascade'
GROUP BY status
ORDER BY status;

SELECT id,status,operations,failure
FROM platform_transactions
WHERE project_id='parity-cascade'
ORDER BY created_at;

-- 14. Résidus de transaction et de plan.
-- Attendu :
--   relations / vues / patches / nested_specs / upsert_specs / numeric_specs = 0.
--   operations = 2 et baselines = 2 : les commits échoués r6 (unauthorized) et
--   r8 (conflict) conservent leur opération et son image de départ, comme la
--   référence ; le rollback r5 et les commits r4/r7 ont nettoyé les leurs.
--   delete_plan = 0 : aucun plan de cascade ne survit à un commit, à un
--   rollback ou à un échec.
--   record_batch = 0 : aucune cascade immédiate ne laisse de lot temporaire.
SELECT
  (SELECT count(*) FROM platform_transaction_relations
    WHERE project_id='parity-cascade') AS relations,
  (SELECT count(*) FROM platform_transaction_operations
    WHERE project_id='parity-cascade') AS operations,
  (SELECT count(*) FROM platform_transaction_views
    WHERE project_id='parity-cascade') AS views,
  (SELECT count(*) FROM platform_transaction_patches
    WHERE project_id='parity-cascade') AS patches,
  (SELECT count(*) FROM platform_transaction_baselines
    WHERE project_id='parity-cascade') AS baselines,
  (SELECT count(*) FROM platform_transaction_nested_specs
    WHERE project_id='parity-cascade') AS nested_specs,
  (SELECT count(*) FROM platform_transaction_upsert_specs
    WHERE project_id='parity-cascade') AS upsert_specs,
  (SELECT count(*) FROM platform_transaction_numeric_specs
    WHERE project_id='parity-cascade') AS numeric_specs,
  (SELECT count(*) FROM platform_record_delete_plan
    WHERE project_id='parity-cascade') AS delete_plan,
  (SELECT count(*) FROM platform_record_batch) AS record_batch;

-- 14b. Résidus par statut de transaction, pour localiser le journal conservé.
-- Attendu : committed 0 opération ; failed 2 opérations et 2 baselines.
SELECT tx.status,
       count(operation.position) AS operations,
       count(baseline.position) AS baselines
FROM platform_transactions AS tx
LEFT JOIN platform_transaction_operations AS operation
  ON (operation.project_id,operation.transaction_id)=(tx.project_id,tx.id)
LEFT JOIN platform_transaction_baselines AS baseline
  ON (baseline.project_id,baseline.transaction_id,baseline.position)=(
        operation.project_id,operation.transaction_id,operation.position)
WHERE tx.project_id='parity-cascade'
GROUP BY tx.status
ORDER BY tx.status;
