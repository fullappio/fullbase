-- Durable claim state for the `platform_schedules` rows written by
-- `POST /v1/projects/:projectId/schedules`.
--
-- The API table stores the schedule definition only: it has no next-occurrence
-- cursor, no claim token and no revision. The consumer keeps that state here so
-- a claimed row can be fenced, a recurring function can advance after a
-- successful enqueue, and a one-shot row can be deleted together with its
-- claim in one transaction. The foreign key cascades the claim when the API
-- row is deleted or its project is removed.
--
-- `next_due_ms` is the occurrence cursor: a one-shot schedule stores its parsed
-- `schedule` instant, and a function schedule bridged into
-- `platform_function_schedules` is advanced by that table's own cursor. A row
-- whose claim is missing is offered to the consumer once to create it; an
-- invalid one-shot date is parked far ahead with `last_error` instead of being
-- retried every minute.

CREATE TABLE platform_schedule_claims (
    schedule_id TEXT PRIMARY KEY NOT NULL REFERENCES platform_schedules (id) ON DELETE CASCADE,
    next_due_ms INTEGER NOT NULL DEFAULT 0,
    lease_token TEXT,
    lease_until_ms INTEGER NOT NULL DEFAULT 0,
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    last_fired_ms INTEGER,
    failures INTEGER NOT NULL DEFAULT 0 CHECK (failures >= 0),
    last_error TEXT
) STRICT;

CREATE INDEX platform_schedule_claims_due
    ON platform_schedule_claims (next_due_ms, lease_until_ms);

CREATE INDEX platform_schedules_active
    ON platform_schedules (region, active, resource_type, created_at);