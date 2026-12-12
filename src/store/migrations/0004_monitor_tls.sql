CREATE TABLE monitor_tls (
    org_id             INTEGER NOT NULL,
    monitor_id         INTEGER NOT NULL PRIMARY KEY,
    subject            TEXT NOT NULL,
    issuer             TEXT NOT NULL,
    not_after          INTEGER NOT NULL,
    fingerprint_sha256 TEXT NOT NULL,
    observed_at        INTEGER NOT NULL,
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);
CREATE INDEX monitor_tls_by_org ON monitor_tls(org_id, monitor_id);
