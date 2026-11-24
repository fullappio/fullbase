-- Minimal local schema for operations-proof.mjs.
--
-- The proof drives the operational CLI, not the migration DDL. Keeping its
-- schema in the fixture makes the proof independent from the migration files,
-- which are edited concurrently on this branch. Columns and tables mirror the
-- ones the commands read or write; constraints, triggers and indexes are left
-- out because the proof seeds every row explicitly and asserts command
-- behavior, not migration behavior.

CREATE TABLE platform_projects (
    id TEXT PRIMARY KEY NOT NULL,
    rest_enabled INTEGER NOT NULL DEFAULT 1,
    locale_enabled INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE platform_users (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    password_reset_required INTEGER NOT NULL,
    minimum_factors INTEGER NOT NULL,
    prefs TEXT NOT NULL,
    account_profile TEXT NOT NULL DEFAULT '{}',
    PRIMARY KEY (project_id, id)
);

CREATE TABLE platform_teams (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    name TEXT NOT NULL,
    prefs TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
);

CREATE TABLE platform_sessions (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    id TEXT NOT NULL,
    secret_digest TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    factors INTEGER NOT NULL,
    PRIMARY KEY (project_id, user_id, id)
);

CREATE TABLE platform_session_refresh (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    nonce TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, user_id, session_id)
);

CREATE TABLE platform_file_tokens (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    bucket_id TEXT NOT NULL,
    file_id TEXT NOT NULL,
    object_key TEXT,
    resource_internal_id TEXT NOT NULL,
    issued_at INTEGER NOT NULL,
    expires_at_ms INTEGER,
    response TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
);

CREATE TABLE platform_account_tokens (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    id TEXT NOT NULL,
    kind TEXT NOT NULL,
    proof_digest TEXT NOT NULL,
    destination TEXT,
    expires_at_ms INTEGER NOT NULL,
    response TEXT NOT NULL,
    PRIMARY KEY (project_id, user_id, id)
);

CREATE TABLE platform_mfa_challenges (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    id TEXT NOT NULL,
    factor TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, user_id, id)
);

CREATE TABLE platform_passkey_challenges (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    user_id TEXT,
    configuration TEXT NOT NULL,
    challenge TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, id)
);

CREATE TABLE platform_passkey_tokens (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    id TEXT NOT NULL,
    proof_digest TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, user_id, id)
);

CREATE TABLE platform_oauth2_flows (
    project_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    nonce TEXT NOT NULL,
    state_digest TEXT NOT NULL,
    provider_revision TEXT NOT NULL,
    callback_uri TEXT NOT NULL,
    scopes TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, provider, nonce)
);

CREATE TABLE platform_database_catalog (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    type TEXT NOT NULL,
    response TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
);

CREATE TABLE platform_collection_catalog (
    project_id TEXT NOT NULL,
    database_id TEXT NOT NULL,
    id TEXT NOT NULL,
    response TEXT NOT NULL,
    PRIMARY KEY (project_id, database_id, id)
);

CREATE TABLE platform_data_records (
    project_id TEXT NOT NULL,
    database_id TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    id TEXT NOT NULL,
    response TEXT NOT NULL,
    PRIMARY KEY (project_id, database_id, collection_id, id)
);

CREATE TABLE platform_storage_buckets (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    generation TEXT NOT NULL,
    response TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
);

CREATE TABLE platform_storage_files (
    project_id TEXT NOT NULL,
    bucket_id TEXT NOT NULL,
    bucket_generation TEXT NOT NULL,
    id TEXT NOT NULL,
    object_key TEXT NOT NULL,
    state TEXT NOT NULL,
    reserved_until_ms INTEGER NOT NULL,
    response TEXT NOT NULL,
    PRIMARY KEY (project_id, bucket_id, id)
);

CREATE TABLE platform_storage_gc (
    object_key TEXT PRIMARY KEY NOT NULL,
    remove_after_ms INTEGER NOT NULL
);

CREATE TABLE platform_storage_upload_gc (
    object_key TEXT NOT NULL,
    upload_id TEXT NOT NULL,
    PRIMARY KEY (object_key, upload_id)
);

CREATE TABLE platform_compute_resources (
    project_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    source_sequence TEXT NOT NULL,
    active_deployment_id TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (project_id, kind, id)
);

CREATE TABLE platform_compute_deployments (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    resource_kind TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    resource_sequence TEXT NOT NULL,
    source_sequence TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    status TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
);

CREATE TABLE platform_compute_uploads (
    project_id TEXT NOT NULL,
    deployment_id TEXT NOT NULL,
    source_size INTEGER NOT NULL,
    parts INTEGER NOT NULL,
    received INTEGER NOT NULL DEFAULT 0,
    options TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, deployment_id)
);

CREATE TABLE platform_compute_upload_parts (
    project_id TEXT NOT NULL,
    deployment_id TEXT NOT NULL,
    number INTEGER NOT NULL,
    object_key TEXT NOT NULL,
    PRIMARY KEY (project_id, deployment_id, number)
);

CREATE TABLE platform_compute_archive_parts (
    object_key TEXT PRIMARY KEY NOT NULL
);

CREATE TABLE platform_messaging_messages (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    sequence INTEGER,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    provider_type TEXT NOT NULL,
    status TEXT NOT NULL,
    data TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
);

CREATE TABLE platform_messaging_topics (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    sequence INTEGER,
    name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
);

CREATE TABLE platform_outbox (
    id INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL,
    actor_id TEXT NOT NULL,
    event TEXT NOT NULL,
    audit_event TEXT NOT NULL,
    audit_resource TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at TEXT NOT NULL,
    dispatched_at TEXT
);

CREATE TABLE platform_event_log (
    outbox_id INTEGER PRIMARY KEY,
    received_at TEXT NOT NULL
);

CREATE TABLE platform_function_event_payloads (
    outbox_id INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL,
    name TEXT NOT NULL,
    body TEXT NOT NULL
);

CREATE TABLE platform_function_executions (
    project_id TEXT NOT NULL,
    function_id TEXT NOT NULL,
    function_sequence TEXT NOT NULL,
    id TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    source_order INTEGER NOT NULL,
    response TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
);

CREATE TABLE platform_function_jobs (
    project_id TEXT NOT NULL,
    execution_id TEXT NOT NULL,
    due_at_ms INTEGER NOT NULL,
    input_digest TEXT NOT NULL,
    actor_id TEXT NOT NULL,
    started_at_ms INTEGER,
    PRIMARY KEY (project_id, execution_id)
);

CREATE TABLE platform_function_input_gc (
    project_id TEXT NOT NULL,
    execution_id TEXT NOT NULL,
    due_at_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (project_id, execution_id)
);

CREATE TABLE platform_webhooks (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    sequence INTEGER NOT NULL,
    name TEXT NOT NULL,
    url TEXT NOT NULL,
    events TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    secret TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
);

CREATE TABLE platform_webhook_deliveries (
    id INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL,
    webhook_id TEXT NOT NULL,
    outbox_id INTEGER NOT NULL,
    event TEXT NOT NULL,
    payload TEXT NOT NULL,
    actor_id TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'pending',
    attempts INTEGER NOT NULL DEFAULT 0,
    response_status INTEGER,
    error TEXT NOT NULL DEFAULT '',
    next_attempt_at_ms INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    delivered_at_ms INTEGER,
    UNIQUE (outbox_id, webhook_id)
);

CREATE TABLE platform_vcs_jobs (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    provider TEXT NOT NULL,
    kind TEXT NOT NULL,
    event TEXT NOT NULL DEFAULT '',
    delivery_id TEXT NOT NULL DEFAULT '',
    installation_id TEXT NOT NULL DEFAULT '',
    provider_repository_id TEXT NOT NULL DEFAULT '',
    resource_type TEXT NOT NULL DEFAULT '',
    resource_id TEXT NOT NULL DEFAULT '',
    payload TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    attempts INTEGER NOT NULL DEFAULT 0,
    available_at_ms INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
);

CREATE TABLE platform_usage_events (
    sequence INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL,
    metric TEXT NOT NULL,
    time_ms INTEGER NOT NULL,
    value REAL NOT NULL,
    dimensions TEXT NOT NULL DEFAULT '{}'
);

CREATE TABLE platform_usage_gauges (
    sequence INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL,
    metric TEXT NOT NULL,
    time_ms INTEGER NOT NULL,
    value REAL NOT NULL,
    dimensions TEXT NOT NULL DEFAULT '{}'
);

INSERT INTO platform_projects (id) VALUES ('console');

CREATE TABLE platform_worker_jobs (
    name TEXT PRIMARY KEY NOT NULL,
    last_started_ms INTEGER NOT NULL,
    last_finished_ms INTEGER NOT NULL,
    last_success_ms INTEGER,
    runs INTEGER NOT NULL DEFAULT 0,
    failures INTEGER NOT NULL DEFAULT 0,
    observed INTEGER NOT NULL DEFAULT 0,
    cursor TEXT NOT NULL DEFAULT '',
    last_error TEXT
);