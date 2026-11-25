-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id, id, sequence, provider_type, status,
       json_array_length(topics) AS topics, json_array_length(users) AS users,
       json_array_length(targets) AS targets, scheduled_at_ms, dispatch_due_at_ms,
       schedule_id, schedule_internal_id, delivered_at, delivered_total,
       json_type(data,'$.image.url')='text' AS has_image_capability,
       json_type(data,'$.data.object')='object' AS retains_nested_object
FROM platform_messaging_messages
WHERE project_id IN ('parity-messaging-a','parity-messaging-b')
ORDER BY project_id,sequence;

SELECT project_id, high_water FROM platform_messaging_message_sequences
WHERE project_id IN ('parity-messaging-a','parity-messaging-b')
ORDER BY project_id;
