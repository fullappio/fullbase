-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id,id,
       json_type(provider_credentials,'$.data')='text' AS sealed,
       coalesce(json_extract(response,'$.providerAccessToken'),'')='' AND
       coalesce(json_extract(response,'$.providerRefreshToken'),'')='' AS masked
FROM platform_sessions
WHERE project_id IN ('parity-oauth-refresh-a','parity-oauth-refresh-b')
ORDER BY project_id,id;

SELECT project_id,json_extract(metadata,'$.photo') AS photo
FROM platform_identities
WHERE project_id IN ('parity-oauth-refresh-a','parity-oauth-refresh-b')
ORDER BY project_id;

SELECT project_id,count(*) AS renewals,
       sum(json_type(payload,'$.providerAccessToken') IS NOT NULL
           OR json_type(payload,'$.providerRefreshToken') IS NOT NULL) AS exposed
FROM platform_outbox
WHERE audit_event='session.update'
  AND project_id IN ('parity-oauth-refresh-a','parity-oauth-refresh-b')
GROUP BY project_id ORDER BY project_id;

SELECT count(*) AS outstanding_reservations
FROM platform_session_refresh
WHERE project_id IN ('parity-oauth-refresh-a','parity-oauth-refresh-b');
