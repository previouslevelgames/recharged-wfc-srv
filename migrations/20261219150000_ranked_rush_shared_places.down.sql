UPDATE ranked_rush_places p SET place = own.place
FROM (SELECT rush_id, position,
             row_number() OVER (PARTITION BY rush_id ORDER BY place, position)::int AS place
      FROM ranked_rush_places) own
WHERE p.rush_id = own.rush_id AND p.position = own.position;
ALTER TABLE ranked_rush_places DROP CONSTRAINT ranked_rush_places_pkey;
ALTER TABLE ranked_rush_places DROP COLUMN position;
ALTER TABLE ranked_rush_places ADD PRIMARY KEY (rush_id, place);
