CREATE TABLE platform_function_event_origins (
    outbox_id INTEGER PRIMARY KEY REFERENCES platform_outbox(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES platform_projects(id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_function_event_origins_project ON platform_function_event_origins(project_id);

CREATE TRIGGER platform_function_event_origin_inserted AFTER INSERT ON platform_outbox
WHEN NEW.project_id<>'console' AND NEW.event<>'' AND NEW.event NOT LIKE 'functions.%'
BEGIN
    INSERT INTO platform_function_event_origins(outbox_id,project_id)
    SELECT NEW.id,id FROM platform_projects WHERE id=NEW.project_id;
END;

CREATE TRIGGER platform_function_event_origin_settled AFTER UPDATE OF dispatched_at ON platform_outbox
WHEN NEW.dispatched_at IS NOT NULL
BEGIN
    DELETE FROM platform_function_event_origins WHERE outbox_id=NEW.id;
END;

CREATE TABLE platform_function_event_payloads (
    outbox_id INTEGER PRIMARY KEY REFERENCES platform_outbox(id) ON DELETE RESTRICT,
    project_id TEXT NOT NULL REFERENCES platform_projects(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    body TEXT NOT NULL CHECK (json_valid(body) AND json_type(body)='object')
) STRICT;

ALTER TABLE platform_function_executions ADD COLUMN event_outbox_id INTEGER
    REFERENCES platform_outbox(id) ON DELETE SET NULL;
CREATE UNIQUE INDEX platform_function_event_execution
    ON platform_function_executions(event_outbox_id,project_id,function_id,function_sequence)
    WHERE event_outbox_id IS NOT NULL;

ALTER TABLE platform_function_jobs ADD COLUMN event_outbox_id INTEGER
    REFERENCES platform_function_event_payloads(outbox_id) ON DELETE CASCADE;
CREATE INDEX platform_function_event_jobs ON platform_function_jobs(event_outbox_id)
    WHERE event_outbox_id IS NOT NULL;

DROP TRIGGER platform_function_jobs_has_input;
CREATE TRIGGER platform_function_jobs_has_input BEFORE INSERT ON platform_function_jobs
WHEN NEW.recurring=0 AND NEW.event_outbox_id IS NULL AND NOT EXISTS (
    SELECT 1 FROM platform_function_input_gc g
    WHERE (g.project_id,g.execution_id)=(NEW.project_id,NEW.execution_id)
      AND g.due_at_ms>unixepoch('subsec')*1000
)
BEGIN
    SELECT RAISE(ABORT, 'Function execution input staging expired');
END;

DROP TRIGGER platform_function_jobs_collect_input;
CREATE TRIGGER platform_function_jobs_collect_input AFTER DELETE ON platform_function_jobs
WHEN OLD.recurring=0 AND OLD.event_outbox_id IS NULL
BEGIN
    INSERT INTO platform_function_input_gc(project_id,execution_id,due_at_ms)
    VALUES (OLD.project_id,OLD.execution_id,0)
    ON CONFLICT(project_id,execution_id) DO UPDATE SET due_at_ms=0;
END;
