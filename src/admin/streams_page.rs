//! The Streams page (docs/reports.md, "Streams"): the live streams and the
//! replays the server sends, as the meter counts them (`crate::streams`),
//! the streams watched now, and the owners' controls: the limits, and the
//! switch that stops every live stream.

use std::sync::Arc;

use serde::Serialize;
use sqlx::PgPool;

use crate::{
    reports,
    streams::{
        self, Column, Counts, MOST_KIB, MOST_SEATS, Point, SeatLimits, SetLimits, Streams, Watched,
    },
    switches::{self, Switch},
};

#[derive(Serialize)]
pub struct StreamsPage {
    /// None on a server that keeps no replays: it streams nothing.
    streams: Option<Sent>,
}

#[derive(Serialize)]
struct Sent {
    /// Whether an owner stopped the live streams, and who switched last.
    stopped: bool,
    switched: Option<Switch>,
    /// The limits in force, and as an owner set them last.
    limits: SeatLimits,
    set: Option<SetLimits>,
    most_seats: u32,
    most_kib: u32,
    /// The seats held now, and of them those [`SeatLimits::total`] counts.
    now: Counts,
    taken: u32,
    /// The games the server holds the streams of (the last half hour), those
    /// of them under way, and their bytes in memory.
    games: u32,
    streaming: u32,
    held: u64,
    /// The live streams watched now, the most watched first.
    watched: Vec<WatchedRow>,
    /// The meter's points of the last minutes, a point every few seconds.
    every_seconds: u64,
    recent: Vec<Point>,
    /// The samples of the last hours, in columns.
    history_hours: i64,
    history_minutes: i32,
    history: Vec<Column>,
}

#[derive(Serialize)]
struct WatchedRow {
    /// `match` or `set`.
    kind: &'static str,
    id: i64,
    spectators: u32,
    admins: u32,
    /// Whether the stream's seats are all taken.
    full: bool,
    /// What its spectators are shown over it (`/info`): the players, the
    /// games; none when the database does not know it.
    info: Option<Arc<serde_json::Value>>,
}

pub async fn read(
    pool: &PgPool,
    streams: Option<&Arc<Streams>>,
) -> Result<StreamsPage, sqlx::Error> {
    let Some(streams) = streams else {
        return Ok(StreamsPage { streams: None });
    };
    let mut watched = Vec::new();
    for now in streams.seats.watched() {
        let (kind, id) = match now.watched {
            Watched::Match(id) => ("match", id),
            Watched::Set(id) => ("set", id),
            Watched::Replay(..) => continue,
        };
        watched.push(WatchedRow {
            kind,
            id,
            spectators: now.spectators,
            admins: now.admins,
            full: streams.seats.full(now.watched),
            info: reports::info(streams, pool, now.watched).await?,
        });
    }
    let (games, streaming, held) = streams.held();
    Ok(StreamsPage {
        streams: Some(Sent {
            stopped: streams.seats.paused(),
            switched: switches::get(pool, switches::STREAMS_PAUSED).await?,
            limits: streams.seats.limits(),
            set: streams::stored_seat_limits(pool).await?,
            most_seats: MOST_SEATS,
            most_kib: MOST_KIB,
            now: streams.seats.counts(),
            taken: streams.seats.taken(),
            games,
            streaming,
            held: held as u64,
            watched,
            every_seconds: streams::METER_EVERY.as_secs(),
            recent: streams.meter.recent(),
            history_hours: streams::HISTORY_HOURS,
            history_minutes: streams::HISTORY_MINUTES,
            history: streams::stream_history(pool).await?,
        }),
    })
}
