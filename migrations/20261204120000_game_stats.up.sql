-- What each character did in an online game (docs/stats.md): one row per
-- character (a side's captain, three sidekicks and goalie) of each game whose
-- replay the server keeps, read from that replay: Recharged 1.2 records the
-- game's own counters in it (StatsTracker, `ePlayerStats`). Flat on purpose:
-- every row carries its game, its team and the opponent's, so a sum over any
-- span of `played_at` needs no join, and the admin page's CSV is this table.
CREATE TABLE game_stats (
    match_id            BIGINT      NOT NULL,
    game                INTEGER     NOT NULL,
    side                TEXT        NOT NULL CHECK (side IN ('home', 'away')),
    -- 0 the captain, 1 to 3 the sidekicks in the team's order, 4 the goalie.
    slot                INTEGER     NOT NULL CHECK (slot BETWEEN 0 AND 4),
    role                TEXT        NOT NULL CHECK (role IN ('captain', 'sidekick', 'goalie')),
    -- `mario`, `toad`... (src/reports/report.rs), `kritter` for the goalie.
    character           TEXT        NOT NULL,

    -- The game: when its replay came (right after it), the match's mode,
    -- the side's game and rules, the series' length, where and how long.
    played_at           TIMESTAMPTZ NOT NULL,
    mode                TEXT        NOT NULL CHECK (mode IN ('ranked', 'friends')),
    release             TEXT,
    build               TEXT,
    rules               BIGINT,
    best_of             INTEGER     NOT NULL,
    stadium             TEXT        NOT NULL,
    -- The game's length in seconds of play (its steps), overtime included.
    seconds             INTEGER     NOT NULL,
    -- How the game ended (`normal`, `disconnect`, `desync`), as the report
    -- of the side whose replay is kept said, else the other side's report;
    -- NULL when neither came. The same in all ten rows of a game.
    ending              TEXT,

    -- The team and its opponent: their WFC profiles (NULL for a game that
    -- reported nothing), captains and sidekicks, goals and the result.
    profile_id          INTEGER,
    opponent_profile_id INTEGER,
    captain             TEXT        NOT NULL,
    sidekick_1          TEXT        NOT NULL,
    sidekick_2          TEXT        NOT NULL,
    sidekick_3          TEXT        NOT NULL,
    opponent_captain    TEXT        NOT NULL,
    opponent_sidekick_1 TEXT        NOT NULL,
    opponent_sidekick_2 TEXT        NOT NULL,
    opponent_sidekick_3 TEXT        NOT NULL,
    team_goals          INTEGER     NOT NULL,
    opponent_goals      INTEGER     NOT NULL,
    result              TEXT        NOT NULL CHECK (result IN ('win', 'loss', 'draw')),

    -- What the game was played by (the replay's GameplaySettings): against
    -- the clock (`time`) or to a goal limit (`goals`), the clock's length in
    -- seconds and the goal limit; whether the row's team had items, Mega
    -- Strikes and Skillshots; the cheats (`none`...); the tweaks the
    -- recording player had on and a set's tweaks (Recharged's `[gameplay]`
    -- keys: `fast_terrain`...) and the simulation profile.
    limit_type          TEXT        NOT NULL,
    game_time           INTEGER     NOT NULL,
    goal_limit          INTEGER     NOT NULL,
    items_on            BOOLEAN     NOT NULL,
    mega_strikes_on     BOOLEAN     NOT NULL,
    skillshots_on       BOOLEAN     NOT NULL,
    powerup_cheat       TEXT        NOT NULL,
    environment_cheat   TEXT        NOT NULL,
    player_cheat        TEXT        NOT NULL,
    tweaks              TEXT[]      NOT NULL,
    set_tweaks          TEXT[]      NOT NULL,
    sim_profile         BIGINT      NOT NULL,
    -- A set's game that went on from one that broke off: the clock (seconds)
    -- and the goals it started from; the counters are those from there on.
    -- NULL for any other game.
    resumed_at             REAL,
    resumed_team_goals     INTEGER,
    resumed_opponent_goals INTEGER,
    -- The games each team had won in the series when this one began (NULL
    -- not known), and the players as the game named them (a set's profile
    -- names, else the Mii names).
    series_wins          INTEGER,
    opponent_series_wins INTEGER,
    name                 TEXT,
    opponent_name        TEXT,

    -- The character's counters, as the game counted them (`ePlayerStats`, in
    -- its order). `possession` in hundredths of a second.
    low_charge_shots       INTEGER NOT NULL,
    medium_charge_shots    INTEGER NOT NULL,
    high_charge_shots      INTEGER NOT NULL,
    shots_on_goal          INTEGER NOT NULL,
    skillshots             INTEGER NOT NULL,
    regular_goals          INTEGER NOT NULL,
    one_timer_goals        INTEGER NOT NULL,
    skillshot_goals        INTEGER NOT NULL,
    assists                INTEGER NOT NULL,
    mega_strikes           INTEGER NOT NULL,
    mega_strike_goals      INTEGER NOT NULL,
    goals_for              INTEGER NOT NULL,
    goals_against          INTEGER NOT NULL,
    passes                 INTEGER NOT NULL,
    non_volley_passes      INTEGER NOT NULL,
    volley_passes          INTEGER NOT NULL,
    passes_received        INTEGER NOT NULL,
    fouls                  INTEGER NOT NULL,
    hits                   INTEGER NOT NULL,
    steal_attempts         INTEGER NOT NULL,
    steals                 INTEGER NOT NULL,
    dekes                  INTEGER NOT NULL,
    possession             INTEGER NOT NULL,
    button_presses         INTEGER NOT NULL,
    games_played           INTEGER NOT NULL,
    items                  INTEGER NOT NULL,
    mushrooms              INTEGER NOT NULL,
    drawable_items         INTEGER NOT NULL,
    stars_and_chain_chomps INTEGER NOT NULL,
    captain_items          INTEGER NOT NULL,
    items_hit              INTEGER NOT NULL,
    wins                   INTEGER NOT NULL,
    overtime_wins          INTEGER NOT NULL,
    losses                 INTEGER NOT NULL,
    overtime_losses        INTEGER NOT NULL,
    perfect_passes         INTEGER NOT NULL,
    interceptions          INTEGER NOT NULL,
    stat_37                INTEGER NOT NULL,
    stat_38                INTEGER NOT NULL,

    PRIMARY KEY (match_id, game, side, slot),
    -- Read from the kept replay: gone with it, and moved with its match.
    FOREIGN KEY (match_id, game) REFERENCES replays ON DELETE CASCADE ON UPDATE CASCADE
);
CREATE INDEX game_stats_played_at ON game_stats (played_at);

-- The game's moments (docs/stats.md): each goal, shot, Mega Strike, item,
-- hit, steal and foul the game counted (newer replays also each pass, save,
-- deke...), when, by whom and where, from the same replays. Flat like game_stats: every row carries its game and teams.
CREATE TABLE game_moments (
    match_id            BIGINT      NOT NULL,
    game                INTEGER     NOT NULL,
    -- Its number in the game, from 0, in the order they happened.
    moment              INTEGER     NOT NULL,
    played_at           TIMESTAMPTZ NOT NULL,
    mode                TEXT        NOT NULL CHECK (mode IN ('ranked', 'friends')),
    stadium             TEXT        NOT NULL,

    -- The team (a goal's: the team it counted for) and the player: slot as in
    -- game_stats, NULL for none. An own goal's player plays for the other team.
    side                TEXT        NOT NULL CHECK (side IN ('home', 'away')),
    slot                INTEGER     CHECK (slot BETWEEN 0 AND 4),
    role                TEXT,
    character           TEXT,
    profile_id          INTEGER,
    opponent_profile_id INTEGER,
    captain             TEXT        NOT NULL,
    opponent_captain    TEXT        NOT NULL,

    -- What: the game_stats counter it added to (`goals_for`,
    -- `high_charge_shots`, `skillshots`, `mega_strikes`, `items`, `hits`,
    -- `steals`, `fouls`...); when: the game's steps since it began (50 a
    -- second) and the match clock in seconds (overtime on; NULL in a game to
    -- a goal limit).
    stat                TEXT        NOT NULL,
    step                INTEGER     NOT NULL,
    clock               REAL,
    -- A goal: the goals it made, its type (`regular`, `one_timer`,
    -- `skillshot`, `mega_strike`...), who assisted, whether into the own net.
    -- An item: how many, and which (`green_shell`... `captain_mario`...).
    -- A Mega Strike: its balls.
    count               INTEGER     NOT NULL,
    goal_type           TEXT,
    assist_slot         INTEGER,
    assist_character    TEXT,
    own_goal            BOOLEAN     NOT NULL,
    item                TEXT,
    -- Where the player stood (NULL for a goal): x along the field, y across,
    -- from its centre, and the field's size: the goal line's x, the
    -- sideline's y, the penalty box's x and y, the corners' radius.
    x                   REAL,
    y                   REAL,
    goal_line           REAL,
    sideline            REAL,
    box_x               REAL,
    box_y               REAL,
    corner_radius       REAL,

    PRIMARY KEY (match_id, game, moment),
    FOREIGN KEY (match_id, game) REFERENCES replays ON DELETE CASCADE ON UPDATE CASCADE
);
CREATE INDEX game_moments_played_at ON game_moments (played_at);

-- When the server read a kept replay's stats (whether it had any): NULL for
-- one it has yet to read, which it then reads in the background.
ALTER TABLE replays ADD COLUMN stats_read_at TIMESTAMPTZ;
