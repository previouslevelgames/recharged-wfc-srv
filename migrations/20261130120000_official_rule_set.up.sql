-- The official rule set (docs/profiles.md, "Rules"): RANKED outside a set
-- plays by it, in every Recharged game that knows it. At most one; none
-- until an admin picks it, and RANKED stays the game's own.
ALTER TABLE rule_sets ADD COLUMN official BOOLEAN NOT NULL DEFAULT false;
CREATE UNIQUE INDEX rule_sets_one_official ON rule_sets (official) WHERE official;
