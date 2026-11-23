CREATE TABLE platform_function_schedules (
    project_id TEXT NOT NULL,
    function_id TEXT NOT NULL,
    function_sequence TEXT NOT NULL,
    resource_kind TEXT NOT NULL DEFAULT 'function' CHECK(resource_kind='function'),
    expression TEXT NOT NULL,
    interval_minutes INTEGER NOT NULL CHECK(interval_minutes BETWEEN 0 AND 2147483647),
    cursor_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id,function_id,function_sequence),
    FOREIGN KEY (project_id,resource_kind,function_id,function_sequence)
        REFERENCES platform_compute_resources(project_id,kind,id,source_sequence) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_function_schedules_due ON platform_function_schedules(cursor_ms);

CREATE VIEW platform_function_schedule_config AS
SELECT project_id,id AS function_id,source_sequence AS function_sequence,
       CASE WHEN json_type(document,'$.schedule')='text' THEN json_extract(document,'$.schedule') ELSE '' END AS expression,
       CASE WHEN json_type(document,'$.interval')='integer'
                  AND json_extract(document,'$.interval') BETWEEN 1 AND 2147483647
            THEN json_extract(document,'$.interval') ELSE 0 END AS interval_minutes
FROM platform_compute_resources
WHERE kind='function' AND active_deployment_id<>''
  AND ((json_type(document,'$.schedule')='text' AND json_extract(document,'$.schedule')<>'')
       OR (json_type(document,'$.interval')='integer' AND json_extract(document,'$.interval') BETWEEN 1 AND 2147483647));

INSERT INTO platform_function_schedules(project_id,function_id,function_sequence,expression,interval_minutes,cursor_ms)
SELECT project_id,function_id,function_sequence,expression,interval_minutes,CAST(unixepoch('subsec')*1000 AS INTEGER)
FROM platform_function_schedule_config;

CREATE TRIGGER platform_function_schedule_added AFTER INSERT ON platform_compute_resources WHEN NEW.kind='function'
BEGIN
    INSERT INTO platform_function_schedules(project_id,function_id,function_sequence,expression,interval_minutes,cursor_ms)
    SELECT project_id,function_id,function_sequence,expression,interval_minutes,CAST(unixepoch('subsec')*1000 AS INTEGER)
    FROM platform_function_schedule_config
    WHERE (project_id,function_id,function_sequence)=(NEW.project_id,NEW.id,NEW.source_sequence);
END;

CREATE TRIGGER platform_function_schedule_changed AFTER UPDATE OF document,active_deployment_id ON platform_compute_resources
WHEN NEW.kind='function'
BEGIN
    DELETE FROM platform_function_schedules
    WHERE (project_id,function_id,function_sequence)=(NEW.project_id,NEW.id,NEW.source_sequence)
      AND NOT EXISTS (
        SELECT 1 FROM platform_function_schedule_config s
        WHERE (s.project_id,s.function_id,s.function_sequence)=(NEW.project_id,NEW.id,NEW.source_sequence)
      );
    INSERT INTO platform_function_schedules(project_id,function_id,function_sequence,expression,interval_minutes,cursor_ms)
    SELECT project_id,function_id,function_sequence,expression,interval_minutes,CAST(unixepoch('subsec')*1000 AS INTEGER)
    FROM platform_function_schedule_config
    WHERE (project_id,function_id,function_sequence)=(NEW.project_id,NEW.id,NEW.source_sequence)
    ON CONFLICT(project_id,function_id,function_sequence) DO UPDATE SET
        expression=excluded.expression,interval_minutes=excluded.interval_minutes,cursor_ms=excluded.cursor_ms
    WHERE platform_function_schedules.expression<>excluded.expression
       OR platform_function_schedules.interval_minutes<>excluded.interval_minutes;
END;

ALTER TABLE platform_function_jobs ADD COLUMN recurring INTEGER NOT NULL DEFAULT 0 CHECK(recurring IN (0,1));
ALTER TABLE platform_function_executions ADD COLUMN recurring_due_at_ms INTEGER;

CREATE UNIQUE INDEX platform_function_executions_recurring_slot
    ON platform_function_executions(project_id,function_id,function_sequence,recurring_due_at_ms)
    WHERE recurring_due_at_ms IS NOT NULL;

DROP TRIGGER platform_function_jobs_has_input;
CREATE TRIGGER platform_function_jobs_has_input BEFORE INSERT ON platform_function_jobs
WHEN NEW.recurring=0 AND NOT EXISTS (
    SELECT 1 FROM platform_function_input_gc g
    WHERE (g.project_id,g.execution_id)=(NEW.project_id,NEW.execution_id)
      AND g.due_at_ms>unixepoch('subsec')*1000
)
BEGIN
    SELECT RAISE(ABORT, 'Function execution input staging expired');
END;

DROP TRIGGER platform_function_jobs_collect_input;
CREATE TRIGGER platform_function_jobs_collect_input AFTER DELETE ON platform_function_jobs
WHEN OLD.recurring=0
BEGIN
    INSERT INTO platform_function_input_gc(project_id,execution_id,due_at_ms)
    VALUES (OLD.project_id,OLD.execution_id,0)
    ON CONFLICT(project_id,execution_id) DO UPDATE SET due_at_ms=0;
END;
