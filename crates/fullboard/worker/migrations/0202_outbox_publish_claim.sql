-- Each outbox row is enqueued once. A request used to republish every pending row
-- of its project after each write, so a burst of writes sent each row to the
-- queue up to 100 times and overloaded D1 on Cloudflare (docs/production-tests.md).
-- `published_at_ms` records the claim; the Cron recovery republishes only rows
-- whose claim is older than five minutes.
ALTER TABLE platform_outbox ADD COLUMN published_at_ms INTEGER;

-- events.rs `publish_project`: the project's never-published pending rows in id order.
CREATE INDEX platform_outbox_project_pending ON platform_outbox (project_id, id) WHERE dispatched_at IS NULL;
