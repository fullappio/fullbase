-- Recette D1 du lot « attributs spatiaux et index spécialisés ».
-- Profil neuf : parity-spatial, fixtures database-spatial-*.jsonl.
-- Bases : spatial-db (TablesDB), spatial-legacy (Legacy).
-- Tables : spatial-places, spatial-legacy-places (attributs name et title seuls).
--
-- Campagne (database-spatial.json), dans l'ordre :
--   * colonnes point/location, line/route et polygon/area créées par HTTP en
--     202 puis relues en 200 une fois disponibles.
--   * index fulltext search-title, spatial by-location et trigram
--     title-trigram créés en 202 puis relus disponibles. La liste des index
--     et la lecture de la table exposent les trois définitions.
--   * lignes place-a (tableaux de coordonnées) et place-b (WKT) écrites en
--     201 ; les valeurs relues sont des tableaux de flottants.
--   * écritures invalides refusées en 400 row_invalid_structure, sans ligne :
--     point à trois composantes, ligne à un point, anneau non fermé,
--     longitude 200, et objet au lieu d'un tableau en Legacy.
--   * attribut point et index spatial by-legacy-location créés sur la
--     collection Legacy, puis document legacy-a en 201.
--
-- État final attendu :
--   attributs : name, title, location (point), route (linestring),
--               area (polygon) sur spatial-places ;
--               name, title, location (point) sur spatial-legacy-places.
--   index     : search-title (fulltext, ["title"]),
--               by-location (spatial, ["location"]),
--               title-trigram (trigram, ["title"]) ;
--               by-legacy-location (spatial, ["location"]) en Legacy.
--   données   : place-a, place-b et legacy-a seulement ; aucune ligne
--               place-invalid-*.
--   aucun job de schéma en attente.

-- 1. Attributs spatiaux : type et forme stockés.
-- Attendu : 5 lignes, location/route/area en point/linestring/polygon,
-- array = 0, status available, default null.
SELECT collection_id, key,
       json_extract(definition, '$.type') AS type,
       json_extract(definition, '$.array') AS is_array,
       json_extract(definition, '$.required') AS required,
       coalesce(json_extract(definition, '$.status'), 'available') AS status,
       json_extract(definition, '$.default') AS default_value
FROM platform_collection_schema
WHERE project_id = 'parity-spatial' AND kind = 'attribute'
  AND key IN ('location', 'route', 'area')
ORDER BY collection_id, position;

-- 2. Index spécialisés : type, attributs, ordres et longueurs.
-- Attendu : 4 lignes, status available, orders [], lengths [null].
SELECT collection_id, key,
       json_extract(definition, '$.type') AS type,
       json_extract(definition, '$.attributes') AS attributes,
       json_extract(definition, '$.orders') AS orders,
       json_extract(definition, '$.lengths') AS lengths,
       coalesce(json_extract(definition, '$.status'), 'available') AS status
FROM platform_collection_schema
WHERE project_id = 'parity-spatial' AND kind = 'index'
ORDER BY collection_id, position;

-- 3. Lignes écrites et coordonnées normalisées en flottants.
-- Attendu : 3 lignes ; place-a et place-b portent les mêmes tableaux,
-- legacy-a porte [2.35, 48.86].
SELECT collection_id, id,
       json_extract(response, '$.name') AS name,
       json_extract(response, '$.location') AS location,
       json_extract(response, '$.route') AS route,
       json_extract(response, '$.area') AS area
FROM platform_data_records
WHERE project_id = 'parity-spatial'
ORDER BY collection_id, id;

-- 4. Aucune écriture invalide n'a été persistée.
-- Attendu : 0.
SELECT count(*) AS rejected_rows
FROM platform_data_records
WHERE project_id = 'parity-spatial'
  AND id IN ('place-invalid-point', 'place-invalid-line', 'place-invalid-polygon',
             'place-invalid-bounds', 'legacy-invalid');

-- 5. Aucun travail de schéma en attente.
-- Attendu : 0.
SELECT count(*) AS pending_jobs
FROM platform_schema_jobs
WHERE project_id = 'parity-spatial';

-- 6. Journal : une création par attribut et par index, une mise à jour de
-- disponibilité par entrée, une création par ligne.
-- Attendu : 19 événements — 8 créations de schéma, 8 mises à jour de
-- disponibilité (audit vide) et 3 créations de données.
SELECT audit_event, count(*) AS events
FROM platform_outbox
WHERE project_id = 'parity-spatial'
GROUP BY audit_event
ORDER BY audit_event;