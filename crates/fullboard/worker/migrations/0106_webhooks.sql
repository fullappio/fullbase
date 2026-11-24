-- Webhooks configured per project, and the delivery ledger fed by the event outbox.
--
-- A webhook is stored with the same shape the reference keeps in the platform
-- `webhooks` collection. The signing secret and the HTTP basic-auth password are
-- sealed with the instance key; responses never read them back except for the
-- creation and secret-rotation responses.
--
-- Delivery rows are created by a trigger on `platform_outbox`: every project
-- event that reaches the outbox fans out to the project's enabled webhooks. The
-- worker filters that candidate list with the event catalogue before sending, so
-- a webhook subscribed to a wildcard name receives the events the reference
-- would generate for it. Nothing is dropped: a failed attempt stays in the
-- ledger with its attempt count and a future retry deadline.
--
-- The ledger intentionally does not reference `platform_outbox`: the outbox is
-- swept after seven days, while a pending delivery is retained for thirty days
-- and owns the payload it still has to send. Settled deliveries are pruned after
-- seven days. The payload and event are copied into this table for that reason.

CREATE TABLE platform_webhooks (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    name TEXT NOT NULL CHECK (length(name) <= 128),
    description TEXT NOT NULL DEFAULT '' CHECK (length(description) <= 1024),
    url TEXT NOT NULL CHECK (length(url) <= 2048),
    events TEXT NOT NULL CHECK (json_valid(events) AND json_type(events) = 'array'),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    tls INTEGER NOT NULL DEFAULT 0 CHECK (tls IN (0, 1)),
    http_user TEXT NOT NULL DEFAULT '' CHECK (length(http_user) <= 255),
    http_pass TEXT NOT NULL DEFAULT '',
    secret TEXT NOT NULL,
    logs TEXT NOT NULL DEFAULT '',
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    created_at TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    PRIMARY KEY (project_id, id)
) STRICT;

CREATE INDEX platform_webhooks_project_sequence ON platform_webhooks (project_id, sequence);

CREATE TABLE platform_webhook_deliveries (
    id INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL,
    webhook_id TEXT NOT NULL,
    outbox_id INTEGER NOT NULL,
    event TEXT NOT NULL,
    payload TEXT NOT NULL,
    actor_id TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'sending', 'delivered', 'failed', 'skipped')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    claim_token TEXT NOT NULL DEFAULT '',
    response_status INTEGER,
    error TEXT NOT NULL DEFAULT '',
    next_attempt_at_ms INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    delivered_at_ms INTEGER,
    UNIQUE (outbox_id, webhook_id),
    FOREIGN KEY (project_id, webhook_id) REFERENCES platform_webhooks (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_webhook_deliveries_due
    ON platform_webhook_deliveries (next_attempt_at_ms) WHERE status IN ('pending', 'sending');
CREATE INDEX platform_webhook_deliveries_webhook ON platform_webhook_deliveries (project_id, webhook_id);
CREATE INDEX platform_webhook_deliveries_retention ON platform_webhook_deliveries (status, created_at_ms);

-- One candidate delivery per enabled webhook of the project. The worker does the
-- catalogue-exact matching; a candidate that does not match is settled as
-- `skipped` without an outbound request.
CREATE TRIGGER platform_webhook_delivery_fanout
AFTER INSERT ON platform_outbox
WHEN NEW.realtime_only = 0 AND NEW.project_id <> 'console' AND NEW.event <> ''
BEGIN
    INSERT INTO platform_webhook_deliveries
        (project_id, webhook_id, outbox_id, event, payload, actor_id, status,
         attempts, next_attempt_at_ms, created_at_ms)
    SELECT NEW.project_id, w.id, NEW.id, NEW.event, NEW.payload, NEW.actor_id, 'pending',
           0, CAST(unixepoch('subsec') * 1000 AS INTEGER), CAST(unixepoch('subsec') * 1000 AS INTEGER)
    FROM platform_webhooks w
    WHERE w.project_id = NEW.project_id
      AND w.enabled = 1
      AND json_array_length(w.events) > 0
    ON CONFLICT (outbox_id, webhook_id) DO NOTHING;
END;

-- Webhook mutations keep their events in the outbox, like the reference. The
-- reference emits `webhooks.<id>.<action>` events even though the public event
-- catalogue has no `webhooks` resource, so these rows reach functions and the
-- audit log but never a webhook delivery. Delivered and skipped ledger rows are
-- pruned by the delivery pass, not when the outbox row settles, so operators can
-- still inspect the last attempt.