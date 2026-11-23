CREATE TABLE platform_proxy_rules (
    sequence INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES platform_projects(id) ON DELETE CASCADE,
    id TEXT NOT NULL UNIQUE,
    domain TEXT NOT NULL UNIQUE CHECK (domain<>'' AND domain=lower(domain)),
    route_enabled INTEGER NOT NULL CHECK (route_enabled IN (0,1)),
    metadata TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(metadata) AND json_type(metadata)='object'),
    document TEXT NOT NULL CHECK (json_valid(document) AND json_type(document)='object')
        CHECK (coalesce(json_extract(document,'$."$id"')=id,0))
        CHECK (coalesce(json_extract(document,'$.domain')=domain,0))
        CHECK (coalesce(json_extract(document,'$.status') IN ('created','unverified','verifying','verified'),0))
        CHECK (coalesce(json_extract(document,'$.type') IN ('api','redirect','deployment'),0))
        CHECK (route_enabled=0 OR json_extract(document,'$.status')='verified')
) STRICT;

CREATE INDEX platform_proxy_rules_project ON platform_proxy_rules(project_id,sequence);

CREATE VIRTUAL TABLE platform_proxy_rules_search USING fts5(body);

CREATE TRIGGER platform_proxy_rule_inserted AFTER INSERT ON platform_proxy_rules BEGIN
    INSERT INTO platform_proxy_rules_search(rowid,body)
    VALUES (NEW.sequence,NEW.id||' '||NEW.domain||' '||coalesce(json_extract(NEW.document,'$.deploymentVcsProviderBranch'),''));
END;

CREATE TRIGGER platform_proxy_rule_updated AFTER UPDATE OF document,domain,id ON platform_proxy_rules BEGIN
    DELETE FROM platform_proxy_rules_search WHERE rowid=OLD.sequence;
    INSERT INTO platform_proxy_rules_search(rowid,body)
    VALUES (NEW.sequence,NEW.id||' '||NEW.domain||' '||coalesce(json_extract(NEW.document,'$.deploymentVcsProviderBranch'),''));
END;

CREATE TRIGGER platform_proxy_rule_deleted AFTER DELETE ON platform_proxy_rules BEGIN
    DELETE FROM platform_proxy_rules_search WHERE rowid=OLD.sequence;
END;

CREATE VIEW platform_proxy_rule_views AS
SELECT sequence,project_id,id AS cursor_key,domain,route_enabled,
       CASE json_extract(document,'$.status') WHEN 'created' THEN json_set(document,'$.status','unverified')
            ELSE document END AS response
FROM platform_proxy_rules;
