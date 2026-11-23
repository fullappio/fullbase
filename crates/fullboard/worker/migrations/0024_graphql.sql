ALTER TABLE platform_projects ADD COLUMN graphql_enabled INTEGER NOT NULL DEFAULT 1 CHECK (graphql_enabled IN (0, 1));
