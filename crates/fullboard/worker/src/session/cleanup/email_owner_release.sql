-- Release the ownership row when neither the account, a provider identity, nor
-- a remaining legacy row still claims the previous address. The last condition
-- is what makes the statement safe to run after the address update: if the
-- caller did not actually change the address, the row is kept.
DELETE FROM platform_identity_email_owners
 WHERE project_id = ?1
   AND user_id = ?2
   AND email = lower(?3)
   AND NOT EXISTS (
       SELECT 1 FROM platform_identities i
        WHERE i.project_id = ?1
          AND i.user_id = ?2
          AND lower(i.provider_email) = lower(?3)
   )
   AND NOT EXISTS (
       SELECT 1 FROM platform_legacy_identity_emails l
        WHERE l.project_id = ?1
          AND l.user_id = ?2
          AND lower(l.email) = lower(?3)
   )
   AND NOT EXISTS (
       SELECT 1 FROM platform_users u
        WHERE u.project_id = ?1
          AND u.id = ?2
          AND lower(u.email) = lower(?3)
   );