ALTER TABLE platform_proxy_rules ADD COLUMN ownership_token TEXT;
ALTER TABLE platform_proxy_hostnames ADD COLUMN delete_started INTEGER NOT NULL DEFAULT 0 CHECK (delete_started IN (0,1));

UPDATE platform_proxy_rules SET ownership_token=lower(hex(randomblob(16)));

CREATE TRIGGER platform_proxy_rule_ownership_inserted AFTER INSERT ON platform_proxy_rules
WHEN NEW.ownership_token IS NULL
BEGIN
    UPDATE platform_proxy_rules SET ownership_token=lower(hex(randomblob(16))) WHERE sequence=NEW.sequence;
END;

CREATE VIEW platform_proxy_hostname_reservations AS
SELECT h.domain,h.project_id,h.rule_id,h.delete_requested,h.provider_id,
       (h.delete_requested=1 AND h.delete_started=0 AND h.lease_until_ms<=unixepoch('subsec')*1000
        AND NOT EXISTS (SELECT 1 FROM platform_projects p WHERE p.id=h.project_id)) AS orphaned
FROM platform_proxy_hostnames h;

DROP TRIGGER platform_proxy_rule_reserves_hostname;

CREATE TRIGGER platform_proxy_rule_reserves_hostname BEFORE INSERT ON platform_proxy_rules
WHEN EXISTS (
    SELECT 1 FROM platform_proxy_hostname_reservations h WHERE h.domain=NEW.domain
        AND (h.delete_requested=1 OR h.project_id<>NEW.project_id OR h.rule_id<>NEW.id)
        AND NOT (
            h.orphaned=1 AND coalesce(json_extract(NEW.metadata,'$.nativeHostname'),0)=1
            AND (h.provider_id IS NULL OR json_extract(NEW.metadata,'$.cloudflareHostnameId') IS NULL
                 OR h.provider_id=json_extract(NEW.metadata,'$.cloudflareHostnameId'))
        )
)
BEGIN
    SELECT RAISE(ABORT, 'custom hostname is reserved');
END;

DROP TRIGGER platform_proxy_rule_provisions_hostname;

CREATE TRIGGER platform_proxy_rule_provisions_hostname AFTER INSERT ON platform_proxy_rules
WHEN json_extract(NEW.metadata,'$.nativeHostname')=1
BEGIN
    INSERT INTO platform_proxy_hostnames(domain,project_id,rule_id,provider_id)
    VALUES (NEW.domain,NEW.project_id,NEW.id,json_extract(NEW.metadata,'$.cloudflareHostnameId'))
    ON CONFLICT(domain) DO UPDATE SET project_id=excluded.project_id,rule_id=excluded.rule_id,
        provider_id=coalesce(excluded.provider_id,platform_proxy_hostnames.provider_id),
        delete_requested=0,next_check_ms=0,lease_id=NULL,lease_until_ms=0,
        refresh_seq=0,processed_seq=0,requested_by='',failures=0
    WHERE platform_proxy_hostnames.delete_requested=1 AND platform_proxy_hostnames.delete_started=0;
END;

CREATE TRIGGER platform_proxy_rule_adopts_hostname AFTER UPDATE OF metadata ON platform_proxy_rules
WHEN NEW.project_id=OLD.project_id
BEGIN
    SELECT RAISE(ABORT, 'custom hostname already has another binding or is being reconciled')
    WHERE json_extract(NEW.metadata,'$.cloudflareHostnameId') IS NOT NULL AND EXISTS (
        SELECT 1 FROM platform_proxy_hostnames h WHERE h.domain=NEW.domain
          AND (h.project_id<>NEW.project_id OR h.rule_id<>NEW.id OR h.delete_requested=1
               OR (h.provider_id IS NOT NULL AND h.provider_id<>json_extract(NEW.metadata,'$.cloudflareHostnameId'))
               OR (h.provider_id IS NULL AND h.lease_until_ms>unixepoch('subsec')*1000))
    );

    INSERT INTO platform_proxy_hostnames(domain,project_id,rule_id,provider_id)
    SELECT NEW.domain,NEW.project_id,NEW.id,json_extract(NEW.metadata,'$.cloudflareHostnameId')
    WHERE json_extract(NEW.metadata,'$.cloudflareHostnameId') IS NOT NULL
    ON CONFLICT(domain) DO UPDATE SET provider_id=excluded.provider_id,next_check_ms=0,
        lease_id=NULL,lease_until_ms=0
    WHERE platform_proxy_hostnames.provider_id IS NULL;

    UPDATE platform_proxy_hostnames SET next_check_ms=0
    WHERE domain=NEW.domain AND project_id=NEW.project_id AND rule_id=NEW.id AND delete_requested=0;
END;

CREATE TRIGGER platform_proxy_rule_transfers_hostname AFTER UPDATE OF project_id ON platform_proxy_rules
WHEN NEW.project_id<>OLD.project_id
BEGIN
    UPDATE platform_proxy_hostnames SET project_id=NEW.project_id,rule_id=NEW.id,next_check_ms=0,
        lease_id=NULL,lease_until_ms=0,refresh_seq=0,processed_seq=0,requested_by='',failures=0
    WHERE domain=OLD.domain AND project_id=OLD.project_id AND rule_id=OLD.id AND delete_requested=0;

    INSERT INTO platform_proxy_hostnames(domain,project_id,rule_id)
    SELECT NEW.domain,NEW.project_id,NEW.id WHERE json_extract(NEW.metadata,'$.nativeHostname')=1
    ON CONFLICT(domain) DO NOTHING;
END;
