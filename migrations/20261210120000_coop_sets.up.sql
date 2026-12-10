-- Co-op sets (docs/profiles.md, "Co-op against the CPU"): a party of two
-- plays a set together, on one side, against the game's CPU. home is the
-- party's leader, away its partner; such a set has no partners, turn,
-- search or tournament, and goes at once. winner stays NULL, so nothing
-- that counts the players' sets counts it: coop_result is the result of a
-- finished one, `players` (the two won more of the games that count),
-- `cpu` (the CPU did) or `draw`.
ALTER TABLE matches
    ADD COLUMN coop BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN coop_result TEXT CHECK (coop_result IN ('players', 'cpu', 'draw')),
    ADD CONSTRAINT matches_coop_set_check CHECK (
        NOT coop
        OR home_partner IS NULL AND away_partner IS NULL AND tournament_set_id IS NULL
           AND first_pick IS NULL AND NOT random AND winner IS NULL
           AND forfeited_by IS NULL),
    ADD CONSTRAINT matches_coop_settled_check CHECK (
        coop_result IS NULL OR coop AND state = 'finished');

-- Whether the online match `online_match` (docs/reports.md) is a game of a
-- co-op set: a player of the set plays on one of its sides, the set's games
-- had met before it ended, and the set went on after it started. Such games
-- count nowhere: not in stats, Live or the public API.
CREATE FUNCTION coop_online_match(online_match BIGINT) RETURNS BOOLEAN
LANGUAGE sql STABLE AS $$
    SELECT EXISTS (
        SELECT 1 FROM online_matches m
        JOIN online_match_sides side ON side.match_id = m.match_id
        JOIN player_wfc_profiles bound ON bound.profile_id = side.profile_id
        JOIN matches s ON s.coop AND bound.player_id IN (s.home, s.away)
        WHERE m.match_id = online_match
          AND s.playing_at IS NOT NULL
          AND s.playing_at <= coalesce(m.ended_at, now())
          AND (s.state = 'accepted' OR s.updated_at >= m.started_at))
$$;
