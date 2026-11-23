CREATE TABLE platform_messaging_push_ledger (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    source_sequence INTEGER CHECK (source_sequence IS NULL OR source_sequence > 0),
    topic_id TEXT NOT NULL,
    topic_sequence INTEGER,
    delivery_sequence INTEGER NOT NULL CHECK (delivery_sequence > 0),
    message_id TEXT NOT NULL,
    message_sequence INTEGER,
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id,id),
    UNIQUE (project_id,topic_sequence,delivery_sequence),
    UNIQUE (project_id,topic_sequence,message_id)
) STRICT;

CREATE INDEX platform_messaging_push_retention
    ON platform_messaging_push_ledger (created_at_ms);

CREATE TRIGGER platform_messaging_push_tail AFTER INSERT ON platform_messaging_push_ledger
WHEN NEW.topic_sequence IS NOT NULL
BEGIN
    UPDATE platform_messaging_topics
    SET delivery_sequence=max(delivery_sequence,NEW.delivery_sequence)
    WHERE (project_id,id,sequence)=(NEW.project_id,NEW.topic_id,NEW.topic_sequence);
END;

CREATE TRIGGER platform_messaging_push_tail_import AFTER UPDATE OF topic_id, topic_sequence, delivery_sequence
ON platform_messaging_push_ledger
WHEN NEW.topic_sequence IS NOT NULL
BEGIN
    UPDATE platform_messaging_topics
    SET delivery_sequence=max(delivery_sequence,NEW.delivery_sequence)
    WHERE (project_id,id,sequence)=(NEW.project_id,NEW.topic_id,NEW.topic_sequence);
END;

CREATE TRIGGER platform_messaging_push_topic_deleted AFTER DELETE ON platform_messaging_topics
BEGIN
    DELETE FROM platform_messaging_push_ledger
    WHERE (project_id,topic_id,topic_sequence)=(OLD.project_id,OLD.id,OLD.sequence);
END;

ALTER TABLE platform_messaging_delivery_recipients
    ADD COLUMN mqtt_state TEXT NOT NULL DEFAULT 'pending' CHECK (mqtt_state IN ('pending','recorded','failed'));
ALTER TABLE platform_messaging_delivery_recipients ADD COLUMN mqtt_error TEXT;

CREATE INDEX platform_messaging_delivery_mqtt_pending
    ON platform_messaging_delivery_recipients (project_id,message_id,message_sequence,delivery_key)
    WHERE mqtt_state='pending' AND kind IN ('mqtt-topic','mqtt-user');

CREATE TABLE platform_messaging_mqtt_publications (
    stream_sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    message_sequence INTEGER NOT NULL,
    delivery_key TEXT NOT NULL,
    ledger_id TEXT NOT NULL,
    wire_topic TEXT NOT NULL,
    qos INTEGER NOT NULL CHECK (qos IN (0,1)),
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    published_at_ms INTEGER NOT NULL,
    notified_at_ms INTEGER,
    UNIQUE (project_id,message_id,message_sequence,delivery_key),
    FOREIGN KEY (project_id,ledger_id)
        REFERENCES platform_messaging_push_ledger (project_id,id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_messaging_mqtt_publications_stream
    ON platform_messaging_mqtt_publications (project_id,wire_topic,stream_sequence);

CREATE INDEX platform_messaging_mqtt_publications_pending
    ON platform_messaging_mqtt_publications (project_id,published_at_ms)
    WHERE notified_at_ms IS NULL;
