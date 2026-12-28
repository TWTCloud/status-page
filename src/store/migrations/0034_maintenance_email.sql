ALTER TABLE maintenance_announcement ADD COLUMN email_started_at INTEGER;
ALTER TABLE maintenance_announcement ADD COLUMN reminder_hours INTEGER CHECK (reminder_hours > 0);
ALTER TABLE maintenance_announcement ADD COLUMN email_due_at INTEGER;
CREATE INDEX maintenance_email_due ON maintenance_announcement(email_due_at) WHERE email_due_at IS NOT NULL;

CREATE TABLE page_subscriber_maintenance (
    org_id          INTEGER NOT NULL,
    page_id         INTEGER NOT NULL,
    announcement_id INTEGER NOT NULL,
    subscriber_id   INTEGER NOT NULL,
    announced_at    INTEGER NOT NULL,
    reminded        INTEGER NOT NULL DEFAULT 0 CHECK (reminded IN (0, 1)),
    PRIMARY KEY (org_id, page_id, announcement_id, subscriber_id),
    FOREIGN KEY (org_id, page_id, announcement_id)
        REFERENCES maintenance_announcement(org_id, page_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, page_id, subscriber_id) REFERENCES page_subscriber(org_id, page_id, id) ON DELETE CASCADE
);
CREATE INDEX page_subscriber_maintenance_by_subscriber ON page_subscriber_maintenance(org_id, page_id, subscriber_id);

DROP TRIGGER incident_report_withdraw;
ALTER TABLE page_delivery RENAME TO old_page_delivery;
CREATE TABLE page_delivery (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id          INTEGER NOT NULL,
    page_id         INTEGER NOT NULL,
    subscriber_id   INTEGER,
    incident_id     INTEGER,
    update_id       INTEGER REFERENCES incident_update(id) ON DELETE CASCADE,
    request         BLOB,
    expires_at      INTEGER NOT NULL,
    next_attempt_at INTEGER NOT NULL,
    attempts        INTEGER NOT NULL DEFAULT 0,
    report          INTEGER NOT NULL DEFAULT 0 CHECK (report IN (0, 1)),
    announcement_id INTEGER,
    maintenance_message TEXT CHECK (maintenance_message IN ('announcement', 'reminder', 'cancellation')),
    CHECK ((announcement_id IS NULL) = (maintenance_message IS NULL)),
    CHECK ((request IS NULL) = (subscriber_id IS NOT NULL AND (
        (announcement_id IS NULL AND incident_id IS NOT NULL AND update_id IS NOT NULL)
        OR (announcement_id IS NOT NULL AND incident_id IS NULL AND update_id IS NULL)))),
    FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, page_id, subscriber_id) REFERENCES page_subscriber(org_id, page_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, page_id, incident_id) REFERENCES incident(org_id, page_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, page_id, announcement_id)
        REFERENCES maintenance_announcement(org_id, page_id, id) ON DELETE CASCADE
);
INSERT INTO page_delivery (id, org_id, page_id, subscriber_id, incident_id, update_id,
                           request, expires_at, next_attempt_at, attempts, report)
SELECT id, org_id, page_id, subscriber_id, incident_id, update_id,
       request, expires_at, next_attempt_at, attempts, report FROM old_page_delivery;
INSERT INTO sqlite_sequence (name, seq)
SELECT 'page_delivery', seq FROM sqlite_sequence WHERE name = 'old_page_delivery'
  AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'page_delivery');
UPDATE sqlite_sequence SET seq = max(seq, (SELECT seq FROM sqlite_sequence WHERE name = 'old_page_delivery'))
WHERE name = 'page_delivery' AND EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'old_page_delivery');
DROP TABLE old_page_delivery;
CREATE INDEX page_delivery_due ON page_delivery(org_id, request IS NULL, next_attempt_at);
CREATE INDEX page_delivery_by_subscriber ON page_delivery(org_id, page_id, subscriber_id, incident_id);
CREATE INDEX page_delivery_by_update ON page_delivery(update_id);
CREATE UNIQUE INDEX page_delivery_maintenance ON page_delivery(announcement_id, maintenance_message, subscriber_id)
WHERE announcement_id IS NOT NULL;

CREATE TRIGGER incident_report_withdraw AFTER UPDATE OF published_at ON incident_report
WHEN NEW.published_at IS NULL BEGIN
    DELETE FROM page_delivery WHERE org_id = NEW.org_id AND incident_id = NEW.incident_id AND report = 1;
END;
