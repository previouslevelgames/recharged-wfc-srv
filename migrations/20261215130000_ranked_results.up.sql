-- The RANKED results that count (docs/reports.md, "mariostrikers.gg"): the
-- ones mariostrikers.gg rates, and Ranked Rushes count too. A RANKED match
-- finished with a winner who won more games, both its sides reported by
-- games of two different Discord players that said the same rules, no set
-- of those two playing then (as leaders or partners) and no game of a co-op
-- set. `both_ended`: both games sent their end, so nothing more changes it.
CREATE VIEW ranked_results AS
SELECT m.match_id, m.started_at, m.ended_at, m.winner, m.home_wins, m.away_wins,
       home.player_id AS home_player, away.player_id AS away_player,
       home_account.external_id AS home_discord, away_account.external_id AS away_discord,
       home_side.elo AS home_elo, away_side.elo AS away_elo,
       (home_side.reason IS NOT NULL AND away_side.reason IS NOT NULL) AS both_ended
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
  AND NOT EXISTS (
      SELECT 1 FROM matches s
      WHERE s.playing_at IS NOT NULL
        AND home.player_id IN (s.home, s.away, s.home_partner, s.away_partner)
        AND away.player_id IN (s.home, s.away, s.home_partner, s.away_partner)
        AND s.playing_at <= m.ended_at
        AND (s.state = 'accepted' OR s.updated_at >= m.started_at));
