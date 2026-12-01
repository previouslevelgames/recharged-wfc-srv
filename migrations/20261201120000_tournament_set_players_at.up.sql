-- When a set got the two players it has now: the online matches they play
-- each other from then on are its games, which a spectator of the set
-- watches one after the other (docs/tournaments.md, "Watching a set"). NULL
-- while a place is empty. A set that has its players already counts from its
-- first match, else from its last change.
ALTER TABLE tournament_sets ADD COLUMN players_at TIMESTAMPTZ;
UPDATE tournament_sets s
SET players_at = coalesce(
        (SELECT min(m.created_at) FROM matches m WHERE m.tournament_set_id = s.tournament_set_id),
        s.updated_at)
WHERE s.home IS NOT NULL AND s.away IS NOT NULL;
