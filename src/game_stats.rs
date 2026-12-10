//! Game stats (docs/stats.md): what each character did in an online game,
//! read from the game's kept replay. Recharged 1.2 records the game's own
//! counters (StatsTracker, `ePlayerStats`: shots, goals, passes, hits,
//! items...) for each of its ten characters in the replay's setup
//! (`src/platform/match_replay_stream.h` in Recharged). Once the server keeps
//! a replay it reads them and stores ten rows in `game_stats`, one per
//! captain, sidekick and goalie, each with its game, its team and the
//! opponent's: one flat table that sums over any span of days without a
//! join. A ranked game's moments (each goal, shot, item, hit, steal, foul
//! and, in newer replays, pass, save, deke...: when, who and where) go to
//! `game_moments`, a row each, flat the same way; a friends' game keeps its
//! moments in its replay file only (they are most of the rows).
//! Replays kept before, and those whose stats could not be stored as they
//! came, are read in the background ([`crate::replays::Replays::read_stats`]).
//!
//! A replay is only read: nothing in it decides anything, and a replay
//! without stats (older builds, a damaged file) just adds no rows.

use std::io::Read;

use flate2::read::ZlibDecoder;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    profiles::rules::STADIUMS,
    replays::Header,
    reports::report::{CAPTAINS, SIDEKICKS},
};

/// The game's counters (`ePlayerStats`), in its order, by the columns of
/// `game_stats` that hold them. The last two the game never names.
pub const COUNTERS: [&str; 39] = [
    "low_charge_shots",
    "medium_charge_shots",
    "high_charge_shots",
    "shots_on_goal",
    "skillshots",
    "regular_goals",
    "one_timer_goals",
    "skillshot_goals",
    "assists",
    "mega_strikes",
    "mega_strike_goals",
    "goals_for",
    "goals_against",
    "passes",
    "non_volley_passes",
    "volley_passes",
    "passes_received",
    "fouls",
    "hits",
    "steal_attempts",
    "steals",
    "dekes",
    "possession",
    "button_presses",
    "games_played",
    "items",
    "mushrooms",
    "drawable_items",
    "stars_and_chain_chomps",
    "captain_items",
    "items_hit",
    "wins",
    "overtime_wins",
    "losses",
    "overtime_losses",
    "perfect_passes",
    "interceptions",
    "stat_37",
    "stat_38",
];

/// The characters of a team, as the replay keeps them: the captain, the three
/// sidekicks, the goalie.
const SLOTS: usize = 5;
/// The game's fixed steps a second.
const STEPS_PER_SECOND: u32 = 50;
/// The most a replay's stream may inflate to. A 3-minute game of two
/// players is a few hundred KB; the game refuses past 64 MiB.
const MAX_STREAM: usize = 16 << 20;
/// The replay stream's and its stats block's versions this server reads.
const STREAM_VERSION: u32 = 1;
const STATS_VERSION: u8 = 1;
/// The mode whose games' moments `game_moments` keeps (docs/stats.md).
pub(crate) const MOMENTS_MODE: &str = "ranked";

/// The most moments a stats block holds.
const MAX_EVENTS: usize = 1024;
/// A moment's bytes in the stats block: its frame, clock, stat, side,
/// player, other, kind, count, flags and place.
const EVENT_BYTES: usize = 4 + 4 + 1 + 1 + 1 + 1 + 2 + 1 + 1 + 4 + 4;

/// The game's item types (`ePowerUpType`), by the names `game_moments`
/// gives them: the items anyone may draw, then each captain's own.
const ITEMS: [&str; 21] = [
    "green_shell",
    "red_shell",
    "spiny_shell",
    "freeze_shell",
    "banana",
    "bob_omb",
    "chain_chomp",
    "mushroom",
    "star",
    "captain_mario",
    "captain_peach",
    "captain_donkey_kong",
    "captain_bowser",
    "captain_luigi",
    "captain_daisy",
    "captain_wario",
    "captain_waluigi",
    "captain_bowser_jr",
    "captain_diddy_kong",
    "captain_yoshi",
    "captain_petey",
];
/// The game's goal types (`eGoalType`).
const GOAL_TYPES: [&str; 8] = [
    "regular",
    "one_timer",
    "skillshot",
    "deflection",
    "unclassified",
    "own_goal",
    "mega_strike",
    "carried_in",
];
/// The game's cheats (`ePowerupCheat`, `eEnvironmentCheat`, `ePlayerCheat`).
const POWERUP_CHEATS: [&str; 12] = [
    "none",
    "explosives",
    "freezing",
    "shells",
    "giant",
    "accelerator",
    "peelin_out",
    "heat_seekers",
    "bombs_away",
    "super",
    "infinite",
    "butterfingers",
];
const ENVIRONMENT_CHEATS: [&str; 6] = ["none", "secure", "power", "voltage", "tilt", "white_ball"];
const PLAYER_CHEATS: [&str; 5] = ["none", "devastating", "safe", "skill_shot", "glass_jaw"];
/// Recharged's tweaks (`GameTweak`), by bit: their `[gameplay]` keys.
const TWEAKS: [&str; 16] = [
    "skip_intro",
    "fast_menus",
    "no_mega_strikes",
    "unlock_all",
    "cpu_vs_cpu",
    "fast_terrain",
    "mirror_match",
    "thunder_island_walls",
    "blue_peach",
    "no_hud",
    "fair_ball_contests",
    "robot_goalies",
    "super_team",
    "secure_stadiums",
    "match_point",
    "override_retail_menus",
];
/// The counters a moment can name, by their numbers in [`COUNTERS`].
const GOALS_FOR: u8 = 11;
const ITEMS_USED: u8 = 25;

/// What the server reads of a replay's setup: where, with whom and by which
/// settings the game was played, its length and score, each character's
/// counters and the game's moments.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ReplayStats {
    /// `eStadiumID`.
    pub stadium: i32,
    /// Home's and away's captain (`eTeamID`) and sidekicks (`eSidekickID`).
    pub captains: [i32; 2],
    pub sidekicks: [[i32; 3]; 2],
    /// The game's `GameplaySettings`: against the clock (0) or to a goal
    /// limit (1), the clock's length in seconds, the goal limit.
    pub limit_type: i32,
    pub game_time: i32,
    pub goal_limit: i32,
    /// Home's and away's switches: items, Mega Strikes, Skillshots.
    pub switches: [[bool; 3]; 2],
    /// The cheats it played with: custom power-ups, environment, player.
    pub cheats: [i32; 3],
    /// The tweaks the recording player had on, a set's tweaks (bits of
    /// Recharged's `GameTweak`) and the simulation profile.
    pub tweaks: u32,
    pub set_tweaks: u32,
    pub sim_profile: u32,
    /// The game's steps, overtime included.
    pub steps: u32,
    /// Home's and away's goals.
    pub score: [i32; 2],
    /// A set's game that went on from one that broke off: the goals and the
    /// clock it started from.
    pub resumed: Option<([i32; 2], f32)>,
    /// Home's and away's players, as the game named them (a set's profile
    /// names, else the Mii names); empty when it had none.
    pub names: [String; 2],
    /// The field (`cField`): the goal line's x, the sideline's y, the penalty
    /// box's x and y, the corners' radius.
    pub field: [f32; 5],
    /// By side, character (captain, sidekicks, goalie) and counter.
    pub counts: [[[u32; COUNTERS.len()]; SLOTS]; 2],
    /// What the game counted as it happened, in its order.
    pub moments: Vec<Moment>,
    /// The games each side had won in its series when this one began.
    pub series_won: [Option<i32>; 2],
}

/// A moment of the game (Recharged's `StatEvent`): a goal, a shot, an item,
/// a hit, a steal, a foul and, in newer replays, a pass, a save, a deke...
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Moment {
    /// The game's steps since it began.
    pub step: u32,
    /// The match clock, in seconds played (overtime on); `None` in a game
    /// to a goal limit.
    pub clock: Option<f32>,
    /// The counter it added to (a number of [`COUNTERS`]).
    pub stat: u8,
    /// 0 home, 1 away: a goal's, the team it counted for.
    pub side: u8,
    /// The player: 0 the captain, 1 to 3 the sidekicks, 4 the goalie.
    pub player: Option<u8>,
    /// A goal: the player who assisted; an item: its type (`ePowerUpType`).
    pub other: i8,
    /// A goal: its type (`eGoalType`).
    pub kind: i16,
    /// A goal: the goals it made; an item: how many; a Mega Strike: its balls.
    pub count: u8,
    /// A goal into the net of the team that shot it.
    pub own_goal: bool,
    /// Where the player stood: x along the field, y across.
    pub at: [f32; 2],
}

/// The stats in `file`, a whole replay file: `None` when it has none (an
/// older build, a later format), or what is wrong with it.
pub(crate) fn read(file: &[u8]) -> Result<Option<ReplayStats>, &'static str> {
    let header = Header::parse(file)?;
    if header.version != 1 {
        return Ok(None);
    }
    let mut fixed = Cursor::new(file);
    fixed.skip(10)?;
    let size = usize::from(fixed.u16()?);
    let build = usize::from(fixed.u8()?);
    // The build, the game ID, its revision and the creation time, then the
    // stream's size and its compressed size.
    fixed.skip(build + 6 + 1 + 8)?;
    let stream_size = fixed.u32()? as usize;
    if stream_size > MAX_STREAM {
        return Err("replay stream too big");
    }
    let mut stream = Vec::with_capacity(stream_size);
    ZlibDecoder::new(&file[12 + size..])
        .take(MAX_STREAM as u64 + 1)
        .read_to_end(&mut stream)
        .map_err(|_| "replay stream damaged")?;
    if stream.len() != stream_size {
        return Err("replay stream damaged");
    }
    read_stream(&stream)
}

/// The stats in a replay's stream: its version, its setup's size and setup,
/// read as the game's `GetSetup` reads it.
fn read_stream(stream: &[u8]) -> Result<Option<ReplayStats>, &'static str> {
    let mut stream = Cursor::new(stream);
    if stream.u32()? != STREAM_VERSION {
        return Ok(None);
    }
    let size = stream.u32()? as usize;
    let mut setup = Cursor::new(stream.take(size)?);
    let stadium = setup.i32()?;
    let home = setup.i32()?;
    let home_sidekicks = [setup.i32()?, setup.i32()?, setup.i32()?];
    let away = setup.i32()?;
    let away_sidekicks = [setup.i32()?, setup.i32()?, setup.i32()?];
    // The recorded configuration's skill, win by, game time, goals and
    // series; the playing sides.
    setup.skip(5 * 4 + 16 * 2)?;
    // The game's whole GameplaySettings: skill, limit type, game time, goal
    // limit, games; home's and away's items, Mega Strikes and Skillshots,
    // and a byte the game does not name.
    setup.skip(4)?;
    let limit_type = setup.i32()?;
    let game_time = setup.i32()?;
    let goal_limit = setup.i32()?;
    setup.skip(4)?;
    let flags = setup.take(7)?;
    let switches = [0, 1].map(|side| [0, 2, 4].map(|at| flags[at + side] != 0));
    let cheats = [setup.i32()?, setup.i32()?, setup.i32()?];
    // The mode, Training, the difficulties.
    setup.skip(4 + 1 + 2 * 4)?;
    let tweaks = setup.u32()?;
    // Training's item, count, giant, fielders, goalie, skill, side and goal
    // skip; the seed, the local machine, the machines and their players.
    setup.skip(4 + 4 + 1 + 4 + 1 + 4 + 1 + 1)?;
    setup.skip(4 + 4 + 4 + 4 * 4)?;
    let steps = setup.u32()?;
    let score = [setup.i32()?, setup.i32()?];
    // Older setups end at a part's start: before the network part, the
    // cutscene skips, the resumed start or the stats.
    if setup.done() {
        return Ok(None);
    }
    // Online, the set's tweaks, the sim profile, the series and its game.
    setup.skip(1)?;
    let set_tweaks = setup.u32()?;
    let sim_profile = setup.u32()?;
    setup.skip(8 + 4)?;
    if setup.done() {
        return Ok(None);
    }
    let skips = usize::from(setup.u16()?);
    setup.skip(skips * 4)?;
    if setup.done() {
        return Ok(None);
    }
    let resumes = setup.u8()? != 0;
    let start_score = [setup.i32()?, setup.i32()?];
    let start_seconds = setup.f32()?;
    if setup.done() {
        return Ok(None);
    }
    let size = setup.u32()? as usize;
    if size == 0 {
        return Ok(None);
    }
    let Some(block) = read_block(setup.take(size)?)? else {
        return Ok(None);
    };
    // The series standing, in later replays: -1, or a number past a series',
    // is not known.
    let mut series_won = [None; 2];
    if !setup.done() {
        for won in &mut series_won {
            *won = Some(i32::from(setup.u8()? as i8)).filter(|won| (0..=9).contains(won));
        }
    }
    Ok(Some(ReplayStats {
        stadium,
        captains: [home, away],
        sidekicks: [home_sidekicks, away_sidekicks],
        limit_type,
        game_time,
        goal_limit,
        switches,
        cheats,
        tweaks,
        set_tweaks,
        sim_profile,
        steps,
        score,
        resumed: resumes.then_some((start_score, start_seconds)),
        names: block.names,
        field: block.field,
        counts: block.counts,
        moments: block.moments,
        series_won,
    }))
}

/// What a stats block holds.
struct Block {
    names: [String; 2],
    field: [f32; 5],
    counts: [[[u32; COUNTERS.len()]; SLOTS]; 2],
    moments: Vec<Moment>,
}

/// A stats block (the game's `GetStats`): the names, the field's size and
/// the first frame, each character's counters that are not 0, then the
/// moments.
fn read_block(block: &[u8]) -> Result<Option<Block>, &'static str> {
    let mut block = Cursor::new(block);
    if block.u8()? != STATS_VERSION {
        return Ok(None);
    }
    let mut names = [String::new(), String::new()];
    for name in &mut names {
        block.skip(1)?;
        let size = usize::from(block.u8()?);
        *name = String::from_utf8_lossy(block.take(size)?).into_owned();
    }
    let field = [
        block.f32()?,
        block.f32()?,
        block.f32()?,
        block.f32()?,
        block.f32()?,
    ];
    let first_frame = block.u32()?;
    let mut counts = [[[0u32; COUNTERS.len()]; SLOTS]; 2];
    for side in &mut counts {
        for character in side.iter_mut() {
            for _ in 0..block.u8()? {
                let stat = usize::from(block.u8()?);
                let count = block.u32()?;
                *character
                    .get_mut(stat)
                    .ok_or("replay stats name an unknown counter")? = count;
            }
        }
    }
    let events = usize::from(block.u16()?);
    if events > MAX_EVENTS {
        return Err("replay stats damaged");
    }
    let mut block = Cursor::new(block.take(events * EVENT_BYTES)?);
    let mut moments = Vec::with_capacity(events);
    for _ in 0..events {
        let frame = block.u32()?;
        let clock = block.f32()?;
        let stat = block.u8()?;
        let side = block.u8()?;
        let player = block.u8()? as i8;
        let other = block.u8()? as i8;
        let kind = block.u16()? as i16;
        let count = block.u8()?;
        let flags = block.u8()?;
        let at = [block.f32()?, block.f32()?];
        if usize::from(stat) >= COUNTERS.len() {
            return Err("replay stats name an unknown counter");
        }
        if side > 1 || !(-1..SLOTS as i8).contains(&player) {
            return Err("replay stats damaged");
        }
        moments.push(Moment {
            step: frame.saturating_sub(first_frame),
            clock: Some(clock).filter(|clock| clock.is_finite() && *clock >= 0.0),
            stat,
            side,
            player: u8::try_from(player).ok(),
            other,
            kind,
            count,
            own_goal: flags & 1 != 0,
            at,
        });
    }
    Ok(Some(Block {
        names,
        field,
        counts,
        moments,
    }))
}

/// Little-endian fields of a bounded buffer: a read past its end fails.
struct Cursor<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    fn take(&mut self, bytes: usize) -> Result<&'a [u8], &'static str> {
        let end = self
            .at
            .checked_add(bytes)
            .filter(|&end| end <= self.data.len())
            .ok_or("replay setup cut short")?;
        let taken = &self.data[self.at..end];
        self.at = end;
        Ok(taken)
    }

    fn skip(&mut self, bytes: usize) -> Result<(), &'static str> {
        self.take(bytes).map(|_| ())
    }

    fn done(&self) -> bool {
        self.at == self.data.len()
    }

    fn u8(&mut self) -> Result<u8, &'static str> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, &'static str> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32, &'static str> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn i32(&mut self) -> Result<i32, &'static str> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn f32(&mut self) -> Result<f32, &'static str> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
}

/// A name of `names` by the game's number, `unknown` past them.
fn name(names: &[&'static str], id: i32) -> &'static str {
    usize::try_from(id)
        .ok()
        .and_then(|id| names.get(id).copied())
        .unwrap_or("unknown")
}

/// The stadium by `eStadiumID`: the server's stadiums, then the two the
/// rules do not offer.
fn stadium(id: i32) -> &'static str {
    match id {
        16 => "tutorial_field",
        17 => "low_poly_stadium",
        id => name(&STADIUMS, id),
    }
}

/// Stores the stats of game `game` of `match_id`, read from its kept replay
/// (`None`: the replay has none), with its moments when it is a ranked game,
/// and notes the replay read. How many rows of `game_stats` it stored: 10 for
/// a replay with stats, 0 for one without, for a game the server already
/// has, or for a co-op set's game (docs/profiles.md, "Co-op against the
/// CPU"), which counts nowhere.
pub(crate) async fn store(
    pool: &PgPool,
    match_id: i64,
    game: i32,
    stats: Option<&ReplayStats>,
) -> Result<u64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let mut stored = 0;
    let found = match stats {
        None => None,
        Some(stats) => sqlx::query!(
            r#"SELECT r.received_at AS "played_at!", m.mode, m.best_of,
                      h.profile_id AS "home_profile?", h.release AS "home_release?",
                      h.build AS "home_build?", h.rules AS "home_rules?",
                      a.profile_id AS "away_profile?", a.release AS "away_release?",
                      a.build AS "away_build?", a.rules AS "away_rules?",
                      (SELECT g.ending FROM online_match_games g
                       WHERE g.match_id = r.match_id AND g.number = r.game
                       ORDER BY g.side = r.side DESC LIMIT 1) AS ending
               FROM replays r
               JOIN online_matches m ON m.match_id = r.match_id
               LEFT JOIN online_match_sides h ON h.match_id = r.match_id AND h.side = 'home'
               LEFT JOIN online_match_sides a ON a.match_id = r.match_id AND a.side = 'away'
               WHERE r.match_id = $1 AND r.game = $2 AND r.received_at IS NOT NULL
                 AND NOT coop_online_match(r.match_id)"#,
            match_id,
            game,
        )
        .fetch_optional(&mut *tx)
        .await?
        .map(|row| {
            let context = Context {
                match_id,
                game,
                played_at: row.played_at,
                mode: row.mode,
                best_of: row.best_of,
                ending: row.ending,
                sides: [
                    SideContext {
                        profile_id: row.home_profile,
                        release: row.home_release,
                        build: row.home_build,
                        rules: row.home_rules,
                    },
                    SideContext {
                        profile_id: row.away_profile,
                        release: row.away_release,
                        build: row.away_build,
                        rules: row.away_rules,
                    },
                ],
            };
            // Friends' moments stay in the replay: few look at them.
            let moments = if context.mode == MOMENTS_MODE {
                moment_rows(stats, &context)
            } else {
                Vec::new()
            };
            (rows(stats, &context), moments)
        }),
    };
    if let Some((rows, moments)) = found {
        stored = sqlx::query!(
            "INSERT INTO game_stats
             SELECT * FROM jsonb_populate_recordset(NULL::game_stats, $1::text::jsonb)
             ON CONFLICT DO NOTHING",
            Value::Array(rows).to_string(),
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if !moments.is_empty() {
            sqlx::query!(
                "INSERT INTO game_moments
                 SELECT * FROM jsonb_populate_recordset(NULL::game_moments, $1::text::jsonb)
                 ON CONFLICT DO NOTHING",
                Value::Array(moments).to_string(),
            )
            .execute(&mut *tx)
            .await?;
        }
    }
    sqlx::query!(
        "UPDATE replays SET stats_read_at = now() WHERE match_id = $1 AND game = $2",
        match_id,
        game,
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(stored)
}

/// What the server knows of a game besides its replay.
struct Context {
    match_id: i64,
    game: i32,
    played_at: OffsetDateTime,
    mode: String,
    best_of: i32,
    ending: Option<String>,
    /// Home's and away's.
    sides: [SideContext; 2],
}

struct SideContext {
    profile_id: Option<i32>,
    release: Option<String>,
    build: Option<String>,
    rules: Option<i64>,
}

/// Home's (0) or away's captain and sidekicks in `stats`, by their names.
fn team(stats: &ReplayStats, side: usize) -> (&'static str, [&'static str; 3]) {
    let sidekicks = stats.sidekicks[side].map(|id| name(&SIDEKICKS, id));
    (name(&CAPTAINS, stats.captains[side]), sidekicks)
}

/// The role and character of player `slot` of a team.
fn player_of(team: (&'static str, [&'static str; 3]), slot: usize) -> (&'static str, &'static str) {
    match slot {
        0 => ("captain", team.0),
        4 => ("goalie", "kritter"),
        sidekick => ("sidekick", team.1[sidekick - 1]),
    }
}

/// The tweaks of `bits` by their names, `bit_20` for one this server does
/// not know.
fn tweak_names(bits: u32) -> Vec<String> {
    (0..32)
        .filter(|bit| bits & (1 << bit) != 0)
        .map(|bit| {
            TWEAKS
                .get(bit)
                .map_or_else(|| format!("bit_{bit}"), |name| (*name).to_owned())
        })
        .collect()
}

/// A float as JSON, `null` for one that is not finite.
fn real(value: f32) -> Value {
    if value.is_finite() {
        json!(value)
    } else {
        Value::Null
    }
}

/// The ten rows of `stats`, as `game_stats` columns.
fn rows(stats: &ReplayStats, context: &Context) -> Vec<Value> {
    let played_at = context.played_at.format(&Rfc3339).expect("a time formats");
    let seconds = (stats.steps + STEPS_PER_SECOND / 2) / STEPS_PER_SECOND;
    let limit_type = match stats.limit_type {
        0 => "time",
        1 => "goals",
        _ => "unknown",
    };
    let names = stats
        .names
        .clone()
        .map(|name| Some(name).filter(|name| !name.is_empty()));
    let mut rows = Vec::with_capacity(2 * SLOTS);
    for side in 0..2 {
        let other = 1 - side;
        let (captain, sidekicks) = team(stats, side);
        let (opponent_captain, opponent_sidekicks) = team(stats, other);
        let (goals, against) = (stats.score[side], stats.score[other]);
        let result = match goals.cmp(&against) {
            std::cmp::Ordering::Greater => "win",
            std::cmp::Ordering::Less => "loss",
            std::cmp::Ordering::Equal => "draw",
        };
        let own = &context.sides[side];
        let side_name = ["home", "away"][side];
        let switches = stats.switches[side];
        // What the side played by and with whom, the same on its five rows.
        let played_by = json!({
            "limit_type": limit_type,
            "game_time": stats.game_time,
            "goal_limit": stats.goal_limit,
            "items_on": switches[0],
            "mega_strikes_on": switches[1],
            "skillshots_on": switches[2],
            "powerup_cheat": name(&POWERUP_CHEATS, stats.cheats[0]),
            "environment_cheat": name(&ENVIRONMENT_CHEATS, stats.cheats[1]),
            "player_cheat": name(&PLAYER_CHEATS, stats.cheats[2]),
            "tweaks": tweak_names(stats.tweaks),
            "set_tweaks": tweak_names(stats.set_tweaks),
            "sim_profile": stats.sim_profile,
            "resumed_at": stats.resumed.map(|(_, seconds)| real(seconds)),
            "resumed_team_goals": stats.resumed.map(|(score, _)| score[side]),
            "resumed_opponent_goals": stats.resumed.map(|(score, _)| score[other]),
            "series_wins": stats.series_won[side],
            "opponent_series_wins": stats.series_won[other],
            "name": names[side],
            "opponent_name": names[other],
        });
        for slot in 0..SLOTS {
            let (role, character) = player_of((captain, sidekicks), slot);
            let mut row = json!({
                "match_id": context.match_id,
                "game": context.game,
                "side": side_name,
                "slot": slot,
                "role": role,
                "character": character,
                "played_at": played_at,
                "mode": context.mode,
                "release": own.release,
                "build": own.build,
                "rules": own.rules,
                "best_of": context.best_of,
                "stadium": stadium(stats.stadium),
                "seconds": seconds,
                "ending": context.ending,
                "profile_id": own.profile_id,
                "opponent_profile_id": context.sides[other].profile_id,
                "captain": captain,
                "sidekick_1": sidekicks[0],
                "sidekick_2": sidekicks[1],
                "sidekick_3": sidekicks[2],
                "opponent_captain": opponent_captain,
                "opponent_sidekick_1": opponent_sidekicks[0],
                "opponent_sidekick_2": opponent_sidekicks[1],
                "opponent_sidekick_3": opponent_sidekicks[2],
                "team_goals": goals,
                "opponent_goals": against,
                "result": result,
            });
            let columns: &mut Map<String, Value> = row.as_object_mut().unwrap();
            columns.extend(played_by.as_object().unwrap().clone());
            for (column, &count) in COUNTERS.iter().zip(&stats.counts[side][slot]) {
                // The table's columns are INTEGER: a count the game could not
                // reach is kept at the largest.
                columns.insert((*column).into(), json!(count.min(i32::MAX as u32)));
            }
            rows.push(row);
        }
    }
    rows
}

/// The rows of `stats`' moments, as `game_moments` columns.
fn moment_rows(stats: &ReplayStats, context: &Context) -> Vec<Value> {
    let played_at = context.played_at.format(&Rfc3339).expect("a time formats");
    let [goal_line, sideline, box_x, box_y, corner_radius] = stats.field.map(real);
    let mut rows = Vec::with_capacity(stats.moments.len());
    for (number, moment) in stats.moments.iter().enumerate() {
        let side = usize::from(moment.side);
        let other = 1 - side;
        let goal = moment.stat == GOALS_FOR;
        // An own goal counts for `side`: who put it in plays for the other team.
        let players = team(stats, if moment.own_goal { other } else { side });
        let slot = moment.player.map(usize::from);
        let (role, character) = slot.map(|slot| player_of(players, slot)).unzip();
        let assist = u8::try_from(moment.other)
            .ok()
            .filter(|&slot| goal && usize::from(slot) < SLOTS);
        let item = (moment.stat == ITEMS_USED && moment.other >= 0)
            .then(|| name(&ITEMS, moment.other.into()));
        // A goal has no place; nor has a moment of no player.
        let placed = !goal && slot.is_some();
        let side_name = ["home", "away"][side];
        rows.push(json!({
            "match_id": context.match_id,
            "game": context.game,
            "moment": number,
            "played_at": played_at,
            "mode": context.mode,
            "stadium": stadium(stats.stadium),
            "side": side_name,
            "slot": slot,
            "role": role,
            "character": character,
            "profile_id": context.sides[side].profile_id,
            "opponent_profile_id": context.sides[other].profile_id,
            "captain": team(stats, side).0,
            "opponent_captain": team(stats, other).0,
            "stat": COUNTERS[usize::from(moment.stat)],
            "step": moment.step,
            "clock": moment.clock.map(real),
            "count": moment.count,
            "goal_type": goal.then(|| name(&GOAL_TYPES, moment.kind.into())),
            "assist_slot": assist,
            "assist_character": assist.map(|slot| player_of(players, slot.into()).1),
            "own_goal": moment.own_goal,
            "item": item,
            "x": placed.then(|| real(moment.at[0])),
            "y": placed.then(|| real(moment.at[1])),
            "goal_line": goal_line,
            "sideline": sideline,
            "box_x": box_x,
            "box_y": box_y,
            "corner_radius": corner_radius,
        }));
    }
    rows
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write;

    use flate2::{Compression, write::ZlibEncoder};

    use super::*;

    /// Where a setup's parts end, as Recharged 1.2 writes it: the offline
    /// match's, the network part, the cutscene skips (two below), the
    /// resumed start; the stats block's size follows.
    const OFFLINE_END: usize = 204;
    const NETWORK_END: usize = OFFLINE_END + 21;
    const SKIPS_END: usize = NETWORK_END + 2 + 2 * 4;
    const RESUMED_END: usize = SKIPS_END + 13;

    /// The first frame a sample's stats block names: a moment's step is its
    /// frame from there.
    const FIRST_FRAME: u32 = 4321;

    /// A stats block of `stats`, as the game writes one.
    pub(crate) fn stats_block(stats: &ReplayStats) -> Vec<u8> {
        let mut block = vec![STATS_VERSION];
        for name in &stats.names {
            block.push(2);
            block.push(name.len() as u8);
            block.extend_from_slice(name.as_bytes());
        }
        for value in stats.field {
            block.extend_from_slice(&value.to_le_bytes());
        }
        block.extend_from_slice(&FIRST_FRAME.to_le_bytes());
        for side in &stats.counts {
            for character in side {
                let kept: Vec<(usize, u32)> = character
                    .iter()
                    .copied()
                    .enumerate()
                    .filter(|&(_, count)| count != 0)
                    .collect();
                block.push(kept.len() as u8);
                for (stat, count) in kept {
                    block.push(stat as u8);
                    block.extend_from_slice(&count.to_le_bytes());
                }
            }
        }
        block.extend_from_slice(&(stats.moments.len() as u16).to_le_bytes());
        for moment in &stats.moments {
            block.extend_from_slice(&(moment.step + FIRST_FRAME).to_le_bytes());
            block.extend_from_slice(&moment.clock.unwrap_or(-1.0).to_le_bytes());
            block.extend_from_slice(&[moment.stat, moment.side]);
            block.push(moment.player.map_or(-1, |player| player as i8) as u8);
            block.push(moment.other as u8);
            block.extend_from_slice(&moment.kind.to_le_bytes());
            block.extend_from_slice(&[moment.count, u8::from(moment.own_goal)]);
            block.extend_from_slice(&moment.at[0].to_le_bytes());
            block.extend_from_slice(&moment.at[1].to_le_bytes());
        }
        block
    }

    /// A replay stream's setup with `stats` and its stats block `block`, as
    /// Recharged 1.2 writes one.
    pub(crate) fn setup(stats: &ReplayStats, block: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let i32s = |out: &mut Vec<u8>, values: &[i32]| {
            for value in values {
                out.extend_from_slice(&value.to_le_bytes());
            }
        };
        i32s(&mut out, &[stats.stadium, stats.captains[0]]);
        i32s(&mut out, &stats.sidekicks[0]);
        i32s(&mut out, &[stats.captains[1]]);
        i32s(&mut out, &stats.sidekicks[1]);
        // The recorded configuration and the playing sides: the server
        // reads the whole settings that follow instead.
        out.resize(88, 0xAB);
        i32s(
            &mut out,
            &[3, stats.limit_type, stats.game_time, stats.goal_limit, 5],
        );
        for switch in 0..3 {
            out.extend(stats.switches.map(|side| u8::from(side[switch])));
        }
        out.push(0);
        i32s(&mut out, &stats.cheats);
        // The mode, Training, the difficulties.
        out.resize(140, 0xCD);
        out.extend_from_slice(&stats.tweaks.to_le_bytes());
        // Training's settings, the seed, the machines and their players.
        out.resize(OFFLINE_END - 12, 0xEF);
        out.extend_from_slice(&stats.steps.to_le_bytes());
        i32s(&mut out, &stats.score);
        assert_eq!(out.len(), OFFLINE_END);
        // Online, the tweaks and profile, a series; two cutscene skips.
        out.push(1);
        out.extend_from_slice(&stats.set_tweaks.to_le_bytes());
        out.extend_from_slice(&stats.sim_profile.to_le_bytes());
        out.resize(NETWORK_END, 1);
        out.extend_from_slice(&2u16.to_le_bytes());
        out.resize(SKIPS_END, 3);
        let (score, seconds) = stats.resumed.unwrap_or_default();
        out.push(u8::from(stats.resumed.is_some()));
        i32s(&mut out, &score);
        out.extend_from_slice(&seconds.to_le_bytes());
        assert_eq!(out.len(), RESUMED_END);
        out.extend_from_slice(&(block.len() as u32).to_le_bytes());
        out.extend_from_slice(block);
        // The series standing.
        out.extend(stats.series_won.map(|won| won.unwrap_or(-1) as u8));
        out
    }

    /// A whole replay file of a stream whose setup is `setup`.
    pub(crate) fn replay_file(setup: &[u8]) -> Vec<u8> {
        let mut stream = STREAM_VERSION.to_le_bytes().to_vec();
        stream.extend_from_slice(&(setup.len() as u32).to_le_bytes());
        stream.extend_from_slice(setup);
        // Steps would follow: the server does not read them.
        stream.extend_from_slice(&[9; 64]);
        let mut packed = ZlibEncoder::new(Vec::new(), Compression::default());
        packed.write_all(&stream).unwrap();
        let packed = packed.finish().unwrap();
        let build = "1.2.3+gabcdef123456";
        let mut file = crate::replays::tests::replay(build, 10991, &packed);
        // The stream's size, after the build, game ID, revision and time.
        let at = 12 + 1 + build.len() + 6 + 1 + 8;
        file[at..at + 4].copy_from_slice(&(stream.len() as u32).to_le_bytes());
        file
    }

    /// A whole replay file with `stats`.
    pub(crate) fn stats_replay(stats: &ReplayStats) -> Vec<u8> {
        replay_file(&setup(stats, &stats_block(stats)))
    }

    /// The stats of a game Mario's team lost 3 to 10 against Luigi's, with
    /// three of its moments: Mario's shot, Luigi's goal and a banana.
    pub(crate) fn sample() -> ReplayStats {
        let mut counts = [[[0u32; COUNTERS.len()]; SLOTS]; 2];
        counts[0][0][2] = 7; // Mario's high charge shots
        counts[0][0][5] = 2; // his regular goals
        counts[0][1][4] = 2; // Skillshots of his first sidekick
        counts[0][4][22] = 902; // his goalie's possession
        counts[1][0][9] = 1; // Luigi's Mega Strike
        counts[1][3][20] = 4; // steals of Luigi's third sidekick
        counts[1][2][38] = 5;
        ReplayStats {
            stadium: 1,
            captains: [0, 4],
            sidekicks: [[2, 1, 5], [7, 4, 4]],
            limit_type: 0,
            game_time: 180,
            goal_limit: 10,
            switches: [[true, true, true], [true, false, true]],
            cheats: [0, 2, 0],
            tweaks: 0x41,
            set_tweaks: 0,
            sim_profile: 3,
            steps: 10991,
            score: [3, 10],
            resumed: None,
            names: ["andresspm".into(), "BKXO".into()],
            field: [30.5, 17.25, 9.0, 11.5, 3.0],
            counts,
            moments: vec![
                Moment {
                    step: 120,
                    clock: Some(2.25),
                    stat: 2,
                    side: 0,
                    player: Some(0),
                    other: -1,
                    count: 1,
                    at: [12.5, -3.25],
                    ..Moment::default()
                },
                Moment {
                    step: 500,
                    clock: Some(10.0),
                    stat: GOALS_FOR,
                    side: 1,
                    player: Some(0),
                    other: 2,
                    kind: 1,
                    count: 1,
                    ..Moment::default()
                },
                Moment {
                    step: 1500,
                    clock: Some(30.5),
                    stat: ITEMS_USED,
                    side: 0,
                    player: Some(1),
                    other: 4,
                    count: 1,
                    at: [-5.0, 2.0],
                    ..Moment::default()
                },
            ],
            series_won: [Some(1), Some(0)],
        }
    }

    #[test]
    fn a_replay_s_stats_read() {
        let stats = sample();
        assert_eq!(read(&stats_replay(&stats)), Ok(Some(stats)));
    }

    #[test]
    fn a_replay_without_stats_has_none() {
        let stats = sample();
        let block = stats_block(&stats);
        let whole = setup(&stats, &block);
        assert!(read(&replay_file(&whole)).unwrap().is_some());
        // One from before the series standing: not known.
        let read_back = read(&replay_file(&whole[..whole.len() - 2]))
            .unwrap()
            .unwrap();
        assert_eq!(read_back.series_won, [None, None]);
        // An older setup ends where its next part would start.
        for end in [OFFLINE_END, NETWORK_END, SKIPS_END, RESUMED_END] {
            assert_eq!(read(&replay_file(&whole[..end])), Ok(None), "{end}");
        }
        // An empty stats block, or one of a later version.
        assert_eq!(read(&replay_file(&setup(&stats, &[]))), Ok(None));
        let mut later = block.clone();
        later[0] = 2;
        assert_eq!(read(&replay_file(&setup(&stats, &later))), Ok(None));
        // A later file version.
        let mut file = replay_file(&whole);
        file[8] = 2;
        assert_eq!(read(&file), Ok(None));
    }

    #[test]
    fn a_damaged_replay_is_refused() {
        let stats = sample();
        let whole = setup(&stats, &stats_block(&stats));
        // Cut inside a part, or inside the stats block.
        for end in [60, OFFLINE_END + 3, whole.len() - 20] {
            assert_eq!(
                read(&replay_file(&whole[..end])),
                Err("replay setup cut short"),
                "{end}"
            );
        }
        // A counter the game does not have.
        let mut block = vec![STATS_VERSION, 1, 0, 1, 0];
        block.extend(std::iter::repeat_n(0, 5 * 4 + 4));
        block.extend_from_slice(&[1, 39, 1, 0, 0, 0]);
        block.extend(std::iter::repeat_n(0, 9 + 2));
        assert_eq!(
            read(&replay_file(&setup(&stats, &block))),
            Err("replay stats name an unknown counter")
        );
        // More moments than a block holds.
        let mut block = stats_block(&stats);
        let at = block.len() - 2 - 3 * EVENT_BYTES;
        block[at..at + 2].copy_from_slice(&1025u16.to_le_bytes());
        assert_eq!(
            read(&replay_file(&setup(&stats, &block))),
            Err("replay stats damaged")
        );
        // A moment of a counter the game does not have, of a third team or
        // of a sixth player.
        for (at, byte, error) in [
            (8, 39, "replay stats name an unknown counter"),
            (9, 2, "replay stats damaged"),
            (10, 5, "replay stats damaged"),
        ] {
            let mut block = stats_block(&stats);
            let first = block.len() - 3 * EVENT_BYTES;
            block[first + at] = byte;
            assert_eq!(
                read(&replay_file(&setup(&stats, &block))),
                Err(error),
                "{at}"
            );
        }
        // Not zlib.
        let mut file = replay_file(&whole);
        let end = file.len();
        file[end - 30..].fill(0);
        assert_eq!(read(&file), Err("replay stream damaged"));
    }

    /// What the server knows of the sample's game besides its replay.
    fn context() -> Context {
        Context {
            match_id: 7,
            game: 2,
            played_at: OffsetDateTime::UNIX_EPOCH,
            mode: "ranked".into(),
            best_of: 3,
            ending: Some("normal".into()),
            sides: [101, 202].map(|profile| SideContext {
                profile_id: Some(profile),
                release: Some("R4QE".into()),
                build: None,
                rules: None,
            }),
        }
    }

    #[test]
    fn a_game_s_rows_carry_its_settings() {
        let mut stats = sample();
        stats.resumed = Some(([1, 2], 95.5));
        let rows = rows(&stats, &context());
        let (home, away) = (&rows[0], &rows[5]);
        assert_eq!(home["limit_type"], "time");
        assert_eq!(home["game_time"], 180);
        assert_eq!(home["environment_cheat"], "power");
        assert_eq!(home["powerup_cheat"], "none");
        assert_eq!(
            (
                home["mega_strikes_on"].clone(),
                away["mega_strikes_on"].clone()
            ),
            (json!(true), json!(false))
        );
        assert_eq!(home["tweaks"], json!(["skip_intro", "mirror_match"]));
        assert_eq!(
            (home["set_tweaks"].clone(), home["sim_profile"].clone()),
            (json!([]), json!(3))
        );
        assert_eq!(
            (
                home["resumed_at"].clone(),
                home["resumed_team_goals"].clone()
            ),
            (json!(95.5), json!(1))
        );
        assert_eq!(away["resumed_team_goals"], 2);
        assert_eq!(
            (home["series_wins"].clone(), away["series_wins"].clone()),
            (json!(1), json!(0))
        );
        assert_eq!(
            (home["name"].clone(), home["opponent_name"].clone()),
            (json!("andresspm"), json!("BKXO"))
        );
        assert_eq!(away["name"], "BKXO");
        // Not resumed, no names.
        let mut stats = sample();
        stats.names[1].clear();
        let rows = super::rows(&stats, &context());
        assert_eq!(rows[0]["resumed_at"], Value::Null);
        assert_eq!(rows[0]["opponent_name"], Value::Null);
    }

    #[test]
    fn moments_name_their_players_and_places() {
        let mut stats = sample();
        let rows = moment_rows(&stats, &context());
        assert_eq!(rows.len(), 3);
        let shot = &rows[0];
        assert_eq!(
            [
                &shot["stat"],
                &shot["side"],
                &shot["character"],
                &shot["role"],
                &shot["slot"]
            ],
            [
                &json!("high_charge_shots"),
                &json!("home"),
                &json!("mario"),
                &json!("captain"),
                &json!(0)
            ]
        );
        assert_eq!(
            [&shot["step"], &shot["clock"], &shot["x"], &shot["y"]],
            [&json!(120), &json!(2.25), &json!(12.5), &json!(-3.25)]
        );
        assert_eq!(
            [&shot["profile_id"], &shot["opponent_profile_id"]],
            [&json!(101), &json!(202)]
        );
        assert_eq!(
            [&shot["goal_line"], &shot["corner_radius"]],
            [&json!(30.5), &json!(3.0)]
        );
        assert_eq!(
            [&shot["goal_type"], &shot["item"], &shot["assist_slot"]],
            [&Value::Null; 3]
        );
        // A goal: its type and assist, no place.
        let goal = &rows[1];
        assert_eq!(
            [
                &goal["side"],
                &goal["character"],
                &goal["goal_type"],
                &goal["assist_character"],
                &goal["own_goal"]
            ],
            [
                &json!("away"),
                &json!("luigi"),
                &json!("one_timer"),
                &json!("boo"),
                &json!(false)
            ]
        );
        assert_eq!([&goal["x"], &goal["y"], &goal["item"]], [&Value::Null; 3]);
        assert_eq!(
            [&goal["profile_id"], &goal["captain"]],
            [&json!(202), &json!("luigi")]
        );
        // An item: which.
        let item = &rows[2];
        assert_eq!(
            [&item["stat"], &item["character"], &item["item"], &item["x"]],
            [
                &json!("items"),
                &json!("hammer_bro"),
                &json!("banana"),
                &json!(-5.0)
            ]
        );
        // An own goal counts for its side; who put it in plays for the other.
        stats.moments[1].own_goal = true;
        let goal = &moment_rows(&stats, &context())[1];
        assert_eq!(
            [
                &goal["side"],
                &goal["character"],
                &goal["assist_character"],
                &goal["own_goal"]
            ],
            [
                &json!("away"),
                &json!("mario"),
                &json!("koopa"),
                &json!(true)
            ]
        );
        // A goal limit has no clock; a captain's item; no player.
        stats.moments[2].clock = None;
        stats.moments[2].other = 13;
        stats.moments[0].player = None;
        let rows = moment_rows(&stats, &context());
        assert_eq!(
            [&rows[2]["clock"], &rows[2]["item"]],
            [&Value::Null, &json!("captain_luigi")]
        );
        assert_eq!([&rows[0]["character"], &rows[0]["x"]], [&Value::Null; 2]);
    }

    #[test]
    fn tweaks_are_named_by_their_bits() {
        assert_eq!(
            tweak_names(0xA4),
            ["no_mega_strikes", "fast_terrain", "thunder_island_walls"]
        );
        assert_eq!(
            tweak_names(1 << 15 | 1 << 20),
            ["override_retail_menus", "bit_20"]
        );
        assert!(tweak_names(0).is_empty());
    }

    #[test]
    fn names_follow_the_game_s_numbers() {
        assert_eq!(name(&CAPTAINS, 0), "mario");
        assert_eq!(name(&CAPTAINS, 11), "petey");
        assert_eq!(name(&CAPTAINS, 12), "unknown");
        assert_eq!(name(&SIDEKICKS, -1), "unknown");
        assert_eq!(stadium(10), "the_palace");
        assert_eq!(stadium(15), "sand_tomb");
        assert_eq!(stadium(16), "tutorial_field");
        assert_eq!(stadium(18), "unknown");
    }
}
