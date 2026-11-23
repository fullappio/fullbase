CREATE TABLE platform_messaging_topics (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence INTEGER CHECK (sequence > 0),
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    subscribe TEXT NOT NULL DEFAULT '["users"]' CHECK (json_type(subscribe) = 'array'),
    qos INTEGER CHECK (qos IN (0, 1)),
    expiry INTEGER CHECK (expiry BETWEEN 0 AND 604800),
    delivery_sequence INTEGER NOT NULL DEFAULT 0 CHECK (delivery_sequence >= 0),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, sequence)
) STRICT;

CREATE TABLE platform_messaging_subscribers (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    sequence INTEGER CHECK (sequence > 0),
    topic_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    provider_type TEXT NOT NULL CHECK (provider_type IN ('email','sms','push')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, topic_id, target_id),
    UNIQUE (project_id, sequence),
    FOREIGN KEY (project_id, topic_id) REFERENCES platform_messaging_topics (project_id, id) ON DELETE CASCADE,
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_messaging_subscribers_by_topic_type
    ON platform_messaging_subscribers (project_id, topic_id, provider_type);
CREATE INDEX platform_messaging_subscribers_by_user
    ON platform_messaging_subscribers (project_id, user_id, topic_id);

CREATE TABLE platform_messaging_sequences (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('topic', 'subscriber')),
    high_water INTEGER NOT NULL CHECK (high_water > 0),
    PRIMARY KEY (project_id, kind)
) STRICT;

CREATE VIRTUAL TABLE platform_messaging_topic_search USING fts5(terms, tokenize = 'unicode61 remove_diacritics 2');
CREATE VIRTUAL TABLE platform_messaging_subscriber_search USING fts5(terms, tokenize = 'unicode61 remove_diacritics 2');

CREATE TRIGGER platform_messaging_topics_insert AFTER INSERT ON platform_messaging_topics
BEGIN
    INSERT INTO platform_messaging_sequences VALUES (NEW.project_id, 'topic', coalesce(NEW.sequence, 1))
    ON CONFLICT (project_id, kind) DO UPDATE SET high_water =
        CASE WHEN NEW.sequence IS NULL THEN high_water + 1 ELSE max(high_water, excluded.high_water) END;
    UPDATE platform_messaging_topics SET sequence = (
        SELECT high_water FROM platform_messaging_sequences WHERE project_id = NEW.project_id AND kind = 'topic'
    ) WHERE rowid = NEW.rowid AND NEW.sequence IS NULL;
    INSERT INTO platform_messaging_topic_search (rowid, terms)
    VALUES (NEW.rowid, NEW.id || ' ' || NEW.name || ' ' || NEW.description);
END;

CREATE TRIGGER platform_messaging_topics_update AFTER UPDATE OF name, description, sequence ON platform_messaging_topics
WHEN OLD.name IS NOT NEW.name OR OLD.description IS NOT NEW.description OR OLD.sequence IS NOT NEW.sequence
BEGIN
    UPDATE platform_messaging_sequences SET high_water = max(high_water, coalesce(NEW.sequence, 0))
     WHERE project_id = NEW.project_id AND kind = 'topic';
    UPDATE platform_messaging_topic_search SET terms = NEW.id || ' ' || NEW.name || ' ' || NEW.description
     WHERE rowid = NEW.rowid;
END;

CREATE TRIGGER platform_messaging_topics_delete AFTER DELETE ON platform_messaging_topics
BEGIN
    DELETE FROM platform_messaging_topic_search WHERE rowid = OLD.rowid;
END;

CREATE TRIGGER platform_messaging_subscribers_insert AFTER INSERT ON platform_messaging_subscribers
BEGIN
    INSERT INTO platform_messaging_sequences VALUES (NEW.project_id, 'subscriber', coalesce(NEW.sequence, 1))
    ON CONFLICT (project_id, kind) DO UPDATE SET high_water =
        CASE WHEN NEW.sequence IS NULL THEN high_water + 1 ELSE max(high_water, excluded.high_water) END;
    UPDATE platform_messaging_subscribers SET sequence = (
        SELECT high_water FROM platform_messaging_sequences WHERE project_id = NEW.project_id AND kind = 'subscriber'
    ) WHERE rowid = NEW.rowid AND NEW.sequence IS NULL;
    INSERT INTO platform_messaging_subscriber_search (rowid, terms) VALUES (
        NEW.rowid, NEW.id || ' ' || NEW.target_id || ' ' || NEW.user_id || ' ' || NEW.provider_type
    );
END;

CREATE TRIGGER platform_messaging_subscribers_update
AFTER UPDATE OF target_id, user_id, provider_type, sequence ON platform_messaging_subscribers
WHEN OLD.target_id IS NOT NEW.target_id OR OLD.user_id IS NOT NEW.user_id
     OR OLD.provider_type IS NOT NEW.provider_type OR OLD.sequence IS NOT NEW.sequence
BEGIN
    UPDATE platform_messaging_sequences SET high_water = max(high_water, coalesce(NEW.sequence, 0))
     WHERE project_id = NEW.project_id AND kind = 'subscriber';
    UPDATE platform_messaging_subscriber_search SET
        terms = NEW.id || ' ' || NEW.target_id || ' ' || NEW.user_id || ' ' || NEW.provider_type
     WHERE rowid = NEW.rowid;
END;

CREATE TRIGGER platform_messaging_subscribers_delete AFTER DELETE ON platform_messaging_subscribers
BEGIN
    DELETE FROM platform_messaging_subscriber_search WHERE rowid = OLD.rowid;
END;

CREATE VIEW platform_messaging_topic_models AS
SELECT t.project_id, t.id, t.rowid AS topic_rowid, t.sequence,
       json_object(
           '$id', t.id, '$createdAt', t.created_at, '$updatedAt', t.updated_at,
           'name', t.name, 'description', t.description, 'subscribe', json(t.subscribe),
           'qos', t.qos, 'expiry', t.expiry,
           'emailTotal', (SELECT count(*) FROM platform_messaging_subscribers s
                           WHERE (s.project_id,s.topic_id,s.provider_type)=(t.project_id,t.id,'email')),
           'smsTotal', (SELECT count(*) FROM platform_messaging_subscribers s
                         WHERE (s.project_id,s.topic_id,s.provider_type)=(t.project_id,t.id,'sms')),
           'pushTotal', (SELECT count(*) FROM platform_messaging_subscribers s
                          WHERE (s.project_id,s.topic_id,s.provider_type)=(t.project_id,t.id,'push'))
       ) AS response
FROM platform_messaging_topics t;

CREATE VIEW platform_messaging_targets AS
SELECT u.project_id, u.id AS user_id, json_extract(target.value, '$."$id"') AS id,
       json_extract(target.value, '$.providerType') AS provider_type,
       coalesce(json_extract(u.account_profile, '$.name'), '') AS user_name,
       json_object(
          '$id', json_extract(target.value, '$."$id"'),
          '$createdAt', coalesce(json_extract(target.value, '$."$createdAt"'), ''),
          '$updatedAt', coalesce(json_extract(target.value, '$."$updatedAt"'), ''),
          'name', coalesce(json_extract(target.value, '$.name'), ''),
          'userId', u.id,
          'providerId', json_extract(target.value, '$.providerId'),
          'providerType', coalesce(json_extract(target.value, '$.providerType'), ''),
          'identifier', coalesce(json_extract(target.value, '$.identifier'), ''),
          'expired', json(CASE WHEN json_extract(target.value, '$.expired')=1 THEN 'true' ELSE 'false' END)
       ) AS response
FROM platform_users u, json_each(u.account_profile,'$.targets') target
WHERE target.type='object' AND json_type(target.value, '$."$id"')='text';

CREATE TRIGGER platform_messaging_subscribers_remove_deleted_targets
AFTER UPDATE OF account_profile ON platform_users
WHEN json_extract(NEW.account_profile,'$.targets') IS NOT json_extract(OLD.account_profile,'$.targets')
BEGIN
    DELETE FROM platform_messaging_subscribers
    WHERE (project_id,user_id)=(NEW.project_id,NEW.id)
      AND EXISTS (
        SELECT 1 FROM json_each(OLD.account_profile,'$.targets') old
        WHERE old.type='object' AND json_extract(old.value,'$."$id"')=platform_messaging_subscribers.target_id
      )
      AND NOT EXISTS (
        SELECT 1 FROM json_each(NEW.account_profile,'$.targets') current
        WHERE current.type='object' AND json_extract(current.value,'$."$id"')=platform_messaging_subscribers.target_id
          AND json_extract(current.value,'$.providerType')=platform_messaging_subscribers.provider_type
      );
END;

CREATE VIEW platform_messaging_subscriber_models AS
SELECT s.project_id, s.id, s.topic_id, s.target_id, s.user_id, s.provider_type, s.sequence,
       s.rowid AS subscriber_rowid,
       json_object(
           '$id', s.id, '$createdAt', s.created_at, '$updatedAt', s.updated_at,
           'topicId', s.topic_id, 'targetId', s.target_id, 'userId', s.user_id, 'providerType', s.provider_type,
           'userName', coalesce(t.user_name, ''),
           'target', json(coalesce(t.response, json_object(
               '$id','','$createdAt','','$updatedAt','','name','','userId','','providerId',NULL,'providerType','','identifier','',
               'expired',json('false')
           )))
       ) AS response
FROM platform_messaging_subscribers s
LEFT JOIN platform_messaging_targets t
  ON (t.project_id,t.user_id,t.id,t.provider_type)=(s.project_id,s.user_id,s.target_id,s.provider_type);
