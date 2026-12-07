//! The seats of the streams the server sends (docs/reports.md, "Streams"):
//! every spectator of a live match or tournament set holds one while their
//! stream runs, and so does every kept replay while it is downloaded. Those
//! of anyone (the launcher's Live page, the public API) count against the
//! limits an owner sets on the dashboard's Streams page, which hold at once
//! and are kept across restarts; a limit not set is no limit. The admins'
//! own are counted, but never refused.
//!
//! An owner may stop the streams: every live stream ends, the admins' too,
//! and anyone but an admin is refused until an owner lets them in again. A
//! lower limit can also end the newest seats over it at once.
//!
//! One address holds one seat of a stream: a new connection of it takes the
//! seat over (a spectator whose connection broke comes back before the
//! server notices the old one is gone) and the old connection's stream ends.
//! So a computer that starts many games fills one seat, and an address that
//! keeps coming back is refused for a while: each join sends the game from
//! its start.

use std::{
    collections::HashMap,
    future::Future,
    net::IpAddr,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use time::OffsetDateTime;
use tokio::sync::watch;

use crate::profiles::{PerAddress, address_bucket};

/// Joins one address may make in [`JOIN_WINDOW`].
const JOINS_PER_WINDOW: u32 = 12;
const JOIN_WINDOW: Duration = Duration::from_secs(60);
/// The largest limit an owner may set.
pub const MOST_SEATS: u32 = 100_000;
/// The fastest catch-up an owner may set, in KiB a second: 1 GiB.
pub const MOST_KIB: u32 = 1024 * 1024;

/// How many spectators may watch, and how fast those who catch up may
/// take the upload; none of a limit: no limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatLimits {
    /// Of one match or tournament set.
    pub per_stream: Option<u32>,
    /// Of all of them together, replays being downloaded included.
    pub total: Option<u32>,
    /// Streams one address watches at once (an IPv6 address counts with its
    /// /64).
    pub per_address: Option<u32>,
    /// KiB a second, for all the spectators who catch up with a game and all
    /// the replays sent ([`super::Pacer`]); the live part of the games is
    /// never held back.
    #[serde(default)]
    pub catch_up_kib: Option<u32>,
}

impl SeatLimits {
    /// Whether each limit is one an owner may set: from 0 (nobody watches),
    /// an address's from 1, the catch-up's from 1 KiB a second.
    pub fn valid(&self) -> bool {
        let within = |limit: Option<u32>, least: u32, most: u32| {
            limit.is_none_or(|limit| (least..=most).contains(&limit))
        };
        within(self.per_stream, 0, MOST_SEATS)
            && within(self.total, 0, MOST_SEATS)
            && within(self.per_address, 1, MOST_SEATS)
            && within(self.catch_up_kib, 1, MOST_KIB)
    }
}

/// What a seat is of.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Watched {
    /// A live match.
    Match(i64),
    /// A live tournament set (or its recording).
    Set(i64),
    /// The kept replay of a game of a match, downloaded.
    Replay(i64, i32),
}

impl Watched {
    /// Whether it is a live stream: not a download.
    pub fn live(self) -> bool {
        !matches!(self, Self::Replay(..))
    }
}

/// Who holds a seat: an admin (from the dashboard), whose seat is counted
/// but never refused, or anyone else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holder {
    Admin,
    Public,
}

/// Why a stream gets no seat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoSeat {
    /// The stream's seats are taken: this many.
    StreamFull(u32),
    /// All the server's are: this many.
    ServerFull(u32),
    /// The address watches this many streams already.
    AddressBusy(u32),
    /// The address joined too often lately.
    TooOften,
    /// An owner stopped the streams.
    Paused,
}

impl NoSeat {
    /// For the spectator: Recharged shows it.
    pub fn message(self) -> String {
        match self {
            Self::StreamFull(seats) => format!("all {seats} seats of this game are taken"),
            Self::ServerFull(seats) => {
                format!("all {seats} seats of the server's live games are taken")
            }
            Self::AddressBusy(1) => "you watch another live game already".into(),
            Self::AddressBusy(streams) => format!("you watch {streams} live games already"),
            Self::TooOften => "you joined too often in the last minute: wait a moment".into(),
            Self::Paused => "the server paused its live streams: try again later".into(),
        }
    }
}

/// The seats held at once, by kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    /// Of anyone's live streams.
    pub spectators: u32,
    /// Of the admins' live streams.
    pub admins: u32,
    /// Of replays being downloaded, anyone's and the admins'.
    pub downloads: u32,
}

impl Counts {
    fn most(self, other: Self) -> Self {
        Self {
            spectators: self.spectators.max(other.spectators),
            admins: self.admins.max(other.admins),
            downloads: self.downloads.max(other.downloads),
        }
    }
}

/// What the seats did since the meter last asked ([`Seats::tally`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    /// The most held at once.
    pub peak: Counts,
    /// Live streams begun, streams refused, and live streams an owner
    /// ended (the stop, a lower limit).
    pub joins: u32,
    pub refused: u32,
    pub ended: u32,
}

/// A live stream being watched: how many hold a seat of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchedNow {
    pub watched: Watched,
    pub spectators: u32,
    pub admins: u32,
}

/// The seats held now, the limits, and whether the streams are stopped.
pub struct Seats {
    state: Mutex<State>,
    joins: PerAddress,
}

#[derive(Default)]
struct State {
    limits: SeatLimits,
    paused: bool,
    next: u64,
    taken: HashMap<u64, Taken>,
    /// Since the last [`Seats::tally`].
    tally: Tally,
}

struct Taken {
    watched: Watched,
    holder: Holder,
    address: IpAddr,
    /// Dropped when the seat is taken over or ended.
    _kept: watch::Sender<()>,
}

impl Taken {
    fn public_live(&self) -> bool {
        self.holder == Holder::Public && self.watched.live()
    }
}

impl State {
    fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for taken in self.taken.values() {
            match (taken.watched.live(), taken.holder) {
                (true, Holder::Public) => counts.spectators += 1,
                (true, Holder::Admin) => counts.admins += 1,
                (false, _) => counts.downloads += 1,
            }
        }
        counts
    }

    /// Anyone's seats, live and downloads: what [`SeatLimits::total`]
    /// counts.
    fn public(&self) -> u32 {
        self.taken
            .values()
            .filter(|taken| taken.holder == Holder::Public)
            .count() as u32
    }

    fn refuse(&mut self, why: NoSeat) -> Result<Seat, NoSeat> {
        self.tally.refused += 1;
        Err(why)
    }

    /// Ends the seats `ids`: their streams end.
    fn end(&mut self, ids: &[u64]) -> u32 {
        let ended = ids
            .iter()
            .filter(|id| self.taken.remove(id).is_some())
            .count() as u32;
        self.tally.ended += ended;
        ended
    }
}

impl Default for Seats {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            joins: PerAddress::new(JOINS_PER_WINDOW, JOIN_WINDOW),
        }
    }
}

/// A taken seat: it is free again when this goes.
pub struct Seat {
    seats: Weak<Seats>,
    id: u64,
    kept: watch::Receiver<()>,
}

impl Seat {
    /// Ready once the seat is no longer this one's: another connection of the
    /// same address took it, or an owner ended it. Its stream ends then.
    pub fn ended(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut kept = self.kept.clone();
        async move {
            // Nothing is ever sent: the change is the sender going.
            while kept.changed().await.is_ok() {}
        }
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        if let Some(seats) = self.seats.upgrade() {
            seats.state.lock().unwrap().taken.remove(&self.id);
        }
    }
}

impl Seats {
    pub fn limits(&self) -> SeatLimits {
        self.state.lock().unwrap().limits
    }

    /// From now on; the seats taken stay ([`Self::trim`] ends those over
    /// the limits), a lower limit refuses the next.
    pub fn set_limits(&self, limits: SeatLimits) {
        self.state.lock().unwrap().limits = limits;
    }

    /// Ends the newest of anyone's live seats over the limits, so that those
    /// left keep within them: how many. The admins' stay.
    pub fn trim(&self) -> u32 {
        let mut state = self.state.lock().unwrap();
        let limits = state.limits;
        let mut kept_ids: Vec<u64> = state
            .taken
            .iter()
            .filter(|(_, taken)| taken.public_live())
            .map(|(&id, _)| id)
            .collect();
        // The oldest first: those who came first keep their seats.
        kept_ids.sort_unstable();
        // The downloads stay: they end soon.
        let mut total = state.public() - kept_ids.len() as u32;
        let mut per_stream: HashMap<Watched, u32> = HashMap::new();
        let mut per_address: HashMap<IpAddr, u32> = HashMap::new();
        let mut over = Vec::new();
        for id in kept_ids {
            let taken = &state.taken[&id];
            let stream = per_stream.entry(taken.watched).or_default();
            let address = per_address.entry(taken.address).or_default();
            if limits.per_stream.is_some_and(|seats| *stream >= seats)
                || limits.total.is_some_and(|seats| total >= seats)
                || limits
                    .per_address
                    .is_some_and(|streams| *address >= streams)
            {
                over.push(id);
            } else {
                *stream += 1;
                *address += 1;
                total += 1;
            }
        }
        state.end(&over)
    }

    /// Whether an owner stopped the streams.
    pub fn paused(&self) -> bool {
        self.state.lock().unwrap().paused
    }

    /// Stops the streams, or lets them go on: stopping ends every live
    /// stream, the admins' too (how many), and refuses anyone but an admin
    /// until they go on. The downloads under way finish.
    pub fn set_paused(&self, paused: bool) -> u32 {
        let mut state = self.state.lock().unwrap();
        state.paused = paused;
        if !paused {
            return 0;
        }
        let live: Vec<u64> = state
            .taken
            .iter()
            .filter(|(_, taken)| taken.watched.live())
            .map(|(&id, _)| id)
            .collect();
        state.end(&live)
    }

    /// A seat of `watched` for `holder` at `address`.
    pub fn take(
        self: &Arc<Self>,
        watched: Watched,
        holder: Holder,
        address: IpAddr,
    ) -> Result<Seat, NoSeat> {
        let address = address_bucket(address.to_canonical());
        let mut state = self.state.lock().unwrap();
        let public = holder == Holder::Public;
        if public {
            if state.paused {
                return state.refuse(NoSeat::Paused);
            }
            // A download is no join: the public API keeps its own pace.
            if watched.live() && !self.joins.allow(address) {
                return state.refuse(NoSeat::TooOften);
            }
        }
        let own = (public && watched.live())
            .then(|| {
                state
                    .taken
                    .iter()
                    .find(|(_, taken)| {
                        taken.public_live() && taken.watched == watched && taken.address == address
                    })
                    .map(|(&id, _)| id)
            })
            .flatten();
        if let Some(own) = own {
            // The address's own seat: the old connection's stream ends.
            state.taken.remove(&own);
        } else if public {
            let limits = state.limits;
            // Anyone's live seats of the stream, and of the address.
            let (of_stream, of_address) = state
                .taken
                .values()
                .filter(|taken| taken.public_live())
                .fold((0u32, 0u32), |(stream, from), taken| {
                    (
                        stream + u32::from(taken.watched == watched),
                        from + u32::from(taken.address == address),
                    )
                });
            let total = state.public();
            if watched.live()
                && let Some(seats) = limits.per_stream
                && of_stream >= seats
            {
                return state.refuse(NoSeat::StreamFull(seats));
            }
            if let Some(seats) = limits.total
                && total >= seats
            {
                return state.refuse(NoSeat::ServerFull(seats));
            }
            if watched.live()
                && let Some(streams) = limits.per_address
                && of_address >= streams
            {
                return state.refuse(NoSeat::AddressBusy(streams));
            }
        }
        state.next += 1;
        let id = state.next;
        let (kept_sender, kept) = watch::channel(());
        state.taken.insert(
            id,
            Taken {
                watched,
                holder,
                address,
                _kept: kept_sender,
            },
        );
        if watched.live() {
            state.tally.joins += 1;
        }
        let counts = state.counts();
        state.tally.peak = state.tally.peak.most(counts);
        Ok(Seat {
            seats: Arc::downgrade(self),
            id,
            kept,
        })
    }

    /// Anyone's spectators of `watched`.
    pub fn watching(&self, watched: Watched) -> u32 {
        let state = self.state.lock().unwrap();
        state
            .taken
            .values()
            .filter(|taken| taken.public_live() && taken.watched == watched)
            .count() as u32
    }

    /// Anyone's seats taken, live and downloads: [`SeatLimits::total`]
    /// counts them.
    pub fn taken(&self) -> u32 {
        self.state.lock().unwrap().public()
    }

    /// The seats held now, by kind.
    pub fn counts(&self) -> Counts {
        self.state.lock().unwrap().counts()
    }

    /// The live streams watched now, the most watched first.
    pub fn watched(&self) -> Vec<WatchedNow> {
        let state = self.state.lock().unwrap();
        let mut by: HashMap<Watched, WatchedNow> = HashMap::new();
        for taken in state.taken.values().filter(|taken| taken.watched.live()) {
            let now = by.entry(taken.watched).or_insert(WatchedNow {
                watched: taken.watched,
                spectators: 0,
                admins: 0,
            });
            match taken.holder {
                Holder::Public => now.spectators += 1,
                Holder::Admin => now.admins += 1,
            }
        }
        let mut watched: Vec<WatchedNow> = by.into_values().collect();
        watched.sort_by_key(|now| {
            (
                std::cmp::Reverse(now.spectators + now.admins),
                match now.watched {
                    Watched::Match(id) | Watched::Set(id) | Watched::Replay(id, _) => id,
                },
            )
        });
        watched
    }

    /// What the seats did since the last tally; the next one counts from
    /// now, its peak from the seats held now.
    pub fn tally(&self) -> Tally {
        let mut state = self.state.lock().unwrap();
        let counts = state.counts();
        let tally = Tally {
            peak: state.tally.peak.most(counts),
            ..state.tally
        };
        state.tally = Tally {
            peak: counts,
            ..Tally::default()
        };
        tally
    }

    /// Whether a new spectator of `watched` would find no seat: every one
    /// taken, or the streams stopped.
    pub fn full(&self, watched: Watched) -> bool {
        let state = self.state.lock().unwrap();
        let limits = state.limits;
        state.paused
            || limits.per_stream.is_some_and(|seats| {
                state
                    .taken
                    .values()
                    .filter(|taken| taken.public_live() && taken.watched == watched)
                    .count() as u32
                    >= seats
            })
            || limits.total.is_some_and(|seats| state.public() >= seats)
    }
}

/// The limits as an owner set them last.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SetLimits {
    pub limits: SeatLimits,
    pub changed_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub changed_at: OffsetDateTime,
}

/// The limits an owner set, if one ever did.
pub async fn stored(pool: &PgPool) -> Result<Option<SetLimits>, sqlx::Error> {
    let row = sqlx::query!(
        "SELECT per_stream, total, per_address, catch_up_kib, changed_by, changed_at
         FROM stream_seats"
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| SetLimits {
        limits: SeatLimits {
            per_stream: row.per_stream.map(|seats| seats as u32),
            total: row.total.map(|seats| seats as u32),
            per_address: row.per_address.map(|seats| seats as u32),
            catch_up_kib: row.catch_up_kib.map(|kib| kib as u32),
        },
        changed_by: row.changed_by,
        changed_at: row.changed_at,
    }))
}

/// Keeps `limits` for the owner `by`.
pub async fn store(pool: &PgPool, limits: SeatLimits, by: &str) -> Result<SetLimits, sqlx::Error> {
    let to_sql = |limit: Option<u32>| limit.map(|limit| limit as i32);
    let row = sqlx::query!(
        "INSERT INTO stream_seats (per_stream, total, per_address, catch_up_kib, changed_by)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (only_row) DO UPDATE
         SET per_stream = excluded.per_stream, total = excluded.total,
             per_address = excluded.per_address, catch_up_kib = excluded.catch_up_kib,
             changed_by = excluded.changed_by, changed_at = now()
         RETURNING changed_by, changed_at",
        to_sql(limits.per_stream),
        to_sql(limits.total),
        to_sql(limits.per_address),
        to_sql(limits.catch_up_kib),
        by,
    )
    .fetch_one(pool)
    .await?;
    Ok(SetLimits {
        limits,
        changed_by: row.changed_by,
        changed_at: row.changed_at,
    })
}

#[cfg(test)]
mod tests {
    use std::net::Ipv6Addr;

    use super::*;

    fn address(last: u8) -> IpAddr {
        IpAddr::from([198, 51, 100, last])
    }

    fn limited(
        per_stream: Option<u32>,
        total: Option<u32>,
        per_address: Option<u32>,
    ) -> Arc<Seats> {
        let seats = Arc::new(Seats::default());
        seats.set_limits(SeatLimits {
            per_stream,
            total,
            per_address,
            catch_up_kib: None,
        });
        seats
    }

    fn public(seats: &Arc<Seats>, watched: Watched, last: u8) -> Result<Seat, NoSeat> {
        seats.take(watched, Holder::Public, address(last))
    }

    #[test]
    fn without_limits_everyone_gets_a_seat() {
        let seats = Arc::new(Seats::default());
        let taken: Vec<Seat> = (1..=11)
            .map(|last| public(&seats, Watched::Match(1), last).unwrap())
            .collect();
        assert_eq!(seats.watching(Watched::Match(1)), 11);
        assert!(!seats.full(Watched::Match(1)));
        drop(taken);
        assert_eq!(seats.taken(), 0);
    }

    #[test]
    fn a_stream_and_the_server_fill_up() {
        let seats = limited(Some(2), Some(3), None);
        let _first = public(&seats, Watched::Match(1), 1).unwrap();
        let second = public(&seats, Watched::Match(1), 2).unwrap();
        assert!(seats.full(Watched::Match(1)));
        assert_eq!(
            public(&seats, Watched::Match(1), 3).err(),
            Some(NoSeat::StreamFull(2))
        );
        let _set = public(&seats, Watched::Set(1), 3).unwrap();
        assert!(seats.full(Watched::Set(9)), "the server's seats are taken");
        assert_eq!(
            public(&seats, Watched::Set(9), 4).err(),
            Some(NoSeat::ServerFull(3))
        );
        // A spectator leaves: the seat is free.
        drop(second);
        assert!(!seats.full(Watched::Match(1)));
        assert!(public(&seats, Watched::Match(1), 4).is_ok());
    }

    #[tokio::test]
    async fn an_address_takes_its_own_seat_over() {
        let seats = limited(Some(1), None, None);
        let old = public(&seats, Watched::Match(1), 1).unwrap();
        let ended = old.ended();
        // Another of the address's connections, from the same /64 for IPv6.
        let new = public(&seats, Watched::Match(1), 1).unwrap();
        tokio::time::timeout(Duration::from_secs(1), ended)
            .await
            .expect("the old connection's stream ends");
        assert_eq!(seats.watching(Watched::Match(1)), 1);
        drop(old);
        assert_eq!(seats.watching(Watched::Match(1)), 1, "the new one keeps it");
        drop(new);
        assert_eq!(seats.taken(), 0);

        let v6 = |last: u16| IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 0, 0, 0, last));
        let _first = seats
            .take(Watched::Match(2), Holder::Public, v6(1))
            .unwrap();
        let _second = seats
            .take(Watched::Match(2), Holder::Public, v6(2))
            .unwrap();
        assert_eq!(seats.watching(Watched::Match(2)), 1);
        // A take-over ends nobody's stream for the meter.
        assert_eq!(seats.tally().ended, 0);
    }

    #[test]
    fn an_address_watches_so_many_streams() {
        let seats = limited(None, None, Some(2));
        let _one = public(&seats, Watched::Match(1), 1).unwrap();
        let _two = public(&seats, Watched::Set(1), 1).unwrap();
        assert_eq!(
            public(&seats, Watched::Match(2), 1).err(),
            Some(NoSeat::AddressBusy(2))
        );
        assert!(public(&seats, Watched::Match(2), 2).is_ok());
        // A download is no stream an address watches.
        assert!(public(&seats, Watched::Replay(5, 1), 1).is_ok());
    }

    #[test]
    fn an_address_that_keeps_joining_waits() {
        let seats = Arc::new(Seats::default());
        for _ in 0..JOINS_PER_WINDOW {
            public(&seats, Watched::Match(1), 1).unwrap();
        }
        assert_eq!(
            public(&seats, Watched::Match(1), 1).err(),
            Some(NoSeat::TooOften)
        );
        assert!(public(&seats, Watched::Match(1), 2).is_ok());
        assert_eq!(seats.tally().refused, 1);
    }

    #[test]
    fn a_lower_limit_keeps_the_seats_taken() {
        let seats = Arc::new(Seats::default());
        let _taken: Vec<Seat> = (1..=3)
            .map(|last| public(&seats, Watched::Match(1), last).unwrap())
            .collect();
        seats.set_limits(SeatLimits {
            per_stream: Some(2),
            ..SeatLimits::default()
        });
        assert_eq!(seats.watching(Watched::Match(1)), 3);
        assert_eq!(
            public(&seats, Watched::Match(1), 4).err(),
            Some(NoSeat::StreamFull(2))
        );
        // A spectator already seated comes back.
        assert!(public(&seats, Watched::Match(1), 2).is_ok());
    }

    #[tokio::test]
    async fn a_trim_ends_the_newest_seats_over_the_limits() {
        let seats = Arc::new(Seats::default());
        let first = public(&seats, Watched::Match(1), 1).unwrap();
        let second = public(&seats, Watched::Match(1), 2).unwrap();
        let third = public(&seats, Watched::Match(1), 3).unwrap();
        let other = public(&seats, Watched::Set(4), 4).unwrap();
        let admin = seats
            .take(Watched::Match(1), Holder::Admin, address(9))
            .unwrap();
        let download = public(&seats, Watched::Replay(7, 1), 5).unwrap();
        seats.set_limits(SeatLimits {
            per_stream: Some(2),
            total: Some(3),
            ..SeatLimits::default()
        });
        // The download counts; the third of match 1 and then the set's are
        // over.
        assert_eq!(seats.trim(), 2);
        for ended in [&third, &other] {
            tokio::time::timeout(Duration::from_secs(1), ended.ended())
                .await
                .expect("its stream ends");
        }
        assert_eq!(seats.watching(Watched::Match(1)), 2);
        assert_eq!(seats.counts().admins, 1, "the admin's stays");
        assert_eq!(seats.tally().ended, 2);
        drop((first, second, admin, download));
    }

    #[tokio::test]
    async fn a_stop_ends_every_live_stream_and_lets_only_admins_in() {
        let seats = Arc::new(Seats::default());
        let spectator = public(&seats, Watched::Match(1), 1).unwrap();
        let admin = seats
            .take(Watched::Set(2), Holder::Admin, address(9))
            .unwrap();
        let download = public(&seats, Watched::Replay(3, 1), 2).unwrap();
        assert_eq!(seats.set_paused(true), 2);
        for ended in [&spectator, &admin] {
            tokio::time::timeout(Duration::from_secs(1), ended.ended())
                .await
                .expect("its stream ends");
        }
        assert!(seats.paused() && seats.full(Watched::Match(1)));
        assert_eq!(
            seats.counts(),
            Counts {
                spectators: 0,
                admins: 0,
                downloads: 1
            },
            "the download under way finishes"
        );
        assert_eq!(
            public(&seats, Watched::Match(1), 1).err(),
            Some(NoSeat::Paused)
        );
        assert_eq!(
            public(&seats, Watched::Replay(3, 2), 2).err(),
            Some(NoSeat::Paused)
        );
        let _admin = seats
            .take(Watched::Match(1), Holder::Admin, address(9))
            .unwrap();
        assert_eq!(seats.set_paused(false), 0);
        assert!(public(&seats, Watched::Match(1), 1).is_ok());
        drop(download);
    }

    #[test]
    fn admins_are_counted_but_never_refused() {
        let seats = limited(Some(0), Some(0), Some(1));
        let admins: Vec<Seat> = (1..=3)
            .map(|_| {
                seats
                    .take(Watched::Match(1), Holder::Admin, address(9))
                    .unwrap()
            })
            .collect();
        assert_eq!(seats.counts().admins, 3);
        assert_eq!(seats.watching(Watched::Match(1)), 0);
        assert_eq!(seats.taken(), 0);
        assert_eq!(
            seats.watched(),
            [WatchedNow {
                watched: Watched::Match(1),
                spectators: 0,
                admins: 3
            }]
        );
        drop(admins);
    }

    #[test]
    fn a_tally_tells_the_most_held_and_starts_again() {
        let seats = Arc::new(Seats::default());
        let one = public(&seats, Watched::Match(1), 1).unwrap();
        let two = public(&seats, Watched::Match(1), 2).unwrap();
        let _admin = seats
            .take(Watched::Match(1), Holder::Admin, address(9))
            .unwrap();
        drop((one, two));
        let tally = seats.tally();
        assert_eq!(
            (tally.peak.spectators, tally.peak.admins, tally.joins),
            (2, 1, 3)
        );
        // The next counts from the seats held now.
        let tally = seats.tally();
        assert_eq!(
            (tally.peak.spectators, tally.peak.admins, tally.joins),
            (0, 1, 0)
        );
    }

    #[test]
    fn limits_an_owner_may_set() {
        assert!(SeatLimits::default().valid());
        let set = |per_stream, total, per_address, catch_up_kib| SeatLimits {
            per_stream,
            total,
            per_address,
            catch_up_kib,
        };
        assert!(set(Some(0), Some(0), Some(1), Some(1)).valid());
        assert!(!set(None, None, Some(0), None).valid());
        assert!(!set(Some(MOST_SEATS + 1), None, None, None).valid());
        assert!(!set(None, None, None, Some(0)).valid());
        assert!(!set(None, None, None, Some(MOST_KIB + 1)).valid());
    }

    #[sqlx::test]
    async fn the_owners_limits_are_kept(pool: PgPool) {
        assert_eq!(stored(&pool).await.unwrap(), None);
        let limits = SeatLimits {
            per_stream: Some(20),
            total: None,
            per_address: Some(2),
            catch_up_kib: Some(2048),
        };
        store(&pool, limits, "owner@example.com").await.unwrap();
        let other = SeatLimits {
            total: Some(150),
            catch_up_kib: None,
            ..limits
        };
        let set = store(&pool, other, "other@example.com").await.unwrap();
        assert_eq!(stored(&pool).await.unwrap(), Some(set.clone()));
        assert_eq!(
            (set.limits, set.changed_by.as_str()),
            (other, "other@example.com")
        );
    }
}
