-- Prerequisite: prepare the campaign state described in the companion proof, then run these evidence queries; expected values are comments, not machine-checked.
SELECT project_id,function_id,function_sequence,recurring_due_at_ms,
       count(*) AS executions,
       sum(json_extract(response,'$.status')='completed') AS completed
FROM platform_function_executions
WHERE project_id IN ('parity-proxy-a','parity-proxy-b') AND recurring_due_at_ms IS NOT NULL
GROUP BY project_id,function_id,function_sequence,recurring_due_at_ms
ORDER BY recurring_due_at_ms,project_id,function_id;

SELECT project_id,function_id,function_sequence,expression,interval_minutes,cursor_ms
FROM platform_function_schedules
WHERE project_id IN ('parity-proxy-a','parity-proxy-b')
ORDER BY project_id,function_id;
