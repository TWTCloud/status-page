-- Foreign keys are disabled on the migration connection before the transaction.
-- Legacy rename leaves references from other tables pointing at notification.
PRAGMA legacy_alter_table = ON;

-- The server's channel list is the authority on kinds: a new provider no longer rebuilds this table.
CREATE TABLE notification_any_kind (
    id                    INTEGER PRIMARY KEY,
    org_id                INTEGER NOT NULL REFERENCES organization(id),
    name                  TEXT NOT NULL,
    kind                  TEXT NOT NULL,
    config                BLOB NOT NULL,
    is_default            INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
    enabled               INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    last_delivery_at      INTEGER,
    last_delivery_outcome TEXT,
    UNIQUE (org_id, id),
    UNIQUE (org_id, name)
);

INSERT INTO notification_any_kind (
    id, org_id, name, kind, config, is_default, enabled, last_delivery_at, last_delivery_outcome
)
SELECT id, org_id, name, kind, config, is_default, enabled, last_delivery_at, last_delivery_outcome
FROM notification;
DROP TABLE notification;
ALTER TABLE notification_any_kind RENAME TO notification;
PRAGMA legacy_alter_table = OFF;
