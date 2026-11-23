CREATE UNIQUE INDEX platform_messaging_message_instances
    ON platform_messaging_messages (project_id,id,sequence);

CREATE INDEX platform_messaging_messages_project_dispatch
    ON platform_messaging_messages (project_id,dispatch_due_at_ms,id)
    WHERE dispatch_due_at_ms IS NOT NULL;

CREATE TABLE platform_messaging_delivery_plans (
    project_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    message_sequence INTEGER NOT NULL,
    default_provider_id TEXT,
    default_provider_sequence INTEGER,
    default_provider TEXT,
    appwrite_provider_id TEXT,
    appwrite_provider_sequence INTEGER,
    phase TEXT NOT NULL DEFAULT 'topics'
        CHECK (phase IN ('topics','users','targets','emails','targetless','ready','failed')),
    cursor TEXT NOT NULL DEFAULT '',
    revision INTEGER NOT NULL DEFAULT 0,
    touched_at_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id,message_id,message_sequence),
    FOREIGN KEY (project_id,message_id,message_sequence)
        REFERENCES platform_messaging_messages (project_id,id,sequence) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_messaging_delivery_plans_resume
    ON platform_messaging_delivery_plans (touched_at_ms,project_id,message_id)
    WHERE phase NOT IN ('ready','failed');

CREATE TABLE platform_messaging_delivery_recipients (
    project_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    message_sequence INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('target','email','mqtt-topic','mqtt-user')),
    source TEXT NOT NULL,
    destination TEXT NOT NULL,
    provider_id TEXT NOT NULL,
    provider_sequence INTEGER NOT NULL,
    provider TEXT NOT NULL,
    user_id TEXT NOT NULL,
    topic_id TEXT NOT NULL,
    delivery_key TEXT NOT NULL,
    PRIMARY KEY (project_id,message_id,message_sequence,delivery_key),
    FOREIGN KEY (project_id,message_id,message_sequence)
        REFERENCES platform_messaging_delivery_plans (project_id,message_id,message_sequence) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_messaging_delivery_recipients_by_user
    ON platform_messaging_delivery_recipients (project_id,message_id,message_sequence,user_id,kind);
