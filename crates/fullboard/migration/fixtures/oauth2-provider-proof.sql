-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT provider,
       json_extract(metadata,'$.photo') AS photo,
       json_type(credentials,'$.data')='text' AS credentials_sealed
FROM platform_identities
WHERE project_id='parity-oauth-wire' AND provider IN ('auth0','autodesk','instagram','line','reddit','spotify','workos','yandex','zoho')
ORDER BY provider;

SELECT json_extract(payload,'$.provider') AS provider,
       sum(audit_event='session.update') AS renewal_audits,
       sum(coalesce(json_extract(payload,'$.providerAccessToken'),'')<>''
           OR coalesce(json_extract(payload,'$.providerRefreshToken'),'')<>'') AS leaked_credentials
FROM platform_outbox
WHERE project_id IN ('parity-oauth-wire','parity-oauth-oidc-discovery') AND audit_event='session.update'
GROUP BY json_extract(payload,'$.provider') ORDER BY provider;

SELECT project_id, count(*) AS pending_oidc_flows,
       sum(json_type(sealed_oidc_endpoints, '$.data')='text'
           AND instr(sealed_oidc_endpoints, 'discovery.issuer.example.test')=0) AS sealed_bindings
FROM platform_oauth2_flows
WHERE project_id='parity-oauth-oidc-discovery' AND provider='oidc'
GROUP BY project_id;

SELECT project_id, count(*) AS oidc_sessions,
       sum(json_type(provider_credentials, '$.data')='text'
           AND instr(provider_credentials, 'issuer.example.test')=0
           AND json_type(response, '$.oidcBinding') IS NULL) AS sealed_bindings
FROM platform_sessions
WHERE project_id IN ('parity-oauth-wire','parity-oauth-oidc-discovery') AND json_extract(response, '$.provider')='oidc'
GROUP BY project_id ORDER BY project_id;
