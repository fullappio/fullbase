-- Code reviews (src/Appwrite/Platform/Modules/Reviews) and reports (Advisor).
--
-- The reference keeps reviews, findings, learnings, events and usage in the project database,
-- and installations, repositories, reports and insights in the platform database. The tables
-- below keep that split in D1: every row carries its project, and every list is scoped by it.
--
-- The reference keeps installations in the platform database and both VCS and reviews use the
-- same collection. The port has a VCS installations table (`platform_vcs_installations`, added by
-- migration 0112) and this one: the reviews API reads either, mirrors a VCS-only installation
-- here when it enrolls a repository, and writes `reviewNewRepositories` to both. The GitHub mock
-- callback writes both as well, so either consumer resolves the installation it returned.

CREATE TABLE platform_review_installations (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    provider TEXT NOT NULL,
    provider_installation_id TEXT NOT NULL,
    organization TEXT NOT NULL DEFAULT '',
    personal INTEGER NOT NULL DEFAULT 0 CHECK (personal IN (0, 1)),
    -- Code review only: whether repositories added to the installation later are reviewed.
    review_new_repositories INTEGER NOT NULL DEFAULT 0 CHECK (review_new_repositories IN (0, 1)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
) STRICT;

CREATE INDEX platform_review_installations_provider
    ON platform_review_installations (project_id, provider);

-- The reference orders a collection's documents by a project-wide `$sequence`. One high-water
-- row per kind keeps that order for imported rows (which carry the reference sequence) and for
-- rows created here alike.
CREATE TABLE platform_review_sequences (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN (
        'repository', 'review', 'finding', 'learning', 'event', 'usage', 'report', 'insight'
    )),
    high_water INTEGER NOT NULL CHECK (high_water > 0),
    PRIMARY KEY (project_id, kind)
) STRICT;

CREATE TABLE platform_review_repositories (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence INTEGER CHECK (sequence IS NULL OR sequence > 0),
    installation_id TEXT NOT NULL,
    provider_repository_id TEXT NOT NULL,
    strength TEXT NOT NULL DEFAULT 'normal' CHECK (strength IN ('basic', 'normal', 'expert')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id),
    -- A project turns code review on for a repository once; several projects may review the
    -- same provider repository.
    UNIQUE (project_id, provider_repository_id),
    FOREIGN KEY (project_id, installation_id)
        REFERENCES platform_review_installations (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE UNIQUE INDEX platform_review_repositories_sequence
    ON platform_review_repositories (project_id, sequence);
CREATE INDEX platform_review_repositories_installation
    ON platform_review_repositories (project_id, installation_id);

CREATE TABLE platform_review_reviews (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence INTEGER CHECK (sequence IS NULL OR sequence > 0),
    -- The repository row that queued the review. A review outlives the repository row: turning
    -- code review off keeps the reviews it already queued.
    repository_id TEXT NOT NULL,
    repository_sequence INTEGER NOT NULL,
    provider_repository_id TEXT NOT NULL,
    provider_repository_owner TEXT NOT NULL DEFAULT '',
    provider_repository_name TEXT NOT NULL DEFAULT '',
    provider_pull_request_id TEXT NOT NULL,
    provider_pull_request_author TEXT NOT NULL DEFAULT '',
    provider_commit_hash TEXT NOT NULL DEFAULT '',
    provider_base_commit_hash TEXT NOT NULL DEFAULT '',
    trigger TEXT NOT NULL,
    provider_comment_id TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL CHECK (status IN (
        'queued', 'processing', 'completed', 'skipped', 'failed', 'superseded'
    )),
    verdict TEXT NOT NULL DEFAULT '',
    tier TEXT NOT NULL DEFAULT '',
    tier_reason TEXT NOT NULL DEFAULT '',
    summary TEXT NOT NULL DEFAULT '',
    walkthrough TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(walkthrough) AND json_type(walkthrough) = 'array'),
    reason TEXT NOT NULL DEFAULT '',
    provider_review_id TEXT NOT NULL DEFAULT '',
    -- The repository's strength when the review was queued: what it runs and is billed at.
    strength TEXT NOT NULL DEFAULT 'normal' CHECK (strength IN ('basic', 'normal', 'expert')),
    started_at TEXT NOT NULL DEFAULT '',
    completed_at TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
) STRICT;

CREATE UNIQUE INDEX platform_review_reviews_sequence
    ON platform_review_reviews (project_id, sequence);
CREATE INDEX platform_review_reviews_pull
    ON platform_review_reviews (project_id, repository_sequence, provider_pull_request_id, status);
CREATE INDEX platform_review_reviews_status
    ON platform_review_reviews (project_id, status);
CREATE INDEX platform_review_reviews_created
    ON platform_review_reviews (project_id, created_at);
CREATE INDEX platform_review_reviews_author
    ON platform_review_reviews (project_id, provider_pull_request_author);

CREATE TABLE platform_review_findings (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence INTEGER CHECK (sequence IS NULL OR sequence > 0),
    review_id TEXT NOT NULL,
    review_sequence INTEGER NOT NULL,
    path TEXT NOT NULL,
    start_line INTEGER NOT NULL CHECK (start_line > 0),
    end_line INTEGER NOT NULL CHECK (end_line >= start_line),
    severity TEXT NOT NULL CHECK (severity IN ('info', 'minor', 'major', 'critical')),
    category TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    suggestion TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'posted'
        CHECK (status IN ('posted', 'dropped', 'resolved', 'dismissed')),
    drop_reason TEXT NOT NULL DEFAULT '',
    provider_comment_id TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id),
    FOREIGN KEY (project_id, review_id) REFERENCES platform_review_reviews (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE UNIQUE INDEX platform_review_findings_sequence
    ON platform_review_findings (project_id, sequence);
CREATE INDEX platform_review_findings_review
    ON platform_review_findings (project_id, review_sequence);

CREATE TABLE platform_review_learnings (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence INTEGER CHECK (sequence IS NULL OR sequence > 0),
    repository_id TEXT NOT NULL,
    repository_sequence INTEGER NOT NULL,
    body TEXT NOT NULL,
    author TEXT NOT NULL,
    source_url TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
) STRICT;

CREATE UNIQUE INDEX platform_review_learnings_sequence
    ON platform_review_learnings (project_id, sequence);
CREATE INDEX platform_review_learnings_repository
    ON platform_review_learnings (project_id, repository_sequence);

CREATE TABLE platform_review_events (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence INTEGER CHECK (sequence IS NULL OR sequence > 0),
    review_id TEXT NOT NULL,
    review_sequence INTEGER NOT NULL,
    type TEXT NOT NULL,
    time TEXT NOT NULL,
    data TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(data) AND json_type(data) IN ('object', 'array')),
    created_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id),
    FOREIGN KEY (project_id, review_id) REFERENCES platform_review_reviews (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE UNIQUE INDEX platform_review_events_sequence
    ON platform_review_events (project_id, sequence);
CREATE INDEX platform_review_events_review
    ON platform_review_events (project_id, review_sequence, time);

CREATE TABLE platform_review_usage (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence INTEGER CHECK (sequence IS NULL OR sequence > 0),
    -- reviews or reviewChats.
    resource_type TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    resource_sequence INTEGER NOT NULL,
    role TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    input_tokens INTEGER NOT NULL DEFAULT 0 CHECK (input_tokens >= 0),
    output_tokens INTEGER NOT NULL DEFAULT 0 CHECK (output_tokens >= 0),
    cached_input_tokens INTEGER NOT NULL DEFAULT 0 CHECK (cached_input_tokens >= 0),
    reasoning_tokens INTEGER NOT NULL DEFAULT 0 CHECK (reasoning_tokens >= 0),
    duration INTEGER NOT NULL DEFAULT 0 CHECK (duration >= 0),
    created_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
) STRICT;

CREATE UNIQUE INDEX platform_review_usage_sequence
    ON platform_review_usage (project_id, sequence);
CREATE INDEX platform_review_usage_resource
    ON platform_review_usage (project_id, resource_type, resource_sequence);

-- Advisor reports and insights, written by an import (or a future analyzer). The API only
-- reads them and deletes a report; it never fabricates an analysis.
CREATE TABLE platform_reports (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence INTEGER CHECK (sequence IS NULL OR sequence > 0),
    app_id TEXT NOT NULL DEFAULT '',
    type TEXT NOT NULL,
    title TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    target_type TEXT NOT NULL,
    target TEXT NOT NULL,
    categories TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(categories) AND json_type(categories) = 'array'),
    analyzed_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id)
) STRICT;

CREATE UNIQUE INDEX platform_reports_sequence
    ON platform_reports (project_id, sequence);
CREATE INDEX platform_reports_created
    ON platform_reports (project_id, created_at);
CREATE INDEX platform_reports_type
    ON platform_reports (project_id, type);

CREATE TABLE platform_insights (
    project_id TEXT NOT NULL REFERENCES platform_projects (id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    sequence INTEGER CHECK (sequence IS NULL OR sequence > 0),
    report_id TEXT NOT NULL DEFAULT '',
    report_sequence INTEGER NOT NULL,
    type TEXT NOT NULL,
    severity TEXT NOT NULL CHECK (severity IN ('info', 'warning', 'critical')),
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'dismissed')),
    resource_type TEXT NOT NULL,
    resource_id TEXT NOT NULL,
    resource_sequence INTEGER NOT NULL DEFAULT 0,
    parent_resource_type TEXT NOT NULL DEFAULT '',
    parent_resource_id TEXT NOT NULL DEFAULT '',
    parent_resource_sequence INTEGER NOT NULL DEFAULT 0,
    title TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    ctas TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(ctas) AND json_type(ctas) = 'array'),
    analyzed_at TEXT,
    dismissed_at TEXT,
    dismissed_by TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (project_id, id),
    FOREIGN KEY (project_id, report_id) REFERENCES platform_reports (project_id, id) ON DELETE CASCADE
) STRICT;

CREATE UNIQUE INDEX platform_insights_sequence
    ON platform_insights (project_id, sequence);
CREATE INDEX platform_insights_report
    ON platform_insights (project_id, report_sequence);
CREATE INDEX platform_insights_status
    ON platform_insights (project_id, status);
CREATE INDEX platform_insights_type
    ON platform_insights (project_id, type);

-- Sequence assignment, one trigger per collection. An inserted row with a sequence keeps it
-- (imports preserve the reference order); a row without one takes the project's next.

CREATE TRIGGER platform_review_repositories_insert AFTER INSERT ON platform_review_repositories
BEGIN
    INSERT INTO platform_review_sequences VALUES (NEW.project_id, 'repository', coalesce(NEW.sequence, 1))
    ON CONFLICT (project_id, kind) DO UPDATE SET high_water =
        CASE WHEN NEW.sequence IS NULL THEN high_water + 1 ELSE max(high_water, excluded.high_water) END;
    UPDATE platform_review_repositories SET sequence = (
        SELECT high_water FROM platform_review_sequences WHERE project_id = NEW.project_id AND kind = 'repository'
    ) WHERE rowid = NEW.rowid AND NEW.sequence IS NULL;
END;
CREATE TRIGGER platform_review_repositories_sequence AFTER UPDATE OF sequence ON platform_review_repositories
WHEN NEW.sequence IS NOT NULL AND NEW.sequence IS NOT OLD.sequence
BEGIN
    UPDATE platform_review_sequences SET high_water = max(high_water, NEW.sequence)
    WHERE project_id = NEW.project_id AND kind = 'repository';
END;

CREATE TRIGGER platform_review_reviews_insert AFTER INSERT ON platform_review_reviews
BEGIN
    INSERT INTO platform_review_sequences VALUES (NEW.project_id, 'review', coalesce(NEW.sequence, 1))
    ON CONFLICT (project_id, kind) DO UPDATE SET high_water =
        CASE WHEN NEW.sequence IS NULL THEN high_water + 1 ELSE max(high_water, excluded.high_water) END;
    UPDATE platform_review_reviews SET sequence = (
        SELECT high_water FROM platform_review_sequences WHERE project_id = NEW.project_id AND kind = 'review'
    ) WHERE rowid = NEW.rowid AND NEW.sequence IS NULL;
END;
CREATE TRIGGER platform_review_reviews_sequence AFTER UPDATE OF sequence ON platform_review_reviews
WHEN NEW.sequence IS NOT NULL AND NEW.sequence IS NOT OLD.sequence
BEGIN
    UPDATE platform_review_sequences SET high_water = max(high_water, NEW.sequence)
    WHERE project_id = NEW.project_id AND kind = 'review';
END;

CREATE TRIGGER platform_review_findings_insert AFTER INSERT ON platform_review_findings
BEGIN
    INSERT INTO platform_review_sequences VALUES (NEW.project_id, 'finding', coalesce(NEW.sequence, 1))
    ON CONFLICT (project_id, kind) DO UPDATE SET high_water =
        CASE WHEN NEW.sequence IS NULL THEN high_water + 1 ELSE max(high_water, excluded.high_water) END;
    UPDATE platform_review_findings SET sequence = (
        SELECT high_water FROM platform_review_sequences WHERE project_id = NEW.project_id AND kind = 'finding'
    ) WHERE rowid = NEW.rowid AND NEW.sequence IS NULL;
END;
CREATE TRIGGER platform_review_findings_sequence AFTER UPDATE OF sequence ON platform_review_findings
WHEN NEW.sequence IS NOT NULL AND NEW.sequence IS NOT OLD.sequence
BEGIN
    UPDATE platform_review_sequences SET high_water = max(high_water, NEW.sequence)
    WHERE project_id = NEW.project_id AND kind = 'finding';
END;

CREATE TRIGGER platform_review_learnings_insert AFTER INSERT ON platform_review_learnings
BEGIN
    INSERT INTO platform_review_sequences VALUES (NEW.project_id, 'learning', coalesce(NEW.sequence, 1))
    ON CONFLICT (project_id, kind) DO UPDATE SET high_water =
        CASE WHEN NEW.sequence IS NULL THEN high_water + 1 ELSE max(high_water, excluded.high_water) END;
    UPDATE platform_review_learnings SET sequence = (
        SELECT high_water FROM platform_review_sequences WHERE project_id = NEW.project_id AND kind = 'learning'
    ) WHERE rowid = NEW.rowid AND NEW.sequence IS NULL;
END;
CREATE TRIGGER platform_review_learnings_sequence AFTER UPDATE OF sequence ON platform_review_learnings
WHEN NEW.sequence IS NOT NULL AND NEW.sequence IS NOT OLD.sequence
BEGIN
    UPDATE platform_review_sequences SET high_water = max(high_water, NEW.sequence)
    WHERE project_id = NEW.project_id AND kind = 'learning';
END;

CREATE TRIGGER platform_review_events_insert AFTER INSERT ON platform_review_events
BEGIN
    INSERT INTO platform_review_sequences VALUES (NEW.project_id, 'event', coalesce(NEW.sequence, 1))
    ON CONFLICT (project_id, kind) DO UPDATE SET high_water =
        CASE WHEN NEW.sequence IS NULL THEN high_water + 1 ELSE max(high_water, excluded.high_water) END;
    UPDATE platform_review_events SET sequence = (
        SELECT high_water FROM platform_review_sequences WHERE project_id = NEW.project_id AND kind = 'event'
    ) WHERE rowid = NEW.rowid AND NEW.sequence IS NULL;
END;
CREATE TRIGGER platform_review_events_sequence AFTER UPDATE OF sequence ON platform_review_events
WHEN NEW.sequence IS NOT NULL AND NEW.sequence IS NOT OLD.sequence
BEGIN
    UPDATE platform_review_sequences SET high_water = max(high_water, NEW.sequence)
    WHERE project_id = NEW.project_id AND kind = 'event';
END;

CREATE TRIGGER platform_review_usage_insert AFTER INSERT ON platform_review_usage
BEGIN
    INSERT INTO platform_review_sequences VALUES (NEW.project_id, 'usage', coalesce(NEW.sequence, 1))
    ON CONFLICT (project_id, kind) DO UPDATE SET high_water =
        CASE WHEN NEW.sequence IS NULL THEN high_water + 1 ELSE max(high_water, excluded.high_water) END;
    UPDATE platform_review_usage SET sequence = (
        SELECT high_water FROM platform_review_sequences WHERE project_id = NEW.project_id AND kind = 'usage'
    ) WHERE rowid = NEW.rowid AND NEW.sequence IS NULL;
END;
CREATE TRIGGER platform_review_usage_sequence AFTER UPDATE OF sequence ON platform_review_usage
WHEN NEW.sequence IS NOT NULL AND NEW.sequence IS NOT OLD.sequence
BEGIN
    UPDATE platform_review_sequences SET high_water = max(high_water, NEW.sequence)
    WHERE project_id = NEW.project_id AND kind = 'usage';
END;

CREATE TRIGGER platform_reports_insert AFTER INSERT ON platform_reports
BEGIN
    INSERT INTO platform_review_sequences VALUES (NEW.project_id, 'report', coalesce(NEW.sequence, 1))
    ON CONFLICT (project_id, kind) DO UPDATE SET high_water =
        CASE WHEN NEW.sequence IS NULL THEN high_water + 1 ELSE max(high_water, excluded.high_water) END;
    UPDATE platform_reports SET sequence = (
        SELECT high_water FROM platform_review_sequences WHERE project_id = NEW.project_id AND kind = 'report'
    ) WHERE rowid = NEW.rowid AND NEW.sequence IS NULL;
END;
CREATE TRIGGER platform_reports_sequence AFTER UPDATE OF sequence ON platform_reports
WHEN NEW.sequence IS NOT NULL AND NEW.sequence IS NOT OLD.sequence
BEGIN
    UPDATE platform_review_sequences SET high_water = max(high_water, NEW.sequence)
    WHERE project_id = NEW.project_id AND kind = 'report';
END;

CREATE TRIGGER platform_insights_insert AFTER INSERT ON platform_insights
BEGIN
    INSERT INTO platform_review_sequences VALUES (NEW.project_id, 'insight', coalesce(NEW.sequence, 1))
    ON CONFLICT (project_id, kind) DO UPDATE SET high_water =
        CASE WHEN NEW.sequence IS NULL THEN high_water + 1 ELSE max(high_water, excluded.high_water) END;
    UPDATE platform_insights SET sequence = (
        SELECT high_water FROM platform_review_sequences WHERE project_id = NEW.project_id AND kind = 'insight'
    ) WHERE rowid = NEW.rowid AND NEW.sequence IS NULL;
END;
CREATE TRIGGER platform_insights_sequence AFTER UPDATE OF sequence ON platform_insights
WHEN NEW.sequence IS NOT NULL AND NEW.sequence IS NOT OLD.sequence
BEGIN
    UPDATE platform_review_sequences SET high_water = max(high_water, NEW.sequence)
    WHERE project_id = NEW.project_id AND kind = 'insight';
END;

-- The models the API returns, next to the columns a query filters or orders by. `response` is
-- the exact public model; `$sequence` stays internal and is only a sort key.

CREATE VIEW platform_review_repository_catalog AS
SELECT r.project_id, r.id AS cursor_key, r.sequence, r.created_at, r.updated_at,
       r.installation_id, r.provider_repository_id, r.strength,
       json_object(
           '$id', r.id,
           '$createdAt', r.created_at,
           '$updatedAt', r.updated_at,
           'installationId', r.installation_id,
           'providerRepositoryId', r.provider_repository_id,
           'strength', r.strength
       ) AS response
FROM platform_review_repositories r;

CREATE VIEW platform_review_catalog AS
SELECT r.project_id, r.id AS cursor_key, r.sequence, r.created_at, r.updated_at,
       r.repository_id, r.provider_pull_request_id, r.provider_pull_request_author,
       r.provider_commit_hash, r.trigger, r.status, r.verdict, r.tier,
       json_object(
           '$id', r.id,
           '$createdAt', r.created_at,
           '$updatedAt', r.updated_at,
           'repositoryId', r.repository_id,
           'providerRepositoryId', r.provider_repository_id,
           'providerRepositoryOwner', r.provider_repository_owner,
           'providerRepositoryName', r.provider_repository_name,
           'providerPullRequestId', r.provider_pull_request_id,
           'providerPullRequestAuthor', r.provider_pull_request_author,
           'providerCommitHash', r.provider_commit_hash,
           'providerBaseCommitHash', r.provider_base_commit_hash,
           'trigger', r.trigger,
           'status', r.status,
           'strength', r.strength,
           'verdict', r.verdict,
           'tier', r.tier,
           'tierReason', r.tier_reason,
           'summary', r.summary,
           'walkthrough', json(r.walkthrough),
           'reason', r.reason,
           'providerReviewId', r.provider_review_id,
           'startedAt', r.started_at,
           'completedAt', r.completed_at,
           'findings', json('[]')
       ) AS response
FROM platform_review_reviews r;

CREATE VIEW platform_review_event_catalog AS
SELECT e.project_id, e.id AS cursor_key, e.sequence, e.created_at, e.created_at AS updated_at,
       e.review_sequence, e.type, e.time,
       json_object(
           '$id', e.id,
           '$createdAt', e.created_at,
           'type', e.type,
           'time', e.time,
           'data', json(e.data)
       ) AS response
FROM platform_review_events e;

CREATE VIEW platform_review_learning_catalog AS
SELECT l.project_id, l.id AS cursor_key, l.sequence, l.created_at, l.created_at AS updated_at,
       l.repository_id, l.repository_sequence, l.author,
       json_object(
           '$id', l.id,
           '$createdAt', l.created_at,
           'repositoryId', l.repository_id,
           'body', l.body,
           'author', l.author,
           'sourceUrl', l.source_url
       ) AS response
FROM platform_review_learnings l;

CREATE VIEW platform_report_catalog AS
SELECT r.project_id, r.id AS cursor_key, r.sequence, r.created_at, r.updated_at,
       r.app_id, r.type, r.target_type, r.target, r.analyzed_at,
       json_object(
           '$id', r.id,
           '$createdAt', r.created_at,
           '$updatedAt', r.updated_at,
           'appId', r.app_id,
           'type', r.type,
           'title', r.title,
           'summary', r.summary,
           'targetType', r.target_type,
           'target', r.target,
           'categories', json(r.categories),
           'analyzedAt', r.analyzed_at
       ) AS response
FROM platform_reports r;

CREATE VIEW platform_insight_catalog AS
SELECT i.project_id, i.id AS cursor_key, i.sequence, i.created_at, i.updated_at,
       i.report_sequence, i.type, i.severity, i.status,
       i.resource_type, i.resource_id, i.parent_resource_type, i.parent_resource_id,
       i.analyzed_at, i.dismissed_at, i.dismissed_by,
       json_object(
           '$id', i.id,
           '$createdAt', i.created_at,
           '$updatedAt', i.updated_at,
           'reportId', i.report_id,
           'type', i.type,
           'severity', i.severity,
           'status', i.status,
           'resourceType', i.resource_type,
           'resourceId', i.resource_id,
           'parentResourceType', i.parent_resource_type,
           'parentResourceId', i.parent_resource_id,
           'title', i.title,
           'summary', i.summary,
           'ctas', json(i.ctas),
           'analyzedAt', i.analyzed_at,
           'dismissedAt', i.dismissed_at,
           'dismissedBy', i.dismissed_by
       ) AS response
FROM platform_insights i;