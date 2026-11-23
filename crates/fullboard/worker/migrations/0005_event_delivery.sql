CREATE TABLE platform_event_log (
    outbox_id INTEGER PRIMARY KEY REFERENCES platform_outbox (id),
    received_at TEXT NOT NULL
) STRICT;
