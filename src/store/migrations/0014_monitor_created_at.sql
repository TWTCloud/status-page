ALTER TABLE monitor ADD COLUMN created_at INTEGER;

-- A monitor ID can be reused. A deletion after creation invalidates the
-- older timestamp for that ID, and a creation event can describe a group.
WITH last_lifecycle_event AS (
    SELECT max(id) AS id FROM audit_event
    WHERE resource IN ('monitor', 'group') AND action IN ('created', 'deleted')
    GROUP BY org_id, resource_id
)
UPDATE monitor AS m SET created_at = a.occurred_at
FROM audit_event AS a JOIN last_lifecycle_event AS latest ON a.id = latest.id
WHERE m.org_id = a.org_id AND m.id = a.resource_id AND a.action = 'created';

CREATE TRIGGER monitor_created_at_insert AFTER INSERT ON monitor
WHEN NEW.created_at IS NULL
BEGIN
    UPDATE monitor SET created_at = unixepoch() WHERE id = NEW.id;
END;

-- Browser and API mutations use the application clock for the creation event.
CREATE TRIGGER monitor_created_at_audit AFTER INSERT ON audit_event
WHEN NEW.action = 'created' AND NEW.resource IN ('monitor', 'group')
BEGIN
    UPDATE monitor SET created_at = NEW.occurred_at
    WHERE org_id = NEW.org_id AND id = NEW.resource_id;
END;
