-- Monitors and the alerts they raise, per project.
--
-- A monitor stores the reference model of `monitors`: the metric it watches,
-- how it compares a threshold, the resource scope, its notification roles, and
-- the state of its last evaluation. An alert is the reference `monitorAlerts`
-- document: the monitor's fields frozen when it fired, the latest and peak
-- reading, how often the team was told, and its acknowledgement. Resolved
-- alerts are kept when their monitor is deleted, as the reference does.
--
-- `sequence` is the per-project `$sequence` the reference database assigns from
-- a project-wide counter; the triggers below allocate it for writers that do
-- not import one.
--
-- `platform_monitor_usage_metrics` is the D1 series the monitor usage routes
-- aggregate. A writer records each reading with the metric name, the resource
-- it belongs to ('' or 'project' for project-wide usage), its kind and the time
-- it was sampled. Absent rows answer with an empty series, never a zero.

CREATE TABLE platform_monitors (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence INTEGER CHECK (sequence > 0),
    name TEXT NOT NULL,
    team_id TEXT NOT NULL DEFAULT '',
    type TEXT NOT NULL CHECK (type IN ('usage', 'http', 'dns', 'tcp', 'smtp')),
    resource_type TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    metric TEXT NOT NULL DEFAULT '',
    comparator TEXT NOT NULL DEFAULT '' CHECK (
        comparator IN ('', 'greaterThan', 'greaterThanEqual', 'lessThan', 'lessThanEqual')
    ),
    threshold REAL NOT NULL DEFAULT 0,
    window_seconds INTEGER NOT NULL DEFAULT 3600 CHECK (window_seconds >= 0),
    interval_seconds INTEGER NOT NULL DEFAULT 0 CHECK (interval_seconds >= 0),
    timeout_seconds INTEGER NOT NULL DEFAULT 0 CHECK (timeout_seconds >= 0),
    cooldown_seconds INTEGER NOT NULL CHECK (cooldown_seconds BETWEEN 300 AND 2592000),
    notify TEXT NOT NULL DEFAULT '["owner"]' CHECK (json_valid(notify) AND json_type(notify) = 'array'),
    severity TEXT NOT NULL DEFAULT 'warning' CHECK (severity IN ('info', 'warning', 'error', 'critical')),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    status TEXT NOT NULL DEFAULT 'ok' CHECK (status IN ('ok', 'firing')),
    value REAL,
    alert_id TEXT NOT NULL DEFAULT '',
    evaluated_at TEXT,
    triggered_at TEXT,
    rules TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(rules) AND json_type(rules) = 'array'),
    url TEXT NOT NULL DEFAULT '',
    http_method TEXT NOT NULL DEFAULT '',
    headers TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(headers) AND json_type(headers) = 'object'),
    body TEXT NOT NULL DEFAULT '',
    status_codes TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(status_codes) AND json_type(status_codes) = 'array'),
    certificate_days INTEGER NOT NULL DEFAULT 0 CHECK (certificate_days >= 0),
    domain TEXT NOT NULL DEFAULT '',
    record TEXT NOT NULL DEFAULT '',
    resolver TEXT NOT NULL DEFAULT '',
    answer TEXT NOT NULL DEFAULT '',
    host TEXT NOT NULL DEFAULT '',
    port INTEGER NOT NULL DEFAULT 0 CHECK (port BETWEEN 0 AND 65535),
    tls_mode TEXT NOT NULL DEFAULT '',
    result TEXT,
    latency INTEGER,
    code INTEGER,
    certificate_expires_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, sequence)
) STRICT;

CREATE INDEX platform_monitors_order ON platform_monitors (project_id, sequence);
CREATE INDEX platform_monitors_type ON platform_monitors (project_id, type, status);
CREATE INDEX platform_monitors_resource ON platform_monitors (project_id, resource_type, resource_id);

CREATE TABLE platform_monitor_alerts (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence INTEGER CHECK (sequence > 0),
    monitor_id TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    team_id TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'firing' CHECK (status IN ('firing', 'resolved')),
    type TEXT NOT NULL,
    resource_type TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    metric TEXT NOT NULL,
    comparator TEXT NOT NULL DEFAULT '' CHECK (
        comparator IN ('', 'greaterThan', 'greaterThanEqual', 'lessThan', 'lessThanEqual')
    ),
    threshold REAL NOT NULL DEFAULT 0,
    value REAL NOT NULL DEFAULT 0,
    peak REAL NOT NULL DEFAULT 0,
    result TEXT,
    notifications INTEGER NOT NULL DEFAULT 0 CHECK (notifications >= 0),
    rules TEXT NOT NULL CHECK (json_valid(rules) AND json_type(rules) = 'array'),
    severity TEXT NOT NULL DEFAULT 'warning' CHECK (severity IN ('info', 'warning', 'error', 'critical')),
    resolved_at TEXT,
    acknowledged_at TEXT,
    acknowledged_by TEXT NOT NULL DEFAULT '',
    acknowledged_by_name TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, sequence)
) STRICT;

CREATE INDEX platform_monitor_alerts_order ON platform_monitor_alerts (project_id, sequence);
CREATE INDEX platform_monitor_alerts_status ON platform_monitor_alerts (project_id, status, sequence);
CREATE INDEX platform_monitor_alerts_monitor ON platform_monitor_alerts (project_id, monitor_id, sequence);

CREATE TABLE platform_monitor_sequences (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('monitor', 'alert')),
    high_water INTEGER NOT NULL CHECK (high_water > 0),
    PRIMARY KEY (project_id, kind)
) STRICT;

CREATE TRIGGER platform_monitors_allocate_sequence AFTER INSERT ON platform_monitors
BEGIN
    INSERT INTO platform_monitor_sequences (project_id, kind, high_water)
    VALUES (NEW.project_id, 'monitor', coalesce(NEW.sequence, 1))
    ON CONFLICT (project_id, kind) DO UPDATE SET high_water =
        CASE WHEN NEW.sequence IS NULL THEN high_water + 1
             ELSE max(high_water, excluded.high_water) END;
    UPDATE platform_monitors SET sequence = (
        SELECT high_water FROM platform_monitor_sequences
        WHERE project_id = NEW.project_id AND kind = 'monitor'
    ) WHERE rowid = NEW.rowid AND NEW.sequence IS NULL;
END;

CREATE TRIGGER platform_monitor_alerts_allocate_sequence AFTER INSERT ON platform_monitor_alerts
BEGIN
    INSERT INTO platform_monitor_sequences (project_id, kind, high_water)
    VALUES (NEW.project_id, 'alert', coalesce(NEW.sequence, 1))
    ON CONFLICT (project_id, kind) DO UPDATE SET high_water =
        CASE WHEN NEW.sequence IS NULL THEN high_water + 1
             ELSE max(high_water, excluded.high_water) END;
    UPDATE platform_monitor_alerts SET sequence = (
        SELECT high_water FROM platform_monitor_sequences
        WHERE project_id = NEW.project_id AND kind = 'alert'
    ) WHERE rowid = NEW.rowid AND NEW.sequence IS NULL;
END;

-- Full-text search over the fields the reference monitor and alert `search`
-- index is built from: the IDs, names, metrics and resources.
CREATE VIRTUAL TABLE platform_monitor_search USING fts5(
    terms,
    tokenize = 'unicode61 remove_diacritics 2'
);

CREATE VIEW platform_monitor_search_terms AS
SELECT rowid, id || ' ' || name || ' ' || metric || ' ' ||
       resource_type || ' ' || resource_id AS terms
FROM platform_monitors;

INSERT INTO platform_monitor_search (rowid, terms)
SELECT rowid, terms FROM platform_monitor_search_terms;

CREATE TRIGGER platform_monitor_search_insert AFTER INSERT ON platform_monitors
BEGIN
    INSERT INTO platform_monitor_search (rowid, terms)
    SELECT rowid, terms FROM platform_monitor_search_terms WHERE rowid = NEW.rowid;
END;

CREATE TRIGGER platform_monitor_search_update
AFTER UPDATE OF id, name, metric, resource_type, resource_id ON platform_monitors
BEGIN
    UPDATE platform_monitor_search
    SET terms = (SELECT terms FROM platform_monitor_search_terms WHERE rowid = NEW.rowid)
    WHERE rowid = NEW.rowid;
END;

CREATE TRIGGER platform_monitor_search_delete AFTER DELETE ON platform_monitors
BEGIN
    DELETE FROM platform_monitor_search WHERE rowid = OLD.rowid;
END;

CREATE VIRTUAL TABLE platform_monitor_alert_search USING fts5(
    terms,
    tokenize = 'unicode61 remove_diacritics 2'
);

CREATE VIEW platform_monitor_alert_search_terms AS
SELECT rowid, id || ' ' || monitor_id || ' ' || name || ' ' || metric || ' ' ||
       resource_type || ' ' || resource_id AS terms
FROM platform_monitor_alerts;

INSERT INTO platform_monitor_alert_search (rowid, terms)
SELECT rowid, terms FROM platform_monitor_alert_search_terms;

CREATE TRIGGER platform_monitor_alert_search_insert AFTER INSERT ON platform_monitor_alerts
BEGIN
    INSERT INTO platform_monitor_alert_search (rowid, terms)
    SELECT rowid, terms FROM platform_monitor_alert_search_terms WHERE rowid = NEW.rowid;
END;

CREATE TRIGGER platform_monitor_alert_search_update
AFTER UPDATE OF id, monitor_id, name, metric, resource_type, resource_id ON platform_monitor_alerts
BEGIN
    UPDATE platform_monitor_alert_search
    SET terms = (SELECT terms FROM platform_monitor_alert_search_terms WHERE rowid = NEW.rowid)
    WHERE rowid = NEW.rowid;
END;

CREATE TRIGGER platform_monitor_alert_search_delete AFTER DELETE ON platform_monitor_alerts
BEGIN
    DELETE FROM platform_monitor_alert_search WHERE rowid = OLD.rowid;
END;

CREATE TABLE platform_monitor_usage_metrics (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    metric TEXT NOT NULL,
    resource_type TEXT NOT NULL DEFAULT '',
    resource_id TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL CHECK (kind IN ('counter', 'gauge')),
    time_ms INTEGER NOT NULL,
    value REAL NOT NULL,
    PRIMARY KEY (project_id, metric, resource_type, resource_id, time_ms)
) STRICT;

CREATE INDEX platform_monitor_usage_metrics_time ON platform_monitor_usage_metrics (project_id, time_ms);

-- The last check a probe runner recorded for a probe monitor. The scheduled
-- evaluator reads it; a probe type without a fresh row here is not evaluated,
-- so a missing runner never turns into an invented result. `result` is `ok`
-- when the check passed, and any other reference probe result otherwise.
CREATE TABLE platform_monitor_probe_signals (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    monitor_id TEXT NOT NULL,
    checked_at_ms INTEGER NOT NULL,
    result TEXT NOT NULL,
    latency_ms INTEGER,
    code INTEGER,
    certificate_expires_at TEXT,
    PRIMARY KEY (project_id, monitor_id, checked_at_ms)
) STRICT;

CREATE INDEX platform_monitor_probe_signals_latest
    ON platform_monitor_probe_signals (project_id, monitor_id, checked_at_ms DESC);
