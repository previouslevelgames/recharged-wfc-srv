//! GPCM's logins in the database (`logins`, docs/login.md, "Coming back"):
//! what it takes to know a game again after the server restarted, or after the
//! game's connection broke off.
//!
//! The sessions in memory stay what the server goes by. Each change of one
//! goes to a [`Recorder`], whose task ([`run`]) writes it, so GPCM never waits
//! for the database. At its start the server reads the logins of the runs
//! that are gone ([`of_gone_runs`]) back into its sessions.

use std::{collections::HashMap, net::IpAddr};

use sha2::{Digest, Sha256};
use sqlx::PgPool;
use time::OffsetDateTime;
use tokio::sync::{mpsc, oneshot};
use tracing::warn;

use super::{Matchmaking, RESUME_FOR};
use crate::runs::Run;

/// Changes written at once, at most.
const AT_ONCE: usize = 256;

/// A login ticket as the server keeps it: its SHA-256.
pub(super) type Ticket = [u8; 32];

pub(super) fn ticket(login_ticket: &str) -> Ticket {
    Sha256::digest(login_ticket).into()
}

/// A login's row.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Stored {
    pub profile_id: i32,
    pub ticket: Ticket,
    pub address: IpAddr,
    pub nas_address: IpAddr,
    pub logged_in_at: OffsetDateTime,
    pub friends: Vec<i32>,
    pub status: Option<String>,
    pub locstring: String,
    pub dwc_status: Option<u8>,
    pub status_since: Option<OffsetDateTime>,
    pub matchmaking: Option<Matchmaking>,
    pub room_players: Option<u8>,
    pub off_boards: bool,
}

/// A login of a run that is gone.
pub(super) struct Left {
    pub login: Stored,
    /// When its run was last there.
    pub last_at: OffsetDateTime,
}

/// What became of a login.
pub(super) enum Record {
    /// It is as told.
    Is(Box<Stored>),
    /// Its connection ended without a logout: the game may come back.
    Ended { profile_id: i32, ticket: Ticket },
    /// It is over.
    Over { profile_id: i32, ticket: Ticket },
    /// Everything before this is written.
    Flush(oneshot::Sender<()>),
}

/// Where GPCM sends its [`Record`]s, for [`run`] to write.
#[derive(Clone)]
pub(super) struct Recorder(mpsc::UnboundedSender<Record>);

impl Recorder {
    /// With its task, which writes the records as `run`'s.
    pub fn start(pool: PgPool, run: Run) -> Self {
        let (sender, records) = mpsc::unbounded_channel();
        tokio::spawn(write(pool, run, records));
        Self(sender)
    }

    /// Never waits.
    pub fn send(&self, record: Record) {
        let _ = self.0.send(record);
    }

    /// Once everything sent before is written.
    pub async fn flush(&self) {
        let (sender, written) = oneshot::channel();
        self.send(Record::Flush(sender));
        let _ = written.await;
    }
}

/// Writes the `records` until the recorder is gone: of a login that changed
/// several times meanwhile, the last alone.
async fn write(pool: PgPool, run: Run, mut records: mpsc::UnboundedReceiver<Record>) {
    let mut batch = Vec::new();
    while records.recv_many(&mut batch, AT_ONCE).await > 0 {
        let mut last: HashMap<i32, Record> = HashMap::new();
        let mut flushed = Vec::new();
        for record in batch.drain(..) {
            match record {
                Record::Is(ref login) => last.insert(login.profile_id, record),
                Record::Ended { profile_id, .. } | Record::Over { profile_id, .. } => {
                    last.insert(profile_id, record)
                }
                Record::Flush(sender) => {
                    flushed.push(sender);
                    None
                }
            };
        }
        for (profile_id, record) in last {
            let written = match record {
                Record::Is(login) => store(&pool, run, &login).await,
                Record::Ended { ticket, .. } => end(&pool, profile_id, &ticket).await,
                Record::Over { ticket, .. } => forget(&pool, profile_id, &ticket).await,
                Record::Flush(_) => Ok(()),
            };
            if let Err(error) = written {
                warn!(target: "gpcm", profile_id, %error, "login not stored");
            }
        }
        for sender in flushed {
            let _ = sender.send(());
        }
    }
}

/// Writes `login` as `run`'s, over the profile's login before.
async fn store(pool: &PgPool, run: Run, login: &Stored) -> Result<(), sqlx::Error> {
    let (matchmaking, match_id) = match login.matchmaking {
        None => (None, None),
        Some(Matchmaking::Anybody) => (Some("anybody"), None),
        Some(Matchmaking::Friends) => (Some("friends"), None),
        Some(Matchmaking::Set(match_id)) => (Some("set"), Some(match_id)),
    };
    sqlx::query!(
        "INSERT INTO logins (profile_id, run_id, ticket, address, nas_address, logged_in_at,
                             friends, status, locstring, dwc_status, status_since, matchmaking,
                             match_id, room_players, off_boards)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
         ON CONFLICT (profile_id) DO UPDATE
         SET run_id = EXCLUDED.run_id, ticket = EXCLUDED.ticket, address = EXCLUDED.address,
             nas_address = EXCLUDED.nas_address, logged_in_at = EXCLUDED.logged_in_at,
             friends = EXCLUDED.friends, status = EXCLUDED.status,
             locstring = EXCLUDED.locstring, dwc_status = EXCLUDED.dwc_status,
             status_since = EXCLUDED.status_since, matchmaking = EXCLUDED.matchmaking,
             match_id = EXCLUDED.match_id, room_players = EXCLUDED.room_players,
             off_boards = EXCLUDED.off_boards, ended_at = NULL",
        login.profile_id,
        run.0,
        &login.ticket[..],
        login.address.to_string(),
        login.nas_address.to_string(),
        login.logged_in_at,
        &login.friends,
        login.status,
        login.locstring,
        login.dwc_status.map(i16::from),
        login.status_since,
        matchmaking,
        match_id,
        login.room_players.map(i16::from),
        login.off_boards,
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn end(pool: &PgPool, profile_id: i32, ticket: &Ticket) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE logins SET ended_at = now()
         WHERE profile_id = $1 AND ticket = $2 AND ended_at IS NULL",
        profile_id,
        &ticket[..],
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn forget(pool: &PgPool, profile_id: i32, ticket: &Ticket) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "DELETE FROM logins WHERE profile_id = $1 AND ticket = $2",
        profile_id,
        &ticket[..],
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Drops the logins a game can no longer come back to.
pub(super) async fn drop_ended(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "DELETE FROM logins WHERE ended_at < now() - make_interval(secs => $1)",
        RESUME_FOR.as_secs_f64(),
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// The row of `logins`, as the queries read it.
struct Row {
    profile_id: i32,
    ticket: Vec<u8>,
    address: String,
    nas_address: String,
    logged_in_at: OffsetDateTime,
    friends: Vec<i32>,
    status: Option<String>,
    locstring: String,
    dwc_status: Option<i16>,
    status_since: Option<OffsetDateTime>,
    matchmaking: Option<String>,
    match_id: Option<i64>,
    room_players: Option<i16>,
    off_boards: bool,
    last_at: OffsetDateTime,
}

impl Row {
    /// None for a row nobody here wrote.
    fn login(self) -> Option<Left> {
        Some(Left {
            login: Stored {
                profile_id: self.profile_id,
                ticket: self.ticket.try_into().ok()?,
                address: self.address.parse().ok()?,
                nas_address: self.nas_address.parse().ok()?,
                logged_in_at: self.logged_in_at,
                friends: self.friends,
                status: self.status,
                locstring: self.locstring,
                dwc_status: self.dwc_status.and_then(|status| status.try_into().ok()),
                status_since: self.status_since,
                matchmaking: match (self.matchmaking.as_deref(), self.match_id) {
                    (Some("anybody"), _) => Some(Matchmaking::Anybody),
                    (Some("friends"), _) => Some(Matchmaking::Friends),
                    (Some("set"), Some(match_id)) => Some(Matchmaking::Set(match_id)),
                    _ => None,
                },
                room_players: self
                    .room_players
                    .and_then(|players| players.try_into().ok()),
                off_boards: self.off_boards,
            },
            last_at: self.last_at,
        })
    }
}

/// The logins that were there when their run went, within the hour: it
/// stopped, or its heartbeat did. No match outlasts a longer outage.
pub(super) async fn of_gone_runs(pool: &PgPool) -> Result<Vec<Left>, sqlx::Error> {
    let rows = sqlx::query_as!(
        Row,
        "SELECT profile_id, ticket, address, nas_address, logged_in_at, friends, status,
                locstring, dwc_status, status_since, matchmaking, match_id, room_players,
                off_boards, r.heartbeat_at AS last_at
         FROM logins JOIN server_runs r USING (run_id)
         WHERE ended_at IS NULL AND r.heartbeat_at > now() - interval '1 hour'
           AND (r.stopped_at IS NOT NULL OR r.heartbeat_at < now() - interval '30 seconds')",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().filter_map(Row::login).collect())
}

/// The login of `profile_id` with `ticket` a game can come back to, whichever
/// run held it.
pub(super) async fn of_ticket(
    pool: &PgPool,
    profile_id: i32,
    ticket: &Ticket,
) -> Result<Option<Stored>, sqlx::Error> {
    let row = sqlx::query_as!(
        Row,
        "SELECT profile_id, ticket, address, nas_address, logged_in_at, friends, status,
                locstring, dwc_status, status_since, matchmaking, match_id, room_players,
                off_boards, logged_in_at AS last_at
         FROM logins
         WHERE profile_id = $1 AND ticket = $2
           AND (ended_at IS NULL OR ended_at > now() - make_interval(secs => $3))",
        profile_id,
        &ticket[..],
        RESUME_FOR.as_secs_f64(),
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(Row::login).map(|left| left.login))
}

/// Ends `profile_id`'s login with `ticket`, which no game came back to at
/// `run`, unless one did at another server or logged in anew. Whether it did.
pub(super) async fn give_up(
    pool: &PgPool,
    run: Run,
    profile_id: i32,
    ticket: &Ticket,
) -> Result<bool, sqlx::Error> {
    let given_up = sqlx::query!(
        "DELETE FROM logins l USING server_runs r
         WHERE l.run_id = r.run_id AND l.profile_id = $1 AND l.ticket = $2
           AND (l.run_id = $3 OR r.stopped_at IS NOT NULL
                OR r.heartbeat_at < now() - interval '30 seconds')",
        profile_id,
        &ticket[..],
        run.0,
    )
    .execute(pool)
    .await?;
    Ok(given_up.rows_affected() == 1)
}
