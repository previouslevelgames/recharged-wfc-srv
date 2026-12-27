-- The home nations of the United Kingdom (docs/profiles.md, "Countries"): a
-- player may choose England, Scotland, Wales or Northern Ireland, and
-- `home_nation` is the one whose flag they fly on mariostrikers.gg, which
-- `auto` shows for a player who connects from the United Kingdom.
ALTER TABLE players
    DROP CONSTRAINT players_country_choice_check,
    ADD CONSTRAINT players_country_choice_check
        CHECK (country_choice IN ('auto', 'none', 'GB-ENG', 'GB-SCT', 'GB-WLS', 'GB-NIR')
               OR country_choice ~ '^[A-Z]{2}$'),
    ADD COLUMN home_nation TEXT CHECK (home_nation IN ('ENG', 'SCT', 'WLS', 'NIR'));

-- Who chose the Union Jack in the United Kingdom could choose no home nation
-- so far; `auto` shows them the same flag until their home nation is known.
UPDATE players SET country_choice = 'auto' WHERE country_choice = 'GB' AND country = 'GB';

-- The flag a player shows: two capital letters, `GB-ENG` and the like for a
-- home nation, NULL for none.
CREATE FUNCTION player_flag(choice TEXT, detected TEXT, home_nation TEXT) RETURNS TEXT
    LANGUAGE sql IMMUTABLE
    AS $$
        SELECT CASE choice
            WHEN 'none' THEN NULL
            WHEN 'auto' THEN
                CASE WHEN detected = 'GB' THEN concat_ws('-', detected, home_nation)
                     ELSE detected END
            ELSE choice END
    $$;
