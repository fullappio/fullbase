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
WHERE project_id='parity-oauth-wire' AND audit_event='session.update'
GROUP BY json_extract(payload,'$.provider') ORDER BY provider;
