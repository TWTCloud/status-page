CREATE TABLE organization_role (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id      INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    name        TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 64),
    name_key    TEXT NOT NULL,
    description TEXT CHECK (description IS NULL OR length(description) BETWEEN 1 AND 240),
    permissions INTEGER NOT NULL CHECK (permissions >= 0),
    UNIQUE (org_id, id),
    UNIQUE (org_id, name_key)
);

ALTER TABLE membership RENAME TO membership_fixed_roles;
CREATE TABLE membership (
    org_id         INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    account_id     INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    role           TEXT NOT NULL,
    created_at     INTEGER NOT NULL,
    custom_role_id INTEGER GENERATED ALWAYS AS (
        CASE WHEN role NOT IN ('owner', 'admin', 'editor', 'viewer') THEN CAST(substr(role, 6) AS INTEGER) END
    ) VIRTUAL,
    CHECK (custom_role_id IS NULL OR (custom_role_id > 0 AND role = 'role-' || custom_role_id)),
    PRIMARY KEY (org_id, account_id),
    FOREIGN KEY (org_id, custom_role_id) REFERENCES organization_role(org_id, id)
);
INSERT INTO membership (org_id, account_id, role, created_at)
SELECT org_id, account_id, role, created_at FROM membership_fixed_roles;
DROP TABLE membership_fixed_roles;
CREATE INDEX membership_by_account ON membership(account_id, org_id);
CREATE INDEX membership_by_role ON membership(org_id, role);
CREATE INDEX membership_by_custom_role ON membership(org_id, custom_role_id);

ALTER TABLE invitation RENAME TO invitation_fixed_roles;
CREATE TABLE invitation (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id         INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    email          TEXT NOT NULL COLLATE NOCASE,
    role           TEXT NOT NULL,
    code_hash      BLOB NOT NULL UNIQUE CHECK (length(code_hash) = 32),
    created_at     INTEGER NOT NULL,
    expires_at     INTEGER NOT NULL CHECK (expires_at > created_at),
    accepted_at    INTEGER,
    revoked_at     INTEGER,
    role_name      TEXT,
    custom_role_id INTEGER GENERATED ALWAYS AS (
        CASE WHEN role NOT IN ('owner', 'admin', 'editor', 'viewer') THEN CAST(substr(role, 6) AS INTEGER) END
    ) VIRTUAL,
    CHECK (custom_role_id IS NULL OR (custom_role_id > 0 AND role = 'role-' || custom_role_id))
);
INSERT INTO invitation (id, org_id, email, role, code_hash, created_at, expires_at, accepted_at, revoked_at)
SELECT id, org_id, email, role, code_hash, created_at, expires_at, accepted_at, revoked_at
FROM invitation_fixed_roles;
-- Keep the high-water mark even if the latest invitations were deleted.
UPDATE sqlite_sequence SET seq = max(seq, coalesce(
    (SELECT seq FROM sqlite_sequence WHERE name = 'invitation_fixed_roles'), 0
)) WHERE name = 'invitation';
DROP TABLE invitation_fixed_roles;
CREATE INDEX invitation_by_org_email ON invitation(org_id, email);
CREATE INDEX invitation_by_pending_role ON invitation(org_id, role, expires_at)
WHERE accepted_at IS NULL AND revoked_at IS NULL;

-- A closed invitation keeps a reference to its historical role after deletion.
CREATE TRIGGER invitation_custom_role_insert BEFORE INSERT ON invitation
WHEN NEW.custom_role_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM organization_role WHERE org_id = NEW.org_id AND id = NEW.custom_role_id
) BEGIN
    SELECT RAISE(ABORT, 'invitation role must belong to its organization');
END;

CREATE TRIGGER invitation_custom_role_update BEFORE UPDATE OF org_id, role ON invitation
WHEN NEW.custom_role_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM organization_role WHERE org_id = NEW.org_id AND id = NEW.custom_role_id
) BEGIN
    SELECT RAISE(ABORT, 'invitation role must belong to its organization');
END;

ALTER TABLE audit_event ADD COLUMN detail TEXT CHECK (detail IS NULL OR json_valid(detail));
