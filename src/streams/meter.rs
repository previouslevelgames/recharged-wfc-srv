//! What the streams send, for the dashboard's Streams page and the
//! Monitoring page's timeline (docs/reports.md, "Streams"): the seats held
//! (anyone's live streams, the admins', the replays downloaded), the bytes
//! sent (at the live edge, to spectators who catch up, of replays), the
//! joins, the refusals and the streams an owner ended.
//!
//! Every [`EVERY`] a point for the page's chart of the last [`RECENT`],
//! kept in memory; once a minute a sample in `stream_samples`, one per server
//! (each counts its own spectators, as `crate::online` counts its players),
//! kept [`KEPT_DAYS`] days.

use std::{
    collections::VecDeque,
    sync::{
        Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use serde::Serialize;
use sqlx::PgPool;
use time::OffsetDateTime;

use super::seats::{Counts, Tally};

/// A point this often.
pub const EVERY: Duration = Duration::from_secs(5);
/// The points kept for the Streams page.
pub const RECENT: Duration = Duration::from_secs(15 * 60);
/// The days the minute samples are kept.
pub const KEPT_DAYS: i32 = 30;
/// The history's span and the width of its columns.
pub const HISTORY_HOURS: i64 = 48;
pub const HISTORY_MINUTES: i32 = 10;

/// What bytes went for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    /// A live stream at its edge: what was played since its spectator's last
    /// bytes, and the frames between the games' bytes.
    Live,
    /// A live stream's game for a spectator who catches up with it.
    CatchUp,
    /// A kept replay: downloaded, or a game of a set's recording.
    Replay,
}

#[derive(Default)]
pub(crate) struct Meter {
    live: AtomicU64,
    catch_up: AtomicU64,
    replay: AtomicU64,
    replays: AtomicU32,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    last: Option<Instant>,
    points: VecDeque<Point>,
    minute: Option<Minute>,
}

/// The streams over [`EVERY`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Point {
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// The most held at once.
    #[serde(flatten)]
    pub peak: Counts,
    /// Bytes a second.
    pub live: u64,
    pub catch_up: u64,
    pub replay: u64,
    pub joins: u32,
    pub refused: u32,
    pub ended: u32,
    pub replays: u32,
    /// The games the server holds the streams of, and their bytes.
    pub games: u32,
    pub held: u64,
}

/// A minute of points, as `stream_samples` keeps it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Minute {
    pub at: OffsetDateTime,
    pub peak: Counts,
    pub joins: u32,
    pub refused: u32,
    pub ended: u32,
    pub replays: u32,
    /// Bytes.
    pub live: u64,
    pub catch_up: u64,
    pub replay: u64,
    pub games: u32,
}

impl Minute {
    fn starting(at: OffsetDateTime) -> Self {
        Self {
            at,
            peak: Counts::default(),
            joins: 0,
            refused: 0,
            ended: 0,
            replays: 0,
            live: 0,
            catch_up: 0,
            replay: 0,
            games: 0,
        }
    }
}

impl Meter {
    /// `bytes` went for `what`.
    pub fn sent(&self, what: Sent, bytes: usize) {
        let counter = match what {
            Sent::Live => &self.live,
            Sent::CatchUp => &self.catch_up,
            Sent::Replay => &self.replay,
        };
        counter.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// A kept replay began to go.
    pub fn replay_sent(&self) {
        self.replays.fetch_add(1, Ordering::Relaxed);
    }

    /// The point of the time since the last; the minute it ends, once the
    /// next began (to be kept).
    pub fn tick(&self, tally: Tally, games: u32, held: usize) -> Option<Minute> {
        let now = OffsetDateTime::now_utc();
        self.tick_at(Instant::now(), now, tally, games, held)
    }

    fn tick_at(
        &self,
        instant: Instant,
        now: OffsetDateTime,
        tally: Tally,
        games: u32,
        held: usize,
    ) -> Option<Minute> {
        let live = self.live.swap(0, Ordering::Relaxed);
        let catch_up = self.catch_up.swap(0, Ordering::Relaxed);
        let replay = self.replay.swap(0, Ordering::Relaxed);
        let replays = self.replays.swap(0, Ordering::Relaxed);
        let mut state = self.state.lock().unwrap();
        let seconds = state
            .last
            .map_or(EVERY, |last| instant.duration_since(last))
            .as_secs_f64()
            .max(0.001);
        state.last = Some(instant);
        let rate = |bytes: u64| (bytes as f64 / seconds).round() as u64;
        state.points.push_back(Point {
            at: now,
            peak: tally.peak,
            live: rate(live),
            catch_up: rate(catch_up),
            replay: rate(replay),
            joins: tally.joins,
            refused: tally.refused,
            ended: tally.ended,
            replays,
            games,
            held: held as u64,
        });
        while state
            .points
            .front()
            .is_some_and(|point| now - point.at > RECENT)
        {
            state.points.pop_front();
        }
        let at = now
            .replace_second(0)
            .unwrap()
            .replace_nanosecond(0)
            .unwrap();
        let finished = match state.minute {
            Some(minute) if minute.at != at => state.minute.replace(Minute::starting(at)),
            Some(_) => None,
            None => {
                state.minute = Some(Minute::starting(at));
                None
            }
        };
        let minute = state.minute.as_mut().unwrap();
        minute.peak = Counts {
            spectators: minute.peak.spectators.max(tally.peak.spectators),
            admins: minute.peak.admins.max(tally.peak.admins),
            downloads: minute.peak.downloads.max(tally.peak.downloads),
        };
        minute.joins += tally.joins;
        minute.refused += tally.refused;
        minute.ended += tally.ended;
        minute.replays += replays;
        minute.live += live;
        minute.catch_up += catch_up;
        minute.replay += replay;
        minute.games = minute.games.max(games);
        finished
    }

    /// The points of the last [`RECENT`], the oldest first.
    pub fn recent(&self) -> Vec<Point> {
        self.state.lock().unwrap().points.iter().copied().collect()
    }

    /// The last point, if there is one yet.
    #[cfg(test)]
    pub fn latest(&self) -> Option<Point> {
        self.state.lock().unwrap().points.back().copied()
    }
}

/// Keeps `minute` as this server's (another sample of the same minute, after
/// a restart, adds to it), and drops those older than [`KEPT_DAYS`].
pub async fn store(pool: &PgPool, server: &str, minute: &Minute) -> Result<(), sqlx::Error> {
    let int = |count: u32| i32::try_from(count).unwrap_or(i32::MAX);
    let big = |bytes: u64| i64::try_from(bytes).unwrap_or(i64::MAX);
    sqlx::query!(
        "INSERT INTO stream_samples (at, server, spectators, admins, downloads, joins, refused,
                                     ended, replays, live_bytes, catch_up_bytes, replay_bytes,
                                     games)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
         ON CONFLICT (at, server) DO UPDATE
         SET spectators = greatest(stream_samples.spectators, excluded.spectators),
             admins = greatest(stream_samples.admins, excluded.admins),
             downloads = greatest(stream_samples.downloads, excluded.downloads),
             joins = stream_samples.joins + excluded.joins,
             refused = stream_samples.refused + excluded.refused,
             ended = stream_samples.ended + excluded.ended,
             replays = stream_samples.replays + excluded.replays,
             live_bytes = stream_samples.live_bytes + excluded.live_bytes,
             catch_up_bytes = stream_samples.catch_up_bytes + excluded.catch_up_bytes,
             replay_bytes = stream_samples.replay_bytes + excluded.replay_bytes,
             games = greatest(stream_samples.games, excluded.games)",
        minute.at,
        server,
        int(minute.peak.spectators),
        int(minute.peak.admins),
        int(minute.peak.downloads),
        int(minute.joins),
        int(minute.refused),
        int(minute.ended),
        int(minute.replays),
        big(minute.live),
        big(minute.catch_up),
        big(minute.replay),
        int(minute.games),
    )
    .execute(pool)
    .await?;
    sqlx::query!(
        "DELETE FROM stream_samples WHERE at < now() - make_interval(days => $1)",
        KEPT_DAYS,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// A column of the history: every server's minutes added up, the most held
/// in one of them, the rest over the column.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Column {
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub spectators: i32,
    pub admins: i32,
    pub downloads: i32,
    pub joins: i64,
    pub refused: i64,
    pub ended: i64,
    pub replays: i64,
    /// Bytes a second, over the minutes sampled.
    pub live: f64,
    pub catch_up: f64,
    pub replay: f64,
    pub games: i32,
}

/// The last [`HISTORY_HOURS`] in columns of [`HISTORY_MINUTES`], the oldest
/// first; a column without samples is not there.
pub async fn history(pool: &PgPool) -> Result<Vec<Column>, sqlx::Error> {
    let from = OffsetDateTime::now_utc() - time::Duration::hours(HISTORY_HOURS);
    sqlx::query_as!(
        Column,
        r#"WITH minutes AS (
               SELECT at, sum(spectators)::integer AS spectators, sum(admins)::integer AS admins,
                      sum(downloads)::integer AS downloads, sum(joins) AS joins,
                      sum(refused) AS refused, sum(ended) AS ended, sum(replays) AS replays,
                      sum(live_bytes) AS live, sum(catch_up_bytes) AS catch_up,
                      sum(replay_bytes) AS replay, sum(games)::integer AS games
               FROM stream_samples WHERE at >= $1 GROUP BY at)
           SELECT date_bin(make_interval(mins => $2), at, TIMESTAMPTZ '1970-01-01 00:00:00+00') AS "at!",
                  max(spectators) AS "spectators!", max(admins) AS "admins!",
                  max(downloads) AS "downloads!", sum(joins)::bigint AS "joins!",
                  sum(refused)::bigint AS "refused!", sum(ended)::bigint AS "ended!",
                  sum(replays)::bigint AS "replays!",
                  (sum(live) / (count(*) * 60))::float8 AS "live!",
                  (sum(catch_up) / (count(*) * 60))::float8 AS "catch_up!",
                  (sum(replay) / (count(*) * 60))::float8 AS "replay!",
                  max(games) AS "games!"
           FROM minutes
           GROUP BY 1 ORDER BY 1"#,
        from,
        HISTORY_MINUTES,
    )
    .fetch_all(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tally(spectators: u32, joins: u32) -> Tally {
        Tally {
            peak: Counts {
                spectators,
                admins: 1,
                downloads: 0,
            },
            joins,
            refused: 1,
            ended: 0,
        }
    }

    #[test]
    fn points_and_minutes() {
        let meter = Meter::default();
        let start = Instant::now();
        let minute = OffsetDateTime::from_unix_timestamp(1_800_000_000 / 60 * 60).unwrap();
        let at = |seconds: i64| minute + time::Duration::seconds(seconds);
        meter.sent(Sent::Live, 1000);
        meter.sent(Sent::CatchUp, 50_000);
        meter.replay_sent();
        meter.sent(Sent::Replay, 4000);
        assert_eq!(meter.tick_at(start, at(5), tally(3, 2), 1, 9000), None);
        let point = meter.latest().unwrap();
        // The first point counts over [`EVERY`].
        assert_eq!(
            (point.live, point.catch_up, point.replay, point.replays),
            (200, 10_000, 800, 1)
        );
        meter.sent(Sent::Live, 500);
        assert_eq!(
            meter.tick_at(start + EVERY * 2, at(15), tally(5, 1), 2, 9500),
            None
        );
        assert_eq!(meter.latest().unwrap().live, 50, "over ten seconds");
        // The next minute: the last one is done.
        let done = meter
            .tick_at(start + EVERY * 3, at(62), tally(1, 0), 1, 0)
            .unwrap();
        assert_eq!(
            (
                done.at,
                done.peak.spectators,
                done.peak.admins,
                done.joins,
                done.refused,
                done.replays,
                done.live,
                done.catch_up,
                done.replay,
                done.games
            ),
            (minute, 5, 1, 3, 2, 1, 1500, 50_000, 4000, 2)
        );
        assert_eq!(meter.recent().len(), 3);
        // Points older than [`RECENT`] go.
        meter.tick_at(start + RECENT, at(62) + RECENT, tally(0, 0), 0, 0);
        assert_eq!(meter.recent().len(), 2);
    }

    #[sqlx::test]
    async fn minutes_are_kept_and_add_up_in_columns(pool: PgPool) {
        let now = OffsetDateTime::now_utc();
        let span = i64::from(HISTORY_MINUTES) * 60;
        let base = now.unix_timestamp() / span * span - span;
        let at = |seconds: i64| OffsetDateTime::from_unix_timestamp(base + seconds).unwrap();
        let minute = |seconds, spectators, live| Minute {
            peak: Counts {
                spectators,
                admins: 0,
                downloads: 1,
            },
            joins: 2,
            live,
            ..Minute::starting(at(seconds))
        };
        store(&pool, "a", &minute(0, 3, 6000)).await.unwrap();
        store(&pool, "b", &minute(0, 4, 6000)).await.unwrap();
        // The same minute again (a restart): the most held, the sum sent.
        store(&pool, "a", &minute(0, 2, 6000)).await.unwrap();
        store(&pool, "a", &minute(60, 5, 0)).await.unwrap();
        store(&pool, "a", &minute(span, 1, 600)).await.unwrap();
        let columns = history(&pool).await.unwrap();
        let first = &columns[0];
        assert_eq!(first.at, at(0));
        // Minute 0: 3 + 4 spectators, 18 000 bytes; minute 60: 5, 0 bytes.
        assert_eq!((first.spectators, first.downloads), (7, 2));
        assert_eq!((first.joins, first.live), (8, 18_000.0 / 120.0));
        assert_eq!((columns[1].spectators, columns[1].live), (1, 10.0));
    }
}
