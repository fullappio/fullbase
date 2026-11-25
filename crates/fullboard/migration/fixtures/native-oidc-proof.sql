-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT p.id,u.id,u.email,json_extract(u.account_profile,'$.emailVerification') AS verified,
       count(DISTINCT i.id) AS identities,count(DISTINCT s.id) AS sessions
FROM platform_projects p LEFT JOIN platform_users u ON u.project_id=p.id
LEFT JOIN platform_identities i ON (i.project_id,i.user_id)=(u.project_id,u.id)
LEFT JOIN platform_sessions s ON (s.project_id,s.user_id)=(u.project_id,u.id)
WHERE p.id IN ('parity-native-oidc-a','parity-native-oidc-b')
GROUP BY p.id,u.id ORDER BY p.id,u.email;

SELECT u.password_hash IS NULL AS old_password_cleared,
       json_extract(u.account_profile,'$.phone')='' AS old_phone_cleared,
       NOT EXISTS (SELECT 1 FROM platform_sessions s
           WHERE s.project_id=u.project_id AND s.id='native-pre-claim-session') AS old_session_revoked,
       NOT EXISTS (SELECT 1 FROM platform_identities i
           WHERE i.project_id=u.project_id AND i.id='native-stale-identity') AS old_identity_revoked
FROM platform_users u WHERE u.project_id='parity-native-oidc-a' AND u.id='native-claim-account';

SELECT json_extract(i.response,'$.providerUid') AS subject,
       json_type(i.credentials,'$.data')='text' AS sealed,
       json_extract(i.response,'$.providerIdToken')='' AS token_masked,
       json_extract(i.response,'$.providerAccessToken')='' AS access_masked
FROM platform_identities i WHERE i.project_id='parity-native-oidc-a' ORDER BY subject;

SELECT count(*) AS session_audits,
       sum(instr(payload,'synthetic-native-provider-access')<>0
           OR coalesce(json_extract(payload,'$.providerIdToken'),'')<>'') AS clear_credentials
FROM platform_outbox WHERE project_id='parity-native-oidc-a' AND audit_event='session.create';
