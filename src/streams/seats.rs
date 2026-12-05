//! The spectators' seats (docs/reports.md, "Seats"). Every spectator who
//! came by the launcher's Live page holds one while their stream runs: of
//! the match or tournament set they watch, of the server, of their address.
//! An owner sets how many there are on the dashboard's Maintenance page, at
//! once and kept across restarts; a limit not set is no limit. The admins'
//! own Watch takes none: it is never refused.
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

/// How many spectators may watch; none of a limit: no limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatLimits {
    /// Of one match or tournament set.
    pub per_stream: Option<u32>,
    /// Of all of them together.
    pub total: Option<u32>,
    /// Streams one address watches at once (an IPv6 address counts with its
    /// /64).
    pub per_address: Option<u32>,
}

impl SeatLimits {
    /// Whether each limit is one an owner may set: from 0 (nobody watches),
    /// an address's from 1.
    pub fn valid(&self) -> bool {
        let within = |limit: Option<u32>, least: u32| {
            limit.is_none_or(|limit| (least..=MOST_SEATS).contains(&limit))
        };
        within(self.per_stream, 0) && within(self.total, 0) && within(self.per_address, 1)
    }
}

/// What a spectator watches.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Watched {
    Match(i64),
    Set(i64),
}

/// Why a spectator gets no seat.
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
        }
    }
}

/// The seats taken now, and the limits.
pub struct Seats {
    state: Mutex<State>,
    joins: PerAddress,
}

#[derive(Default)]
struct State {
    limits: SeatLimits,
    next: u64,
    taken: HashMap<u64, Taken>,
}

struct Taken {
    watched: Watched,
    address: IpAddr,
    /// Dropped when another connection takes the seat over.
    _kept: watch::Sender<()>,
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
    /// Ready once another connection of the same address took the seat:
    /// this one's stream ends then.
    pub fn taken_over(&self) -> impl Future<Output = ()> + Send + 'static {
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

    /// From now on; the seats taken stay, a lower limit refuses the next.
    pub fn set_limits(&self, limits: SeatLimits) {
        self.state.lock().unwrap().limits = limits;
    }

    /// A seat of `watched` for a spectator at `address`.
    pub fn take(self: &Arc<Self>, watched: Watched, address: IpAddr) -> Result<Seat, NoSeat> {
        let address = address_bucket(address.to_canonical());
        if !self.joins.allow(address) {
            return Err(NoSeat::TooOften);
        }
        let mut state = self.state.lock().unwrap();
        let own = state
            .taken
            .iter()
            .find(|(_, taken)| taken.watched == watched && taken.address == address)
            .map(|(&id, _)| id);
        if let Some(own) = own {
            // The address's own seat: the old connection's stream ends.
            state.taken.remove(&own);
        } else {
            let limits = state.limits;
            let count = |of: &dyn Fn(&Taken) -> bool| {
                state.taken.values().filter(|taken| of(taken)).count() as u32
            };
            if let Some(seats) = limits.per_stream
                && count(&|taken| taken.watched == watched) >= seats
            {
                return Err(NoSeat::StreamFull(seats));
            }
            if let Some(seats) = limits.total
                && state.taken.len() as u32 >= seats
            {
                return Err(NoSeat::ServerFull(seats));
            }
            if let Some(streams) = limits.per_address
                && count(&|taken| taken.address == address) >= streams
            {
                return Err(NoSeat::AddressBusy(streams));
            }
        }
        state.next += 1;
        let id = state.next;
        let (kept_sender, kept) = watch::channel(());
        state.taken.insert(
            id,
            Taken {
                watched,
                address,
                _kept: kept_sender,
            },
        );
        Ok(Seat {
            seats: Arc::downgrade(self),
            id,
            kept,
        })
    }

    /// The spectators of `watched`.
    pub fn watching(&self, watched: Watched) -> u32 {
        let state = self.state.lock().unwrap();
        state
            .taken
            .values()
            .filter(|taken| taken.watched == watched)
            .count() as u32
    }

    /// All the seats taken.
    pub fn taken(&self) -> u32 {
        self.state.lock().unwrap().taken.len() as u32
    }

    /// Whether a new spectator of `watched` would find every seat taken.
    pub fn full(&self, watched: Watched) -> bool {
        let state = self.state.lock().unwrap();
        let limits = state.limits;
        limits.per_stream.is_some_and(|seats| {
            state
                .taken
                .values()
                .filter(|taken| taken.watched == watched)
                .count() as u32
                >= seats
        }) || limits
            .total
            .is_some_and(|seats| state.taken.len() as u32 >= seats)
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
        "SELECT per_stream, total, per_address, changed_by, changed_at FROM stream_seats"
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| SetLimits {
        limits: SeatLimits {
            per_stream: row.per_stream.map(|seats| seats as u32),
            total: row.total.map(|seats| seats as u32),
            per_address: row.per_address.map(|seats| seats as u32),
        },
        changed_by: row.changed_by,
        changed_at: row.changed_at,
    }))
}

/// Keeps `limits` for the owner `by`.
pub async fn store(pool: &PgPool, limits: SeatLimits, by: &str) -> Result<SetLimits, sqlx::Error> {
    let to_sql = |limit: Option<u32>| limit.map(|limit| limit as i32);
    let row = sqlx::query!(
        "INSERT INTO stream_seats (per_stream, total, per_address, changed_by)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (only_row) DO UPDATE
         SET per_stream = excluded.per_stream, total = excluded.total,
             per_address = excluded.per_address, changed_by = excluded.changed_by,
             changed_at = now()
         RETURNING changed_by, changed_at",
        to_sql(limits.per_stream),
        to_sql(limits.total),
        to_sql(limits.per_address),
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
        });
        seats
    }

    #[test]
    fn without_limits_everyone_gets_a_seat() {
        let seats = Arc::new(Seats::default());
        let taken: Vec<Seat> = (1..=11)
            .map(|last| seats.take(Watched::Match(1), address(last)).unwrap())
            .collect();
        assert_eq!(seats.watching(Watched::Match(1)), 11);
        assert!(!seats.full(Watched::Match(1)));
        drop(taken);
        assert_eq!(seats.taken(), 0);
    }

    #[test]
    fn a_stream_and_the_server_fill_up() {
        let seats = limited(Some(2), Some(3), None);
        let _first = seats.take(Watched::Match(1), address(1)).unwrap();
        let second = seats.take(Watched::Match(1), address(2)).unwrap();
        assert!(seats.full(Watched::Match(1)));
        assert_eq!(
            seats.take(Watched::Match(1), address(3)).err(),
            Some(NoSeat::StreamFull(2))
        );
        let _set = seats.take(Watched::Set(1), address(3)).unwrap();
        assert!(seats.full(Watched::Set(9)), "the server's seats are taken");
        assert_eq!(
            seats.take(Watched::Set(9), address(4)).err(),
            Some(NoSeat::ServerFull(3))
        );
        // A spectator leaves: the seat is free.
        drop(second);
        assert!(!seats.full(Watched::Match(1)));
        assert!(seats.take(Watched::Match(1), address(4)).is_ok());
    }

    #[tokio::test]
    async fn an_address_takes_its_own_seat_over() {
        let seats = limited(Some(1), None, None);
        let old = seats.take(Watched::Match(1), address(1)).unwrap();
        let ended = old.taken_over();
        // Another of the address's connections, from the same /64 for IPv6.
        let new = seats.take(Watched::Match(1), address(1)).unwrap();
        tokio::time::timeout(Duration::from_secs(1), ended)
            .await
            .expect("the old connection's stream ends");
        assert_eq!(seats.watching(Watched::Match(1)), 1);
        drop(old);
        assert_eq!(seats.watching(Watched::Match(1)), 1, "the new one keeps it");
        drop(new);
        assert_eq!(seats.taken(), 0);

        let v6 = |last: u16| IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 0, 0, 0, last));
        let _first = seats.take(Watched::Match(2), v6(1)).unwrap();
        let _second = seats.take(Watched::Match(2), v6(2)).unwrap();
        assert_eq!(seats.watching(Watched::Match(2)), 1);
    }

    #[test]
    fn an_address_watches_so_many_streams() {
        let seats = limited(None, None, Some(2));
        let _one = seats.take(Watched::Match(1), address(1)).unwrap();
        let _two = seats.take(Watched::Set(1), address(1)).unwrap();
        assert_eq!(
            seats.take(Watched::Match(2), address(1)).err(),
            Some(NoSeat::AddressBusy(2))
        );
        assert!(seats.take(Watched::Match(2), address(2)).is_ok());
    }

    #[test]
    fn an_address_that_keeps_joining_waits() {
        let seats = Arc::new(Seats::default());
        for _ in 0..JOINS_PER_WINDOW {
            seats.take(Watched::Match(1), address(1)).unwrap();
        }
        assert_eq!(
            seats.take(Watched::Match(1), address(1)).err(),
            Some(NoSeat::TooOften)
        );
        assert!(seats.take(Watched::Match(1), address(2)).is_ok());
    }

    #[test]
    fn a_lower_limit_keeps_the_seats_taken() {
        let seats = Arc::new(Seats::default());
        let _taken: Vec<Seat> = (1..=3)
            .map(|last| seats.take(Watched::Match(1), address(last)).unwrap())
            .collect();
        seats.set_limits(SeatLimits {
            per_stream: Some(2),
            ..SeatLimits::default()
        });
        assert_eq!(seats.watching(Watched::Match(1)), 3);
        assert_eq!(
            seats.take(Watched::Match(1), address(4)).err(),
            Some(NoSeat::StreamFull(2))
        );
        // A spectator already seated comes back.
        assert!(seats.take(Watched::Match(1), address(2)).is_ok());
    }

    #[test]
    fn limits_an_owner_may_set() {
        assert!(SeatLimits::default().valid());
        let set = |per_stream, total, per_address| SeatLimits {
            per_stream,
            total,
            per_address,
        };
        assert!(set(Some(0), Some(0), Some(1)).valid());
        assert!(!set(None, None, Some(0)).valid());
        assert!(!set(Some(MOST_SEATS + 1), None, None).valid());
    }

    #[sqlx::test]
    async fn the_owners_limits_are_kept(pool: PgPool) {
        assert_eq!(stored(&pool).await.unwrap(), None);
        let limits = SeatLimits {
            per_stream: Some(20),
            total: None,
            per_address: Some(2),
        };
        store(&pool, limits, "owner@example.com").await.unwrap();
        let other = SeatLimits {
            total: Some(150),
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
