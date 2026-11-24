-- Recette D1 du lot « fermeture de cascade des relations à sens unique ».
-- Profil neuf : parity-oneway-cascade, fixtures cascade-oneway-*.jsonl.
-- Charger les trois fichiers avec projects-sql, databases-sql et collections-sql.
-- Base : oneway-cascade-tables. Tables : oneway-cascade-owners,
-- oneway-cascade-pets. Les deux relations sont créées par
-- database-relationship-cascades.json via la route schema.
--
-- Campagne (fin de database-relationship-cascades.json) :
--   * oneway-cascade-pets.owner manyToOne twoWay=false onDelete=cascade :
--     créer pet-im avec owner=ow-im, supprimer ow-im -> pet-im disparaît.
--   * oneway-cascade-owners.links manyToMany twoWay=false onDelete=cascade :
--     lier ow-link à pet-link-a, supprimer ow-link -> pet-link-a disparaît.
--   * supprimer le côté enfant (pet-keep) retire seulement la jonction :
--     ow-keep survit et relit links=[].
--   * pet-df suit ow-df dans une transaction validée.
--   * pet-dfm-a et pet-dfm-b suivent ow-dfm dans une transaction validée.
--   * pet-pre est supprimé immédiatement après le staging de ow-pre ;
--     le commit de ow-pre réussit et ne bute pas sur ce descendant absent.
--
-- Seul le DELETE explicite publie row.delete ; les lignes ajoutées au plan par
-- la fermeture de cascade n'émettent ni row.delete ni row.update. Le plan
-- platform_record_delete_plan ne survit à aucun commit.
--
-- État final attendu :
--   oneway-cascade-owners : ow-keep uniquement.
--   oneway-cascade-pets   : aucune ligne.
--   absents : ow-im, pet-im, ow-link, pet-link-a, pet-keep, ow-df, pet-df,
--             ow-dfm, pet-dfm-a, pet-dfm-b, ow-pre, pet-pre.
--   aucune jonction, aucun plan de suppression.

-- 1. Lignes restantes et clés scalaires.
-- Attendu : 1 ligne, ow-keep. Aucun pet ne survit ; ow-keep ne porte ni owner
-- ni clé scalaire de relation. La clé links reste virtuelle (jonction seule).
SELECT collection_id,id,coalesce(source_sequence,rowid) AS sequence,
       json_extract(response,'$.name') AS name,
       json_extract(response,'$.animal') AS animal,
       json_extract(response,'$.owner') AS owner,
       json_type(response,'$.owner') AS owner_type,
       json_type(response,'$.links') AS links_type
FROM platform_data_records
WHERE project_id='parity-oneway-cascade'
  AND collection_id IN ('oneway-cascade-owners','oneway-cascade-pets')
ORDER BY collection_id,sequence,id;

-- 2. Aucun lien scalaire orphelin.
-- Attendu : 0. pet-im et pet-df sont partis avec leur owner, pet-pre a été
-- supprimé explicitement avant le commit ; les autres pets n'ont jamais porté
-- de clé owner.
SELECT count(*) AS orphan_scalar_links
FROM platform_data_records AS child
WHERE child.project_id='parity-oneway-cascade'
  AND child.collection_id='oneway-cascade-pets'
  AND json_type(child.response,'$.owner')='text'
  AND NOT EXISTS (
      SELECT 1 FROM platform_data_records AS parent
      WHERE parent.project_id=child.project_id
        AND parent.collection_id='oneway-cascade-owners'
        AND parent.id=json_extract(child.response,'$.owner'));

-- 3. Jonctions manyToMany restantes.
-- Attendu : aucune ligne. La jonction ow-link/pet-link-a suit la cascade,
-- celle de ow-keep/pet-keep suit la suppression de l'enfant, et celles de
-- ow-dfm suivent le commit.
SELECT parent_collection_id,parent_key,parent_id,
       child_collection_id,child_key,child_id
FROM platform_record_relations
WHERE project_id='parity-oneway-cascade'
ORDER BY parent_collection_id,parent_key,parent_id,child_id;

SELECT count(*) AS junction_links
FROM platform_record_relations
WHERE project_id='parity-oneway-cascade';

-- 4. Aucune jonction orpheline.
-- Attendu : 0.
SELECT count(*) AS orphan_junctions
FROM platform_record_relations AS relation
WHERE relation.project_id='parity-oneway-cascade'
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

-- 5. Plan persisté de suppression relationnelle.
-- Attendu : 0 ligne. Les cascades immédiates sont nettoyées dans leur lot et
-- les trois commits consomment leur plan.
SELECT count(*) AS delete_plan_rows
FROM platform_record_delete_plan
WHERE project_id='parity-oneway-cascade';

SELECT * FROM platform_record_delete_plan
WHERE project_id='parity-oneway-cascade'
LIMIT 5;

-- 6. Les deux relations à sens unique sont déclarées côté parent seulement.
-- Attendu : 2 attributs, twoWay=0, side=parent, onDelete=cascade.
--   oneway-cascade-owners.links manyToMany -> pets/parentsByLink
--   oneway-cascade-pets.owner   manyToOne  -> owners/ownersByPet
SELECT collection_id,key,
       json_extract(definition,'$.type') AS type,
       json_extract(definition,'$.relationType') AS relation_type,
       json_extract(definition,'$.relatedCollection') AS related_collection,
       json_extract(definition,'$.twoWay') AS two_way,
       json_extract(definition,'$.twoWayKey') AS two_way_key,
       json_extract(definition,'$.side') AS side,
       json_extract(definition,'$.onDelete') AS on_delete
FROM platform_collection_schema
WHERE project_id='parity-oneway-cascade' AND kind='attribute'
  AND json_extract(definition,'$.type')='relationship'
ORDER BY collection_id,key;

SELECT count(*) AS inverse_attributes
FROM platform_collection_schema
WHERE project_id='parity-oneway-cascade' AND kind='attribute'
  AND key IN ('ownersByPet','parentsByLink');

-- 7. Inventaire des événements d'écriture.
-- Attendu : row.create 13, row.update 3, row.delete 7.
--   row.create : ow-im, pet-im, ow-link, pet-link-a, ow-keep, pet-keep,
--                ow-df, pet-df, ow-dfm, pet-dfm-a, pet-dfm-b, ow-pre, pet-pre.
--   row.update : les trois PATCH de liens seulement (ow-link, ow-keep, ow-dfm).
--   row.delete : les sept suppressions explicites de la section 8.
SELECT audit_event,count(*) AS events,
       sum(transaction_position IS NOT NULL) AS transactional
FROM platform_outbox
WHERE project_id='parity-oneway-cascade'
  AND audit_event IN ('row.create','row.update','row.delete')
GROUP BY audit_event
ORDER BY audit_event;

-- 8. row.delete : uniquement les suppressions explicites.
-- Attendu : ow-im 1/0, ow-link 1/0, pet-keep 1/0, ow-df 1/1, ow-dfm 1/1,
-- pet-pre 1/0, ow-pre 1/1.
SELECT json_extract(payload,'$."$id"') AS row_id,
       count(*) AS deletes,
       sum(transaction_position IS NOT NULL) AS transactional
FROM platform_outbox
WHERE project_id='parity-oneway-cascade'
  AND audit_event='row.delete'
GROUP BY row_id
ORDER BY row_id;

-- 9. Aucune suppression publiée pour une ligne ajoutée par la cascade.
-- Attendu : 0. pet-im, pet-link-a, pet-df, pet-dfm-a et pet-dfm-b sont dans
-- le plan de suppression, pas dans le journal d'événements.
SELECT count(*) AS cascade_deletes
FROM platform_outbox
WHERE project_id='parity-oneway-cascade'
  AND audit_event='row.delete'
  AND json_extract(payload,'$."$id"') IN
      ('pet-im','pet-link-a','pet-df','pet-dfm-a','pet-dfm-b');

-- 10. Aucune mise à jour émise par la cascade.
-- Attendu : 0. Les trois row.update viennent des PATCH explicites, jamais du
-- plan de suppression ; aucun update n'est transactionnel.
SELECT count(*) AS cascade_updates
FROM platform_outbox
WHERE project_id='parity-oneway-cascade'
  AND audit_event='row.update'
  AND (transaction_position IS NOT NULL
       OR json_extract(payload,'$."$id"') IN
           ('pet-im','pet-link-a','pet-keep','pet-df','pet-dfm-a','pet-dfm-b','pet-pre'));

-- 11. Transactions : trois commits, aucune opération conservée.
-- Attendu : 3 lignes committed, 3 opérations, aucun failure.
SELECT status,count(*) AS transactions,
       sum(operations) AS operations,
       sum(failure IS NULL) AS without_failure
FROM platform_transactions
WHERE project_id='parity-oneway-cascade'
GROUP BY status
ORDER BY status;

SELECT id,status,operations,failure
FROM platform_transactions
WHERE project_id='parity-oneway-cascade'
ORDER BY created_at;

-- 12. Résidus de transaction et de plan.
-- Attendu : toutes les colonnes à 0. Les trois commits ont nettoyé leurs
-- opérations, images de départ et plan de suppression ; aucune cascade
-- immédiate ne laisse de lot temporaire.
SELECT
  (SELECT count(*) FROM platform_transaction_relations
    WHERE project_id='parity-oneway-cascade') AS relations,
  (SELECT count(*) FROM platform_transaction_operations
    WHERE project_id='parity-oneway-cascade') AS operations,
  (SELECT count(*) FROM platform_transaction_views
    WHERE project_id='parity-oneway-cascade') AS views,
  (SELECT count(*) FROM platform_transaction_patches
    WHERE project_id='parity-oneway-cascade') AS patches,
  (SELECT count(*) FROM platform_transaction_baselines
    WHERE project_id='parity-oneway-cascade') AS baselines,
  (SELECT count(*) FROM platform_transaction_nested_specs
    WHERE project_id='parity-oneway-cascade') AS nested_specs,
  (SELECT count(*) FROM platform_transaction_upsert_specs
    WHERE project_id='parity-oneway-cascade') AS upsert_specs,
  (SELECT count(*) FROM platform_transaction_numeric_specs
    WHERE project_id='parity-oneway-cascade') AS numeric_specs,
  (SELECT count(*) FROM platform_record_delete_plan
    WHERE project_id='parity-oneway-cascade') AS delete_plan,
  (SELECT count(*) FROM platform_record_batch) AS record_batch;