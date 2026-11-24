-- Recette D1 du lot « événements realtime des pairs modifiés par un détachement
-- setNull / une relation ».
-- Profil neuf : parity-relationship, fixtures database-relationship-*.jsonl.
-- Base : relation-tables. Tables : relation-parents, relation-children.
-- Départ : parent-a 5210, child-a 5211, child-b 5212 (séquences par collection).
--
-- Campagne (database-relationship-peer-events.json) :
--   * relation oneToMany twoWay links/owner, onDelete setNull ;
--     puis relation oneToMany twoWay children/parent, onDelete restrict.
--   * parent-1, parent-2, parent-3, parent-4, child-1 à child-5 créés ;
--     child-1..3 liés à parent-1 par links, child-4 lié à parent-3 dans une
--     transaction, child-5 lié à parent-4 par children (restrict).
--   * parent-1 supprimé immédiatement : 3 pairs détachés (child-1..3).
--   * parent-3 supprimé dans une transaction validée : 1 pair détaché (child-4).
--   * parent-4 supprimé dans une transaction refusée (restrict) : aucun pair.
--   * DELETE absent 404 et bulk delete 400 : aucun événement.
--
-- État final attendu :
--   relation-parents  : parent-a 5210, parent-2 5212, parent-4 5214
--   relation-children : child-a 5211, child-b 5212, child-1 5213, child-2 5214,
--                       child-3 5215, child-4 5216, child-5 5217
--   tous les owner NULL ; child-5.parent = 'parent-4' ; aucune jonction.
--   absents : parent-1, parent-3.

-- 1. Lignes restantes et clés scalaires.
-- Attendu : 10 lignes (3 parents, 7 enfants).
--   owner : NULL partout (json_type 'null' ou NULL si le champ est omis).
--   parent : 'parent-4' uniquement pour child-5.
--   Aucune clé virtuelle links/children stockée par ligne.
SELECT collection_id,id,coalesce(source_sequence,rowid) AS sequence,
       json_extract(response,'$.name') AS name,
       json_extract(response,'$.label') AS label,
       json_extract(response,'$.owner') AS owner,
       json_type(response,'$.owner') AS owner_type,
       json_extract(response,'$.parent') AS restrict_parent,
       json_type(response,'$.children') AS children_type,
       json_type(response,'$.links') AS links_type
FROM platform_data_records
WHERE project_id='parity-relationship'
  AND collection_id IN ('relation-parents','relation-children')
ORDER BY collection_id,sequence,id;

-- 2. Liens scalaires owner restants.
-- Attendu : 0. Les 4 enfants détachés (child-1..4) ont owner NULL.
SELECT count(*) AS owner_links
FROM platform_data_records
WHERE project_id='parity-relationship' AND collection_id='relation-children'
  AND json_type(response,'$.owner')='text';

-- 3. Aucun lien owner orphelin (parent supprimé, enfant encore lié).
-- Attendu : 0.
SELECT count(*) AS orphan_owner_links
FROM platform_data_records AS child
WHERE child.project_id='parity-relationship'
  AND child.collection_id='relation-children'
  AND json_type(child.response,'$.owner')='text'
  AND NOT EXISTS (
      SELECT 1 FROM platform_data_records AS parent
      WHERE parent.project_id=child.project_id
        AND parent.collection_id='relation-parents'
        AND parent.id=json_extract(child.response,'$.owner')
  );

-- 4. Jonctions manyToMany.
-- Attendu : 0. Le lot n'utilise que des relations oneToMany scalaires.
SELECT count(*) AS junction_links
FROM platform_record_relations
WHERE project_id='parity-relationship';

-- 5. Les deux relations existent des deux côtés avec le bon onDelete.
-- Attendu :
--   relation-parents  : children restrict, links setNull
--   relation-children : owner setNull, parent restrict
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

-- 6. Événements row.* : les refus 403/404/400 n'émettent rien.
-- Attendu :
--   row.create : 9 événements, dont 1 transactionnel (child-4), 0 realtime_only.
--   row.update : 6 événements, dont 1 transactionnel (parent-3) et 4 realtime-only (child-1..4),
--                4 realtime_only (les pairs détachés child-1..4).
--   row.delete : 2 événements, dont 1 transactionnel (parent-3), 0 realtime_only.
--   Aucun autre audit_event row.delete pour le refus restrict, le 404 ou le bulk.
SELECT audit_event,count(*) AS events,
       sum(transaction_position IS NOT NULL) AS transactional,
       sum(coalesce(realtime_only,0)) AS realtime_only
FROM platform_outbox
WHERE project_id='parity-relationship'
  AND audit_event IN ('row.create','row.update','row.delete')
GROUP BY audit_event
ORDER BY audit_event;

-- 7. Détail des événements realtime-only (pairs détachés).
-- Attendu : exactement 4 lignes, ids croissants.
--   child-1, child-2, child-3 : hors transaction ; child-4 : transactionnelle.
--   audit_event='row.update' ; audit_resource='' ;
--   event vide ou ignoré par la distribution (aucune origine de fonction).
--   payload : $id = enfant, $tableId = 'relation-children' (texte),
--             $collectionId absent, owner NULL (ou absent).
--   transaction_token/position NULL pour child-1..3 ; token non NULL pour
--   child-4 (position éventuellement celle de la suppression de parent-3).
SELECT id,event,audit_event,audit_resource,
       transaction_token,transaction_position,
       json_extract(payload,'$."$id"') AS row_id,
       json_extract(payload,'$."$databaseId"') AS database_id,
       json_extract(payload,'$."$tableId"') AS table_id,
       json_type(payload,'$."$tableId"') AS table_id_type,
       json_type(payload,'$."$collectionId"') AS collection_id_type,
       json_extract(payload,'$.owner') AS owner,
       json_type(payload,'$.owner') AS owner_type
FROM platform_outbox
WHERE project_id='parity-relationship' AND realtime_only=1
ORDER BY id;

-- 7b. Le détachement n'écrit jamais une valeur d'owner dans l'événement pair.
-- Attendu : 0. owner est JSON null ou absent, jamais un id encore lié.
SELECT count(*) AS peer_payloads_with_owner_value
FROM platform_outbox
WHERE project_id='parity-relationship' AND realtime_only=1
  AND json_type(payload,'$.owner') IN ('text','integer','real','array','object');

-- 8. Synthèse realtime-only.
-- Attendu : 4 lignes, 4 row.update, 0 row.delete, 4 audit_resource vides,
--           3 pairs de parent-1 (child-1..3), 1 pair de parent-3 (child-4),
--           1 seule transactionnelle.
SELECT count(*) AS realtime_only_rows,
       sum(audit_event='row.update') AS updates,
       sum(audit_event='row.delete') AS deletes,
       sum(audit_resource='') AS empty_audit_resources,
       sum(json_extract(payload,'$."$id"') IN ('child-1','child-2','child-3')) AS parent_one_peers,
       sum(json_extract(payload,'$."$id"')='child-4') AS parent_three_peers,
       sum(transaction_token IS NOT NULL) AS transactional
FROM platform_outbox
WHERE project_id='parity-relationship' AND realtime_only=1;

-- 9. Ordre : les trois pairs de parent-1 précèdent son row.delete.
-- Attendu : peers=3, peers_before_delete=3, last_peer_id < parent_delete_id.
WITH peers AS (
    SELECT id FROM platform_outbox
    WHERE project_id='parity-relationship' AND realtime_only=1
      AND json_extract(payload,'$."$id"') IN ('child-1','child-2','child-3')
), deleted AS (
    SELECT id FROM platform_outbox
    WHERE project_id='parity-relationship' AND audit_event='row.delete'
      AND json_extract(payload,'$."$id"')='parent-1'
)
SELECT (SELECT count(*) FROM peers) AS peers,
       (SELECT id FROM deleted) AS parent_delete_id,
       (SELECT max(id) FROM peers) AS last_peer_id,
       (SELECT count(*) FROM peers
         WHERE id < (SELECT id FROM deleted)) AS peers_before_delete;

-- 10. Aucune origine de fonction pour les événements realtime-only.
-- Attendu : 0. Ces pairs ne doivent déclencher ni fonction ni webhook.
SELECT count(*) AS function_origins
FROM platform_function_event_origins AS origin
JOIN platform_outbox AS event ON event.id=origin.outbox_id
WHERE event.project_id='parity-relationship' AND event.realtime_only=1;

-- 11. ACL realtime : une ligne par pair, owner masqué.
-- Attendu : 4 lignes, hidden_fields contient 'owner' (et 'parent' pour la
-- relation restrict), parent_acl = [] et child_security = 1 (sécurité par
-- ligne activée sur relation-children), resource_version = séquence de l'enfant.
SELECT event.id,
       json_extract(event.payload,'$."$id"') AS row_id,
       acl.hidden_fields,
       EXISTS (
           SELECT 1 FROM json_each(acl.hidden_fields) AS hidden
           WHERE hidden.value='owner'
       ) AS hides_owner,
       acl.parent_acl,
       acl.child_security,
       acl.resource_version
FROM platform_outbox AS event
JOIN platform_realtime_acl AS acl ON acl.outbox_id=event.id
WHERE event.project_id='parity-relationship' AND event.realtime_only=1
ORDER BY event.id;

-- 11b. Synthèse ACL des pairs.
-- Attendu : 4 lignes ACL, 4 masquant owner, 4 avec child_security=1.
SELECT count(*) AS acl_rows,
       sum(EXISTS (
           SELECT 1 FROM json_each(acl.hidden_fields) AS hidden
           WHERE hidden.value='owner'
       )) AS hides_owner,
       sum(acl.child_security=1) AS row_security
FROM platform_outbox AS event
JOIN platform_realtime_acl AS acl ON acl.outbox_id=event.id
WHERE event.project_id='parity-relationship' AND event.realtime_only=1;

-- 12. Non-régression : aucune clé virtuelle stockée dans un payload.
-- Attendu : 0. `links` (liste côté parent) n'est jamais stocké ; `owner`
-- n'est stocké que comme scalaire texte ou null, jamais comme tableau.
SELECT count(*) AS payloads_with_virtual_relations
FROM platform_outbox
WHERE project_id='parity-relationship'
  AND (json_type(payload,'$.links') IS NOT NULL
    OR json_type(payload,'$.owner') IN ('array','object'));

-- 13. Forme TablesDB du payload pair : $tableId texte, $collectionId absent.
-- Attendu : 4 lignes, 4 sans $collectionId, 4 avec $tableId texte.
SELECT count(*) AS realtime_only_rows,
       sum(json_type(payload,'$."$collectionId"') IS NULL) AS without_collection_id,
       sum(json_type(payload,'$."$tableId"')='text') AS with_text_table_id
FROM platform_outbox
WHERE project_id='parity-relationship' AND realtime_only=1;

-- 14. Transactions : 1 commit (3 opérations), 1 échec restrict (1 opération).
-- Attendu : committed 1 / 3 opérations / aucun failure ;
--           failed 1 / 1 opération / failure non NULL préfixé 'restrict'.
SELECT status,count(*) AS transactions,
       sum(operations) AS operations,
       sum(failure IS NOT NULL) AS with_failure,
       sum(failure LIKE 'restrict%') AS restrict_failures
FROM platform_transactions
WHERE project_id='parity-relationship'
GROUP BY status
ORDER BY status;

-- 15. Aucun événement de suppression rattaché à la transaction échouée.
-- Attendu : 0. La transaction restrict ne publie ni row.delete ni pair.
SELECT count(*) AS delete_events_on_failed_transactions
FROM platform_outbox AS event
JOIN platform_transactions AS tx
  ON (tx.project_id,tx.finalization_token)=(event.project_id,event.transaction_token)
WHERE event.project_id='parity-relationship'
  AND event.audit_event='row.delete'
  AND event.transaction_position IS NOT NULL
  AND tx.status='failed';

-- 16. Résidus de plan.
-- Attendu : 0 pour relations, vues, patches, nested_specs, upsert_specs,
-- numeric_specs et record_batch. operations et baselines peuvent valoir 1
-- pour la transaction restrict échouée si son journal est conservé, comme
-- dans database-relationship-deletes-proof.sql.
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
