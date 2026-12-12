CREATE TABLE cert_notice (
    org_id      INTEGER NOT NULL REFERENCES organization(id),
    monitor_id  INTEGER NOT NULL,
    fingerprint TEXT NOT NULL,
    days        INTEGER NOT NULL CHECK (days > 0),
    PRIMARY KEY (monitor_id, fingerprint, days),
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);
CREATE INDEX cert_notice_org_monitor ON cert_notice(org_id, monitor_id);

INSERT INTO setting (key, value) VALUES ('tls_expiry_notify_days', '[7,14,21]');
