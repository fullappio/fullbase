-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id, id, sequence, revision, status, scheduled_at_ms, dispatch_due_at_ms,
       json_array_length(data,'$.attachments') AS attachments,
       json_type(data,'$.image.url')='text' AS signed_image
FROM platform_messaging_messages
WHERE project_id IN ('parity-messaging-a','parity-messaging-b')
ORDER BY project_id, sequence;

SELECT audit_event, count(*) AS events,
       sum(json_type(payload,'$.data.image.url') IS NOT NULL) AS image_capabilities_exposed
FROM platform_outbox
WHERE project_id='parity-messaging-a' AND audit_event IN ('message.create','message.update','message.delete')
GROUP BY audit_event ORDER BY audit_event;
