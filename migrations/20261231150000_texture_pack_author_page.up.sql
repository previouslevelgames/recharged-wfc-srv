-- The author's own page (a YouTube channel, a website), which the launcher
-- opens from the author's name (docs/profiles.md, "Texture pack"). None when
-- the owner gave none.
ALTER TABLE texture_packs ADD COLUMN author_page TEXT;
