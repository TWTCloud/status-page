CREATE TABLE incident_report (
    org_id        INTEGER NOT NULL,
    incident_id   INTEGER NOT NULL,
    what_happened TEXT NOT NULL,
    impact        TEXT NOT NULL,
    cause         TEXT NOT NULL,
    follow_up     TEXT NOT NULL,
    published_at  INTEGER,
    updated_at    INTEGER NOT NULL,
    CHECK (published_at IS NULL OR updated_at >= published_at),
    PRIMARY KEY (org_id, incident_id),
    FOREIGN KEY (org_id, incident_id) REFERENCES incident(org_id, id) ON DELETE CASCADE
);

-- Reopening invalidates the report and any frozen copy of its publication.
CREATE TRIGGER incident_report_reopen AFTER UPDATE OF resolved_at ON incident
WHEN OLD.resolved_at IS NOT NULL AND NEW.resolved_at IS NULL AND EXISTS (
    SELECT 1 FROM incident_report
    WHERE org_id = NEW.org_id AND incident_id = NEW.id AND published_at IS NOT NULL
) BEGIN
    UPDATE incident_report SET published_at = NULL, updated_at = max(updated_at, NEW.updated_at)
    WHERE org_id = NEW.org_id AND incident_id = NEW.id;
    UPDATE status_page SET revision = revision + 1, updated_at = unixepoch()
    WHERE org_id = NEW.org_id AND id = NEW.page_id;
END;
