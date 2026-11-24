-- Recette D1 du lot « attributs chaîne chiffrés ».
-- Profil neuf : parity-encryption, fixtures database-encryption-*.jsonl.
-- À exécuter après database-encryption.json sur un état D1 migré qui contient
-- platform_list_cache et platform_collection_schema. Les valeurs attendues sont
-- indiquées en commentaire au-dessus de chaque requête.
--
-- Le scénario crée un attribut chiffré supplémentaire, refuse une taille
-- inférieure au minimum de 150 caractères et un type non chaîne, puis écrit,
-- relit, liste et met à jour un document. La clé synthétique locale est fournie
-- par database-encryption.dev.vars.

-- 1. La ligne ne contient aucun des textes en clair, ni à la création ni après
--    la réécriture du titre, et les deux attributs chiffrés portent une enveloppe.
-- Attendu : 0, 0, 0, 1, 1.
SELECT
  instr(response, 'Synthetic encrypted title value') AS initial_title_offset,
  instr(response, 'Re-encrypted title value') AS updated_title_offset,
  instr(response, 'A longer note that must never be stored as plaintext') AS note_offset,
  json_valid(json_extract(response, '$.title')) AS title_envelope,
  json_valid(json_extract(response, '$.note')) AS note_envelope
FROM platform_data_records
WHERE project_id = 'parity-encryption' AND database_id = 'encryption-db'
  AND collection_id = 'encrypted-items' AND id = 'enc-a';

-- 2. L'enveloppe reproduit exactement le format du filtre PHP : méthode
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
WHERE project_id = 'parity-encryption' AND database_id = 'encryption-db'
  AND collection_id = 'encrypted-items' AND id = 'enc-a';

-- 3. Le filtre est conservé dans la définition créée par le scénario et le
--    refus de taille n'a laissé aucune ligne.
-- Attendu : title, note et extra-secret avec encrypt=1 ; extra-secret porte
-- filters[0]=encrypt ; puis 0 ligne pour short-secret.
SELECT key, json_extract(definition, '$.encrypt') AS encrypt
FROM platform_collection_schema
WHERE project_id = 'parity-encryption' AND database_id = 'encryption-db'
  AND collection_id = 'encrypted-items' AND kind = 'attribute'
  AND json_extract(definition, '$.encrypt') = 1
ORDER BY key;

SELECT key, json_extract(definition, '$.encrypt') AS encrypt,
       json_extract(definition, '$.filters[0]') AS filter
FROM platform_collection_schema
WHERE project_id = 'parity-encryption' AND database_id = 'encryption-db'
  AND collection_id = 'encrypted-items' AND kind = 'attribute' AND key = 'extra-secret';

SELECT count(*) AS rejected_attribute_rows
FROM platform_collection_schema
WHERE project_id = 'parity-encryption' AND database_id = 'encryption-db'
  AND collection_id = 'encrypted-items' AND kind = 'attribute' AND key = 'short-secret';

-- 4. La collection chiffrée court-circuite le cache de listes : aucune ligne de
--    documents ni de total n'a été écrite pour elle.
-- Attendu : 0.
SELECT count(*) AS cache_rows
FROM platform_list_cache
WHERE project_id = 'parity-encryption' AND collection_id = 'encrypted-items';

-- 5. Les événements conservent la valeur en clair de l'appelant et ne publient
--    jamais l'enveloppe.
-- Attendu : 0 charge utile contenant aes-128-gcm ; les trois écritures portent
-- les textes en clair attendus.
SELECT count(*) AS encrypted_event_rows
FROM platform_outbox
WHERE project_id = 'parity-encryption' AND event LIKE '%encrypted-items.documents.enc-a.%'
  AND payload LIKE '%aes-128-gcm%';

SELECT json_extract(payload, '$.title') AS title,
       json_extract(payload, '$.note') AS note,
       json_extract(payload, '$.plain') AS plain
FROM platform_outbox
WHERE project_id = 'parity-encryption' AND event LIKE '%encrypted-items.documents.enc-a.%'
ORDER BY rowid;