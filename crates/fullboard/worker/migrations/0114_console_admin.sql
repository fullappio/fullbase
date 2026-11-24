-- Alert email opt-outs for console users.
--
-- The reference keeps `alertsUnsubscribed` as an array attribute on the platform
-- user: monitor IDs whose alert emails the user stopped, plus `type:<type>` for
-- every alert email of a type. The console unsubscribe routes read and update it
-- by token, without a session.
--
-- The users importer does not carry the attribute yet, so an exported user loses
-- its opt-outs; the empty default matches a user that never unsubscribed.

ALTER TABLE platform_users ADD COLUMN alerts_unsubscribed TEXT NOT NULL DEFAULT '[]'
    CHECK (json_valid(alerts_unsubscribed) AND json_type(alerts_unsubscribed) = 'array');