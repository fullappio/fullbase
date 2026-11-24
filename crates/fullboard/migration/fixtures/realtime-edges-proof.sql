-- Realtime edge-case proof checks.
--
-- Run against the candidate D1 state after realtime-edges-proof.mjs (or after
-- the seven manifests from realtime-edges-proof.md). Expected values are noted
-- next to each query.

-- 1. Presence rows are released on disconnect and on session revocation.
SELECT count(*) AS remaining FROM platform_presences
WHERE (project_id,id) IN (
    ('parity-realtime-edges','edge-presence-socket'),
    ('parity-realtime-edges','edge-revoke-socket'),
    ('parity-realtime-edges','edge-raise-socket')
);
-- 0

-- 2. The presence holds went with them.
SELECT count(*) AS remaining FROM platform_presence_holds
WHERE project_id = 'parity-realtime-edges'
  AND presence_id IN ('edge-presence-socket','edge-revoke-socket','edge-raise-socket');
-- 0

-- 3. Disconnect and revocation each produced their delete event. The
--    minimum-factor update adds the third.
SELECT event, count(*) AS events FROM platform_outbox
WHERE project_id = 'parity-realtime-edges'
  AND event LIKE 'presences.%'
GROUP BY event
ORDER BY event;
-- presences.edge-presence-socket.delete | 1
-- presences.edge-presence-socket.upsert | 1
-- presences.edge-raise-socket.delete    | 1
-- presences.edge-raise-socket.upsert    | 1
-- presences.edge-revoke-socket.delete    | 1
-- presences.edge-revoke-socket.upsert    | 1

-- 4. The revoked session is gone; the fixture sessions remain.
SELECT user_id, id FROM platform_sessions
WHERE project_id = 'parity-realtime-edges'
ORDER BY user_id;
-- edge-limit    | edge-limit-session
-- edge-mfa      | edge-mfa-session
-- edge-mfa-ok   | edge-mfa-ok-session
-- edge-presence | edge-presence-session
-- edge-raise    | edge-raise-session
-- edge-user     | edge-user-session
-- (no edge-revoke-session)

-- 5. The console tail is a read path: it never writes `console.tail` events of
--    its own, while the project events it streamed are in the outbox.
SELECT count(*) AS tails FROM platform_outbox
WHERE project_id = 'parity-realtime-tail' AND event LIKE 'console.tail%';
-- 0

SELECT event FROM platform_outbox
WHERE project_id = 'parity-realtime-tail'
  AND (event LIKE 'users.%' OR event LIKE 'databases.%')
ORDER BY id;
-- databases.tail-db.collections.tail-items.attributes.title.create
-- users.tail-created.create
-- users.tail-shape-1.create
-- databases.tail-db.collections.tail-items.attributes.note.create
-- users.tail-transfer-1.create
-- users.tail-revoke-1.create
-- users.tail-revoke-2.create

-- 6. The 128-guest cap did not leave presence or socket rows in its project.
SELECT count(*) AS rows FROM platform_presences WHERE project_id = 'parity-realtime-edges-guest-limit';
-- 0