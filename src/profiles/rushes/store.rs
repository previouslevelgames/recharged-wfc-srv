//! Ranked Rushes in the database (docs/events.md, "Ranked Rush"): made,
//! changed and called off by admins, their standings read from the RANKED
//! results that count (the view `ranked_decided`) of the matches that began
//! while they ran, made final once those matches are all over, and public
//! once an admin publishes them. Players level on wins and losses share
//! their place, until an admin says who won their tiebreaker.

use serde::Serialize;
use sqlx::{PgConnection, PgPool};
use time::{Duration, OffsetDateTime};

use crate::{profiles::rules::Rules, switches};

/// A Rush may be given a start this far in the past: the form's minute.
const START_SLACK: Duration = Duration::minutes(1);

/// Where a Rush is, by the time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Its start is still to come.
    Scheduled,
    /// Its matches count now.
    Running,
    /// It ended; its standings are made final once the matches that began
    /// before its end are over.
    Settling,
    /// Its standings are final: once published, the first place won it.
    Finished,
    /// An admin called it off: nobody wins it.
    Cancelled,
}

impl Stage {
    pub fn name(self) -> &'static str {
        match self {
            Stage::Scheduled => "scheduled",
            Stage::Running => "running",
            Stage::Settling => "settling",
            Stage::Finished => "finished",
            Stage::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Rush {
    pub id: i64,
    pub name: String,
    #[serde(with = "time::serde::timestamp")]
    pub starts_at: OffsetDateTime,
    #[serde(with = "time::serde::timestamp")]
    pub ends_at: OffsetDateTime,
    #[serde(with = "time::serde::timestamp")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::timestamp::option")]
    pub cancelled_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::timestamp::option")]
    pub settled_at: Option<OffsetDateTime>,
    /// When an admin made its standings public; until then only the
    /// dashboard shows them.
    #[serde(with = "time::serde::timestamp::option")]
    pub published_at: Option<OffsetDateTime>,
    pub stage: Stage,
    /// The rule set RANKED plays by while it runs, in place of the official
    /// one (docs/events.md, "Rules"); none: the official one.
    pub rule_set_id: Option<i64>,
    /// Its name.
    pub rule_set: Option<String>,
    /// What the games that play by it say (`RR`): only their matches count.
    #[serde(skip)]
    pub rules_key: Option<i64>,
}

struct Row {
    rush_id: i64,
    name: String,
    starts_at: OffsetDateTime,
    ends_at: OffsetDateTime,
    created_at: OffsetDateTime,
    cancelled_at: Option<OffsetDateTime>,
    settled_at: Option<OffsetDateTime>,
    published_at: Option<OffsetDateTime>,
    rule_set_id: Option<i64>,
    rule_set: Option<String>,
    rules: Option<String>,
}

/// The [`Rules::ranked_key`] of a rule set's rules as kept.
fn ranked_key(rules: Option<&str>) -> Option<i64> {
    Some(Rules::from_json(rules?).ok()?.ranked_key())
}

impl Row {
    fn rush(self, now: OffsetDateTime) -> Rush {
        let stage = if self.cancelled_at.is_some() {
            Stage::Cancelled
        } else if self.settled_at.is_some() {
            Stage::Finished
        } else if now < self.starts_at {
            Stage::Scheduled
        } else if now < self.ends_at {
            Stage::Running
        } else {
            Stage::Settling
        };
        Rush {
            id: self.rush_id,
            name: self.name,
            starts_at: self.starts_at,
            ends_at: self.ends_at,
            created_at: self.created_at,
            cancelled_at: self.cancelled_at,
            settled_at: self.settled_at,
            published_at: self.published_at,
            stage,
            rule_set_id: self.rule_set_id,
            rule_set: self.rule_set,
            rules_key: ranked_key(self.rules.as_deref()),
        }
    }
}

/// A player's place in a Rush's standings: by wins (more first), then losses
/// (fewer first). Those level on both share it, listed by the average ELO of
/// the opponents met (higher first), then the last win (earlier first).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Place {
    /// From 1; after a shared one, as if each had their own (1, 1, 3).
    pub place: i32,
    /// None: deleted since the standings were made final.
    pub player_id: Option<i64>,
    pub name: String,
    pub wins: i32,
    pub losses: i32,
    /// The average ELO the opponents met had as each match began
    /// (docs/reports.md, "ELO at the start"), told rounded.
    #[serde(serialize_with = "rounded")]
    pub opponents_elo: Option<f64>,
    #[serde(with = "time::serde::timestamp::option")]
    pub last_win_at: Option<OffsetDateTime>,
}

fn rounded<S: serde::Serializer>(elo: &Option<f64>, serializer: S) -> Result<S::Ok, S::Error> {
    serde::Serialize::serialize(&elo.map(f64::round), serializer)
}

/// A Rush's name, times and rules as an admin gives them.
#[derive(Clone, Debug)]
pub struct Changes {
    pub name: String,
    /// None: at once.
    pub starts_at: Option<OffsetDateTime>,
    pub ends_at: OffsetDateTime,
    /// None: the official rules.
    pub rule_set_id: Option<i64>,
}

/// Why a change was not made.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    NotFound,
    /// Not at this stage.
    Stage(Stage),
    /// Its times would overlap the Rush of this name.
    Overlaps(String),
    /// Its times don't fit: why.
    Times(&'static str),
    /// Its rule set doesn't do: why.
    Rules(&'static str),
    /// The player shares their place with nobody.
    NotShared,
}

/// Whole seconds, as the dashboard gives and shows times.
fn second(time: OffsetDateTime) -> OffsetDateTime {
    time.replace_nanosecond(0).unwrap_or(time)
}

/// Every Rush, the latest start first.
pub async fn all(pool: &PgPool) -> Result<Vec<Rush>, sqlx::Error> {
    let now = OffsetDateTime::now_utc();
    Ok(sqlx::query_as!(
        Row,
        r#"SELECT r.rush_id, r.name, r.starts_at, r.ends_at, r.created_at, r.cancelled_at,
                r.settled_at, r.published_at, r.rule_set_id, s.name AS "rule_set?",
                s.rules AS "rules?"
         FROM ranked_rushes r LEFT JOIN rule_sets s ON s.rule_set_id = r.rule_set_id
         ORDER BY r.starts_at DESC, r.rush_id DESC"#
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| row.rush(now))
    .collect())
}

pub async fn get(
    executor: impl sqlx::PgExecutor<'_>,
    id: i64,
) -> Result<Option<Rush>, sqlx::Error> {
    let row = sqlx::query_as!(
        Row,
        r#"SELECT r.rush_id, r.name, r.starts_at, r.ends_at, r.created_at, r.cancelled_at,
                r.settled_at, r.published_at, r.rule_set_id, s.name AS "rule_set?",
                s.rules AS "rules?"
         FROM ranked_rushes r LEFT JOIN rule_sets s ON s.rule_set_id = r.rule_set_id
         WHERE r.rush_id = $1"#,
        id,
    )
    .fetch_optional(executor)
    .await?;
    Ok(row.map(|row| row.rush(OffsetDateTime::now_utc())))
}

/// Rush `id`, locked for the transaction.
async fn get_locked(conn: &mut PgConnection, id: i64) -> Result<Option<Rush>, sqlx::Error> {
    sqlx::query!(
        "SELECT rush_id FROM ranked_rushes WHERE rush_id = $1 FOR UPDATE",
        id
    )
    .fetch_optional(&mut *conn)
    .await?;
    get(conn, id).await
}

/// How long the game and the launcher show a Rush after its end.
const SHOWN_AFTER: Duration = Duration::days(7);

/// The Rush the game and the launcher show now: the one whose standings
/// are still to be final (running or settling), else the next to start,
/// else the last that finished within [`SHOWN_AFTER`]; none called off.
pub async fn current(pool: &PgPool) -> Result<Option<Rush>, sqlx::Error> {
    let now = OffsetDateTime::now_utc();
    Ok(all(pool)
        .await?
        .into_iter()
        .filter(|rush| {
            rush.stage != Stage::Cancelled
                && (rush.settled_at.is_none() || rush.ends_at > now - SHOWN_AFTER)
        })
        .min_by_key(|rush| {
            let to_come = rush.starts_at > now;
            (
                rush.settled_at.is_some() || to_come,
                !to_come,
                to_come.then_some(rush.starts_at),
                std::cmp::Reverse(rush.ends_at),
            )
        }))
}

/// How long the leaderboards keep a Rush after its end, and again after its
/// standings were published.
const ON_BOARDS_AFTER: Duration = Duration::days(1);

/// The Rushes the game's leaderboards show beside RANKED's own: each from
/// its start until [`ON_BOARDS_AFTER`] past its end, or past the time its
/// standings were published; none called off; the earliest start first.
pub async fn on_boards(pool: &PgPool) -> Result<Vec<Rush>, sqlx::Error> {
    let now = OffsetDateTime::now_utc();
    let mut shown: Vec<Rush> = all(pool)
        .await?
        .into_iter()
        .filter(|rush| {
            rush.stage != Stage::Cancelled
                && rush.starts_at <= now
                && rush.published_at.unwrap_or(rush.ends_at) > now - ON_BOARDS_AFTER
        })
        .collect();
    shown.sort_by_key(|rush| (rush.starts_at, rush.id));
    Ok(shown)
}

/// Takes the Rushes' table for a change: two changes at once could each
/// miss the other's overlap.
async fn lock(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query!("LOCK TABLE ranked_rushes IN SHARE ROW EXCLUSIVE MODE")
        .execute(conn)
        .await?;
    Ok(())
}

/// The Rush other than `except` that `starts_at` to `ends_at` overlaps, by
/// its name; one called off overlaps nothing.
async fn overlapping(
    conn: &mut PgConnection,
    except: Option<i64>,
    starts_at: OffsetDateTime,
    ends_at: OffsetDateTime,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT name FROM ranked_rushes
         WHERE cancelled_at IS NULL AND rush_id IS DISTINCT FROM $1
           AND starts_at < $3 AND ends_at > $2
         ORDER BY starts_at LIMIT 1",
        except,
        starts_at,
        ends_at,
    )
    .fetch_optional(conn)
    .await
}

/// Whether rule set `id` is there; none is the official rules.
async fn rule_set_exists(conn: &mut PgConnection, id: Option<i64>) -> Result<bool, sqlx::Error> {
    let Some(id) = id else {
        return Ok(true);
    };
    Ok(
        sqlx::query_scalar!("SELECT 1 FROM rule_sets WHERE rule_set_id = $1", id)
            .fetch_optional(conn)
            .await?
            .is_some(),
    )
}

/// The rule set of the Rush that runs now, if it has one: RANKED plays by it
/// in place of the official one.
pub async fn running_rule_set(pool: &PgPool) -> Result<Option<i64>, sqlx::Error> {
    Ok(sqlx::query_scalar!(
        "SELECT rule_set_id FROM ranked_rushes
         WHERE cancelled_at IS NULL AND starts_at <= now() AND ends_at > now()
           AND rule_set_id IS NOT NULL
         LIMIT 1"
    )
    .fetch_optional(pool)
    .await?
    .flatten())
}

/// The Rush still to be settled that plays by rule set `id`, by its name;
/// `started`: only one that began.
pub async fn playing_by(
    pool: &PgPool,
    id: i64,
    started: bool,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT name FROM ranked_rushes
         WHERE rule_set_id = $1 AND cancelled_at IS NULL AND settled_at IS NULL
           AND (NOT $2 OR starts_at <= now())
         ORDER BY starts_at LIMIT 1",
        id,
        started,
    )
    .fetch_optional(pool)
    .await
}

/// The times of `changes` checked: a start from now on (none: now), an end
/// after it and to come.
fn times(
    changes: &Changes,
    now: OffsetDateTime,
) -> Result<(OffsetDateTime, OffsetDateTime), Refusal> {
    let starts_at = second(changes.starts_at.unwrap_or(now));
    let ends_at = second(changes.ends_at);
    if starts_at < now - START_SLACK {
        return Err(Refusal::Times("it can't start in the past"));
    }
    if ends_at <= starts_at {
        return Err(Refusal::Times("it must end after it starts"));
    }
    Ok((starts_at, ends_at))
}

/// Makes a Rush.
pub async fn create(
    pool: &PgPool,
    changes: &Changes,
) -> Result<Result<Rush, Refusal>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    lock(&mut tx).await?;
    let (starts_at, ends_at) = match times(changes, OffsetDateTime::now_utc()) {
        Ok(times) => times,
        Err(refusal) => return Ok(Err(refusal)),
    };
    if let Some(name) = overlapping(&mut tx, None, starts_at, ends_at).await? {
        return Ok(Err(Refusal::Overlaps(name)));
    }
    if !rule_set_exists(&mut tx, changes.rule_set_id).await? {
        return Ok(Err(Refusal::Rules("no such rule set")));
    }
    let id = sqlx::query_scalar!(
        "INSERT INTO ranked_rushes (name, starts_at, ends_at, rule_set_id) VALUES ($1, $2, $3, $4)
         RETURNING rush_id",
        changes.name,
        starts_at,
        ends_at,
        changes.rule_set_id,
    )
    .fetch_one(&mut *tx)
    .await?;
    let rush = get(&mut *tx, id).await?;
    tx.commit().await?;
    Ok(rush.ok_or(Refusal::NotFound))
}

/// Changes Rush `id`: before its start, its name, times and rules; while it
/// runs, its name and its end (still to come); after, its name only.
pub async fn update(
    pool: &PgPool,
    id: i64,
    changes: &Changes,
) -> Result<Result<Rush, Refusal>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    lock(&mut tx).await?;
    let Some(rush) = get_locked(&mut tx, id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    let now = OffsetDateTime::now_utc();
    let (starts_at, ends_at) = match rush.stage {
        Stage::Scheduled => match times(changes, now) {
            Ok(times) => times,
            Err(refusal) => return Ok(Err(refusal)),
        },
        Stage::Running => {
            let ends_at = second(changes.ends_at);
            if changes
                .starts_at
                .is_some_and(|at| second(at) != rush.starts_at)
            {
                return Ok(Err(Refusal::Times("it started: its start stays")));
            }
            if ends_at <= now {
                return Ok(Err(Refusal::Times("it runs: its end must be to come")));
            }
            (rush.starts_at, ends_at)
        }
        stage => {
            let same = changes
                .starts_at
                .is_none_or(|at| second(at) == rush.starts_at)
                && second(changes.ends_at) == rush.ends_at;
            if !same {
                return Ok(Err(Refusal::Stage(stage)));
            }
            (rush.starts_at, rush.ends_at)
        }
    };
    if rush.stage != Stage::Cancelled
        && let Some(name) = overlapping(&mut tx, Some(id), starts_at, ends_at).await?
    {
        return Ok(Err(Refusal::Overlaps(name)));
    }
    if rush.stage != Stage::Scheduled && changes.rule_set_id != rush.rule_set_id {
        return Ok(Err(Refusal::Rules("it started: its rules stay")));
    }
    if !rule_set_exists(&mut tx, changes.rule_set_id).await? {
        return Ok(Err(Refusal::Rules("no such rule set")));
    }
    sqlx::query!(
        "UPDATE ranked_rushes SET name = $2, starts_at = $3, ends_at = $4, rule_set_id = $5
         WHERE rush_id = $1",
        id,
        changes.name,
        starts_at,
        ends_at,
        changes.rule_set_id,
    )
    .execute(&mut *tx)
    .await?;
    let rush = get(&mut *tx, id).await?;
    tx.commit().await?;
    Ok(rush.ok_or(Refusal::NotFound))
}

/// Calls Rush `id` off, before its start or while it runs.
pub async fn cancel(pool: &PgPool, id: i64) -> Result<Result<(), Refusal>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let Some(rush) = get_locked(&mut tx, id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if !matches!(rush.stage, Stage::Scheduled | Stage::Running) {
        return Ok(Err(Refusal::Stage(rush.stage)));
    }
    sqlx::query!(
        "UPDATE ranked_rushes SET cancelled_at = now() WHERE rush_id = $1",
        id
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Ok(()))
}

/// Deletes Rush `id` and its standings; not while it runs (call it off
/// first).
pub async fn delete(pool: &PgPool, id: i64) -> Result<Result<Rush, Refusal>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let Some(rush) = get_locked(&mut tx, id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if rush.stage == Stage::Running {
        return Ok(Err(Refusal::Stage(rush.stage)));
    }
    sqlx::query!("DELETE FROM ranked_rushes WHERE rush_id = $1", id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Ok(rush))
}

/// Makes the final standings of Rush `id` public, or takes them back.
pub async fn publish(
    pool: &PgPool,
    id: i64,
    published: bool,
) -> Result<Result<(), Refusal>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let Some(rush) = get_locked(&mut tx, id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if rush.stage != Stage::Finished {
        return Ok(Err(Refusal::Stage(rush.stage)));
    }
    sqlx::query!(
        "UPDATE ranked_rushes
         SET published_at = CASE WHEN $2 THEN coalesce(published_at, now()) END
         WHERE rush_id = $1",
        id,
        published,
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Ok(()))
}

/// Player `winner` won the tiebreaker of those they share a place with in the
/// final standings of Rush `id`: they keep it alone, the others share the
/// next. None: takes every tiebreaker back.
pub async fn tiebreak(
    pool: &PgPool,
    id: i64,
    winner: Option<i64>,
) -> Result<Result<(), Refusal>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let Some(rush) = get_locked(&mut tx, id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if rush.stage != Stage::Finished {
        return Ok(Err(Refusal::Stage(rush.stage)));
    }
    if winner.is_some() {
        let others = sqlx::query!(
            "UPDATE ranked_rush_places other SET place = other.place + 1
             FROM ranked_rush_places won
             WHERE won.rush_id = $1 AND won.player_id = $2 AND other.rush_id = won.rush_id
               AND other.place = won.place AND other.position <> won.position",
            id,
            winner,
        )
        .execute(&mut *tx)
        .await?;
        if others.rows_affected() == 0 {
            return Ok(Err(Refusal::NotShared));
        }
    } else {
        sqlx::query!(
            "UPDATE ranked_rush_places p SET place = shared.place
             FROM (SELECT position, rank() OVER (ORDER BY wins DESC, losses)::int AS place
                   FROM ranked_rush_places WHERE rush_id = $1) shared
             WHERE p.rush_id = $1 AND p.position = shared.position",
            id,
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Ok(()))
}

/// The standings of `rush`: final once it is settled, else as its matches
/// stand now (none before its start).
pub async fn standings(pool: &PgPool, rush: &Rush) -> Result<Vec<Place>, sqlx::Error> {
    match rush.stage {
        Stage::Scheduled => Ok(Vec::new()),
        Stage::Finished => final_places(pool, rush.id).await,
        Stage::Running | Stage::Settling | Stage::Cancelled => {
            live(pool, rush.starts_at, rush.ends_at, rush.rules_key).await
        }
    }
}

/// The standings of the RANKED results that count of the matches that
/// began from `starts_at`, before `ends_at`; with `rules_key`, only those
/// played by those rules. A Rush that began before every forfeit counted
/// ([`switches::MARIOSTRIKERS_FORFEITS`]) keeps to its rule: a forfeit by a
/// player who was level or ahead counts for nobody.
async fn live(
    executor: impl sqlx::PgExecutor<'_>,
    starts_at: OffsetDateTime,
    ends_at: OffsetDateTime,
    rules_key: Option<i64>,
) -> Result<Vec<Place>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"WITH results AS (
               SELECT * FROM ranked_decided r
               WHERE r.started_at >= $1 AND r.started_at < $2
                 AND ($3::bigint IS NULL OR r.rules = $3)
                 AND (r.by_games
                      OR $1 >= (SELECT since.changed_at FROM switches since
                                WHERE since.name = $4 AND since.enabled))
           ), games AS (
               SELECT home_player AS player, winner = 'home' AS won, away_elo AS opponent_elo,
                      ended_at
               FROM results
               UNION ALL
               SELECT away_player, winner = 'away', home_elo, ended_at FROM results
           )
           SELECT g.player AS "player!", p.display_name AS name,
                  (count(*) FILTER (WHERE g.won))::int AS "wins!",
                  (count(*) FILTER (WHERE NOT g.won))::int AS "losses!",
                  avg(g.opponent_elo)::float8 AS opponents_elo,
                  max(g.ended_at) FILTER (WHERE g.won) AS last_win_at
           FROM games g JOIN players p ON p.player_id = g.player
           GROUP BY g.player, p.display_name
           ORDER BY 3 DESC, 4 ASC, 5 DESC NULLS LAST, 6 ASC NULLS LAST, 1"#,
        starts_at,
        ends_at,
        rules_key,
        switches::MARIOSTRIKERS_FORFEITS,
    )
    .fetch_all(executor)
    .await?;
    let mut places: Vec<Place> = Vec::with_capacity(rows.len());
    for (row, position) in rows.into_iter().zip(1..) {
        let level = places
            .last()
            .filter(|above| (above.wins, above.losses) == (row.wins, row.losses));
        places.push(Place {
            place: level.map_or(position, |above| above.place),
            player_id: Some(row.player),
            name: row.name,
            wins: row.wins,
            losses: row.losses,
            opponents_elo: row.opponents_elo,
            last_win_at: row.last_win_at,
        });
    }
    Ok(places)
}

async fn final_places(pool: &PgPool, id: i64) -> Result<Vec<Place>, sqlx::Error> {
    sqlx::query_as!(
        Place,
        "SELECT place, player_id, name, wins, losses, opponents_elo, last_win_at
         FROM ranked_rush_places WHERE rush_id = $1 ORDER BY place, position",
        id,
    )
    .fetch_all(pool)
    .await
}

/// Makes the standings of the Rushes that ended final, once no RANKED match
/// that began while they ran is still in progress (the server settles a
/// match nothing came for in 30 minutes, docs/reports.md): the ids of those
/// settled now.
pub async fn settle_due(pool: &PgPool) -> Result<Vec<i64>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let due = sqlx::query!(
        r#"SELECT r.rush_id, r.starts_at, r.ends_at, s.rules AS "rules?"
           FROM ranked_rushes r LEFT JOIN rule_sets s ON s.rule_set_id = r.rule_set_id
           WHERE r.settled_at IS NULL AND r.cancelled_at IS NULL AND r.ends_at <= now()
             AND NOT EXISTS (SELECT 1 FROM online_matches m
                             WHERE m.mode = 'ranked' AND m.state = 'in_progress'
                               AND m.started_at >= r.starts_at AND m.started_at < r.ends_at)
           ORDER BY r.ends_at
           FOR UPDATE OF r SKIP LOCKED"#
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut settled = Vec::new();
    for rush in due {
        let key = ranked_key(rush.rules.as_deref());
        let places = live(&mut *tx, rush.starts_at, rush.ends_at, key).await?;
        for (place, position) in places.iter().zip(1..) {
            sqlx::query!(
                "INSERT INTO ranked_rush_places
                     (rush_id, position, place, player_id, name, wins, losses, opponents_elo,
                      last_win_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                rush.rush_id,
                position,
                place.place,
                place.player_id,
                place.name,
                place.wins,
                place.losses,
                place.opponents_elo,
                place.last_win_at,
            )
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query!(
            "UPDATE ranked_rushes SET settled_at = now() WHERE rush_id = $1",
            rush.rush_id
        )
        .execute(&mut *tx)
        .await?;
        settled.push(rush.rush_id);
    }
    tx.commit().await?;
    Ok(settled)
}

/// Settles the Rushes due ([`settle_due`]) once a minute, for as long as
/// the server runs.
pub async fn keep_settled(pool: PgPool) -> std::io::Result<()> {
    let mut every = tokio::time::interval(std::time::Duration::from_secs(60));
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        match settle_due(&pool).await {
            Ok(settled) => {
                for id in settled {
                    tracing::info!(target: "events", id, "Ranked Rush settled");
                }
            }
            Err(error) => tracing::warn!(target: "events", %error, "Ranked Rushes not settled"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Players 1 to `count`, each signed in with Discord and bound to a WFC
    /// profile of their own: their profiles, by player.
    async fn players(pool: &PgPool, count: i64) -> Vec<i32> {
        let mut profiles = Vec::new();
        for player in 1..=count {
            crate::accounts::log_in(pool, player).await.unwrap();
            let profile = crate::accounts::profile_login(
                pool,
                player,
                &format!("R4QE{player:07}"),
                Some("Mii"),
                "10.0.0.1",
            )
            .await
            .unwrap()
            .profile_id;
            let id = sqlx::query_scalar!(
                "INSERT INTO players (display_name) VALUES ($1) RETURNING player_id",
                format!("P{player}"),
            )
            .fetch_one(pool)
            .await
            .unwrap();
            sqlx::query!(
                "INSERT INTO player_identities (provider, external_id, player_id, username)
                 VALUES ('discord', $1, $2, $3)",
                format!("1000000000000000{player:02}"),
                id,
                format!("p{player}"),
            )
            .execute(pool)
            .await
            .unwrap();
            sqlx::query!(
                "INSERT INTO player_wfc_profiles (profile_id, player_id) VALUES ($1, $2)",
                profile,
                id,
            )
            .execute(pool)
            .await
            .unwrap();
            profiles.push(profile);
        }
        profiles
    }

    /// A RANKED match `winner` won 2-1 at home against `loser`, who began it
    /// at `loser_elo`, that began `minutes` ago and ended 10 minutes later.
    async fn won(pool: &PgPool, (winner, loser): (i32, i32), loser_elo: i32, minutes: f64) {
        let id = sqlx::query_scalar!(
            "INSERT INTO online_matches (release, mode, best_of, state, home_mii, away_mii,
                                         home_captain, away_captain, home_wins, away_wins, winner,
                                         started_at, ended_at)
             VALUES ('R4QE', 'ranked', 3, 'finished', 'A', 'B', 'mario', 'bowser', 2, 1, 'home',
                     now() - make_interval(secs => $1::float8),
                     now() - make_interval(secs => $1::float8 - 600))
             RETURNING match_id",
            minutes * 60.0,
        )
        .fetch_one(pool)
        .await
        .unwrap();
        for (side, profile, elo) in [("home", winner, 1000), ("away", loser, loser_elo)] {
            sqlx::query!(
                "INSERT INTO online_match_sides (match_id, side, profile_id, series, mii, opponent_mii,
                                                 home_captain, away_captain, release, rules, reason,
                                                 elo, elo_at)
                 VALUES ($1, $2, $3, $1, 'A', 'B', 'mario', 'bowser', 'R4QE', 0, 'decided', $4, now())",
                id,
                side,
                profile,
                elo,
            )
            .execute(pool)
            .await
            .unwrap();
        }
    }

    /// The last match [`won`], given up by its loser at these games won.
    async fn given_up(pool: &PgPool, (home, away): (i32, i32)) {
        sqlx::query!(
            "UPDATE online_matches m SET home_wins = $1, away_wins = $2, forfeited_by = s.profile_id
             FROM online_match_sides s
             WHERE m.match_id = (SELECT max(match_id) FROM online_matches)
               AND s.match_id = m.match_id AND s.side = 'away'",
            home,
            away,
        )
        .execute(pool)
        .await
        .unwrap();
    }

    fn changes(name: &str, starts_in: i64, ends_in: i64) -> Changes {
        let now = OffsetDateTime::now_utc();
        Changes {
            name: name.into(),
            starts_at: Some(now + Duration::minutes(starts_in)),
            ends_at: now + Duration::minutes(ends_in),
            rule_set_id: None,
        }
    }

    /// A Rush that began `began` minutes ago and ends in `ends_in`, made
    /// straight in the table (the routes refuse a start in the past).
    async fn rush(pool: &PgPool, began: f64, ends_in: f64) -> Rush {
        let id = sqlx::query_scalar!(
            "INSERT INTO ranked_rushes (name, starts_at, ends_at)
             VALUES ('Rush', now() - make_interval(secs => $1), now() + make_interval(secs => $2))
             RETURNING rush_id",
            began * 60.0,
            ends_in * 60.0,
        )
        .fetch_one(pool)
        .await
        .unwrap();
        get(pool, id).await.unwrap().unwrap()
    }

    /// Settles Rush `id`, which a change refused just before may still lock
    /// for a moment ([`settle_due`] skips it then).
    async fn settle(pool: &PgPool, id: i64) {
        for _ in 0..500 {
            if settle_due(pool).await.unwrap() == [id] {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("Rush {id} not settled");
    }

    fn table(places: &[Place]) -> Vec<(i32, &str, i32, i32, Option<f64>)> {
        places
            .iter()
            .map(|p| (p.place, p.name.as_str(), p.wins, p.losses, p.opponents_elo))
            .collect()
    }

    #[sqlx::test]
    async fn standings_go_by_wins_and_losses_and_level_players_share_a_place(pool: PgPool) {
        let p = players(&pool, 6).await;
        let rush = rush(&pool, 60.0, 60.0).await;
        assert_eq!(rush.stage, Stage::Running);

        // P1: 2 wins, against 900 and 1100. P2: 2 wins, against 900 and
        // 1000 (a lower average). P3: 1 win, 1 loss. P4: 1 win, as P5 at the
        // same ELO, but later. P6 only lost.
        won(&pool, (p[0], p[5]), 900, 50.0).await;
        won(&pool, (p[0], p[5]), 1100, 40.0).await;
        won(&pool, (p[1], p[5]), 900, 50.0).await;
        won(&pool, (p[1], p[2]), 1000, 45.0).await;
        won(&pool, (p[2], p[5]), 1000, 30.0).await;
        won(&pool, (p[4], p[5]), 1000, 20.0).await;
        won(&pool, (p[3], p[5]), 1000, 10.0).await;
        // Before the Rush, and a friends' match: neither counts.
        won(&pool, (p[5], p[0]), 1000, 90.0).await;
        won(&pool, (p[5], p[1]), 1000, 5.0).await;
        sqlx::query!(
            "UPDATE online_matches SET mode = 'friends'
             WHERE match_id = (SELECT max(match_id) FROM online_matches)"
        )
        .execute(&pool)
        .await
        .unwrap();

        let places = standings(&pool, &rush).await.unwrap();
        assert_eq!(
            table(&places),
            [
                (1, "P1", 2, 0, Some(1000.0)),
                (1, "P2", 2, 0, Some(950.0)),
                (3, "P5", 1, 0, Some(1000.0)),
                (3, "P4", 1, 0, Some(1000.0)),
                (5, "P3", 1, 1, Some(1000.0)),
                (6, "P6", 0, 6, Some(1000.0)),
            ]
        );
    }

    #[sqlx::test]
    async fn a_match_counts_by_when_it_began(pool: PgPool) {
        let p = players(&pool, 2).await;
        let ended = rush(&pool, 60.0, -15.0).await;
        // Began before the end, ended after it: it counts. Began after the
        // end: it doesn't.
        won(&pool, (p[0], p[1]), 1000, 20.0).await;
        won(&pool, (p[1], p[0]), 1000, 12.0).await;

        let places = standings(&pool, &ended).await.unwrap();
        assert_eq!(
            table(&places),
            [(1, "P1", 1, 0, Some(1000.0)), (2, "P2", 0, 1, Some(1000.0))]
        );
    }

    #[sqlx::test]
    async fn a_forfeit_is_a_loss_whatever_the_score_in_a_rush_begun_since_it_is(pool: PgPool) {
        let p = players(&pool, 2).await;
        let rush = rush(&pool, 60.0, 60.0).await;
        // P2 gave up behind, level and ahead.
        for (games, minutes) in [((1, 0), 50.0), ((1, 1), 40.0), ((0, 1), 30.0)] {
            won(&pool, (p[0], p[1]), 1000, minutes).await;
            given_up(&pool, games).await;
        }
        // Level by a game a desync broke off, and nobody gave up: no result.
        won(&pool, (p[0], p[1]), 1000, 20.0).await;
        given_up(&pool, (1, 1)).await;
        sqlx::query!(
            "UPDATE online_matches SET forfeited_by = NULL
             WHERE match_id = (SELECT max(match_id) FROM online_matches)"
        )
        .execute(&pool)
        .await
        .unwrap();

        // It ran as the update came: only the one behind counts to its end.
        let elo = Some(1000.0);
        let places = standings(&pool, &rush).await.unwrap();
        assert_eq!(table(&places), [(1, "P1", 1, 0, elo), (2, "P2", 0, 1, elo)]);
        // One begun since counts all three.
        sqlx::query!(
            "UPDATE switches SET changed_at = $1 WHERE name = $2",
            rush.starts_at,
            switches::MARIOSTRIKERS_FORFEITS,
        )
        .execute(&pool)
        .await
        .unwrap();
        let places = standings(&pool, &rush).await.unwrap();
        assert_eq!(table(&places), [(1, "P1", 3, 0, elo), (2, "P2", 0, 3, elo)]);
    }

    #[sqlx::test]
    async fn a_rush_with_rules_of_its_own_counts_only_the_matches_by_them(pool: PgPool) {
        let p = players(&pool, 2).await;
        let competitive = crate::profiles::rules::list(&pool)
            .await
            .unwrap()
            .into_iter()
            .find(|set| set.name == "Competitive")
            .unwrap();
        let mut by_them = changes("Rush", 10, 70);
        by_them.rule_set_id = Some(i64::MAX);
        assert_eq!(
            create(&pool, &by_them).await.unwrap(),
            Err(Refusal::Rules("no such rule set"))
        );

        let running = rush(&pool, 60.0, 60.0).await;
        assert_eq!(running_rule_set(&pool).await.unwrap(), None);
        sqlx::query!(
            "UPDATE ranked_rushes SET rule_set_id = $1 WHERE rush_id = $2",
            competitive.id,
            running.id,
        )
        .execute(&pool)
        .await
        .unwrap();
        // While it runs, RANKED plays by them.
        assert_eq!(running_rule_set(&pool).await.unwrap(), Some(competitive.id));
        let running = get(&pool, running.id).await.unwrap().unwrap();
        assert_eq!(running.rule_set.as_deref(), Some("Competitive"));

        // P1 won by them; P2 by the rules there were before.
        won(&pool, (p[0], p[1]), 1000, 30.0).await;
        sqlx::query!(
            "UPDATE online_match_sides SET rules = $1",
            competitive.rules.ranked_key()
        )
        .execute(&pool)
        .await
        .unwrap();
        won(&pool, (p[1], p[0]), 1000, 20.0).await;
        let places = standings(&pool, &running).await.unwrap();
        assert_eq!(
            table(&places),
            [(1, "P1", 1, 0, Some(1000.0)), (2, "P2", 0, 1, Some(1000.0))]
        );

        // Once it began its rules stay, and stay its until it is settled.
        let mut other = changes("Rush", 0, 90);
        other.starts_at = None;
        assert_eq!(
            update(&pool, running.id, &other).await.unwrap(),
            Err(Refusal::Rules("it started: its rules stay"))
        );
        assert_eq!(
            playing_by(&pool, competitive.id, true).await.unwrap(),
            Some("Rush".into())
        );
    }

    #[sqlx::test]
    async fn two_rushes_never_overlap(pool: PgPool) {
        let first = create(&pool, &changes("First", 10, 70))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.stage, Stage::Scheduled);
        assert_eq!(
            create(&pool, &changes("Second", 60, 120)).await.unwrap(),
            Err(Refusal::Overlaps("First".into()))
        );
        // Right after it, it fits; moving the first onto it doesn't.
        let second = create(&pool, &changes("Second", 70, 120))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            update(&pool, first.id, &changes("First", 10, 80))
                .await
                .unwrap(),
            Err(Refusal::Overlaps("Second".into()))
        );
        // One called off is in nobody's way.
        cancel(&pool, second.id).await.unwrap().unwrap();
        update(&pool, first.id, &changes("First", 10, 80))
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            create(&pool, &changes("Past", -10, 30)).await.unwrap(),
            Err(Refusal::Times("it can't start in the past"))
        );
        assert_eq!(
            create(&pool, &changes("Backwards", 200, 190))
                .await
                .unwrap(),
            Err(Refusal::Times("it must end after it starts"))
        );
    }

    #[sqlx::test]
    async fn a_running_rush_keeps_its_start(pool: PgPool) {
        let running = rush(&pool, 10.0, 60.0).await;
        let mut moved = changes("Renamed", 5, 90);
        assert_eq!(
            update(&pool, running.id, &moved).await.unwrap(),
            Err(Refusal::Times("it started: its start stays"))
        );
        moved.starts_at = None;
        let renamed = update(&pool, running.id, &moved).await.unwrap().unwrap();
        assert_eq!(renamed.name, "Renamed");
        assert_eq!(renamed.starts_at, running.starts_at);
        assert_eq!(
            delete(&pool, running.id).await.unwrap(),
            Err(Refusal::Stage(Stage::Running))
        );
    }

    #[sqlx::test]
    async fn an_ended_rush_settles_once_its_matches_are(pool: PgPool) {
        let p = players(&pool, 2).await;
        let ended = rush(&pool, 60.0, -1.0).await;
        assert_eq!(ended.stage, Stage::Settling);
        won(&pool, (p[0], p[1]), 950, 30.0).await;
        // A RANKED match that began while it ran is still played; one that
        // began before its start is not waited for.
        sqlx::query!(
            "INSERT INTO online_matches (release, mode, best_of, home_mii, away_mii, home_captain,
                                         away_captain, started_at)
             VALUES ('R4QE', 'ranked', 3, 'A', 'B', 'mario', 'bowser', now() - interval '5 minutes')"
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query!(
            "INSERT INTO online_matches (release, mode, best_of, home_mii, away_mii, home_captain,
                                         away_captain, started_at)
             VALUES ('R4QE', 'ranked', 3, 'A', 'B', 'mario', 'bowser', now() - interval '2 hours')"
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(settle_due(&pool).await.unwrap().is_empty());

        sqlx::query!(
            "UPDATE online_matches SET state = 'abandoned'
             WHERE state = 'in_progress' AND started_at > now() - interval '1 hour'"
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(settle_due(&pool).await.unwrap(), [ended.id]);
        assert!(settle_due(&pool).await.unwrap().is_empty());

        // Final: a match settled late, or a player deleted, changes nothing.
        won(&pool, (p[1], p[0]), 1000, 20.0).await;
        sqlx::query!("DELETE FROM players WHERE display_name = 'P1'")
            .execute(&pool)
            .await
            .unwrap();
        let finished = get(&pool, ended.id).await.unwrap().unwrap();
        assert_eq!(finished.stage, Stage::Finished);
        let places = standings(&pool, &finished).await.unwrap();
        assert_eq!(
            table(&places),
            [(1, "P1", 1, 0, Some(950.0)), (2, "P2", 0, 1, Some(1000.0))]
        );
        assert_eq!(places[0].player_id, None);
        assert_eq!(
            cancel(&pool, ended.id).await.unwrap(),
            Err(Refusal::Stage(Stage::Finished))
        );
    }

    #[sqlx::test]
    async fn only_final_standings_are_published(pool: PgPool) {
        let ended = rush(&pool, 60.0, -5.0).await;
        assert_eq!(
            publish(&pool, ended.id, true).await.unwrap(),
            Err(Refusal::Stage(Stage::Settling))
        );
        settle(&pool, ended.id).await;
        let published_at =
            |pool: PgPool| async move { get(&pool, ended.id).await.unwrap().unwrap().published_at };
        assert_eq!(published_at(pool.clone()).await, None);

        // Published twice, they keep the first time.
        publish(&pool, ended.id, true).await.unwrap().unwrap();
        let first = published_at(pool.clone()).await;
        assert!(first.is_some());
        publish(&pool, ended.id, true).await.unwrap().unwrap();
        assert_eq!(published_at(pool.clone()).await, first);
        publish(&pool, ended.id, false).await.unwrap().unwrap();
        assert_eq!(published_at(pool.clone()).await, None);
    }

    #[sqlx::test]
    async fn a_tiebreaker_s_winner_keeps_the_shared_place_alone(pool: PgPool) {
        // P1 to P4 beat P5 once each; P5 beat P6.
        let p = players(&pool, 6).await;
        let ended = rush(&pool, 60.0, -5.0).await;
        for winner in 0..4 {
            won(&pool, (p[winner], p[4]), 1000, 50.0 - winner as f64).await;
        }
        won(&pool, (p[4], p[5]), 1000, 40.0).await;
        let id: Vec<Option<i64>> =
            sqlx::query_scalar!("SELECT player_id FROM players ORDER BY display_name")
                .fetch_all(&pool)
                .await
                .unwrap()
                .into_iter()
                .map(Some)
                .collect();
        assert_eq!(
            tiebreak(&pool, ended.id, id[2]).await.unwrap(),
            Err(Refusal::Stage(Stage::Settling))
        );
        settle(&pool, ended.id).await;
        let shown = |pool: PgPool| async move {
            let places = final_places(&pool, ended.id).await.unwrap();
            places
                .iter()
                .map(|place| format!("{} {}", place.place, place.name))
                .collect::<Vec<_>>()
        };
        let level = ["1 P1", "1 P2", "1 P3", "1 P4", "5 P5", "6 P6"];
        assert_eq!(shown(pool.clone()).await, level);

        // P3 wins the final against P2, who is second; the semifinals' other
        // two stay level.
        tiebreak(&pool, ended.id, id[2]).await.unwrap().unwrap();
        assert_eq!(
            shown(pool.clone()).await,
            ["1 P3", "2 P1", "2 P2", "2 P4", "5 P5", "6 P6"]
        );
        tiebreak(&pool, ended.id, id[1]).await.unwrap().unwrap();
        assert_eq!(
            shown(pool.clone()).await,
            ["1 P3", "2 P2", "3 P1", "3 P4", "5 P5", "6 P6"]
        );
        // Nobody else has P3's place, nor P5's.
        for alone in [id[2], id[4], Some(i64::MAX)] {
            assert_eq!(
                tiebreak(&pool, ended.id, alone).await.unwrap(),
                Err(Refusal::NotShared)
            );
        }
        tiebreak(&pool, ended.id, None).await.unwrap().unwrap();
        assert_eq!(shown(pool.clone()).await, level);
    }

    #[sqlx::test]
    async fn the_game_shows_the_rush_that_runs_else_the_next_else_the_last(pool: PgPool) {
        assert_eq!(current(&pool).await.unwrap(), None);
        let last = rush(&pool, 3.0 * 24.0 * 60.0, -2.0 * 24.0 * 60.0).await;
        settle_due(&pool).await.unwrap();
        let shown = |pool: PgPool| async move { current(&pool).await.unwrap().map(|rush| rush.id) };
        assert_eq!(shown(pool.clone()).await, Some(last.id));
        let next = create(&pool, &changes("Next", 60, 120))
            .await
            .unwrap()
            .unwrap();
        create(&pool, &changes("Later", 200, 300))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(shown(pool.clone()).await, Some(next.id));
        let running = rush(&pool, 30.0, 30.0).await;
        assert_eq!(shown(pool.clone()).await, Some(running.id));
        // One called off is never shown.
        cancel(&pool, running.id).await.unwrap().unwrap();
        assert_eq!(shown(pool.clone()).await, Some(next.id));
    }
}
