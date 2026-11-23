CREATE TABLE platform_oauth2_flows (
    project_id TEXT NOT NULL REFERENCES platform_projects(id) ON DELETE CASCADE,
    provider TEXT NOT NULL,
    nonce TEXT NOT NULL,
    state_digest TEXT NOT NULL,
    user_id TEXT,
    provider_revision TEXT NOT NULL,
    callback_uri TEXT NOT NULL,
    scopes TEXT NOT NULL CHECK (json_type(scopes)='array'),
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY(project_id,provider,nonce)
) STRICT;

CREATE INDEX platform_oauth2_flows_expiry ON platform_oauth2_flows(expires_at_ms);
