-- Recette D1 des documents imbriqués sur deux niveaux, chemin immédiat.
-- Profil : parity-relationship, fixtures database-relationship-*.jsonl, puis
-- database-nested-relationships-grandchildren.jsonl (relation-grandchildren) en plus.
-- Le manifeste database-nested-relationships.json crée la relation children.chapters/chapter,
-- puis les parents parent-two-level et parent-two-level-upsert et leurs descendants.

-- 1. Lignes des deux niveaux. Les parents ne stockent pas la clé virtuelle children,
-- les livres ne stockent pas chapters ; les liens scalaires vivent sur l'enfant.
-- Attendu : parent-two-level et parent-two-level-upsert ; level-book-1 et level-book-4
-- explicites, level-book-2 et level-book-3 générés ; 3 chapitres explicites et 2 générés.
-- Aprés l'upsert du parent existant, level-book-1 et level-book-2 sont détachés.
SELECT collection_id,id,coalesce(source_sequence,rowid) AS sequence,
       json_extract(response,'$.name') AS name,
       json_extract(response,'$.label') AS label,
       json_extract(response,'$.parent') AS parent,
       json_extract(response,'$.chapter') AS chapter,
       json_type(response,'$.children') AS children_type,
       json_type(response,'$.chapters') AS chapters_type
FROM platform_data_records
WHERE project_id='parity-relationship'
  AND (id IN ('parent-two-level','parent-two-level-upsert','level-book-1','level-book-4',
              'level-chapter-2','level-chapter-3','level-chapter-5')
       OR json_extract(response,'$.label') LIKE 'Level Book %'
       OR json_extract(response,'$.label') LIKE 'Level Chapter %')
ORDER BY collection_id,id;

-- 2. Identifiants explicites et générés, par niveau.
-- Attendu : livres 4 lignes, 2 explicites (level-book-1, level-book-4), 2 générés ;
--           chapitres 5 lignes, 3 explicites (2, 3 et 5), 2 générés.
SELECT 'relation-children' AS collection_id,count(*) AS rows,
       sum(id IN ('level-book-1','level-book-4')) AS explicit_ids,
       sum(id NOT IN ('level-book-1','level-book-4')) AS generated_ids
FROM platform_data_records
WHERE project_id='parity-relationship' AND collection_id='relation-children'
  AND json_extract(response,'$.label') LIKE 'Level Book %'
UNION ALL
SELECT 'relation-grandchildren',count(*),
       sum(id IN ('level-chapter-2','level-chapter-3','level-chapter-5')),
       sum(id NOT IN ('level-chapter-2','level-chapter-3','level-chapter-5'))
FROM platform_data_records
WHERE project_id='parity-relationship' AND collection_id='relation-grandchildren'
  AND json_extract(response,'$.label') LIKE 'Level Chapter %';

-- 3. Liens du niveau intermédiaire vers le parent.
-- Attendu : 4 livres ; 1 vers parent-two-level (level-book-4), 1 vers
-- parent-two-level-upsert (level-book-3), 2 détachés par le remplacement.
SELECT count(*) AS books,
       sum(json_extract(response,'$.parent')='parent-two-level') AS linked_two_level,
       sum(json_extract(response,'$.parent')='parent-two-level-upsert') AS linked_upsert,
       sum(json_extract(response,'$.parent') IS NULL) AS detached
FROM platform_data_records
WHERE project_id='parity-relationship' AND collection_id='relation-children'
  AND json_extract(response,'$.label') LIKE 'Level Book %';

-- 4. Liens du niveau profond vers son livre, y compris les identifiants générés.
-- Attendu : level-book-1 = 2 chapitres liés, les trois autres livres = 1 chacun.
SELECT b.id AS book_id,json_extract(b.response,'$.label') AS label,count(c.id) AS chapters,
       sum(json_extract(c.response,'$.chapter')=b.id) AS linked_chapters
FROM platform_data_records b
JOIN platform_data_records c
  ON c.project_id=b.project_id AND c.database_id=b.database_id
 AND c.collection_id='relation-grandchildren'
 AND json_extract(c.response,'$.chapter')=b.id
WHERE b.project_id='parity-relationship' AND b.collection_id='relation-children'
  AND json_extract(b.response,'$.label') LIKE 'Level Book %'
GROUP BY b.id
ORDER BY label;

-- 5. Aucune clé de relation virtuelle stockée dans les lignes des deux niveaux.
-- Attendu : 0 pour children sur les parents et 0 pour chapters sur les livres.
SELECT collection_id,
       sum(json_type(response,'$.children') IS NOT NULL) AS stored_children,
       sum(json_type(response,'$.chapters') IS NOT NULL) AS stored_chapters
FROM platform_data_records
WHERE project_id='parity-relationship'
  AND id IN ('parent-two-level','parent-two-level-upsert',
             'level-book-1','level-book-2','level-book-3','level-book-4')
GROUP BY collection_id
ORDER BY collection_id;

-- 6. Les échecs et le chemin différé ne laissent aucune ligne, et l'upsert invalide
-- du parent existant ne change pas son nom.
-- Attendu : la première requête ne retourne rien ; la seconde retourne
-- « Parent Two Level Renamed ».
SELECT id FROM platform_data_records
WHERE project_id='parity-relationship'
  AND id IN ('parent-two-level-invalid','parent-two-level-invalid-upsert',
             'level-book-invalid','level-chapter-invalid','level-chapter-broken',
             'parent-two-level-deferred','level-book-deferred','level-chapter-deferred')
ORDER BY id;

SELECT id,json_extract(response,'$.name') AS name
FROM platform_data_records
WHERE project_id='parity-relationship' AND id='parent-two-level';

-- 7. Un seul événement par mutation du parent, jamais pour un descendant.
-- Attendu : column.create = 2 ; row.create = 1 (parent-nested, hors profondeur) ;
-- row.upsert = 2, les deux portant un identifiant du profil de profondeur.
SELECT audit_event,count(*) AS events,
       sum(json_extract(payload,'$."$id"') IN ('parent-two-level','parent-two-level-upsert')) AS depth_parents
FROM platform_outbox
WHERE project_id='parity-relationship'
GROUP BY audit_event
ORDER BY audit_event;

-- 8. Le staging différé à deux niveaux est refusé proprement, puis annulé.
-- Attendu : une transaction failed, zéro opération.
SELECT status,count(*) AS transactions,sum(operations) AS operations
FROM platform_transactions
WHERE project_id='parity-relationship' AND operation_batch_token IS NULL
GROUP BY status
ORDER BY status;