-- What a page tells its visitors by itself. Without a row, an outage prepares a
-- draft and a slowdown prepares nothing, as before this migration.
CREATE TABLE page_automation (
    org_id        INTEGER NOT NULL,
    page_id       INTEGER NOT NULL,
    kind          TEXT NOT NULL CHECK (kind IN ('outage', 'slowdown')),
    mode          TEXT NOT NULL CHECK (mode IN ('off', 'manual', 'delayed', 'immediate')),
    delay_s       INTEGER NOT NULL CHECK (delay_s BETWEEN 60 AND 86400),
    title         TEXT,
    body_markdown TEXT,
    PRIMARY KEY (org_id, page_id, kind),
    CHECK (kind = 'slowdown' OR mode <> 'off'),
    FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id) ON DELETE CASCADE
);

-- Only the services that differ from their page.
CREATE TABLE component_automation (
    org_id       INTEGER NOT NULL,
    page_id      INTEGER NOT NULL,
    component_id INTEGER NOT NULL,
    kind         TEXT NOT NULL CHECK (kind IN ('outage', 'slowdown')),
    mode         TEXT NOT NULL CHECK (mode IN ('off', 'manual', 'delayed', 'immediate')),
    delay_s      INTEGER NOT NULL CHECK (delay_s BETWEEN 60 AND 86400),
    PRIMARY KEY (org_id, page_id, component_id, kind),
    CHECK (kind = 'slowdown' OR mode <> 'off'),
    FOREIGN KEY (org_id, page_id, component_id) REFERENCES page_component(org_id, page_id, id) ON DELETE CASCADE
);

-- The services an incident still follows by itself. Any action of a person on
-- the incident deletes its rows, which is what stops the automation for good.
CREATE TABLE incident_automation (
    org_id       INTEGER NOT NULL,
    page_id      INTEGER NOT NULL,
    component_id INTEGER NOT NULL,
    kind         TEXT NOT NULL CHECK (kind IN ('outage', 'slowdown')),
    incident_id  INTEGER NOT NULL,
    started_at   INTEGER NOT NULL,
    publish_at   INTEGER NOT NULL,
    shown        INTEGER NOT NULL DEFAULT 0 CHECK (shown IN (0, 1)),
    recovered_at INTEGER,
    PRIMARY KEY (org_id, page_id, component_id, kind),
    FOREIGN KEY (org_id, page_id, component_id) REFERENCES page_component(org_id, page_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, page_id, incident_id) REFERENCES incident(org_id, page_id, id) ON DELETE CASCADE
);
CREATE INDEX incident_automation_by_incident ON incident_automation(org_id, page_id, incident_id);

-- A slowdown has no important beat of its own: its episode is kept here while it lasts.
CREATE TABLE incident_slowdown (
    org_id       INTEGER NOT NULL,
    page_id      INTEGER NOT NULL,
    component_id INTEGER NOT NULL,
    PRIMARY KEY (org_id, page_id, component_id),
    FOREIGN KEY (org_id, page_id, component_id) REFERENCES page_component(org_id, page_id, id) ON DELETE CASCADE
);

-- Lets the team's alert link to the incident of the episode it reports.
ALTER TABLE incident_episode ADD COLUMN incident_id INTEGER;

ALTER TABLE incident_update ADD COLUMN automatic INTEGER NOT NULL DEFAULT 0 CHECK (automatic IN (0, 1));

-- The audit log only took accounts and tokens. Drafts recorded before this
-- migration stay in incident_automation_audit, which nothing writes any more.
CREATE TABLE audit_event_next (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id      INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    actor_kind  TEXT NOT NULL CHECK (actor_kind IN ('account', 'token', 'automation')),
    actor_id    INTEGER NOT NULL,
    resource    TEXT NOT NULL,
    resource_id INTEGER,
    action      TEXT NOT NULL,
    occurred_at INTEGER NOT NULL,
    provider    TEXT,
    detail      TEXT CHECK (detail IS NULL OR json_valid(detail))
);
INSERT INTO audit_event_next (id, org_id, actor_kind, actor_id, resource, resource_id, action, occurred_at, provider, detail)
    SELECT id, org_id, actor_kind, actor_id, resource, resource_id, action, occurred_at, provider, detail FROM audit_event;
DROP TABLE audit_event;
ALTER TABLE audit_event_next RENAME TO audit_event;
CREATE INDEX audit_event_by_org_id ON audit_event(org_id, id);
CREATE INDEX audit_event_by_org_time ON audit_event(org_id, occurred_at);
CREATE TRIGGER monitor_created_at_audit AFTER INSERT ON audit_event
WHEN NEW.action = 'created' AND NEW.resource IN ('monitor', 'group')
BEGIN
    UPDATE monitor SET created_at = NEW.occurred_at
    WHERE org_id = NEW.org_id AND id = NEW.resource_id;
END;
