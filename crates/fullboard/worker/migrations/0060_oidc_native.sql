CREATE TABLE platform_oidc_jwks (
    url TEXT PRIMARY KEY,
    keys TEXT NOT NULL DEFAULT '[]' CHECK (json_type(keys)='array'),
    expires_at_ms INTEGER NOT NULL DEFAULT 0,
    refresh_after_ms INTEGER NOT NULL,
    lease TEXT NOT NULL
) STRICT;

CREATE INDEX platform_sessions_provider_subject ON platform_sessions
    (project_id, json_extract(response,'$.provider'), json_extract(response,'$.providerUid'), created_at_ms DESC);
