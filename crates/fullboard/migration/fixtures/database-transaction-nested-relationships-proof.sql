-- Recette D1 du lot « documents imbriqués dans les transactions différées ».
-- Profil neuf : parity-relationship, fixtures database-relationship-*.jsonl.
-- Départ : parent-a 5210, child-a 5211, child-b 5212.
-- Les séquences sont allouées par collection, pas globalement.

-- 1. Lignes parent et enfants après la campagne.
-- Attendu (profil neuf ; les enfants sont insérés avant le parent, mais les
-- séquences restent allouées par collection) :
--   relation-parents  : parent-a 5210, parent-tx-nested 5211, parent-tx-ops 5212
--   relation-children : child-a 5211 (parent absent/NULL), child-b 5212 (parent absent/NULL),
--                       <enfant généré de parent-tx-nested> 5213 (parent parent-tx-nested),
--                       nested-tx-b 5214 (parent parent-tx-nested),
--                       ops-child 5215 (parent parent-tx-ops)
--   children_type vaut NULL sur toutes les lignes parent.
--   parent-nested-bad, nested-bad, parent-tx-rollback et rollback-child sont absents.
SELECT collection_id,id,coalesce(source_sequence,rowid) AS sequence,
       json_extract(response,'$.name') AS name,
       json_extract(response,'$.label') AS label,
       json_extract(response,'$.parent') AS parent,
       json_type(response,'$.children') AS children_type
FROM platform_data_records
WHERE project_id='parity-relationship'
  AND collection_id IN ('relation-parents','relation-children')
ORDER BY collection_id,sequence,id;

-- 2. Liens scalaires et absence de la clé virtuelle dans les lignes stockées.
-- Attendu : relation-children = 5 lignes, 3 liens scalaires (2 vers parent-tx-nested,
-- 1 vers parent-tx-ops), aucune clé children stockée.
--           relation-parents = 3 lignes, aucun lien scalaire, aucune clé children.
SELECT collection_id,count(*) AS rows,
       sum(json_type(response,'$.parent')='text') AS scalar_links,
       sum(json_extract(response,'$.parent')='parent-tx-nested') AS nested_links,
       sum(json_extract(response,'$.parent')='parent-tx-ops') AS ops_links,
       sum(json_type(response,'$.children') IS NOT NULL) AS stored_children_keys
FROM platform_data_records
WHERE project_id='parity-relationship'
  AND collection_id IN ('relation-parents','relation-children')
GROUP BY collection_id
ORDER BY collection_id;

-- 3. Séquences consécutives par collection.
-- Attendu : relation-parents 3 lignes, 5210..5212, amplitude 3.
--           relation-children 5 lignes, 5211..5215, amplitude 5.
SELECT collection_id,count(*) AS rows,
       min(coalesce(source_sequence,rowid)) AS first_sequence,
       max(coalesce(source_sequence,rowid)) AS last_sequence,
       max(coalesce(source_sequence,rowid)) - min(coalesce(source_sequence,rowid)) + 1 AS span
FROM platform_data_records
WHERE project_id='parity-relationship'
  AND collection_id IN ('relation-parents','relation-children')
GROUP BY collection_id
ORDER BY collection_id;

-- 3b. Compteur de séquence de chaque collection.
-- Attendu : relation-parents 5212, relation-children 5215.
SELECT collection_id,last_sequence
FROM platform_record_sequences
WHERE project_id='parity-relationship'
ORDER BY collection_id;

-- 4. Le parent et ses enfants d'une même transaction partagent $createdAt et $updatedAt.
-- Attendu : parent-tx-nested = 2 enfants, 1 ou 2 dates de création selon la frontière de
--           milliseconde du lot ({TIMESTAMP} est évalué par statement) ; parent-tx-ops = 1 enfant.
SELECT p.id AS parent_id,count(c.id) AS children,
       count(DISTINCT json_extract(c.response,'$."$createdAt"')) AS child_creation_dates,
       count(DISTINCT json_extract(c.response,'$."$updatedAt"')) AS child_update_dates,
       sum(json_extract(c.response,'$."$createdAt"') = json_extract(p.response,'$."$createdAt"')) AS same_created_at,
       sum(json_extract(c.response,'$."$updatedAt"') = json_extract(p.response,'$."$updatedAt"')) AS same_updated_at
FROM platform_data_records p
JOIN platform_data_records c
  ON c.project_id=p.project_id AND c.database_id=p.database_id
 AND c.collection_id='relation-children'
 AND json_extract(c.response,'$.parent')=p.id
WHERE p.project_id='parity-relationship' AND p.collection_id='relation-parents'
  AND p.id IN ('parent-tx-nested','parent-tx-ops')
GROUP BY p.id
ORDER BY p.id;

-- 5. Aucune ligne écrite par la transaction invalide ni par le rollback.
-- Attendu : zéro ligne retournée.
SELECT id,count(*) AS rows
FROM platform_data_records
WHERE project_id='parity-relationship'
  AND id IN ('parent-nested-bad','nested-bad','parent-tx-rollback','rollback-child')
GROUP BY id;

-- 6. Les deux attributs de relation existent des deux côtés.
-- Attendu : 4 attributs (name, children côté parent ; label, parent côté enfant).
SELECT collection_id,key,json_extract(definition,'$.type') AS type,
       json_extract(definition,'$.relationType') AS relation_type,
       json_extract(definition,'$.side') AS side
FROM platform_collection_schema
WHERE project_id='parity-relationship' AND kind='attribute'
ORDER BY collection_id,key;

-- 7. Transactions : deux commits (création imbriquée directe, route des opérations)
-- et deux échecs (structure invalide, rollback).
-- Attendu : committed = 2 transactions / 2 opérations ; failed = 2 / 2.
SELECT status,count(*) AS transactions,sum(operations) AS operations
FROM platform_transactions
WHERE project_id='parity-relationship' AND operation_batch_token IS NULL
GROUP BY status
ORDER BY status;

-- 8. Résidus des transactions validées : le commit doit tout nettoyer.
-- Attendu : 0 opération, 0 nested_specs, 0 relation de transaction, 0 vue.
SELECT
  (SELECT count(*) FROM platform_transaction_operations o
     JOIN platform_transactions t ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
    WHERE t.project_id='parity-relationship' AND t.status='committed' AND t.operation_batch_token IS NULL) AS operations,
  (SELECT count(*) FROM platform_transaction_nested_specs n
     JOIN platform_transactions t ON (t.project_id,t.id)=(n.project_id,n.transaction_id)
    WHERE t.project_id='parity-relationship' AND t.status='committed' AND t.operation_batch_token IS NULL) AS nested_specs,
  (SELECT count(*) FROM platform_transaction_relations r
     JOIN platform_transactions t ON (t.project_id,t.id)=(r.project_id,r.transaction_id)
    WHERE t.project_id='parity-relationship' AND t.status='committed' AND t.operation_batch_token IS NULL) AS transaction_relations,
  (SELECT count(*) FROM platform_transaction_views v
     JOIN platform_transactions t ON (t.project_id,t.id)=(v.project_id,v.transaction_id)
    WHERE t.project_id='parity-relationship' AND t.status='committed' AND t.operation_batch_token IS NULL) AS views;

-- 9. Journal conservé par statut. La référence garde le journal de la transaction
-- invalide (une opération, une vue et une relation ; aucun nested_spec, car le
-- planificateur abandonne les enfants invalides avant de les journaliser).
-- Le rollback efface le sien. Si le port nettoie aussi les transactions échouées,
-- la ligne failed devient 0/0/0/0.
SELECT t.status,
       count(DISTINCT o.position) AS operations,
       count(DISTINCT n.position || ':' || n.ordinal) AS nested_specs,
       count(DISTINCT r.position || ':' || r.ordinal) AS transaction_relations,
       count(DISTINCT v.position) AS views
FROM platform_transactions t
LEFT JOIN platform_transaction_operations o
  ON (o.project_id,o.transaction_id)=(t.project_id,t.id)
LEFT JOIN platform_transaction_nested_specs n
  ON (n.project_id,n.transaction_id,n.position)=(o.project_id,o.transaction_id,o.position)
LEFT JOIN platform_transaction_relations r
  ON (r.project_id,r.transaction_id,r.position)=(o.project_id,o.transaction_id,o.position)
LEFT JOIN platform_transaction_views v
  ON (v.project_id,v.transaction_id,v.position)=(o.project_id,o.transaction_id,o.position)
WHERE t.project_id='parity-relationship' AND t.operation_batch_token IS NULL
GROUP BY t.status
ORDER BY t.status;

-- 10. Compteurs résiduels globaux.
-- Attendu sur la référence : operations=1, views=1, relations=1 (uniquement la
-- transaction invalide), nested_specs=0 (aucun plan pour un enfant invalide),
-- junction_links=0, private_transactions=0.
-- Si le port nettoie les échecs : operations, views et relations valent 0 aussi.
SELECT
  (SELECT count(*) FROM platform_transaction_operations o
     JOIN platform_transactions t ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
    WHERE t.project_id='parity-relationship' AND t.operation_batch_token IS NULL) AS operations,
  (SELECT count(*) FROM platform_transaction_views v
     JOIN platform_transactions t ON (t.project_id,t.id)=(v.project_id,v.transaction_id)
    WHERE t.project_id='parity-relationship' AND t.operation_batch_token IS NULL) AS views,
  (SELECT count(*) FROM platform_transaction_relations r
     JOIN platform_transactions t ON (t.project_id,t.id)=(r.project_id,r.transaction_id)
    WHERE t.project_id='parity-relationship' AND t.operation_batch_token IS NULL) AS relations,
  (SELECT count(*) FROM platform_transaction_nested_specs n
     JOIN platform_transactions t ON (t.project_id,t.id)=(n.project_id,n.transaction_id)
    WHERE t.project_id='parity-relationship' AND t.operation_batch_token IS NULL) AS nested_specs,
  (SELECT count(*) FROM platform_record_relations
    WHERE project_id='parity-relationship') AS junction_links,
  (SELECT count(*) FROM platform_transactions
    WHERE project_id='parity-relationship' AND operation_batch_token IS NOT NULL) AS private_transactions;

-- 11. Outbox : un seul row.create par parent, sans expansion des enfants.
-- Attendu : column.create = 1 ; row.create = 2, aucun payload avec children,
-- les deux événements row.create sont transactionnels.
SELECT audit_event,count(*) AS events,
       sum(json_type(payload,'$.children') IS NOT NULL) AS payloads_with_children,
       count(transaction_token) AS transactional
FROM platform_outbox
WHERE project_id='parity-relationship'
GROUP BY audit_event
ORDER BY audit_event;

-- 12. Les deux row.create portent exactement les parents créés.
-- Attendu : parent-tx-nested et parent-tx-ops, deux identifiants distincts.
SELECT json_extract(payload,'$."$id"') AS id,event,transaction_position
FROM platform_outbox
WHERE project_id='parity-relationship' AND audit_event='row.create'
ORDER BY id;
