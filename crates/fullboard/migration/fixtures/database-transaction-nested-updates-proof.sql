-- Recette D1 du lot « mise à jour et upsert d'un document imbriqué existant dans
-- une transaction différée ».
-- Profil neuf : parity-relationship, fixtures database-relationship-*.jsonl.
-- Base : relation-tables. Tables : relation-parents, relation-children.
-- Départ : parent-a 5210, child-a 5211, child-b 5212.
-- Les séquences sont allouées par collection, pas globalement.
--
-- Campagne (database-transaction-nested-updates.json) :
--   * colonne children/parent oneToMany twoWay ;
--   * parent-nu créé immédiatement avec un enfant généré (nu-a) et nu-b explicite ;
--     parent-nu-put créé immédiatement ;
--   * TX1 : PATCH différé de parent-nu, children = [nu-a label A2 + permissions
--     remplacées, nu-b label B2], puis commit ;
--   * TX2 : PUT différé (upsert) de parent-nu-put, children = [nu-a label A3,
--     nu-c créé], puis commit ;
--   * TX3 : PATCH de nu-b puis rollback ;
--   * TX4 : PATCH de parent-nu vers nu-extra, nu-extra supprimé avant le commit,
--     commit refusé en 404 ;
--   * TX5 : PATCH de parent-nu vers nu-a avec label 123, commit refusé en 400 ;
--   * TX6 : PATCH de profondeur 2 refusé en 501 puis opération groupée refusée en
--     400, rollback ;
--   * TX7 : PUT inchangé de parent-nu, commit.
--
-- État final attendu :
--   relation-parents  : parent-a 5210, parent-nu 5211, parent-nu-put 5212
--   relation-children : child-a 5211, child-b 5212, nu-a 5213 (NU A3),
--                       nu-b 5214 (NU B2), nu-c 5215 (NU C)
--   nu-extra 5216 créé puis supprimé ; bulk-nu absent.
--   Liens : nu-a -> parent-nu-put, nu-b -> parent-nu, nu-c -> parent-nu-put.
--   Aucune clé children stockée dans une ligne parent, aucune jonction.
--   parent-nu garde ses dates de création (TX1 n'écrit pas le parent) ;
--   parent-nu-put est réécrit par l'upsert TX2 (updatedAt postérieur).

-- 1. Lignes finales et clé virtuelle.
-- Attendu : 3 parents, 5 enfants ; children_type vaut NULL sur toutes les lignes
-- (children n'est jamais stocké, ni sur un parent ni sur un enfant).
-- nu-extra, bulk-nu et l'enfant de la transaction invalide sont absents.
SELECT collection_id,id,coalesce(source_sequence,rowid) AS sequence,
       json_extract(response,'$.name') AS name,
       json_extract(response,'$.label') AS label,
       json_extract(response,'$.parent') AS parent,
       json_type(response,'$.parent') AS parent_type,
       json_type(response,'$.children') AS children_type
FROM platform_data_records
WHERE project_id='parity-relationship'
  AND collection_id IN ('relation-parents','relation-children')
ORDER BY collection_id,sequence,id;

-- 2. Liens scalaires, orphelins et jonctions.
-- Attendu : children = 5 lignes, 3 liens scalaires (nu-a/nu-c -> parent-nu-put,
-- nu-b -> parent-nu), 0 orphelin, 0 jonction manyToMany.
-- child-a et child-b (fixtures) n'ont aucune clé parent stockée.
SELECT (SELECT count(*) FROM platform_data_records
         WHERE project_id='parity-relationship' AND collection_id='relation-children') AS children,
       (SELECT count(*) FROM platform_data_records
         WHERE project_id='parity-relationship' AND collection_id='relation-children'
           AND json_type(response,'$.parent')='text') AS scalar_links,
       (SELECT count(*) FROM platform_data_records
         WHERE project_id='parity-relationship' AND collection_id='relation-children'
           AND json_extract(response,'$.parent')='parent-nu-put') AS put_links,
       (SELECT count(*) FROM platform_data_records
         WHERE project_id='parity-relationship' AND collection_id='relation-children'
           AND json_extract(response,'$.parent')='parent-nu') AS nu_links,
       (SELECT count(*) FROM platform_data_records AS child
         WHERE child.project_id='parity-relationship'
           AND child.collection_id='relation-children'
           AND json_type(child.response,'$.parent')='text'
           AND NOT EXISTS (
               SELECT 1 FROM platform_data_records AS parent
               WHERE parent.project_id=child.project_id
                 AND parent.collection_id='relation-parents'
                 AND parent.id=json_extract(child.response,'$.parent'))) AS orphan_scalar_links,
       (SELECT count(*) FROM platform_record_relations
         WHERE project_id='parity-relationship') AS junction_links;

-- 3. Séquences par collection.
-- Attendu : relation-parents 5210..5212 (3 lignes), relation-children 5211..5215
-- (5 lignes, nu-extra 5216 supprimé laisse un trou).
-- Compteurs : relation-parents 5212, relation-children 5216 (le 5216 consommé par
-- nu-extra n'est pas rendu par la suppression).
SELECT collection_id,count(*) AS rows,
       min(coalesce(source_sequence,rowid)) AS first_sequence,
       max(coalesce(source_sequence,rowid)) AS last_sequence
FROM platform_data_records
WHERE project_id='parity-relationship'
  AND collection_id IN ('relation-parents','relation-children')
GROUP BY collection_id
ORDER BY collection_id;

SELECT collection_id,last_sequence
FROM platform_record_sequences
WHERE project_id='parity-relationship'
  AND collection_id IN ('relation-parents','relation-children')
ORDER BY collection_id;

-- 4. État des deux parents après les commits.
-- Attendu :
--   parent-nu     : name Parent NU, séquence 5211, permissions [read("any")],
--                   $updatedAt = $createdAt (TX1 met à jour les enfants, pas le
--                   parent ; TX7 ne modifie rien).
--   parent-nu-put : name Parent NU Put, séquence 5212, permissions [read("any")],
--                   $updatedAt > $createdAt (l'upsert TX2 réécrit la ligne).
-- Si le port considère l'upsert inchangé TX7 comme une écriture du parent (comme
-- la référence peut le faire pour children), l'égalité des dates de parent-nu
-- devient fausse : le contrôle utile reste l'absence d'événement enfant (§11).
SELECT id,
       coalesce(source_sequence,rowid) AS sequence,
       json_extract(response,'$.name') AS name,
       json_extract(response,'$."$permissions"') AS permissions,
       json_extract(response,'$."$createdAt"') AS created_at,
       json_extract(response,'$."$updatedAt"') AS updated_at,
       json_extract(response,'$."$updatedAt"') = json_extract(response,'$."$createdAt"') AS dates_equal
FROM platform_data_records
WHERE project_id='parity-relationship' AND collection_id='relation-parents'
ORDER BY sequence;

-- 5. État des trois enfants imbriqués.
-- Attendu :
--   nu-a 5213 : label NU A3 (fusion A -> A2 -> A3), parent parent-nu-put,
--               permissions [read("any"), update("any")] (remplacées par TX1 puis
--               conservées par TX2), $createdAt et $sequence inchangés depuis la
--               création, $updatedAt > $createdAt.
--   nu-b 5214 : label NU B2, parent parent-nu, permissions [read("any")],
--               $updatedAt > $createdAt (TX1) et inchangé par TX3 (rollback)
--               puis TX7.
--   nu-c 5215 : label NU C, parent parent-nu-put, permissions héritées du parent
--               [read("any")] (aucune $permissions fournie), $createdAt =
--               $updatedAt (créé au commit TX2).
SELECT id,
       coalesce(source_sequence,rowid) AS sequence,
       json_extract(response,'$.label') AS label,
       json_extract(response,'$.parent') AS parent,
       json_extract(response,'$."$permissions"') AS permissions,
       json_extract(response,'$."$createdAt"') AS created_at,
       json_extract(response,'$."$updatedAt"') AS updated_at,
       json_extract(response,'$."$updatedAt"') > json_extract(response,'$."$createdAt"') AS updated_later
FROM platform_data_records
WHERE project_id='parity-relationship' AND collection_id='relation-children'
ORDER BY sequence;

-- 6. Les transactions échouées n'ont rien écrit.
-- Attendu : 0 ligne. Le rollback TX3 ne laisse pas "NU B ROLLBACK" ; le commit
-- 404 de TX4 ne laisse ni "X" ni de lien vers nu-extra ; le commit 400 de TX5 ne
-- change pas nu-a ; l'opération groupée refusée ne crée pas bulk-nu.
SELECT id,json_extract(response,'$.label') AS label
FROM platform_data_records
WHERE project_id='parity-relationship'
  AND (id='bulk-nu'
    OR json_extract(response,'$.label') IN ('NU B ROLLBACK','X',123,'123')
    OR json_extract(response,'$.name')='Bulk NU');

-- 7. Transactions : 3 commits et 4 échecs.
-- Attendu : committed = 3 transactions / 3 opérations (TX1, TX2, TX7) ;
--           failed = 4 transactions / 3 opérations (TX3 rollback 1,
--           TX4 enfant supprimé 1, TX5 structure invalide 1, TX6 rollback 0).
-- failure non NULL pour TX4 ('missing:parent-nu' : le message porte l'identifiant du
-- parent) et TX5 ('invalid:...') ; NULL pour les deux rollbacks manuels TX3 et TX6.
SELECT status,count(*) AS transactions,
       sum(operations) AS operations,
       sum(failure IS NOT NULL) AS with_failure
FROM platform_transactions
WHERE project_id='parity-relationship'
GROUP BY status
ORDER BY status;

SELECT id,status,operations,failure
FROM platform_transactions
WHERE project_id='parity-relationship'
ORDER BY created_at;

-- 8. Résidus de plan.
-- Attendu cible : 0 partout. Les commits TX1/TX2/TX7 nettoient leurs opérations,
-- leurs specs imbriquées (mises à jour de nu-a/nu-b et création de nu-c) et
-- leurs vues ; les rollbacks TX3/TX6 aussi.
-- La référence peut conserver le journal d'un commit échoué (TX4/TX5) : dans ce
-- cas les compteurs valent 1 opération, et les specs correspondantes restent
-- attachées à ces positions. kind vaut 'update' pour nu-a/nu-b et 'create' pour
-- nu-c (colonne kind de platform_transaction_nested_specs).
SELECT
  (SELECT count(*) FROM platform_transaction_operations
    WHERE project_id='parity-relationship') AS operations,
  (SELECT count(*) FROM platform_transaction_operations o
     JOIN platform_transactions t ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
    WHERE t.project_id='parity-relationship' AND t.status='committed') AS committed_operations,
  (SELECT count(*) FROM platform_transaction_nested_specs
    WHERE project_id='parity-relationship') AS nested_specs,
  (SELECT count(*) FROM platform_transaction_nested_specs
    WHERE project_id='parity-relationship' AND kind='update') AS nested_update_specs,
  (SELECT count(*) FROM platform_transaction_nested_specs
    WHERE project_id='parity-relationship' AND kind='create') AS nested_create_specs,
  (SELECT count(*) FROM platform_transaction_upsert_specs
    WHERE project_id='parity-relationship') AS upsert_specs,
  (SELECT count(*) FROM platform_transaction_patches
    WHERE project_id='parity-relationship') AS patches,
  (SELECT count(*) FROM platform_transaction_views
    WHERE project_id='parity-relationship') AS views,
  (SELECT count(*) FROM platform_transaction_relations
    WHERE project_id='parity-relationship') AS transaction_relations,
  (SELECT count(*) FROM platform_transaction_baselines
    WHERE project_id='parity-relationship') AS baselines;

-- 9. Journal conservé par statut, pour localiser un défaut de nettoyage.
-- Attendu : committed 0/0/0/0 ; failed 0/0/0/0 si le port nettoie aussi les
-- échecs, sinon 3 opérations et leurs specs/vues pour TX4 et TX5.
SELECT t.status,
       count(DISTINCT o.position) AS operations,
       count(DISTINCT n.position || ':' || n.ordinal) AS nested_specs,
       count(DISTINCT p.position) AS patches,
       count(DISTINCT v.position) AS views
FROM platform_transactions t
LEFT JOIN platform_transaction_operations o
  ON (o.project_id,o.transaction_id)=(t.project_id,t.id)
LEFT JOIN platform_transaction_nested_specs n
  ON (n.project_id,n.transaction_id)=(o.project_id,o.transaction_id)
LEFT JOIN platform_transaction_patches p
  ON (p.project_id,p.transaction_id)=(o.project_id,o.transaction_id)
LEFT JOIN platform_transaction_views v
  ON (v.project_id,v.transaction_id)=(o.project_id,o.transaction_id)
WHERE t.project_id='parity-relationship'
GROUP BY t.status
ORDER BY t.status;

-- 10. Outbox par type d'événement.
-- Attendu : column.create 1 ; row.create 3 (parent-nu, parent-nu-put, nu-extra) ;
--           row.update 3, tous transactionnels (TX1 parent-nu, TX2 parent-nu-put,
--           TX7 parent-nu) — 2 si l'upsert inchangé ne publie rien ;
--           row.delete 1 (nu-extra).
-- Aucun événement de la transaction échouée : transactional = 3 pour row.update.
SELECT audit_event,count(*) AS events,
       count(transaction_token) AS transactional,
       count(DISTINCT transaction_token) AS emitting_transactions
FROM platform_outbox
WHERE project_id='parity-relationship'
GROUP BY audit_event
ORDER BY audit_event;

-- 11. Aucun événement pour un enfant mis à jour ou créé par imbrication.
-- Attendu : 0. Les libellés NU A/NU A2/NU A3/NU C n'apparaissent dans aucune
-- charge d'événement : seuls les trois parents et nu-extra (création directe)
-- publient.
SELECT count(*) AS nested_child_events
FROM platform_outbox
WHERE project_id='parity-relationship'
  AND json_extract(payload,'$.label') IN ('NU A','NU A2','NU A3','NU C');

-- 12. Détail des row.update : un seul par commit réussi, sur un parent.
-- Attendu : 2 ou 3 lignes (TX1 parent-nu, TX2 parent-nu-put, TX7 parent-nu),
-- toutes sur relation-parents, aucune clé children dans la charge.
-- L'événement du PATCH imbriqué TX1 (parent-nu, séquence 5211) porte des dates
-- égales : le parent n'est pas réécrit par la mise à jour de ses enfants.
SELECT json_extract(payload,'$."$id"') AS id,
       json_extract(payload,'$."$sequence"') AS sequence,
       json_extract(payload,'$."$createdAt"') = json_extract(payload,'$."$updatedAt"') AS dates_equal,
       json_type(payload,'$.children') AS children_type,
       transaction_position
FROM platform_outbox
WHERE project_id='parity-relationship' AND audit_event='row.update'
ORDER BY id,transaction_position;

-- 13. Les seuls événements d'enfants sont ceux de nu-extra (création directe
-- puis suppression immédiate).
-- Attendu : 1 row.create (label NU EXTRA) et 1 row.delete (label NU EXTRA),
-- tous deux hors transaction.
SELECT audit_event,json_extract(payload,'$.label') AS label,
       count(*) AS events,count(transaction_token) AS transactional
FROM platform_outbox
WHERE project_id='parity-relationship' AND audit_resource LIKE '%/table/relation-children%'
GROUP BY audit_event,label
ORDER BY audit_event;
