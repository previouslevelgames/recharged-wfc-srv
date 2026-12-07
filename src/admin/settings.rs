//! The Settings page: what an owner changes at once and can change back,
//! each kept across restarts: the launcher's message, the spectators'
//! seats, test sign-in and the RANKED results sent to mariostrikers.gg.
//! Each is there only on a server that has it.

use serde::Serialize;
use sqlx::PgPool;
use time::OffsetDateTime;

use crate::{
    launcher_message::{self, MAX_LENGTH, Posted},
    streams::{self, SeatLimits, SetLimits, Streams},
    switches::{self, Switch},
};

#[derive(Serialize)]
pub struct Settings {
    /// None on a server without profiles, whose launchers get no message.
    launcher_message: Option<LauncherMessage>,
    /// None on a server that keeps no replays, whose games do not stream.
    stream_seats: Option<StreamSeats>,
    /// None on a server without profiles.
    test_sign_in: Option<TestSignIn>,
    /// None without profiles with a mariostrikers.gg key.
    mariostrikers_reports: Option<MarioStrikersReports>,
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

/// `test_sign_in`: `PROFILES_TEST_SIGN_IN` while profiles run;
/// `mariostrikers`: whether they run with a mariostrikers.gg key.
pub async fn read(
    pool: &PgPool,
    test_sign_in: Option<bool>,
    mariostrikers: bool,
    streams: Option<&Streams>,
) -> Result<Settings, sqlx::Error> {
    let (launcher_message, test_sign_in) = match test_sign_in {
        Some(default) => (
            Some(self::launcher_message(pool).await?),
            Some(self::test_sign_in(pool, default).await?),
        ),
        None => (None, None),
    };
    Ok(Settings {
        launcher_message,
        stream_seats: match streams {
            Some(streams) => Some(stream_seats(pool, streams).await?),
            None => None,
        },
        test_sign_in,
        mariostrikers_reports: if mariostrikers {
            Some(mariostrikers_reports(pool).await?)
        } else {
            None
        },
    })
}
