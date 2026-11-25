-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id,user_id,id,provider IS NULL AS provider_from_signed_token,
       length(proof_digest)=64 AS digest_retained,
       expires_at_ms-created_at_ms AS duration_ms,
       consumed_at_ms IS NULL AS never_consumed
FROM platform_oauth2_login_proofs
WHERE project_id='parity-oauth-login-a' AND user_id='legacy-oauth-user'
ORDER BY id;
