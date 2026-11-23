CREATE TABLE platform_function_jobs (
    project_id TEXT NOT NULL,
    execution_id TEXT NOT NULL,
    due_at_ms INTEGER NOT NULL,
    input_digest TEXT NOT NULL CHECK (length(input_digest)=64 AND input_digest NOT GLOB '*[^0-9a-f]*'),
    actor_id TEXT NOT NULL,
    started_at_ms INTEGER,
    PRIMARY KEY (project_id, execution_id),
    FOREIGN KEY (project_id, execution_id) REFERENCES platform_function_executions (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_function_jobs_pending ON platform_function_jobs (due_at_ms, project_id, execution_id)
    WHERE started_at_ms IS NULL;
CREATE INDEX platform_function_jobs_running ON platform_function_jobs (started_at_ms, project_id, execution_id)
    WHERE started_at_ms IS NOT NULL;

CREATE TABLE platform_function_input_gc (
    project_id TEXT NOT NULL,
    execution_id TEXT NOT NULL,
    due_at_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (project_id, execution_id)
) STRICT;

CREATE INDEX platform_function_input_gc_due ON platform_function_input_gc (due_at_ms);

CREATE TRIGGER platform_function_jobs_has_input
BEFORE INSERT ON platform_function_jobs
WHEN NOT EXISTS (
    SELECT 1 FROM platform_function_input_gc g
    WHERE (g.project_id,g.execution_id)=(NEW.project_id,NEW.execution_id)
      AND g.due_at_ms>unixepoch('subsec')*1000
)
BEGIN
    SELECT RAISE(ABORT, 'Function execution input staging expired');
END;

CREATE TRIGGER platform_function_jobs_collect_input AFTER DELETE ON platform_function_jobs
BEGIN
    INSERT INTO platform_function_input_gc (project_id, execution_id, due_at_ms)
    VALUES (OLD.project_id, OLD.execution_id, 0)
    ON CONFLICT(project_id,execution_id) DO UPDATE SET due_at_ms=0;
END;
