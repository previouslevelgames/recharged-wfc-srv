-- The address a dossier came from, for its address's daily share; and the
-- last day's dossiers found by when they came, for the server's
-- (docs/reports.md, "Desync dossiers"). Dossiers from before have none.
ALTER TABLE desync_dossiers ADD COLUMN address TEXT;
CREATE INDEX desync_dossiers_received_at ON desync_dossiers (received_at);
