-- Realtime admin mode and impersonation proof.
--
-- Run against the candidate D1 state after the WebSocket manifests:
--   realtime-admin-impersonation.json       (reference and candidate)
--   realtime-admin-impersonation-proof.json (candidate only)
--
-- Expected values are noted next to each query.

-- 1. Both projects belong to the console organization that grants the admin
--    memberships. No project may be attached to the other organization.
SELECT p.id, json_extract(p.project_metadata, '$.teamId') AS team_id,
       json_extract(p.project_metadata, '$.teamInternalId') AS team_sequence,
       json_extract(p.project_metadata, '$.$permissions') AS read_permissions
FROM platform_projects p
WHERE p.id IN ('parity-admin-a', 'parity-admin-b')
ORDER BY p.id;
-- parity-admin-a | parity-admin-org-a | 4300 | ["read(\"team:parity-admin-org-a/owner\")", ...]
-- parity-admin-b | parity-admin-org-a | 4300 | ["read(\"team:parity-admin-org-a/owner\")", ...]

-- 2. Console memberships drive admin roles. The restricted member only holds a
--    role for project B; the blocked target keeps the membership but is disabled.
SELECT m.user_id, m.team_id, m.roles, m.confirmed, u.enabled
FROM platform_memberships m
JOIN platform_users u ON (u.project_id, u.id) = (m.project_id, m.user_id)
WHERE m.project_id = 'console'
  AND m.user_id IN ('admin-root', 'admin-restricted', 'admin-stranger', 'admin-actor',
                    'admin-target', 'admin-blocked-target')
ORDER BY m.user_id;
-- admin-actor            | parity-admin-org-a | ["developer"]                    | 1 | 1
-- admin-blocked-target   | parity-admin-org-a | ["developer"]                    | 1 | 0
-- admin-restricted       | parity-admin-org-a | ["project-parity-admin-b-developer"] | 1 | 1
-- admin-root             | parity-admin-org-a | ["owner"]                        | 1 | 1
-- admin-target           | parity-admin-org-a | ["developer"]                    | 1 | 1
-- (no row for admin-stranger)

-- 3. Project users and sessions used by project-mode impersonation. The target
--    must belong to the socket's own project; the foreign user only exists in B.
SELECT u.project_id, u.id, u.enabled, json_extract(u.account_profile, '$.impersonator') AS impersonator,
       count(s.id) AS sessions
FROM platform_users u
LEFT JOIN platform_sessions s ON (s.project_id, s.user_id) = (u.project_id, u.id)
WHERE (u.project_id = 'parity-admin-a' AND u.id LIKE 'admin-user-%')
   OR (u.project_id = 'parity-admin-b' AND u.id = 'admin-user-foreign')
GROUP BY u.project_id, u.id
ORDER BY u.project_id, u.id;
-- parity-admin-a | admin-user-actor   | 1 | 1 | 1
-- parity-admin-a | admin-user-bob     | 1 | 0 | 1
-- parity-admin-a | admin-user-blocked | 0 | 0 | 1
-- parity-admin-a | admin-user-carol   | 1 | 0 | 1
-- parity-admin-a | admin-user-plain   | 1 | 0 | 1
-- parity-admin-b | admin-user-foreign | 1 | 0 | 1

-- 4. The standard project keys that admin mode accepts or refuses. Only the
--    read, writer and reader keys of each project exist; the narrow key holds
--    no event-family read scope, and project B's keys never appear under A.
SELECT k.project_id, coalesce(k.id, '(legacy)') AS key_id, k.secret_digest, k.scopes
FROM platform_project_keys k
WHERE k.project_id IN ('parity-admin-a', 'parity-admin-b')
ORDER BY k.project_id, k.scopes;
-- parity-admin-a | (legacy) | <sha256 of standard_synthetic_parity_admin_a_narrow> | ["project.read"]
-- parity-admin-a | (legacy) | <sha256 of standard_synthetic_parity_admin_a_reader> | ["documents.read","rows.read","files.read","users.read","teams.read","presences.read"]
-- parity-admin-a | (legacy) | <sha256 of standard_synthetic_parity_admin_a_writer> | ["documents.read","documents.write","users.read"]
-- parity-admin-b | (legacy) | <sha256 of standard_synthetic_parity_admin_b_narrow> | ["project.read"]
-- parity-admin-b | (legacy) | <sha256 of standard_synthetic_parity_admin_b_reader> | ["documents.read","rows.read","files.read","users.read","teams.read","presences.read"]
-- parity-admin-b | (legacy) | <sha256 of standard_synthetic_parity_admin_b_writer> | ["documents.read","documents.write","users.read"]

-- 5. Every document mutation captured its audience in the same outbox batch.
--    The admin audience is the project read permissions; user-scoped rows stay
--    addressed to their user.
SELECT e.project_id, json_extract(e.payload, '$.$id') AS document_id,
       e.audit_event, json_extract(e.payload, '$.$permissions') AS permissions,
       a.parent_acl, a.child_security
FROM platform_outbox e
LEFT JOIN platform_realtime_acl a ON a.outbox_id = e.id
WHERE e.project_id IN ('parity-admin-a', 'parity-admin-b')
  AND (json_extract(e.payload, '$.$id') LIKE '%public-%'
     OR json_extract(e.payload, '$.$id') LIKE '%secret-%'
     OR json_extract(e.payload, '$.$id') LIKE 'isolation-%')
ORDER BY e.id;
-- parity-admin-a | admin-public-1  | document.create | ["read(\"any\")"]                 | [] | 0
-- parity-admin-a | bob-secret-1    | document.create | ["read(\"user:admin-user-bob\")"] | [] | 0
-- parity-admin-a | carol-secret-1  | document.create | ["read(\"user:admin-user-carol\")"] | [] | 0
-- parity-admin-a | bob-secret-2    | document.create | ["read(\"user:admin-user-bob\")"] | [] | 0
-- parity-admin-a | carol-secret-2  | document.create | ["read(\"user:admin-user-carol\")"] | [] | 0
-- parity-admin-a | isolation-a     | document.create | ["read(\"any\")"]                 | [] | 0
-- parity-admin-b | isolation-b     | document.create | ["read(\"any\")"]                 | [] | 0

-- 6. Isolation: no outbox row from project A is visible in project B and vice
--    versa. The counts exclude fixture rows, which never reach the outbox.
SELECT project_id, count(*) AS events
FROM platform_outbox
WHERE project_id IN ('parity-admin-a', 'parity-admin-b')
GROUP BY project_id
ORDER BY project_id;
-- parity-admin-a | 6
-- parity-admin-b | 1