-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT o.project_id,o.project_sequence,
       o.project_sequence=json_extract(p.project_metadata,'$.sourceSequence') AS sequence_matches,
       json_type(o.sealed_settings,'$.version')='integer'
         AND json_type(o.sealed_settings,'$.nonce')='text'
         AND json_type(o.sealed_settings,'$.data')='text' AS sealed,
       instr(o.sealed_settings,'synthetic-oauth-private-')=0
         AND instr(p.project_metadata,'synthetic-oauth-private-')=0 AS no_plaintext
FROM platform_project_oauth2 o JOIN platform_projects p ON p.id=o.project_id
WHERE o.project_id IN ('parity-oauth2-a','parity-oauth2-b')
ORDER BY o.project_id;

SELECT project_id,audit_resource,count(*) AS accepted_changes,
       min(instr(payload,'synthetic-oauth-private-')=0) AS no_plaintext
FROM platform_outbox
WHERE project_id IN ('parity-oauth2-a','parity-oauth2-b') AND audit_resource LIKE 'project.oauth2/%'
GROUP BY project_id,audit_resource
ORDER BY project_id,audit_resource;
