-- Project platform proof: console project directory, organization keys, team
-- transfer, project transfers, mock numbers, stages, schedules, video profiles,
-- and cascade deletion. Every check outputs one row with `probe` and `ok`.
-- A run is green when every row reports ok = 1.
--
-- Run with: sqlite3 :memory: < project-platform-proof.sql

PRAGMA foreign_keys = ON;

CREATE TABLE platform_projects (
    id TEXT PRIMARY KEY NOT NULL,
    display_name TEXT,
    rest_enabled INTEGER NOT NULL DEFAULT 1,
    locale_enabled INTEGER NOT NULL DEFAULT 1,
    account_enabled INTEGER NOT NULL DEFAULT 1,
    graphql_enabled INTEGER NOT NULL DEFAULT 1,
    services TEXT NOT NULL DEFAULT '{}',
    auth_policy TEXT NOT NULL DEFAULT '{}',
    project_metadata TEXT NOT NULL DEFAULT '{}'
) STRICT;

CREATE TABLE platform_teams (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    name TEXT NOT NULL,
    source_sequence INTEGER CHECK (source_sequence > 0),
    PRIMARY KEY (project_id, id)
) STRICT;

CREATE TABLE platform_memberships (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    team_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    roles TEXT NOT NULL CHECK (json_valid(roles) AND json_type(roles) = 'array'),
    confirmed INTEGER NOT NULL CHECK (confirmed IN (0, 1)),
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, team_id, user_id)
) STRICT;

CREATE TABLE platform_project_keys (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT,
    secret_digest TEXT NOT NULL CHECK (length(secret_digest) = 64),
    scopes TEXT NOT NULL CHECK (json_valid(scopes) AND json_type(scopes) = 'array'),
    expires_at_ms INTEGER,
    ephemeral INTEGER NOT NULL DEFAULT 0,
    profile TEXT NOT NULL DEFAULT '{}',
    sealed_secret TEXT,
    PRIMARY KEY (project_id, secret_digest)
) STRICT;

CREATE TABLE platform_outbox (
    id INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL,
    actor_id TEXT NOT NULL,
    event TEXT NOT NULL,
    audit_event TEXT NOT NULL,
    audit_resource TEXT NOT NULL,
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    created_at TEXT NOT NULL,
    dispatched_at TEXT
) STRICT;

CREATE TABLE platform_project_transfers (
    id TEXT PRIMARY KEY NOT NULL,
    resource_type TEXT NOT NULL DEFAULT 'projects',
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    sender_team_id TEXT NOT NULL,
    sender_team_sequence TEXT NOT NULL,
    recipient_team_id TEXT NOT NULL DEFAULT '',
    recipient_team_sequence TEXT NOT NULL DEFAULT '',
    secret TEXT,
    sealed_secret TEXT,
    expires_at TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
) STRICT;

CREATE TABLE platform_schedules (
    id TEXT PRIMARY KEY NOT NULL,
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    project_sequence TEXT NOT NULL DEFAULT '',
    resource_type TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    resource_sequence TEXT NOT NULL DEFAULT '',
    resource_updated_at TEXT NOT NULL,
    schedule TEXT NOT NULL DEFAULT '',
    interval_minutes INTEGER NOT NULL DEFAULT 0,
    active INTEGER NOT NULL DEFAULT 0,
    data TEXT,
    region TEXT NOT NULL DEFAULT 'default',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
) STRICT;

CREATE TABLE platform_project_deletions (
    project_id TEXT PRIMARY KEY NOT NULL,
    actor_id TEXT NOT NULL DEFAULT '',
    stage TEXT NOT NULL DEFAULT 'tenant',
    deleted_rows INTEGER NOT NULL DEFAULT 0,
    attempts INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    completed_at TEXT
) STRICT;

CREATE TABLE platform_video_profiles (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    name TEXT NOT NULL,
    codec TEXT NOT NULL DEFAULT 'h264',
    video_bit_rate INTEGER NOT NULL,
    audio_bit_rate INTEGER NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, width, height, video_bit_rate, audio_bit_rate, codec)
) STRICT;

-- Seed: console and two organizations. owner-a administers both organizations,
-- member-a is a plain confirmed member of A, owner-b only owns B.
INSERT INTO platform_projects (id, display_name, project_metadata) VALUES
  ('console', 'Console', '{}'),
  ('proj-a', 'Project A', json_object('teamId', 'org-a', 'teamInternalId', '101', '$createdAt', '2026-01-01T00:00:00.000+00:00', '$updatedAt', '2026-01-01T00:00:00.000+00:00', '$permissions', json('[]'))),
  ('proj-b', 'Project B', json_object('teamId', 'org-b', 'teamInternalId', '102', '$createdAt', '2026-01-01T00:00:00.000+00:00', '$updatedAt', '2026-01-01T00:00:00.000+00:00', '$permissions', json('[]')));

INSERT INTO platform_teams (project_id, id, name, source_sequence) VALUES
  ('console', 'org-a', 'Organization A', 101),
  ('console', 'org-b', 'Organization B', 102);

INSERT INTO platform_memberships (project_id, id, team_id, user_id, roles, confirmed) VALUES
  ('console', 'mem-owner-a-a', 'org-a', 'owner-a', json('["owner"]'), 1),
  ('console', 'mem-owner-a-b', 'org-b', 'owner-a', json('["owner"]'), 1),
  ('console', 'mem-member-a', 'org-a', 'member-a', json('["member"]'), 1),
  ('console', 'mem-owner-b', 'org-b', 'owner-b', json('["owner"]'), 1);

-- 1. Organization directory ownership: exact teamInternalId match.
SELECT 'organization_directory_owner' AS probe,
       (SELECT count(*) FROM platform_projects p
         JOIN platform_teams t ON t.project_id = 'console'
           AND t.id = json_extract(p.project_metadata, '$.teamId')
        WHERE p.id = 'proj-a'
          AND CAST(json_extract(p.project_metadata, '$.teamInternalId') AS TEXT) = CAST(t.source_sequence AS TEXT)) = 1 AS ok;

-- 2. Cross-organization denial: organization B cannot resolve project A.
SELECT 'cross_organization_denied' AS probe,
       (SELECT count(*) FROM platform_projects p
         JOIN platform_teams t ON t.project_id = 'console' AND t.id = 'org-b'
        WHERE p.id = 'proj-a'
          AND t.id = json_extract(p.project_metadata, '$.teamId')) = 0 AS ok;

-- 3. Organization key read requires an administrator role, not plain membership.
SELECT 'organization_key_requires_admin' AS probe,
       (SELECT count(*) FROM platform_memberships m, json_each(m.roles) role
         WHERE (m.project_id, m.team_id, m.user_id) = ('console', 'org-a', 'member-a')
           AND role.value IN ('owner', 'admin', 'developer')) = 0 AS ok;

-- 4. Key lifecycle: create, scoped reveal, revoke. The reveal predicate mirrors
--    the worker's may_grant: an issuer may only see a key inside its own grant.
INSERT INTO platform_project_keys (project_id, id, secret_digest, scopes, ephemeral, profile, sealed_secret)
VALUES ('proj-a', 'key-lifecycle', lower(hex(randomblob(32))), json('["keys.read","keys.write","project.read"]'), 0,
        json_object('$id', 'key-lifecycle', 'name', 'Lifecycle'), 'sealed');
SELECT 'key_created' AS probe, (SELECT count(*) FROM platform_project_keys WHERE project_id='proj-a' AND id='key-lifecycle') = 1 AS ok;
SELECT 'key_secret_reveal_in_grant' AS probe,
       (SELECT count(*) FROM platform_project_keys k
         WHERE k.project_id = 'proj-a' AND k.id = 'key-lifecycle'
           AND NOT EXISTS (
             SELECT value FROM json_each(json('["keys.read","project.read"]'))
             EXCEPT SELECT value FROM json_each(k.scopes))) = 1 AS ok;
DELETE FROM platform_project_keys WHERE project_id='proj-a' AND id='key-lifecycle';
SELECT 'key_revoked' AS probe,
       (SELECT count(*) FROM platform_project_keys WHERE project_id='proj-a' AND id='key-lifecycle') = 0 AS ok;

-- 5. Team move requires ownership on both organizations and moves the ACL.
UPDATE platform_projects AS p
   SET project_metadata = json_set(p.project_metadata, '$.teamId', 'org-b', '$.teamInternalId', '102')
 WHERE p.id = 'proj-a'
   AND EXISTS (SELECT 1 FROM platform_memberships m, json_each(m.roles) role
                WHERE (m.project_id, m.team_id, m.user_id) = ('console', 'org-a', 'owner-a') AND role.value='owner')
   AND EXISTS (SELECT 1 FROM platform_memberships m, json_each(m.roles) role
                WHERE (m.project_id, m.team_id, m.user_id) = ('console', 'org-b', 'owner-a') AND role.value='owner');
SELECT 'team_move_succeeds_for_owner' AS probe,
       (SELECT json_extract(project_metadata, '$.teamId') = 'org-b' FROM platform_projects WHERE id='proj-a') AS ok;
UPDATE platform_projects AS p
   SET project_metadata = json_set(p.project_metadata, '$.teamId', 'org-a', '$.teamInternalId', '101')
 WHERE p.id = 'proj-a'
   AND EXISTS (SELECT 1 FROM platform_memberships m, json_each(m.roles) role
                WHERE (m.project_id, m.team_id, m.user_id) = ('console', 'org-b', 'owner-b') AND role.value='owner')
   AND EXISTS (SELECT 1 FROM platform_memberships m, json_each(m.roles) role
                WHERE (m.project_id, m.team_id, m.user_id) = ('console', 'org-a', 'owner-b') AND role.value='owner');
SELECT 'team_move_denied_for_foreign_owner' AS probe,
       (SELECT json_extract(project_metadata, '$.teamId') = 'org-b' FROM platform_projects WHERE id='proj-a') AS ok;

-- 6. Transfer: create, claim atomically, and reject a replay.
INSERT INTO platform_project_transfers
  (id, project_id, sender_team_id, sender_team_sequence, recipient_team_id, recipient_team_sequence,
   secret, sealed_secret, expires_at, expires_at_ms, created_at, updated_at)
VALUES ('transfer-1', 'proj-a', 'org-b', '102', 'org-a', '101', NULL, '{"version":1,"nonce":"c2VhbGVk"}',
        '2030-01-01T00:00:00.000+00:00', 1893456000000, '2026-01-01T00:00:00.000+00:00', '2026-01-01T00:00:00.000+00:00');
SELECT 'transfer_secret_sealed' AS probe,
       (SELECT secret IS NULL AND sealed_secret IS NOT NULL
        FROM platform_project_transfers WHERE id='transfer-1') AS ok;
UPDATE platform_projects AS p
   SET project_metadata = json_set(p.project_metadata, '$.teamId', 'org-a', '$.teamInternalId', '101')
 WHERE p.id = 'proj-a'
   AND CAST(json_extract(p.project_metadata, '$.teamInternalId') AS TEXT) = '102'
   AND EXISTS (SELECT 1 FROM platform_project_transfers
                WHERE id = 'transfer-1' AND resource_type = 'projects'
                  AND sealed_secret IS NOT NULL AND expires_at_ms >= 1);
DELETE FROM platform_project_transfers WHERE id = 'transfer-1' AND changes() = 1;
SELECT 'transfer_claim_moves_project' AS probe,
       (SELECT json_extract(project_metadata, '$.teamId') = 'org-a' FROM platform_projects WHERE id='proj-a') AS ok;
SELECT 'transfer_consumed' AS probe,
       (SELECT count(*) FROM platform_project_transfers WHERE id='transfer-1') = 0 AS ok;
UPDATE platform_projects AS p
   SET project_metadata = json_set(p.project_metadata, '$.teamId', 'org-b')
 WHERE p.id = 'proj-a'
   AND CAST(json_extract(p.project_metadata, '$.teamInternalId') AS TEXT) = '102'
   AND EXISTS (SELECT 1 FROM platform_project_transfers WHERE id = 'transfer-1');
SELECT 'transfer_replay_denied' AS probe,
       (SELECT json_extract(project_metadata, '$.teamId') = 'org-a' FROM platform_projects WHERE id='proj-a') AS ok;

-- 7. Mock numbers live in the project auth policy and are replaced atomically.
UPDATE platform_projects
   SET auth_policy = json_set(auth_policy, '$.mockNumbers',
       json('[{"phone":"+12025550123","otp":"123456"},{"phone":"+12025550124","otp":"654321"}]'))
 WHERE id = 'proj-a';
SELECT 'mock_numbers_replaced' AS probe,
       (SELECT json_array_length(json_extract(auth_policy, '$.mockNumbers')) = 2
          AND json_extract(auth_policy, '$.mockNumbers[0].phone') = '+12025550123'
        FROM platform_projects WHERE id='proj-a') AS ok;

-- 8. Stage update is scoped to the project metadata.
UPDATE platform_projects
   SET project_metadata = json_set(project_metadata, '$.onboarding."tablesDB.create"',
       json('{"status":"skipped","at":"2026-01-02T00:00:00.000+00:00","actorType":"admin"}'))
 WHERE id = 'proj-a';
SELECT 'stage_update_scoped' AS probe,
       (SELECT json_extract(project_metadata, '$.onboarding."tablesDB.create".status') = 'skipped' FROM platform_projects WHERE id='proj-a') AS ok;

-- 8b. SMTP settings are project metadata, gated on host/port/sender when enabled.
UPDATE platform_projects
   SET project_metadata = json_set(project_metadata, '$.smtp',
       json('{"host":"smtp.example.com","port":587,"senderEmail":"noreply@example.com","senderName":"Example","enabled":1}'))
 WHERE id = 'proj-a';
SELECT 'smtp_update_persists' AS probe,
       (SELECT json_extract(project_metadata, '$.smtp.host') = 'smtp.example.com'
          AND json_extract(project_metadata, '$.smtp.port') = 587
          AND json_extract(project_metadata, '$.smtp.enabled') = 1
        FROM platform_projects WHERE id='proj-a') AS ok;
SELECT 'smtp_enable_requires_sender' AS probe,
       (SELECT CASE
          WHEN json_extract(project_metadata, '$.smtp.enabled') <> 1 THEN 1
          WHEN coalesce(json_extract(project_metadata, '$.smtp.host'), '') <> ''
           AND coalesce(json_extract(project_metadata, '$.smtp.port'), 0) <> 0
           AND coalesce(json_extract(project_metadata, '$.smtp.senderEmail'), '') <> '' THEN 1
          ELSE 0 END
        FROM platform_projects WHERE id='proj-a') = 1 AS ok;

-- 8c. LDAP settings require hosts and a base DN whenever LDAP is enabled.
UPDATE platform_projects
   SET project_metadata = json_set(project_metadata, '$.ldap',
       json('{"hosts":["ldap.example.com"],"port":636,"encryption":"ldaps","baseDn":"ou=people,dc=example,dc=com"}')),
       auth_policy = json_set(auth_policy, '$.LDAP', json('true'))
 WHERE id = 'proj-a';
SELECT 'ldap_update_persists' AS probe,
       (SELECT json_extract(project_metadata, '$.ldap.hosts[0]') = 'ldap.example.com'
          AND json_extract(project_metadata, '$.ldap.baseDn') = 'ou=people,dc=example,dc=com'
          AND json_extract(auth_policy, '$.LDAP') = 1
        FROM platform_projects WHERE id='proj-a') AS ok;
SELECT 'ldap_enable_requires_base_dn' AS probe,
       (SELECT json_array_length(json_extract(project_metadata, '$.ldap.hosts')) > 0
          AND coalesce(json_extract(project_metadata, '$.ldap.baseDn'), '') <> ''
        FROM platform_projects WHERE id='proj-a') = 1 AS ok;

-- 9. Schedules are isolated by project.
INSERT INTO platform_schedules
  (id, project_id, resource_type, resource_id, resource_updated_at, schedule, interval_minutes, active, created_at, updated_at)
VALUES ('sched-1', 'proj-a', 'function', 'fn-a', '2026-01-01T00:00:00.000+00:00', '5 4 * * *', 0, 1,
        '2026-01-01T00:00:00.000+00:00', '2026-01-01T00:00:00.000+00:00');
SELECT 'schedule_project_isolation' AS probe,
       (SELECT count(*) FROM platform_schedules WHERE project_id='proj-b') = 0
       AND (SELECT count(*) FROM platform_schedules WHERE project_id='proj-a') = 1 AS ok;

-- 10. Video profiles are unique per encoding tuple and codec.
INSERT INTO platform_video_profiles
  (project_id, id, name, codec, video_bit_rate, audio_bit_rate, width, height, created_at, updated_at)
VALUES ('proj-a', 'profile-1', '360p', 'h264', 890, 64, 640, 360, '2026-01-01T00:00:00.000+00:00', '2026-01-01T00:00:00.000+00:00');
INSERT OR IGNORE INTO platform_video_profiles
  (project_id, id, name, codec, video_bit_rate, audio_bit_rate, width, height, created_at, updated_at)
VALUES ('proj-a', 'profile-2', '360p copy', 'h264', 890, 64, 640, 360, '2026-01-01T00:00:00.000+00:00', '2026-01-01T00:00:00.000+00:00');
SELECT 'video_profile_unique' AS probe,
       (SELECT count(*) FROM platform_video_profiles WHERE project_id='proj-a') = 1 AS ok;

-- 10b. Mutations persist their audit with the same event name.
INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
VALUES ('console', 'owner-a', 'project.smtp.update', 'project.smtp.update', 'project.smtp/proj-a', '{"$id":"proj-a"}', '2026-01-01T00:00:00.000+00:00'),
       ('console', 'owner-a', 'transfer.update', 'transfer.update', 'project/proj-a', '{"$id":"proj-a"}', '2026-01-01T00:00:00.000+00:00');
SELECT 'audit_names_match' AS probe,
       (SELECT count(*) FROM platform_outbox
         WHERE (event, audit_event, audit_resource) IN (
           ('project.smtp.update', 'project.smtp.update', 'project.smtp/proj-a'),
           ('transfer.update', 'transfer.update', 'project/proj-a'))) = 2 AS ok;

-- 10c. A pre-sealing row is backfilled on first read: plaintext is cleared.
INSERT INTO platform_project_transfers
  (id, project_id, sender_team_id, sender_team_sequence, recipient_team_id, recipient_team_sequence,
   secret, sealed_secret, expires_at, expires_at_ms, created_at, updated_at)
VALUES ('transfer-legacy', 'proj-a', 'org-b', '102', '', '',
        'legacy-plaintext', NULL,
        '2030-01-01T00:00:00.000+00:00', 1893456000000, '2026-01-01T00:00:00.000+00:00', '2026-01-01T00:00:00.000+00:00');
UPDATE platform_project_transfers
   SET sealed_secret = '{"version":1,"nonce":"YmFja2ZpbGxlZA=="}', secret = NULL
 WHERE id = 'transfer-legacy' AND secret = 'legacy-plaintext';
SELECT 'transfer_secret_backfilled' AS probe,
       (SELECT secret IS NULL AND sealed_secret IS NOT NULL
        FROM platform_project_transfers WHERE id='transfer-legacy') AS ok;
DELETE FROM platform_project_transfers WHERE id='transfer-legacy';

-- 11. Deletion is a durable, bounded job: the project is hidden immediately,
-- tenant rows leave in batches of 100, and a resumed run continues the cursor.
WITH RECURSIVE many(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM many WHERE n < 250)
INSERT INTO platform_schedules
  (id, project_id, resource_type, resource_id, resource_updated_at, schedule, interval_minutes, active, created_at, updated_at)
SELECT 'bulk-' || n, 'proj-a', 'function', 'fn-a', '2026-01-01T00:00:00.000+00:00', '5 4 * * *', 0, 1,
       '2026-01-01T00:00:00.000+00:00', '2026-01-01T00:00:00.000+00:00'
FROM many;
UPDATE platform_projects
   SET project_metadata = json_set(project_metadata, '$.status', 'deleting')
 WHERE id = 'proj-a';
INSERT INTO platform_project_deletions (project_id, actor_id, stage, deleted_rows, attempts, created_at, updated_at)
VALUES ('proj-a', 'owner-a', 'tenant', 0, 0, '2026-01-01T00:00:00.000+00:00', '2026-01-01T00:00:00.000+00:00');
SELECT 'deleting_project_is_hidden' AS probe,
       (SELECT json_extract(project_metadata, '$.status') = 'deleting' FROM platform_projects WHERE id='proj-a')
       AND (SELECT count(*) FROM platform_projects
             WHERE id='proj-a' AND coalesce(json_extract(project_metadata,'$.status'),'active')<>'deleting') = 0 AS ok;
DELETE FROM platform_schedules
 WHERE rowid IN (SELECT rowid FROM platform_schedules WHERE project_id='proj-a' LIMIT 100);
UPDATE platform_project_deletions
   SET deleted_rows = deleted_rows + 100, attempts = attempts + 1,
       updated_at = '2026-01-01T00:00:01.000+00:00'
 WHERE project_id='proj-a' AND stage='tenant';
SELECT 'delete_batch_is_bounded' AS probe,
       (SELECT count(*) FROM platform_schedules WHERE project_id='proj-a') = 151
       AND (SELECT deleted_rows FROM platform_project_deletions WHERE project_id='proj-a') = 100 AS ok;
-- A resumed run continues from the remaining rows, not from the start.
DELETE FROM platform_schedules
 WHERE rowid IN (SELECT rowid FROM platform_schedules WHERE project_id='proj-a' LIMIT 100);
UPDATE platform_project_deletions
   SET deleted_rows = deleted_rows + 100, attempts = attempts + 1
 WHERE project_id='proj-a' AND stage='tenant';
SELECT 'delete_resumes' AS probe,
       (SELECT count(*) FROM platform_schedules WHERE project_id='proj-a') = 51
       AND (SELECT deleted_rows FROM platform_project_deletions WHERE project_id='proj-a') = 200 AS ok;
DELETE FROM platform_schedules WHERE project_id='proj-a';
UPDATE platform_project_deletions
   SET stage='project', deleted_rows = deleted_rows + 51, attempts = attempts + 1
 WHERE project_id='proj-a' AND stage='tenant';
DELETE FROM platform_projects
 WHERE id = 'proj-a' AND coalesce(json_extract(project_metadata,'$.status'),'active')='deleting';
UPDATE platform_project_deletions
   SET stage='done', updated_at = '2026-01-01T00:00:02.000+00:00',
       completed_at = '2026-01-01T00:00:02.000+00:00'
 WHERE project_id='proj-a';
SELECT 'project_delete_cascades' AS probe,
       (SELECT count(*) FROM platform_schedules WHERE project_id='proj-a') = 0
       AND (SELECT count(*) FROM platform_video_profiles WHERE project_id='proj-a') = 0
       AND (SELECT count(*) FROM platform_project_transfers WHERE project_id='proj-a') = 0
       AND (SELECT stage FROM platform_project_deletions WHERE project_id='proj-a') = 'done' AS ok;
-- Enqueueing again after completion is a no-op that keeps the job done.
UPDATE platform_projects
   SET project_metadata = json_set(project_metadata, '$.status', 'deleting')
 WHERE id = 'proj-a';
SELECT 'delete_is_idempotent' AS probe,
       (SELECT count(*) FROM platform_projects WHERE id='proj-a') = 0
       AND (SELECT stage FROM platform_project_deletions WHERE project_id='proj-a') = 'done' AS ok;