CREATE TABLE platform_teams (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    name TEXT NOT NULL,
    prefs TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(prefs) AND json_type(prefs) = 'object'),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    source_sequence INTEGER CHECK (source_sequence > 0),
    billing_plan TEXT,
    mutation_id TEXT,
    PRIMARY KEY (project_id, id)
) STRICT;

CREATE TABLE platform_memberships (
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    team_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    roles TEXT NOT NULL CHECK (json_valid(roles) AND json_type(roles) = 'array'),
    confirmed INTEGER NOT NULL CHECK (confirmed IN (0, 1)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    invited_at TEXT NOT NULL,
    joined_at TEXT,
    source_sequence INTEGER CHECK (source_sequence > 0),
    invite_digest TEXT,
    mutation_id TEXT,
    PRIMARY KEY (project_id, id),
    UNIQUE (project_id, team_id, user_id),
    FOREIGN KEY (project_id, team_id) REFERENCES platform_teams (project_id, id) ON DELETE CASCADE,
    FOREIGN KEY (project_id, user_id) REFERENCES platform_users (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE INDEX platform_memberships_confirmed_team ON platform_memberships (project_id, team_id, confirmed);
CREATE INDEX platform_memberships_by_user ON platform_memberships (project_id, user_id, confirmed);

CREATE TABLE platform_team_sequences (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('team', 'membership')),
    high_water INTEGER NOT NULL CHECK (high_water > 0),
    PRIMARY KEY (project_id, kind)
) STRICT;

CREATE TRIGGER platform_teams_assign_sequence AFTER INSERT ON platform_teams
BEGIN
    INSERT INTO platform_team_sequences VALUES (NEW.project_id, 'team', coalesce(NEW.source_sequence, 1))
    ON CONFLICT (project_id, kind) DO UPDATE SET high_water =
        CASE WHEN NEW.source_sequence IS NULL THEN high_water + 1 ELSE max(high_water, excluded.high_water) END;
    UPDATE platform_teams SET source_sequence = (
        SELECT high_water FROM platform_team_sequences WHERE project_id = NEW.project_id AND kind = 'team'
    ) WHERE project_id = NEW.project_id AND id = NEW.id AND NEW.source_sequence IS NULL;
END;

CREATE TRIGGER platform_teams_advance_sequence AFTER UPDATE OF source_sequence ON platform_teams
WHEN NEW.source_sequence > coalesce(OLD.source_sequence, 0)
BEGIN
    UPDATE platform_team_sequences SET high_water = NEW.source_sequence
    WHERE project_id = NEW.project_id AND kind = 'team' AND high_water < NEW.source_sequence;
END;

CREATE TRIGGER platform_memberships_assign_sequence AFTER INSERT ON platform_memberships
BEGIN
    INSERT INTO platform_team_sequences VALUES (NEW.project_id, 'membership', coalesce(NEW.source_sequence, 1))
    ON CONFLICT (project_id, kind) DO UPDATE SET high_water =
        CASE WHEN NEW.source_sequence IS NULL THEN high_water + 1 ELSE max(high_water, excluded.high_water) END;
    UPDATE platform_memberships SET source_sequence = (
        SELECT high_water FROM platform_team_sequences WHERE project_id = NEW.project_id AND kind = 'membership'
    ) WHERE project_id = NEW.project_id AND id = NEW.id AND NEW.source_sequence IS NULL;
END;

CREATE VIRTUAL TABLE platform_teams_search USING fts5(terms, tokenize = 'unicode61 remove_diacritics 2');
CREATE VIRTUAL TABLE platform_memberships_search USING fts5(terms, tokenize = 'unicode61 remove_diacritics 2');

CREATE TRIGGER platform_teams_search_insert AFTER INSERT ON platform_teams
BEGIN
    INSERT INTO platform_teams_search(rowid, terms) VALUES (NEW.rowid, NEW.id || ' ' || NEW.name);
END;
CREATE TRIGGER platform_teams_search_update AFTER UPDATE OF name ON platform_teams
WHEN NEW.name IS NOT OLD.name
BEGIN
    UPDATE platform_teams_search SET terms = NEW.id || ' ' || NEW.name WHERE rowid = NEW.rowid;
END;
CREATE TRIGGER platform_teams_search_delete AFTER DELETE ON platform_teams
BEGIN
    DELETE FROM platform_teams_search WHERE rowid = OLD.rowid;
END;
CREATE TRIGGER platform_memberships_search_insert AFTER INSERT ON platform_memberships
BEGIN
    INSERT INTO platform_memberships_search(rowid, terms) VALUES (NEW.rowid, NEW.id || ' ' || NEW.user_id);
END;
CREATE TRIGGER platform_memberships_search_delete AFTER DELETE ON platform_memberships
BEGIN
    DELETE FROM platform_memberships_search WHERE rowid = OLD.rowid;
END;

ALTER TABLE platform_projects ADD COLUMN platform_hosts TEXT NOT NULL DEFAULT '[]'
    CHECK (json_valid(platform_hosts) AND json_type(platform_hosts) = 'array');

CREATE TABLE platform_team_invite_mail (
    project_id TEXT NOT NULL,
    membership_id TEXT NOT NULL,
    revision TEXT NOT NULL,
    destination TEXT NOT NULL,
    digest TEXT NOT NULL,
    content TEXT NOT NULL CHECK (json_valid(content)),
    state TEXT NOT NULL CHECK (state IN ('pending', 'sending', 'sent', 'failed', 'uncertain')),
    attempt_at_ms INTEGER,
    message_id TEXT,
    PRIMARY KEY (project_id, membership_id),
    FOREIGN KEY (project_id, membership_id) REFERENCES platform_memberships (project_id, id) ON DELETE CASCADE
) STRICT;
CREATE INDEX platform_team_mail_pending ON platform_team_invite_mail (state, attempt_at_ms);

CREATE VIEW platform_team_role_grants AS
    SELECT project_id, user_id, 'member:' || id AS role FROM platform_memberships WHERE confirmed = 1
    UNION ALL
    SELECT project_id, user_id, 'team:' || team_id FROM platform_memberships WHERE confirmed = 1
    UNION ALL
    SELECT m.project_id, m.user_id, 'team:' || m.team_id || '/' || r.value
    FROM platform_memberships m JOIN json_each(m.roles) r WHERE m.confirmed = 1;

CREATE TRIGGER platform_team_invites_invalidate AFTER UPDATE OF account_profile ON platform_users
WHEN json_extract(OLD.account_profile, '$.email') IS NOT json_extract(NEW.account_profile, '$.email')
     OR json_extract(OLD.account_profile, '$.phone') IS NOT json_extract(NEW.account_profile, '$.phone')
BEGIN
    UPDATE platform_memberships SET invite_digest = NULL
    WHERE project_id = NEW.project_id AND user_id = NEW.id AND confirmed = 0 AND invite_digest IS NOT NULL;
END;
