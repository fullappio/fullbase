-- VCS integration state, kept in the platform database and scoped per project.
--
-- The reference stores installations, repositories and VCS comment locks in the
-- platform collections. D1 keeps the same facts in dedicated tables: one
-- installation per provider/project pair, the repository links that point a
-- project resource at a provider repository, the detections the console shows,
-- the one-time state/receipt claims of the OAuth callbacks and the durable
-- webhook jobs a delivery fans out to.

CREATE TABLE platform_vcs_installations (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    provider TEXT NOT NULL,
    provider_installation_id TEXT NOT NULL,
    organization TEXT NOT NULL DEFAULT '',
    personal INTEGER NOT NULL DEFAULT 0 CHECK (personal IN (0, 1)),
    -- Sealed by the project-scoped secret helper; never returned by an endpoint.
    access_token TEXT NOT NULL DEFAULT '',
    refresh_token TEXT NOT NULL DEFAULT '',
    access_token_expiry_ms INTEGER,
    review_new_repositories INTEGER NOT NULL DEFAULT 0 CHECK (review_new_repositories IN (0, 1)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, provider, provider_installation_id)
) STRICT;

CREATE INDEX platform_vcs_installations_provider
    ON platform_vcs_installations (project_id, provider);
CREATE INDEX platform_vcs_installations_organization
    ON platform_vcs_installations (project_id, organization);
CREATE INDEX platform_vcs_installations_external
    ON platform_vcs_installations (provider, provider_installation_id);

CREATE TABLE platform_vcs_repositories (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    installation_id TEXT NOT NULL,
    provider_repository_id TEXT NOT NULL,
    resource_type TEXT NOT NULL CHECK (resource_type IN ('function', 'site', 'reviews')),
    resource_id TEXT NOT NULL,
    provider_pull_request_ids TEXT NOT NULL DEFAULT '[]'
        CHECK (json_valid(provider_pull_request_ids) AND json_type(provider_pull_request_ids) = 'array'),
    strength TEXT NOT NULL DEFAULT 'normal',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id),
    FOREIGN KEY (project_id, installation_id)
        REFERENCES platform_vcs_installations (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_vcs_repositories_installation
    ON platform_vcs_repositories (project_id, installation_id);
CREATE INDEX platform_vcs_repositories_provider_repository
    ON platform_vcs_repositories (provider_repository_id, installation_id);
CREATE INDEX platform_vcs_repositories_resource
    ON platform_vcs_repositories (project_id, resource_type, resource_id);

CREATE TABLE platform_vcs_detections (
    project_id TEXT NOT NULL,
    installation_id TEXT NOT NULL,
    provider_repository_id TEXT NOT NULL,
    type TEXT NOT NULL CHECK (type IN ('runtime', 'framework')),
    root_directory TEXT NOT NULL DEFAULT '',
    response TEXT NOT NULL CHECK (json_valid(response)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, installation_id, provider_repository_id, type, root_directory),
    FOREIGN KEY (project_id, installation_id)
        REFERENCES platform_vcs_installations (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_vcs_detections_repository
    ON platform_vcs_detections (project_id, provider_repository_id);

-- PKCE verifier of an authorization started by /authorize. The verifier never
-- travels to the provider; only its S256 challenge does, and the callback
-- redeems it once when exchanging the code.
CREATE TABLE platform_vcs_pkce (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    nonce TEXT NOT NULL,
    provider TEXT NOT NULL,
    verifier TEXT NOT NULL,
    created_at TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, nonce, provider)
) STRICT;

CREATE INDEX platform_vcs_pkce_expiry ON platform_vcs_pkce (expires_at_ms);

-- One row per consumed OAuth state or installation receipt, so a replayed
-- callback cannot attach an installation twice.
CREATE TABLE platform_vcs_state_locks (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    lock_key TEXT NOT NULL,
    -- Identifies the attempt that inserted the row. Installation writes are
    -- gated on this value, so a replayed lock never re-runs the work.
    claim TEXT NOT NULL,
    created_at TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, lock_key)
) STRICT;

CREATE INDEX platform_vcs_state_locks_expiry ON platform_vcs_state_locks (expires_at_ms);

-- Durable webhook work. A delivery is recorded before it is answered, so a
-- consumer that is not deployed yet never loses the event: the scheduler or a
-- later worker drains `pending` rows. Each linked resource gets its own row.
CREATE TABLE platform_vcs_jobs (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    provider TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('webhook', 'build', 'installation')),
    event TEXT NOT NULL DEFAULT '',
    delivery_id TEXT NOT NULL DEFAULT '',
    installation_id TEXT NOT NULL DEFAULT '',
    provider_repository_id TEXT NOT NULL DEFAULT '',
    resource_type TEXT NOT NULL DEFAULT '',
    resource_id TEXT NOT NULL DEFAULT '',
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'processing', 'done', 'failed')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    available_at_ms INTEGER NOT NULL DEFAULT 0,
    -- Consumer lease. A crashed consumer is reclaimed after the lease expires.
    lease TEXT NOT NULL DEFAULT '',
    lease_until_ms INTEGER NOT NULL DEFAULT 0,
    last_error TEXT NOT NULL DEFAULT '',
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    finished_at_ms INTEGER,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
) STRICT;

CREATE INDEX platform_vcs_jobs_pending
    ON platform_vcs_jobs (status, available_at_ms, project_id, id);
CREATE INDEX platform_vcs_jobs_lease
    ON platform_vcs_jobs (status, lease_until_ms);
CREATE INDEX platform_vcs_jobs_terminal
    ON platform_vcs_jobs (status, finished_at_ms)
    WHERE finished_at_ms IS NOT NULL;
CREATE UNIQUE INDEX platform_vcs_jobs_delivery
    ON platform_vcs_jobs (project_id, provider, delivery_id, kind, resource_type, resource_id)
    WHERE delivery_id <> '';

-- VCS events reach the platform outbox like every other audited mutation.
CREATE INDEX platform_vcs_installations_created
    ON platform_vcs_installations (project_id, created_at, id);