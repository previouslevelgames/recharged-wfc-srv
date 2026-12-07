-- Who started a maintenance run: none for the daily one, an owner's email
-- for one started from the Database page. Only daily runs stop the next
-- day's (src/maintenance.rs).
ALTER TABLE maintenance_runs ADD COLUMN started_by TEXT;
