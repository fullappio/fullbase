-- Prerequisite: prepare the campaign state described in the companion proof, then run these evidence queries; expected values are comments, not machine-checked.
SELECT outbox.event, executions.project_id, executions.function_id,
       executions.function_sequence, count(*) AS executions,
       sum(json_extract(executions.response,'$.status')='completed') AS completed,
       sum(json_extract(executions.response,'$.responseStatusCode')=200) AS valid_input
FROM platform_function_executions executions
JOIN platform_outbox outbox ON outbox.id=executions.event_outbox_id
WHERE outbox.project_id='parity-event-a'
GROUP BY outbox.id,executions.project_id,executions.function_id,executions.function_sequence
ORDER BY outbox.id,executions.function_id;

SELECT e.id,e.event,e.dispatched_at, count(origin.outbox_id) AS unsettled
FROM platform_outbox e
LEFT JOIN platform_function_event_origins origin ON origin.outbox_id=e.id
WHERE e.project_id='parity-event-a'
  AND (e.event='users.event.subject.create' OR e.event LIKE 'databases.event-db.%event-row.create')
GROUP BY e.id
ORDER BY e.id;
