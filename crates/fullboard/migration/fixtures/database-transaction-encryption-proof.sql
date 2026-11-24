-- Recette D1 du lot « attributs chaîne chiffrés en écriture différée ».
-- Profil neuf : parity-encryption-txn, fixtures database-transaction-encryption-*.jsonl.
-- À exécuter après database-transaction-encryption.json sur un état D1 migré qui
-- contient platform_data_records, platform_outbox et les tables de transaction.
-- Les valeurs attendues sont indiquées en commentaire au-dessus de chaque requête.
--
-- Le scénario crée deux documents immédiats, stage une création, une mise à jour
-- et deux upserts dans une transaction, les relit en clair dans la transaction,
-- puis commit. Il répète la création et l'upsert groupés différés dans une autre
-- transaction, annule une transaction, en fait échouer une, passe par le point
-- d'entrée des opérations, et termine par deux écritures groupées immédiates.
-- La clé synthétique locale est fournie par
-- database-transaction-encryption.dev.vars.

-- 1. Les transactions ont l'état et le compteur attendus : deux commits à deux
--    opérations (bulk différé et point d'entrée des opérations), un commit à
--    quatre opérations, et deux échecs à deux opérations (annulation comprise).
-- Attendu : committed/2/2, committed/4/1, failed/2/2.
SELECT status, operations, count(*) AS transactions
FROM platform_transactions
WHERE project_id = 'parity-encryption-txn'
GROUP BY status, operations
ORDER BY status, operations;

-- 2. Les onze lignes attendues existent et chaque titre est une enveloppe. Les
--    trois documents qui portent une note chiffrée ont aussi une enveloppe ;
--    -1 signale une note nulle. Aucun identifiant annulé ou échoué n'apparaît.
SELECT id,
  json_extract(response, '$.title') LIKE '%aes-128-gcm%' AS title_envelope,
  CASE WHEN json_type(response, '$.note') = 'null' THEN -1
       ELSE json_extract(response, '$.note') LIKE '%aes-128-gcm%' END AS note_envelope
FROM platform_data_records
WHERE project_id = 'parity-encryption-txn' AND database_id = 'encryption-txn-db'
  AND collection_id = 'encrypted-txn-items'
ORDER BY id;
-- Attendu : bulk-a, bulk-b, bulk-c, bulk-deferred-a, bulk-deferred-b,
-- bulk-deferred-c, ops-encrypted, seed-doc, txn-created, txn-upsert-created et
-- upsert-doc ; title_envelope = 1 partout.

-- 3. Aucune ligne ne contient un texte en clair, ni à la création, ni après une
--    mise à jour, ni dans une écriture groupée immédiate ou différée.
-- Attendu : 0.
SELECT count(*) AS plaintext_rows
FROM platform_data_records
WHERE project_id = 'parity-encryption-txn'
  AND (response LIKE '%Deferred encrypted%'
    OR response LIKE '%Committed encrypted%'
    OR response LIKE '%Rolled back encrypted%'
    OR response LIKE '%Failed transaction encrypted%'
    OR response LIKE '%Operations encrypted%'
    OR response LIKE '%Bulk encrypted%'
    OR response LIKE '%Bulk deferred encrypted%'
    OR response LIKE '%must never be stored as plaintext%'
    OR response LIKE '%bulk deferred note%');

-- 4. L'annulation et l'échec n'ont écrit aucune ligne.
-- Attendu : 0.
SELECT count(*) AS unexpected_rows
FROM platform_data_records
WHERE project_id = 'parity-encryption-txn'
  AND id IN ('txn-rolled-back', 'txn-failed', 'txn-failed-invalid');

-- 5. L'enveloppe reproduit exactement le format du filtre PHP : méthode
--    aes-128-gcm, version 1, IV hexadécimal de 12 octets, tag hexadécimal de
--    16 octets, données base64 sans le tag.
-- Attendu : aes-128-gcm, 1, 24, 32, 1.
SELECT
  json_extract(json_extract(response, '$.title'), '$.method') AS method,
  json_extract(json_extract(response, '$.title'), '$.version') AS version,
  length(json_extract(json_extract(response, '$.title'), '$.iv')) AS iv_hex_length,
  length(json_extract(json_extract(response, '$.title'), '$.tag')) AS tag_hex_length,
  length(json_extract(json_extract(response, '$.title'), '$.data')) > 0 AS data_present
FROM platform_data_records
WHERE project_id = 'parity-encryption-txn' AND database_id = 'encryption-txn-db'
  AND collection_id = 'encrypted-txn-items' AND id = 'txn-created';

-- 6. Le journal de la transaction en échec (le seul qui reste après commit et
--    annulation) ne contient aucun clair : la charge utile, la vue, le patch et
--    la référence portent l'enveloppe, et l'opération invalide ne porte qu'un
--    type refusé (123), jamais un texte.
-- Attendu : 0 sur chaque source.
SELECT 'operations' AS source, count(*) AS plaintext_rows
FROM platform_transaction_operations
WHERE project_id = 'parity-encryption-txn'
  AND (payload LIKE '%Deferred encrypted%' OR payload LIKE '%Committed encrypted%'
    OR payload LIKE '%Rolled back encrypted%' OR payload LIKE '%Failed transaction encrypted%'
    OR payload LIKE '%Operations encrypted%' OR payload LIKE '%Bulk encrypted%'
    OR payload LIKE '%Bulk deferred encrypted%')
UNION ALL
SELECT 'views', count(*) FROM platform_transaction_views
WHERE project_id = 'parity-encryption-txn'
  AND (patch LIKE '%Deferred encrypted%' OR patch LIKE '%Committed encrypted%'
    OR patch LIKE '%Rolled back encrypted%' OR patch LIKE '%Failed transaction encrypted%'
    OR patch LIKE '%Operations encrypted%' OR patch LIKE '%Bulk encrypted%'
    OR patch LIKE '%Bulk deferred encrypted%')
UNION ALL
SELECT 'patches', count(*) FROM platform_transaction_patches
WHERE project_id = 'parity-encryption-txn'
  AND (patch LIKE '%Deferred encrypted%' OR patch LIKE '%Committed encrypted%'
    OR patch LIKE '%Rolled back encrypted%' OR patch LIKE '%Failed transaction encrypted%'
    OR patch LIKE '%Operations encrypted%' OR patch LIKE '%Bulk encrypted%'
    OR patch LIKE '%Bulk deferred encrypted%')
UNION ALL
SELECT 'baselines', count(*) FROM platform_transaction_baselines
WHERE project_id = 'parity-encryption-txn'
  AND (response LIKE '%Deferred encrypted%' OR response LIKE '%Committed encrypted%'
    OR response LIKE '%Rolled back encrypted%' OR response LIKE '%Failed transaction encrypted%'
    OR response LIKE '%Operations encrypted%' OR response LIKE '%Bulk encrypted%'
    OR response LIKE '%Bulk deferred encrypted%');

-- 7. Les événements publiés ne contiennent jamais l'enveloppe et conservent le
--    clair de l'appelant, y compris pour la création, la mise à jour, l'upsert
--    et les écritures groupées différées.
-- Attendu : 0 événement chiffré, 16 événements au total.
SELECT count(*) AS encrypted_events
FROM platform_outbox
WHERE project_id = 'parity-encryption-txn' AND payload LIKE '%aes-128-gcm%';

SELECT count(*) AS events
FROM platform_outbox
WHERE project_id = 'parity-encryption-txn';

SELECT event, json_extract(payload, '$.title') AS title
FROM platform_outbox
WHERE project_id = 'parity-encryption-txn'
  AND event LIKE '%encrypted-txn-items.documents.%'
ORDER BY id;

-- 8. Aucun événement n'a été publié pour une écriture annulée ou échouée.
-- Attendu : 0.
SELECT count(*) AS unexpected_events
FROM platform_outbox
WHERE project_id = 'parity-encryption-txn'
  AND (event LIKE '%txn-rolled-back%' OR event LIKE '%txn-failed%');

-- 9. La collection chiffrée court-circuite le cache de listes.
-- Attendu : 0.
SELECT count(*) AS cache_rows
FROM platform_list_cache
WHERE project_id = 'parity-encryption-txn' AND collection_id = 'encrypted-txn-items';