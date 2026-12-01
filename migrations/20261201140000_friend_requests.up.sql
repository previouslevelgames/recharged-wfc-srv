-- Friend requests (docs/profiles.md, "Friends"): a friend kept one way is a
-- request now, waiting for the other's answer, and ends after 30 days without
-- one. Those kept one way so far wait their 30 days from now.
UPDATE friends request SET added_at = now()
WHERE NOT EXISTS (SELECT 1 FROM friends back
                  WHERE back.player_id = request.friend_id AND back.friend_id = request.player_id);

-- The requests a player received.
CREATE INDEX friends_friend_id ON friends (friend_id);
