-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id,provider,provider_uid,
       json_type(credentials,'$.data')='text' AS sealed,
       json_extract(response,'$.providerAccessToken')='' AND
       json_extract(response,'$.providerRefreshToken')='' AS redacted
FROM platform_identities
WHERE project_id IN ('parity-oauth-login-a','parity-oauth-login-b')
ORDER BY project_id;

SELECT project_id,
       sum(json_type(provider_credentials,'$.data')='text') AS sealed_sessions,
       sum(factors=2 AND coalesce(json_extract(response,'$.providerAccessToken'),'')=''
                     AND coalesce(json_extract(response,'$.providerRefreshToken'),'')='') AS redacted_sessions
FROM platform_sessions
WHERE project_id IN ('parity-oauth-login-a','parity-oauth-login-b')
GROUP BY project_id ORDER BY project_id;

SELECT project_id,audit_event,count(*) AS events,
       sum(coalesce(json_extract(payload,'$.secret'),'')<>''
           OR coalesce(json_extract(payload,'$.providerAccessToken'),'')<>''
           OR coalesce(json_extract(payload,'$.providerRefreshToken'),'')<>'') AS clear_credentials
FROM platform_outbox
WHERE project_id IN ('parity-oauth-login-a','parity-oauth-login-b')
  AND audit_event IN ('session.create','token.create')
GROUP BY project_id,audit_event ORDER BY project_id,audit_event;

SELECT (SELECT count(*) FROM platform_oauth2_flows
         WHERE project_id IN ('parity-oauth-login-a','parity-oauth-login-b')) AS outstanding_flows,
       (SELECT count(*) FROM platform_oauth2_login_proofs
         WHERE consumed_at_ms IS NULL AND project_id IN ('parity-oauth-login-a','parity-oauth-login-b')) AS reusable_proofs;
