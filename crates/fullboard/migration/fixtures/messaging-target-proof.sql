-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id, user_id, id, provider_type
FROM platform_messaging_targets
WHERE project_id IN ('parity-target-a','parity-target-b')
ORDER BY project_id,user_id,id;

SELECT project_id, target_id, session_id
FROM platform_messaging_target_sessions
WHERE project_id='parity-target-a'
ORDER BY user_id,target_id;

SELECT id, json_extract(response,'$.emailTotal') AS email_total,
           json_extract(response,'$.pushTotal') AS push_total
FROM platform_messaging_topic_models
WHERE project_id='parity-target-a' AND id='target-topic';

SELECT id, json_type(sealed_credentials,'$.data')='text' AS credentials_sealed,
        instr(sealed_credentials,'synthetic-messaging-provider-credential')=0 AS credentials_hidden
FROM platform_messaging_provider_catalog
WHERE project_id='parity-target-a' AND provider='apns'
ORDER BY sequence;

SELECT audit_event, count(*) AS events, sum(json_type(payload,'$.identifier') IS NOT NULL) AS identifier_leaks
FROM platform_outbox
WHERE project_id='parity-target-a' AND audit_event IN ('target.create','target.update','target.delete')
GROUP BY audit_event ORDER BY audit_event;

-- The reference orders targets and message recipients by the project-wide `$sequence` of the collection.
-- The imported `sibling-push` keeps 22, later creations continue after the high-water mark, and the
-- cursor matches the recipient page key of crates/fullboard/worker/src/messaging/dispatch/recipients.rs.
SELECT project_id, user_id, id, sequence,
       printf('%020d',sequence) || ':' || user_id || ':' || id AS recipient_cursor
FROM platform_messaging_targets
WHERE project_id IN ('parity-target-a','parity-target-b')
ORDER BY project_id, sequence;

-- The sequence is internal: it stays out of the public target model.
SELECT count(*) AS exposed_sequences
FROM platform_messaging_targets
WHERE project_id IN ('parity-target-a','parity-target-b')
  AND json_type(response,'$.$sequence') IS NOT NULL;
