//! The NAT relay's matches in the database (`relay_sessions`): which pairs of
//! games it carried, why, how long and how much, and the profiles that
//! played. The relay hands each start and end to a [`Recorder`], whose task
//! ([`run`]) writes them, so NAT negotiation never waits for the database.
//! A server that starts takes over the matches the one before it relayed
//! ([`take_over`]), and the pairs that failed without the relay
//! (`relay_failures`, [`failures`]).
//! `/admin` shows them on the Matches page, a match's page and a player's
//! page. Rows go after [`KEPT_DAYS`].

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
};

use serde::Serialize;
use sqlx::{PgConnection, PgPool};
use time::OffsetDateTime;
use tokio::sync::mpsc;
use tracing::warn;

use crate::{
    natneg::FAILED_FOR,
    online,
    relay::{End, Reason},
    runs::Run,
};

/// The days a relayed match is kept.
pub const KEPT_DAYS: i32 = 30;

/// A relayed match's start or end, as the relay sends it, or two games that
/// failed without it.
#[derive(Debug, PartialEq)]
pub(crate) enum Record {
    Opened {
        cookie: u32,
        reason: Reason,
        /// The games' public addresses, by client index.
        games: [SocketAddr; 2],
        /// Its pair port; none: the shared port.
        port: Option<u16>,
        profiles: [Option<i32>; 2],
        at: OffsetDateTime,
    },
    /// A match of the run before, relayed on: its row.
    TakenOver { cookie: u32, relay_id: i64 },
    /// A game's router gave it another address: the games' now.
    Moved { cookie: u32, games: [SocketAddr; 2] },
    Ended {
        cookie: u32,
        why: End,
        /// The last packet relayed.
        at: OffsetDateTime,
        packets: u64,
        bytes: u64,
    },
    /// Games at these public IPs, in order, failed without the relay.
    Failed {
        ips: (IpAddr, IpAddr),
        at: OffsetDateTime,
    },
}

/// Where the relay sends its [`Record`]s, for [`run`] to write.
#[derive(Clone, Debug)]
pub(crate) struct Recorder(mpsc::UnboundedSender<Record>);

impl Recorder {
    pub fn new() -> (Self, mpsc::UnboundedReceiver<Record>) {
        let (sender, records) = mpsc::unbounded_channel();
        (Self(sender), records)
    }

    /// Never waits; a record after [`run`] stopped is dropped.
    pub fn send(&self, record: Record) {
        let _ = self.0.send(record);
    }
}

/// What a match is relayed for, beside its games: the run of the server, and
/// the address the games know its relay by.
#[derive(Clone, Debug, Default)]
pub(crate) struct Here {
    pub run: Option<Run>,
    pub address: Option<String>,
}

/// A match of the run before this one, as the relay goes on with it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Stored {
    pub relay_id: i64,
    pub cookie: u32,
    pub games: [SocketAddr; 2],
    pub port: Option<u16>,
}

/// The matches relayed when a run that is gone went, within the hour, by this
/// relay: at the same address. They are `here`'s now.
pub(crate) async fn take_over(pool: &PgPool, here: &Here) -> Result<Vec<Stored>, sqlx::Error> {
    let (Some(run), Some(address)) = (here.run, &here.address) else {
        return Ok(Vec::new());
    };
    let rows = sqlx::query!(
        "UPDATE relay_sessions s SET run_id = $1
         FROM server_runs r
         WHERE s.run_id = r.run_id AND s.ended_at IS NULL AND s.relay_address = $2
           AND r.run_id <> $1 AND r.heartbeat_at > now() - interval '1 hour'
           AND (r.stopped_at IS NOT NULL OR r.heartbeat_at < now() - interval '30 seconds')
         RETURNING s.relay_id, s.cookie, s.first_address, s.second_address, s.port",
        run.0,
        address,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            Some(Stored {
                relay_id: row.relay_id,
                cookie: u32::from_str_radix(&row.cookie, 16).ok()?,
                games: [
                    row.first_address.parse().ok()?,
                    row.second_address.parse().ok()?,
                ],
                port: row.port.and_then(|port| port.try_into().ok()),
            })
        })
        .collect())
}

/// Writes the `records` until every [`Recorder`] is gone. First it ends the
/// matches this server relayed before and goes on with no longer, and lets
/// the old ones go.
pub(crate) async fn run(pool: PgPool, here: Here, mut records: mpsc::UnboundedReceiver<Record>) {
    let server = online::server();
    if let Err(error) = settle(&pool, server, &here).await {
        warn!(target: "natneg", %error, "relayed matches not settled");
    }
    // This run's matches in the database, by cookie, until they end.
    let mut stored: HashMap<u32, i64> = HashMap::new();
    while let Some(record) = records.recv().await {
        match record {
            Record::Opened {
                cookie,
                reason,
                games,
                port,
                profiles,
                at,
            } => match open(&pool, &here, cookie, reason, games, port, profiles, at).await {
                Ok(relay_id) => {
                    stored.insert(cookie, relay_id);
                }
                Err(error) => {
                    warn!(target: "natneg", cookie = format!("{cookie:08x}"), %error, "relayed match not stored");
                }
            },
            Record::TakenOver { cookie, relay_id } => {
                stored.insert(cookie, relay_id);
            }
            Record::Moved { cookie, games } => {
                let Some(&relay_id) = stored.get(&cookie) else {
                    continue;
                };
                if let Err(error) = moved(&pool, relay_id, games).await {
                    warn!(target: "natneg", cookie = format!("{cookie:08x}"), %error, "relayed game's address not stored");
                }
            }
            Record::Ended {
                cookie,
                why,
                at,
                packets,
                bytes,
            } => {
                let Some(relay_id) = stored.remove(&cookie) else {
                    continue;
                };
                if let Err(error) = end(&pool, relay_id, why, at, packets, bytes).await {
                    warn!(target: "natneg", cookie = format!("{cookie:08x}"), %error, "relayed match's end not stored");
                }
            }
            Record::Failed { ips, at } => {
                if let Err(error) = failed(&pool, ips, at).await {
                    warn!(target: "natneg", %error, "failure without the relay not stored");
                }
            }
        }
    }
}

/// Ends the matches still open that `server`'s runs before left and `here`
/// did not take over ([`take_over`] first), or that a run gone for an hour
/// did, and drops those older than [`KEPT_DAYS`].
async fn settle(pool: &PgPool, server: &str, here: &Here) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE relay_sessions s SET ended_at = now(), ended_why = 'restart'
         WHERE s.ended_at IS NULL
           AND (s.run_id IS NULL AND s.server = $1
                OR EXISTS (SELECT 1 FROM server_runs r
                           WHERE r.run_id = s.run_id AND r.run_id IS DISTINCT FROM $2
                             AND (r.server = $1 OR r.heartbeat_at < now() - interval '1 hour')))",
        server,
        here.run.map(|run| run.0),
    )
    .execute(pool)
    .await?;
    sqlx::query!(
        "DELETE FROM relay_sessions WHERE started_at < now() - make_interval(days => $1)",
        KEPT_DAYS,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Stores a relayed match's start, a profile only if it exists, and lets
/// the oldest go. Its `relay_id`.
#[allow(clippy::too_many_arguments)]
async fn open(
    pool: &PgPool,
    here: &Here,
    cookie: u32,
    reason: Reason,
    games: [SocketAddr; 2],
    port: Option<u16>,
    profiles: [Option<i32>; 2],
    at: OffsetDateTime,
) -> Result<i64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query!(
        "DELETE FROM relay_sessions WHERE started_at < now() - make_interval(days => $1)",
        KEPT_DAYS,
    )
    .execute(&mut *tx)
    .await?;
    let relay_id = sqlx::query_scalar!(
        "INSERT INTO relay_sessions (server, cookie, reason, first_address, second_address,
                                     first_profile, second_profile, started_at, run_id,
                                     relay_address, port)
         VALUES ($1, $2, $3, $4, $5,
                 (SELECT profile_id FROM profiles WHERE profile_id = $6),
                 (SELECT profile_id FROM profiles WHERE profile_id = $7), $8, $9, $10, $11)
         RETURNING relay_id",
        online::server(),
        format!("{cookie:08x}"),
        reason.code(),
        games[0].to_string(),
        games[1].to_string(),
        profiles[0],
        profiles[1],
        at,
        here.run.map(|run| run.0),
        here.address,
        port.map(i32::from),
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(relay_id)
}

async fn moved(pool: &PgPool, relay_id: i64, games: [SocketAddr; 2]) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE relay_sessions SET first_address = $2, second_address = $3 WHERE relay_id = $1",
        relay_id,
        games[0].to_string(),
        games[1].to_string(),
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn end(
    pool: &PgPool,
    relay_id: i64,
    why: End,
    at: OffsetDateTime,
    packets: u64,
    bytes: u64,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE relay_sessions
         SET ended_at = GREATEST($2, started_at), ended_why = $3, packets = $4, bytes = $5
         WHERE relay_id = $1",
        relay_id,
        at,
        why.code(),
        i64::try_from(packets).unwrap_or(i64::MAX),
        i64::try_from(bytes).unwrap_or(i64::MAX),
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Stores that the games at `ips` failed without the relay, and lets those
/// that no longer count go.
async fn failed(
    pool: &PgPool,
    ips: (IpAddr, IpAddr),
    at: OffsetDateTime,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "DELETE FROM relay_failures WHERE failed_at <= now() - make_interval(secs => $1)",
        FAILED_FOR.as_secs_f64(),
    )
    .execute(pool)
    .await?;
    sqlx::query!(
        "INSERT INTO relay_failures (first_ip, second_ip, failed_at) VALUES ($1, $2, $3)
         ON CONFLICT (first_ip, second_ip) DO UPDATE SET failed_at = EXCLUDED.failed_at",
        ips.0.to_string(),
        ips.1.to_string(),
        at,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// The pairs of IPs whose games failed without the relay within
/// [`FAILED_FOR`], and when, the latest first.
pub(crate) async fn failures(
    pool: &PgPool,
) -> Result<Vec<((IpAddr, IpAddr), OffsetDateTime)>, sqlx::Error> {
    let rows = sqlx::query!(
        "SELECT first_ip, second_ip, failed_at FROM relay_failures
         WHERE failed_at > now() - make_interval(secs => $1)
         ORDER BY failed_at DESC",
        FAILED_FOR.as_secs_f64(),
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let ips = (row.first_ip.parse().ok()?, row.second_ip.parse().ok()?);
            Some((ips, row.failed_at))
        })
        .collect())
}

/// A relayed match as `/admin` shows it.
#[derive(Debug, Serialize)]
pub struct Relayed {
    pub id: i64,
    /// The server that relayed it.
    pub server: String,
    pub cookie: String,
    /// `always`, `new_port`, `failed_before` or `failed_with_several`.
    pub reason: String,
    /// By client index.
    pub games: [RelayedGame; 2],
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    /// None while the relay carries it.
    #[serde(with = "time::serde::rfc3339::option")]
    pub ended_at: Option<OffsetDateTime>,
    /// `idle`, `replaced` or `restart`.
    pub ended_why: Option<String>,
    pub packets: i64,
    pub bytes: i64,
    /// The reported match its games played, for a player's page; none when
    /// none was reported.
    pub match_id: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct RelayedGame {
    pub address: String,
    pub profile_id: Option<i32>,
    pub mii_name: Option<String>,
    /// The Recharged player the profile is bound to.
    pub player: Option<String>,
}

/// The relayed matches of the `profiles` that ran while a match from `from`
/// to `to` did: those that began by `to` and went on to `from` at least.
pub async fn during(
    conn: &mut PgConnection,
    profiles: &[i32],
    from: OffsetDateTime,
    to: OffsetDateTime,
) -> Result<Vec<Relayed>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT r.relay_id, r.server, r.cookie, r.reason, r.first_address, r.second_address,
                  r.first_profile, r.second_profile, first.ingamesn AS "first_mii?",
                  second.ingamesn AS "second_mii?", r.started_at, r.ended_at, r.ended_why,
                  r.packets, r.bytes
           FROM relay_sessions r
           LEFT JOIN profiles first ON first.profile_id = r.first_profile
           LEFT JOIN profiles second ON second.profile_id = r.second_profile
           WHERE (r.first_profile = ANY($1) OR r.second_profile = ANY($1))
             AND r.started_at <= $3 AND (r.ended_at IS NULL OR r.ended_at >= $2)
           ORDER BY r.started_at"#,
        profiles,
        from,
        to,
    )
    .fetch_all(&mut *conn)
    .await?;
    let relayed = rows
        .into_iter()
        .map(|row| Relayed {
            id: row.relay_id,
            server: row.server,
            cookie: row.cookie,
            reason: row.reason,
            games: [
                RelayedGame {
                    address: row.first_address,
                    profile_id: row.first_profile,
                    mii_name: row.first_mii,
                    player: None,
                },
                RelayedGame {
                    address: row.second_address,
                    profile_id: row.second_profile,
                    mii_name: row.second_mii,
                    player: None,
                },
            ],
            started_at: row.started_at,
            ended_at: row.ended_at,
            ended_why: row.ended_why,
            packets: row.packets,
            bytes: row.bytes,
            match_id: None,
        })
        .collect();
    with_players(conn, relayed).await
}

/// The latest `limit` relayed matches of `profile_id`, the newest first,
/// each with the match it reported then.
pub async fn of_profile(
    conn: &mut PgConnection,
    profile_id: i32,
    limit: i64,
) -> Result<Vec<Relayed>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT r.relay_id, r.server, r.cookie, r.reason, r.first_address, r.second_address,
                  r.first_profile, r.second_profile, first.ingamesn AS "first_mii?",
                  second.ingamesn AS "second_mii?", r.started_at, r.ended_at, r.ended_why,
                  r.packets, r.bytes, played.match_id AS "match_id?"
           FROM relay_sessions r
           LEFT JOIN profiles first ON first.profile_id = r.first_profile
           LEFT JOIN profiles second ON second.profile_id = r.second_profile
           LEFT JOIN LATERAL (
               SELECT m.match_id FROM online_match_sides s JOIN online_matches m USING (match_id)
               WHERE s.profile_id = $1 AND r.started_at <= m.last_report_at
                 AND (r.ended_at IS NULL OR r.ended_at >= m.started_at)
               ORDER BY m.started_at LIMIT 1
           ) played ON true
           WHERE r.first_profile = $1 OR r.second_profile = $1
           ORDER BY r.started_at DESC
           LIMIT $2"#,
        profile_id,
        limit,
    )
    .fetch_all(&mut *conn)
    .await?;
    let relayed = rows
        .into_iter()
        .map(|row| Relayed {
            id: row.relay_id,
            server: row.server,
            cookie: row.cookie,
            reason: row.reason,
            games: [
                RelayedGame {
                    address: row.first_address,
                    profile_id: row.first_profile,
                    mii_name: row.first_mii,
                    player: None,
                },
                RelayedGame {
                    address: row.second_address,
                    profile_id: row.second_profile,
                    mii_name: row.second_mii,
                    player: None,
                },
            ],
            started_at: row.started_at,
            ended_at: row.ended_at,
            ended_why: row.ended_why,
            packets: row.packets,
            bytes: row.bytes,
            match_id: row.match_id,
        })
        .collect();
    with_players(conn, relayed).await
}

/// `relayed` with the player of each game's profile.
async fn with_players(
    conn: &mut PgConnection,
    mut relayed: Vec<Relayed>,
) -> Result<Vec<Relayed>, sqlx::Error> {
    let profiles: Vec<i32> = relayed
        .iter()
        .flat_map(|relayed| relayed.games.iter().filter_map(|game| game.profile_id))
        .collect();
    let players = crate::profiles::players::names_of_profiles(conn, &profiles).await?;
    for game in relayed
        .iter_mut()
        .flat_map(|relayed| relayed.games.iter_mut())
    {
        game.player = game
            .profile_id
            .and_then(|profile| players.get(&profile).cloned());
    }
    Ok(relayed)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::accounts;

    /// A profile that exists, for the rows' references.
    pub async fn profile(pool: &PgPool, user_id: i64, mii: &str) -> i32 {
        accounts::log_in(pool, user_id).await.unwrap();
        accounts::profile_login(pool, user_id, "R4QEaaaaaaa", Some(mii), "10.0.0.1")
            .await
            .unwrap()
            .profile_id
    }

    fn address(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    /// Writes `records` as the relay's task does, until they are done.
    pub async fn write(pool: &PgPool, records: Vec<Record>) {
        let (recorder, receiver) = Recorder::new();
        for record in records {
            recorder.send(record);
        }
        drop(recorder);
        run(pool.clone(), Here::default(), receiver).await;
    }

    pub fn opened(cookie: u32, profiles: [Option<i32>; 2], at: OffsetDateTime) -> Record {
        Record::Opened {
            cookie,
            reason: Reason::NewPort,
            games: [address("203.0.113.7:21982"), address("198.51.100.9:65116")],
            port: None,
            profiles,
            at,
        }
    }

    async fn write_at(pool: &PgPool, here: &Here, records: Vec<Record>) {
        let (recorder, receiver) = Recorder::new();
        for record in records {
            recorder.send(record);
        }
        drop(recorder);
        run(pool.clone(), here.clone(), receiver).await;
    }

    #[sqlx::test]
    async fn the_next_run_goes_on_with_the_relayed_matches(pool: PgPool) {
        let here = async |address: &str| Here {
            run: Some(Run::begin(&pool).await.unwrap()),
            address: Some(address.to_owned()),
        };
        let before = here("203.0.113.1").await;
        assert_eq!(take_over(&pool, &before).await.unwrap(), []);
        let now = OffsetDateTime::now_utc();
        let moved = [address("203.0.113.7:30000"), address("198.51.100.9:65116")];
        write_at(
            &pool,
            &before,
            vec![
                opened(1, [None, None], now),
                opened(2, [None, None], now),
                Record::Moved {
                    cookie: 2,
                    games: moved,
                },
                Record::Ended {
                    cookie: 1,
                    why: End::Idle,
                    at: now,
                    packets: 1,
                    bytes: 1,
                },
            ],
        )
        .await;

        // A relay at another address: the games do not send to it.
        let elsewhere = here("203.0.113.99").await;
        assert_eq!(take_over(&pool, &elsewhere).await.unwrap(), []);
        let after = here("203.0.113.1").await;
        let matches = take_over(&pool, &after).await.unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!((matches[0].cookie, matches[0].games), (2, moved));
        assert_eq!(take_over(&pool, &after).await.unwrap(), [], "once");

        // Its row goes on, to the end.
        let relay_id = matches[0].relay_id;
        let ended_why = async || -> Option<String> {
            sqlx::query_scalar("SELECT ended_why FROM relay_sessions WHERE relay_id = $1")
                .bind(relay_id)
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        let taken_over = || Record::TakenOver {
            cookie: 2,
            relay_id,
        };
        write_at(&pool, &after, vec![taken_over()]).await;
        assert_eq!(ended_why().await, None);
        write_at(
            &pool,
            &after,
            vec![
                taken_over(),
                Record::Ended {
                    cookie: 2,
                    why: End::Idle,
                    at: now,
                    packets: 5,
                    bytes: 5,
                },
            ],
        )
        .await;
        assert_eq!(ended_why().await.as_deref(), Some("idle"));
    }

    #[sqlx::test]
    async fn a_relayed_match_is_kept_with_its_players(pool: PgPool) {
        let anosch = profile(&pool, 1, "Anosch").await;
        let start = OffsetDateTime::now_utc() - time::Duration::minutes(10);
        let end = start + time::Duration::minutes(8);
        write(
            &pool,
            vec![
                // An unknown profile is left out.
                opened(0x1234_5678, [Some(anosch), Some(1_999_999_999)], start),
                Record::Ended {
                    cookie: 0x1234_5678,
                    why: End::Idle,
                    at: end,
                    packets: 9000,
                    bytes: 1_200_000,
                },
                // Its end never came: still relayed.
                opened(0x0000_00ab, [None, Some(anosch)], end),
                // An end with no start this run.
                Record::Ended {
                    cookie: 7,
                    why: End::Replaced,
                    at: end,
                    packets: 1,
                    bytes: 1,
                },
            ],
        )
        .await;

        let mut conn = pool.acquire().await.unwrap();
        let mut rows = of_profile(&mut conn, anosch, 10).await.unwrap();
        assert_eq!(rows.len(), 2);
        let open = rows.remove(0);
        assert_eq!(
            (
                open.cookie.as_str(),
                open.ended_at,
                open.games[1].profile_id
            ),
            ("000000ab", None, Some(anosch))
        );
        let ended = rows.remove(0);
        assert_eq!(
            (
                ended.cookie.as_str(),
                ended.reason.as_str(),
                ended.ended_why.as_deref()
            ),
            ("12345678", "new_port", Some("idle"))
        );
        assert_eq!(
            (ended.games[0].profile_id, ended.games[1].profile_id),
            (Some(anosch), None)
        );
        assert_eq!(ended.games[0].mii_name.as_deref(), Some("Anosch"));
        assert_eq!(ended.games[1].address, "198.51.100.9:65116");
        assert_eq!((ended.packets, ended.bytes), (9000, 1_200_000));
        assert_eq!(
            ended.ended_at.unwrap().unix_timestamp(),
            end.unix_timestamp()
        );
        assert_eq!(ended.server, online::server());

        // The server's next run ends what it left open.
        write(&pool, Vec::new()).await;
        let open = of_profile(&mut conn, anosch, 1).await.unwrap().remove(0);
        assert_eq!(open.ended_why.as_deref(), Some("restart"));
        assert!(open.ended_at.is_some());
    }

    #[sqlx::test]
    async fn a_match_finds_the_relaying_that_ran_with_it(pool: PgPool) {
        let anosch = profile(&pool, 1, "Anosch").await;
        let sam = profile(&pool, 2, "Sam").await;
        let now = OffsetDateTime::now_utc();
        let minutes = |m: i64| now + time::Duration::minutes(m);
        write(
            &pool,
            vec![
                opened(1, [Some(anosch), Some(sam)], minutes(-60)),
                Record::Ended {
                    cookie: 1,
                    why: End::Idle,
                    at: minutes(-40),
                    packets: 1,
                    bytes: 1,
                },
                opened(2, [Some(sam), None], minutes(-30)),
            ],
        )
        .await;
        let mut conn = pool.acquire().await.unwrap();
        let cookies =
            |rows: Vec<Relayed>| rows.into_iter().map(|row| row.cookie).collect::<Vec<_>>();
        // A match from 50 to 45 minutes ago: the first only.
        let rows = during(&mut conn, &[anosch], minutes(-50), minutes(-45))
            .await
            .unwrap();
        assert_eq!(cookies(rows), ["00000001"]);
        // From 35 minutes ago on: the second, still relayed, has Sam only.
        let rows = during(&mut conn, &[anosch, sam], minutes(-35), minutes(-1))
            .await
            .unwrap();
        assert_eq!(cookies(rows), ["00000002"]);
        assert!(
            during(&mut conn, &[anosch], minutes(-35), minutes(-1))
                .await
                .unwrap()
                .is_empty()
        );
        // Before them both.
        assert!(
            during(&mut conn, &[anosch, sam], minutes(-90), minutes(-70))
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[sqlx::test]
    async fn old_relayed_matches_go(pool: PgPool) {
        let old = OffsetDateTime::now_utc() - time::Duration::days(i64::from(KEPT_DAYS) + 1);
        write(&pool, vec![opened(1, [None, None], old)]).await;
        let count = || async {
            sqlx::query_scalar!(r#"SELECT count(*) AS "count!" FROM relay_sessions"#)
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        assert_eq!(count().await, 1, "kept until the next start or run");
        write(
            &pool,
            vec![opened(2, [None, None], OffsetDateTime::now_utc())],
        )
        .await;
        assert_eq!(count().await, 1);
    }

    #[sqlx::test]
    async fn a_pair_that_failed_is_kept_for_a_day(pool: PgPool) {
        let ip = |text: &str| -> IpAddr { text.parse().unwrap() };
        let ips = (ip("198.51.100.9"), ip("203.0.113.7"));
        let others = (ip("198.51.100.9"), ip("203.0.113.8"));
        let hours_ago = |hours: i64| {
            // Whole seconds: the database keeps microseconds.
            (OffsetDateTime::now_utc() - time::Duration::hours(hours))
                .replace_nanosecond(0)
                .unwrap()
        };
        let (old, earlier, later) = (hours_ago(25), hours_ago(3), hours_ago(1));
        let failed = |ips, at| Record::Failed { ips, at };
        write(&pool, vec![failed(others, old), failed(ips, earlier)]).await;
        assert_eq!(failures(&pool).await.unwrap(), [(ips, earlier)]);
        // Again: the latest counts. The day-old one is gone for good.
        write(&pool, vec![failed(ips, later)]).await;
        assert_eq!(failures(&pool).await.unwrap(), [(ips, later)]);
        let kept = sqlx::query_scalar!(r#"SELECT count(*) AS "count!" FROM relay_failures"#)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(kept, 1);
    }

    #[sqlx::test]
    async fn every_reason_is_stored(pool: PgPool) {
        let reasons = [
            Reason::Always,
            Reason::NewPort,
            Reason::FailedBefore,
            Reason::FailedWithSeveral,
        ];
        let now = OffsetDateTime::now_utc();
        let records = (1..).zip(reasons).map(|(cookie, of)| {
            let mut record = opened(cookie, [None, None], now);
            if let Record::Opened { reason, .. } = &mut record {
                *reason = of;
            }
            record
        });
        write(&pool, records.collect()).await;
        let stored: Vec<String> =
            sqlx::query_scalar("SELECT reason FROM relay_sessions ORDER BY cookie")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(stored, reasons.map(Reason::code));
    }
}
