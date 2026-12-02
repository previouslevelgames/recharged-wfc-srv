-- Dossiers with their losses may not fit the old bound.
DELETE FROM desync_dossiers WHERE octet_length(body) > 258104;
ALTER TABLE desync_dossiers
    DROP CONSTRAINT desync_dossiers_body_check,
    ADD CONSTRAINT desync_dossiers_body_check CHECK (octet_length(body) <= 258104);
