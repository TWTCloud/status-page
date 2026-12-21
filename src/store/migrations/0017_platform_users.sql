ALTER TABLE account ADD COLUMN can_create_organisations
    INTEGER NOT NULL DEFAULT 0 CHECK (can_create_organisations IN (0, 1));

CREATE TABLE platform_invitation (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    email       TEXT NOT NULL COLLATE NOCASE,
    code_hash   BLOB NOT NULL UNIQUE CHECK (length(code_hash) = 32),
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL CHECK (expires_at > created_at),
    accepted_at INTEGER
);
CREATE INDEX platform_invitation_by_email ON platform_invitation(email) WHERE accepted_at IS NULL;

-- Platform events have no organisation and survive the deletion of any organisation.
CREATE TABLE platform_audit_event (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    actor_id    INTEGER NOT NULL,
    resource    TEXT NOT NULL,
    resource_id INTEGER NOT NULL,
    action      TEXT NOT NULL,
    occurred_at INTEGER NOT NULL
);
