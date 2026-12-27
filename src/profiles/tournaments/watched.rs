//! A tournament set as one stream (docs/tournaments.md, "Watching a set").
//! Each game of a set is a match of its own (its players draft again and
//! take turns at home), and the community also plays a set as best-of-one
//! matches it starts itself. So a set's games are the online matches its two
//! players play each other once the set has them, in either order and
//! whatever each match's best of; the set counts them by player, against
//! its own best of.

use std::collections::HashMap;

use serde::Serialize;
use sqlx::PgPool;
use time::OffsetDateTime;
use tracing::{info, warn};

use crate::{
    profiles::countries::Flag,
    reports::{
        self,
        coming::ComingMatch,
        outcome,
        report::{Side, Teams},
    },
};

/// A set as its spectators need it.
#[derive(Clone, Debug, PartialEq)]
pub struct WatchedSet {
    pub id: i64,
    pub tournament_id: i64,
    pub tournament: String,
    /// `single`, `double` or `single_ash`, for the round's name.
    pub format: String,
    /// The tournament runs: its sets are played.
    pub running: bool,
    pub side: String,
    pub round: i32,
    /// The last round of the set's side: that one is its final.
    pub last_round: i32,
    pub best_of: i32,
    /// `pending`, `ready`, `playing`, `finished`, `disputed` or `void`.
    pub state: String,
    /// Its home and away player, once both are known.
    pub players: Option<(i64, i64)>,
    /// When it got them: its games are the matches they play from then.
    pub since: Option<OffsetDateTime>,
    /// When it was finished or made void: its games are the matches played
    /// until then.
    pub ended: Option<OffsetDateTime>,
    /// The server recorded its games ([`record`]): it is over, and its
    /// Watch plays them again.
    pub recorded: bool,
}

impl WatchedSet {
    /// Whether a spectator may begin to watch it: [`watchable`].
    pub fn watchable(&self) -> bool {
        watchable(self.running, self.players.is_some(), &self.state)
    }
}

/// Whether a set of a tournament that runs (or not) is watched from now: its
/// two players are known (`players`) and it is to be played (`state`).
pub fn watchable(running: bool, players: bool, state: &str) -> bool {
    running && players && matches!(state, "ready" | "playing" | "disputed")
}

/// The set `set_id`, if there is one.
pub async fn set(pool: &PgPool, set_id: i64) -> Result<Option<WatchedSet>, sqlx::Error> {
    let row = sqlx::query!(
        r#"SELECT s.tournament_id, t.name, t.format, t.state AS tournament_state, s.side, s.round,
                  s.games, s.state, s.home, s.away, s.players_at, s.updated_at,
                  s.recorded_at IS NOT NULL AS "recorded!",
                  (SELECT max(o.round) FROM tournament_sets o
                   WHERE o.tournament_id = s.tournament_id AND o.side = s.side) AS "last_round!"
           FROM tournament_sets s JOIN tournaments t USING (tournament_id)
           WHERE s.tournament_set_id = $1"#,
        set_id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| WatchedSet {
        id: set_id,
        tournament_id: row.tournament_id,
        tournament: row.name,
        format: row.format,
        running: row.tournament_state == "running",
        side: row.side,
        round: row.round,
        last_round: row.last_round,
        best_of: i32::from(row.games),
        players: row.home.zip(row.away),
        since: row.players_at,
        ended: matches!(row.state.as_str(), "finished" | "void").then_some(row.updated_at),
        state: row.state,
        recorded: row.recorded,
    }))
}

/// An online match of a set's two players.
#[derive(Clone, Debug, PartialEq)]
pub struct SetMatch {
    pub match_id: i64,
    pub in_progress: bool,
    /// The set's home player played the match's away side.
    pub flipped: bool,
    /// Its games as they count (as both sides saw them, or as the one side
    /// that reported them did), the first first, in the match's sides.
    pub games: Vec<MatchGame>,
    /// The side that gave the match up, in the match's sides.
    pub forfeited_by: Option<Side>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MatchGame {
    pub number: i32,
    pub score: Teams<i32>,
    /// It ended as games end; one that broke off (or fell out of sync) is
    /// played again, so the set does not count it.
    pub normal: bool,
}

/// The online matches of `set`'s players since it has them (until it was
/// finished or made void), the first first. Only matches both games
/// reported: a tournament's players play Recharged, whose games report.
pub async fn matches(pool: &PgPool, set: &WatchedSet) -> Result<Vec<SetMatch>, sqlx::Error> {
    let (Some((home, away)), Some(since)) = (set.players, set.since) else {
        return Ok(Vec::new());
    };
    let mut conn = pool.acquire().await?;
    let rows = sqlx::query!(
        r#"SELECT m.match_id, m.state, hb.player_id AS home_player,
                  CASE m.forfeited_by WHEN hs.profile_id THEN 'home'
                                      WHEN aws.profile_id THEN 'away' END AS forfeited_by
           FROM online_matches m
           JOIN online_match_sides hs ON hs.match_id = m.match_id AND hs.side = 'home'
           JOIN player_wfc_profiles hb ON hb.profile_id = hs.profile_id
           JOIN online_match_sides aws ON aws.match_id = m.match_id AND aws.side = 'away'
           JOIN player_wfc_profiles ab ON ab.profile_id = aws.profile_id
           WHERE m.started_at >= $3 AND ($4::timestamptz IS NULL OR m.started_at <= $4)
             AND (hb.player_id = $1 AND ab.player_id = $2 OR hb.player_id = $2 AND ab.player_id = $1)
           ORDER BY m.started_at, m.match_id"#,
        home,
        away,
        since,
        set.ended,
    )
    .fetch_all(&mut *conn)
    .await?;
    let ids: Vec<i64> = rows.iter().map(|row| row.match_id).collect();
    let reporters = reports::sides(&mut conn, &ids).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let empty = Default::default();
            let views = |side: Side| {
                reporters
                    .get(&row.match_id)
                    .and_then(|sides| sides.get(side).as_ref())
                    .map_or(&empty, |reporter| &reporter.games)
            };
            let games = outcome::compare(views(Side::Home), views(Side::Away))
                .iter()
                .filter_map(|game| {
                    let view = game.counted()?;
                    Some(MatchGame {
                        number: game.number,
                        score: view.score,
                        normal: view.ending == "normal",
                    })
                })
                .collect();
            SetMatch {
                match_id: row.match_id,
                in_progress: row.state == "in_progress",
                flipped: row.home_player != home,
                games,
                forfeited_by: row.forfeited_by.as_deref().and_then(Side::parse),
            }
        })
        .collect())
}

/// Adds to `matches`, those of `set`, the one its players are about to play,
/// if one of `coming` is theirs: a match without a game yet.
pub async fn add_coming(
    pool: &PgPool,
    set: &WatchedSet,
    matches: &mut Vec<SetMatch>,
    coming: &[ComingMatch],
) -> Result<(), sqlx::Error> {
    let (Some((home, away)), None) = (set.players, set.ended) else {
        return Ok(());
    };
    if coming.is_empty() {
        return Ok(());
    }
    let profiles = async |player: i64| {
        sqlx::query_scalar!(
            "SELECT profile_id FROM player_wfc_profiles WHERE player_id = $1",
            player,
        )
        .fetch_all(pool)
        .await
    };
    let (home, away) = (profiles(home).await?, profiles(away).await?);
    for coming in coming {
        let (Some((at_home, _)), Some((at_away, _))) = (coming.sides.home, coming.sides.away)
        else {
            continue;
        };
        let flipped = away.contains(&at_home) && home.contains(&at_away);
        if (flipped || home.contains(&at_home) && away.contains(&at_away))
            && !matches.iter().any(|known| known.match_id == coming.id)
        {
            matches.push(SetMatch {
                match_id: coming.id,
                in_progress: true,
                flipped,
                games: Vec::new(),
                forfeited_by: None,
            });
        }
    }
    Ok(())
}

/// The online matches of each set of tournament `id`: those its players
/// played each other while it had them (until it was decided), the first
/// first, and whether each is in progress.
pub async fn matches_by_set(
    pool: &PgPool,
    id: i64,
) -> Result<HashMap<i64, Vec<(i64, bool)>>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT s.tournament_set_id, m.match_id, m.state = 'in_progress' AS "in_progress!"
           FROM tournament_sets s
           JOIN online_matches m
             ON m.started_at >= s.players_at
            AND (s.state NOT IN ('finished', 'void') OR m.started_at <= s.updated_at)
           JOIN online_match_sides hs ON hs.match_id = m.match_id AND hs.side = 'home'
           JOIN player_wfc_profiles hb ON hb.profile_id = hs.profile_id
           JOIN online_match_sides aws ON aws.match_id = m.match_id AND aws.side = 'away'
           JOIN player_wfc_profiles ab ON ab.profile_id = aws.profile_id
           WHERE s.tournament_id = $1
             AND (hb.player_id = s.home AND ab.player_id = s.away
                  OR hb.player_id = s.away AND ab.player_id = s.home)
           ORDER BY s.tournament_set_id, m.started_at, m.match_id"#,
        id,
    )
    .fetch_all(pool)
    .await?;
    let mut by_set: HashMap<i64, Vec<(i64, bool)>> = HashMap::new();
    for row in rows {
        by_set
            .entry(row.tournament_set_id)
            .or_default()
            .push((row.match_id, row.in_progress));
    }
    Ok(by_set)
}

/// A game of the set's matches, in their order: the match and its game, and
/// how the set counts it: the goals in the set's places (home: the set's
/// home player) and the place that won it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Played {
    match_index: usize,
    game: i32,
    counted: Option<(Teams<i32>, Side)>,
    /// Counted for the other player because the match was given up.
    forfeit: bool,
}

/// The games of `matches` as the set counts them: a game that ended as
/// games end with a winner counts for its player; a match given up counts
/// one game more, for the other player.
fn played(matches: &[SetMatch]) -> Vec<Played> {
    let mut out = Vec::new();
    for (match_index, set_match) in matches.iter().enumerate() {
        let to_set = |score: Teams<i32>| {
            if set_match.flipped {
                Teams {
                    home: score.away,
                    away: score.home,
                }
            } else {
                score
            }
        };
        let place = |side: Side| {
            if set_match.flipped {
                side.other()
            } else {
                side
            }
        };
        let mut counted_last = false;
        for game in &set_match.games {
            let winner = match game.score.home.cmp(&game.score.away) {
                std::cmp::Ordering::Greater => Some(Side::Home),
                std::cmp::Ordering::Less => Some(Side::Away),
                std::cmp::Ordering::Equal => None,
            };
            let counted = winner
                .filter(|_| game.normal)
                .map(|winner| (to_set(game.score), place(winner)));
            counted_last = counted.is_some();
            out.push(Played {
                match_index,
                game: game.number,
                counted,
                forfeit: false,
            });
        }
        if let Some(gave_up) = set_match.forfeited_by {
            // The game given up: the last reported one if it did not count
            // (it broke off), else the one after it.
            let last = set_match.games.last();
            let score = last
                .filter(|_| !counted_last)
                .map_or(Teams { home: 0, away: 0 }, |game| game.score);
            if !counted_last && last.is_some() {
                out.pop();
            }
            out.push(Played {
                match_index,
                game: last.map_or(1, |game| game.number + i32::from(counted_last)),
                counted: Some((to_set(score), place(gave_up.other()))),
                forfeit: true,
            });
        }
    }
    out
}

/// A game the set counts: its number in the set, its goals and the place
/// that won it (home: the set's home player).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct CountedGame {
    pub number: i32,
    pub score: Teams<i32>,
    pub winner: Side,
}

/// The games the set counts, the first first.
pub fn counted(matches: &[SetMatch]) -> Vec<CountedGame> {
    played(matches)
        .into_iter()
        .filter_map(|game| game.counted)
        .enumerate()
        .map(|(index, (score, winner))| CountedGame {
            number: index as i32 + 1,
            score,
            winner,
        })
        .collect()
}

/// The games each place won.
pub fn standing(matches: &[SetMatch]) -> Teams<i32> {
    let mut wins = Teams { home: 0, away: 0 };
    for game in counted(matches) {
        match game.winner {
            Side::Home => wins.home += 1,
            Side::Away => wins.away += 1,
        }
    }
    wins
}

/// Whether a player has won more than half of `best_of` games.
pub fn decided(matches: &[SetMatch], best_of: i32) -> bool {
    let wins = standing(matches);
    wins.home.max(wins.away) > best_of / 2
}

/// The set's number for game `game` of match `match_id`: one more than the
/// games it counted before it. A game played again (it broke off) keeps
/// the number; a match not among `matches` comes after them all.
pub fn number_of(matches: &[SetMatch], match_id: i64, game: i32) -> i32 {
    let at = matches
        .iter()
        .position(|set_match| set_match.match_id == match_id);
    let before = played(matches)
        .into_iter()
        .filter(|played| match at {
            Some(at) => played.match_index < at || played.match_index == at && played.game < game,
            None => true,
        })
        .filter(|played| played.counted.is_some())
        .count();
    before as i32 + 1
}

/// A game of a set's recording (docs/tournaments.md, "Watching a set"): a
/// game it counted, with the match and game that played it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RecordedGame {
    pub number: i32,
    /// The online match; none once it is gone.
    pub match_id: Option<i64>,
    /// Its game there; none for one won because the other player gave the
    /// match up (nothing to play again).
    pub game: Option<i32>,
    /// The set's home player played the match's away side.
    pub flipped: bool,
    /// The goals in the set's places, and the place that won it.
    pub score: Teams<i32>,
    pub winner: Side,
    pub forfeit: bool,
}

impl RecordedGame {
    fn counted(&self) -> CountedGame {
        CountedGame {
            number: self.number,
            score: self.score,
            winner: self.winner,
        }
    }
}

/// The games of `matches` a set of `best_of` keeps in its recording: those
/// it counts, until a player has won it.
pub fn recording(matches: &[SetMatch], best_of: i32) -> Vec<RecordedGame> {
    let mut out: Vec<RecordedGame> = Vec::new();
    let mut wins = Teams { home: 0, away: 0 };
    for played in played(matches) {
        let Some((score, winner)) = played.counted else {
            continue;
        };
        let set_match = &matches[played.match_index];
        out.push(RecordedGame {
            number: out.len() as i32 + 1,
            match_id: Some(set_match.match_id),
            game: (!played.forfeit).then_some(played.game),
            flipped: set_match.flipped,
            score,
            winner,
            forfeit: played.forfeit,
        });
        match winner {
            Side::Home => wins.home += 1,
            Side::Away => wins.away += 1,
        }
        if wins.home.max(wins.away) > best_of / 2 {
            break;
        }
    }
    out
}

/// Records the games of set `set_id` once it is finished or void, or its
/// tournament is over (docs/tournaments.md, "Watching a set"): whether it
/// did now. A set recorded before, or without its two players, is left as
/// it is.
pub async fn record(pool: &PgPool, set_id: i64) -> Result<bool, sqlx::Error> {
    let Some(set) = set(pool, set_id).await? else {
        return Ok(false);
    };
    if set.recorded || set.players.is_none() || set.running && set.ended.is_none() {
        return Ok(false);
    }
    let matches = matches(pool, &set).await?;
    let games = recording(&matches, set.best_of);
    let mut transaction = pool.begin().await?;
    // Only the set as it was looked at: not opened again, its players the same.
    let claimed = sqlx::query!(
        "UPDATE tournament_sets SET recorded_at = now()
         WHERE tournament_set_id = $1 AND recorded_at IS NULL AND state = $2
           AND players_at IS NOT DISTINCT FROM $3",
        set_id,
        set.state,
        set.since,
    )
    .execute(&mut *transaction)
    .await?
    .rows_affected()
        == 1;
    if !claimed {
        return Ok(false);
    }
    for game in &games {
        sqlx::query!(
            "INSERT INTO tournament_set_games
                 (tournament_set_id, number, match_id, game, flipped, home_goals, away_goals, winner, forfeit)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            set_id,
            game.number,
            game.match_id,
            game.game,
            game.flipped,
            game.score.home,
            game.score.away,
            game.winner.as_str(),
            game.forfeit,
        )
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await?;
    info!(target: "tournaments", set_id, games = games.len(), "set recorded");
    Ok(true)
}

/// The recording of set `set_id`, the first game first; empty without one.
pub async fn recorded_games(pool: &PgPool, set_id: i64) -> Result<Vec<RecordedGame>, sqlx::Error> {
    Ok(sqlx::query!(
        "SELECT number, match_id, game, flipped, home_goals, away_goals, winner, forfeit
         FROM tournament_set_games WHERE tournament_set_id = $1 ORDER BY number",
        set_id,
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .filter_map(|row| {
        Some(RecordedGame {
            number: row.number,
            match_id: row.match_id,
            game: row.game,
            flipped: row.flipped,
            score: Teams {
                home: row.home_goals,
                away: row.away_goals,
            },
            winner: Side::parse(&row.winner)?,
            forfeit: row.forfeit,
        })
    })
    .collect())
}

/// Whether the player of WFC profile `profile_id` has a tournament set to
/// play now: their games stream, for its spectators.
pub async fn playing_a_set(pool: &PgPool, profile_id: i32) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (
               SELECT 1 FROM player_wfc_profiles b
               JOIN tournament_sets s ON b.player_id IN (s.home, s.away)
               JOIN tournaments t USING (tournament_id)
               WHERE b.profile_id = $1 AND t.state = 'running'
                 AND s.players_at IS NOT NULL AND s.state IN ('ready', 'playing', 'disputed')
           ) AS "playing!""#,
        profile_id,
    )
    .fetch_one(pool)
    .await
}

/// Whether online match `match_id` is one of a tournament set's: its two
/// players are a set's, it started once the set had them, and before the set
/// was recorded.
pub async fn set_match(pool: &PgPool, match_id: i64) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (
               SELECT 1 FROM online_matches m
               JOIN online_match_sides hs ON hs.match_id = m.match_id AND hs.side = 'home'
               JOIN player_wfc_profiles hb ON hb.profile_id = hs.profile_id
               JOIN online_match_sides aws ON aws.match_id = m.match_id AND aws.side = 'away'
               JOIN player_wfc_profiles ab ON ab.profile_id = aws.profile_id
               JOIN tournament_sets s
                 ON s.home = hb.player_id AND s.away = ab.player_id
                 OR s.home = ab.player_id AND s.away = hb.player_id
               WHERE m.match_id = $1 AND m.started_at >= s.players_at
                 AND (s.recorded_at IS NULL OR s.recorded_at >= m.started_at)
           ) AS "set!""#,
        match_id,
    )
    .fetch_one(pool)
    .await
}

/// The recorded sets of tournament `id`: how many games of each recording
/// play again (those whose replay the server keeps).
pub async fn recordings(pool: &PgPool, id: i64) -> Result<HashMap<i64, i64>, sqlx::Error> {
    Ok(sqlx::query!(
        r#"SELECT s.tournament_set_id, count(r.file) AS "replays!"
           FROM tournament_sets s
           JOIN tournament_set_games g USING (tournament_set_id)
           LEFT JOIN replays r ON r.match_id = g.match_id AND r.game = g.game AND r.file IS NOT NULL
           WHERE s.tournament_id = $1 AND s.recorded_at IS NOT NULL
           GROUP BY s.tournament_set_id"#,
        id,
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| (row.tournament_set_id, row.replays))
    .collect())
}

/// How many games of set `set_id`'s recording play again: those whose
/// replay the server keeps.
pub async fn replayable(pool: &PgPool, set_id: i64) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT count(r.file) AS "replays!" FROM tournament_set_games g
           JOIN replays r ON r.match_id = g.match_id AND r.game = g.game
           WHERE g.tournament_set_id = $1"#,
        set_id,
    )
    .fetch_one(pool)
    .await
}

/// How often the server looks for sets to record.
const RECORD_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// Records the sets that are over ([`record`]), every [`RECORD_EVERY`], for
/// good: a set is recorded soon after its last game, before its players play
/// each other again.
pub async fn run_recorder(pool: PgPool) -> std::io::Result<()> {
    loop {
        match sqlx::query_scalar!(
            "SELECT s.tournament_set_id FROM tournament_sets s JOIN tournaments t USING (tournament_id)
             WHERE s.players_at IS NOT NULL AND s.recorded_at IS NULL
               AND (s.state IN ('finished', 'void') OR t.state <> 'running')
             ORDER BY s.tournament_set_id"
        )
        .fetch_all(&pool)
        .await
        {
            Ok(sets) => {
                for set_id in sets {
                    if let Err(error) = record(&pool, set_id).await {
                        warn!(target: "tournaments", %error, set_id, "set not recorded");
                    }
                }
            }
            Err(error) => warn!(target: "tournaments", %error, "sets to record not looked up"),
        }
        tokio::time::sleep(RECORD_EVERY).await;
    }
}

/// What a spectator of a set shows over it (docs/tournaments.md, "Watching
/// a set"), in the shape of a watched match's (docs/reports.md, "Watching")
/// with the tournament's part.
#[derive(Debug, PartialEq, Serialize)]
pub struct SetView {
    pub set: i64,
    pub tournament: TournamentPart,
    pub side: String,
    pub round: i32,
    pub last_round: i32,
    pub best_of: i32,
    pub state: String,
    /// A player won it, or nobody plays it any more: no game comes.
    pub over: bool,
    pub home: Option<Named>,
    pub away: Option<Named>,
    /// The games that count, with their goals and winner, in the set's
    /// places.
    pub games: Vec<CountedGame>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct TournamentPart {
    pub id: i64,
    pub name: String,
    pub format: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Named {
    pub name: String,
    /// The player's flag, as the menus show it.
    #[serde(flatten)]
    pub flag: Flag,
}

/// Whether a spectator watching `set` with these matches has nothing more
/// to wait for.
pub fn over(set: &WatchedSet, matches: &[SetMatch]) -> bool {
    !set.running
        || matches!(set.state.as_str(), "finished" | "void")
        || decided(matches, set.best_of)
}

/// The set `set_id` as a spectator sees it, if there is one.
pub async fn view(pool: &PgPool, set_id: i64) -> Result<Option<SetView>, sqlx::Error> {
    let Some(set) = set(pool, set_id).await? else {
        return Ok(None);
    };
    // A recorded set tells its recording; one still played, its matches.
    let (over, games) = if set.recorded {
        let games = recorded_games(pool, set_id).await?;
        (true, games.iter().map(RecordedGame::counted).collect())
    } else {
        let matches = matches(pool, &set).await?;
        (over(&set, &matches), counted(&matches))
    };
    let ids: Vec<i64> = set
        .players
        .map(|(home, away)| vec![home, away])
        .unwrap_or_default();
    let mut named = named(pool, &ids).await?;
    let (home, away) = set.players.map_or((None, None), |(home, away)| {
        (named.remove(&home), named.remove(&away))
    });
    Ok(Some(SetView {
        set: set.id,
        over,
        tournament: TournamentPart {
            id: set.tournament_id,
            name: set.tournament,
            format: set.format,
        },
        side: set.side,
        round: set.round,
        last_round: set.last_round,
        best_of: set.best_of,
        state: set.state,
        home,
        away,
        games,
    }))
}

/// The players `ids` by name, with their flags.
pub async fn named(pool: &PgPool, ids: &[i64]) -> Result<HashMap<i64, Named>, sqlx::Error> {
    Ok(sqlx::query!(
        "SELECT player_id, display_name,
                player_flag(country_choice, country, home_nation) AS flag
         FROM players WHERE player_id = ANY($1)",
        ids,
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| {
        (
            row.player_id,
            Named {
                name: row.display_name,
                flag: row.flag.into(),
            },
        )
    })
    .collect())
}

/// The sets being played now, for the launcher's Live page
/// (docs/reports.md, "Live games"): of a tournament that runs, a game of
/// theirs under way, or one played and the set not decided yet. With their
/// matches, also the one of `coming` they are about to play; the first of the
/// tournament's bracket first.
pub async fn under_way(
    pool: &PgPool,
    coming: &[ComingMatch],
) -> Result<Vec<(WatchedSet, Vec<SetMatch>)>, sqlx::Error> {
    let ids = sqlx::query_scalar!(
        r#"SELECT s.tournament_set_id FROM tournament_sets s JOIN tournaments t USING (tournament_id)
           WHERE t.state = 'running' AND t.hidden_at IS NULL AND s.players_at IS NOT NULL
             AND s.state IN ('ready', 'playing', 'disputed')
           ORDER BY s.tournament_id, s.index"#
    )
    .fetch_all(pool)
    .await?;
    let mut sets = Vec::new();
    for id in ids {
        let Some(set) = set(pool, id).await? else {
            continue;
        };
        if !set.watchable() {
            continue;
        }
        let mut matches = matches(pool, &set).await?;
        add_coming(pool, &set, &mut matches, coming).await?;
        let started =
            matches.iter().any(|set_match| set_match.in_progress) || !counted(&matches).is_empty();
        if started && !over(&set, &matches) {
            sets.push((set, matches));
        }
    }
    Ok(sets)
}

/// The game release a spectator of the set starts: the one the set's
/// players last played online with (its home player's first), else R4QE.
pub async fn release(pool: &PgPool, set: &WatchedSet) -> Result<String, sqlx::Error> {
    let Some((home, away)) = set.players else {
        return Ok("R4QE".into());
    };
    Ok(sqlx::query_scalar!(
        "SELECT s.release FROM online_match_sides s
         JOIN player_wfc_profiles bound ON bound.profile_id = s.profile_id
         WHERE bound.player_id = ANY($1)
         ORDER BY (bound.player_id = $2) DESC, s.opened_at DESC LIMIT 1",
        &[home, away][..],
        home,
    )
    .fetch_optional(pool)
    .await?
    .unwrap_or_else(|| "R4QE".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(number: i32, home: i32, away: i32) -> MatchGame {
        MatchGame {
            number,
            score: Teams { home, away },
            normal: true,
        }
    }

    fn one(match_id: i64, flipped: bool, games: Vec<MatchGame>) -> SetMatch {
        SetMatch {
            match_id,
            in_progress: false,
            flipped,
            games,
            forfeited_by: None,
        }
    }

    #[test]
    fn best_of_one_matches_count_by_player_whichever_side_they_had() {
        // Nana is the set's home player: at home in 5112 only.
        let matches = [
            one(5111, true, vec![game(1, 10, 9)]),
            one(5112, false, vec![game(1, 10, 9)]),
            one(5114, true, vec![game(1, 10, 7)]),
        ];
        let games = counted(&matches);
        assert_eq!(
            games
                .iter()
                .map(|game| (game.number, game.score.home, game.score.away, game.winner))
                .collect::<Vec<_>>(),
            [
                (1, 9, 10, Side::Away),
                (2, 10, 9, Side::Home),
                (3, 7, 10, Side::Away)
            ]
        );
        assert_eq!(standing(&matches), Teams { home: 1, away: 2 });
        assert!(decided(&matches, 3));
        assert!(!decided(&matches[..2], 3));
        assert_eq!(number_of(&matches, 5114, 1), 3);
        // The next match comes after them all.
        assert_eq!(number_of(&matches[..2], 5114, 1), 3);
    }

    #[test]
    fn a_game_that_broke_off_or_ended_level_is_played_again_under_its_number() {
        let mut broke = game(1, 2, 1);
        broke.normal = false;
        let matches = [
            one(10, false, vec![game(1, 3, 0)]),
            one(11, false, vec![broke]),
            one(12, true, vec![game(1, 2, 2)]),
            one(13, true, vec![game(1, 1, 4)]),
        ];
        assert_eq!(number_of(&matches, 11, 1), 2);
        assert_eq!(number_of(&matches, 12, 1), 2);
        assert_eq!(number_of(&matches, 13, 1), 2);
        assert_eq!(standing(&matches), Teams { home: 2, away: 0 });
        assert_eq!(
            counted(&matches)
                .iter()
                .map(|game| game.number)
                .collect::<Vec<_>>(),
            [1, 2]
        );
    }

    #[test]
    fn games_of_one_match_follow_each_other() {
        // A best of three started by mistake: its games are the set's.
        let matches = [one(20, false, vec![game(1, 1, 0), game(2, 0, 1)])];
        assert_eq!(number_of(&matches, 20, 1), 1);
        assert_eq!(number_of(&matches, 20, 2), 2);
        assert_eq!(number_of(&matches, 20, 3), 3);
        assert_eq!(standing(&matches), Teams { home: 1, away: 1 });
    }

    #[test]
    fn a_match_given_up_is_a_game_for_the_other() {
        let mut broke = game(1, 3, 1);
        broke.normal = false;
        let mut gave_up = one(30, true, vec![broke]);
        // The match's home side (the set's away player) gave it up while
        // ahead: the set's home player wins the game.
        gave_up.forfeited_by = Some(Side::Home);
        let matches = [gave_up, one(31, false, Vec::new())];
        let games = counted(&matches);
        assert_eq!(games.len(), 1);
        assert_eq!(
            (games[0].score, games[0].winner),
            (Teams { home: 1, away: 3 }, Side::Home)
        );
        assert_eq!(number_of(&matches, 31, 1), 2);
    }
}
