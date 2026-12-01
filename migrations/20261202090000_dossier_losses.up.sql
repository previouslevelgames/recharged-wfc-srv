-- Version 3's dossiers add what the side's rollback could no longer correct
-- (docs/reports.md, "Desync dossiers"): 258 240 bytes at most.
ALTER TABLE desync_dossiers
    DROP CONSTRAINT desync_dossiers_body_check,
    ADD CONSTRAINT desync_dossiers_body_check CHECK (octet_length(body) <= 258240);
