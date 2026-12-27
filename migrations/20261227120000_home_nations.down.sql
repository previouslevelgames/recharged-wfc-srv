DROP FUNCTION player_flag(TEXT, TEXT, TEXT);
UPDATE players SET country_choice = 'GB' WHERE country_choice LIKE 'GB-%';
ALTER TABLE players
    DROP COLUMN home_nation,
    DROP CONSTRAINT players_country_choice_check,
    ADD CONSTRAINT players_country_choice_check
        CHECK (country_choice IN ('auto', 'none') OR country_choice ~ '^[A-Z]{2}$');
