-- Keep references from incidents, maintenance and triggers pointing at page_component.
PRAGMA legacy_alter_table = ON;

CREATE TABLE page_component_with_supplier (
    id                    INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id                INTEGER NOT NULL,
    page_id               INTEGER NOT NULL,
    public_id             TEXT NOT NULL DEFAULT ('c-' || lower(hex(randomblob(16)))),
    group_id              INTEGER,
    monitor_id            INTEGER,
    name                  TEXT NOT NULL DEFAULT '',
    description           TEXT NOT NULL DEFAULT '',
    position              INTEGER NOT NULL DEFAULT 0 CHECK (position BETWEEN 0 AND 4294967295),
    published             INTEGER NOT NULL DEFAULT 0 CHECK (published IN (0, 1)),
    latency_threshold_ms  INTEGER CHECK (latency_threshold_ms BETWEEN 1 AND 4294967295),
    operator_override     TEXT CHECK (operator_override IN
        ('operational', 'degraded_performance', 'partial_outage', 'major_outage', 'under_maintenance', 'unknown')),
    updated_at            INTEGER NOT NULL DEFAULT (unixepoch()),
    public_response_times INTEGER NOT NULL DEFAULT 0 CHECK (public_response_times IN (0, 1)),
    supplier_url          TEXT,
    supplier_component_id TEXT,
    CHECK (
        (monitor_id IS NOT NULL AND supplier_url IS NULL AND supplier_component_id IS NULL)
        OR
        (monitor_id IS NULL AND supplier_url IS NOT NULL AND supplier_component_id IS NOT NULL
            AND latency_threshold_ms IS NULL AND public_response_times = 0)
    ),
    UNIQUE (org_id, page_id, id),
    UNIQUE (org_id, page_id, public_id),
    FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, page_id, group_id) REFERENCES page_group(org_id, page_id, id),
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);

INSERT INTO page_component_with_supplier (
    id, org_id, page_id, public_id, group_id, monitor_id, name, description, position,
    published, latency_threshold_ms, operator_override, updated_at, public_response_times
)
SELECT id, org_id, page_id, public_id, group_id, monitor_id, name, description, position,
       published, latency_threshold_ms, operator_override, updated_at, public_response_times
FROM page_component;

-- Preserve the high-water mark even if the last assigned component was deleted.
INSERT INTO sqlite_sequence (name, seq)
SELECT 'page_component_with_supplier', seq FROM sqlite_sequence WHERE name = 'page_component'
AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'page_component_with_supplier');
UPDATE sqlite_sequence SET seq = max(seq, coalesce(
    (SELECT seq FROM sqlite_sequence WHERE name = 'page_component'), 0
))
WHERE name = 'page_component_with_supplier';

DROP TABLE page_component;
ALTER TABLE page_component_with_supplier RENAME TO page_component;
PRAGMA legacy_alter_table = OFF;

CREATE INDEX page_component_order ON page_component(org_id, page_id, position, id);
CREATE INDEX page_component_by_group ON page_component(org_id, page_id, group_id, published);
CREATE INDEX page_component_by_monitor ON page_component(org_id, monitor_id);

CREATE TRIGGER page_component_insert_revise AFTER INSERT ON page_component BEGIN
    UPDATE status_page SET revision = revision + 1, updated_at = unixepoch()
    WHERE org_id = NEW.org_id AND id = NEW.page_id;
END;
CREATE TRIGGER page_component_update_revise AFTER UPDATE ON page_component BEGIN
    UPDATE status_page SET revision = revision + 1, updated_at = unixepoch()
    WHERE org_id = NEW.org_id AND id = NEW.page_id;
END;
CREATE TRIGGER page_component_delete_revise AFTER DELETE ON page_component BEGIN
    UPDATE status_page SET revision = revision + 1, updated_at = unixepoch()
    WHERE org_id = OLD.org_id AND id = OLD.page_id;
END;
