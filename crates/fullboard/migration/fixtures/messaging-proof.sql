-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id, id, sequence, delivery_sequence,
       json_extract(response, '$.emailTotal') AS email_total,
       json_extract(response, '$.smsTotal') AS sms_total,
       json_extract(response, '$.pushTotal') AS push_total
FROM platform_messaging_topics JOIN platform_messaging_topic_models USING (project_id,id,sequence)
WHERE project_id IN ('parity-messaging-a','parity-messaging-b')
ORDER BY project_id, sequence;

SELECT project_id, topic_id, id, target_id, user_id, sequence
FROM platform_messaging_subscribers
WHERE project_id IN ('parity-messaging-a','parity-messaging-b')
ORDER BY project_id, topic_id, sequence;

SELECT audit_event, count(*) AS committed,
       sum(json_type(payload,'$.target.identifier') IS NOT NULL) AS exposed_target_identifiers
FROM platform_outbox
WHERE project_id='parity-messaging-a' AND audit_event IN (
    'topic.create','topic.update','topic.delete','subscriber.create','subscriber.delete'
)
GROUP BY audit_event ORDER BY audit_event;
