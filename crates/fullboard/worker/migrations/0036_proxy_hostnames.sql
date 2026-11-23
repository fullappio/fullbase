ALTER TABLE platform_proxy_rules ADD COLUMN edge_valid_until_ms INTEGER;

CREATE TABLE platform_proxy_hostnames (
    domain TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    rule_id TEXT NOT NULL,
    claim_id TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
    provider_id TEXT UNIQUE,
    delete_requested INTEGER NOT NULL DEFAULT 0 CHECK (delete_requested IN (0,1)),
    next_check_ms INTEGER NOT NULL DEFAULT 0,
    lease_id TEXT,
    lease_until_ms INTEGER NOT NULL DEFAULT 0,
    create_started_ms INTEGER,
    refresh_seq INTEGER NOT NULL DEFAULT 0,
    processed_seq INTEGER NOT NULL DEFAULT 0,
    requested_by TEXT NOT NULL DEFAULT '',
    last_refresh_ms INTEGER,
    failures INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX platform_proxy_hostnames_due ON platform_proxy_hostnames(next_check_ms,domain);

CREATE TRIGGER platform_proxy_rule_reserves_hostname BEFORE INSERT ON platform_proxy_rules
WHEN EXISTS (
    SELECT 1 FROM platform_proxy_hostnames h WHERE h.domain=NEW.domain
        AND (h.delete_requested=1 OR h.project_id<>NEW.project_id OR h.rule_id<>NEW.id)
)
BEGIN
    SELECT RAISE(ABORT, 'custom hostname is reserved');
END;

CREATE TRIGGER platform_proxy_rule_provisions_hostname AFTER INSERT ON platform_proxy_rules
WHEN json_extract(NEW.metadata,'$.nativeHostname')=1
BEGIN
    INSERT INTO platform_proxy_hostnames(domain,project_id,rule_id) VALUES (NEW.domain,NEW.project_id,NEW.id);
END;

CREATE TRIGGER platform_proxy_rule_removes_hostname AFTER DELETE ON platform_proxy_rules BEGIN
    UPDATE platform_proxy_hostnames SET delete_requested=1,next_check_ms=0
    WHERE domain=OLD.domain AND project_id=OLD.project_id AND rule_id=OLD.id;
    DELETE FROM platform_proxy_hostnames
    WHERE domain=OLD.domain AND project_id=OLD.project_id AND rule_id=OLD.id
        AND lease_id IS NULL AND provider_id IS NULL AND create_started_ms IS NULL;
END;

DROP VIEW platform_proxy_rule_views;

CREATE VIEW platform_proxy_rule_views AS
SELECT sequence,project_id,id AS cursor_key,domain,route_enabled,
       CASE WHEN json_extract(document,'$.status')='created' THEN json_set(document,'$.status','unverified')
            WHEN route_enabled=1 AND edge_valid_until_ms<=unixepoch('subsec')*1000
                THEN json_set(document,'$.status','verifying')
            ELSE document END AS response
FROM platform_proxy_rules;
