-- A set anyone may watch (docs/profiles.md, "Viewable sets"): its challenger
-- asked for it and everybody who answered agreed. While it is `challenged`
-- nobody has said no so far; its games count as public only once they are
-- played. They are listed with the live games (docs/reports.md, "Live
-- games") and their replays are public (docs/public-api.md); any other
-- friends' match stays private.
ALTER TABLE matches
    ADD COLUMN viewable BOOLEAN NOT NULL DEFAULT false;
CREATE INDEX matches_viewable ON matches (playing_at) WHERE viewable;

-- Whether the online match `online_match` (docs/reports.md) is a game of a
-- viewable set: its two players had met for that set before the match
-- started, the set went on after it started, and no other set of theirs had
-- begun by then.
CREATE FUNCTION viewable_online_match(online_match BIGINT) RETURNS BOOLEAN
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
          AND s.viewable
          AND s.playing_at <= m.started_at
          AND (s.state = 'accepted' OR s.updated_at >= m.started_at)
          AND NOT EXISTS (
              SELECT 1 FROM matches later
              WHERE home.player_id IN (later.home, later.away, later.home_partner, later.away_partner)
                AND away.player_id IN (later.home, later.away, later.home_partner, later.away_partner)
                AND later.playing_at > s.playing_at AND later.playing_at <= m.started_at))
$$;
