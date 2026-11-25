-- Detach a deleted account from a device that still holds another account's
-- session. `active_user_id` and `active_session_id` are cleared together to
-- satisfy the table's paired-null check; the client metadata that named the
-- deleted account is erased with them.
UPDATE platform_auth_devices
   SET active_user_id = NULL,
       active_session_id = NULL,
       client_metadata = '{}',
       updated_at_ms = max(updated_at_ms, CAST(unixepoch('subsec') * 1000 AS INTEGER))
 WHERE project_id = ?1
   AND (
       active_user_id = ?2
       OR EXISTS (
           SELECT 1 FROM platform_sessions s
            WHERE s.project_id = platform_auth_devices.project_id
              AND s.device_id = platform_auth_devices.id
              AND s.user_id = ?2
       )
   );