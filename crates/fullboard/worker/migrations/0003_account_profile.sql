ALTER TABLE platform_users ADD COLUMN account_profile TEXT NOT NULL DEFAULT '{}'
    CHECK (json_valid(account_profile) AND json_type(account_profile) = 'object');
