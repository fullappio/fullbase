ALTER TABLE platform_compute_resources ADD COLUMN enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0,1));

ALTER TABLE platform_compute_deployments ADD COLUMN adapter TEXT NOT NULL DEFAULT '';
ALTER TABLE platform_compute_deployments ADD COLUMN fallback_file TEXT NOT NULL DEFAULT '';

CREATE TABLE platform_site_asset_sets (
    project_id TEXT NOT NULL,
    deployment_id TEXT NOT NULL,
    site_id TEXT NOT NULL,
    digest TEXT NOT NULL CHECK (length(digest)=64 AND digest NOT GLOB '*[^0-9a-f]*'),
    entries INTEGER NOT NULL CHECK (entries>=0),
    PRIMARY KEY(project_id,deployment_id,digest),
    FOREIGN KEY(project_id,deployment_id) REFERENCES platform_compute_deployments(project_id,id) ON DELETE CASCADE
) STRICT;

CREATE TABLE platform_site_assets (
    project_id TEXT NOT NULL,
    deployment_id TEXT NOT NULL,
    asset_set TEXT NOT NULL,
    path TEXT NOT NULL CHECK (path<>''),
    directory INTEGER NOT NULL CHECK (directory IN (0,1)),
    sha256 TEXT NOT NULL CHECK (directory=1 OR (length(sha256)=64 AND sha256 NOT GLOB '*[^0-9a-f]*')),
    size INTEGER NOT NULL CHECK (size BETWEEN 0 AND 9007199254740991),
    modified_at INTEGER NOT NULL CHECK (modified_at BETWEEN 0 AND 253402300799),
    content_type TEXT NOT NULL,
    PRIMARY KEY(project_id,deployment_id,asset_set,path),
    FOREIGN KEY(project_id,deployment_id,asset_set)
        REFERENCES platform_site_asset_sets(project_id,deployment_id,digest) ON DELETE CASCADE
) STRICT;

CREATE TABLE platform_site_publications (
    project_id TEXT NOT NULL,
    deployment_id TEXT NOT NULL,
    asset_set TEXT NOT NULL,
    PRIMARY KEY(project_id,deployment_id),
    FOREIGN KEY(project_id,deployment_id,asset_set)
        REFERENCES platform_site_asset_sets(project_id,deployment_id,digest) ON DELETE CASCADE
) STRICT;

CREATE TRIGGER platform_site_publication_is_complete BEFORE INSERT ON platform_site_publications BEGIN
    SELECT RAISE(ABORT, 'static site assets are incomplete or deployment does not belong to the site')
    WHERE NOT EXISTS (
        SELECT 1 FROM platform_site_asset_sets sets
        JOIN platform_compute_deployments d ON d.project_id=sets.project_id AND d.id=sets.deployment_id
        WHERE sets.project_id=NEW.project_id AND sets.deployment_id=NEW.deployment_id AND sets.digest=NEW.asset_set
          AND d.resource_kind='site' AND d.adapter='static' AND d.resource_id=sets.site_id
          AND sets.entries=(SELECT count(*) FROM platform_site_assets files
              WHERE files.project_id=sets.project_id AND files.deployment_id=sets.deployment_id AND files.asset_set=sets.digest)
    );
END;
