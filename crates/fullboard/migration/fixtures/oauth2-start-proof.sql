-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id,provider,count(*) AS flows,
       sum(user_id IS NULL) AS guest_flows,
       sum(length(state_digest)=64 AND state_digest NOT LIKE '%hello%') AS protected_states,
       sum(expires_at_ms>CAST(unixepoch('subsec')*1000 AS INTEGER)) AS unexpired
FROM platform_oauth2_flows
WHERE project_id IN ('parity-oauth-refresh-a','parity-oauth-refresh-b')
GROUP BY project_id,provider
ORDER BY project_id,provider;
