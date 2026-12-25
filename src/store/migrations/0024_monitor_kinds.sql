-- Foreign keys are disabled on the migration connection before the transaction.
-- Legacy rename leaves references from other tables and triggers pointing at monitor.
PRAGMA legacy_alter_table = ON;

-- The server's list of types is the authority: a new type no longer rebuilds this table.
CREATE TABLE monitor_any_kind (
    id                  INTEGER PRIMARY KEY,
    org_id              INTEGER NOT NULL REFERENCES organization(id),
    name                TEXT NOT NULL,
    description         TEXT,
    active              INTEGER NOT NULL CHECK (active IN (0, 1)),
    location_id         INTEGER NOT NULL REFERENCES location(id),
    kind                TEXT NOT NULL,
    spec                BLOB NOT NULL,
    interval            INTEGER NOT NULL CHECK (interval BETWEEN 20 AND 86400),
    retry_interval      INTEGER NOT NULL CHECK (retry_interval BETWEEN 20 AND 86400),
    max_retries         INTEGER NOT NULL CHECK (max_retries BETWEEN 0 AND 10),
    timeout             INTEGER NOT NULL CHECK (timeout BETWEEN 1 AND interval * 4 / 5),
    resend_interval     INTEGER NOT NULL CHECK (resend_interval BETWEEN 0 AND 1000),
    parent              INTEGER,
    upside_down         INTEGER NOT NULL CHECK (upside_down IN (0, 1)),
    expiry_notification INTEGER NOT NULL CHECK (expiry_notification IN (0, 1)),
    assignment_generation INTEGER NOT NULL DEFAULT 1 CHECK (assignment_generation > 0),
    created_at          INTEGER,
    UNIQUE (org_id, id),
    UNIQUE (org_id, name),
    FOREIGN KEY (org_id, parent) REFERENCES monitor(org_id, id)
);

INSERT INTO monitor_any_kind (
    id, org_id, name, description, active, location_id, kind, spec, interval, retry_interval,
    max_retries, timeout, resend_interval, parent, upside_down, expiry_notification, assignment_generation, created_at
)
SELECT
    id, org_id, name, description, active, location_id, kind, spec, interval, retry_interval,
    max_retries, timeout, resend_interval, parent, upside_down, expiry_notification, assignment_generation, created_at
FROM monitor;
DROP TABLE monitor;
ALTER TABLE monitor_any_kind RENAME TO monitor;
PRAGMA legacy_alter_table = OFF;

CREATE INDEX monitor_by_parent ON monitor(org_id, parent);

CREATE TRIGGER monitor_location_insert BEFORE INSERT ON monitor
WHEN EXISTS (SELECT 1 FROM location WHERE id = NEW.location_id AND org_id <> NEW.org_id)
BEGIN
    SELECT RAISE(ABORT, 'invalid monitor location');
END;

CREATE TRIGGER monitor_location_update BEFORE UPDATE OF org_id, location_id ON monitor
WHEN EXISTS (SELECT 1 FROM location WHERE id = NEW.location_id AND org_id <> NEW.org_id)
BEGIN
    SELECT RAISE(ABORT, 'invalid monitor location');
END;

CREATE INDEX monitor_by_location ON monitor(location_id, org_id);
CREATE TRIGGER collector_monitor_insert BEFORE INSERT ON monitor
WHEN NEW.kind IN ('push', 'group') AND EXISTS (
    SELECT 1 FROM location WHERE id = NEW.location_id AND kind <> 'local'
)
BEGIN SELECT RAISE(ABORT, 'monitor requires local execution'); END;

CREATE TRIGGER collector_monitor_update BEFORE UPDATE OF location_id, kind ON monitor
WHEN NEW.kind IN ('push', 'group') AND EXISTS (
    SELECT 1 FROM location WHERE id = NEW.location_id AND kind <> 'local'
)
BEGIN SELECT RAISE(ABORT, 'monitor requires local execution'); END;

CREATE TRIGGER collector_assignment_insert AFTER INSERT ON monitor BEGIN
    UPDATE collector_revision SET generation = generation + 1;
    UPDATE monitor SET assignment_generation = (SELECT generation FROM collector_revision) WHERE id = NEW.id;
    UPDATE location SET config_revision = config_revision + 1 WHERE id = NEW.location_id AND kind = 'agent';
END;

CREATE TRIGGER collector_assignment_update AFTER UPDATE OF location_id, org_id, kind, active, spec ON monitor
WHEN NEW.location_id <> OLD.location_id OR NEW.org_id <> OLD.org_id OR (
    EXISTS (SELECT 1 FROM location WHERE id = NEW.location_id AND kind = 'agent')
    AND (NEW.kind <> OLD.kind OR NEW.active <> OLD.active OR NEW.spec <> OLD.spec)
)
BEGIN
    UPDATE collector_revision SET generation = generation + 1;
    UPDATE monitor SET assignment_generation = (SELECT generation FROM collector_revision) WHERE id = NEW.id;
END;

CREATE TRIGGER collector_config_monitor_move AFTER UPDATE OF location_id, org_id, kind, active, spec,
    interval, retry_interval, max_retries, timeout, resend_interval, upside_down, parent ON monitor
BEGIN
    UPDATE location SET config_revision = config_revision + 1
        WHERE id IN (OLD.location_id, NEW.location_id) AND kind = 'agent';
    -- A changed ancestor can alter inherited maintenance on other collectors.
    UPDATE location SET config_revision = config_revision + 1 WHERE kind = 'agent' AND NEW.parent IS NOT OLD.parent
        AND (NEW.kind = 'group' OR OLD.kind = 'group')
        AND id IN (SELECT location_id FROM monitor WHERE org_id IN (OLD.org_id, NEW.org_id));
END;

CREATE TRIGGER collector_config_monitor_delete AFTER DELETE ON monitor BEGIN
    UPDATE location SET config_revision = config_revision + 1 WHERE id = OLD.location_id AND kind = 'agent';
END;

CREATE TRIGGER maintenance_hierarchy_status_page_update AFTER UPDATE OF parent ON monitor
WHEN NEW.parent IS NOT OLD.parent BEGIN
    UPDATE status_page SET revision = revision + 1 WHERE org_id = NEW.org_id AND id IN (
        SELECT page_id FROM maintenance_announcement WHERE org_id = NEW.org_id
    );
END;

CREATE TRIGGER collector_assignment_reset AFTER UPDATE OF assignment_generation ON monitor
WHEN NEW.assignment_generation <> OLD.assignment_generation BEGIN
    DELETE FROM collector_observation WHERE org_id = OLD.org_id AND monitor_id = OLD.id;
    DELETE FROM monitor_tls WHERE org_id = OLD.org_id AND monitor_id = OLD.id;
    DELETE FROM incident_important_beat WHERE org_id = OLD.org_id AND monitor_id = OLD.id;
    UPDATE incident_observer SET episode = NULL WHERE org_id = OLD.org_id AND monitor_id = OLD.id;
END;

CREATE TRIGGER monitor_created_at_insert AFTER INSERT ON monitor
WHEN NEW.created_at IS NULL
BEGIN
    UPDATE monitor SET created_at = unixepoch() WHERE id = NEW.id;
END;
