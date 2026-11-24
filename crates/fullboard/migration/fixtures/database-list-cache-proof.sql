-- Recette D1 du lot « cache de listes à durée de vie configurable ».
-- Profil neuf : parity-cache, fixtures list-cache-*.jsonl.
-- À exécuter après database-list-cache.json sur un état D1 migré qui contient
-- platform_list_cache. Les résultats ci-dessous sont les attentes du lot.
--
-- Le scénario réutilise le même cache pour deux lectures identiques, vérifie
-- qu'une écriture de document ne l'invalide pas, qu'une modification de schéma
-- le rend inatteignable, et qu'une réponse privilégiée n'est jamais servie à
-- un appelant anonyme.

-- 1. Les entrées de cache existent et aucune n'est expirée.
-- Attendu : 9 lignes (4 documents, 5 totaux).
SELECT count(*) AS cache_rows
FROM platform_list_cache
WHERE project_id='parity-cache';

SELECT count(*) AS expired_rows
FROM platform_list_cache
WHERE project_id='parity-cache'
  AND expires_at_ms <= CAST(unixepoch('subsec') * 1000 AS INTEGER);

-- 2. Les documents privés ne figurent que dans les deux entrées privilégiées
--    (la requête ciblée et la liste complète après le changement de schéma).
-- Attendu : 2, et zéro côté anonyme.
SELECT count(*) AS private_document_rows
FROM platform_list_cache
WHERE project_id='parity-cache'
  AND kind='documents'
  AND documents LIKE '%cache-private%';

SELECT count(*) AS anonymous_private_rows
FROM platform_list_cache
WHERE project_id='parity-cache'
  AND kind='documents'
  AND privileged=0
  AND documents LIKE '%cache-private%';

-- 3. Les charges utiles stockées restent des tableaux JSON valides, et les
--    deux moitiés (documents et total) ont chacune leur ligne.
SELECT count(*) AS invalid_documents
FROM platform_list_cache
WHERE project_id='parity-cache'
  AND kind='documents'
  AND NOT json_valid(documents);

SELECT kind, count(*) AS rows
FROM platform_list_cache
WHERE project_id='parity-cache'
GROUP BY kind
ORDER BY kind;

-- 4. L'écriture du document a bien changé la ligne, et l'attribut de schéma
--    ajouté par le scénario a incrémenté la révision de la collection.
-- Attendu : tag alpha-updated, attribut extra présent, 7 enregistrements.
SELECT json_extract(response,'$.tag') AS tag
FROM platform_data_records
WHERE project_id='parity-cache' AND database_id='cache-legacy'
  AND collection_id='cache-items' AND id='cache-legacy-a';

SELECT key, json_extract(definition,'$.status') AS status
FROM platform_collection_schema
WHERE project_id='parity-cache' AND database_id='cache-legacy'
  AND collection_id='cache-items' AND kind='attribute' AND key='extra';

SELECT count(*) AS records
FROM platform_data_records
WHERE project_id='parity-cache';