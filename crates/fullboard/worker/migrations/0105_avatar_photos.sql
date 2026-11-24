-- Profile photos: the reference stores `photoId` / `photoSize` on the user and
-- team documents and the bytes in the project's files folder. The public
-- account and team models never expose those attributes, so this port keeps
-- them in side tables instead, keyed by the owner. The foreign keys cascade, so
-- deleting a user or team drops its photo record; the R2 object itself is
-- removed by the avatars routes (a delete through the Admin API leaves the
-- object for the bucket lifecycle, see the avatar module notes).

CREATE TABLE platform_user_photos (
    project_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    photo_id TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    size INTEGER NOT NULL CHECK (size >= 0),
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, user_id),
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE TABLE platform_team_photos (
    project_id TEXT NOT NULL,
    team_id TEXT NOT NULL,
    photo_id TEXT NOT NULL,
    mime_type TEXT NOT NULL,
    size INTEGER NOT NULL CHECK (size >= 0),
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, team_id),
    FOREIGN KEY (project_id, team_id) REFERENCES platform_teams (project_id, id) ON DELETE CASCADE
) STRICT;