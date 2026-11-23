SELECT count(*) AS outstanding_flows
FROM platform_oauth2_flows
WHERE project_id IN ('parity-oauth-refresh-a','parity-oauth-refresh-b');

SELECT count(*) AS sessions_created
FROM platform_outbox
WHERE project_id IN ('parity-oauth-refresh-a','parity-oauth-refresh-b')
  AND audit_event='session.create';
