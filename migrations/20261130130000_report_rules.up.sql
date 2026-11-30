-- The rules a RANKED series' search said in matchmaking (`RR`, 0 the game's
-- own), as the side's game reported them; NULL when it said none (games
-- before Recharged 1.2's official rules). Only matches whose two sides said
-- the same go to mariostrikers.gg.
ALTER TABLE online_match_sides ADD COLUMN rules BIGINT;
