ALTER TABLE platform_identity_emails RENAME TO platform_legacy_identity_emails;

CREATE TABLE platform_identities (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    provider_uid TEXT NOT NULL,
    provider_email TEXT,
    source_sequence INTEGER CHECK (source_sequence > 0),
    response TEXT NOT NULL CHECK (json_type(response) = 'object'),
    metadata TEXT NOT NULL DEFAULT '{}' CHECK (json_type(metadata) = 'object'),
    credentials TEXT CHECK (credentials IS NULL OR json_type(credentials) = 'object'),
    CHECK (
        coalesce(json_extract(response, '$.providerAccessToken'), '') = ''
        AND coalesce(json_extract(response, '$.providerRefreshToken'), '') = ''
        AND coalesce(json_extract(response, '$.providerIdToken'), '') = ''
    ),
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, provider, provider_uid),
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_identities_owner ON platform_identities (project_id, user_id);
CREATE INDEX platform_identities_provider_email ON platform_identities (project_id, lower(provider_email));

CREATE VIEW platform_identity_emails AS
    SELECT project_id, user_id, email FROM platform_legacy_identity_emails
    UNION ALL
    SELECT project_id, user_id, lower(provider_email) AS email FROM platform_identities
    WHERE provider_email IS NOT NULL;
