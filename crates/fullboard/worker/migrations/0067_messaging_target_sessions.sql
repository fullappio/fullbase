CREATE TABLE platform_messaging_provider_catalog (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    provider TEXT NOT NULL,
    name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    channel TEXT NOT NULL CHECK (channel IN ('email','sms','push')),
    enabled INTEGER NOT NULL CHECK (enabled IN (0,1)),
    options TEXT NOT NULL CHECK (json_type(options)='object'),
    sealed_credentials TEXT CHECK (sealed_credentials IS NULL OR json_type(sealed_credentials)='object'),
    apns_bundle TEXT,
    sandbox INTEGER NOT NULL DEFAULT 0 CHECK (sandbox IN (0,1)),
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, sequence)
) STRICT;

CREATE INDEX platform_messaging_provider_apns
    ON platform_messaging_provider_catalog (project_id,apns_bundle,sandbox,sequence)
    WHERE provider='apns' AND channel='push' AND enabled=1;

CREATE TABLE platform_messaging_target_sessions (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    PRIMARY KEY (project_id,user_id,target_id),
    FOREIGN KEY (project_id,user_id) REFERENCES platform_users (project_id,id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_messaging_target_sessions_session
    ON platform_messaging_target_sessions (project_id,user_id,session_id);

CREATE TRIGGER platform_messaging_target_sessions_cleanup
AFTER UPDATE OF account_profile ON platform_users
WHEN json_extract(NEW.account_profile,'$.targets') IS NOT json_extract(OLD.account_profile,'$.targets')
BEGIN
    DELETE FROM platform_messaging_target_sessions
    WHERE (project_id,user_id)=(NEW.project_id,NEW.id)
      AND NOT EXISTS (
        SELECT 1 FROM json_each(NEW.account_profile,'$.targets') target
        WHERE target.type='object' AND json_extract(target.value,'$."$id"')=platform_messaging_target_sessions.target_id
      );
END;

CREATE TRIGGER platform_messaging_targets_on_session_delete
AFTER DELETE ON platform_sessions
WHEN EXISTS (
    SELECT 1 FROM platform_messaging_target_sessions
    WHERE (project_id,user_id,session_id)=(OLD.project_id,OLD.user_id,OLD.id)
)
BEGIN
    UPDATE platform_users
    SET account_profile=json_set(account_profile,'$.targets',json((
        SELECT json_group_array(json(item.value)) FROM (
            SELECT target.value FROM json_each(platform_users.account_profile,'$.targets') target
            WHERE target.type='object' AND NOT EXISTS (
                SELECT 1 FROM platform_messaging_target_sessions binding
                WHERE (binding.project_id,binding.user_id,binding.session_id,binding.target_id)=
                       (OLD.project_id,OLD.user_id,OLD.id,json_extract(target.value,'$."$id"'))
            )
            ORDER BY CAST(target.key AS INTEGER)
        ) item
    )))
    WHERE (project_id,id)=(OLD.project_id,OLD.user_id);

    DELETE FROM platform_messaging_target_sessions
    WHERE (project_id,user_id,session_id)=(OLD.project_id,OLD.user_id,OLD.id);
END;

DROP VIEW platform_messaging_targets;
CREATE VIEW platform_messaging_targets AS
SELECT u.project_id, u.id AS user_id, json_extract(target.value, '$."$id"') AS id,
       json_extract(target.value, '$.providerType') AS provider_type,
       json_extract(target.value, '$.providerId') AS provider_id,
       json_extract(target.value, '$.identifier') AS identifier,
       CAST(target.key AS INTEGER)+1 AS sequence,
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
