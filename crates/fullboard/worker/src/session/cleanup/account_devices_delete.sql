-- Remove devices that only ever held the deleted account's sessions. A device
-- that also holds another account's session survives; the next statement
-- detaches the deleted account from it.
DELETE FROM platform_auth_devices
 WHERE project_id = ?1
   AND id IN (
       SELECT d.id
         FROM platform_auth_devices d
        WHERE d.project_id = ?1
          AND (
              d.active_user_id = ?2
              OR EXISTS (
                  SELECT 1 FROM platform_sessions s
                   WHERE s.project_id = d.project_id
                     AND s.device_id = d.id
                     AND s.user_id = ?2
              )
          )
          AND NOT EXISTS (
              SELECT 1 FROM platform_sessions other
               WHERE other.project_id = d.project_id
                 AND other.device_id = d.id
                 AND other.user_id <> ?2
          )
   );