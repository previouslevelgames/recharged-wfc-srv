-- A Ranked Rush may play RANKED by a rule set of its own (docs/events.md,
-- "Rules"): while it runs, the games get it as the official one, and only
-- the matches played by it count. None: the official rules, as always. An
-- admin can't delete it while the Rush is still to be settled.
ALTER TABLE ranked_rushes
    ADD COLUMN rule_set_id BIGINT REFERENCES rule_sets ON DELETE SET NULL;
