CREATE TABLE status_page (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id        INTEGER NOT NULL REFERENCES organization(id) ON DELETE CASCADE,
    public_id     TEXT NOT NULL UNIQUE DEFAULT ('p-' || lower(hex(randomblob(16)))),
    slug          TEXT NOT NULL,
    lifecycle     TEXT NOT NULL DEFAULT 'draft' CHECK (lifecycle IN ('draft', 'published')),
    visibility    TEXT NOT NULL CHECK (visibility IN ('public', 'unlisted')),
    title         TEXT NOT NULL,
    description   TEXT NOT NULL,
    locale        TEXT NOT NULL CHECK (locale IN ('en', 'fr')),
    logo_url      TEXT,
    favicon_url   TEXT,
    accent_color  TEXT,
    footer_links  TEXT NOT NULL CHECK (json_valid(footer_links) AND json_type(footer_links) = 'array'),
    revision      INTEGER NOT NULL DEFAULT 1,
    updated_at    INTEGER NOT NULL DEFAULT (unixepoch()),
    UNIQUE (org_id, id)
);

-- The instance path origin has one published owner per slug, including unlisted pages.
CREATE UNIQUE INDEX status_page_published_slug ON status_page(slug) WHERE lifecycle = 'published';

CREATE TABLE page_group (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id      INTEGER NOT NULL,
    page_id     INTEGER NOT NULL,
    public_id   TEXT NOT NULL DEFAULT ('g-' || lower(hex(randomblob(16)))),
    name        TEXT NOT NULL,
    description TEXT NOT NULL,
    position    INTEGER NOT NULL CHECK (position BETWEEN 0 AND 4294967295),
    updated_at  INTEGER NOT NULL DEFAULT (unixepoch()),
    UNIQUE (org_id, page_id, id),
    UNIQUE (org_id, page_id, public_id),
    FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id) ON DELETE CASCADE
);
CREATE INDEX page_group_order ON page_group(org_id, page_id, position, id);

CREATE TABLE page_component (
    id                   INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id               INTEGER NOT NULL,
    page_id              INTEGER NOT NULL,
    public_id            TEXT NOT NULL DEFAULT ('c-' || lower(hex(randomblob(16)))),
    group_id             INTEGER,
    monitor_id           INTEGER NOT NULL,
    name                 TEXT NOT NULL DEFAULT '',
    description          TEXT NOT NULL DEFAULT '',
    position             INTEGER NOT NULL DEFAULT 0 CHECK (position BETWEEN 0 AND 4294967295),
    published            INTEGER NOT NULL DEFAULT 0 CHECK (published IN (0, 1)),
    latency_threshold_ms INTEGER CHECK (latency_threshold_ms BETWEEN 1 AND 4294967295),
    operator_override    TEXT CHECK (operator_override IN
        ('operational', 'degraded_performance', 'partial_outage', 'major_outage', 'under_maintenance', 'unknown')),
    updated_at           INTEGER NOT NULL DEFAULT (unixepoch()),
    UNIQUE (org_id, page_id, id),
    UNIQUE (org_id, page_id, public_id),
    FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, page_id, group_id) REFERENCES page_group(org_id, page_id, id),
    FOREIGN KEY (org_id, monitor_id) REFERENCES monitor(org_id, id) ON DELETE CASCADE
);
CREATE INDEX page_component_order ON page_component(org_id, page_id, position, id);
CREATE INDEX page_component_by_group ON page_component(org_id, page_id, group_id, published);
CREATE INDEX page_component_by_monitor ON page_component(org_id, monitor_id);

-- A display group can be removed without deleting its members. Only the nullable
-- part of the composite reference is cleared.
CREATE TRIGGER page_group_detach_members BEFORE DELETE ON page_group BEGIN
    UPDATE page_component SET group_id = NULL, updated_at = unixepoch()
    WHERE org_id = OLD.org_id AND page_id = OLD.page_id AND group_id = OLD.id;
END;

-- The public page ID and revision together fence older projections. Advance the
-- revision in the same transaction, including cascades from Phase 1 monitor deletion.
CREATE TRIGGER status_page_revise AFTER UPDATE OF
    slug, lifecycle, visibility, title, description, locale, logo_url, favicon_url, accent_color, footer_links
ON status_page BEGIN
    UPDATE status_page SET revision = revision + 1, updated_at = unixepoch()
    WHERE org_id = NEW.org_id AND id = NEW.id;
END;

CREATE TRIGGER page_group_insert_revise AFTER INSERT ON page_group BEGIN
    UPDATE status_page SET revision = revision + 1, updated_at = unixepoch()
    WHERE org_id = NEW.org_id AND id = NEW.page_id;
END;
CREATE TRIGGER page_group_update_revise AFTER UPDATE ON page_group BEGIN
    UPDATE status_page SET revision = revision + 1, updated_at = unixepoch()
    WHERE org_id = NEW.org_id AND id = NEW.page_id;
END;
CREATE TRIGGER page_group_delete_revise AFTER DELETE ON page_group BEGIN
    UPDATE status_page SET revision = revision + 1, updated_at = unixepoch()
    WHERE org_id = OLD.org_id AND id = OLD.page_id;
END;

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

-- Both suspension and reactivation invalidate a previous frozen generation.
CREATE TRIGGER status_page_revise_organization AFTER UPDATE OF suspended_at ON organization
WHEN NEW.suspended_at IS NOT OLD.suspended_at BEGIN
    UPDATE status_page SET revision = revision + 1 WHERE org_id = NEW.id;
END;
