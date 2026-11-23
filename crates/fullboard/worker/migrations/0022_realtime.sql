CREATE INDEX platform_outbox_realtime_cursor ON platform_outbox (project_id, id);

CREATE TABLE platform_realtime_acl (
    outbox_id INTEGER PRIMARY KEY REFERENCES platform_outbox (id) ON DELETE CASCADE,
    parent_acl TEXT NOT NULL CHECK (json_valid(parent_acl) AND json_type(parent_acl) = 'array'),
    child_security INTEGER NOT NULL CHECK (child_security IN (0, 1)),
    resource_version TEXT NOT NULL,
    hidden_fields TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(hidden_fields) AND json_type(hidden_fields) = 'array')
) STRICT;

-- Capture the audience while the data, parent and outbox entry are in the same transaction.
CREATE TRIGGER platform_realtime_record_acl AFTER INSERT ON platform_outbox
WHEN NEW.audit_event IN ('row.create','row.update','row.delete','document.create','document.update','document.delete')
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
      AND r.id = json_extract(NEW.payload,'$."$id"') AND d.type IN ('legacy','tablesdb')
      AND json_extract(d.response,'$.enabled') = 1 AND json_extract(c.response,'$.enabled') = 1;
END;

CREATE TRIGGER platform_realtime_file_acl AFTER INSERT ON platform_outbox
WHEN NEW.audit_event IN ('file.create','file.update','file.delete')
BEGIN
    INSERT INTO platform_realtime_acl (outbox_id,parent_acl,child_security,resource_version)
    SELECT NEW.id, coalesce(json_extract(b.response,'$."$permissions"'), '[]'),
        coalesce(json_extract(b.response,'$.fileSecurity'),0), f.object_key
    FROM platform_storage_files f JOIN platform_storage_buckets b
      ON (b.project_id,b.id,b.generation) = (f.project_id,f.bucket_id,f.bucket_generation)
    WHERE f.project_id = NEW.project_id AND f.bucket_id = json_extract(NEW.payload,'$.bucketId')
      AND f.id = json_extract(NEW.payload,'$."$id"') AND f.state = 'ready' AND json_extract(b.response,'$.enabled') = 1;
END;
