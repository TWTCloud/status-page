ALTER TABLE page_component ADD COLUMN public_response_times INTEGER NOT NULL DEFAULT 0
    CHECK (public_response_times IN (0, 1));

CREATE TRIGGER monitor_group_hide_response_times AFTER UPDATE OF kind ON monitor
WHEN NEW.kind = 'group' AND OLD.kind <> 'group' BEGIN
    UPDATE page_component SET public_response_times = 0, updated_at = unixepoch()
    WHERE org_id = NEW.org_id AND monitor_id = NEW.id AND public_response_times = 1;
END;
