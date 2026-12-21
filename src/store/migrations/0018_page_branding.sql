CREATE TABLE page_branding (
    org_id       INTEGER NOT NULL,
    page_id      INTEGER NOT NULL,
    kind         TEXT NOT NULL CHECK (kind IN ('logo', 'favicon')),
    hash         TEXT NOT NULL CHECK (length(hash) = 64),
    content_type TEXT NOT NULL CHECK (content_type IN ('image/png', 'image/jpeg', 'image/webp')),
    image        BLOB NOT NULL CHECK (length(image) BETWEEN 1 AND
                    CASE kind WHEN 'logo' THEN 524288 ELSE 131072 END),
    PRIMARY KEY (org_id, page_id, kind),
    FOREIGN KEY (org_id, page_id) REFERENCES status_page(org_id, id) ON DELETE CASCADE
);
