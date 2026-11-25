-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT l.project_id,l.id,l.source_sequence,l.topic_sequence,l.delivery_sequence,l.message_id,l.message_sequence,
       l.payload,l.created_at,l.updated_at,l.created_at_ms,
       t.sequence IS NOT NULL AS matches_topic_instance
FROM platform_messaging_push_ledger l
LEFT JOIN platform_messaging_topics t
  ON (l.project_id,l.topic_id,l.topic_sequence)=(t.project_id,t.id,t.sequence)
WHERE l.project_id IN ('parity-messaging-a','parity-messaging-b')
ORDER BY l.project_id,l.source_sequence;

SELECT project_id,id,sequence,delivery_sequence
FROM platform_messaging_topics
WHERE project_id IN ('parity-messaging-a','parity-messaging-b') AND id='seed'
ORDER BY project_id;

SELECT count(*) AS publications_from_import
FROM platform_messaging_mqtt_publications
WHERE project_id IN ('parity-messaging-a','parity-messaging-b');
