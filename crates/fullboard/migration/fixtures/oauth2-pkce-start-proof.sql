SELECT provider,
       count(*) AS pending,
       sum(json_type(sealed_verifier,'$.data')='text'
           AND json_type(sealed_verifier,'$.nonce')='text') AS sealed_verifiers,
       sum(length(state_digest)=64) AS state_digests
FROM platform_oauth2_flows
WHERE project_id='parity-oauth-wire'
GROUP BY provider
ORDER BY provider;
