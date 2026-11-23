SELECT project_id,user_id,id,provider IS NULL AS provider_from_signed_token,
       length(proof_digest)=64 AS digest_retained,
       expires_at_ms-created_at_ms AS duration_ms,
       consumed_at_ms IS NULL AS never_consumed
FROM platform_oauth2_login_proofs
WHERE project_id='parity-oauth-login-a' AND user_id='legacy-oauth-user'
ORDER BY id;
