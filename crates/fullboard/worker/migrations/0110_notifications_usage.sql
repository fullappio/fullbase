-- Console notifications and the local usage store.
--
-- `platform_notifications` mirrors the reference platform collection:
-- `project_id` is the tenant that owns the row (the console project, where the
-- reference keeps notifications in `dbForPlatform`), `target_project_id` is
-- the notification's `projectId` attribute (the project the alert is about),
-- and `resource_type` / `resource_id` name the user or team it is addressed to.
-- The public response is rebuilt from these columns so an imported record keeps
-- the reference model fields without exposing the stored permissions.
--
-- `platform_usage_events` and `platform_usage_gauges` are the local series the
-- usage routes aggregate when a metric is not served from a request table the
-- Worker already writes (`platform_site_logs`, `platform_function_executions`).
-- `dimensions` holds the break-down attributes as a JSON object; rows are
-- written by the usage pipeline, never by the read path.

CREATE TABLE platform_notifications (
    sequence INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    target_project_id TEXT NOT NULL DEFAULT '',
    target_project_sequence TEXT NOT NULL DEFAULT '',
    id TEXT NOT NULL,
    message_id TEXT NOT NULL DEFAULT '',
    recipient_hash TEXT NOT NULL DEFAULT '',
    type TEXT NOT NULL DEFAULT 'info',
    channel TEXT NOT NULL DEFAULT 'console',
    resource_type TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    resource_internal_id TEXT NOT NULL DEFAULT '',
    parent_resource_type TEXT NOT NULL DEFAULT '',
    parent_resource_id TEXT NOT NULL DEFAULT '',
    parent_resource_internal_id TEXT NOT NULL DEFAULT '',
    team_id TEXT NOT NULL DEFAULT '',
    team_internal_id TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL DEFAULT '',
    read INTEGER NOT NULL DEFAULT 0 CHECK (read IN (0, 1)),
    first_seen TEXT,
    last_seen TEXT,
    permissions TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(permissions) AND json_type(permissions) = 'array'),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (project_id, id)
) STRICT;

CREATE INDEX platform_notifications_list
    ON platform_notifications (project_id, channel, resource_type, resource_id, sequence);
CREATE INDEX platform_notifications_unread
    ON platform_notifications (project_id, resource_id, channel, read, sequence);

-- The console notification center dedupes a message per recipient, exactly like
-- the reference `_key_recipient` unique index. Notifications without a stable
-- message id (one-off alerts) are not deduplicated.
CREATE UNIQUE INDEX platform_notifications_message
    ON platform_notifications (project_id, message_id, channel, recipient_hash)
    WHERE message_id <> '';
CREATE INDEX platform_notifications_tracking
    ON platform_notifications (message_id, channel, recipient_hash, target_project_id)
    WHERE message_id <> '';

CREATE TABLE platform_usage_events (
    sequence INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    metric TEXT NOT NULL,
    time_ms INTEGER NOT NULL,
    value REAL NOT NULL,
    dimensions TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(dimensions) AND json_type(dimensions) = 'object')
) STRICT;

CREATE INDEX platform_usage_events_series
    ON platform_usage_events (project_id, metric, time_ms);
CREATE INDEX platform_usage_events_window
    ON platform_usage_events (project_id, time_ms, metric);

CREATE TABLE platform_usage_gauges (
    sequence INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    metric TEXT NOT NULL,
    time_ms INTEGER NOT NULL,
    value REAL NOT NULL,
    dimensions TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(dimensions) AND json_type(dimensions) = 'object')
) STRICT;

CREATE INDEX platform_usage_gauges_series
    ON platform_usage_gauges (project_id, metric, time_ms);
CREATE INDEX platform_usage_gauges_window
    ON platform_usage_gauges (project_id, time_ms, metric);
-- ---------------------------------------------------------------------------
-- Bounded producers
--
-- `usage.rs` is a read path. The reference fills the usage store from its
-- request and messaging workers; here the mutations that already exist in D1
-- append one row each. Every producer is bounded to the row that triggered it
-- (or to one gauge bucket per project and metric), so a bulk import pays one
-- row per imported record and no unbounded scan.
--
-- Storage and user totals are also sampled by `workers/stats.rs` every ten
-- minutes (one point per project and metric when the value changed). The
-- triggers below only make the series visible immediately after a mutation;
-- the scheduled sweep remains the steady-state producer. Console notifications
-- have no local writer: the reference notifications worker and its alert
-- producers are not ported, so `platform_notifications` is populated by import
-- or an external process and served read-only here.

CREATE TRIGGER platform_site_logs_usage AFTER INSERT ON platform_site_logs
BEGIN
    INSERT INTO platform_usage_events (project_id, metric, time_ms, value, dimensions)
    VALUES (
        NEW.project_id,
        'sites.requests',
        NEW.created_at_ms,
        1.0,
        json_object(
            'path', json_extract(NEW.response, '$.requestPath'),
            'method', json_extract(NEW.response, '$.requestMethod'),
            'status', CAST(json_extract(NEW.response, '$.responseStatusCode') AS TEXT),
            'resourceId', NEW.site_id,
            'resourceType', 'sites',
            'service', 'sites'
        )
    );
    INSERT INTO platform_usage_events (project_id, metric, time_ms, value, dimensions)
    VALUES (
        NEW.project_id,
        'network.requests',
        NEW.created_at_ms,
        1.0,
        json_object(
            'path', json_extract(NEW.response, '$.requestPath'),
            'method', json_extract(NEW.response, '$.requestMethod'),
            'status', CAST(json_extract(NEW.response, '$.responseStatusCode') AS TEXT),
            'resourceId', NEW.site_id,
            'resourceType', 'sites',
            'service', 'sites'
        )
    );
END;

CREATE TRIGGER platform_function_executions_usage AFTER INSERT ON platform_function_executions
BEGIN
    INSERT INTO platform_usage_events (project_id, metric, time_ms, value, dimensions)
    VALUES (
        NEW.project_id,
        'executions',
        NEW.created_at_ms,
        1.0,
        json_object(
            'resourceId', NEW.function_id,
            'resourceType', 'functions',
            'service', 'functions',
            'status', json_extract(NEW.response, '$.status')
        )
    );
END;

CREATE TRIGGER platform_messaging_messages_usage_insert
AFTER INSERT ON platform_messaging_messages
WHEN NEW.status IN ('sent', 'failed')
BEGIN
    INSERT INTO platform_usage_events (project_id, metric, time_ms, value, dimensions)
    VALUES (
        NEW.project_id,
        CASE NEW.status WHEN 'sent' THEN 'messages.sent' ELSE 'messages.failed' END,
        CAST(unixepoch(
            CASE WHEN coalesce(NEW.delivered_at, '') <> '' THEN NEW.delivered_at ELSE NEW.updated_at END,
            'subsec'
        ) * 1000 AS INTEGER),
        1.0,
        json_object(
            'providerType', NEW.provider_type,
            'resourceId', NEW.id,
            'resourceType', 'messages',
            'service', 'messaging'
        )
    );
END;

CREATE TRIGGER platform_messaging_messages_usage_update
AFTER UPDATE OF status ON platform_messaging_messages
WHEN NEW.status IN ('sent', 'failed') AND OLD.status <> NEW.status
BEGIN
    INSERT INTO platform_usage_events (project_id, metric, time_ms, value, dimensions)
    VALUES (
        NEW.project_id,
        CASE NEW.status WHEN 'sent' THEN 'messages.sent' ELSE 'messages.failed' END,
        CAST(unixepoch(
            CASE WHEN coalesce(NEW.delivered_at, '') <> '' THEN NEW.delivered_at ELSE NEW.updated_at END,
            'subsec'
        ) * 1000 AS INTEGER),
        1.0,
        json_object(
            'providerType', NEW.provider_type,
            'resourceId', NEW.id,
            'resourceType', 'messages',
            'service', 'messaging'
        )
    );
END;

CREATE TRIGGER platform_users_usage_insert AFTER INSERT ON platform_users
BEGIN
    INSERT INTO platform_usage_gauges (project_id, metric, time_ms, value, dimensions)
    SELECT
        NEW.project_id,
        'users',
        (CAST(unixepoch('subsec') * 1000 AS INTEGER) / 600000) * 600000,
        (SELECT count(*) FROM platform_users WHERE project_id = NEW.project_id),
        '{}'
    WHERE NOT EXISTS (
        SELECT 1 FROM platform_usage_gauges g
        WHERE g.project_id = NEW.project_id AND g.metric = 'users'
          AND g.time_ms = (CAST(unixepoch('subsec') * 1000 AS INTEGER) / 600000) * 600000
    );
    UPDATE platform_usage_gauges
    SET value = (SELECT count(*) FROM platform_users WHERE project_id = NEW.project_id)
    WHERE project_id = NEW.project_id AND metric = 'users'
      AND time_ms = (CAST(unixepoch('subsec') * 1000 AS INTEGER) / 600000) * 600000;
END;

CREATE TRIGGER platform_users_usage_delete AFTER DELETE ON platform_users
BEGIN
    INSERT INTO platform_usage_gauges (project_id, metric, time_ms, value, dimensions)
    SELECT
        OLD.project_id,
        'users',
        (CAST(unixepoch('subsec') * 1000 AS INTEGER) / 600000) * 600000,
        (SELECT count(*) FROM platform_users WHERE project_id = OLD.project_id),
        '{}'
    WHERE NOT EXISTS (
        SELECT 1 FROM platform_usage_gauges g
        WHERE g.project_id = OLD.project_id AND g.metric = 'users'
          AND g.time_ms = (CAST(unixepoch('subsec') * 1000 AS INTEGER) / 600000) * 600000
    );
    UPDATE platform_usage_gauges
    SET value = (SELECT count(*) FROM platform_users WHERE project_id = OLD.project_id)
    WHERE project_id = OLD.project_id AND metric = 'users'
      AND time_ms = (CAST(unixepoch('subsec') * 1000 AS INTEGER) / 600000) * 600000;
END;

CREATE TRIGGER platform_storage_files_usage_insert AFTER INSERT ON platform_storage_files
BEGIN
    INSERT INTO platform_usage_gauges (project_id, metric, time_ms, value, dimensions)
    SELECT
        NEW.project_id,
        'files.storage',
        (CAST(unixepoch('subsec') * 1000 AS INTEGER) / 600000) * 600000,
        (SELECT coalesce(sum(CAST(json_extract(response, '$.sizeActual') AS REAL)), 0)
         FROM platform_storage_files
         WHERE project_id = NEW.project_id AND state = 'ready'),
        '{}'
    WHERE NOT EXISTS (
        SELECT 1 FROM platform_usage_gauges g
        WHERE g.project_id = NEW.project_id AND g.metric = 'files.storage'
          AND g.time_ms = (CAST(unixepoch('subsec') * 1000 AS INTEGER) / 600000) * 600000
    );
    UPDATE platform_usage_gauges
    SET value = (SELECT coalesce(sum(CAST(json_extract(response, '$.sizeActual') AS REAL)), 0)
                 FROM platform_storage_files
                 WHERE project_id = NEW.project_id AND state = 'ready')
    WHERE project_id = NEW.project_id AND metric = 'files.storage'
      AND time_ms = (CAST(unixepoch('subsec') * 1000 AS INTEGER) / 600000) * 600000;
END;

CREATE TRIGGER platform_storage_files_usage_update
AFTER UPDATE OF state, response ON platform_storage_files
BEGIN
    INSERT INTO platform_usage_gauges (project_id, metric, time_ms, value, dimensions)
    SELECT
        NEW.project_id,
        'files.storage',
        (CAST(unixepoch('subsec') * 1000 AS INTEGER) / 600000) * 600000,
        (SELECT coalesce(sum(CAST(json_extract(response, '$.sizeActual') AS REAL)), 0)
         FROM platform_storage_files
         WHERE project_id = NEW.project_id AND state = 'ready'),
        '{}'
    WHERE NOT EXISTS (
        SELECT 1 FROM platform_usage_gauges g
        WHERE g.project_id = NEW.project_id AND g.metric = 'files.storage'
          AND g.time_ms = (CAST(unixepoch('subsec') * 1000 AS INTEGER) / 600000) * 600000
    );
    UPDATE platform_usage_gauges
    SET value = (SELECT coalesce(sum(CAST(json_extract(response, '$.sizeActual') AS REAL)), 0)
                 FROM platform_storage_files
                 WHERE project_id = NEW.project_id AND state = 'ready')
    WHERE project_id = NEW.project_id AND metric = 'files.storage'
      AND time_ms = (CAST(unixepoch('subsec') * 1000 AS INTEGER) / 600000) * 600000;
END;

CREATE TRIGGER platform_storage_files_usage_delete AFTER DELETE ON platform_storage_files
BEGIN
    INSERT INTO platform_usage_gauges (project_id, metric, time_ms, value, dimensions)
    SELECT
        OLD.project_id,
        'files.storage',
        (CAST(unixepoch('subsec') * 1000 AS INTEGER) / 600000) * 600000,
        (SELECT coalesce(sum(CAST(json_extract(response, '$.sizeActual') AS REAL)), 0)
         FROM platform_storage_files
         WHERE project_id = OLD.project_id AND state = 'ready'),
        '{}'
    WHERE NOT EXISTS (
        SELECT 1 FROM platform_usage_gauges g
        WHERE g.project_id = OLD.project_id AND g.metric = 'files.storage'
          AND g.time_ms = (CAST(unixepoch('subsec') * 1000 AS INTEGER) / 600000) * 600000
    );
    UPDATE platform_usage_gauges
    SET value = (SELECT coalesce(sum(CAST(json_extract(response, '$.sizeActual') AS REAL)), 0)
                 FROM platform_storage_files
                 WHERE project_id = OLD.project_id AND state = 'ready')
    WHERE project_id = OLD.project_id AND metric = 'files.storage'
      AND time_ms = (CAST(unixepoch('subsec') * 1000 AS INTEGER) / 600000) * 600000;
END;
