-- The RANKED matches between two Discord players that ended with a winner,
-- every forfeit too: a player who forfeits loses the match whatever the
-- score, also when they were level or ahead (docs/reports.md, "Forfeit").
-- `by_games` is false for those: only the forfeit made the winner.
-- `forfeited_by` is the side whose forfeit decided the match.
CREATE VIEW ranked_decided AS
SELECT m.match_id, m.best_of, m.started_at, m.ended_at, m.winner, m.home_wins, m.away_wins,
       ((m.winner = 'home' AND m.home_wins > m.away_wins)
        OR (m.winner = 'away' AND m.away_wins > m.home_wins)) AS by_games,
       CASE m.forfeited_by WHEN home_side.profile_id THEN 'home'
                           WHEN away_side.profile_id THEN 'away' END AS forfeited_by,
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
  AND m.winner IS NOT NULL
  AND home_side.rules = away_side.rules
  AND home.player_id <> away.player_id
  AND NOT coop_online_match(m.match_id)
  AND NOT set_online_match(m.match_id);

-- The view by it, with the same rows as before: a Ranked Rush counts the
-- matches whose winner won more games.
CREATE OR REPLACE VIEW ranked_results AS
SELECT match_id, started_at, ended_at, winner, home_wins, away_wins,
       home_player, away_player, home_discord, away_discord, home_elo, away_elo,
       both_ended, rules
FROM ranked_decided
WHERE by_games;

-- The forfeits only the forfeit decided go to mariostrikers.gg from now on:
-- none of those that ended before this update.
INSERT INTO switches (name, enabled, changed_by)
VALUES ('mariostrikers_forfeits', true, 'version 1.3.50');
