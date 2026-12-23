ALTER TABLE status_page ADD COLUMN bar_style TEXT NOT NULL DEFAULT 'solid'
    CHECK (bar_style IN ('solid', 'rounded', 'markers'));
ALTER TABLE status_page ADD COLUMN layout TEXT NOT NULL DEFAULT 'legend'
    CHECK (layout IN ('legend', 'list', 'cards'));
ALTER TABLE status_page ADD COLUMN theme TEXT NOT NULL DEFAULT 'auto'
    CHECK (theme IN ('auto', 'light', 'dark'));
ALTER TABLE status_page ADD COLUMN powered_by INTEGER NOT NULL DEFAULT 1
    CHECK (powered_by IN (0, 1));

-- Appearance is part of the public JSON, so it must also advance the revision.
DROP TRIGGER status_page_revise;
CREATE TRIGGER status_page_revise AFTER UPDATE OF
    slug, lifecycle, visibility, title, description, locale, logo_url, favicon_url, accent_color, footer_links,
    bar_style, layout, theme, powered_by
ON status_page BEGIN
    UPDATE status_page SET revision = revision + 1, updated_at = unixepoch()
    WHERE org_id = NEW.org_id AND id = NEW.id;
END;
