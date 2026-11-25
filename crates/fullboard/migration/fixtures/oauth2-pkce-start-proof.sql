-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT provider,
       count(*) AS pending,
       sum(json_type(sealed_verifier,'$.data')='text'
           AND json_type(sealed_verifier,'$.nonce')='text') AS sealed_verifiers,
       sum(length(state_digest)=64) AS state_digests
FROM platform_oauth2_flows
WHERE project_id='parity-oauth-wire'
GROUP BY provider
ORDER BY provider;
