-- Whether a RANKED match is a set's game (docs/profiles.md, "Sets"): a set
-- of its two players (as leaders or partners) was playing then, so it went
-- on after the match started and had met before it ended. Such a match
-- counts nowhere RANKED's own results do: the view `ranked_results`, a Ranked
-- Rush, the RANKED suspects.
CREATE FUNCTION set_online_match(online_match BIGINT) RETURNS BOOLEAN
LANGUAGE sql STABLE AS $$
    SELECT EXISTS (
        SELECT 1 FROM online_matches m
        JOIN online_match_sides home_side ON home_side.match_id = m.match_id AND home_side.side = 'home'
        JOIN online_match_sides away_side ON away_side.match_id = m.match_id AND away_side.side = 'away'
        JOIN player_wfc_profiles home ON home.profile_id = home_side.profile_id
        JOIN player_wfc_profiles away ON away.profile_id = away_side.profile_id
        JOIN matches s ON home.player_id IN (s.home, s.away, s.home_partner, s.away_partner)
                      AND away.player_id IN (s.home, s.away, s.home_partner, s.away_partner)
        WHERE m.match_id = online_match
          AND s.playing_at IS NOT NULL
          AND s.playing_at <= coalesce(m.ended_at, now())
          AND (s.state = 'accepted' OR s.updated_at >= m.started_at))
$$;

-- The view by it, naming `rules` too: the rules both sides said.
CREATE OR REPLACE VIEW ranked_results AS
SELECT m.match_id, m.started_at, m.ended_at, m.winner, m.home_wins, m.away_wins,
       home.player_id AS home_player, away.player_id AS away_player,
       home_account.external_id AS home_discord, away_account.external_id AS away_discord,
       home_side.elo AS home_elo, away_side.elo AS away_elo,
       (home_side.reason IS NOT NULL AND away_side.reason IS NOT NULL) AS both_ended,
       home_side.rules
FROM online_matches m
JOIN online_match_sides home_side ON home_side.match_id = m.match_id AND home_side.side = 'home'
JOIN online_match_sides away_side ON away_side.match_id = m.match_id AND away_side.side = 'away'
JOIN player_wfc_profiles home ON home.profile_id = home_side.profile_id
JOIN player_wfc_profiles away ON away.profile_id = away_side.profile_id
JOIN player_identities home_account
  ON home_account.player_id = home.player_id AND home_account.provider = 'discord'
JOIN player_identities away_account
  ON away_account.player_id = away.player_id AND away_account.provider = 'discord'
WHERE m.mode = 'ranked' AND m.state = 'finished' AND m.ended_at IS NOT NULL
  AND home_side.rules = away_side.rules
  AND ((m.winner = 'home' AND m.home_wins > m.away_wins)
       OR (m.winner = 'away' AND m.away_wins > m.home_wins))
  AND home.player_id <> away.player_id
  AND NOT coop_online_match(m.match_id)
  AND NOT set_online_match(m.match_id);
