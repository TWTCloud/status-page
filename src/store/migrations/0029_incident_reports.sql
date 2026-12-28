CREATE TABLE incident_report (
    org_id        INTEGER NOT NULL,
    incident_id   INTEGER NOT NULL,
    what_happened TEXT NOT NULL,
    impact        TEXT NOT NULL,
    cause         TEXT NOT NULL,
    follow_up     TEXT NOT NULL,
    published_at  INTEGER,
    updated_at    INTEGER NOT NULL,
    -- Its publisher wants the subscribers to receive it, and it is not queued for them yet.
    to_announce   INTEGER NOT NULL DEFAULT 0 CHECK (to_announce IN (0, 1)),
    CHECK (published_at IS NULL OR updated_at >= published_at),
    PRIMARY KEY (org_id, incident_id),
    FOREIGN KEY (org_id, incident_id) REFERENCES incident(org_id, id) ON DELETE CASCADE
);

CREATE INDEX incident_report_to_announce ON incident_report(org_id) WHERE to_announce = 1;

-- A message to a subscriber carries the report of the incident instead of its latest update.
ALTER TABLE page_delivery ADD COLUMN report INTEGER NOT NULL DEFAULT 0 CHECK (report IN (0, 1));

-- What waits to be sent leaves with the report: it may be published again without its messages.
CREATE TRIGGER incident_report_withdraw AFTER UPDATE OF published_at ON incident_report
WHEN NEW.published_at IS NULL BEGIN
    DELETE FROM page_delivery WHERE org_id = NEW.org_id AND incident_id = NEW.incident_id AND report = 1;
END;

-- Reopening invalidates the report and any frozen copy of its publication.
CREATE TRIGGER incident_report_reopen AFTER UPDATE OF resolved_at ON incident
WHEN OLD.resolved_at IS NOT NULL AND NEW.resolved_at IS NULL AND EXISTS (
    SELECT 1 FROM incident_report
    WHERE org_id = NEW.org_id AND incident_id = NEW.id AND published_at IS NOT NULL
) BEGIN
    UPDATE incident_report SET published_at = NULL, to_announce = 0, updated_at = max(updated_at, NEW.updated_at)
    WHERE org_id = NEW.org_id AND incident_id = NEW.id;
    UPDATE status_page SET revision = revision + 1, updated_at = unixepoch()
    WHERE org_id = NEW.org_id AND id = NEW.page_id;
END;
