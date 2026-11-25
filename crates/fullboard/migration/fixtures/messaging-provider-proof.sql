-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id, count(*) AS providers, min(sequence) AS first_sequence, max(sequence) AS last_sequence
FROM platform_messaging_provider_catalog
WHERE project_id IN ('parity-providers-a','parity-providers-b')
GROUP BY project_id ORDER BY project_id;

SELECT project_id, id, enabled, sequence, revision, apns_bundle, sandbox,
       sealed_credentials IS NULL OR json_type(sealed_credentials,'$.data')='text' AS protected,
       instr(coalesce(sealed_credentials,''),'synthetic-')=0 AS contains_no_plaintext
FROM platform_messaging_provider_catalog
WHERE project_id IN ('parity-providers-a','parity-providers-b')
ORDER BY project_id, sequence;

SELECT project_id, high_water FROM platform_messaging_provider_sequences
WHERE project_id IN ('parity-providers-a','parity-providers-b')
ORDER BY project_id;

SELECT audit_event, count(*) AS events,
       sum(json_type(payload,'$.credentials.apiKey') IS NOT NULL
        OR json_type(payload,'$.credentials.apiSecret') IS NOT NULL
        OR json_type(payload,'$.credentials.authKey') IS NOT NULL
        OR json_type(payload,'$.credentials.authToken') IS NOT NULL
        OR json_type(payload,'$.credentials.password') IS NOT NULL
        OR json_type(payload,'$.credentials.secretKey') IS NOT NULL
        OR json_type(payload,'$.credentials.serviceAccountJSON') IS NOT NULL) AS credentials_leaks
FROM platform_outbox
WHERE project_id='parity-providers-a' AND audit_event IN ('provider.create','provider.update','provider.delete')
GROUP BY audit_event ORDER BY audit_event;
