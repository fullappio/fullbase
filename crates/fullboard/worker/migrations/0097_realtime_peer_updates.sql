-- Relationship detaches announce the peers they modify.
--
-- A `setNull` delete writes the peers before the target row disappears. Those peers
-- changed, so the reference publishes a realtime `update` for each of them. The row
-- lives in the outbox so it orders with the target's `delete`, but it is realtime
-- only: no webhook, function or audit reads it.

ALTER TABLE platform_outbox ADD COLUMN realtime_only INTEGER NOT NULL DEFAULT 0 CHECK (realtime_only IN (0,1));

-- Peer updates carry the same audit event as a regular record update, but keep the
-- audience snapshot explicit so the trigger owns the realtime row whatever the event.
DROP TRIGGER platform_realtime_record_acl;

CREATE TRIGGER platform_realtime_record_acl AFTER INSERT ON platform_outbox
WHEN NEW.realtime_only=1 OR NEW.audit_event IN ('row.create','row.update','row.upsert','row.delete','document.create','document.update','document.upsert','document.delete')
BEGIN
    INSERT INTO platform_realtime_acl (outbox_id,parent_acl,child_security,resource_version,hidden_fields)
    SELECT NEW.id, coalesce(json_extract(c.response, '$."$permissions"'), '[]'),
        coalesce(json_extract(c.response, '$.documentSecurity'), 0),
        CAST(coalesce(r.source_sequence, r.rowid) AS TEXT),
        (SELECT json_group_array(s.key) FROM platform_collection_schema s
         WHERE (s.project_id,s.database_id,s.collection_id) = (r.project_id,r.database_id,r.collection_id)
           AND s.kind = 'attribute' AND (
               coalesce(json_extract(s.definition,'$.status'),'available') <> 'available'
               OR json_extract(s.definition,'$.type') = 'relationship'
               OR json_extract(s.definition,'$.encrypt') = 1 OR json_extract(s.definition,'$.encrypted') = 1))
    FROM platform_data_records r
    JOIN platform_collection_catalog c ON (c.project_id,c.database_id,c.id) = (r.project_id,r.database_id,r.collection_id)
    JOIN platform_database_catalog d ON (d.project_id,d.id) = (r.project_id,r.database_id)
    WHERE r.project_id = NEW.project_id AND r.database_id = json_extract(NEW.payload,'$."$databaseId"')
      AND r.collection_id = coalesce(json_extract(NEW.payload,'$."$tableId"'),json_extract(NEW.payload,'$."$collectionId"'))
      AND r.id = json_extract(NEW.payload,'$."$id"') AND d.type IN ('legacy','tablesdb','documentsdb','vectorsdb')
      AND json_extract(d.response,'$.enabled') = 1 AND json_extract(c.response,'$.enabled') = 1;
END;

-- A detached peer must not trigger a function: the reference only notifies realtime.
DROP TRIGGER platform_function_event_origin_inserted;

CREATE TRIGGER platform_function_event_origin_inserted AFTER INSERT ON platform_outbox
WHEN NEW.project_id<>'console' AND NEW.event<>'' AND NEW.event NOT LIKE 'functions.%' AND NEW.realtime_only=0
BEGIN
    INSERT INTO platform_function_event_origins(outbox_id,project_id)
    SELECT NEW.id,id FROM platform_projects WHERE id=NEW.project_id;
END;
