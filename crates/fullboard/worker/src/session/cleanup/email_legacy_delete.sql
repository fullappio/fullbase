-- The address is no longer used by this account. Delete the imported legacy
-- identity row; its delete trigger releases the owner claim when no provider
-- identity still names the address.
DELETE FROM platform_legacy_identity_emails
 WHERE project_id = ?1
   AND user_id = ?2
   AND lower(email) = lower(?3);