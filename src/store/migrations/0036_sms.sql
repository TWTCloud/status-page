PRAGMA legacy_alter_table = ON;
CREATE TABLE page_subscription_next (
    org_id  INTEGER NOT NULL,
    page_id INTEGER NOT NULL,
    kind    TEXT NOT NULL CHECK (kind IN ('email', 'browser', 'sms')),
    PRIMARY KEY (org_id, page_id, kind),
    FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id) ON DELETE CASCADE
);

CREATE TABLE page_subscriber_next (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id         INTEGER NOT NULL,
    page_id        INTEGER NOT NULL,
    kind           TEXT NOT NULL CHECK (kind IN ('email', 'browser', 'sms')),
    address        BLOB NOT NULL,
    address_digest BLOB NOT NULL CHECK (length(address_digest) = 32),
    whole_page     INTEGER NOT NULL CHECK (whole_page IN (0, 1)),
    every_update   INTEGER NOT NULL CHECK (every_update IN (0, 1)),
    created_at     INTEGER NOT NULL,
    sms_purpose    TEXT CHECK (sms_purpose IN ('incidents', 'team', 'test')),
    sms_code       BLOB,
    sms_until      INTEGER,
    sms_token      BLOB,
    CHECK ((kind = 'sms') = (sms_purpose IS NOT NULL)),
    CHECK ((sms_code IS NULL) = (sms_until IS NULL)),
    UNIQUE (org_id, page_id, kind, address_digest),
    UNIQUE (org_id, page_id, id),
    FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id) ON DELETE CASCADE
);

INSERT INTO page_subscription_next SELECT * FROM page_subscription;
DROP TABLE page_subscription;
ALTER TABLE page_subscription_next RENAME TO page_subscription;

INSERT INTO page_subscriber_next (id, org_id, page_id, kind, address, address_digest, whole_page, every_update, created_at)
SELECT id, org_id, page_id, kind, address, address_digest, whole_page, every_update, created_at FROM page_subscriber;
-- Old unsubscribe links must never be able to delete a new subscriber.
INSERT INTO sqlite_sequence (name, seq)
SELECT 'page_subscriber_next', 0 WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'page_subscriber_next');
UPDATE sqlite_sequence SET seq = max(seq, coalesce(
    (SELECT seq FROM sqlite_sequence WHERE name = 'page_subscriber'), 0
)) WHERE name = 'page_subscriber_next';
DROP TABLE page_subscriber;
ALTER TABLE page_subscriber_next RENAME TO page_subscriber;

PRAGMA legacy_alter_table = OFF;

CREATE TABLE sms_gateway (
    org_id   INTEGER PRIMARY KEY REFERENCES organization(id) ON DELETE CASCADE,
    settings TEXT NOT NULL,
    secret   BLOB NOT NULL,
    alerted_day INTEGER
);
