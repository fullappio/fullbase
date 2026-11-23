ALTER TABLE platform_project_keys ADD COLUMN id TEXT;
ALTER TABLE platform_project_keys ADD COLUMN profile TEXT NOT NULL DEFAULT '{}'
    CHECK (json_valid(profile) AND json_type(profile) = 'object');
ALTER TABLE platform_project_keys ADD COLUMN sealed_secret TEXT;
ALTER TABLE platform_project_keys ADD COLUMN ephemeral INTEGER NOT NULL DEFAULT 0 CHECK (ephemeral IN (0,1));

CREATE UNIQUE INDEX platform_project_keys_ids ON platform_project_keys (id) WHERE id IS NOT NULL;
CREATE INDEX platform_project_keys_ephemeral_expiry ON platform_project_keys (expires_at_ms) WHERE ephemeral=1;
