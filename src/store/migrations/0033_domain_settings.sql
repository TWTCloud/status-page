CREATE TABLE monitor_domain_settings (
    org_id          INTEGER NOT NULL,
    monitor_id      INTEGER NOT NULL,
    generation      TEXT NOT NULL,
    config          TEXT NOT NULL,
    reference       TEXT,
    pending         TEXT,
    pending_at      INTEGER,
    last_checked_at INTEGER,
    dns_read        INTEGER,
    PRIMARY KEY (org_id, monitor_id),
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE,
    CHECK ((pending IS NULL) = (pending_at IS NULL))
);
