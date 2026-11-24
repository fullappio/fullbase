-- Make the outbox id monotonic.
--
-- `platform_outbox.id` is the realtime resume cursor (`id > cursor`), the
-- grouping key for a transaction and the `outbox_id` of the webhook, function
-- event, realtime ACL and event-log ledgers. `INTEGER PRIMARY KEY` is a rowid
-- alias without AUTOINCREMENT, so SQLite assigns `max(rowid)+1` from the rows
-- that still exist. Retention (`workers::maintenance::outbox`) deletes the
-- oldest dispatched rows; once the table empties, the next event restarts at
-- id 1 and a client that resumes with an old cursor never sees it, while the
-- ledgers restart their keys with it.
--
-- Rebuild the table as `id INTEGER PRIMARY KEY AUTOINCREMENT` so the
-- high-water mark survives deletion, and copy every existing row so the
-- current cursors stay valid.
--
-- D1 always enforces foreign keys and cannot turn them off (`PRAGMA
-- foreign_keys` is fixed on; `PRAGMA defer_foreign_keys` only defers the
-- check and does not stop ON DELETE actions). Dropping the parent would
-- therefore cascade, restrict or null child rows. This migration parks every
-- referencing row, sheds the triggers that name the outbox (SQLite refuses to
-- drop a table named by a trigger body), drops the now-unreferenced table,
-- renames the replacement into place and restores the rows. Wrangler runs the
-- whole file in the migration transaction, so the parked rows are never
-- visible to the Worker.

-- 1. Park every row that points at the outbox. The scratch tables are plain
--    copies: types, CHECKs and foreign keys are only needed on the live tables.
--    The outbox rows themselves are copied straight into the replacement below,
--    before the parent is dropped.
CREATE TABLE platform_outbox_rebuild_event_log AS
SELECT outbox_id, received_at FROM platform_event_log;

CREATE TABLE platform_outbox_rebuild_realtime_acl AS
SELECT outbox_id, parent_acl, child_security, resource_version, hidden_fields
FROM platform_realtime_acl;

CREATE TABLE platform_outbox_rebuild_webhook_deliveries AS
SELECT id, project_id, webhook_id, outbox_id, event, payload, actor_id, status, attempts,
       response_status, error, next_attempt_at_ms, created_at_ms, delivered_at_ms
FROM platform_webhook_deliveries;

CREATE TABLE platform_outbox_rebuild_function_origins AS
SELECT outbox_id, project_id FROM platform_function_event_origins;

CREATE TABLE platform_outbox_rebuild_function_payloads AS
SELECT outbox_id, project_id, name, body FROM platform_function_event_payloads;

-- Only jobs that wait on a function event payload reference the outbox through
-- `platform_function_event_payloads`. The two job triggers fire only when
-- `event_outbox_id IS NULL`, so they stay in place while these rows move.
CREATE TABLE platform_outbox_rebuild_function_jobs AS
SELECT project_id, execution_id, due_at_ms, input_digest, actor_id, started_at_ms,
       recurring, event_outbox_id
FROM platform_function_jobs
WHERE event_outbox_id IS NOT NULL;

-- `platform_function_executions.event_outbox_id` is ON DELETE SET NULL. Park
-- the links, clear them before the drop and put them back afterwards.
CREATE TABLE platform_outbox_rebuild_execution_links AS
SELECT project_id, id, event_outbox_id
FROM platform_function_executions
WHERE event_outbox_id IS NOT NULL;

-- 2. Triggers on other tables write into the outbox. SQLite resolves those
--    bodies while dropping a table and fails with "no such table" while one
--    remains, so shed them and recreate the exact final definitions below.
DROP TRIGGER platform_user_prefs_updated;
DROP TRIGGER platform_storage_bucket_created;
DROP TRIGGER platform_storage_bucket_updated;
DROP TRIGGER platform_storage_file_ready;
DROP TRIGGER platform_storage_file_updated;
DROP TRIGGER platform_file_token_created;
DROP TRIGGER platform_file_token_updated;
DROP TRIGGER platform_file_token_deleted;
DROP TRIGGER platform_user_registered;
DROP TRIGGER platform_presence_deleted;
DROP TRIGGER platform_session_started;
DROP TRIGGER platform_project_catalog_delete;
DROP TRIGGER platform_videos_created;
DROP TRIGGER platform_videos_updated;
DROP TRIGGER platform_videos_deleted;
DROP TRIGGER platform_video_renditions_created;
DROP TRIGGER platform_video_renditions_deleted;
DROP TRIGGER platform_video_captions_created;
DROP TRIGGER platform_video_captions_updated;
DROP TRIGGER platform_video_captions_deleted;

-- 3. Remove the referencing rows so the drop is not turned into cascades,
--    restrictions or SET NULL by D1's enforced foreign keys.
DELETE FROM platform_function_jobs WHERE event_outbox_id IS NOT NULL;
DELETE FROM platform_function_event_payloads;
DELETE FROM platform_function_event_origins;
DELETE FROM platform_webhook_deliveries;
DELETE FROM platform_realtime_acl;
DELETE FROM platform_event_log;
UPDATE platform_function_executions SET event_outbox_id = NULL WHERE event_outbox_id IS NOT NULL;

-- 4. Rebuild under a temporary name, then swap it into place. The explicit ids
--    seed `sqlite_sequence` to the current high-water mark, so the next row
--    continues above the last id even after retention empties the table.
CREATE TABLE platform_outbox_next (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id TEXT NOT NULL,
    actor_id TEXT NOT NULL,
    event TEXT NOT NULL,
    audit_event TEXT NOT NULL,
    audit_resource TEXT NOT NULL,
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    created_at TEXT NOT NULL,
    dispatched_at TEXT,
    transaction_token TEXT,
    transaction_position INTEGER,
    realtime_only INTEGER NOT NULL DEFAULT 0 CHECK (realtime_only IN (0, 1))
) STRICT;

INSERT INTO platform_outbox_next (
    id, project_id, actor_id, event, audit_event, audit_resource, payload,
    created_at, dispatched_at, transaction_token, transaction_position, realtime_only
)
SELECT id, project_id, actor_id, event, audit_event, audit_resource, payload,
       created_at, dispatched_at, transaction_token, transaction_position, realtime_only
FROM platform_outbox;

DROP TABLE platform_outbox;
ALTER TABLE platform_outbox_next RENAME TO platform_outbox;

-- 5. Recreate the indexes that live on the outbox.
CREATE INDEX platform_outbox_pending ON platform_outbox (id) WHERE dispatched_at IS NULL;
CREATE INDEX platform_outbox_realtime_cursor ON platform_outbox (project_id, id);
CREATE INDEX platform_outbox_transaction ON platform_outbox (project_id,transaction_token,transaction_position)
    WHERE transaction_token IS NOT NULL;

-- 6. Recreate the triggers that live on the outbox. They did not see the copied
--    rows, so replaying rows must not fan out ACL rows, webhook candidates or
--    function origins a second time.
CREATE TRIGGER platform_realtime_file_acl AFTER INSERT ON platform_outbox
WHEN NEW.audit_event IN ('file.create','file.update','file.delete')
BEGIN
    INSERT INTO platform_realtime_acl (outbox_id,parent_acl,child_security,resource_version)
    SELECT NEW.id, coalesce(json_extract(b.response,'$."$permissions"'), '[]'),
        coalesce(json_extract(b.response,'$.fileSecurity'),0), f.object_key
    FROM platform_storage_files f JOIN platform_storage_buckets b
      ON (b.project_id,b.id,b.generation) = (f.project_id,f.bucket_id,f.bucket_generation)
    WHERE f.project_id = NEW.project_id AND f.bucket_id = json_extract(NEW.payload,'$.bucketId')
      AND f.id = json_extract(NEW.payload,'$."$id"') AND f.state = 'ready' AND json_extract(b.response,'$.enabled') = 1;
END;

CREATE TRIGGER platform_realtime_presence_acl AFTER INSERT ON platform_outbox
WHEN NEW.audit_event IN ('presence.upsert', 'presence.update', 'presence.delete')
BEGIN
    INSERT INTO platform_realtime_acl (outbox_id, parent_acl, child_security, resource_version)
    SELECT NEW.id, coalesce(json_extract(NEW.payload, '$."$permissions"'), '[]'), 0, p.generation
    FROM platform_presences p
    WHERE p.project_id = NEW.project_id AND p.id = json_extract(NEW.payload, '$."$id"');
END;

CREATE TRIGGER platform_function_event_origin_settled AFTER UPDATE OF dispatched_at ON platform_outbox
WHEN NEW.dispatched_at IS NOT NULL
BEGIN
    DELETE FROM platform_function_event_origins WHERE outbox_id=NEW.id;
END;

CREATE TRIGGER platform_realtime_record_acl AFTER INSERT ON platform_outbox
WHEN NEW.realtime_only=1 OR NEW.audit_event IN ('row.create','row.update','row.upsert','row.delete','document.create','document.update','document.upsert','document.delete')
BEGIN
    INSERT INTO platform_realtime_acl (outbox_id,parent_acl,child_security,resource_version,hidden_fields)
    SELECT NEW.id, coalesce(json_extract(c.response, '$."$permissions"'), '[]'),
        coalesce(json_extract(c.response, '$.documentSecurity'), 0),
        CAST(coalesce(r.source_sequence, r.rowid) AS TEXT),
        (SELECT json_group_array(s.key) FROM platform_collection_schema s
         WHERE (s.project_id,s.database_id,s.collection_id) = (r.project_id,r.database_id,r.collection_id)
           AND s.kind = 'attribute' AND (
               coalesce(json_extract(s.definition,'$.status'),'available') <> 'available'
               OR json_extract(s.definition,'$.type') = 'relationship'
               OR json_extract(s.definition,'$.encrypt') = 1 OR json_extract(s.definition,'$.encrypted') = 1))
    FROM platform_data_records r
    JOIN platform_collection_catalog c ON (c.project_id,c.database_id,c.id) = (r.project_id,r.database_id,r.collection_id)
    JOIN platform_database_catalog d ON (d.project_id,d.id) = (r.project_id,r.database_id)
    WHERE r.project_id = NEW.project_id AND r.database_id = json_extract(NEW.payload,'$."$databaseId"')
      AND r.collection_id = coalesce(json_extract(NEW.payload,'$."$tableId"'),json_extract(NEW.payload,'$."$collectionId"'))
      AND r.id = json_extract(NEW.payload,'$."$id"') AND d.type IN ('legacy','tablesdb','documentsdb','vectorsdb')
      AND json_extract(d.response,'$.enabled') = 1 AND json_extract(c.response,'$.enabled') = 1;
END;

CREATE TRIGGER platform_function_event_origin_inserted AFTER INSERT ON platform_outbox
WHEN NEW.project_id<>'console' AND NEW.event<>'' AND NEW.event NOT LIKE 'functions.%' AND NEW.realtime_only=0
BEGIN
    INSERT INTO platform_function_event_origins(outbox_id,project_id)
    SELECT NEW.id,id FROM platform_projects WHERE id=NEW.project_id;
END;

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

-- 7. Put the referencing rows back. Every outbox id above is unchanged, so the
--    original links are valid again.
INSERT INTO platform_event_log (outbox_id, received_at)
SELECT outbox_id, received_at FROM platform_outbox_rebuild_event_log;

INSERT INTO platform_realtime_acl (outbox_id, parent_acl, child_security, resource_version, hidden_fields)
SELECT outbox_id, parent_acl, child_security, resource_version, hidden_fields
FROM platform_outbox_rebuild_realtime_acl;

INSERT INTO platform_webhook_deliveries (
    id, project_id, webhook_id, outbox_id, event, payload, actor_id, status, attempts,
    response_status, error, next_attempt_at_ms, created_at_ms, delivered_at_ms
)
SELECT id, project_id, webhook_id, outbox_id, event, payload, actor_id, status, attempts,
       response_status, error, next_attempt_at_ms, created_at_ms, delivered_at_ms
FROM platform_outbox_rebuild_webhook_deliveries;

INSERT INTO platform_function_event_origins (outbox_id, project_id)
SELECT outbox_id, project_id FROM platform_outbox_rebuild_function_origins;

INSERT INTO platform_function_event_payloads (outbox_id, project_id, name, body)
SELECT outbox_id, project_id, name, body FROM platform_outbox_rebuild_function_payloads;

UPDATE platform_function_executions
SET event_outbox_id = (
    SELECT link.event_outbox_id
    FROM platform_outbox_rebuild_execution_links link
    WHERE (link.project_id, link.id) = (platform_function_executions.project_id, platform_function_executions.id)
)
WHERE EXISTS (
    SELECT 1
    FROM platform_outbox_rebuild_execution_links link
    WHERE (link.project_id, link.id) = (platform_function_executions.project_id, platform_function_executions.id)
);

INSERT INTO platform_function_jobs (
    project_id, execution_id, due_at_ms, input_digest, actor_id, started_at_ms,
    recurring, event_outbox_id
)
SELECT project_id, execution_id, due_at_ms, input_digest, actor_id, started_at_ms,
       recurring, event_outbox_id
FROM platform_outbox_rebuild_function_jobs;

-- 8. Recreate the triggers on the other tables. Each body is the final
--    definition from the migration that last replaced it.
CREATE TRIGGER platform_user_prefs_updated
AFTER UPDATE OF prefs_revision ON platform_users
WHEN NEW.prefs_revision > OLD.prefs_revision
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (
        NEW.project_id,
        NEW.id,
        'users.' || NEW.id || '.update.prefs',
        'user.update',
        'user/' || NEW.id,
        NEW.account_profile,
        json_extract(NEW.account_profile, '$."$updatedAt"')
    );
END;

CREATE TRIGGER platform_storage_bucket_created AFTER INSERT ON platform_storage_buckets
WHEN NEW.policy_revision = 1
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '', 'buckets.' || NEW.id || '.create', 'bucket.create', 'bucket/' || NEW.id,
            NEW.response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
END;

CREATE TRIGGER platform_storage_bucket_updated AFTER UPDATE OF policy_revision ON platform_storage_buckets
WHEN NEW.policy_revision > OLD.policy_revision
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '', 'buckets.' || NEW.id || '.update', 'bucket.update', 'bucket/' || NEW.id,
            NEW.response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
END;

CREATE TRIGGER platform_storage_file_ready AFTER UPDATE OF state ON platform_storage_files
WHEN OLD.state = 'uploading' AND NEW.state = 'ready'
BEGIN
    UPDATE platform_storage_buckets
    SET response = json_set(response, '$.totalSize',
        coalesce(json_extract(response, '$.totalSize'), 0) + json_extract(NEW.response, '$.sizeActual'))
    WHERE project_id = NEW.project_id AND id = NEW.bucket_id AND generation = NEW.bucket_generation;

    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, NEW.actor_id, 'buckets.' || NEW.bucket_id || '.files.' || NEW.id || '.create',
            'file.create', 'file/' || NEW.id, NEW.response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
END;

CREATE TRIGGER platform_storage_file_updated AFTER UPDATE OF revision ON platform_storage_files
WHEN OLD.state = 'ready' AND NEW.state = 'ready' AND NEW.revision > OLD.revision
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, NEW.actor_id, 'buckets.' || NEW.bucket_id || '.files.' || NEW.id || '.update',
            'file.update', 'file/' || NEW.id, NEW.response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
END;

CREATE TRIGGER platform_file_token_created AFTER INSERT ON platform_file_tokens
WHEN NEW.legacy = 0
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '', 'tokens.' || NEW.id || '.create', 'token.create', 'token/' || NEW.id,
            NEW.response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
END;

CREATE TRIGGER platform_file_token_updated AFTER UPDATE OF revision ON platform_file_tokens
WHEN NEW.revision > OLD.revision
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '', 'tokens.' || NEW.id || '.update', 'tokens.update', 'tokens/' || NEW.id,
            NEW.response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
END;

CREATE TRIGGER platform_file_token_deleted AFTER DELETE ON platform_file_tokens
WHEN EXISTS (SELECT 1 FROM platform_projects WHERE id = OLD.project_id)
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (OLD.project_id, '', 'tokens.' || OLD.id || '.delete', 'tokens.delete', 'tokens/' || OLD.id,
            OLD.response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
END;

CREATE TRIGGER platform_user_registered AFTER INSERT ON platform_users
WHEN NEW.native_registration = 1
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, NEW.id, 'users.' || NEW.id || '.create', 'user.create', 'user/' || NEW.id,
            NEW.account_profile, json_extract(NEW.account_profile, '$."$createdAt"'));
END;

CREATE TRIGGER platform_presence_deleted BEFORE DELETE ON platform_presences
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    SELECT OLD.project_id, '', 'presences.' || OLD.id || '.delete', 'presence.delete', 'presence/' || OLD.id,
           OLD.response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
    WHERE EXISTS (SELECT 1 FROM platform_projects p WHERE p.id = OLD.project_id);
END;

CREATE TRIGGER platform_session_started AFTER INSERT ON platform_sessions
WHEN NEW.native_session = 1
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, NEW.user_id, 'users.' || NEW.user_id || '.sessions.' || NEW.id || '.create',
            'session.create', 'user/' || NEW.user_id, NEW.response, json_extract(NEW.response, '$."$createdAt"'));

    UPDATE platform_users SET registration_nonce = NULL WHERE project_id = NEW.project_id AND id = NEW.user_id
        AND registration_nonce = NEW.secret_digest;

    -- Replacing a session on this device must not use a slot from another device.
    DELETE FROM platform_sessions WHERE project_id = NEW.project_id AND user_id = NEW.user_id
      AND device_id = NEW.device_id AND id <> NEW.id;

    DELETE FROM platform_sessions WHERE rowid IN (
        SELECT s.rowid FROM platform_sessions s JOIN platform_projects p ON p.id = s.project_id
        WHERE s.project_id = NEW.project_id AND s.user_id = NEW.user_id
          AND coalesce(json_extract(p.auth_policy, '$.maxSessions'), 10) > 0
        ORDER BY (NEW.device_id IS NOT NULL AND s.id = NEW.id) DESC,
                 s.created_at_ms DESC, (s.id = NEW.id) DESC, s.id DESC
        LIMIT -1 OFFSET coalesce((SELECT json_extract(auth_policy, '$.maxSessions')
                                  FROM platform_projects WHERE id = NEW.project_id), 10)
    );
END;

CREATE TRIGGER platform_project_catalog_delete AFTER DELETE ON platform_projects
BEGIN
    DELETE FROM platform_projects_search WHERE rowid=OLD.rowid;
    UPDATE platform_outbox SET project_id='',actor_id='',event='',audit_event='',audit_resource='',
        payload='{}',dispatched_at=strftime('%Y-%m-%dT%H:%M:%f+00:00','now')
    WHERE project_id=OLD.id;
END;

CREATE TRIGGER platform_videos_created AFTER INSERT ON platform_videos
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '', 'videos.' || NEW.id || '.create', 'video.create', 'video/' || NEW.id,
            NEW.response, NEW.created_at);
END;

CREATE TRIGGER platform_videos_updated AFTER UPDATE OF revision ON platform_videos
WHEN NEW.revision > OLD.revision
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '', 'videos.' || NEW.id || '.update', 'video.update', 'video/' || NEW.id,
            NEW.response, NEW.updated_at);
END;

CREATE TRIGGER platform_videos_deleted AFTER DELETE ON platform_videos
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (OLD.project_id, '', 'videos.' || OLD.id || '.delete', 'video.delete', 'video/' || OLD.id,
            OLD.response, OLD.updated_at);
END;

CREATE TRIGGER platform_video_renditions_created AFTER INSERT ON platform_video_renditions
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '',
            'videos.' || NEW.video_id || '.renditions.' || NEW.id || '.create',
            'rendition.create', 'video/' || NEW.video_id || '/rendition/' || NEW.id,
            NEW.response, NEW.created_at);
END;

CREATE TRIGGER platform_video_renditions_deleted AFTER DELETE ON platform_video_renditions
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (OLD.project_id, '',
            'videos.' || OLD.video_id || '.renditions.' || OLD.id || '.delete',
            'rendition.delete', 'video/' || OLD.video_id || '/rendition/' || OLD.id,
            OLD.response, OLD.updated_at);
END;

CREATE TRIGGER platform_video_captions_created AFTER INSERT ON platform_video_captions
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '',
            'videos.' || NEW.video_id || '.captions.' || NEW.id || '.create',
            'caption.create', 'video/' || NEW.video_id || '/caption/' || NEW.id,
            NEW.response, NEW.created_at);
END;

CREATE TRIGGER platform_video_captions_updated AFTER UPDATE OF revision ON platform_video_captions
WHEN NEW.revision > OLD.revision
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (NEW.project_id, '',
            'videos.' || NEW.video_id || '.captions.' || NEW.id || '.update',
            'caption.update', 'video/' || NEW.video_id || '/caption/' || NEW.id,
            NEW.response, NEW.updated_at);
END;

CREATE TRIGGER platform_video_captions_deleted AFTER DELETE ON platform_video_captions
BEGIN
    INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
    VALUES (OLD.project_id, '',
            'videos.' || OLD.video_id || '.captions.' || OLD.id || '.delete',
            'caption.delete', 'video/' || OLD.video_id || '/caption/' || OLD.id,
            OLD.response, OLD.updated_at);
END;

-- 9. Drop the scratch copies.
DROP TABLE platform_outbox_rebuild_event_log;
DROP TABLE platform_outbox_rebuild_realtime_acl;
DROP TABLE platform_outbox_rebuild_webhook_deliveries;
DROP TABLE platform_outbox_rebuild_function_origins;
DROP TABLE platform_outbox_rebuild_function_payloads;
DROP TABLE platform_outbox_rebuild_function_jobs;
DROP TABLE platform_outbox_rebuild_execution_links;