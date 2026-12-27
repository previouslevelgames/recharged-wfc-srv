//! Where reports go (docs/reports.md, "Pairing" and "States"). A game's
//! series is its side of a match: the first report of the series opens the
//! side, in the match the other game opened or in a new one. After every
//! report, and once nobody plays it any longer, the match's state is worked
//! out again from both sides.

use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};

use sqlx::{PgConnection, PgPool};
use time::OffsetDateTime;
use tokio::time::MissedTickBehavior;
use tracing::{info, warn};

use super::{
    outcome::{self, Reporter, View},
    report::{Event, Report, SYNC_CHECKS, Side, SyncError, Teams},
};

/// A refusal's problem at most, in characters: a parser's message can quote
/// the body.
const MAX_PROBLEM: usize = 200;
/// How long the opponent's game may still ask about a forfeit against it.
pub const FORFEIT_ASKED_SECS: i32 = 180;

/// What became of a report.
#[derive(Debug, PartialEq)]
pub struct Recorded {
    pub match_id: i64,
    pub side: Side,
    /// The same report came before: nothing changed.
    pub repeated: bool,
    /// The match's state after it.
    pub state: String,
}

/// Stores `report`; `body` is its JSON as it came, for the match's timeline.
/// `number` is the match's when its games told that it comes
/// ([`super::coming`]).
pub async fn record(
    pool: &PgPool,
    report: &Report,
    body: &str,
    number: Option<i64>,
) -> Result<Recorded, sqlx::Error> {
    let mut tx = pool.begin().await?;
    lock(&mut tx).await?;
    settle_idle_in(&mut tx).await?;

    let (match_id, side) = match find_side(&mut tx, report).await? {
        Some(found) => found,
        None => open_side(&mut tx, report, number).await?,
    };
    if let Event::Score(live) = &report.event {
        // The goals so far of the game being played; a game whose own report
        // came is over, its score no news. Not in the timeline: a game tells
        // every goal.
        sqlx::query!(
            "UPDATE online_match_sides
             SET live_game = $3, live_home = $4, live_away = $5, live_at = now(),
                 last_report_at = now()
             WHERE match_id = $1 AND side = $2
               AND NOT EXISTS (SELECT 1 FROM online_match_games played
                               WHERE played.match_id = $1 AND played.side = $2
                                 AND played.number >= $3)",
            match_id,
            side.as_str(),
            live.number,
            live.score.home,
            live.score.away,
        )
        .execute(&mut *tx)
        .await?;
        let state = settle(&mut tx, match_id, None).await?;
        tx.commit().await?;
        return Ok(Recorded {
            match_id,
            side,
            repeated: false,
            state: state.into(),
        });
    }
    let event_id = sqlx::query_scalar!(
        "INSERT INTO online_match_events (match_id, side, event, game, body)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT DO NOTHING
         RETURNING event_id",
        match_id,
        side.as_str(),
        report.event.name(),
        report.event.game(),
        body,
    )
    .fetch_optional(&mut *tx)
    .await?;
    if event_id.is_none() {
        let state = sqlx::query_scalar!(
            "SELECT state FROM online_matches WHERE match_id = $1",
            match_id
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(Recorded {
            match_id,
            side,
            repeated: true,
            state,
        });
    }

    match &report.event {
        Event::Start | Event::Score(_) => {}
        Event::Game(game) => {
            // Its goals as they came end with its result.
            sqlx::query!(
                "UPDATE online_match_sides
                 SET live_game = NULL, live_home = NULL, live_away = NULL, live_at = NULL
                 WHERE match_id = $1 AND side = $2 AND live_game <= $3",
                match_id,
                side.as_str(),
                game.number,
            )
            .execute(&mut *tx)
            .await?;
            sqlx::query!(
                "INSERT INTO online_match_games
                     (match_id, side, number, home_score, away_score, home_captain, away_captain,
                      stadium, ending, seconds, sync_check, sync_frame)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
                match_id,
                side.as_str(),
                game.number,
                game.score.home,
                game.score.away,
                game.captains.home,
                game.captains.away,
                game.stadium,
                game.ending,
                game.seconds,
                game.sync.as_ref().map(|sync| sync.check),
                game.sync.as_ref().and_then(|sync| sync.frame),
            )
            .execute(&mut *tx)
            .await?;
        }
        Event::End(reason) => {
            sqlx::query!(
                "UPDATE online_match_sides
                 SET reason = $3, cause = $4, ended_at = now(),
                     forfeited_at = CASE WHEN $5 THEN now() END
                 WHERE match_id = $1 AND side = $2",
                match_id,
                side.as_str(),
                reason,
                report.cause,
                report.forfeit,
            )
            .execute(&mut *tx)
            .await?;
        }
    }
    // Sidekicks a later report knows, when the earlier ones did not; the
    // build, the operating system and the rules the last report named.
    let sidekicks = report.sidekicks.map(|names| {
        names
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>()
    });
    sqlx::query!(
        "UPDATE online_match_sides
         SET last_report_at = now(),
             home_sidekicks = CASE WHEN cardinality($3::text[]) > 0 THEN $3 ELSE home_sidekicks END,
             away_sidekicks = CASE WHEN cardinality($4::text[]) > 0 THEN $4 ELSE away_sidekicks END,
             build = coalesce($5, build),
             os = coalesce($6, os),
             rules = coalesce($7, rules)
         WHERE match_id = $1 AND side = $2",
        match_id,
        side.as_str(),
        &sidekicks.home,
        &sidekicks.away,
        report.build,
        report.os,
        report.rules,
    )
    .execute(&mut *tx)
    .await?;
    let state = settle(&mut tx, match_id, None).await?;
    tx.commit().await?;
    Ok(Recorded {
        match_id,
        side,
        repeated: false,
        state: state.into(),
    })
}

/// Notes that `profile_id`'s GPCM login ended, `how` (`logout`, `closed`,
/// `lost`, `replaced`, `banned`, or `restart`: the server restarted and the
/// game did not come back), now or `at` a time before: its sides without an
/// end that reported within 30 minutes left WFC, whatever the other side did.
/// Their reports can no longer come from that login. Returns their matches.
pub async fn left(
    pool: &PgPool,
    profile_id: i32,
    how: &str,
    at: Option<OffsetDateTime>,
) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar!(
        "UPDATE online_match_sides SET left_at = coalesce($3, now()), left_how = $2
         WHERE profile_id = $1 AND ended_at IS NULL AND left_at IS NULL
           AND last_report_at > now() - interval '30 minutes'
         RETURNING match_id",
        profile_id,
        how,
        at,
    )
    .fetch_all(pool)
    .await
}

/// `profile_id`'s game came back to its GPCM login after its connection broke
/// off: the sides [`left`] then noted did not leave.
pub async fn back(pool: &PgPool, profile_id: i32) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE online_match_sides SET left_at = NULL, left_how = NULL
         WHERE profile_id = $1 AND ended_at IS NULL
           AND left_how IN ('closed', 'lost', 'restart')
           AND left_at > now() - interval '10 minutes'",
        profile_id,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Counts a refused report of `profile_id`, `kind` (`elsewhere` or
/// `invalid`), when the profile exists: its last problem and address stay.
pub async fn refused(
    pool: &PgPool,
    profile_id: i32,
    kind: &str,
    problem: &str,
    address: &str,
) -> Result<(), sqlx::Error> {
    let problem: String = problem.chars().take(MAX_PROBLEM).collect();
    sqlx::query!(
        "INSERT INTO report_refusals (profile_id, kind, problem, address)
         SELECT $1, $2, $3, $4 WHERE EXISTS (SELECT FROM profiles WHERE profile_id = $1)
         ON CONFLICT (profile_id, kind) DO UPDATE
         SET count = report_refusals.count + 1, problem = EXCLUDED.problem,
             address = EXCLUDED.address, last_at = now()",
        profile_id,
        kind,
        problem,
        address,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Settles the matches nobody plays any longer: those that heard nothing for
/// 30 minutes, and those whose every side ended or left WFC 5 minutes ago,
/// which can report no more. Finished if their games decide them, else
/// abandoned. Once a minute ([`keep_settled`]), with every report, and before
/// the pages that show matches.
pub async fn settle_idle(pool: &PgPool) -> Result<usize, sqlx::Error> {
    // Most calls find none, and then need not wait for a report.
    if idle(pool).await?.is_empty() {
        return Ok(0);
    }
    let mut tx = pool.begin().await?;
    lock(&mut tx).await?;
    let settled = settle_idle_in(&mut tx).await?;
    tx.commit().await?;
    Ok(settled)
}

/// Settles the matches nobody plays any longer ([`settle_idle`]) once a
/// minute, for as long as the server runs.
pub async fn keep_settled(pool: PgPool) -> std::io::Result<()> {
    let mut every = tokio::time::interval(Duration::from_secs(60));
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        if let Err(error) = settle_idle(&pool).await {
            warn!(target: "reports", %error, "quiet matches not settled");
        }
    }
}

/// The matches in progress nobody plays any longer, and whether each was
/// left by every side ([`Idle::Left`]).
async fn idle(executor: impl sqlx::PgExecutor<'_>) -> Result<Vec<(i64, Idle)>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT m.match_id, gone.at AS "gone_at?"
           FROM online_matches m
           LEFT JOIN LATERAL (
               SELECT max(s.left_at) AS at FROM online_match_sides s
               WHERE s.match_id = m.match_id
               HAVING bool_and(s.ended_at IS NOT NULL
                               OR coalesce(s.left_at < now() - interval '5 minutes', false))
                  AND max(s.left_at) IS NOT NULL
           ) gone ON true
           WHERE m.state = 'in_progress'
             AND (m.last_report_at < now() - interval '30 minutes'
                  OR gone.at IS NOT NULL AND m.last_report_at < now() - interval '5 minutes')"#,
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.match_id, row.gone_at.map_or(Idle::Quiet, Idle::Left)))
        .collect())
}

/// One report or settling at a time: the two games' starts come together,
/// and the second must find the match the first one opened.
async fn lock(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query!("LOCK TABLE online_matches IN SHARE ROW EXCLUSIVE MODE")
        .execute(conn)
        .await?;
    Ok(())
}

async fn settle_idle_in(conn: &mut PgConnection) -> Result<usize, sqlx::Error> {
    let idle = idle(&mut *conn).await?;
    for &(match_id, why) in &idle {
        let state = settle(conn, match_id, Some(why)).await?;
        match why {
            Idle::Quiet => {
                info!(target: "reports", match_id, state, "nothing came for 30 minutes");
            }
            Idle::Left(_) => info!(target: "reports", match_id, state, "every side left WFC"),
        }
    }
    Ok(idle.len())
}

/// The side of the report's series, if one of its reports came before.
async fn find_side(
    conn: &mut PgConnection,
    report: &Report,
) -> Result<Option<(i64, Side)>, sqlx::Error> {
    let row = sqlx::query!(
        "SELECT match_id, side FROM online_match_sides WHERE profile_id = $1 AND series = $2",
        report.profile_id,
        report.series,
    )
    .fetch_optional(conn)
    .await?;
    Ok(row.and_then(|row| Some((row.match_id, Side::parse(&row.side)?))))
}

/// Opens the report's side: in the open match whose game named this Mii as
/// its opponent and is named by this report, with the same captains, or in
/// a new match, `number` if it has one and no match has it. The other game
/// may be of another release: Recharged 1.2 plays across them.
async fn open_side(
    conn: &mut PgConnection,
    report: &Report,
    number: Option<i64>,
) -> Result<(i64, Side), sqlx::Error> {
    let side = report.side;
    let joined = sqlx::query_scalar!(
        "SELECT m.match_id FROM online_matches m
         JOIN online_match_sides first ON first.match_id = m.match_id
         WHERE m.state = 'in_progress'
           AND m.mode = $1 AND m.best_of = $2
           AND m.started_at > now() - interval '3 minutes'
           AND first.side <> $3 AND first.reason IS NULL AND first.profile_id <> $4
           AND first.opponent_mii = $5 AND first.mii = $6
           AND (first.home_captain = $7 OR first.home_captain = 'unknown' OR $7 = 'unknown')
           AND (first.away_captain = $8 OR first.away_captain = 'unknown' OR $8 = 'unknown')
           AND NOT EXISTS (SELECT 1 FROM online_match_sides taken
                           WHERE taken.match_id = m.match_id AND taken.side = $3)
         ORDER BY m.started_at DESC
         LIMIT 1",
        report.mode,
        report.best_of,
        side.as_str(),
        report.profile_id,
        report.mii,
        report.opponent_mii,
        report.captains.home,
        report.captains.away,
    )
    .fetch_optional(&mut *conn)
    .await?;
    let match_id = match joined {
        Some(match_id) => match_id,
        None => {
            let mut miis = Teams {
                home: report.opponent_mii.as_str(),
                away: report.opponent_mii.as_str(),
            };
            *miis.get_mut(side) = report.mii.as_str();
            sqlx::query_scalar!(
                "INSERT INTO online_matches
                     (match_id, release, mode, best_of, home_mii, away_mii, home_captain,
                      away_captain)
                 OVERRIDING SYSTEM VALUE
                 VALUES (coalesce(
                             (SELECT $8::bigint
                              WHERE NOT EXISTS (SELECT 1 FROM online_matches WHERE match_id = $8)),
                             nextval(pg_get_serial_sequence('online_matches', 'match_id'))),
                         $1, $2, $3, $4, $5, $6, $7)
                 RETURNING match_id",
                report.release,
                report.mode,
                report.best_of,
                miis.home,
                miis.away,
                report.captains.home,
                report.captains.away,
                number,
            )
            .fetch_one(&mut *conn)
            .await?
        }
    };
    sqlx::query!(
        "INSERT INTO online_match_sides
             (match_id, side, profile_id, series, mii, opponent_mii, home_captain, away_captain,
              release)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        match_id,
        side.as_str(),
        report.profile_id,
        report.series,
        report.mii,
        report.opponent_mii,
        report.captains.home,
        report.captains.away,
        report.release,
    )
    .execute(conn)
    .await?;
    Ok((match_id, side))
}

/// Joins the matches that one series opened, one per side: each side's
/// report alone, each naming the other's Mii, of opposite sides and the same
/// captains, mode and length, and either
/// - of two releases, opened within 3 minutes of each other: the server
///   paired only sides of one release before 1.3.6; or
/// - one opened while the other side's game still reported, with at least
///   one game both reported and every such game the same (goals, stadium,
///   captains): a side whose first reports were lost (the address check
///   before login tickets) opened its own match after the 3 minutes in which
///   [`open_side`] pairs.
///
/// The second's side, games, reports, dossiers and replays go to the first,
/// which is then worked out again. Returns the matches joined and the replay
/// files (under `REPLAY_DIR`) no longer kept: a game whose replay both kept.
pub async fn join_split(pool: &PgPool) -> Result<(usize, Vec<String>), sqlx::Error> {
    let mut tx = pool.begin().await?;
    lock(&mut tx).await?;
    let pairs = sqlx::query!(
        r#"WITH alone AS (
               SELECT s.*, m.release AS match_release, m.mode, m.best_of, m.started_at,
                      m.state, s.last_report_at AS side_last_report_at
               FROM online_match_sides s JOIN online_matches m USING (match_id)
               WHERE (SELECT count(*) FROM online_match_sides other
                      WHERE other.match_id = s.match_id) = 1)
           SELECT first.match_id AS "kept!", second.match_id AS "joined!"
           FROM alone first JOIN alone second ON second.match_id > first.match_id
           WHERE first.mode = second.mode AND first.best_of = second.best_of
             AND first.side <> second.side AND first.profile_id <> second.profile_id
             AND first.mii = second.opponent_mii AND first.opponent_mii = second.mii
             AND (first.home_captain = second.home_captain
                  OR 'unknown' IN (first.home_captain, second.home_captain))
             AND (first.away_captain = second.away_captain
                  OR 'unknown' IN (first.away_captain, second.away_captain))
             AND ((first.match_release <> second.match_release
                   AND abs(extract(epoch FROM second.started_at - first.started_at)) <= 180)
                  OR (second.started_at >= first.started_at
                      AND second.started_at < first.side_last_report_at
                      AND EXISTS (SELECT 1 FROM online_match_games a
                                  JOIN online_match_games b USING (number)
                                  WHERE a.match_id = first.match_id
                                    AND b.match_id = second.match_id)
                      AND NOT EXISTS (
                          SELECT 1 FROM online_match_games a
                          JOIN online_match_games b USING (number)
                          WHERE a.match_id = first.match_id AND b.match_id = second.match_id
                            AND (a.home_score, a.away_score, a.stadium, a.home_captain,
                                 a.away_captain)
                                IS DISTINCT FROM (b.home_score, b.away_score, b.stadium,
                                                  b.home_captain, b.away_captain))))
           ORDER BY first.match_id, second.match_id"#
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut taken = std::collections::HashSet::new();
    let mut joined = 0;
    let mut dropped = Vec::new();
    for pair in pairs {
        let (kept, other) = (pair.kept, pair.joined);
        if !taken.insert(kept) || !taken.insert(other) {
            continue;
        }
        // A game both asked for: the first's copy stays (the second's when
        // the first has none).
        sqlx::query!(
            "UPDATE replays kept SET both_sides = true FROM replays copy
             WHERE kept.match_id = $1 AND copy.match_id = $2 AND copy.game = kept.game
               AND kept.file IS NOT NULL AND copy.file IS NOT NULL",
            kept,
            other,
        )
        .execute(&mut *tx)
        .await?;
        dropped.extend(
            sqlx::query_scalar!(
                r#"DELETE FROM replays copy USING replays kept
                   WHERE copy.match_id = $2 AND kept.match_id = $1 AND kept.game = copy.game
                     AND (kept.file IS NOT NULL OR copy.file IS NULL)
                   RETURNING copy.file"#,
                kept,
                other,
            )
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .flatten(),
        );
        sqlx::query!(
            "DELETE FROM replays empty USING replays copy
             WHERE empty.match_id = $1 AND copy.match_id = $2 AND copy.game = empty.game",
            kept,
            other,
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            "UPDATE replays SET match_id = $1 WHERE match_id = $2",
            kept,
            other
        )
        .execute(&mut *tx)
        .await?;
        // Its games and reports go along (ON UPDATE CASCADE).
        sqlx::query!(
            "UPDATE online_match_sides SET match_id = $1 WHERE match_id = $2",
            kept,
            other
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            "UPDATE desync_dossiers SET match_id = $1 WHERE match_id = $2",
            kept,
            other
        )
        .execute(&mut *tx)
        .await?;
        let span = sqlx::query!(
            r#"DELETE FROM online_matches WHERE match_id = $1
               RETURNING started_at, last_report_at, state = 'in_progress' AS "playing!""#,
            other,
        )
        .fetch_one(&mut *tx)
        .await?;
        let playing = sqlx::query_scalar!(
            r#"UPDATE online_matches
               SET started_at = least(started_at, $2), last_report_at = greatest(last_report_at, $3)
               WHERE match_id = $1
               RETURNING state = 'in_progress' AS "playing!""#,
            kept,
            span.started_at,
            span.last_report_at,
        )
        .fetch_one(&mut *tx)
        .await?;
        super::dossiers::compare_waiting(&mut tx, kept).await?;
        // A match over is worked out as the idle settling did; one still
        // played as after a report.
        let state = settle(
            &mut tx,
            kept,
            (!(playing || span.playing)).then_some(Idle::Quiet),
        )
        .await?;
        info!(target: "reports", match_id = kept, joined = other, state, "split sides joined");
        joined += 1;
    }
    tx.commit().await?;
    Ok((joined, dropped))
}

/// Why a match is settled without a report.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Idle {
    /// Nothing came for 30 minutes.
    Quiet,
    /// Every side ended or left WFC, the last to leave then.
    Left(OffsetDateTime),
}

/// Works the match's state out again from its sides, and keeps it: after a
/// report, or once it is `idle`. An idle match ended with its last report;
/// when abandoned, 30 minutes later or as its last side left.
async fn settle(
    conn: &mut PgConnection,
    match_id: i64,
    idle: Option<Idle>,
) -> Result<&'static str, sqlx::Error> {
    let best_of = sqlx::query_scalar!(
        "SELECT best_of FROM online_matches WHERE match_id = $1",
        match_id
    )
    .fetch_one(&mut *conn)
    .await?;
    let sides = sides(&mut *conn, &[match_id])
        .await?
        .remove(&match_id)
        .unwrap_or_default();
    let outcome = outcome::settle(&sides, best_of, idle.is_some());
    let left_at = match idle {
        Some(Idle::Left(at)) => Some(at),
        _ => None,
    };
    // The forfeit that decided it: its profile and when its end came.
    let forfeit = outcome
        .forfeited
        .and_then(|side| sides.get(side).as_ref())
        .map(|forfeiter| (forfeiter.profile_id, forfeiter.forfeited_at));
    sqlx::query!(
        "UPDATE online_matches
         SET state = $2, winner = $3, home_wins = $4, away_wins = $5, home_mii = $6,
             away_mii = $7, home_captain = $8, away_captain = $9,
             last_report_at = CASE WHEN $10 THEN last_report_at ELSE now() END,
             ended_at = CASE WHEN $2 = 'in_progress' THEN NULL
                             WHEN $10 AND $2 = 'abandoned' AND $13::timestamptz IS NOT NULL
                             THEN GREATEST($13, last_report_at)
                             WHEN $10 AND $2 = 'abandoned' THEN last_report_at + interval '30 minutes'
                             WHEN $10 THEN last_report_at
                             ELSE coalesce(ended_at, now()) END,
             forfeited_by = $11, forfeited_at = $12
         WHERE match_id = $1",
        match_id,
        outcome.state,
        outcome.winner.map(Side::as_str),
        outcome.wins.home,
        outcome.wins.away,
        outcome.miis.home,
        outcome.miis.away,
        outcome.captains.home,
        outcome.captains.away,
        idle.is_some(),
        forfeit.map(|(profile_id, _)| profile_id),
        forfeit.and_then(|(_, at)| at),
        left_at,
    )
    .execute(conn)
    .await?;
    Ok(outcome.state)
}

/// The latest forfeit against `profile_id`, within [`FORFEIT_ASKED_SECS`]:
/// the forfeiter's Mii name, as its own game showed it, and when its end
/// came.
pub async fn forfeit_against(
    pool: &PgPool,
    profile_id: i32,
) -> Result<Option<(String, OffsetDateTime)>, sqlx::Error> {
    let row = sqlx::query!(
        r#"SELECT forfeiter.mii, m.forfeited_at AS "forfeited_at!"
           FROM online_matches m
           JOIN online_match_sides forfeiter
             ON forfeiter.match_id = m.match_id AND forfeiter.profile_id = m.forfeited_by
           JOIN online_match_sides opponent
             ON opponent.match_id = m.match_id AND opponent.side <> forfeiter.side
           WHERE m.forfeited_at > now() - make_interval(secs => $2)
             AND opponent.profile_id = $1
           ORDER BY m.forfeited_at DESC
           LIMIT 1"#,
        profile_id,
        f64::from(FORFEIT_ASKED_SECS),
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| (row.mii, row.forfeited_at)))
}

/// The sides of the matches `match_ids` with the games they reported, by
/// match. A side nobody reported is `None`.
pub async fn sides(
    conn: &mut PgConnection,
    match_ids: &[i64],
) -> Result<HashMap<i64, Teams<Option<Reporter>>>, sqlx::Error> {
    let rows = sqlx::query!(
        "SELECT match_id, side, profile_id, series, mii, opponent_mii, home_captain,
                away_captain, home_sidekicks, away_sidekicks, reason, cause, forfeited_at, build,
                os, left_at, left_how, opened_at, last_report_at, ended_at
         FROM online_match_sides
         WHERE match_id = ANY($1)",
        match_ids,
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut games: HashMap<(i64, Side), BTreeMap<i32, View>> = HashMap::new();
    for row in sqlx::query!(
        "SELECT match_id, side, number, home_score, away_score, home_captain, away_captain,
                stadium, ending, seconds, sync_check, sync_frame
         FROM online_match_games
         WHERE match_id = ANY($1)",
        match_ids,
    )
    .fetch_all(&mut *conn)
    .await?
    {
        let Some(side) = Side::parse(&row.side) else {
            continue;
        };
        let view = View {
            score: Teams {
                home: row.home_score,
                away: row.away_score,
            },
            captains: Teams {
                home: row.home_captain,
                away: row.away_captain,
            },
            stadium: row.stadium,
            ending: row.ending,
            seconds: row.seconds,
            sync: row
                .sync_check
                .and_then(|check| SYNC_CHECKS.into_iter().find(|known| *known == check))
                .map(|check| SyncError {
                    check,
                    frame: row.sync_frame,
                }),
        };
        games
            .entry((row.match_id, side))
            .or_default()
            .insert(row.number, view);
    }

    let mut matches: HashMap<i64, Teams<Option<Reporter>>> = HashMap::new();
    for row in rows {
        let Some(side) = Side::parse(&row.side) else {
            continue;
        };
        let reporter = Reporter {
            profile_id: row.profile_id,
            series: row.series,
            mii: row.mii,
            opponent_mii: row.opponent_mii,
            captains: Teams {
                home: row.home_captain,
                away: row.away_captain,
            },
            sidekicks: Teams {
                home: row.home_sidekicks,
                away: row.away_sidekicks,
            },
            reason: row.reason,
            cause: row.cause,
            forfeited_at: row.forfeited_at,
            build: row.build,
            os: row.os,
            left_at: row.left_at,
            left_how: row.left_how,
            opened_at: row.opened_at,
            last_report_at: row.last_report_at,
            ended_at: row.ended_at,
            games: games.remove(&(row.match_id, side)).unwrap_or_default(),
        };
        *matches.entry(row.match_id).or_default().get_mut(side) = Some(reporter);
    }
    Ok(matches)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::{accounts, reports::report::tests::start};

    /// A profile of a console of its own, as GPCM's login makes it.
    async fn profile(pool: &PgPool, user_id: i64, mii: &str) -> i32 {
        accounts::log_in(pool, user_id).await.unwrap();
        accounts::profile_login(pool, user_id, "R4QEaaaaaaa", Some(mii), "10.0.0.1")
            .await
            .unwrap()
            .profile_id
    }

    /// The two games of a match: Anosch at home, Sam away.
    struct Pair {
        anosch: i32,
        sam: i32,
    }

    impl Pair {
        async fn new(pool: &PgPool) -> Self {
            Self {
                anosch: profile(pool, 1, "Anosch").await,
                sam: profile(pool, 2, "Sam").await,
            }
        }

        fn anosch(&self) -> Value {
            let mut body = start();
            body["profile_id"] = json!(self.anosch);
            body
        }

        /// Sam's report of the same series, as his game sends it: his clock
        /// started it a few seconds later.
        fn sam(&self) -> Value {
            let mut body = start();
            body["profile_id"] = json!(self.sam);
            body["series"] = json!(1_792_000_004);
            body["side"] = json!("away");
            body["mii"] = json!("Sam");
            body["opponent_mii"] = json!("Anosch");
            body
        }
    }

    fn game(body: Value, number: i32, home: i32, away: i32) -> Value {
        let mut body = body;
        body["event"] = json!("game");
        body["game"] = json!({
            "number": number, "score": {"home": home, "away": away},
            "captains": {"home": "mario", "away": "bowser"},
            "stadium": "the_palace", "ending": "normal", "seconds": 180,
        });
        body
    }

    fn end(body: Value, reason: &str) -> Value {
        let mut body = body;
        body["event"] = json!("end");
        body["reason"] = json!(reason);
        body
    }

    async fn send(pool: &PgPool, body: &Value) -> Recorded {
        let text = body.to_string();
        let report = Report::parse(text.as_bytes()).unwrap();
        record(pool, &report, &text, None).await.unwrap()
    }

    async fn state(pool: &PgPool, match_id: i64) -> (String, Option<String>, i32, i32) {
        let row = sqlx::query!(
            "SELECT state, winner, home_wins, away_wins FROM online_matches WHERE match_id = $1",
            match_id
        )
        .fetch_one(pool)
        .await
        .unwrap();
        (row.state, row.winner, row.home_wins, row.away_wins)
    }

    async fn matches(pool: &PgPool) -> i64 {
        sqlx::query_scalar!(r#"SELECT count(*) AS "count!" FROM online_matches"#)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// As if the match's last report came `minutes` ago.
    async fn quiet(pool: &PgPool, match_id: i64, minutes: f64) {
        sqlx::query!(
            "UPDATE online_matches SET last_report_at = now() - make_interval(secs => $2)
             WHERE match_id = $1",
            match_id,
            minutes * 60.0,
        )
        .execute(pool)
        .await
        .unwrap();
    }

    #[sqlx::test]
    async fn a_side_keeps_its_build_cause_and_sync_error(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let mut start = pair.anosch();
        start["build"] = json!("1.4.2 (abc1234)");
        start["os"] = json!("macOS 26.3.1, arm64");
        start["rules"] = json!(12345);
        let opened = send(&pool, &start).await;
        let mut desync = game(pair.anosch(), 1, 0, 0);
        desync["game"]["ending"] = json!("desync");
        desync["game"]["sync"] = json!({"check": "seed", "frame": 90});
        send(&pool, &desync).await;
        let mut stopped = end(pair.anosch(), "abandoned");
        stopped["cause"] = json!("desync");
        send(&pool, &stopped).await;

        let mut conn = pool.acquire().await.unwrap();
        let anosch = sides(&mut conn, &[opened.match_id]).await.unwrap()[&opened.match_id]
            .home
            .clone()
            .unwrap();
        assert_eq!(anosch.build.as_deref(), Some("1.4.2 (abc1234)"));
        assert_eq!(
            anosch.os.as_deref(),
            Some("macOS 26.3.1, arm64"),
            "later reports without it keep it"
        );
        assert_eq!(
            (anosch.reason.as_deref(), anosch.cause.as_deref()),
            (Some("abandoned"), Some("desync"))
        );
        assert_eq!(
            anosch.games[&1].sync,
            Some(SyncError {
                check: "seed",
                frame: Some(90)
            })
        );
        let rules: Option<i64> = sqlx::query_scalar(
            "SELECT rules FROM online_match_sides WHERE match_id = $1 AND side = 'home'",
        )
        .bind(opened.match_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            rules,
            Some(12345),
            "later reports without them keep the rules"
        );
    }

    #[sqlx::test]
    async fn a_game_that_leaves_wfc_marks_only_its_open_sides(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let open = send(&pool, &pair.anosch()).await;
        send(&pool, &pair.sam()).await;
        send(&pool, &end(pair.sam(), "abandoned")).await;

        assert_eq!(
            left(&pool, pair.anosch, "closed", None).await.unwrap(),
            [open.match_id]
        );
        assert_eq!(
            left(&pool, pair.anosch, "lost", None).await.unwrap(),
            [] as [i64; 0],
            "once"
        );
        assert_eq!(
            left(&pool, pair.sam, "logout", None).await.unwrap(),
            [] as [i64; 0],
            "Sam had ended"
        );

        let mut conn = pool.acquire().await.unwrap();
        let sides = sides(&mut conn, &[open.match_id]).await.unwrap()[&open.match_id].clone();
        let anosch = sides.home.unwrap();
        assert!(anosch.left_at.is_some());
        assert_eq!(anosch.left_how.as_deref(), Some("closed"));
        assert!(sides.away.unwrap().left_at.is_none());
    }

    #[sqlx::test]
    async fn a_game_that_came_back_did_not_leave(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let open = send(&pool, &pair.anosch()).await;
        send(&pool, &pair.sam()).await;
        left(&pool, pair.anosch, "lost", None).await.unwrap();
        left(&pool, pair.sam, "logout", None).await.unwrap();
        for profile_id in [pair.anosch, pair.sam] {
            back(&pool, profile_id).await.unwrap();
        }
        let mut conn = pool.acquire().await.unwrap();
        let sides = sides(&mut conn, &[open.match_id]).await.unwrap()[&open.match_id].clone();
        let anosch = sides.home.unwrap();
        assert_eq!((anosch.left_at, anosch.left_how), (None, None));
        assert_eq!(
            sides.away.unwrap().left_how.as_deref(),
            Some("logout"),
            "logged out for good"
        );
    }

    /// Both games left `pair`'s match, `minutes` ago.
    async fn both_left(pool: &PgPool, pair: &Pair, minutes: i64) -> OffsetDateTime {
        let at = OffsetDateTime::now_utc() - time::Duration::minutes(minutes);
        for profile_id in [pair.anosch, pair.sam] {
            let matches = left(pool, profile_id, "restart", Some(at)).await.unwrap();
            assert_eq!(matches.len(), 1);
        }
        at
    }

    #[sqlx::test]
    async fn a_match_both_games_left_is_over_after_5_minutes(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let opened = send(&pool, &pair.anosch()).await;
        send(&pool, &pair.sam()).await;
        for body in [pair.anosch(), pair.sam()] {
            send(&pool, &game(body, 1, 1, 0)).await;
        }
        let at = both_left(&pool, &pair, 6).await;
        assert_eq!(settle_idle(&pool).await.unwrap(), 0, "a report just came");
        quiet(&pool, opened.match_id, 7.0).await;
        assert_eq!(settle_idle(&pool).await.unwrap(), 1);
        assert_eq!(state(&pool, opened.match_id).await.0, "abandoned");
        let ended: OffsetDateTime =
            sqlx::query_scalar("SELECT ended_at FROM online_matches WHERE match_id = $1")
                .bind(opened.match_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(
            (ended - at).abs() < time::Duration::seconds(1),
            "when they left, not 30 minutes later: {ended} {at}"
        );
        assert_eq!(settle_idle(&pool).await.unwrap(), 0);
    }

    #[sqlx::test]
    async fn a_match_one_game_left_takes_the_other_s_reports(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let opened = send(&pool, &pair.anosch()).await;
        send(&pool, &pair.sam()).await;
        let at = OffsetDateTime::now_utc() - time::Duration::minutes(10);
        left(&pool, pair.anosch, "lost", Some(at)).await.unwrap();
        quiet(&pool, opened.match_id, 20.0).await;
        assert_eq!(settle_idle(&pool).await.unwrap(), 0);
        // The other ended too, but its end alone does not settle the match:
        // nobody is left whose reports would.
        send(&pool, &end(pair.sam(), "decided")).await;
        assert_eq!(state(&pool, opened.match_id).await.0, "in_progress");
        quiet(&pool, opened.match_id, 20.0).await;
        assert_eq!(settle_idle(&pool).await.unwrap(), 1);
    }

    #[sqlx::test]
    async fn both_games_may_leave_a_match_for_a_moment(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let opened = send(&pool, &pair.anosch()).await;
        send(&pool, &pair.sam()).await;
        both_left(&pool, &pair, 4).await;
        quiet(&pool, opened.match_id, 20.0).await;
        assert_eq!(settle_idle(&pool).await.unwrap(), 0);
    }

    #[sqlx::test]
    async fn refusals_are_counted_for_known_profiles(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        for problem in ["not logged in", "logged in from 10.0.0.2"] {
            refused(&pool, pair.anosch, "elsewhere", problem, "10.0.0.9")
                .await
                .unwrap();
        }
        refused(
            &pool,
            7,
            "invalid",
            "mode: one of ranked, friends",
            "10.0.0.9",
        )
        .await
        .unwrap();

        let rows = sqlx::query!("SELECT profile_id, kind, count, problem FROM report_refusals")
            .fetch_all(&pool)
            .await
            .unwrap();
        let rows: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row.profile_id,
                    row.kind.as_str(),
                    row.count,
                    row.problem.as_str(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [(pair.anosch, "elsewhere", 2, "logged in from 10.0.0.2")],
            "no row for a profile that does not exist"
        );
    }

    #[sqlx::test]
    async fn both_games_report_one_match(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let opened = send(&pool, &pair.anosch()).await;
        assert_eq!((opened.side, opened.repeated), (Side::Home, false));
        assert_eq!(opened.state, "in_progress");
        let joined = send(&pool, &pair.sam()).await;
        assert_eq!(joined.match_id, opened.match_id);
        assert_eq!(joined.side, Side::Away);

        for (number, home, away) in [(1, 3, 1), (2, 0, 2)] {
            for body in [pair.anosch(), pair.sam()] {
                let played = send(&pool, &game(body, number, home, away)).await;
                assert_eq!(
                    (played.match_id, played.state.as_str()),
                    (opened.match_id, "in_progress")
                );
            }
        }
        // Anosch's game 3 is in: Sam's report decides the series.
        let first = send(&pool, &game(pair.anosch(), 3, 2, 1)).await;
        assert_eq!(first.state, "in_progress");
        let last = send(&pool, &game(pair.sam(), 3, 2, 1)).await;
        assert_eq!(last.state, "finished");
        assert_eq!(
            state(&pool, opened.match_id).await,
            ("finished".into(), Some("home".into()), 2, 1)
        );
        // The ends change nothing.
        for body in [pair.anosch(), pair.sam()] {
            assert_eq!(send(&pool, &end(body, "decided")).await.state, "finished");
        }
        assert_eq!(matches(&pool).await, 1);

        let sides = sides(&mut pool.acquire().await.unwrap(), &[opened.match_id])
            .await
            .unwrap()
            .remove(&opened.match_id)
            .unwrap();
        let sam = sides.away.unwrap();
        assert_eq!((sam.profile_id, sam.series), (pair.sam, 1_792_000_004));
        assert_eq!(sam.sidekicks.home, ["toad", "koopa", "boo"]);
        assert_eq!(
            (sam.games.len(), sam.reason.as_deref()),
            (3, Some("decided"))
        );
    }

    #[sqlx::test]
    async fn repeated_reports_change_nothing(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let opened = send(&pool, &pair.anosch()).await;
        let again = send(&pool, &pair.anosch()).await;
        assert_eq!(again.match_id, opened.match_id);
        assert!(again.repeated);

        send(&pool, &game(pair.anosch(), 1, 3, 1)).await;
        // The same game again, even told otherwise: the first one stays.
        let repeated = send(&pool, &game(pair.anosch(), 1, 0, 5)).await;
        assert!(repeated.repeated);
        assert_eq!(state(&pool, opened.match_id).await.2, 1);

        send(&pool, &end(pair.anosch(), "decided")).await;
        let ended = send(&pool, &end(pair.anosch(), "abandoned")).await;
        assert!(ended.repeated);
        assert_eq!(ended.state, "finished");
        let events = sqlx::query_scalar!(
            r#"SELECT count(*) AS "count!" FROM online_match_events WHERE match_id = $1"#,
            opened.match_id
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(events, 3);
    }

    #[sqlx::test]
    async fn a_game_before_any_start_opens_the_match(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let played = send(&pool, &game(pair.anosch(), 1, 1, 0)).await;
        assert!(!played.repeated);
        // Sam's start was lost too: his first game joins the match.
        let joined = send(&pool, &game(pair.sam(), 1, 1, 0)).await;
        assert_eq!(joined.match_id, played.match_id);
        // The start that comes late belongs to the same series.
        let late = send(&pool, &pair.anosch()).await;
        assert_eq!((late.match_id, late.repeated), (played.match_id, false));
        assert_eq!(matches(&pool).await, 1);
    }

    #[sqlx::test]
    async fn each_series_is_a_side_of_its_own(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let first = send(&pool, &pair.anosch()).await;
        send(&pool, &game(pair.anosch(), 1, 2, 0)).await;
        // The game started a new series, the first one never ended.
        let mut next = pair.anosch();
        next["series"] = json!(1_792_000_900);
        let second = send(&pool, &next).await;
        assert_ne!(second.match_id, first.match_id);
        let played = send(&pool, &game(next, 1, 0, 1)).await;
        assert_eq!((played.match_id, played.repeated), (second.match_id, false));
        assert_eq!(state(&pool, first.match_id).await.2, 1);
        assert_eq!(state(&pool, second.match_id).await.3, 1);
    }

    #[sqlx::test]
    async fn only_the_named_opponent_with_the_same_captains_joins(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let luigi = profile(&pool, 3, "Luigi").await;
        let opened = send(&pool, &pair.anosch()).await;

        // Another Mii, other captains, the same side, another mode or series
        // length: each a match of its own.
        let mut others = Vec::new();
        let mut stranger = pair.sam();
        stranger["profile_id"] = json!(luigi);
        stranger["mii"] = json!("Luigi");
        others.push(stranger);
        let mut captains = pair.sam();
        captains["captains"]["away"] = json!("wario");
        others.push(captains);
        let mut same_side = pair.sam();
        same_side["side"] = json!("home");
        others.push(same_side);
        for (field, value) in [("mode", json!("friends")), ("best_of", json!(5))] {
            let mut other = pair.sam();
            other[field] = value;
            others.push(other);
        }
        for (series, mut other) in (1_792_000_100..).zip(others) {
            other["series"] = json!(series);
            let alone = send(&pool, &other).await;
            assert_ne!(alone.match_id, opened.match_id, "{other}");
        }

        // An unknown captain is no claim: Sam joins.
        let mut unsure = pair.sam();
        unsure["captains"]["away"] = json!("unknown");
        let joined = send(&pool, &unsure).await;
        assert_eq!(joined.match_id, opened.match_id);
        // Now the match is full: a third game opens its own.
        let mut third = pair.sam();
        third["profile_id"] = json!(luigi);
        assert_ne!(send(&pool, &third).await.match_id, opened.match_id);
    }

    #[sqlx::test]
    async fn a_match_takes_its_second_side_within_3_minutes(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let opened = send(&pool, &pair.anosch()).await;
        sqlx::query!(
            "UPDATE online_matches SET started_at = now() - interval '4 minutes' WHERE match_id = $1",
            opened.match_id
        )
        .execute(&pool)
        .await
        .unwrap();
        let alone = send(&pool, &pair.sam()).await;
        assert_ne!(alone.match_id, opened.match_id);
    }

    #[sqlx::test]
    async fn a_side_that_ended_takes_nobody_in(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let opened = send(&pool, &pair.anosch()).await;
        // The session was left after the first kickoff.
        let ended = send(&pool, &end(pair.anosch(), "abandoned")).await;
        assert_eq!(ended.state, "abandoned");
        let alone = send(&pool, &pair.sam()).await;
        assert_ne!(alone.match_id, opened.match_id);
    }

    #[sqlx::test]
    async fn sides_that_disagree_dispute_the_match(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let opened = send(&pool, &pair.anosch()).await;
        send(&pool, &pair.sam()).await;
        send(&pool, &game(pair.anosch(), 1, 3, 1)).await;
        // Sam claims the win.
        send(&pool, &game(pair.sam(), 1, 1, 3)).await;
        send(&pool, &end(pair.anosch(), "decided")).await;
        let last = send(&pool, &end(pair.sam(), "decided")).await;
        assert_eq!(last.state, "disputed");
        assert_eq!(
            state(&pool, opened.match_id).await,
            ("disputed".into(), None, 0, 0)
        );
    }

    #[sqlx::test]
    async fn a_retail_opponent_leaves_one_side_that_decides_alone(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let opened = send(&pool, &pair.anosch()).await;
        assert_eq!(
            send(&pool, &game(pair.anosch(), 1, 0, 1)).await.state,
            "in_progress"
        );
        // No end comes: the second game decides it.
        let decided = send(&pool, &game(pair.anosch(), 2, 0, 2)).await;
        assert_eq!(decided.state, "finished");
        assert_eq!(
            state(&pool, opened.match_id).await,
            ("finished".into(), Some("away".into()), 0, 2)
        );
        let row = sqlx::query!(
            "SELECT home_mii, away_mii, ended_at FROM online_matches WHERE match_id = $1",
            opened.match_id
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            (row.home_mii.as_str(), row.away_mii.as_str()),
            ("Anosch", "Sam")
        );
        assert!(row.ended_at.is_some());
    }

    #[sqlx::test]
    async fn a_nine_game_series_goes_to_its_ninth_game(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let mut anosch = pair.anosch();
        anosch["best_of"] = json!(9);
        let opened = send(&pool, &anosch).await;
        for number in 1..=8 {
            let (home, away) = if number <= 4 { (1, 0) } else { (0, 1) };
            let recorded = send(&pool, &game(anosch.clone(), number, home, away)).await;
            assert_eq!(recorded.state, "in_progress", "game {number}");
        }
        let decided = send(&pool, &game(anosch.clone(), 9, 2, 1)).await;
        assert_eq!(decided.state, "finished");
        assert_eq!(
            state(&pool, opened.match_id).await,
            ("finished".into(), Some("home".into()), 5, 4)
        );
    }

    #[sqlx::test]
    async fn nothing_for_30_minutes_abandons_an_undecided_match(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let opened = send(&pool, &pair.anosch()).await;
        send(&pool, &pair.sam()).await;
        for body in [pair.anosch(), pair.sam()] {
            send(&pool, &game(body, 1, 1, 0)).await;
        }
        quiet(&pool, opened.match_id, 29.0).await;
        assert_eq!(settle_idle(&pool).await.unwrap(), 0);
        quiet(&pool, opened.match_id, 31.0).await;
        assert_eq!(settle_idle(&pool).await.unwrap(), 1);
        assert_eq!(state(&pool, opened.match_id).await.0, "abandoned");
        assert_eq!(settle_idle(&pool).await.unwrap(), 0);
        let ended = sqlx::query_scalar!(
            r#"SELECT ended_at - last_report_at AS "after!" FROM online_matches WHERE match_id = $1"#,
            opened.match_id
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(ended.microseconds, 30 * 60 * 1_000_000);

        // A report that still comes shows the series went on.
        let late = send(&pool, &game(pair.anosch(), 2, 2, 0)).await;
        assert_eq!(
            (late.match_id, late.state.as_str()),
            (opened.match_id, "in_progress")
        );
        let late = send(&pool, &game(pair.sam(), 2, 2, 0)).await;
        assert_eq!(late.state, "finished");
    }

    #[sqlx::test]
    async fn nothing_for_30_minutes_settles_a_series_one_side_decided(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let opened = send(&pool, &pair.anosch()).await;
        send(&pool, &pair.sam()).await;
        for body in [pair.anosch(), pair.sam()] {
            send(&pool, &game(body, 1, 0, 3)).await;
        }
        // Sam's report of the deciding game, and both ends, never came.
        let decided = send(&pool, &game(pair.anosch(), 2, 1, 2)).await;
        assert_eq!(decided.state, "in_progress");
        quiet(&pool, opened.match_id, 45.0).await;
        assert_eq!(settle_idle(&pool).await.unwrap(), 1);
        assert_eq!(
            state(&pool, opened.match_id).await,
            ("finished".into(), Some("away".into()), 0, 2)
        );
    }

    #[sqlx::test]
    async fn a_game_of_another_release_joins(pool: PgPool) {
        // Recharged 1.2 plays across releases: Sam's European game joins
        // Anosch's American one.
        let pair = Pair::new(&pool).await;
        let opened = send(&pool, &pair.anosch()).await;
        let mut sam = pair.sam();
        sam["release"] = json!("R4QP");
        let joined = send(&pool, &sam).await;
        assert_eq!(joined.match_id, opened.match_id);
        let releases = sqlx::query!(
            "SELECT m.release, s.side, s.release AS side_release
             FROM online_matches m JOIN online_match_sides s USING (match_id)
             WHERE match_id = $1 ORDER BY s.side DESC",
            opened.match_id
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let releases: Vec<_> = releases
            .iter()
            .map(|row| {
                (
                    row.release.as_str(),
                    row.side.as_str(),
                    row.side_release.as_str(),
                )
            })
            .collect();
        assert_eq!(
            releases,
            [("R4QE", "home", "R4QE"), ("R4QE", "away", "R4QP")]
        );
    }

    #[sqlx::test]
    async fn a_score_report_tells_the_goals_until_the_game_ends(pool: PgPool) {
        let pair = Pair::new(&pool).await;
        let opened = send(&pool, &pair.anosch()).await;
        let live = |game: i32, home: i32, away: i32| {
            let mut body = pair.anosch();
            body["event"] = json!("score");
            body["game"] = json!({"number": game, "score": {"home": home, "away": away}});
            body
        };
        let told = |pool: PgPool| async move {
            let row = sqlx::query!(
                "SELECT live_game, live_home, live_away FROM online_match_sides
                 WHERE match_id = $1",
                opened.match_id
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            (row.live_game, row.live_home, row.live_away)
        };
        let scored = send(&pool, &live(1, 1, 0)).await;
        assert_eq!((scored.match_id, scored.repeated), (opened.match_id, false));
        send(&pool, &live(1, 2, 0)).await;
        assert_eq!(told(pool.clone()).await, (Some(1), Some(2), Some(0)));
        // Not in the timeline: only the start is.
        let events = sqlx::query_scalar!(
            r#"SELECT count(*) AS "count!" FROM online_match_events WHERE match_id = $1"#,
            opened.match_id
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(events, 1);

        // The game's end ends it; a late goal of it is no news.
        send(&pool, &game(pair.anosch(), 1, 2, 1)).await;
        assert_eq!(told(pool.clone()).await, (None, None, None));
        send(&pool, &live(1, 2, 1)).await;
        assert_eq!(told(pool.clone()).await, (None, None, None));
        send(&pool, &live(2, 0, 1)).await;
        assert_eq!(told(pool.clone()).await, (Some(2), Some(0), Some(1)));
        assert_eq!(
            state(&pool, opened.match_id).await,
            ("in_progress".into(), None, 1, 0)
        );
    }

    /// A series of two releases as servers before 1.3.6 kept it: each side
    /// in a match of its own. Anosch's (R4QE) is the first, Sam's (R4QP) the
    /// second.
    async fn split(pool: &PgPool) -> (i64, i64) {
        let pair = Pair::new(pool).await;
        let first = send(pool, &pair.anosch()).await.match_id;
        // Out of reach of Sam's start while it comes.
        sqlx::query!(
            "UPDATE online_matches SET state = 'finished' WHERE match_id = $1",
            first
        )
        .execute(pool)
        .await
        .unwrap();
        let mut sam = pair.sam();
        sam["release"] = json!("R4QP");
        let second = send(pool, &sam).await.match_id;
        sqlx::query!(
            "UPDATE online_matches SET state = 'in_progress' WHERE match_id = $1",
            first
        )
        .execute(pool)
        .await
        .unwrap();
        assert_ne!(first, second);
        for body in [pair.anosch(), sam] {
            send(pool, &game(body.clone(), 1, 2, 1)).await;
            send(pool, &game(body.clone(), 2, 3, 0)).await;
            send(pool, &end(body, "decided")).await;
        }
        (first, second)
    }

    #[sqlx::test]
    async fn sides_of_two_releases_kept_apart_are_joined(pool: PgPool) {
        let (first, second) = split(&pool).await;
        assert_eq!(
            state(&pool, first).await,
            ("finished".into(), Some("home".into()), 2, 0)
        );
        // The replays both kept of game 1, and the one only Sam's kept.
        for (match_id, game, file) in [
            (first, 1, Some("2026/11/a-1.msc")),
            (second, 1, Some("2026/11/b-1.msc")),
            (first, 2, None),
            (second, 2, Some("2026/11/b-2.msc")),
        ] {
            sqlx::query("INSERT INTO replays (match_id, game, side, file) VALUES ($1, $2, $3, $4)")
                .bind(match_id)
                .bind(game)
                .bind(file.map(|_| if match_id == first { "home" } else { "away" }))
                .bind(file)
                .execute(&pool)
                .await
                .unwrap();
        }

        // Each side's desync dossier of game 2, in its own match: never
        // compared.
        let profiles: Vec<(i32, i64)> =
            sqlx::query_as("SELECT profile_id, series FROM online_match_sides ORDER BY match_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        for (side, (profile_id, series)) in Side::BOTH.into_iter().zip(profiles) {
            let mut dossier = crate::reports::dossiers::tests::dossier(side);
            (dossier.profile_id, dossier.series) = (profile_id, series);
            crate::reports::dossiers::store(&pool, &dossier, &dossier.encode(), "203.0.113.4")
                .await
                .unwrap();
        }
        let compared = || async {
            sqlx::query_scalar!(r#"SELECT count(*) AS "count!" FROM desync_divergences"#)
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        assert_eq!(compared().await, 0);

        let (joined, dropped) = join_split(&pool).await.unwrap();
        assert_eq!((joined, dropped), (1, vec!["2026/11/b-1.msc".to_owned()]));
        assert_eq!(compared().await, 1);
        assert_eq!(matches(&pool).await, 1);
        let sides: Vec<(String, i64, i64)> = sqlx::query_as(
            "SELECT s.side, (SELECT count(*) FROM online_match_games g
                             WHERE g.match_id = s.match_id AND g.side = s.side),
                    (SELECT count(*) FROM online_match_events e
                     WHERE e.match_id = s.match_id AND e.side = s.side)
             FROM online_match_sides s WHERE s.match_id = $1 ORDER BY s.side DESC",
        )
        .bind(first)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(sides, [("home".into(), 2, 4), ("away".into(), 2, 4)]);
        let replays: Vec<(i32, Option<String>, bool)> = sqlx::query_as(
            "SELECT game, file, both_sides FROM replays WHERE match_id = $1 ORDER BY game",
        )
        .bind(first)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            replays,
            [
                (1, Some("2026/11/a-1.msc".into()), true),
                (2, Some("2026/11/b-2.msc".into()), false),
            ]
        );
        // Both sides saw it the same: still Anosch's.
        assert_eq!(
            state(&pool, first).await,
            ("finished".into(), Some("home".into()), 2, 0)
        );
        // Once only.
        assert_eq!(join_split(&pool).await.unwrap().0, 0);
    }

    #[sqlx::test]
    async fn only_the_named_opponents_of_two_releases_are_joined(pool: PgPool) {
        let (first, _) = split(&pool).await;
        // Started more than 3 minutes apart and over before the second
        // began: two series.
        sqlx::query!(
            "UPDATE online_matches SET started_at = started_at - interval '4 minutes'
             WHERE match_id = $1",
            first
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query!(
            "UPDATE online_match_sides SET last_report_at = last_report_at - interval '4 minutes'
             WHERE match_id = $1",
            first
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(join_split(&pool).await.unwrap().0, 0);
        assert_eq!(matches(&pool).await, 2);
    }

    /// One release's series whose away side opened its own match: its start
    /// came after the 3 minutes in which a side pairs (its first reports
    /// lost), while the home side's game still reported. Each side's game 1
    /// is `home`'s and `away`'s score, both sides end it.
    async fn late(pool: &PgPool, home: (i32, i32), away: (i32, i32)) -> (i64, i64) {
        let pair = Pair::new(pool).await;
        let first = send(pool, &pair.anosch()).await.match_id;
        sqlx::query!(
            "UPDATE online_matches SET started_at = started_at - interval '4 minutes'
             WHERE match_id = $1",
            first
        )
        .execute(pool)
        .await
        .unwrap();
        let second = send(pool, &pair.sam()).await.match_id;
        assert_ne!(first, second);
        send(pool, &game(pair.anosch(), 1, home.0, home.1)).await;
        send(pool, &game(pair.sam(), 1, away.0, away.1)).await;
        (first, second)
    }

    #[sqlx::test]
    async fn a_side_that_opened_its_own_match_late_is_joined(pool: PgPool) {
        let (first, second) = late(&pool, (2, 1), (2, 1)).await;
        assert_eq!(join_split(&pool).await.unwrap(), (1, Vec::new()));
        assert_eq!(matches(&pool).await, 1);
        let sides = sqlx::query_scalar!(
            r#"SELECT count(*) AS "count!" FROM online_match_sides WHERE match_id = $1"#,
            first
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(sides, 2);
        assert_eq!(
            state(&pool, first).await,
            ("in_progress".into(), None, 1, 0)
        );
        let gone = sqlx::query_scalar!(
            r#"SELECT count(*) AS "count!" FROM online_matches WHERE match_id = $1"#,
            second
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(gone, 0);
    }

    #[sqlx::test]
    async fn a_late_side_whose_games_differ_is_not_joined(pool: PgPool) {
        late(&pool, (2, 1), (1, 2)).await;
        assert_eq!(join_split(&pool).await.unwrap().0, 0);
        assert_eq!(matches(&pool).await, 2);
    }

    #[sqlx::test]
    async fn a_rematch_after_the_first_series_is_not_joined(pool: PgPool) {
        // Anosch's side of the first series ended before Sam's opened the
        // second; its game 1 happens to end the same.
        let pair = Pair::new(&pool).await;
        let first = send(&pool, &pair.anosch()).await.match_id;
        send(&pool, &game(pair.anosch(), 1, 2, 1)).await;
        send(&pool, &end(pair.anosch(), "decided")).await;
        sqlx::query!(
            "UPDATE online_matches SET started_at = started_at - interval '10 minutes'
             WHERE match_id = $1",
            first
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query!(
            "UPDATE online_match_sides SET last_report_at = last_report_at - interval '5 minutes'
             WHERE match_id = $1",
            first
        )
        .execute(&pool)
        .await
        .unwrap();
        let second = send(&pool, &pair.sam()).await.match_id;
        assert_ne!(first, second);
        send(&pool, &game(pair.sam(), 1, 2, 1)).await;
        assert_eq!(join_split(&pool).await.unwrap().0, 0);
        assert_eq!(matches(&pool).await, 2);
    }
}
