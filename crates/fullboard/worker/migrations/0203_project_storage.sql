-- Per-project storage (docs/per-project-storage.md): `store` projects keep
-- their project-scoped tables in their own `ProjectStore` Durable Object; the
-- shared row stays here for organization listings and routing.
ALTER TABLE platform_projects ADD COLUMN storage TEXT NOT NULL DEFAULT 'd1' CHECK (storage IN ('d1', 'store'));

-- entry.mjs `storeProjects`: the set of store projects, read once a minute per isolate.
CREATE INDEX platform_projects_storage ON platform_projects (storage) WHERE storage = 'store';
