CREATE TABLE organization (
    id           INTEGER PRIMARY KEY,
    slug         TEXT NOT NULL UNIQUE,
    name         TEXT NOT NULL,
    created_at   INTEGER NOT NULL,
    suspended_at INTEGER
);
INSERT INTO organization (slug, name, created_at) VALUES ('default', 'Default', unixepoch());

CREATE TABLE setting (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);
INSERT INTO setting (key, value) VALUES ('max_concurrent_checks', '64'), ('keep_data_days', '180');

CREATE TABLE location (
    id     INTEGER PRIMARY KEY,
    org_id INTEGER REFERENCES organization(id),
    name   TEXT NOT NULL,
    kind   TEXT NOT NULL CHECK (kind IN ('local', 'agent')),
    UNIQUE (org_id, name)
);
CREATE UNIQUE INDEX location_platform_name ON location(name) WHERE org_id IS NULL;
INSERT INTO location (name, kind) VALUES ('local', 'local');

CREATE TABLE monitor (
    id                  INTEGER PRIMARY KEY,
    org_id              INTEGER NOT NULL REFERENCES organization(id),
    name                TEXT NOT NULL,
    description         TEXT,
    active              INTEGER NOT NULL CHECK (active IN (0, 1)),
    location_id         INTEGER NOT NULL REFERENCES location(id),
    kind                TEXT NOT NULL CHECK (kind IN ('http', 'keyword', 'json-query', 'dns', 'port', 'ping', 'push', 'group')),
    spec                BLOB NOT NULL,
    interval            INTEGER NOT NULL CHECK (interval BETWEEN 20 AND 86400),
    retry_interval      INTEGER NOT NULL CHECK (retry_interval BETWEEN 20 AND 86400),
    max_retries         INTEGER NOT NULL CHECK (max_retries BETWEEN 0 AND 10),
    timeout             INTEGER NOT NULL CHECK (timeout BETWEEN 1 AND interval * 4 / 5),
    resend_interval     INTEGER NOT NULL CHECK (resend_interval BETWEEN 0 AND 1000),
    parent              INTEGER,
    upside_down         INTEGER NOT NULL CHECK (upside_down IN (0, 1)),
    expiry_notification INTEGER NOT NULL CHECK (expiry_notification IN (0, 1)),
    UNIQUE (org_id, id),
    UNIQUE (org_id, name),
    FOREIGN KEY (org_id, parent) REFERENCES monitor(org_id, id)
);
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

CREATE TABLE notification (
    id         INTEGER PRIMARY KEY,
    org_id     INTEGER NOT NULL REFERENCES organization(id),
    name       TEXT NOT NULL,
    kind       TEXT NOT NULL CHECK (kind IN ('webhook', 'discord')),
    config     BLOB NOT NULL,
    is_default INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
    UNIQUE (org_id, id),
    UNIQUE (org_id, name)
);

CREATE TABLE monitor_notification (
    org_id          INTEGER NOT NULL REFERENCES organization(id),
    monitor_id      INTEGER NOT NULL,
    notification_id INTEGER NOT NULL,
    PRIMARY KEY (org_id, monitor_id, notification_id),
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, notification_id) REFERENCES notification(org_id, id) ON DELETE CASCADE
);
CREATE INDEX monitor_notification_by_channel ON monitor_notification(org_id, notification_id);

CREATE TABLE heartbeat (
    uuid        TEXT NOT NULL UNIQUE,
    org_id      INTEGER NOT NULL REFERENCES organization(id),
    monitor_id  INTEGER NOT NULL,
    time        INTEGER NOT NULL,
    status      INTEGER NOT NULL CHECK (status BETWEEN 0 AND 3),
    msg         TEXT NOT NULL CHECK (length(msg) <= 200),
    ping_ms     INTEGER,
    important   INTEGER NOT NULL CHECK (important IN (0, 1)),
    duration_s  INTEGER NOT NULL,
    retries     INTEGER NOT NULL,
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);
CREATE INDEX heartbeat_monitor_time ON heartbeat(monitor_id, time);
CREATE INDEX heartbeat_org_time ON heartbeat(org_id, time);
CREATE INDEX heartbeat_org_monitor ON heartbeat(org_id, monitor_id);

CREATE TABLE stat_minutely (
    org_id      INTEGER NOT NULL REFERENCES organization(id),
    monitor_id  INTEGER NOT NULL,
    timestamp   INTEGER NOT NULL,
    up          INTEGER NOT NULL DEFAULT 0,
    down        INTEGER NOT NULL DEFAULT 0,
    maintenance INTEGER NOT NULL DEFAULT 0,
    ping_avg    REAL,
    ping_min    INTEGER,
    ping_max    INTEGER,
    PRIMARY KEY (monitor_id, timestamp),
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);
CREATE INDEX stat_minutely_org_time ON stat_minutely(org_id, timestamp);
CREATE INDEX stat_minutely_org_monitor ON stat_minutely(org_id, monitor_id);

CREATE TABLE stat_hourly (
    org_id      INTEGER NOT NULL REFERENCES organization(id),
    monitor_id  INTEGER NOT NULL,
    timestamp   INTEGER NOT NULL,
    up          INTEGER NOT NULL DEFAULT 0,
    down        INTEGER NOT NULL DEFAULT 0,
    maintenance INTEGER NOT NULL DEFAULT 0,
    ping_avg    REAL,
    ping_min    INTEGER,
    ping_max    INTEGER,
    PRIMARY KEY (monitor_id, timestamp),
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);
CREATE INDEX stat_hourly_org_time ON stat_hourly(org_id, timestamp);
CREATE INDEX stat_hourly_org_monitor ON stat_hourly(org_id, monitor_id);

CREATE TABLE stat_daily (
    org_id      INTEGER NOT NULL REFERENCES organization(id),
    monitor_id  INTEGER NOT NULL,
    timestamp   INTEGER NOT NULL,
    up          INTEGER NOT NULL DEFAULT 0,
    down        INTEGER NOT NULL DEFAULT 0,
    maintenance INTEGER NOT NULL DEFAULT 0,
    ping_avg    REAL,
    ping_min    INTEGER,
    ping_max    INTEGER,
    PRIMARY KEY (monitor_id, timestamp),
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);
CREATE INDEX stat_daily_org_time ON stat_daily(org_id, timestamp);
CREATE INDEX stat_daily_org_monitor ON stat_daily(org_id, monitor_id);

CREATE TABLE notification_outbox (
    id              INTEGER PRIMARY KEY,
    org_id          INTEGER NOT NULL REFERENCES organization(id),
    notification_id INTEGER NOT NULL,
    monitor_id      INTEGER NOT NULL,
    payload         TEXT NOT NULL,
    created_at      INTEGER NOT NULL,
    next_attempt_at INTEGER NOT NULL,
    attempts        INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (org_id, notification_id) REFERENCES notification(org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);
CREATE INDEX notification_outbox_org_due ON notification_outbox(org_id, next_attempt_at);

CREATE TABLE api_token (
    id           INTEGER PRIMARY KEY,
    org_id       INTEGER NOT NULL REFERENCES organization(id),
    hash         BLOB NOT NULL UNIQUE CHECK (length(hash) = 32),
    name         TEXT NOT NULL,
    scope        TEXT NOT NULL,
    monitor_id   INTEGER,
    agent_id     INTEGER REFERENCES location(id),
    expires_at   INTEGER,
    last_used_at INTEGER,
    CHECK (scope <> 'push' OR (monitor_id IS NOT NULL AND agent_id IS NULL)),
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);
CREATE INDEX api_token_org_monitor ON api_token(org_id, monitor_id);
CREATE UNIQUE INDEX api_token_one_push_per_monitor ON api_token(org_id, monitor_id) WHERE scope = 'push';
