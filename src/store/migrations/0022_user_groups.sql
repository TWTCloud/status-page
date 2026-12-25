-- Instance-wide groups of accounts, each holding at most one role per organisation.
CREATE TABLE user_group (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 64),
    name_key   TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL
);

CREATE TABLE user_group_member (
    group_id   INTEGER NOT NULL REFERENCES user_group(id) ON DELETE CASCADE,
    account_id INTEGER NOT NULL REFERENCES account(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (group_id, account_id)
);
CREATE INDEX user_group_member_by_account ON user_group_member(account_id, group_id);

-- Ownership stays nominative: an organisation's owners are always direct members.
CREATE TABLE user_group_role (
    group_id       INTEGER NOT NULL REFERENCES user_group(id) ON DELETE CASCADE,
    org_id         INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    role           TEXT NOT NULL CHECK (role <> 'owner'),
    created_at     INTEGER NOT NULL,
    custom_role_id INTEGER GENERATED ALWAYS AS (
        CASE WHEN role NOT IN ('owner', 'admin', 'editor', 'viewer') THEN CAST(substr(role, 6) AS INTEGER) END
    ) VIRTUAL,
    CHECK (custom_role_id IS NULL OR (custom_role_id > 0 AND role = 'role-' || custom_role_id)),
    PRIMARY KEY (group_id, org_id),
    FOREIGN KEY (org_id, custom_role_id) REFERENCES organization_role(org_id, id)
);
CREATE INDEX user_group_role_by_org ON user_group_role(org_id, group_id);
CREATE INDEX user_group_role_by_custom_role ON user_group_role(org_id, custom_role_id);

-- Every role an account holds, directly (group_id is NULL) or through a group.
CREATE VIEW account_access (org_id, account_id, role, custom_role_id, group_id) AS
    SELECT org_id, account_id, role, custom_role_id, NULL FROM membership
    UNION ALL
    SELECT r.org_id, m.account_id, r.role, r.custom_role_id, r.group_id
    FROM user_group_member m JOIN user_group_role r ON r.group_id = m.group_id;
