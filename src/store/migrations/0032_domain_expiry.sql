CREATE TABLE monitor_domain_check (
    org_id           INTEGER NOT NULL,
    monitor_id       INTEGER NOT NULL,
    attempted_at     INTEGER NOT NULL,
    observation      TEXT,
    rdap_expires_on  TEXT,
    alerted_statuses TEXT NOT NULL DEFAULT '[]',
    PRIMARY KEY (org_id, monitor_id),
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);

CREATE TABLE monitor_domain_notice (
    org_id       INTEGER NOT NULL,
    monitor_id   INTEGER NOT NULL,
    expires_on   TEXT NOT NULL,
    days         INTEGER NOT NULL CHECK (days IN (60, 30, 14, 7, 1)),
    PRIMARY KEY (org_id, monitor_id, expires_on, days),
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);

CREATE INDEX active_domain_monitor ON monitor(id) WHERE kind = 'domain' AND active = 1;
