-- Prerequisite: apply the full Worker migration set and seed the matching parity projects/collections first; this is input state, not a standalone proof.
INSERT INTO platform_transactions (project_id,id,database_type,owner_id,status,operations,created_at,updated_at,expires_at_ms) VALUES
    ('parity-bulk-red','parity-txn-expired','documentsdb',NULL,'pending',0,'2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z',1767225660000),
    ('parity-bulk-red','parity-txn-legacy-null',NULL,NULL,'pending',0,'2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z',4070908800000);
