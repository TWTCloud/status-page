-- What the visitors of a page may subscribe to. Nothing until its owner turns it on.
CREATE TABLE page_subscription_next (
    org_id  INTEGER NOT NULL,
    page_id INTEGER NOT NULL,
    kind    TEXT NOT NULL CHECK (kind IN ('email', 'browser')),
    PRIMARY KEY (org_id, page_id, kind),
    FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id) ON DELETE CASCADE
);

CREATE TABLE page_subscriber_next (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id         INTEGER NOT NULL,
    page_id        INTEGER NOT NULL,
    kind           TEXT NOT NULL CHECK (kind IN ('email', 'browser')),
    address        BLOB NOT NULL,
    address_digest BLOB NOT NULL CHECK (length(address_digest) = 32),
    whole_page     INTEGER NOT NULL CHECK (whole_page IN (0, 1)),
    every_update   INTEGER NOT NULL CHECK (every_update IN (0, 1)),
    created_at     INTEGER NOT NULL,
    UNIQUE (org_id, page_id, kind, address_digest),
    UNIQUE (org_id, page_id, id),
    FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id) ON DELETE CASCADE
);

INSERT INTO page_subscription_next SELECT * FROM page_subscription;
DROP TABLE page_subscription;
ALTER TABLE page_subscription_next RENAME TO page_subscription;

INSERT INTO page_subscriber_next SELECT * FROM page_subscriber;
-- Old unsubscribe links must never be able to delete a new subscriber.
INSERT INTO sqlite_sequence (name, seq)
SELECT 'page_subscriber_next', 0 WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'page_subscriber_next');
UPDATE sqlite_sequence SET seq = max(seq, coalesce(
    (SELECT seq FROM sqlite_sequence WHERE name = 'page_subscriber'), 0
)) WHERE name = 'page_subscriber_next';
DROP TABLE page_subscriber;
ALTER TABLE page_subscriber_next RENAME TO page_subscriber;

CREATE TABLE browser_push_key (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    private_key BLOB NOT NULL
);

ALTER TABLE incident ADD COLUMN push_topic TEXT;

CREATE TRIGGER browser_page_slug AFTER UPDATE OF slug ON status_page
WHEN OLD.slug <> NEW.slug
BEGIN
    DELETE FROM page_subscriber WHERE org_id = NEW.org_id AND page_id = NEW.id AND kind = 'browser';
END;

CREATE TRIGGER browser_domain_change AFTER UPDATE OF active ON page_domain
WHEN OLD.active <> NEW.active
BEGIN
    DELETE FROM page_subscriber WHERE org_id = NEW.org_id AND page_id = NEW.page_id AND kind = 'browser';
END;

CREATE TRIGGER browser_domain_delete AFTER DELETE ON page_domain
WHEN OLD.active = 1
BEGIN
    DELETE FROM page_subscriber WHERE org_id = OLD.org_id AND page_id = OLD.page_id AND kind = 'browser';
END;
