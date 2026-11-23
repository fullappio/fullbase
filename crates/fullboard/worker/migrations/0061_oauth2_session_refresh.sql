CREATE TABLE platform_session_refresh (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    nonce TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY(project_id,user_id,session_id),
    FOREIGN KEY(project_id,user_id,session_id) REFERENCES platform_sessions(project_id,user_id,id) ON DELETE CASCADE
) STRICT;
