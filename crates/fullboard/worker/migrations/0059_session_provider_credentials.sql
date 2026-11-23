ALTER TABLE platform_sessions ADD COLUMN provider_credentials TEXT
    CHECK (provider_credentials IS NULL OR json_type(provider_credentials)='object');
