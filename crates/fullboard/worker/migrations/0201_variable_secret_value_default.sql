-- A secret variable's response `value` is the empty string, not null.
--
-- Reference: `Response\Model\Variable::filter()` sets a secret variable's
-- `value` to null, and `Response::output()` (src/Appwrite/Utopia/Response.php,
-- `!$data->isSet($key) && $rule['required']`) then writes the rule's declared
-- default, `''` (Model/Variable.php `value` rule). The same holds for the
-- `vars` embedded in a function or site, which `output()` renders with the
-- Variable model. 0048/0049 emitted null, so the view is redefined and the
-- `vars` copies already stored in compute documents are rewritten.
--
-- The candidate also imported functions without the `interval` attribute.
-- The reference collection declares it `integer, default: 0`
-- (app/config/collections/projects.php `functions`), so every stored function
-- reads 0 there; existing documents get the same value.

DROP VIEW platform_compute_variable_views;

CREATE VIEW platform_compute_variable_views AS
SELECT project_id,resource_kind,resource_id,resource_sequence,sequence,id AS cursor_key,1 AS eligible,
       json_object('$id',id,'$createdAt',created_at,'$updatedAt',updated_at,'key',key,'description',description,
          'secret',json(CASE WHEN secret=1 THEN 'true' ELSE 'false' END),
          'value',CASE WHEN secret=0 THEN value ELSE '' END,'resourceType',resource_kind,'resourceId',resource_id) AS response
FROM platform_compute_variables;

UPDATE platform_compute_resources
SET document=json_set(document,'$.vars',json((
    SELECT json_group_array(CASE WHEN json_extract(v.value,'$.secret')=1 AND json_type(v.value,'$.value')='null'
                                 THEN json_set(v.value,'$.value','') ELSE json(v.value) END)
    FROM json_each(document,'$.vars') v
)))
WHERE json_type(document,'$.vars')='array'
  AND EXISTS (SELECT 1 FROM json_each(document,'$.vars') v
              WHERE json_extract(v.value,'$.secret')=1 AND json_type(v.value,'$.value')='null');

UPDATE platform_compute_resources
SET document=json_set(document,'$.interval',0)
WHERE kind='function' AND document<>'{}' AND coalesce(json_type(document,'$.interval'),'null')='null';
