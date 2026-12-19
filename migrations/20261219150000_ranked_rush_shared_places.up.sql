-- Players level on wins and losses share their place in a Ranked Rush until a
-- tiebreaker decides it (docs/events.md, "Tiebreakers"): rows may have the
-- same `place`, and `position` is a row's own, in the order they were made
-- final. Those final before this share their places too.
ALTER TABLE ranked_rush_places DROP CONSTRAINT ranked_rush_places_pkey;
ALTER TABLE ranked_rush_places ADD COLUMN position INTEGER CHECK (position >= 1);
UPDATE ranked_rush_places SET position = place;
UPDATE ranked_rush_places p SET place = shared.place
FROM (SELECT rush_id, position,
             rank() OVER (PARTITION BY rush_id ORDER BY wins DESC, losses)::int AS place
      FROM ranked_rush_places) shared
WHERE p.rush_id = shared.rush_id AND p.position = shared.position;
ALTER TABLE ranked_rush_places
    ALTER COLUMN position SET NOT NULL,
    ADD PRIMARY KEY (rush_id, position);
