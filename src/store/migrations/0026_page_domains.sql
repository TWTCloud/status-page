-- A claim on a host name. Several organisations may claim the same one: only the
-- TXT record holding a claim's own token can activate it.
CREATE TABLE page_domain (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id        INTEGER NOT NULL,
    page_id       INTEGER NOT NULL,
    hostname      TEXT NOT NULL CHECK (hostname = lower(hostname)),
    token         TEXT NOT NULL,
    active        INTEGER NOT NULL DEFAULT 0 CHECK (active IN (0, 1)),
    problem       TEXT CHECK (problem IN ('record_missing', 'dns_unavailable', 'hostname_taken')),
    cname_ok      INTEGER CHECK (cname_ok IN (0, 1)),
    created_at    INTEGER NOT NULL,
    checked_at    INTEGER,
    activated_at  INTEGER,
    -- Since when an active domain's TXT record has been absent.
    missing_since INTEGER,
    UNIQUE (org_id, hostname),
    FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id) ON DELETE CASCADE
);
CREATE INDEX page_domain_by_page ON page_domain(org_id, page_id);
-- One organisation at a time serves a host name.
CREATE UNIQUE INDEX page_domain_active ON page_domain(hostname) WHERE active = 1;
