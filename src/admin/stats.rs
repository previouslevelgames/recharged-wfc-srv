//! The Stats page: what the characters did in the online games whose replays
//! the server keeps (`game_stats`, docs/stats.md), over a span of UTC days,
//! by day, week, month or season; and the span's rows as CSV, to work on
//! elsewhere. Beside them, from the match reports, the sets and games of
//! ranked and friends.
//!
//! Captains, sidekicks and stadiums count the games that ended normally:
//! a game cut short by a disconnect or a desync says little about who
//! plays well. The CSV keeps every row, with its `ending`.

use std::collections::{BTreeMap, BTreeSet};

use axum::{
    body::{Body, Bytes},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{Stream, StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use time::{Date, Duration, Month, OffsetDateTime, Time};
use tokio::sync::{mpsc, oneshot};
use tracing::warn;

use crate::gamestats::season;

/// The board whose weekly seasons the page follows: RANKED's season.
const SEASON: i32 = 0;
/// The span shown when the page names none: the last 30 days.
const DEFAULT_DAYS: i64 = 30;
/// The rows of a CSV read before the browser has taken those before them.
const ROWS_AHEAD: usize = 64;
/// The years a span may name.
const YEARS: std::ops::RangeInclusive<i32> = 2020..=2100;

/// The page's controls, as its query: `from` and `to` (`2026-12-04`, UTC,
/// both included), `mode` (`ranked`, `friends` or `all`) and `by` (`day`,
/// `week`, `month` or `season`). Anything else means the default.
#[derive(Debug, Default, Deserialize)]
pub struct Query {
    from: Option<String>,
    to: Option<String>,
    mode: Option<String>,
    by: Option<String>,
}

/// A span of days and the games it counts, read from a [`Query`].
#[derive(Clone, Copy, Debug, PartialEq)]
struct Span {
    from: Date,
    to: Date,
    /// `None` for both modes.
    mode: Option<&'static str>,
    by: By,
}

/// How the periods table groups the days.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum By {
    Day,
    /// From Monday.
    Week,
    Month,
    /// The game's weekly seasons (`gamestats::season`).
    Season,
}

impl Span {
    fn new(query: &Query, today: Date) -> Self {
        let to = query.to.as_deref().and_then(day).unwrap_or(today);
        let from = query
            .from
            .as_deref()
            .and_then(day)
            .unwrap_or_else(|| to - Duration::days(DEFAULT_DAYS - 1));
        let mode = match query.mode.as_deref() {
            Some("friends") => Some("friends"),
            Some("all") => None,
            _ => Some("ranked"),
        };
        let by = match query.by.as_deref() {
            Some("week") => By::Week,
            Some("month") => By::Month,
            Some("season") => By::Season,
            _ => By::Day,
        };
        Self {
            from: from.min(to),
            to: from.max(to),
            mode,
            by,
        }
    }

    /// The first instant of the span and the first after it.
    fn bounds(&self) -> (OffsetDateTime, OffsetDateTime) {
        let start = self.from.with_time(Time::MIDNIGHT).assume_utc();
        let end = self.to.with_time(Time::MIDNIGHT).assume_utc() + Duration::days(1);
        (start, end)
    }
}

/// `2026-12-04`, a day of [`YEARS`].
fn day(text: &str) -> Option<Date> {
    let mut parts = text.splitn(3, '-');
    let year: i32 = parts.next()?.parse().ok()?;
    let month: u8 = parts.next()?.parse().ok()?;
    let day: u8 = parts.next()?.parse().ok()?;
    if !YEARS.contains(&year) || text.len() != 10 {
        return None;
    }
    Date::from_calendar_date(year, Month::try_from(month).ok()?, day).ok()
}

/// The first day of the period of `by` that `date` lies in, and its last.
fn period(by: By, date: Date) -> (Date, Date) {
    match by {
        By::Day => (date, date),
        By::Week => {
            let first = date - Duration::days(date.weekday().number_days_from_monday().into());
            (first, first + Duration::days(6))
        }
        By::Month => {
            let first = date.replace_day(1).expect("every month has a first day");
            let last = first
                .replace_day(date.month().length(date.year()))
                .expect("a month's length is a day of it");
            (first, last)
        }
        By::Season => {
            let first = season::first_day(SEASON, date);
            (first, season::last_day(SEASON, first))
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Stats {
    /// The span shown, its days as `2026-12-04`.
    from: String,
    to: String,
    /// `ranked`, `friends` or `all`.
    mode: &'static str,
    by: By,
    /// For the page's shortcuts: today (UTC), the season it lies in and the
    /// one before, and the first day with stats.
    today: String,
    season: Days,
    previous_season: Days,
    first_day: Option<String>,
    /// Whether the server keeps replays (REPLAYS), the only source of stats,
    /// and how many kept replays it has yet to read.
    keeps_replays: bool,
    pending: i64,
    totals: Totals,
    /// Ranked and friends, whatever `mode` shows: their sets and games.
    played: [Played; 2],
    periods: Vec<Period>,
    captains: Vec<Captain>,
    sidekicks: Vec<Sidekick>,
    stadiums: Vec<Stadium>,
}

#[derive(Debug, Serialize)]
struct Days {
    first: String,
    last: String,
}

/// The span's games. Sums: the page divides.
#[derive(Debug, Default, PartialEq, Serialize)]
struct Totals {
    /// Games with stats that ended normally, and those cut short.
    games: i64,
    cut_short: i64,
    /// Games the matches' reports name in the span, with stats or not.
    reported: i64,
    /// WFC profiles that played a game with stats.
    profiles: usize,
    /// Of the games that ended normally: those won to 0, the biggest win
    /// (by goals between the teams, then the most goals) and how many ended
    /// so, both teams' goals, and the seconds of play.
    shutouts: i64,
    biggest_win: Option<Score>,
    goals: i64,
    seconds: i64,
    /// The CSVs' rows: a row per character of each game, and the moments.
    rows: i64,
    moments: i64,
}

/// A mode's sets begun in the span that played a game, and those games
/// and their seconds of play, as the match reports say: every reported
/// game counts, with stats or not.
#[derive(Debug, Default, PartialEq, Serialize)]
struct Played {
    mode: &'static str,
    sets: i64,
    games: i64,
    seconds: i64,
}

#[derive(Debug, Default, PartialEq, Serialize)]
struct Period {
    first: String,
    last: String,
    games: i64,
    cut_short: i64,
    shutouts: i64,
    profiles: usize,
    goals: i64,
    seconds: i64,
}

/// A captain's teams: their results (and how many they won to 0 or lost
/// without a goal), goals and shots (the whole team's) and the goals the
/// captain scored.
#[derive(Debug, PartialEq, Serialize)]
struct Captain {
    captain: String,
    teams: i64,
    wins: i64,
    draws: i64,
    losses: i64,
    shutouts: i64,
    shut_out: i64,
    goals_for: i64,
    goals_against: i64,
    shots: i64,
    captain_goals: i64,
    /// Balls of the captain's Mega Strikes, and those that went in.
    mega_strike_balls: i64,
    mega_strike_goals: i64,
}

/// A sidekick: how often picked (twice in a team counts twice), the teams
/// with it and their wins, and what it did.
#[derive(Debug, PartialEq, Serialize)]
struct Sidekick {
    sidekick: String,
    picks: i64,
    teams: i64,
    wins: i64,
    goals: i64,
    shots: i64,
    skillshots: i64,
    hits: i64,
    steals: i64,
}

#[derive(Debug, PartialEq, Serialize)]
struct Stadium {
    stadium: String,
    games: i64,
    goals: i64,
    seconds: i64,
}

/// A final score, the winner's goals first, and how many games ended so.
#[derive(Debug, Default, PartialEq, Serialize)]
struct Score {
    winner: i32,
    loser: i32,
    games: i64,
}

pub async fn read(pool: &PgPool, query: &Query, keeps_replays: bool) -> Result<Stats, sqlx::Error> {
    read_on(pool, query, keeps_replays, OffsetDateTime::now_utc().date()).await
}

async fn read_on(
    pool: &PgPool,
    query: &Query,
    keeps_replays: bool,
    today: Date,
) -> Result<Stats, sqlx::Error> {
    let span = Span::new(query, today);
    let (start, end) = span.bounds();
    let mode = span.mode;
    let mut conn = pool.acquire().await?;

    // Each day's games, from their captains' rows: one per team.
    let days = sqlx::query!(
        r#"SELECT (played_at AT TIME ZONE 'UTC')::date AS "day!",
                  count(*) FILTER (WHERE side = 'home' AND ending = 'normal') AS "games!",
                  count(*) FILTER (WHERE side = 'home' AND ending IS DISTINCT FROM 'normal')
                      AS "cut_short!",
                  count(*) FILTER (WHERE side = 'home' AND ending = 'normal' AND result <> 'draw'
                                   AND least(team_goals, opponent_goals) = 0) AS "shutouts!",
                  coalesce(sum(team_goals) FILTER (WHERE ending = 'normal'), 0) AS "goals!",
                  coalesce(sum(seconds) FILTER (WHERE side = 'home' AND ending = 'normal'), 0)
                      AS "seconds!",
                  array_remove(array_agg(DISTINCT profile_id), NULL) AS "profiles!"
           FROM game_stats
           WHERE slot = 0 AND played_at >= $1 AND played_at < $2
                 AND ($3::text IS NULL OR mode = $3)
           GROUP BY 1 ORDER BY 1"#,
        start,
        end,
        mode,
    )
    .fetch_all(&mut *conn)
    .await?;

    let mut totals = Totals::default();
    let mut everyone = BTreeSet::new();
    let mut periods: BTreeMap<Date, (Date, Period, BTreeSet<i32>)> = BTreeMap::new();
    for row in days {
        totals.games += row.games;
        totals.cut_short += row.cut_short;
        totals.shutouts += row.shutouts;
        totals.goals += row.goals;
        totals.seconds += row.seconds;
        everyone.extend(row.profiles.iter().copied());
        let (first, last) = period(span.by, row.day);
        let (_, sums, profiles) = periods.entry(first).or_insert_with(|| {
            (
                last,
                Period {
                    first: first.to_string(),
                    last: last.to_string(),
                    ..Period::default()
                },
                BTreeSet::new(),
            )
        });
        sums.games += row.games;
        sums.cut_short += row.cut_short;
        sums.shutouts += row.shutouts;
        sums.goals += row.goals;
        sums.seconds += row.seconds;
        profiles.extend(row.profiles);
    }
    totals.profiles = everyone.len();
    // Newest first.
    let periods = periods
        .into_values()
        .rev()
        .map(|(_, mut period, profiles)| {
            period.profiles = profiles.len();
            period
        })
        .collect();

    let counts = sqlx::query!(
        r#"SELECT (SELECT count(*) FROM game_stats
                   WHERE played_at >= $1 AND played_at < $2 AND ($3::text IS NULL OR mode = $3))
                      AS "rows!",
                  (SELECT count(*) FROM (
                       SELECT DISTINCT g.match_id, g.number
                       FROM online_match_games g JOIN online_matches m ON m.match_id = g.match_id
                       WHERE g.reported_at >= $1 AND g.reported_at < $2
                             AND ($3::text IS NULL OR m.mode = $3)) reported) AS "reported!",
                  (SELECT count(*) FROM game_moments
                   WHERE played_at >= $1 AND played_at < $2 AND ($3::text IS NULL OR mode = $3))
                      AS "moments!",
                  (SELECT count(*) FROM replays WHERE file IS NOT NULL AND stats_read_at IS NULL)
                      AS "pending!",
                  (SELECT min(played_at) FROM game_stats) AS first_played"#,
        start,
        end,
        mode,
    )
    .fetch_one(&mut *conn)
    .await?;
    totals.rows = counts.rows;
    totals.moments = counts.moments;
    totals.reported = counts.reported;

    // Both modes: each set's games once, though both its sides report them.
    let mut played = ["ranked", "friends"].map(|mode| Played {
        mode,
        ..Played::default()
    });
    let modes = sqlx::query!(
        r#"SELECT m.mode AS "mode!",
                  count(DISTINCT m.match_id) AS "sets!",
                  count(*) AS "games!",
                  sum(g.seconds) AS "seconds!"
           FROM online_matches m
           CROSS JOIN LATERAL (SELECT number, max(seconds) AS seconds
                               FROM online_match_games
                               WHERE match_id = m.match_id GROUP BY number) g
           WHERE m.started_at >= $1 AND m.started_at < $2
           GROUP BY m.mode"#,
        start,
        end,
    )
    .fetch_all(&mut *conn)
    .await?;
    for row in modes {
        if let Some(mode) = played.iter_mut().find(|played| played.mode == row.mode) {
            mode.sets = row.sets;
            mode.games = row.games;
            mode.seconds = row.seconds;
        }
    }

    // Each team once (its five rows summed), then by captain.
    let captains = sqlx::query_as!(
        Captain,
        r#"SELECT captain AS "captain!",
                  count(*) AS "teams!",
                  count(*) FILTER (WHERE result = 'win') AS "wins!",
                  count(*) FILTER (WHERE result = 'draw') AS "draws!",
                  count(*) FILTER (WHERE result = 'loss') AS "losses!",
                  count(*) FILTER (WHERE result = 'win' AND opponent_goals = 0) AS "shutouts!",
                  count(*) FILTER (WHERE result = 'loss' AND team_goals = 0) AS "shut_out!",
                  sum(team_goals) AS "goals_for!",
                  sum(opponent_goals) AS "goals_against!",
                  sum(shots)::bigint AS "shots!",
                  sum(captain_goals)::bigint AS "captain_goals!",
                  sum(mega_strike_balls)::bigint AS "mega_strike_balls!",
                  sum(mega_strike_goals)::bigint AS "mega_strike_goals!"
           FROM (SELECT min(captain) AS captain, min(result) AS result,
                        min(team_goals) AS team_goals, min(opponent_goals) AS opponent_goals,
                        sum(low_charge_shots + medium_charge_shots + high_charge_shots
                            + skillshots) AS shots,
                        coalesce(sum(goals_for) FILTER (WHERE slot = 0), 0) AS captain_goals,
                        coalesce(sum(mega_strikes) FILTER (WHERE slot = 0), 0)
                            AS mega_strike_balls,
                        coalesce(sum(mega_strike_goals) FILTER (WHERE slot = 0), 0)
                            AS mega_strike_goals
                 FROM game_stats
                 WHERE ending = 'normal' AND played_at >= $1 AND played_at < $2
                       AND ($3::text IS NULL OR mode = $3)
                 GROUP BY match_id, game, side) teams
           GROUP BY captain ORDER BY 2 DESC, 1"#,
        start,
        end,
        mode,
    )
    .fetch_all(&mut *conn)
    .await?;

    let sidekicks = sqlx::query_as!(
        Sidekick,
        r#"SELECT character AS "sidekick!",
                  count(*) AS "picks!",
                  count(DISTINCT (match_id, game, side)) AS "teams!",
                  count(DISTINCT (match_id, game, side)) FILTER (WHERE result = 'win') AS "wins!",
                  sum(goals_for) AS "goals!",
                  sum(low_charge_shots + medium_charge_shots + high_charge_shots + skillshots)
                      AS "shots!",
                  sum(skillshots) AS "skillshots!",
                  sum(hits) AS "hits!",
                  sum(steals) AS "steals!"
           FROM game_stats
           WHERE role = 'sidekick' AND ending = 'normal' AND played_at >= $1 AND played_at < $2
                 AND ($3::text IS NULL OR mode = $3)
           GROUP BY character ORDER BY 2 DESC, 1"#,
        start,
        end,
        mode,
    )
    .fetch_all(&mut *conn)
    .await?;

    let stadiums = sqlx::query_as!(
        Stadium,
        r#"SELECT stadium AS "stadium!",
                  count(*) AS "games!",
                  sum(team_goals + opponent_goals) AS "goals!",
                  sum(seconds) AS "seconds!"
           FROM game_stats
           WHERE slot = 0 AND side = 'home' AND ending = 'normal'
                 AND played_at >= $1 AND played_at < $2 AND ($3::text IS NULL OR mode = $3)
           GROUP BY stadium ORDER BY 2 DESC, 1"#,
        start,
        end,
        mode,
    )
    .fetch_all(&mut *conn)
    .await?;

    totals.biggest_win = sqlx::query_as!(
        Score,
        r#"SELECT greatest(team_goals, opponent_goals) AS "winner!",
                  least(team_goals, opponent_goals) AS "loser!",
                  count(*) AS "games!"
           FROM game_stats
           WHERE slot = 0 AND side = 'home' AND ending = 'normal' AND result <> 'draw'
                 AND played_at >= $1 AND played_at < $2 AND ($3::text IS NULL OR mode = $3)
           GROUP BY 1, 2
           ORDER BY greatest(team_goals, opponent_goals) - least(team_goals, opponent_goals) DESC,
                    1 DESC
           LIMIT 1"#,
        start,
        end,
        mode,
    )
    .fetch_optional(&mut *conn)
    .await?;

    let first = season::first_day(SEASON, today);
    let previous = season::first_day(SEASON, first.previous_day().unwrap_or(first));
    Ok(Stats {
        from: span.from.to_string(),
        to: span.to.to_string(),
        mode: mode.unwrap_or("all"),
        by: span.by,
        today: today.to_string(),
        season: Days {
            first: first.to_string(),
            last: season::last_day(SEASON, first).to_string(),
        },
        previous_season: Days {
            first: previous.to_string(),
            last: season::last_day(SEASON, previous).to_string(),
        },
        first_day: counts
            .first_played
            .map(|at| at.to_offset(time::UtcOffset::UTC).date().to_string()),
        keeps_replays,
        pending: counts.pending,
        totals,
        played,
        periods,
        captains,
        sidekicks,
        stadiums,
    })
}

/// What a CSV of the Stats page holds.
#[derive(Clone, Copy, Debug)]
pub enum Table {
    /// `game_stats`: a row per character of each game.
    Games,
    /// `game_moments`: a row per moment.
    Moments,
}

impl Table {
    pub fn name(self) -> &'static str {
        match self {
            Table::Games => "stats",
            Table::Moments => "moments",
        }
    }
}

/// The span's rows of `table` as CSV, oldest first, a header first: every
/// column, then the names of the row's player (their Recharged player, else
/// none) and the opponent's, and for the games their Miis. Streamed as the
/// database writes it.
pub async fn csv(pool: &PgPool, query: &Query, table: Table) -> Response {
    let span = Span::new(query, OffsetDateTime::now_utc().date());
    // COPY takes no parameters: the span's bounds and mode are written in,
    // from a parsed day and a fixed list only.
    let mode = span
        .mode
        .map(|mode| format!("AND s.mode = '{mode}'"))
        .unwrap_or_default();
    let (from, to) = (midnight(span.from), midnight(span.to + Duration::days(1)));
    let statement = match table {
        Table::Games => format!(
            "COPY (SELECT s.*, p.display_name AS player, os.mii,
                          op.display_name AS opponent_player, oos.mii AS opponent_mii
                   FROM game_stats s
                   LEFT JOIN player_wfc_profiles pw ON pw.profile_id = s.profile_id
                   LEFT JOIN players p ON p.player_id = pw.player_id
                   LEFT JOIN online_match_sides os ON os.match_id = s.match_id AND os.side = s.side
                   LEFT JOIN player_wfc_profiles opw ON opw.profile_id = s.opponent_profile_id
                   LEFT JOIN players op ON op.player_id = opw.player_id
                   LEFT JOIN online_match_sides oos
                       ON oos.match_id = s.match_id AND oos.side <> s.side
                   WHERE s.played_at >= '{from}' AND s.played_at < '{to}' {mode}
                   ORDER BY s.played_at, s.match_id, s.game, s.side DESC, s.slot)
             TO STDOUT WITH (FORMAT csv, HEADER)"
        ),
        Table::Moments => format!(
            "COPY (SELECT s.*, p.display_name AS player, op.display_name AS opponent_player
                   FROM game_moments s
                   LEFT JOIN player_wfc_profiles pw ON pw.profile_id = s.profile_id
                   LEFT JOIN players p ON p.player_id = pw.player_id
                   LEFT JOIN player_wfc_profiles opw ON opw.profile_id = s.opponent_profile_id
                   LEFT JOIN players op ON op.player_id = opw.player_id
                   WHERE s.played_at >= '{from}' AND s.played_at < '{to}' {mode}
                   ORDER BY s.played_at, s.match_id, s.game, s.moment)
             TO STDOUT WITH (FORMAT csv, HEADER)"
        ),
    };
    let rows = match copy_out(pool, statement).await {
        Ok(rows) => rows,
        Err(error) => {
            warn!(target: "admin", %error, csv = table.name(), "stats CSV failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let name = format!(
        "recharged-{}-{}-to-{}-{}.csv",
        table.name(),
        span.from,
        span.to,
        span.mode.unwrap_or("all")
    );
    (
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!(r#"attachment; filename="{name}""#),
            ),
        ],
        Body::from_stream(rows.inspect_err(move |error| {
            warn!(target: "admin", %error, csv = table.name(), "stats CSV cut short");
        })),
    )
        .into_response()
}

/// The rows of `statement`, a `COPY ... TO STDOUT`, as the database writes
/// them. A download given up on leaves the rest unread, where the
/// connection's next query would look for its answer: so the connection is
/// closed with the download instead of going back to `pool`, which also ends
/// the COPY.
async fn copy_out(
    pool: &PgPool,
    statement: String,
) -> sqlx::Result<impl Stream<Item = sqlx::Result<Bytes>> + use<>> {
    let mut conn = pool.acquire().await?;
    conn.close_on_drop();
    let (opened, open) = oneshot::channel();
    let (sender, receiver) = mpsc::channel(ROWS_AHEAD);
    // The rows borrow the connection: a task holds both.
    tokio::spawn(async move {
        let mut rows = match conn.copy_out_raw(&statement).await {
            Ok(rows) => rows,
            Err(error) => {
                let _ = opened.send(Err(error));
                return;
            }
        };
        let _ = opened.send(Ok(()));
        loop {
            let row = tokio::select! {
                row = rows.next() => row,
                () = sender.closed() => None,
            };
            let Some(row) = row else { break };
            if sender.send(row).await.is_err() {
                break;
            }
        }
    });
    open.await.map_err(|_| sqlx::Error::WorkerCrashed)??;
    Ok(stream::unfold(receiver, |mut receiver| async move {
        let row = receiver.recv().await?;
        Some((row, receiver))
    }))
}

/// `2026-12-04 00:00:00+00`, the start of a day of [`YEARS`], for SQL.
fn midnight(day: Date) -> String {
    format!("{day} 00:00:00+00")
}

#[cfg(test)]
mod tests {
    use axum::{
        body::to_bytes,
        http::{Request, header},
    };
    use sqlx::postgres::PgPoolOptions;
    use tower::ServiceExt;

    use super::*;
    use crate::{
        admin::{Config, matches::tests::Games},
        game_stats::{self, ReplayStats, tests::sample},
    };

    fn date(year: i32, month: u8, day: u8) -> Date {
        Date::from_calendar_date(year, Month::try_from(month).unwrap(), day).unwrap()
    }

    fn query(from: &str, to: &str, mode: &str, by: &str) -> Query {
        Query {
            from: Some(from.into()),
            to: Some(to.into()),
            mode: Some(mode.into()),
            by: Some(by.into()),
        }
    }

    #[test]
    fn a_span_is_read_from_its_query_or_is_the_last_30_days_of_ranked() {
        let today = date(2026, 12, 4);
        assert_eq!(
            Span::new(&Query::default(), today),
            Span {
                from: date(2026, 11, 5),
                to: today,
                mode: Some("ranked"),
                by: By::Day,
            }
        );
        // Backwards: turned round.
        assert_eq!(
            Span::new(&query("2026-12-01", "2026-11-20", "all", "season"), today),
            Span {
                from: date(2026, 11, 20),
                to: date(2026, 12, 1),
                mode: None,
                by: By::Season,
            }
        );
        // Not days, not modes: the defaults, so nothing reaches the SQL.
        for bad in [
            "2026-13-01",
            "2026-12-4",
            "1999-12-01",
            "2026-12-01' OR 1=1",
            "",
        ] {
            let span = Span::new(&query(bad, bad, "friends'", "year"), today);
            assert_eq!((span.from, span.to), (date(2026, 11, 5), today), "{bad}");
            assert_eq!((span.mode, span.by), (Some("ranked"), By::Day));
        }
        let span = Span::new(&query("2026-11-30", "2026-11-30", "friends", "week"), today);
        assert_eq!(span.mode, Some("friends"));
        let (start, end) = span.bounds();
        assert_eq!(
            (start.to_string(), end.to_string()),
            (
                "2026-11-30 0:00:00.0 +00:00:00".to_owned(),
                "2026-12-01 0:00:00.0 +00:00:00".to_owned()
            )
        );
        assert_eq!(midnight(span.from), "2026-11-30 00:00:00+00");
    }

    #[test]
    fn periods_are_days_weeks_from_monday_months_and_seasons() {
        let thursday = date(2026, 12, 3);
        assert_eq!(period(By::Day, thursday), (thursday, thursday));
        assert_eq!(
            period(By::Week, thursday),
            (date(2026, 11, 30), date(2026, 12, 6))
        );
        assert_eq!(
            period(By::Month, date(2028, 2, 10)),
            (date(2028, 2, 1), date(2028, 2, 29))
        );
        assert_eq!(
            period(By::Season, thursday),
            (date(2026, 12, 3), date(2026, 12, 9))
        );
        assert_eq!(
            period(By::Season, date(2026, 12, 31)),
            (date(2026, 12, 24), date(2026, 12, 31))
        );
    }

    /// A ranked match of Anosch (home) and Sam whose games `games` have
    /// stats, their replays received `at`: Mario against Luigi as in
    /// [`sample`], `score` each.
    async fn played(
        games: &Games,
        series: i64,
        numbers: &[(i32, [i32; 2], &str)],
        at: &str,
    ) -> i64 {
        let home = games.report(games.anosch, series, "home", "start");
        let away = games.report(games.sam, series + 1, "away", "start");
        let match_id = games.send(&home).await;
        games.send(&away).await;
        for &(number, score, ending) in numbers {
            for report in [&home, &away] {
                let mut report = Games::game(report.clone(), number, score[0], score[1]);
                report["game"]["ending"] = ending.into();
                games.send(&report).await;
            }
            sqlx::query(
                "UPDATE online_match_games SET reported_at = $3::timestamptz
                 WHERE match_id = $1 AND number = $2",
            )
            .bind(match_id)
            .bind(number)
            .bind(at)
            .execute(&games.pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO replays (match_id, game, side, file, received_at)
                 VALUES ($1, $2, 'home', 'x.msc', $3::timestamptz)",
            )
            .bind(match_id)
            .bind(number)
            .bind(at)
            .execute(&games.pool)
            .await
            .unwrap();
            let stats = ReplayStats { score, ..sample() };
            game_stats::store(&games.pool, match_id, number, Some(&stats))
                .await
                .unwrap();
        }
        match_id
    }

    #[sqlx::test]
    async fn the_page_sums_the_span_s_games(pool: PgPool) {
        let games = Games::new(pool.clone()).await;
        played(
            &games,
            10,
            &[(1, [3, 10], "normal"), (2, [4, 4], "normal")],
            "2026-12-01 20:00:00+00",
        )
        .await;
        played(
            &games,
            20,
            &[(1, [1, 0], "normal"), (2, [0, 0], "disconnect")],
            "2026-12-03 09:00:00+00",
        )
        .await;
        // Outside the span: before it, and on the day after.
        played(
            &games,
            30,
            &[(1, [9, 9], "normal")],
            "2026-11-29 23:59:59+00",
        )
        .await;
        played(
            &games,
            40,
            &[(1, [9, 9], "normal")],
            "2026-12-05 00:00:00+00",
        )
        .await;
        sqlx::query("UPDATE replays SET stats_read_at = NULL WHERE game = 2 AND file IS NOT NULL")
            .execute(&pool)
            .await
            .unwrap();

        let stats = read_on(
            &pool,
            &query("2026-11-30", "2026-12-04", "ranked", "week"),
            true,
            date(2026, 12, 4),
        )
        .await
        .unwrap();
        assert_eq!(
            stats.totals,
            Totals {
                games: 3,
                cut_short: 1,
                reported: 4,
                profiles: 2,
                shutouts: 1,
                biggest_win: Some(Score {
                    winner: 10,
                    loser: 3,
                    games: 1,
                }),
                goals: 3 + 10 + 4 + 4 + 1,
                seconds: 3 * 220,
                rows: 40,
                moments: 12,
            }
        );
        assert_eq!(stats.pending, 2);
        assert_eq!(stats.first_day.as_deref(), Some("2026-11-29"));
        assert_eq!(
            (stats.season.first.as_str(), stats.season.last.as_str()),
            ("2026-12-03", "2026-12-09")
        );
        assert_eq!(
            (
                stats.previous_season.first.as_str(),
                stats.previous_season.last.as_str()
            ),
            ("2026-11-26", "2026-12-02")
        );
        assert_eq!(
            stats.periods,
            [Period {
                first: "2026-11-30".into(),
                last: "2026-12-06".into(),
                games: 3,
                cut_short: 1,
                shutouts: 1,
                profiles: 2,
                goals: 22,
                seconds: 660,
            }]
        );
        let by_day = read_on(
            &pool,
            &query("2026-11-30", "2026-12-04", "ranked", "day"),
            true,
            date(2026, 12, 4),
        )
        .await
        .unwrap();
        let days: Vec<_> = by_day
            .periods
            .iter()
            .map(|period| (period.first.as_str(), period.games, period.cut_short))
            .collect();
        assert_eq!(days, [("2026-12-03", 1, 1), ("2026-12-01", 2, 0)]);

        // Mario lost one, drew one, won one; Luigi the other way round.
        assert_eq!(
            stats.captains,
            [
                Captain {
                    captain: "luigi".into(),
                    teams: 3,
                    wins: 1,
                    draws: 1,
                    losses: 1,
                    shutouts: 0,
                    shut_out: 1,
                    goals_for: 14,
                    goals_against: 8,
                    shots: 0,
                    captain_goals: 0,
                    mega_strike_balls: 3,
                    mega_strike_goals: 0,
                },
                Captain {
                    captain: "mario".into(),
                    teams: 3,
                    wins: 1,
                    draws: 1,
                    losses: 1,
                    shutouts: 1,
                    shut_out: 0,
                    goals_for: 8,
                    goals_against: 14,
                    shots: 3 * (7 + 2),
                    captain_goals: 0,
                    mega_strike_balls: 0,
                    mega_strike_goals: 0,
                },
            ]
        );
        // Boo twice in Luigi's team: two picks, one team.
        let boo = stats
            .sidekicks
            .iter()
            .find(|sidekick| sidekick.sidekick == "boo")
            .unwrap();
        assert_eq!((boo.picks, boo.teams, boo.wins), (6, 3, 1));
        let hammer_bro = stats
            .sidekicks
            .iter()
            .find(|sidekick| sidekick.sidekick == "hammer_bro")
            .unwrap();
        assert_eq!(
            (hammer_bro.picks, hammer_bro.skillshots, hammer_bro.shots),
            (3, 6, 6)
        );
        assert_eq!(
            stats.stadiums,
            [Stadium {
                stadium: "bowser_stadium".into(),
                games: 3,
                goals: 22,
                seconds: 660,
            }]
        );

        // Friends: none.
        let friends = read_on(
            &pool,
            &query("2026-11-30", "2026-12-04", "friends", "day"),
            true,
            date(2026, 12, 4),
        )
        .await
        .unwrap();
        assert_eq!(friends.totals.games, 0);
        assert!(friends.captains.is_empty() && friends.periods.is_empty());
    }

    #[sqlx::test]
    async fn the_biggest_win_is_the_most_goals_apart(pool: PgPool) {
        let games = Games::new(pool.clone()).await;
        let at = "2026-12-01 20:00:00+00";
        played(
            &games,
            10,
            &[(1, [10, 8], "normal"), (2, [0, 6], "normal")],
            at,
        )
        .await;
        played(
            &games,
            20,
            &[(1, [3, 8], "normal"), (2, [9, 9], "normal")],
            at,
        )
        .await;
        let stats = read_on(&pool, &Query::default(), true, date(2026, 12, 4))
            .await
            .unwrap();
        assert_eq!(
            stats.totals.biggest_win,
            Some(Score {
                winner: 6,
                loser: 0,
                games: 1,
            })
        );
        assert_eq!(stats.totals.shutouts, 1);
    }

    /// A set of Anosch (home) and Sam in `mode`, begun `at`, whose games
    /// both sides report: `seconds` each, as the home side saw it (the
    /// away side saw 10 seconds fewer).
    async fn set(games: &Games, series: i64, mode: &str, seconds: &[i64], at: &str) {
        let mut home = games.report(games.anosch, series, "home", "start");
        let mut away = games.report(games.sam, series + 1, "away", "start");
        for report in [&mut home, &mut away] {
            report["mode"] = mode.into();
            report["best_of"] = 5.into();
        }
        let match_id = games.send(&home).await;
        games.send(&away).await;
        for (number, &length) in (1..).zip(seconds) {
            for (report, length) in [(&home, length), (&away, length - 10)] {
                let mut report = Games::game(report.clone(), number, 1, 0);
                report["game"]["seconds"] = length.into();
                games.send(&report).await;
            }
        }
        sqlx::query("UPDATE online_matches SET started_at = $2::timestamptz WHERE match_id = $1")
            .bind(match_id)
            .bind(at)
            .execute(&games.pool)
            .await
            .unwrap();
    }

    #[sqlx::test]
    async fn ranked_and_friends_count_their_sets_and_games(pool: PgPool) {
        let games = Games::new(pool.clone()).await;
        let at = "2026-12-02 20:00:00+00";
        set(&games, 10, "ranked", &[180], at).await;
        set(&games, 20, "ranked", &[180, 200], at).await;
        set(&games, 30, "friends", &[180, 190, 300], at).await;
        // No game played, and begun before the span: not counted.
        set(&games, 40, "friends", &[], at).await;
        set(&games, 50, "friends", &[180], "2026-11-29 23:59:59+00").await;

        // Whatever the mode shown, and with no game stats.
        for mode in ["ranked", "friends", "all"] {
            let stats = read_on(
                &pool,
                &query("2026-11-30", "2026-12-04", mode, "day"),
                true,
                date(2026, 12, 4),
            )
            .await
            .unwrap();
            assert_eq!(
                stats.played,
                [
                    Played {
                        mode: "ranked",
                        sets: 2,
                        games: 3,
                        seconds: 180 + 180 + 200,
                    },
                    Played {
                        mode: "friends",
                        sets: 1,
                        games: 3,
                        seconds: 180 + 190 + 300,
                    },
                ]
            );
            assert_eq!(stats.totals.games, 0);
        }
        let empty = read_on(
            &pool,
            &query("2026-12-03", "2026-12-04", "ranked", "day"),
            true,
            date(2026, 12, 4),
        )
        .await
        .unwrap();
        assert_eq!(empty.played.map(|mode| mode.sets), [0, 0]);
    }

    /// The dashboard's next read gets its own answer, not a leftover row.
    #[sqlx::test]
    async fn a_csv_given_up_on_leaves_the_pages_a_connection_that_works(pool: PgPool) {
        // One connection, so the next read cannot get another.
        let one = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(pool.connect_options().as_ref().clone())
            .await
            .unwrap();
        for _ in 0..3 {
            let response = csv(&one, &Query::default(), Table::Moments).await;
            assert_eq!(response.status(), 200);
            let mut body = response.into_body().into_data_stream();
            let header = body.next().await.unwrap().unwrap();
            assert!(header.starts_with(b"match_id,"), "{header:?}");
            drop(body);
            let answer: i32 = sqlx::query_scalar("SELECT 1")
                .fetch_one(&one)
                .await
                .unwrap();
            assert_eq!(answer, 1);
        }
        // Refused by the database: said at once, not in the file.
        assert!(
            copy_out(&one, "COPY nothing TO STDOUT".into())
                .await
                .is_err()
        );
        one.close().await;
    }

    #[sqlx::test]
    async fn the_csv_is_the_span_s_rows_for_an_admin(pool: PgPool) {
        const TOKEN: &str = "diagnostics-0123456789abcdefghijklmnop";
        let games = Games::new(pool.clone()).await;
        let match_id = played(
            &games,
            10,
            &[(1, [3, 10], "normal")],
            "2026-12-01 20:00:00+00",
        )
        .await;
        played(
            &games,
            20,
            &[(1, [1, 0], "normal")],
            "2026-11-01 20:00:00+00",
        )
        .await;
        let mut config = Config::new(
            "http://127.0.0.1:8080",
            "client",
            "secret",
            "admin@example.com",
        )
        .unwrap();
        config.diagnostics_token = Some(TOKEN.into());
        let app = crate::App::new(pool).router(Some(config), None);
        let get = |uri: &str, token: Option<&str>| {
            let mut request = Request::get(uri);
            if let Some(token) = token {
                request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            app.clone().oneshot(request.body(Body::empty()).unwrap())
        };
        let uri = "/admin/api/stats.csv?from=2026-11-30&to=2026-12-04&mode=ranked";
        assert_eq!(get(uri, None).await.unwrap().status(), 401);

        let response = get(uri, Some(TOKEN)).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.headers()[header::CONTENT_DISPOSITION],
            r#"attachment; filename="recharged-stats-2026-11-30-to-2026-12-04-ranked.csv""#
        );
        let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 11, "{text}");
        let columns: Vec<&str> = lines[0].split(',').collect();
        assert_eq!(
            &columns[..6],
            ["match_id", "game", "side", "slot", "role", "character"]
        );
        assert_eq!(
            &columns[columns.len() - 4..],
            ["player", "mii", "opponent_player", "opponent_mii"]
        );
        let first: Vec<&str> = lines[1].split(',').collect();
        assert_eq!(
            &first[..6],
            [
                match_id.to_string().as_str(),
                "1",
                "home",
                "0",
                "captain",
                "mario"
            ]
        );
        assert_eq!(&first[first.len() - 4..], ["", "Anosch", "", "Sam"]);
        assert!(lines[10].starts_with(&format!("{match_id},1,away,4,goalie,kritter,")));

        // The moments: the game's three, a row each.
        let uri = "/admin/api/moments.csv?from=2026-11-30&to=2026-12-04&mode=ranked";
        assert_eq!(get(uri, None).await.unwrap().status(), 401);
        let response = get(uri, Some(TOKEN)).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.headers()[header::CONTENT_DISPOSITION],
            r#"attachment; filename="recharged-moments-2026-11-30-to-2026-12-04-ranked.csv""#
        );
        let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].starts_with("match_id,game,moment,played_at,mode,stadium,side,slot,"));
        assert!(lines[0].ends_with(",player,opponent_player"));
        assert!(lines[2].contains(",away,0,captain,luigi,"), "{}", lines[2]);

        // A day's span with nothing in it: the header alone.
        let response = get(
            "/admin/api/stats.csv?from=2026-12-02&to=2026-12-02",
            Some(TOKEN),
        )
        .await
        .unwrap();
        let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&body).lines().count(), 1);
    }
}
