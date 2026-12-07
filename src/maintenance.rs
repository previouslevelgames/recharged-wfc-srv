//! The daily maintenance (docs/install.md, "Daily maintenance"): once a day,
//! at `MAINTENANCE_AT` in `MAINTENANCE_TIME_ZONE` (09:00 Europe/Zurich
//! unless set), when few play, the server tidies its data: it settles the
//! matches that heard nothing for 30 minutes, joins the matches one series
//! opened twice, deletes expired profile sessions and replay files no row
//! lists, forgets its own old runs, and has PostgreSQL vacuum and analyze
//! every table. Each run is kept, with what each task did and the
//! database's size after it, for the Maintenance page.
//!
//! Several servers on one database run it once: the first takes an advisory
//! lock, and a daily run in the last 12 hours stops the others. An owner can
//! also start a run from the Maintenance page ([`start`]) whenever none is
//! running; it does not count as the day's.

use std::{
    env,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool, Postgres, pool::PoolConnection, types::Json};
use time::OffsetDateTime;
use tracing::{info, warn};

use crate::{replays::Replays, reports};

pub const VARIABLES: [&str; 2] = ["MAINTENANCE_AT", "MAINTENANCE_TIME_ZONE"];
/// 09:00, when the live server's players sleep or work.
const DEFAULT_AT: i32 = 9 * 60;
const DEFAULT_TIME_ZONE: &str = "Europe/Zurich";
/// Runs shown on the Maintenance page and kept.
const RUNS_KEPT_DAYS: i32 = 90;
/// A daily run this recent stops another server's.
const RAN_WITHIN_HOURS: i32 = 12;
/// A replay file no row lists is deleted once it is this old: a copy being
/// kept is written before its row names it.
const ORPHAN_FILE_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// After a failure to work out the next run, the next try.
const RETRY: Duration = Duration::from_secs(60 * 60);
/// The advisory lock the run holds (`pg_try_advisory_lock`): "WFCMAINT".
const LOCK: i64 = 0x5746_434d_4149_4e54;

/// When the maintenance runs: minutes after midnight in a time zone that
/// PostgreSQL knows (`pg_timezone_names`).
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    minutes: i32,
    time_zone: String,
}

impl Config {
    /// Reads [`VARIABLES`]. `Ok(None)` with `MAINTENANCE_AT=off`.
    pub fn from_env() -> Result<Option<Self>, String> {
        Self::from_vars(|name| env::var(name).ok())
    }

    fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, String> {
        let get = |name: &str| {
            var(name)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let minutes = match get("MAINTENANCE_AT") {
            None => DEFAULT_AT,
            Some(off) if off.eq_ignore_ascii_case("off") => return Ok(None),
            Some(at) => parse_time(&at)
                .ok_or_else(|| format!("MAINTENANCE_AT: {at} is not a time like 09:00, or off"))?,
        };
        let time_zone = get("MAINTENANCE_TIME_ZONE").unwrap_or_else(|| DEFAULT_TIME_ZONE.into());
        Ok(Some(Self { minutes, time_zone }))
    }

    /// For the log and the Maintenance page: `09:00 Europe/Zurich`.
    pub fn describe(&self) -> String {
        format!(
            "{:02}:{:02} {}",
            self.minutes / 60,
            self.minutes % 60,
            self.time_zone
        )
    }
}

/// `HH:MM`, 00:00 to 23:59: minutes after midnight.
fn parse_time(text: &str) -> Option<i32> {
    let (hours, minutes) = text.split_once(':')?;
    let digits = |part: &str, lengths: std::ops::RangeInclusive<usize>| {
        (lengths.contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| part.parse::<i32>().ok())
            .flatten()
    };
    let (hours, minutes) = (digits(hours, 1..=2)?, digits(minutes, 2..=2)?);
    (hours < 24 && minutes < 60).then_some(hours * 60 + minutes)
}

/// The next run: the next `MAINTENANCE_AT` in its time zone, as PostgreSQL
/// works it out (daylight saving time included). An unknown time zone fails.
pub async fn next_run(pool: &PgPool, config: &Config) -> Result<OffsetDateTime, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT ((now() AT TIME ZONE $1)::date + day + make_interval(mins => $2))
                  AT TIME ZONE $1 AS "at!"
           FROM generate_series(0, 1) day
           WHERE ((now() AT TIME ZONE $1)::date + day + make_interval(mins => $2))
                 AT TIME ZONE $1 > now()
           ORDER BY 1
           LIMIT 1"#,
        config.time_zone,
        config.minutes,
    )
    .fetch_one(pool)
    .await
}

/// The next run as the runner worked it out, for the Maintenance page.
static NEXT: Mutex<Option<OffsetDateTime>> = Mutex::new(None);

/// Runs the maintenance at each next run, for good.
pub(crate) async fn run(
    pool: PgPool,
    replays: Option<Arc<Replays>>,
    config: Config,
) -> std::io::Result<()> {
    loop {
        let at = match next_run(&pool, &config).await {
            Ok(at) => at,
            Err(error) => {
                warn!(target: "maintenance", %error, "next run not worked out");
                tokio::time::sleep(RETRY).await;
                continue;
            }
        };
        *NEXT.lock().unwrap() = Some(at);
        let wait = at - OffsetDateTime::now_utc();
        tokio::time::sleep(wait.try_into().unwrap_or(Duration::ZERO)).await;
        log(run_once(&pool, replays.as_deref()).await);
        // Past the minute it ran in: the next run is tomorrow's.
        tokio::time::sleep(Duration::from_secs(61)).await;
    }
}

/// Logs what a run did.
fn log(ran: Result<Option<Vec<Task>>, sqlx::Error>) {
    match ran {
        Ok(Some(tasks)) => {
            for task in &tasks {
                match &task.error {
                    None => {
                        info!(target: "maintenance", task = task.task, count = task.count, bytes = task.bytes, ms = task.ms, "done")
                    }
                    Some(error) => {
                        warn!(target: "maintenance", task = task.task, error, "failed")
                    }
                }
            }
        }
        Ok(None) => info!(target: "maintenance", "running or run already"),
        Err(error) => warn!(target: "maintenance", %error, "not run"),
    }
}

/// What a task did.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Task {
    /// `settle_idle`, `join_split`, `expired_sessions`,
    /// `orphan_replay_files`, `missing_replay_files` (a count, nothing
    /// deleted), `old_runs` or `vacuum`.
    pub task: String,
    /// The rows (or files) it settled, joined or deleted.
    pub count: i64,
    /// The bytes it freed, where it can tell.
    pub bytes: Option<i64>,
    pub ms: i64,
    pub error: Option<String>,
}

/// The day's run, now, unless a run is going on or another server ran the
/// day's in the last 12 hours (`Ok(None)`). Each task runs whatever the ones
/// before did; their outcomes are returned and kept.
pub(crate) async fn run_once(
    pool: &PgPool,
    replays: Option<&Replays>,
) -> Result<Option<Vec<Task>>, sqlx::Error> {
    match Lock::take(pool).await? {
        Some(lock) => lock.run(pool, replays, None).await,
        None => Ok(None),
    }
}

/// A run that `by`, an owner, starts from the Maintenance page, whenever the
/// last one was: false while one is going on. It goes on after the answer,
/// on its own task, and stops no daily run.
pub(crate) async fn start(
    pool: &PgPool,
    replays: Option<Arc<Replays>>,
    by: &str,
) -> Result<bool, sqlx::Error> {
    let Some(lock) = Lock::take(pool).await? else {
        return Ok(false);
    };
    let (pool, by) = (pool.clone(), by.to_owned());
    tokio::spawn(async move { log(lock.run(&pool, replays.as_deref(), Some(&by)).await) });
    Ok(true)
}

/// The advisory lock a run holds, on a connection of its own: closed when
/// it goes, so a run that ends early (a panic) leaves no lock in the pool.
struct Lock(PoolConnection<Postgres>);

impl Lock {
    /// None while another run holds it.
    async fn take(pool: &PgPool) -> Result<Option<Self>, sqlx::Error> {
        let mut conn = pool.acquire().await?;
        conn.close_on_drop();
        let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(LOCK)
            .fetch_one(&mut *conn)
            .await?;
        Ok(locked.then_some(Self(conn)))
    }

    /// Runs the maintenance and lets go of the lock.
    async fn run(
        mut self,
        pool: &PgPool,
        replays: Option<&Replays>,
        by: Option<&str>,
    ) -> Result<Option<Vec<Task>>, sqlx::Error> {
        let ran = run_locked(&mut self.0, pool, replays, by).await;
        let unlocked: Result<bool, _> = sqlx::query_scalar("SELECT pg_advisory_unlock($1)")
            .bind(LOCK)
            .fetch_one(&mut *self.0)
            .await;
        if let Err(error) = unlocked {
            // The lock goes with the connection.
            warn!(target: "maintenance", %error, "lock not released");
        }
        ran
    }
}

async fn run_locked(
    conn: &mut PgConnection,
    pool: &PgPool,
    replays: Option<&Replays>,
    by: Option<&str>,
) -> Result<Option<Vec<Task>>, sqlx::Error> {
    if by.is_none() {
        let recent = sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM maintenance_runs
                              WHERE started_by IS NULL
                                AND started_at > now() - make_interval(hours => $1))
                      AS "recent!""#,
            RAN_WITHIN_HOURS,
        )
        .fetch_one(&mut *conn)
        .await?;
        if recent {
            return Ok(None);
        }
    }
    let run_id = sqlx::query_scalar!(
        "INSERT INTO maintenance_runs (started_by) VALUES ($1) RETURNING run_id",
        by,
    )
    .fetch_one(&mut *conn)
    .await?;
    info!(target: "maintenance", run_id, by, "begins");

    let mut tasks = Vec::new();
    tasks.push(
        task("settle_idle", async {
            Ok((reports::settle_idle(pool).await? as i64, None))
        })
        .await,
    );
    tasks.push(
        task("join_split", async {
            let (joined, dropped) = reports::join_split(pool).await?;
            if let Some(replays) = replays {
                replays.forget(dropped).await;
            }
            Ok((joined as i64, None))
        })
        .await,
    );
    tasks.push(
        task("expired_sessions", async {
            let deleted = sqlx::query!("DELETE FROM player_sessions WHERE expires_at < now()")
                .execute(pool)
                .await?
                .rows_affected();
            Ok((deleted as i64, None))
        })
        .await,
    );
    if let Some(replays) = replays {
        let mut missing = 0;
        tasks.push(
            task("orphan_replay_files", async {
                let swept = replays
                    .sweep_orphans(pool, ORPHAN_FILE_AGE)
                    .await
                    .map_err(|error| error.to_string())?;
                missing = swept.missing;
                Ok((swept.files as i64, Some(swept.bytes as i64)))
            })
            .await,
        );
        if missing > 0 {
            // Not deleted: their rows stay for whoever looks into it.
            tasks.push(Task {
                task: "missing_replay_files".into(),
                count: missing as i64,
                bytes: None,
                ms: 0,
                error: None,
            });
        }
    }
    tasks.push(
        task("old_runs", async {
            let deleted = sqlx::query!(
                "DELETE FROM maintenance_runs WHERE started_at < now() - make_interval(days => $1)",
                RUNS_KEPT_DAYS,
            )
            .execute(pool)
            .await?
            .rows_affected();
            Ok((deleted as i64, None))
        })
        .await,
    );
    // Outside a transaction, on the run's own connection. SKIP_LOCKED passes
    // a table someone holds a lock on; autovacuum gets it later.
    let before = size(&mut *conn).await?;
    let vacuum = sqlx::query("VACUUM (ANALYZE, SKIP_LOCKED)").execute(&mut *conn);
    tasks.push(
        task("vacuum", async {
            vacuum.await.map(|_| (0, None)).map_err(Into::into)
        })
        .await,
    );
    let after = size(&mut *conn).await?;
    if let Some(vacuum) = tasks.last_mut() {
        vacuum.bytes = Some(before - after);
    }

    sqlx::query!(
        "UPDATE maintenance_runs SET finished_at = now(), tasks = $2, size_bytes = $3
         WHERE run_id = $1",
        run_id,
        Json(&tasks) as _,
        after,
    )
    .execute(&mut *conn)
    .await?;
    Ok(Some(tasks))
}

async fn size(conn: &mut PgConnection) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar!(r#"SELECT pg_database_size(current_database()) AS "size!""#)
        .fetch_one(conn)
        .await
}

/// A task's failure, for its row.
struct Failed(String);

impl From<sqlx::Error> for Failed {
    fn from(error: sqlx::Error) -> Self {
        Self(error.to_string())
    }
}

impl From<String> for Failed {
    fn from(error: String) -> Self {
        Self(error)
    }
}

/// Runs `work` (its count and the bytes it freed) and times it.
async fn task(name: &str, work: impl Future<Output = Result<(i64, Option<i64>), Failed>>) -> Task {
    let started = Instant::now();
    let done = work.await;
    let ms = started.elapsed().as_millis() as i64;
    match done {
        Ok((count, bytes)) => Task {
            task: name.into(),
            count,
            bytes,
            ms,
            error: None,
        },
        Err(Failed(error)) => Task {
            task: name.into(),
            count: 0,
            bytes: None,
            ms,
            error: Some(error),
        },
    }
}

/// A run, for the Maintenance page.
#[derive(Debug, Serialize)]
pub(crate) struct Run {
    #[serde(with = "time::serde::rfc3339")]
    started_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    finished_at: Option<OffsetDateTime>,
    /// The owner who started it; none for a daily run.
    started_by: Option<String>,
    size_bytes: Option<i64>,
    tasks: Vec<Task>,
}

/// The daily maintenance for the Maintenance page: when it runs and its
/// runs, the latest first.
#[derive(Debug, Serialize)]
pub(crate) struct Status {
    /// `09:00 Europe/Zurich`; none when it is off.
    at: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    next_at: Option<OffsetDateTime>,
    /// Whether a run is going on, on any server: its lock is held.
    running: bool,
    runs: Vec<Run>,
}

pub(crate) async fn status(
    conn: &mut PgConnection,
    at: Option<String>,
) -> Result<Status, sqlx::Error> {
    let runs = sqlx::query!(
        r#"SELECT started_at, finished_at, started_by, size_bytes,
                  tasks AS "tasks: Json<Vec<Task>>"
           FROM maintenance_runs ORDER BY started_at DESC LIMIT 30"#
    )
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .map(|row| Run {
        started_at: row.started_at,
        finished_at: row.finished_at,
        started_by: row.started_by,
        size_bytes: row.size_bytes,
        tasks: row.tasks.0,
    })
    .collect();
    let running = running(conn).await?;
    Ok(Status {
        next_at: at.as_ref().and(*NEXT.lock().unwrap()),
        at,
        running,
        runs,
    })
}

/// Whether [`LOCK`] is held in this database: a bigint advisory lock is its
/// high half in `classid`, its low half in `objid`.
async fn running(conn: &mut PgConnection) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (
               SELECT 1 FROM pg_locks
               WHERE locktype = 'advisory' AND granted AND objsubid = 1
                 AND database = (SELECT oid FROM pg_database
                                 WHERE datname = current_database())
                 AND classid::bigint = $1::bigint >> 32
                 AND objid::bigint = $1::bigint & 4294967295) AS "running!""#,
        LOCK,
    )
    .fetch_one(conn)
    .await
}

/// When it runs, as the server was started with: none when off.
static AT: Mutex<Option<String>> = Mutex::new(None);

/// Notes when the maintenance runs, for [`described`].
pub fn note(config: Option<&Config>) {
    *AT.lock().unwrap() = config.map(Config::describe);
}

/// When the maintenance runs (`09:00 Europe/Zurich`), none when off.
pub fn described() -> Option<String> {
    AT.lock().unwrap().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(vars: &[(&str, &str)]) -> Result<Option<Config>, String> {
        Config::from_vars(|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn it_runs_at_9_in_zurich_unless_set() {
        assert_eq!(
            config(&[]).unwrap().unwrap().describe(),
            "09:00 Europe/Zurich"
        );
        let set = config(&[("MAINTENANCE_AT", "4:30"), ("MAINTENANCE_TIME_ZONE", "UTC")]);
        assert_eq!(set.unwrap().unwrap().describe(), "04:30 UTC");
        assert_eq!(config(&[("MAINTENANCE_AT", "Off")]).unwrap(), None);
        for wrong in ["24:00", "9", "09:60", "nine", "09:5x", "-1:00", "09:000"] {
            assert!(config(&[("MAINTENANCE_AT", wrong)]).is_err(), "{wrong}");
        }
    }

    #[sqlx::test]
    async fn the_next_run_is_the_next_time_in_its_zone(pool: PgPool) {
        let config = config(&[("MAINTENANCE_AT", "09:00")]).unwrap().unwrap();
        let at = next_run(&pool, &config).await.unwrap();
        let now = OffsetDateTime::now_utc();
        assert!(at > now && at - now <= time::Duration::days(1), "{at}");
        // 09:00 in Zurich is 08:00 or 07:00 UTC.
        assert!([7, 8].contains(&at.hour()), "{at}");
        assert_eq!(at.minute(), 0);
        let wrong = Config {
            minutes: 0,
            time_zone: "Mars/Olympus".into(),
        };
        assert!(next_run(&pool, &wrong).await.is_err());
    }

    #[sqlx::test]
    async fn a_run_tidies_once_and_keeps_what_it_did(pool: PgPool) {
        let player = sqlx::query_scalar!(
            "INSERT INTO players (display_name) VALUES ('Anosch') RETURNING player_id"
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        for (hash, expires) in [(1u8, "-1 day"), (2, "1 day")] {
            sqlx::query!(
                "INSERT INTO player_sessions (token_hash, player_id, expires_at)
                 VALUES ($1, $2, now() + $3::text::interval)",
                vec![hash; 32],
                player,
                expires,
            )
            .execute(&pool)
            .await
            .unwrap();
        }

        let tasks = run_once(&pool, None).await.unwrap().unwrap();
        let names: Vec<&str> = tasks.iter().map(|task| task.task.as_str()).collect();
        assert_eq!(
            names,
            [
                "settle_idle",
                "join_split",
                "expired_sessions",
                "old_runs",
                "vacuum"
            ]
        );
        assert!(tasks.iter().all(|task| task.error.is_none()), "{tasks:?}");
        assert_eq!(tasks[2].count, 1);
        let left = sqlx::query_scalar!(r#"SELECT count(*) AS "count!" FROM player_sessions"#)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 1);

        // Another server, or a restart, the same day: nothing.
        assert_eq!(run_once(&pool, None).await.unwrap(), None);
        let mut conn = pool.acquire().await.unwrap();
        let status = status(&mut conn, Some("09:00 Europe/Zurich".into()))
            .await
            .unwrap();
        assert_eq!(status.runs.len(), 1);
        assert_eq!(status.runs[0].tasks, tasks);
        assert!(status.runs[0].size_bytes.unwrap() > 0);
    }

    #[sqlx::test]
    async fn an_owner_runs_it_any_time_and_the_day_keeps_its_run(pool: PgPool) {
        const OWNER: &str = "owner@example.com";
        let mut conn = pool.acquire().await.unwrap();
        // While a run holds the lock, the page says so and none starts.
        let lock = Lock::take(&pool).await.unwrap().unwrap();
        assert!(status(&mut conn, None).await.unwrap().running);
        assert!(!start(&pool, None, OWNER).await.unwrap());
        assert_eq!(run_once(&pool, None).await.unwrap(), None);
        lock.run(&pool, None, Some(OWNER)).await.unwrap().unwrap();
        let after = status(&mut conn, None).await.unwrap();
        assert!(!after.running);
        assert_eq!(after.runs[0].started_by.as_deref(), Some(OWNER));

        // An owner's run is not the day's, but the day's stops the next one.
        assert!(run_once(&pool, None).await.unwrap().is_some());
        assert_eq!(run_once(&pool, None).await.unwrap(), None);

        // An owner's run goes on after the answer, whenever the last one was.
        assert!(start(&pool, None, OWNER).await.unwrap());
        let mut waited = 0;
        let runs = loop {
            let status = status(&mut conn, None).await.unwrap();
            if !status.running && status.runs.iter().all(|run| run.finished_at.is_some()) {
                break status.runs;
            }
            waited += 1;
            assert!(waited < 200, "{status:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let by: Vec<_> = runs.iter().map(|run| run.started_by.as_deref()).collect();
        assert_eq!(by, [Some(OWNER), None, Some(OWNER)]);
    }
}
