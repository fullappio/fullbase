DROP TRIGGER platform_account_tokens_contact_changed;

CREATE TRIGGER platform_account_tokens_contact_changed AFTER UPDATE OF email ON platform_users
WHEN NEW.email IS NOT OLD.email
BEGIN
    DELETE FROM platform_account_tokens
    WHERE project_id = OLD.project_id AND user_id = OLD.id AND kind <> 'generic';
END;
