-- game_moments keeps the moments of ranked games only (docs/stats.md): a
-- friends' game keeps them in its replay file. Its game_stats rows stay.
DELETE FROM game_moments WHERE mode <> 'ranked';
