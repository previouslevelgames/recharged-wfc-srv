//! The Maintenance page: operations on the server's data that cannot be
//! undone, so each one asks twice. A first request arms it and answers with
//! what it would delete; only a second one runs it, from the same admin
//! within [`CONFIRM_TTL`], with the first one's token and the operation's
//! phrase typed out ([`Confirmations`]). For now, wiping the leaderboards.
//! Switches that can be turned back, like test sign-in, change at once, and
//! so does the launcher's message.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use rand::distr::{Alphanumeric, SampleString};
use serde::Serialize;
use sqlx::PgPool;
use time::OffsetDateTime;

use crate::{
    gpcm::Gpcm,
    launcher_message::{self, MAX_LENGTH, Posted},
    streams::{self, SeatLimits, SetLimits, Streams},
    switches::{self, Switch},
};

/// How long an armed operation waits for its confirmation.
const CONFIRM_TTL: Duration = Duration::from_secs(5 * 60);
/// Alphanumeric tokens of ~256 bits, like the session ids.
const TOKEN_LEN: usize = 43;

#[derive(Serialize)]
pub struct Maintenance {
    leaderboards: Leaderboards,
    /// None on a server without profiles.
    test_sign_in: Option<TestSignIn>,
    /// None on a server without profiles, whose launchers get no message.
    launcher_message: Option<LauncherMessage>,
    /// None without profiles with a mariostrikers.gg key.
    mariostrikers_reports: Option<MarioStrikersReports>,
    /// None on a server that keeps no replays, whose games do not stream.
    stream_seats: Option<StreamSeats>,
}

/// The spectators' seats (docs/reports.md, "Seats"): the limits in force,
/// the owner's last change and the seats taken now.
#[derive(Debug, Serialize)]
pub struct StreamSeats {
    pub limits: SeatLimits,
    pub set: Option<SetLimits>,
    pub taken: u32,
    /// The largest limit there may be.
    pub most: u32,
}

pub async fn stream_seats(pool: &PgPool, streams: &Streams) -> Result<StreamSeats, sqlx::Error> {
    Ok(StreamSeats {
        limits: streams.seats.limits(),
        set: streams::stored_seat_limits(pool).await?,
        taken: streams.seats.taken(),
        most: streams::MOST_SEATS,
    })
}

/// RANKED results sent to mariostrikers.gg (docs/reports.md,
/// "mariostrikers.gg"): off until an owner switches them on.
#[derive(Debug, Serialize)]
pub struct MarioStrikersReports {
    pub enabled: bool,
    /// The owner's last switch: reports go for matches ended since.
    pub switch: Option<Switch>,
    /// Rows of `mariostrikers_reports` by state.
    pub waiting: i64,
    pub sent: i64,
    pub refused: i64,
    pub failed: i64,
    /// The latest rows, the newest first.
    pub latest: Vec<SentReport>,
}

#[derive(Debug, Serialize)]
pub struct SentReport {
    pub online_match_id: i64,
    pub report_id: String,
    pub state: String,
    pub site_status: Option<String>,
    pub tries: i32,
    pub error: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub made_at: OffsetDateTime,
}

/// The rows shown of `mariostrikers_reports`.
const LATEST_REPORTS: i64 = 10;

pub async fn mariostrikers_reports(pool: &PgPool) -> Result<MarioStrikersReports, sqlx::Error> {
    let switch = switches::get(pool, switches::MARIOSTRIKERS_REPORTS).await?;
    let counts = sqlx::query!(
        r#"SELECT count(*) FILTER (WHERE state = 'waiting') AS "waiting!",
                  count(*) FILTER (WHERE state = 'sent') AS "sent!",
                  count(*) FILTER (WHERE state = 'refused') AS "refused!",
                  count(*) FILTER (WHERE state = 'failed') AS "failed!"
           FROM mariostrikers_reports"#
    )
    .fetch_one(pool)
    .await?;
    let latest = sqlx::query_as!(
        SentReport,
        "SELECT online_match_id, report_id, state, site_status, tries, error, made_at
         FROM mariostrikers_reports ORDER BY made_at DESC, online_match_id DESC LIMIT $1",
        LATEST_REPORTS,
    )
    .fetch_all(pool)
    .await?;
    Ok(MarioStrikersReports {
        enabled: switch.as_ref().is_some_and(|switch| switch.enabled),
        switch,
        waiting: counts.waiting,
        sent: counts.sent,
        refused: counts.refused,
        failed: counts.failed,
        latest,
    })
}

/// The message on the launcher's Play page.
#[derive(Debug, Serialize)]
pub struct LauncherMessage {
    /// The one the launcher shows now.
    pub current: Option<Posted>,
    /// The longest message, in characters.
    pub max_length: usize,
}

pub async fn launcher_message(pool: &PgPool) -> Result<LauncherMessage, sqlx::Error> {
    Ok(LauncherMessage {
        current: launcher_message::current(pool).await?,
        max_length: MAX_LENGTH,
    })
}

/// Sign-in with a name alone, without Discord (docs/profiles.md).
#[derive(Debug, Serialize)]
pub struct TestSignIn {
    pub enabled: bool,
    /// `PROFILES_TEST_SIGN_IN`: what stands until an owner switches it.
    pub default: bool,
    /// The owner's last switch.
    pub switch: Option<Switch>,
}

pub async fn test_sign_in(pool: &PgPool, default: bool) -> Result<TestSignIn, sqlx::Error> {
    let switch = switches::get(pool, switches::TEST_SIGN_IN).await?;
    Ok(TestSignIn {
        enabled: switch.as_ref().map_or(default, |switch| switch.enabled),
        default,
        switch,
    })
}

/// What wiping the leaderboards deletes, and whom it misses for a while.
#[derive(Serialize)]
pub struct Leaderboards {
    /// Rows of `scores`: every board's standings.
    entries: i64,
    /// Profiles with a row in either table.
    players: i64,
    /// Rows of `past_scores`: how ended seasons and days came out.
    past_entries: i64,
    /// Games logged in now. They keep their totals and put them back after
    /// their next match; at their next login they find no row of their own
    /// and start again from 0 (docs/gamestats2.md, "Seasons").
    online: usize,
}

/// What a wipe deleted.
#[derive(Debug, Serialize)]
pub struct Wiped {
    scores: u64,
    past_scores: u64,
}

/// `test_sign_in`: `PROFILES_TEST_SIGN_IN` while profiles run;
/// `mariostrikers`: whether they run with a mariostrikers.gg key.
pub async fn read(
    pool: &PgPool,
    gpcm: &Gpcm,
    test_sign_in: Option<bool>,
    mariostrikers: bool,
    streams: Option<&Streams>,
) -> Result<Maintenance, sqlx::Error> {
    let (test_sign_in, launcher_message) = match test_sign_in {
        Some(default) => (
            Some(self::test_sign_in(pool, default).await?),
            Some(self::launcher_message(pool).await?),
        ),
        None => (None, None),
    };
    Ok(Maintenance {
        leaderboards: leaderboards(pool, gpcm).await?,
        test_sign_in,
        launcher_message,
        mariostrikers_reports: if mariostrikers {
            Some(mariostrikers_reports(pool).await?)
        } else {
            None
        },
        stream_seats: match streams {
            Some(streams) => Some(stream_seats(pool, streams).await?),
            None => None,
        },
    })
}

pub async fn leaderboards(pool: &PgPool, gpcm: &Gpcm) -> Result<Leaderboards, sqlx::Error> {
    let row = sqlx::query!(
        r#"SELECT (SELECT count(*) FROM scores) AS "entries!",
                  (SELECT count(*) FROM (SELECT profile_id FROM scores
                                         UNION SELECT profile_id FROM past_scores) p) AS "players!",
                  (SELECT count(*) FROM past_scores) AS "past_entries!""#
    )
    .fetch_one(pool)
    .await?;
    Ok(Leaderboards {
        entries: row.entries,
        players: row.players,
        past_entries: row.past_entries,
        online: gpcm.presence().len(),
    })
}

/// Deletes every board's scores and every ended season's, together, and
/// the puts that made them.
pub async fn wipe_leaderboards(pool: &PgPool) -> Result<Wiped, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let scores = sqlx::query!("DELETE FROM scores")
        .execute(&mut *tx)
        .await?
        .rows_affected();
    let past_scores = sqlx::query!("DELETE FROM past_scores")
        .execute(&mut *tx)
        .await?
        .rows_affected();
    // The puts that made them: counting the boards again starts from nothing.
    sqlx::query!("DELETE FROM score_puts")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Wiped {
        scores,
        past_scores,
    })
}

/// An operation of the Maintenance page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    WipeLeaderboards,
    /// A player merged into another (Players).
    MergePlayers {
        from: i64,
        into: i64,
    },
    /// The player of a WFC profile deleted, with every row of their
    /// profiles, and their consoles and sign-ins banned (Players).
    DeletePlayer {
        profile_id: i32,
    },
    /// A tournament deleted with everything of it (Tournaments).
    DeleteTournament {
        id: i64,
    },
}

impl Operation {
    /// What the admin types out to confirm it.
    pub fn phrase(self) -> &'static str {
        match self {
            Self::WipeLeaderboards => "wipe all leaderboards",
            Self::MergePlayers { .. } => "merge these players",
            Self::DeletePlayer { .. } => "delete and ban this player",
            Self::DeleteTournament { .. } => "delete this tournament",
        }
    }
}

/// The answer to an operation's first ask: what the second one sends back.
#[derive(Serialize)]
pub struct Asked<T> {
    token: String,
    phrase: &'static str,
    #[serde(with = "time::serde::rfc3339")]
    expires_at: OffsetDateTime,
    /// What the operation would change now.
    impact: T,
}

/// Why a confirmation was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No such token for this admin and operation, or it expired or served
    /// already.
    Expired,
    /// The typed phrase is not the operation's.
    Phrase,
}

/// Operations armed and waiting for their confirmation, by token. A plain
/// `std` mutex: it is never held across an `.await`.
#[derive(Default)]
pub struct Confirmations {
    armed: Mutex<HashMap<String, Armed>>,
}

struct Armed {
    operation: Operation,
    email: String,
    expires: Instant,
}

impl Confirmations {
    /// Arms `operation` for `email`, which would change `impact`.
    pub fn arm<T>(&self, operation: Operation, email: &str, impact: T) -> Asked<T> {
        let token = Alphanumeric.sample_string(&mut rand::rng(), TOKEN_LEN);
        let now = Instant::now();
        let mut armed = self.armed.lock().unwrap();
        armed.retain(|_, armed| now < armed.expires);
        armed.insert(
            token.clone(),
            Armed {
                operation,
                email: email.to_owned(),
                expires: now + CONFIRM_TTL,
            },
        );
        Asked {
            token,
            phrase: operation.phrase(),
            expires_at: OffsetDateTime::now_utc() + CONFIRM_TTL,
            impact,
        }
    }

    /// Whether `token` armed `operation` for `email`, unexpired, and `typed`
    /// is its phrase. A token serves once, whatever the answer.
    pub fn confirm(
        &self,
        operation: Operation,
        email: &str,
        token: &str,
        typed: &str,
    ) -> Result<(), Refusal> {
        let armed = self.armed.lock().unwrap().remove(token);
        match armed {
            Some(armed)
                if armed.operation == operation
                    && armed.email == email
                    && Instant::now() < armed.expires =>
            {
                if typed.trim() == operation.phrase() {
                    Ok(())
                } else {
                    Err(Refusal::Phrase)
                }
            }
            _ => Err(Refusal::Expired),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADMIN: &str = "admin@example.com";
    const PHRASE: &str = "wipe all leaderboards";

    #[test]
    fn a_token_confirms_once_for_its_admin_and_phrase() {
        let confirmations = Confirmations::default();
        let wipe = Operation::WipeLeaderboards;

        let token = confirmations.arm(wipe, ADMIN, ()).token;
        assert_eq!(token.len(), TOKEN_LEN);
        assert_eq!(confirmations.confirm(wipe, ADMIN, &token, PHRASE), Ok(()));
        assert_eq!(
            confirmations.confirm(wipe, ADMIN, &token, PHRASE),
            Err(Refusal::Expired),
            "served already"
        );

        let token = confirmations.arm(wipe, ADMIN, ()).token;
        assert_eq!(
            confirmations.confirm(wipe, "second@example.com", &token, PHRASE),
            Err(Refusal::Expired),
            "another admin's"
        );

        let token = confirmations.arm(wipe, ADMIN, ()).token;
        assert_eq!(
            confirmations.confirm(wipe, ADMIN, &token, "wipe all"),
            Err(Refusal::Phrase)
        );
        assert_eq!(
            confirmations.confirm(wipe, ADMIN, &token, PHRASE),
            Err(Refusal::Expired),
            "a wrong phrase uses the token up"
        );

        assert_eq!(
            confirmations.confirm(wipe, ADMIN, "made-up", PHRASE),
            Err(Refusal::Expired)
        );
    }

    #[test]
    fn a_token_expires() {
        let confirmations = Confirmations::default();
        let wipe = Operation::WipeLeaderboards;
        let token = confirmations.arm(wipe, ADMIN, ()).token;
        confirmations
            .armed
            .lock()
            .unwrap()
            .get_mut(&token)
            .unwrap()
            .expires = Instant::now();
        assert_eq!(
            confirmations.confirm(wipe, ADMIN, &token, PHRASE),
            Err(Refusal::Expired)
        );
    }

    #[sqlx::test]
    async fn a_wipe_empties_every_board_and_past_season_only(pool: PgPool) {
        for (pid, category) in [(1, 0), (1, 1), (2, 0)] {
            sqlx::query!(
                "INSERT INTO scores (profile_id, category, region, score, userdata)
                 VALUES ($1, $2, 4, 10, '')",
                pid,
                category,
            )
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query!(
            "INSERT INTO past_scores
                 (profile_id, category, first_day, region, score, userdata, updated_at)
             VALUES (3, 0, '2026-10-15', 4, 20, '', now())"
        )
        .execute(&pool)
        .await
        .unwrap();
        let profiles = || async {
            sqlx::query_scalar!(r#"SELECT count(*) AS "count!" FROM profiles"#)
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        let before = profiles().await;

        let gpcm = Gpcm::new(pool.clone(), Default::default(), Default::default());
        let boards = leaderboards(&pool, &gpcm).await.unwrap();
        assert_eq!(
            (boards.entries, boards.players, boards.past_entries),
            (3, 3, 1)
        );

        let wiped = wipe_leaderboards(&pool).await.unwrap();
        assert_eq!((wiped.scores, wiped.past_scores), (3, 1));
        let boards = leaderboards(&pool, &gpcm).await.unwrap();
        assert_eq!(
            (boards.entries, boards.players, boards.past_entries),
            (0, 0, 0)
        );
        assert_eq!(profiles().await, before, "profiles stay");
    }
}
