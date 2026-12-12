ALTER TABLE location ADD COLUMN region TEXT;
ALTER TABLE location ADD COLUMN suspended_at INTEGER;
ALTER TABLE location ADD COLUMN config_revision INTEGER NOT NULL DEFAULT 1 CHECK (config_revision > 0);

-- Retain pre-Phase-4 placements. Older shared rows did not have a separate region.
UPDATE location SET region = name WHERE kind = 'agent' AND org_id IS NULL;

CREATE TRIGGER collector_location_insert BEFORE INSERT ON location
WHEN NOT (
    (NEW.kind = 'local' AND NEW.org_id IS NULL AND NEW.region IS NULL AND NEW.suspended_at IS NULL)
    OR (NEW.kind = 'agent' AND NEW.org_id IS NOT NULL AND NEW.region IS NULL)
    OR (NEW.kind = 'agent' AND NEW.org_id IS NULL AND NEW.region IS NOT NULL AND length(trim(NEW.region)) > 0)
)
BEGIN SELECT RAISE(ABORT, 'invalid collector location'); END;

CREATE TRIGGER collector_location_update BEFORE UPDATE OF id, org_id, kind, region, suspended_at ON location
WHEN NEW.id <> OLD.id OR NEW.org_id IS NOT OLD.org_id OR NEW.kind <> OLD.kind
     OR (NEW.kind = 'local' AND (NEW.region IS NOT NULL OR NEW.suspended_at IS NOT NULL))
     OR (NEW.org_id IS NOT NULL AND NEW.region IS NOT NULL)
     OR (NEW.kind = 'agent' AND NEW.org_id IS NULL AND (NEW.region IS NULL OR length(trim(NEW.region)) = 0))
BEGIN SELECT RAISE(ABORT, 'invalid collector location'); END;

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

-- Only a correctly bound private grant can survive the upgrade. Keep one
-- current credential per collector if old rows contain competing bindings.
UPDATE api_token SET revoked_at = unixepoch()
WHERE scope = 'agent' AND revoked_at IS NULL AND (
    monitor_id IS NOT NULL OR issued_by IS NULL OR NOT EXISTS (
        SELECT 1 FROM location WHERE id = api_token.agent_id AND kind = 'agent' AND org_id = api_token.org_id
    ) OR id IN (
        SELECT id FROM (
            SELECT id, row_number() OVER (PARTITION BY org_id, agent_id ORDER BY created_at DESC, id DESC) AS position
            FROM api_token t WHERE scope = 'agent' AND revoked_at IS NULL AND monitor_id IS NULL
              AND issued_by IS NOT NULL AND EXISTS (
                  SELECT 1 FROM location WHERE id = t.agent_id AND kind = 'agent' AND org_id = t.org_id
              )
        ) WHERE position > 1
    )
);

CREATE TABLE platform_agent_token (
    id           INTEGER PRIMARY KEY,
    collector_id INTEGER NOT NULL REFERENCES location(id) ON DELETE CASCADE,
    hash         BLOB NOT NULL UNIQUE CHECK (length(hash) = 32),
    issued_by    INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    created_at   INTEGER NOT NULL,
    expires_at   INTEGER,
    revoked_at   INTEGER
);
CREATE UNIQUE INDEX platform_agent_active ON platform_agent_token(collector_id) WHERE revoked_at IS NULL;
CREATE INDEX platform_agent_by_issuer ON platform_agent_token(issued_by);
CREATE UNIQUE INDEX private_agent_active ON api_token(agent_id) WHERE scope = 'agent' AND revoked_at IS NULL;
CREATE INDEX private_agent_binding ON api_token(agent_id) WHERE agent_id IS NOT NULL;

CREATE TRIGGER private_agent_token_insert BEFORE INSERT ON api_token
WHEN EXISTS (SELECT 1 FROM platform_agent_token WHERE hash = NEW.hash)
  OR (NEW.scope = 'agent' AND (
      NEW.monitor_id IS NOT NULL OR NEW.issued_by IS NULL OR NOT EXISTS (
          SELECT 1 FROM location WHERE id = NEW.agent_id AND kind = 'agent' AND org_id = NEW.org_id)))
  OR (NEW.scope <> 'agent' AND NEW.agent_id IS NOT NULL)
BEGIN SELECT RAISE(ABORT, 'invalid credential binding'); END;

CREATE TRIGGER private_agent_token_update BEFORE UPDATE OF hash, org_id, scope, monitor_id, agent_id, issued_by, revoked_at ON api_token
WHEN EXISTS (SELECT 1 FROM platform_agent_token WHERE hash = NEW.hash)
  OR (NEW.scope = 'agent' AND NEW.revoked_at IS NULL AND (
      NEW.monitor_id IS NOT NULL OR NEW.issued_by IS NULL OR NOT EXISTS (
          SELECT 1 FROM location WHERE id = NEW.agent_id AND kind = 'agent' AND org_id = NEW.org_id)))
  OR (NEW.scope <> 'agent' AND NEW.agent_id IS NOT NULL)
BEGIN SELECT RAISE(ABORT, 'invalid credential binding'); END;

CREATE TRIGGER private_collector_credential_binding BEFORE UPDATE OF hash, org_id, scope, agent_id, issued_by ON api_token
WHEN OLD.scope = 'agent' AND OLD.agent_id IS NOT NULL
 AND (NEW.hash IS NOT OLD.hash OR NEW.org_id IS NOT OLD.org_id OR NEW.scope IS NOT OLD.scope
      OR NEW.agent_id IS NOT OLD.agent_id OR NEW.issued_by IS NOT OLD.issued_by)
BEGIN SELECT RAISE(ABORT, 'collector credential binding is immutable'); END;

CREATE TRIGGER platform_agent_token_insert BEFORE INSERT ON platform_agent_token
WHEN EXISTS (SELECT 1 FROM api_token WHERE hash = NEW.hash)
  OR NOT EXISTS (SELECT 1 FROM location WHERE id = NEW.collector_id AND kind = 'agent' AND org_id IS NULL)
BEGIN SELECT RAISE(ABORT, 'invalid credential binding'); END;

CREATE TRIGGER platform_agent_token_update BEFORE UPDATE OF hash, collector_id, issued_by ON platform_agent_token
WHEN NEW.hash IS NOT OLD.hash OR NEW.collector_id IS NOT OLD.collector_id OR NEW.issued_by IS NOT OLD.issued_by
BEGIN SELECT RAISE(ABORT, 'collector credential binding is immutable'); END;

CREATE TRIGGER collector_location_delete BEFORE DELETE ON location BEGIN
    SELECT RAISE(ABORT, 'collector is assigned') WHERE OLD.kind = 'local'
        OR EXISTS (SELECT 1 FROM monitor WHERE location_id = OLD.id);
    -- The private binding has a restrictive FK. Remove it in this transaction;
    -- the platform binding is removed by its FK cascade.
    DELETE FROM api_token WHERE agent_id = OLD.id;
END;

CREATE TABLE platform_collector_audit (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id  INTEGER NOT NULL,
    collector_id INTEGER NOT NULL,
    action      TEXT NOT NULL,
    occurred_at INTEGER NOT NULL
);

-- Monotonic across deletions and SQLite rowid reuse.
CREATE TABLE collector_revision (generation INTEGER NOT NULL CHECK (generation > 0));
INSERT INTO collector_revision VALUES (1);
ALTER TABLE monitor ADD COLUMN assignment_generation INTEGER NOT NULL DEFAULT 1 CHECK (assignment_generation > 0);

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

CREATE TRIGGER collector_config_location_suspend AFTER UPDATE OF suspended_at ON location
WHEN NEW.kind = 'agent' AND NEW.suspended_at IS NOT OLD.suspended_at BEGIN
    UPDATE collector_revision SET generation = generation + 1;
    UPDATE monitor SET assignment_generation = (SELECT generation FROM collector_revision) WHERE location_id = NEW.id;
    UPDATE location SET config_revision = config_revision + 1 WHERE id = NEW.id;
END;

CREATE TRIGGER collector_config_org_suspend AFTER UPDATE OF suspended_at ON organization
WHEN NEW.suspended_at IS NOT OLD.suspended_at BEGIN
    UPDATE collector_revision SET generation = generation + 1;
    UPDATE monitor SET assignment_generation = (SELECT generation FROM collector_revision)
        WHERE org_id = NEW.id AND location_id IN (SELECT id FROM location WHERE kind = 'agent');
    UPDATE location SET config_revision = config_revision + 1 WHERE kind = 'agent'
        AND id IN (SELECT location_id FROM monitor WHERE org_id = NEW.id);
END;

CREATE TRIGGER collector_config_maintenance_insert AFTER INSERT ON maintenance BEGIN
    UPDATE location SET config_revision = config_revision + 1 WHERE kind = 'agent'
        AND id IN (SELECT location_id FROM monitor WHERE org_id = NEW.org_id);
END;
CREATE TRIGGER collector_config_maintenance_update AFTER UPDATE ON maintenance BEGIN
    UPDATE location SET config_revision = config_revision + 1 WHERE kind = 'agent'
        AND id IN (SELECT location_id FROM monitor WHERE org_id IN (OLD.org_id, NEW.org_id));
END;
CREATE TRIGGER collector_config_maintenance_delete AFTER DELETE ON maintenance BEGIN
    UPDATE location SET config_revision = config_revision + 1 WHERE kind = 'agent'
        AND id IN (SELECT location_id FROM monitor WHERE org_id = OLD.org_id);
END;
CREATE TRIGGER collector_config_target_insert AFTER INSERT ON maintenance_monitor BEGIN
    UPDATE location SET config_revision = config_revision + 1 WHERE kind = 'agent'
        AND id IN (SELECT location_id FROM monitor WHERE org_id = NEW.org_id);
END;
CREATE TRIGGER collector_config_target_delete AFTER DELETE ON maintenance_monitor BEGIN
    UPDATE location SET config_revision = config_revision + 1 WHERE kind = 'agent'
        AND id IN (SELECT location_id FROM monitor WHERE org_id = OLD.org_id);
END;
CREATE TRIGGER collector_config_target_update AFTER UPDATE ON maintenance_monitor BEGIN
    UPDATE location SET config_revision = config_revision + 1 WHERE kind = 'agent'
        AND id IN (SELECT location_id FROM monitor WHERE org_id IN (OLD.org_id, NEW.org_id));
END;

CREATE TRIGGER collector_config_zone_insert AFTER INSERT ON organization_preference BEGIN
    UPDATE location SET config_revision = config_revision + 1 WHERE kind = 'agent'
        AND id IN (SELECT location_id FROM monitor WHERE org_id = NEW.org_id);
END;
CREATE TRIGGER collector_config_zone_update AFTER UPDATE OF time_zone ON organization_preference BEGIN
    UPDATE location SET config_revision = config_revision + 1 WHERE kind = 'agent'
        AND id IN (SELECT location_id FROM monitor WHERE org_id = NEW.org_id);
END;
CREATE TRIGGER collector_config_zone_delete AFTER DELETE ON organization_preference BEGIN
    UPDATE location SET config_revision = config_revision + 1 WHERE kind = 'agent'
        AND id IN (SELECT location_id FROM monitor WHERE org_id = OLD.org_id);
END;
