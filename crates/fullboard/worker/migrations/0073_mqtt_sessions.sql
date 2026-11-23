CREATE TABLE platform_mqtt_connections (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    id TEXT NOT NULL PRIMARY KEY,
    expires_at_ms INTEGER NOT NULL,
    FOREIGN KEY (project_id,user_id) REFERENCES platform_users(project_id,id) ON DELETE CASCADE
) STRICT;
CREATE INDEX platform_mqtt_connections_user ON platform_mqtt_connections(project_id,user_id,expires_at_ms);
CREATE INDEX platform_mqtt_connections_expiry ON platform_mqtt_connections(expires_at_ms);

CREATE TABLE platform_mqtt_rates (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    action TEXT NOT NULL CHECK(action IN ('connect','subscribe')),
    minute INTEGER NOT NULL,
    events INTEGER NOT NULL,
    PRIMARY KEY(project_id,user_id,action,minute),
    FOREIGN KEY (project_id,user_id) REFERENCES platform_users(project_id,id) ON DELETE CASCADE
) STRICT;
CREATE INDEX platform_mqtt_rates_expiry ON platform_mqtt_rates(minute);

CREATE TABLE platform_mqtt_cursors (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    client_id TEXT NOT NULL,
    topic TEXT NOT NULL,
    topic_sequence INTEGER NOT NULL,
    delivery_sequence INTEGER NOT NULL CHECK(delivery_sequence>=0),
    touched_at_ms INTEGER NOT NULL,
    PRIMARY KEY(project_id,user_id,client_id,topic),
    FOREIGN KEY (project_id,user_id) REFERENCES platform_users(project_id,id) ON DELETE CASCADE
) STRICT;
CREATE INDEX platform_mqtt_cursors_expiry ON platform_mqtt_cursors(touched_at_ms);
