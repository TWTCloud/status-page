CREATE TABLE page_component_override_reason (
    org_id       INTEGER NOT NULL,
    page_id      INTEGER NOT NULL,
    component_id INTEGER NOT NULL,
    reason       TEXT NOT NULL CHECK (length(reason) BETWEEN 1 AND 240),
    PRIMARY KEY (org_id, page_id, component_id),
    FOREIGN KEY (org_id, page_id, component_id)
        REFERENCES page_component(org_id, page_id, id) ON DELETE CASCADE
) WITHOUT ROWID;
