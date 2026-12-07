-- The friends' games are read again from their kept replays, in the
-- background: their game_stats rows stay as they are, their moments come back.
UPDATE replays r SET stats_read_at = NULL
FROM online_matches m
WHERE m.match_id = r.match_id AND m.mode = 'friends' AND r.file IS NOT NULL;
