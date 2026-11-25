-- A conflict row is only useful while an owner row blocks the address. Once the
-- previous owner has released it, drop the stale conflict entry as well.
DELETE FROM platform_identity_email_conflicts
 WHERE project_id = ?1
   AND email = lower(?3)
   AND NOT EXISTS (
       SELECT 1 FROM platform_identity_email_owners o
        WHERE o.project_id = ?1
          AND o.email = lower(?3)
   );