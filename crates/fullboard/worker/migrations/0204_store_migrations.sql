-- Moving an existing project from the shared D1 into its own store
-- (docs/per-project-storage.md, stage 4). An operator queues a row; the Worker's
-- Cron runs it in bounded steps: drain (the project answers 503 while the
-- routing caches see the migration), copy table by table in rowid order, switch,
-- drain again, then delete the project's D1 rows.
CREATE TABLE platform_store_migrations (
    project_id TEXT PRIMARY KEY REFERENCES platform_projects (id) ON DELETE CASCADE,
    state TEXT NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'draining', 'copying', 'switching', 'cleaning', 'done', 'failed')),
    table_index INTEGER NOT NULL DEFAULT 0,
    cursor_rowid INTEGER NOT NULL DEFAULT 0,
    copied_rows INTEGER NOT NULL DEFAULT 0,
    state_since_ms INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    updated_at_ms INTEGER NOT NULL DEFAULT 0
) STRICT;

-- entry.mjs `migrateStores`: the unfinished migrations, oldest first.
CREATE INDEX platform_store_migrations_open ON platform_store_migrations (updated_at_ms) WHERE state NOT IN ('done', 'failed');

-- project_store.mjs `storeProjects`: projects whose requests answer 503 while
-- they move (the router's set is refreshed once a minute).
CREATE INDEX platform_store_migrations_blocking ON platform_store_migrations (project_id)
WHERE state IN ('draining', 'copying', 'switching');
