CREATE TABLE platform_jwt_session_owners (
    session_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    ambiguous INTEGER NOT NULL DEFAULT 0 CHECK (ambiguous IN (0, 1))
) STRICT;

INSERT INTO platform_jwt_session_owners (session_id, project_id, ambiguous)
SELECT id, min(project_id), min(project_id) <> max(project_id)
FROM platform_sessions GROUP BY id;

-- Keep ownership after deletion so an old token never becomes usable in a different project.
CREATE TRIGGER platform_jwt_session_owner_insert
AFTER INSERT ON platform_sessions
BEGIN
    INSERT INTO platform_jwt_session_owners (session_id, project_id)
    VALUES (new.id, new.project_id)
    ON CONFLICT (session_id) DO UPDATE SET ambiguous = 1
    WHERE platform_jwt_session_owners.project_id <> excluded.project_id;
END;
