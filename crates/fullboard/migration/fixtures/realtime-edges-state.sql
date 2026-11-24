-- Realtime edge-case seed state.
--
-- Apply after the Worker migrations, before running the realtime edge-case
-- manifests. The same state is created by fixtures/realtime-edges-proof.mjs.
--
-- Projects:
--   parity-realtime-edges        guests allowed, presence and users enabled
--   parity-realtime-edges-deny   realtimeGuests = true
--
-- Synthetic key (both projects):
--   standard_parity_realtime_edges        digest 02bd3a4d…514e25
--   standard_parity_realtime_edges_deny   digest 2a60a48b…5d33fe
--
-- Session credentials are the base64 form the SDKs send:
--   {"id":"<user>","secret":"<secret>"}

INSERT INTO platform_projects (id, services, auth_policy, platform_hosts, project_metadata)
VALUES
    ('parity-realtime-edges',
     '{"realtime":true,"presences":true,"users":true,"account":true}',
     '{}',
     '[]',
     '{"$permissions":["read(\"any\")"]}'),
    ('parity-realtime-edges-deny',
     '{"realtime":true,"presences":true,"users":true,"account":true}',
     '{"realtimeGuests":true}',
     '[]',
     '{"$permissions":["read(\"any\")"]}'),
    ('parity-realtime-edges-guest-limit',
     '{"realtime":true,"presences":true,"users":true,"account":true}',
     '{}',
     '[]',
     '{"$permissions":["read(\"any\")"]}');

INSERT INTO platform_project_keys (project_id, secret_digest, scopes)
VALUES
    ('parity-realtime-edges',
     '02bd3a4dc9a706304002e29dd4f5f7aabdb80479b9c7355dd8a4cea648514e25',
     '["users.read","users.write","sessions.read","sessions.write","presences.read","presences.write","rows.read","rows.write"]'),
    ('parity-realtime-edges-deny',
     '2a60a48bf4981199b1ea5ef7dda4267f31bd700a62a0e300de69f62fb85d33fe',
     '["users.read","users.write","sessions.read","sessions.write","presences.read","presences.write","rows.read","rows.write"]');

INSERT INTO platform_users
    (project_id, id, enabled, password_reset_required, minimum_factors, prefs, account_profile)
VALUES
    ('parity-realtime-edges', 'edge-user', 1, 0, 1, '{}',
     '{"$id":"edge-user","$createdAt":"2026-01-01T00:00:00.000+00:00","$updatedAt":"2026-01-01T00:00:00.000+00:00","name":"Edge User","registration":"2026-01-01T00:00:00.000+00:00","email":"edge-user@parity.test","emailVerification":true,"status":true,"labels":[]}'),
    ('parity-realtime-edges', 'edge-limit', 1, 0, 1, '{}',
     '{"$id":"edge-limit","$createdAt":"2026-01-01T00:00:00.000+00:00","$updatedAt":"2026-01-01T00:00:00.000+00:00","name":"Edge Limit","registration":"2026-01-01T00:00:00.000+00:00","email":"edge-limit@parity.test","emailVerification":true,"status":true,"labels":[]}'),
    ('parity-realtime-edges', 'edge-presence', 1, 0, 1, '{}',
     '{"$id":"edge-presence","$createdAt":"2026-01-01T00:00:00.000+00:00","$updatedAt":"2026-01-01T00:00:00.000+00:00","name":"Edge Presence","registration":"2026-01-01T00:00:00.000+00:00","email":"edge-presence@parity.test","emailVerification":true,"status":true,"labels":[]}'),
    ('parity-realtime-edges', 'edge-revoke', 1, 0, 1, '{}',
     '{"$id":"edge-revoke","$createdAt":"2026-01-01T00:00:00.000+00:00","$updatedAt":"2026-01-01T00:00:00.000+00:00","name":"Edge Revoke","registration":"2026-01-01T00:00:00.000+00:00","email":"edge-revoke@parity.test","emailVerification":true,"status":true,"labels":[]}'),
    ('parity-realtime-edges', 'edge-mfa', 1, 0, 2, '{}',
     '{"$id":"edge-mfa","$createdAt":"2026-01-01T00:00:00.000+00:00","$updatedAt":"2026-01-01T00:00:00.000+00:00","name":"Edge MFA Pending","registration":"2026-01-01T00:00:00.000+00:00","email":"edge-mfa@parity.test","emailVerification":true,"status":true,"labels":[]}'),
    ('parity-realtime-edges', 'edge-mfa-ok', 1, 0, 2, '{}',
     '{"$id":"edge-mfa-ok","$createdAt":"2026-01-01T00:00:00.000+00:00","$updatedAt":"2026-01-01T00:00:00.000+00:00","name":"Edge MFA Complete","registration":"2026-01-01T00:00:00.000+00:00","email":"edge-mfa-ok@parity.test","emailVerification":true,"status":true,"labels":[]}'),
    ('parity-realtime-edges', 'edge-raise', 1, 0, 1, '{}',
     '{"$id":"edge-raise","$createdAt":"2026-01-01T00:00:00.000+00:00","$updatedAt":"2026-01-01T00:00:00.000+00:00","name":"Edge Raise","registration":"2026-01-01T00:00:00.000+00:00","email":"edge-raise@parity.test","emailVerification":true,"status":true,"labels":[]}'),
    ('parity-realtime-edges-deny', 'edge-guest', 1, 0, 1, '{}',
     '{"$id":"edge-guest","$createdAt":"2026-01-01T00:00:00.000+00:00","$updatedAt":"2026-01-01T00:00:00.000+00:00","name":"Edge Guest","registration":"2026-01-01T00:00:00.000+00:00","email":"edge-guest@parity.test","emailVerification":true,"status":true,"labels":[]}'),
    ('console', 'edge-console', 1, 0, 1, '{}',
     '{"$id":"edge-console","$createdAt":"2026-01-01T00:00:00.000+00:00","$updatedAt":"2026-01-01T00:00:00.000+00:00","name":"Edge Console","registration":"2026-01-01T00:00:00.000+00:00","email":"edge-console@parity.test","emailVerification":true,"status":true,"labels":[]}');

-- ---------------------------------------------------------------------------
-- Console live tail (`console.tail.<projectId>`).
--
--   parity-realtime-tail        admin-mode console sessions only
--   parity-realtime-tail-org    console organization owning it
--   edge-console                console account with a confirmed developer
--                               membership in that organization
--   tail-user                   ordinary project user (tail must refuse it)
--
-- The project's read permissions name the organization roles the console
-- membership carries, as a project created from the Console does. The same
-- synthetic key as `parity-realtime-edges` is bound to this project so a
-- mutation can be made over HTTP while a tail is open.
-- ---------------------------------------------------------------------------

INSERT INTO platform_projects (id, services, auth_policy, platform_hosts, project_metadata)
VALUES
    ('parity-realtime-tail',
     '{"realtime":true,"presences":true,"users":true,"account":true,"databases":true,"teams":true}',
     '{}',
     '[]',
     '{"teamId":"parity-realtime-tail-org","$permissions":["read(\"team:parity-realtime-tail-org/owner\")","read(\"team:parity-realtime-tail-org/developer\")","read(\"team:parity-realtime-tail-org/project-parity-realtime-tail-developer\")"]}');

INSERT INTO platform_project_keys (project_id, secret_digest, scopes)
VALUES
    ('parity-realtime-tail',
     '02bd3a4dc9a706304002e29dd4f5f7aabdb80479b9c7355dd8a4cea648514e25',
     '["users.read","users.write","sessions.read","sessions.write","presences.read","presences.write","rows.read","rows.write","documents.read","documents.write","databases.read","databases.write","collections.read","collections.write","attributes.read","attributes.write","tables.read","tables.write","columns.read","columns.write"]');

INSERT INTO platform_teams (project_id, id, name, prefs, created_at, updated_at)
VALUES
    ('console', 'parity-realtime-tail-org', 'Parity Realtime Tail', '{}',
     '2026-01-01T00:00:00.000+00:00', '2026-01-01T00:00:00.000+00:00');

INSERT INTO platform_memberships
    (project_id, id, team_id, user_id, roles, confirmed, created_at, updated_at, invited_at, joined_at)
VALUES
    ('console', 'edge-console-tail-membership', 'parity-realtime-tail-org', 'edge-console',
     '["developer"]', 1,
     '2026-01-01T00:00:00.000+00:00', '2026-01-01T00:00:00.000+00:00',
     '2026-01-01T00:00:00.000+00:00', '2026-01-01T00:00:00.000+00:00');

INSERT INTO platform_users
    (project_id, id, enabled, password_reset_required, minimum_factors, prefs, account_profile)
VALUES
    ('parity-realtime-tail', 'tail-user', 1, 0, 1, '{}',
     '{"$id":"tail-user","$createdAt":"2026-01-01T00:00:00.000+00:00","$updatedAt":"2026-01-01T00:00:00.000+00:00","name":"Tail User","registration":"2026-01-01T00:00:00.000+00:00","email":"tail-user@parity.test","emailVerification":true,"status":true,"labels":[]}');

INSERT INTO platform_sessions
    (project_id, user_id, id, secret_digest, created_at_ms, expires_at_ms, factors)
VALUES
    ('parity-realtime-tail', 'tail-user', 'tail-user-session',
     '9e4895c633e2eefe67c796d3fb6451863cb242d1216f300f8bc7bcbd383210a6',
     1700000000000, 4070908800000, 1);

-- Schema tail proof: an empty database and collection so the console tail event
-- family can be produced by one attribute creation, with no setup events after
-- the socket opens.
INSERT INTO platform_database_catalog (project_id, id, type, response)
VALUES
    ('parity-realtime-tail', 'tail-db', 'legacy',
     '{"$id":"tail-db","$sequence":"4600","$createdAt":"2026-01-01T00:00:00.000+00:00","$updatedAt":"2026-01-01T00:00:00.000+00:00","name":"tail-db","description":"","enabled":true,"type":"legacy","status":"ready"}');

INSERT INTO platform_collection_catalog (project_id, database_id, id, source_sequence, response)
VALUES
    ('parity-realtime-tail', 'tail-db', 'tail-items', 4700,
     '{"$id":"tail-items","$sequence":"4700","$createdAt":"2026-01-01T00:00:00.000+00:00","$updatedAt":"2026-01-01T00:00:00.000+00:00","$permissions":[],"databaseId":"tail-db","name":"Tail items","description":"","enabled":true,"documentSecurity":true,"bytesMax":65535,"bytesUsed":0,"indexes":[],"attributes":[]}');

-- 2099-01-01T00:00:00.000Z expiry keeps the fixtures independent of the run date.
INSERT INTO platform_sessions
    (project_id, user_id, id, secret_digest, created_at_ms, expires_at_ms, factors)
VALUES
    ('parity-realtime-edges', 'edge-user', 'edge-user-session',
     '541224ed59a2164379da4ff2bd403dccdc82f6a357ecd6dc5812a540971df45c',
     1700000000000, 4070908800000, 1),
    ('parity-realtime-edges', 'edge-limit', 'edge-limit-session',
     '2e2f93b5d1a92802d98330c1d7c1dc4a4e3c4b1f0dad101668cedc7e59e196a8',
     1700000000000, 4070908800000, 1),
    ('parity-realtime-edges', 'edge-presence', 'edge-presence-session',
     'dbfc46e3c2f37ed0df650698280076a201d62932909814f1a789a089b45cd987',
     1700000000000, 4070908800000, 1),
    ('parity-realtime-edges', 'edge-revoke', 'edge-revoke-session',
     '924754ceea1c31d4da4929b26d1a22a61d415fb7896927e8da81c941a74ab157',
     1700000000000, 4070908800000, 1),
    ('parity-realtime-edges', 'edge-mfa', 'edge-mfa-session',
     '942c0e3d6a041b1ad765edec6ace759ca97f2faad23bf02cc8fa4e74b38c0561',
     1700000000000, 4070908800000, 1),
    ('parity-realtime-edges', 'edge-mfa-ok', 'edge-mfa-ok-session',
     '680871d2117fdb0c84f7c994976141096e9955d0ace82d1bf78e32aa7e7c6543',
     1700000000000, 4070908800000, 2),
    ('parity-realtime-edges', 'edge-raise', 'edge-raise-session',
     '66693d2306ef7b28ae442e4a7cd1863a43b3ebcaa34e8b5df0d693be7763d8d8',
     1700000000000, 4070908800000, 1),
    ('parity-realtime-edges-deny', 'edge-guest', 'edge-guest-session',
     '19c466ad7e78ec052f70058a88d260582b6534c9f1ccd8385dd37356ec06745b',
     1700000000000, 4070908800000, 1),
    ('console', 'edge-console', 'edge-console-session',
     '2da73590fec5297b1f2f579563bc335ea58f6d1ea4d5595376732ccb2b1951df',
     1700000000000, 4070908800000, 1);