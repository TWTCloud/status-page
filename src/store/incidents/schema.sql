-- Apply after the page and component schema. All times are Unix seconds UTC.
CREATE TABLE incident (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id       INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    page_id      INTEGER NOT NULL,
    public_id    TEXT NOT NULL DEFAULT ('i-' || lower(hex(randomblob(16)))),
    name         TEXT NOT NULL,
    impact       TEXT NOT NULL CHECK (impact IN ('none', 'minor', 'major', 'critical')),
    status       TEXT NOT NULL CHECK (status IN ('investigating', 'identified', 'monitoring', 'resolved')),
    automatic    INTEGER NOT NULL CHECK (automatic IN (0, 1)),
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL CHECK (updated_at >= created_at),
    published_at INTEGER,
    resolved_at  INTEGER,
    CHECK ((status = 'resolved') = (resolved_at IS NOT NULL)),
    CHECK (resolved_at IS NULL OR published_at IS NOT NULL),
    UNIQUE (org_id, id),
    UNIQUE (org_id, page_id, id),
    UNIQUE (org_id, page_id, public_id),
    FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id) ON DELETE CASCADE
);
CREATE INDEX incident_page_order ON incident(org_id, page_id, created_at DESC, public_id DESC)
    WHERE published_at IS NOT NULL;

CREATE TABLE incident_update (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id        INTEGER NOT NULL,
    incident_id   INTEGER NOT NULL,
    public_id     TEXT NOT NULL DEFAULT ('u-' || lower(hex(randomblob(16)))),
    status        TEXT NOT NULL CHECK (status IN ('investigating', 'identified', 'monitoring', 'resolved')),
    body_markdown TEXT NOT NULL,
    body_text     TEXT NOT NULL,
    display_at    INTEGER NOT NULL,
    UNIQUE (org_id, incident_id, public_id),
    FOREIGN KEY (org_id, incident_id) REFERENCES incident(org_id, id) ON DELETE CASCADE
);
CREATE INDEX incident_update_order ON incident_update(org_id, incident_id, id DESC);

CREATE TABLE incident_component (
    org_id         INTEGER NOT NULL,
    page_id        INTEGER NOT NULL,
    incident_id    INTEGER NOT NULL,
    component_id   INTEGER NOT NULL,
    override_state TEXT CHECK (override_state IN
        ('operational', 'degraded_performance', 'partial_outage', 'major_outage', 'under_maintenance', 'unknown')),
    PRIMARY KEY (org_id, page_id, incident_id, component_id),
    FOREIGN KEY (org_id, page_id, incident_id) REFERENCES incident(org_id, page_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, page_id, component_id) REFERENCES page_component(org_id, page_id, id) ON DELETE CASCADE
);
CREATE INDEX incident_component_by_component ON incident_component(org_id, page_id, component_id);

CREATE TABLE incident_template (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id        INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    name          TEXT NOT NULL,
    title         TEXT NOT NULL,
    impact        TEXT NOT NULL CHECK (impact IN ('none', 'minor', 'major', 'critical')),
    body_markdown TEXT NOT NULL,
    UNIQUE (org_id, id)
);

CREATE TABLE incident_observer (
    org_id       INTEGER NOT NULL,
    page_id      INTEGER NOT NULL,
    component_id INTEGER NOT NULL,
    monitor_id   INTEGER NOT NULL,
    position     INTEGER NOT NULL,
    episode      TEXT,
    PRIMARY KEY (org_id, page_id, component_id),
    FOREIGN KEY (org_id, page_id, component_id) REFERENCES page_component(org_id, page_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);
CREATE INDEX incident_observer_by_monitor ON incident_observer(org_id, monitor_id);

CREATE TABLE incident_episode (
    org_id       INTEGER NOT NULL,
    page_id      INTEGER NOT NULL,
    component_id INTEGER NOT NULL,
    episode      TEXT NOT NULL,
    PRIMARY KEY (org_id, page_id, component_id, episode),
    FOREIGN KEY (org_id, page_id, component_id) REFERENCES page_component(org_id, page_id, id) ON DELETE CASCADE
);

CREATE TABLE maintenance_announcement (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id         INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    page_id        INTEGER NOT NULL,
    maintenance_id INTEGER NOT NULL,
    occurrence     TEXT NOT NULL,
    withdrawn      INTEGER NOT NULL DEFAULT 0 CHECK (withdrawn IN (0, 1)),
    public_id      TEXT NOT NULL DEFAULT ('m-' || lower(hex(randomblob(16)))),
    update_id      TEXT NOT NULL DEFAULT ('u-' || lower(hex(randomblob(16)))),
    name           TEXT NOT NULL,
    body_markdown  TEXT NOT NULL,
    body_text      TEXT NOT NULL,
    created_at     INTEGER NOT NULL,
    updated_at     INTEGER NOT NULL,
    UNIQUE (org_id, id),
    UNIQUE (org_id, page_id, id),
    UNIQUE (org_id, page_id, public_id),
    UNIQUE (org_id, maintenance_id, page_id, occurrence),
    FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id) ON DELETE CASCADE
);
CREATE INDEX maintenance_announcement_by_page ON maintenance_announcement(org_id, page_id);

CREATE TABLE maintenance_announcement_component (
    org_id          INTEGER NOT NULL,
    page_id         INTEGER NOT NULL,
    announcement_id INTEGER NOT NULL,
    component_id    INTEGER NOT NULL,
    PRIMARY KEY (org_id, page_id, announcement_id, component_id),
    FOREIGN KEY (org_id, page_id, announcement_id)
        REFERENCES maintenance_announcement(org_id, page_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, page_id, component_id) REFERENCES page_component(org_id, page_id, id) ON DELETE CASCADE
);
CREATE INDEX maintenance_announcement_by_component ON maintenance_announcement_component(org_id, page_id, component_id);

-- Keep a mutation result and its request digest in the same commit as the mutation.
CREATE TABLE incident_request (
    org_id      INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    actor_kind  TEXT NOT NULL,
    actor       TEXT NOT NULL,
    operation   TEXT NOT NULL,
    key_digest  BLOB NOT NULL,
    fingerprint BLOB NOT NULL,
    response    TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    PRIMARY KEY (org_id, actor_kind, actor, operation, key_digest)
);
