ALTER TABLE status_page ADD COLUMN github_link INTEGER NOT NULL DEFAULT 1
    CHECK (github_link IN (0, 1));

-- The button is part of the public JSON, so it must also advance the revision.
DROP TRIGGER status_page_revise;
CREATE TRIGGER status_page_revise AFTER UPDATE OF
    slug, lifecycle, visibility, title, description, locale, logo_url, favicon_url, accent_color, footer_links,
    bar_style, layout, theme, powered_by, github_link
ON status_page BEGIN
    UPDATE status_page SET revision = revision + 1, updated_at = unixepoch()
    WHERE org_id = NEW.org_id AND id = NEW.id;
END;
