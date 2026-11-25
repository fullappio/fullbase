-- Prerequisite: apply the full Worker migration set, run the scenario or companion proof that creates these rows, then execute these queries against that local D1 state. Expected values are the comments.
SELECT project_id,user_id,id,
       json_type(provider_credentials,'$.version')='integer'
          AND json_type(provider_credentials,'$.nonce')='text'
          AND json_type(provider_credentials,'$.data')='text' AS sealed,
       instr(provider_credentials,'synthetic-session-provider-')=0
          AND instr(response,'synthetic-session-provider-')=0 AS no_plaintext
FROM platform_sessions
WHERE project_id IN ('parity-session-provider-a','parity-session-provider-b')
ORDER BY project_id,user_id,id;
