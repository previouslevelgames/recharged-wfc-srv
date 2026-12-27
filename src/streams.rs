//! Live streams of online games (docs/reports.md, "Live streams"). While a
//! game the server keeps replays of is played ([`crate::replays`]), the
//! Recharged games send it their steps as each becomes final: the same bytes
//! as the game's replay stream, from its start. Both sides send; their steps
//! are the same, so the server keeps one buffer per game and takes each byte
//! from whichever side sends it first. The setups before the steps differ in
//! which machine was local, and two versions of Recharged may write them in
//! different sizes: the first that comes whole is the game's, and a side's
//! steps are counted from the end of its own ([`Streams::send`]). Admins watch
//! from the Matches page: its Watch button hands Recharged a ticket, and
//! Recharged plays the match from the stream, about half a second behind the
//! players. A tournament set's Watch follows the set's games instead, each a
//! match of its own ([`Streams::watch_set`]).
//!
//! Nothing here touches the match: the games send from a thread of their own,
//! at the lowest priority, and the server only keeps the bytes for a while and
//! passes them on.
//!
//! The spectators of a game share what the server holds of it (docs/reports.md,
//! "Streams"): its bytes in pages of [`PAGE`], each a frame made once and sent
//! as it is to everyone who catches up, and the database's answers about the
//! match or set ([`shared`]). At the game's live edge, what came in [`FLUSH`]
//! goes in one frame; a spectator who catches up takes the upload at the
//! owner's catch-up speed, which all of them share ([`pace`]), and so do the
//! replays sent. The seats ([`seats`]) and the meter ([`meter`]) make the
//! dashboard's Streams page.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use axum::body::Bytes;
use futures_util::{Stream, stream};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use sqlx::PgPool;
use time::OffsetDateTime;
use tokio::{sync::watch, time::MissedTickBehavior};
use tracing::warn;

use crate::{
    profiles::tournaments::watched::{self, RecordedGame, SetMatch, WatchedSet},
    replays::Replays,
    reports::coming::Coming,
};

mod meter;
mod pace;
mod seats;
mod shared;
use meter::Meter;
pub(crate) use meter::{
    Column, EVERY as METER_EVERY, HISTORY_HOURS, HISTORY_MINUTES, Point, Sent,
    history as stream_history,
};
use pace::Pacer;
pub(crate) use seats::{
    Counts, Holder, MOST_KIB, MOST_SEATS, NoSeat, Seat, SeatLimits, Seats, SetLimits, Watched,
    store as store_seat_limits, stored as stored_seat_limits,
};
use shared::Shared;

/// A game's stream at most: an hour of a match of four machines fits.
pub const MAX_GAME_BYTES: usize = 8 * 1024 * 1024;
/// A stream starts with its version and its setup's size (u32 LE each), then
/// comes the setup, of this many bytes at most (a live one has 246).
const MAX_SETUP: usize = 4096;
/// All the games' streams kept at once, at most.
const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;
/// A game's stream stays this long after its last bytes, for a spectator
/// who comes late.
const KEPT_FOR: Duration = Duration::from_secs(30 * 60);
/// A spectator hears from the server at least this often.
pub const KEEPALIVE: Duration = Duration::from_secs(5);
/// How long a watch ticket lasts.
const TICKET_TTL: Duration = Duration::from_secs(4 * 60 * 60);
/// Bytes of the HMAC-SHA256 a ticket keeps.
const TAG_LEN: usize = 16;
/// What a ticket lets its holder watch: a match, or a tournament set (its
/// tag is made with this before it, so neither passes for the other).
const SET_TICKET: &[u8] = b"tournament set\0";
/// A ticket of the launcher's Live page (docs/reports.md, "Live games"),
/// for anyone: its holder takes a seat ([`Seats`]), an admin's does not.
const PUBLIC_TICKET: &[u8] = b"live list\0";
const PUBLIC_SET_TICKET: &[u8] = b"live list set\0";
/// A game's bytes are held in pages of this many: each whole page is one
/// frame, made once.
const PAGE: usize = 64 * 1024;
/// A frame of more of a game's bytes than this is for a spectator who
/// catches up: it waits for the catch-up speed. Less is the live edge (a
/// game sends about half a KiB a second).
const CATCH_UP_FROM: usize = 16 * 1024;
/// At a game's live edge, what came within this goes in one frame (the
/// games send every 100 ms; Recharged keeps two seconds in hand).
const FLUSH: Duration = Duration::from_millis(250);
/// The database's answers the spectators share: whether a match is still
/// played, a set and its matches, and what Recharged shows over the game.
const SHARED_FOR: Duration = KEEPALIVE;
const INFO_FOR: Duration = Duration::from_secs(2);

/// What a spectator's stream is made of: frames of a kind byte, a
/// little-endian length (u32) and that many bytes.
pub const FRAME_KEEPALIVE: u8 = 0;
/// A game of the match starts (its number, u32 LE); its stream follows from
/// its first byte. In a tournament set's stream the number counts the games
/// followed (each new game has a new one), then come the set's number for
/// the game (u32 LE), a byte of flags ([`GAME_FLIPPED`], [`GAME_RECORDED`]),
/// the online match (i64 LE) and its game there (u32 LE).
pub const FRAME_GAME: u8 = 1;
/// The set's away player plays the game's home side.
pub const GAME_FLIPPED: u8 = 1;
/// A game of the set's recording, played again from its kept replay: it
/// comes whole, as one [`FRAME_REPLAY`].
pub const GAME_RECORDED: u8 = 2;
/// The game's next bytes.
pub const FRAME_DATA: u8 = 2;
/// The game's stream is complete.
pub const FRAME_END: u8 = 3;
/// A side skipped a part of a cutscene of the game: the part's number in the
/// game (u16 LE, the presentation's bypass number) and when, in hundredths of a
/// second after the part began (u16 LE). A spectator skips it too.
pub const FRAME_SKIP: u8 = 4;
/// The parts a game keeps skips of, at most.
pub const MAX_SKIPS: usize = 512;
/// A recorded game's kept replay, the file as the game sent it (its skips
/// are in it): the game's whole stream.
pub const FRAME_REPLAY: u8 = 5;

/// What a match's or set's spectators are shown over it (`/info`), as the
/// database last told: none when there is no such match or set.
pub(crate) type Info = Option<Arc<serde_json::Value>>;

/// The live games and the key of the watch tickets.
pub(crate) struct Streams {
    key: [u8; 32],
    games: Mutex<HashMap<(i64, i32), Arc<LiveGame>>>,
    total: AtomicUsize,
    /// Bumped whenever a game starts, for spectators waiting for one.
    started: watch::Sender<u64>,
    /// The seats of the streams sent.
    pub seats: Arc<Seats>,
    /// What the streams send.
    pub meter: Meter,
    pacer: Pacer,
    /// A match's state in `online_matches`.
    match_states: Shared<i64, Option<String>>,
    /// A set and its players' matches.
    set_looks: Shared<i64, (Option<WatchedSet>, Vec<SetMatch>)>,
    /// What `/info` answers.
    pub infos: Shared<Watched, Info>,
    /// The matches about to be played.
    pub coming: Coming,
}

/// One game's stream as the server holds it.
pub(crate) struct LiveGame {
    state: Mutex<GameState>,
    changed: watch::Sender<u64>,
}

struct GameState {
    /// The whole pages, each the [`FRAME_DATA`] that sends it.
    pages: Vec<Bytes>,
    /// The page being filled.
    open: Vec<u8>,
    /// The size of the stream's start (its setup and what is before it), and
    /// of the one each side sent, by its profile.
    start: Option<usize>,
    starts: HashMap<i32, usize>,
    complete: bool,
    touched: Instant,
    /// The parts of cutscenes skipped, in the order the sides said so: each
    /// part once (its number, when).
    skips: Vec<(u16, u16)>,
}

impl GameState {
    fn new() -> Self {
        Self {
            pages: Vec::new(),
            open: Vec::new(),
            start: None,
            starts: HashMap::new(),
            complete: false,
            touched: Instant::now(),
            skips: Vec::new(),
        }
    }

    /// The game's bytes the server has.
    fn len(&self) -> usize {
        self.pages.len() * PAGE + self.open.len()
    }

    fn append(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            let (now, rest) = data.split_at((PAGE - self.open.len()).min(data.len()));
            self.open.extend_from_slice(now);
            data = rest;
            if self.open.len() == PAGE {
                self.pages.push(frame(FRAME_DATA, &self.open));
                self.open.clear();
            }
        }
    }

    /// The frame of the bytes from `sent` on, and how many it sends: the rest
    /// of the page `sent` is in (a whole page as it is); none when none came.
    fn read(&self, sent: usize) -> Option<(Bytes, usize)> {
        let (page, offset) = (sent / PAGE, sent % PAGE);
        if let Some(whole) = self.pages.get(page) {
            if offset == 0 {
                return Some((whole.clone(), PAGE));
            }
            return Some((frame(FRAME_DATA, &whole[5 + offset..]), PAGE - offset));
        }
        if page > self.pages.len() {
            return None;
        }
        let rest = self.open.get(offset..).filter(|rest| !rest.is_empty())?;
        Some((frame(FRAME_DATA, rest), rest.len()))
    }

    #[cfg(test)]
    fn bytes(&self) -> Vec<u8> {
        let mut bytes: Vec<u8> = self
            .pages
            .iter()
            .flat_map(|page| page[5..].iter().copied())
            .collect();
        bytes.extend_from_slice(&self.open);
        bytes
    }
}

/// One side sending a game's stream, in one request.
pub(crate) struct Sender {
    profile_id: i32,
    /// Where the next bytes to take are in the side's own stream.
    at: usize,
    /// The side's start so far, while it is not whole.
    coming: Option<Vec<u8>>,
}

impl Sender {
    /// `profile_id`, sending its stream from `offset` on.
    pub fn new(profile_id: i32, offset: usize) -> Self {
        Self {
            profile_id,
            at: offset,
            coming: (offset == 0).then(Vec::new),
        }
    }

    /// How far it is in its own stream.
    pub fn at(&self) -> usize {
        self.at
    }
}

/// What a stream's first bytes say of its start.
#[derive(Debug, PartialEq, Eq)]
enum Start {
    /// It did not come whole yet.
    Coming,
    /// Its size.
    Whole(usize),
    /// The bytes do not begin as a stream does.
    Unknown,
}

impl Start {
    fn of(bytes: &[u8]) -> Self {
        let Some(setup) = bytes.get(4..8) else {
            return Self::Coming;
        };
        let setup = u32::from_le_bytes(setup.try_into().unwrap()) as usize;
        if !(1..=MAX_SETUP).contains(&setup) {
            Self::Unknown
        } else if bytes.len() < 8 + setup {
            Self::Coming
        } else {
            Self::Whole(8 + setup)
        }
    }
}

/// Why bytes a game sent were not taken.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// They start past what the server has: it has this many (as the side
    /// that sent them counts).
    Gap(usize),
    /// The game's stream, or all of them together, would be too big.
    TooBig,
}

impl Default for Streams {
    fn default() -> Self {
        Self {
            key: rand::random(),
            games: Mutex::default(),
            total: AtomicUsize::new(0),
            started: watch::Sender::new(0),
            seats: Arc::default(),
            meter: Meter::default(),
            pacer: Pacer::default(),
            match_states: Shared::new(SHARED_FOR),
            set_looks: Shared::new(SHARED_FOR),
            infos: Shared::new(INFO_FOR),
            coming: Coming::default(),
        }
    }
}

impl Streams {
    /// With the key of the server's watch tickets ([`crate::runs::key`]): a
    /// ticket handed out before a restart lets its holder come back.
    pub fn with_key(key: [u8; 32]) -> Self {
        Self {
            key,
            ..Self::default()
        }
    }

    /// Takes `data`, the next bytes of game `game` of `match_id` from the side
    /// `sender`: what the server has already stays, the rest is added. A
    /// side's start counts once it is whole, so the game's is one side's; a
    /// side whose start has another size has its steps moved by that much.
    pub fn send(
        &self,
        match_id: i64,
        game: i32,
        sender: &mut Sender,
        data: &[u8],
    ) -> Result<(), Refused> {
        let Some(mut coming) = sender.coming.take() else {
            return self.take(match_id, game, sender, None, data);
        };
        coming.extend_from_slice(data);
        match Start::of(&coming) {
            Start::Coming => {
                sender.coming = Some(coming);
                Ok(())
            }
            Start::Whole(size) => self.take(match_id, game, sender, Some(size), &coming),
            Start::Unknown => self.take(match_id, game, sender, None, &coming),
        }
    }

    /// [`Self::send`] of `data`, which begins with the side's whole start of
    /// `whole` bytes if that is told.
    fn take(
        &self,
        match_id: i64,
        game: i32,
        sender: &mut Sender,
        whole: Option<usize>,
        data: &[u8],
    ) -> Result<(), Refused> {
        let live = self.game_or_start(match_id, game);
        let mut state = live.state.lock().unwrap();
        if let Some(own) = whole {
            state.starts.insert(sender.profile_id, own);
            if state.len() == 0 {
                state.start = Some(own);
            }
        }
        let offset = sender.at;
        sender.at += data.len();
        let Some(start) = state.start else {
            return self.add(&live, state, offset, data);
        };
        // A side the server has no start of sends its stream again.
        let Some(&own) = state.starts.get(&sender.profile_id) else {
            return Err(Refused::Gap(0));
        };
        if own == start {
            return self.add(&live, state, offset, data);
        }
        let setup = own.saturating_sub(offset).min(data.len());
        let steps = &data[setup..];
        if steps.is_empty() {
            return Ok(());
        }
        self.add(&live, state, offset + setup - own + start, steps)
            .map_err(|refused| match refused {
                Refused::Gap(have) => Refused::Gap(have - start + own),
                Refused::TooBig => Refused::TooBig,
            })
    }

    /// The bytes of game `game` of `match_id` from `offset` on, whoever sent
    /// them.
    #[cfg(test)]
    pub fn feed(
        &self,
        match_id: i64,
        game: i32,
        offset: usize,
        data: &[u8],
    ) -> Result<(), Refused> {
        let live = self.game_or_start(match_id, game);
        let state = live.state.lock().unwrap();
        self.add(&live, state, offset, data)
    }

    /// Adds to `live` what it has not of `data`, its bytes from `offset` on.
    fn add(
        &self,
        live: &LiveGame,
        mut state: MutexGuard<'_, GameState>,
        offset: usize,
        data: &[u8],
    ) -> Result<(), Refused> {
        let have = state.len();
        if offset > have {
            return Err(Refused::Gap(have));
        }
        let end = offset + data.len();
        state.touched = Instant::now();
        if end <= have {
            return Ok(());
        }
        let new = end - have;
        if end > MAX_GAME_BYTES || self.total.load(Ordering::Relaxed) + new > MAX_TOTAL_BYTES {
            return Err(Refused::TooBig);
        }
        state.append(&data[have - offset..]);
        self.total.fetch_add(new, Ordering::Relaxed);
        drop(state);
        live.changed.send_modify(|count| *count += 1);
        Ok(())
    }

    /// A side's stream of the game ended whole: the game's stream is complete.
    pub fn end(&self, match_id: i64, game: i32) {
        let Some(live) = self.game(match_id, game) else {
            return;
        };
        let mut state = live.state.lock().unwrap();
        state.complete = true;
        state.touched = Instant::now();
        drop(state);
        live.changed.send_modify(|count| *count += 1);
    }

    /// A side skipped part `section` of a cutscene of game `game`, `after`
    /// hundredths of a second into it: whether the server did not know it
    /// yet. Only for a game that streams; the first word on a part stays.
    pub fn skip(&self, match_id: i64, game: i32, section: u16, after: u16) -> bool {
        let Some(live) = self.game(match_id, game) else {
            return false;
        };
        let mut state = live.state.lock().unwrap();
        if state.skips.len() >= MAX_SKIPS || state.skips.iter().any(|&(known, _)| known == section)
        {
            return false;
        }
        state.skips.push((section, after));
        state.touched = Instant::now();
        drop(state);
        live.changed.send_modify(|count| *count += 1);
        true
    }

    /// Whether a game of `match_id` streams now or did lately.
    pub fn live(&self, match_id: i64) -> bool {
        self.games
            .lock()
            .unwrap()
            .keys()
            .any(|&(id, _)| id == match_id)
    }

    fn game(&self, match_id: i64, game: i32) -> Option<Arc<LiveGame>> {
        self.games.lock().unwrap().get(&(match_id, game)).cloned()
    }

    /// The game of `match_id` streaming now: the latest it holds, unless
    /// that one is over.
    pub fn streaming(&self, match_id: i64) -> Option<i32> {
        let game = self.latest(match_id)?;
        let live = self.game(match_id, game)?;
        let complete = live.state.lock().unwrap().complete;
        (!complete).then_some(game)
    }

    /// The games the server holds the streams of (the last [`KEPT_FOR`]),
    /// those of them not over yet, and the bytes of all.
    pub fn held(&self) -> (u32, u32, usize) {
        let games = self.games.lock().unwrap();
        let streaming = games
            .values()
            .filter(|live| !live.state.lock().unwrap().complete)
            .count();
        (
            games.len() as u32,
            streaming as u32,
            self.total.load(Ordering::Relaxed),
        )
    }

    /// The latest game of `match_id` the server holds.
    fn latest(&self, match_id: i64) -> Option<i32> {
        self.games
            .lock()
            .unwrap()
            .keys()
            .filter(|&&(id, _)| id == match_id)
            .map(|&(_, game)| game)
            .max()
    }

    /// The games of `match_id` the server holds, the first first.
    fn games_of(&self, match_id: i64) -> Vec<i32> {
        let mut games: Vec<i32> = self
            .games
            .lock()
            .unwrap()
            .keys()
            .filter(|&&(id, _)| id == match_id)
            .map(|&(_, game)| game)
            .collect();
        games.sort_unstable();
        games
    }

    /// Whether game `game` of `match_id` streams whole: its end came.
    fn complete(&self, match_id: i64, game: i32) -> bool {
        self.game(match_id, game)
            .is_some_and(|live| live.state.lock().unwrap().complete)
    }

    fn game_or_start(&self, match_id: i64, game: i32) -> Arc<LiveGame> {
        let mut games = self.games.lock().unwrap();
        if let Some(live) = games.get(&(match_id, game)) {
            return live.clone();
        }
        // Only as a game starts: the games' bytes come many times a second.
        self.forget_stale(&mut games);
        let live = Arc::new(LiveGame {
            state: Mutex::new(GameState::new()),
            changed: watch::Sender::new(0),
        });
        games.insert((match_id, game), live.clone());
        drop(games);
        self.started.send_modify(|count| *count += 1);
        live
    }

    /// Games whose last bytes are older than [`KEPT_FOR`] go.
    fn forget_stale(&self, games: &mut HashMap<(i64, i32), Arc<LiveGame>>) {
        games.retain(|_, live| {
            let state = live.state.lock().unwrap();
            let keep = state.touched.elapsed() < KEPT_FOR;
            if !keep {
                self.total.fetch_sub(state.len(), Ordering::Relaxed);
            }
            keep
        });
    }

    /// Forgets the database's answers the spectators share: a test that
    /// changed the database sees it at once.
    #[cfg(test)]
    pub fn forget_shared(&self) {
        self.match_states.forget();
        self.set_looks.forget();
        self.infos.forget();
    }

    /// From now on: the seats' limits and the catch-up speed.
    pub fn apply_limits(&self, limits: SeatLimits) {
        self.seats.set_limits(limits);
        self.pacer.set_rate(limits.catch_up_kib);
    }

    /// The meter's point of now; the minute it ends, once the next began
    /// (to be kept).
    fn tick(&self) -> Option<meter::Minute> {
        let (_, streaming, bytes) = self.held();
        self.meter.tick(self.seats.tally(), streaming, bytes)
    }

    /// Meters the streams every [`meter::EVERY`] and keeps a sample of
    /// this server's every minute, for as long as the server runs; a sample
    /// that fails is skipped.
    pub async fn run_meter(
        self: Arc<Self>,
        pool: PgPool,
        server: &'static str,
    ) -> std::io::Result<()> {
        let mut every = tokio::time::interval(meter::EVERY);
        every.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            if let Some(minute) = self.tick()
                && let Err(error) = meter::store(&pool, server, &minute).await
            {
                warn!(target: "streams", %error, "streams not sampled");
            }
        }
    }

    /// A kept replay sent whole, chunk by chunk: for anyone at the catch-up
    /// speed. `seat` is held until it went.
    pub fn send_replay(
        self: Arc<Self>,
        bytes: Bytes,
        seat: Seat,
        holder: Holder,
    ) -> impl Stream<Item = Result<Bytes, std::convert::Infallible>> + Send + 'static {
        self.meter.replay_sent();
        stream::unfold((bytes, Some(seat)), move |(mut rest, seat)| {
            let streams = self.clone();
            async move {
                if rest.is_empty() {
                    drop(seat);
                    return None;
                }
                let chunk = rest.split_to(rest.len().min(PAGE));
                if holder == Holder::Public {
                    streams.pacer.take(chunk.len()).await;
                }
                streams.meter.sent(Sent::Replay, chunk.len());
                Some((Ok(chunk), (rest, seat)))
            }
        })
    }

    /// A ticket to watch `match_id` for [`TICKET_TTL`] from `now` (Unix
    /// seconds): the match, the end of its validity and a tag of both, in hex.
    pub fn ticket(&self, match_id: i64, now: i64) -> String {
        self.ticket_of(b"", match_id, now)
    }

    /// Whether `ticket` lets its holder watch `match_id` at `now`.
    pub fn ticket_valid(&self, ticket: &str, match_id: i64, now: i64) -> bool {
        self.valid(b"", ticket, match_id, now)
    }

    /// A ticket to watch the tournament set `set_id`, as [`Self::ticket`].
    pub fn set_ticket(&self, set_id: i64, now: i64) -> String {
        self.ticket_of(SET_TICKET, set_id, now)
    }

    /// Whether `ticket` lets its holder watch the tournament set `set_id`.
    pub fn set_ticket_valid(&self, ticket: &str, set_id: i64, now: i64) -> bool {
        self.valid(SET_TICKET, ticket, set_id, now)
    }

    /// A ticket of the Live page to watch `match_id`: as [`Self::ticket`],
    /// but its holder takes a seat.
    pub fn public_ticket(&self, match_id: i64, now: i64) -> String {
        self.ticket_of(PUBLIC_TICKET, match_id, now)
    }

    pub fn public_ticket_valid(&self, ticket: &str, match_id: i64, now: i64) -> bool {
        self.valid(PUBLIC_TICKET, ticket, match_id, now)
    }

    /// The same for the tournament set `set_id`.
    pub fn public_set_ticket(&self, set_id: i64, now: i64) -> String {
        self.ticket_of(PUBLIC_SET_TICKET, set_id, now)
    }

    pub fn public_set_ticket_valid(&self, ticket: &str, set_id: i64, now: i64) -> bool {
        self.valid(PUBLIC_SET_TICKET, ticket, set_id, now)
    }

    fn ticket_of(&self, kind: &[u8], id: i64, now: i64) -> String {
        let expires = now + TICKET_TTL.as_secs() as i64;
        let mut bytes = Vec::with_capacity(16 + TAG_LEN);
        bytes.extend_from_slice(&id.to_le_bytes());
        bytes.extend_from_slice(&expires.to_le_bytes());
        let tag = self.mac(kind, &bytes).finalize().into_bytes();
        bytes.extend_from_slice(&tag[..TAG_LEN]);
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn valid(&self, kind: &[u8], ticket: &str, wanted: i64, now: i64) -> bool {
        let Some(bytes) = unhex(ticket).filter(|bytes| bytes.len() == 16 + TAG_LEN) else {
            return false;
        };
        let id = i64::from_le_bytes(bytes[..8].try_into().unwrap());
        let expires = i64::from_le_bytes(bytes[8..16].try_into().unwrap());
        id == wanted
            && now <= expires
            && self
                .mac(kind, &bytes[..16])
                .verify_truncated_left(&bytes[16..])
                .is_ok()
    }

    fn mac(&self, kind: &[u8], payload: &[u8]) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("any key length");
        mac.update(kind);
        mac.update(payload);
        mac
    }

    /// What a spectator of `match_id` gets: its latest game from the first
    /// byte (game `from` instead, a spectator's who lost the connection in it,
    /// while the server holds it), then each byte as it comes, then the next
    /// games, until the match is over ([`FRAME_GAME`] and the others).
    pub fn watch(
        self: Arc<Self>,
        match_id: i64,
        pool: PgPool,
        from: Option<i32>,
        holder: Holder,
    ) -> impl Stream<Item = Result<Bytes, std::convert::Infallible>> + Send + 'static {
        let watching = Watching {
            streams: self,
            pool,
            holder,
            match_id,
            from,
            game: None,
            place: Place::default(),
            ended: false,
            last_check: Instant::now(),
        };
        stream::unfold(watching, |mut watching| async move {
            let (frame, sent) = watching.next().await?;
            watching.streams.meter.sent(sent, frame.len());
            Some((Ok(frame), watching))
        })
    }
}

/// Where a spectator is in a game.
#[derive(Default)]
struct Place {
    /// Its bytes sent so far, and its skips.
    sent: usize,
    skips: usize,
    /// When the last of its bytes at the live edge went.
    flushed: Option<Instant>,
}

/// One spectator's place in the match.
struct Watching {
    streams: Arc<Streams>,
    pool: PgPool,
    holder: Holder,
    match_id: i64,
    /// The game to begin with, if the server holds it.
    from: Option<i32>,
    /// The game followed; none before the first.
    game: Option<i32>,
    place: Place,
    /// Its end sent: the next game is awaited.
    ended: bool,
    last_check: Instant,
}

/// A frame of a live stream's own, not of its game's bytes.
fn live(kind: u8, payload: &[u8]) -> (Bytes, Sent) {
    (frame(kind, payload), Sent::Live)
}

impl Watching {
    /// The next frame and what it is for; none once the match is over.
    async fn next(&mut self) -> Option<(Bytes, Sent)> {
        loop {
            // A game to follow: the latest at first (or `from`), then the
            // one after.
            let wanted = match self.game {
                None => self
                    .from
                    .take()
                    .filter(|&game| self.streams.game(self.match_id, game).is_some())
                    .or_else(|| self.streams.latest(self.match_id)),
                Some(game) if self.ended => {
                    self.streams.game(self.match_id, game + 1).map(|_| game + 1)
                }
                Some(game) => Some(game),
            };
            let Some(game) = wanted else {
                let mut started = self.streams.started.subscribe();
                // Checked again after subscribing: a game that started in
                // between is not missed.
                let next = match self.game {
                    None => self.streams.latest(self.match_id),
                    Some(game) => self.streams.game(self.match_id, game + 1).map(|_| game + 1),
                };
                if next.is_some() {
                    continue;
                }
                if self.match_over().await {
                    return None;
                }
                if tokio::time::timeout(KEEPALIVE, started.changed())
                    .await
                    .is_err()
                {
                    return Some(live(FRAME_KEEPALIVE, &[]));
                }
                continue;
            };
            if self.game != Some(game) {
                self.game = Some(game);
                self.place = Place::default();
                self.ended = false;
                return Some(live(FRAME_GAME, &(game as u32).to_le_bytes()));
            }
            match self
                .streams
                .step(self.match_id, game, &mut self.place, self.holder)
                .await
            {
                GameStep::Frame(next, sent) => return Some((next, sent)),
                GameStep::Quiet => return Some(live(FRAME_KEEPALIVE, &[])),
                GameStep::Again => {}
                GameStep::End => {
                    self.ended = true;
                    return Some(live(FRAME_END, &[]));
                }
                GameStep::Gone => return None,
            }
        }
    }

    /// Whether the match is no longer in progress, asked at most every
    /// [`KEEPALIVE`] (the database at most that often for all the match's
    /// spectators). One about to be played is not over. A database that fails
    /// ends the stream.
    async fn match_over(&mut self) -> bool {
        if self.last_check.elapsed() < KEEPALIVE {
            return false;
        }
        self.last_check = Instant::now();
        let (pool, match_id) = (&self.pool, self.match_id);
        if self.streams.coming.get(match_id).is_some() {
            return false;
        }
        let state = self
            .streams
            .match_states
            .get(match_id, || async move {
                sqlx::query_scalar!(
                    "SELECT state FROM online_matches WHERE match_id = $1",
                    match_id
                )
                .fetch_optional(pool)
                .await
            })
            .await;
        !matches!(state, Ok(Some(state)) if state == "in_progress")
    }
}

/// What a game a spectator follows gives next.
enum GameStep {
    /// A frame of it, to send, and what it is for.
    Frame(Bytes, Sent),
    /// Nothing new for [`KEEPALIVE`]: a keepalive goes.
    Quiet,
    /// Something changed: look again.
    Again,
    /// Its end: it is complete, or a later game of its match began (no side
    /// sends more of this one; one that gave up its stream leaves it
    /// unfinished).
    End,
    /// The server no longer holds it.
    Gone,
}

/// What a game has for a spectator, as it was looked at.
enum Next {
    Skip(u16, u16),
    Data(Bytes, usize),
    Nothing { complete: bool },
}

impl Streams {
    /// The next of game `game` of `match_id` for a spectator at `place`.
    async fn step(&self, match_id: i64, game: i32, place: &mut Place, holder: Holder) -> GameStep {
        let Some(live) = self.game(match_id, game) else {
            return GameStep::Gone;
        };
        // Subscribed before looking, so that nothing that comes in between
        // is missed: the game's bytes, or a later game.
        let mut changed = live.changed.subscribe();
        let mut started = self.started.subscribe();
        let next = {
            let state = live.state.lock().unwrap();
            // A skip first: the spectator may be in that cutscene now.
            if let Some(&(section, after)) = state.skips.get(place.skips) {
                Next::Skip(section, after)
            } else if let Some((frame, size)) = state.read(place.sent) {
                Next::Data(frame, size)
            } else {
                Next::Nothing {
                    complete: state.complete,
                }
            }
        };
        match next {
            Next::Skip(section, after) => {
                place.skips += 1;
                let mut payload = [0; 4];
                payload[..2].copy_from_slice(&section.to_le_bytes());
                payload[2..].copy_from_slice(&after.to_le_bytes());
                GameStep::Frame(frame(FRAME_SKIP, &payload), Sent::Live)
            }
            Next::Data(data, size) if size > CATCH_UP_FROM => {
                // Catching up: at the speed the owner lets all of them have.
                if holder == Holder::Public {
                    self.pacer.take(data.len()).await;
                }
                place.sent += size;
                GameStep::Frame(data, Sent::CatchUp)
            }
            Next::Data(data, size) => {
                // At the live edge: what comes within [`FLUSH`] of the last
                // bytes waits for it, and goes with it.
                if let Some(wait) = place
                    .flushed
                    .and_then(|flushed| FLUSH.checked_sub(flushed.elapsed()))
                    .filter(|wait| !wait.is_zero())
                {
                    tokio::time::sleep(wait).await;
                    return GameStep::Again;
                }
                place.sent += size;
                place.flushed = Some(Instant::now());
                GameStep::Frame(data, Sent::Live)
            }
            Next::Nothing { complete } => {
                if complete || self.game(match_id, game + 1).is_some() {
                    return GameStep::End;
                }
                tokio::select! {
                    _ = changed.changed() => GameStep::Again,
                    _ = started.changed() => GameStep::Again,
                    () = tokio::time::sleep(KEEPALIVE) => GameStep::Quiet,
                }
            }
        }
    }

    /// What a spectator of the tournament set `set_id` gets (docs/tournaments.md,
    /// "Watching a set"): the games of its players' matches one after the
    /// other, as [`Self::watch`] gives a match's, until the set is over. It
    /// begins with the game being played, or waits for the next; with `from`
    /// (a spectator's who lost the connection in that match's game), with
    /// that game and those after it. A set that is over plays its recording
    /// instead: its games' kept replays (`replays`), from the first (or
    /// `from`).
    pub fn watch_set(
        self: Arc<Self>,
        set_id: i64,
        pool: PgPool,
        replays: Option<Arc<Replays>>,
        from: Option<(i64, i32)>,
        holder: Holder,
    ) -> impl Stream<Item = Result<Bytes, std::convert::Infallible>> + Send + 'static {
        let watching = WatchingSet {
            streams: self,
            pool,
            replays,
            holder,
            from,
            recording: None,
            pending: VecDeque::new(),
            set_id,
            game: None,
            place: Place::default(),
            followed: 0,
            seen: HashSet::new(),
            looked: None,
            set: None,
            gone: false,
            matches: Vec::new(),
            passing_over: true,
        };
        stream::unfold(watching, |mut watching| async move {
            let (frame, sent) = watching.next().await?;
            watching.streams.meter.sent(sent, frame.len());
            Some((Ok(frame), watching))
        })
    }
}

/// One spectator's place in a tournament set.
struct WatchingSet {
    streams: Arc<Streams>,
    pool: PgPool,
    replays: Option<Arc<Replays>>,
    holder: Holder,
    /// The game a spectator who comes back had last.
    from: Option<(i64, i32)>,
    /// The recorded games still to send, once the set is recorded.
    recording: Option<VecDeque<RecordedGame>>,
    /// Frames to send before anything else.
    pending: VecDeque<(Bytes, Sent)>,
    set_id: i64,
    /// The game followed (match, game) until its end was sent.
    game: Option<(i64, i32)>,
    place: Place,
    /// The games followed so far: the stream's number for the next.
    followed: u32,
    /// The games followed, or passed over.
    seen: HashSet<(i64, i32)>,
    /// The set and its players' matches as last looked up, and when.
    looked: Option<Instant>,
    set: Option<WatchedSet>,
    /// The server has no such set (any more).
    gone: bool,
    matches: Vec<SetMatch>,
    /// Until the first look: the games already over when the spectator came
    /// are passed over (the set's standing tells of them).
    passing_over: bool,
}

impl WatchingSet {
    /// The next frame and what it is for; none once the set is over.
    async fn next(&mut self) -> Option<(Bytes, Sent)> {
        loop {
            if let Some(next) = self.pending.pop_front() {
                return Some(next);
            }
            if self.recording.is_some() {
                return self.next_recorded().await;
            }
            if let Some((match_id, game)) = self.game {
                match self
                    .streams
                    .step(match_id, game, &mut self.place, self.holder)
                    .await
                {
                    GameStep::Frame(next, sent) => return Some((next, sent)),
                    GameStep::Quiet => return Some(live(FRAME_KEEPALIVE, &[])),
                    GameStep::Again => continue,
                    GameStep::End | GameStep::Gone => {
                        self.game = None;
                        return Some(live(FRAME_END, &[]));
                    }
                }
            }
            // Between games. Subscribed before looking: a game that starts
            // in between is not missed.
            let mut started = self.streams.started.subscribe();
            if self
                .looked
                .is_none_or(|looked| looked.elapsed() >= KEEPALIVE)
            {
                self.look().await;
                if self.recording.is_some() {
                    continue;
                }
            }
            if let Some((match_id, game, flipped)) = self.unseen() {
                self.seen.insert((match_id, game));
                self.game = Some((match_id, game));
                self.place = Place::default();
                let number = watched::number_of(&self.matches, match_id, game);
                let flags = if flipped { GAME_FLIPPED } else { 0 };
                return Some((self.game_frame(number, flags, match_id, game), Sent::Live));
            }
            if self.over() {
                return None;
            }
            match tokio::time::timeout(KEEPALIVE, started.changed()).await {
                // A game started somewhere: the set's, maybe.
                Ok(_) => self.looked = None,
                Err(_) => return Some(live(FRAME_KEEPALIVE, &[])),
            }
        }
    }

    /// A game's [`FRAME_GAME`]: the next number in the stream, then the set's.
    fn game_frame(&mut self, number: i32, flags: u8, match_id: i64, game: i32) -> Bytes {
        self.followed += 1;
        let mut payload = Vec::with_capacity(21);
        payload.extend_from_slice(&self.followed.to_le_bytes());
        payload.extend_from_slice(&(number as u32).to_le_bytes());
        payload.push(flags);
        payload.extend_from_slice(&match_id.to_le_bytes());
        payload.extend_from_slice(&(game as u32).to_le_bytes());
        frame(FRAME_GAME, &payload)
    }

    /// The next of the set's recording: each game whose replay the server
    /// keeps, whole; none after the last. A game given up has nothing to play,
    /// one without its replay is passed over (the set's standing tells of it).
    /// For anyone, a replay waits for the catch-up speed.
    async fn next_recorded(&mut self) -> Option<(Bytes, Sent)> {
        loop {
            let game = self.recording.as_mut()?.pop_front()?;
            let (Some(match_id), Some(number)) = (game.match_id, game.game) else {
                continue;
            };
            let Some(replays) = &self.replays else {
                continue;
            };
            let kept = match replays.kept(&self.pool, match_id, number).await {
                Ok(Some(kept)) => kept,
                Ok(None) => continue,
                Err(error) => {
                    warn!(target: "streams", ?error, set_id = self.set_id, match_id, game = number, "recorded game not read");
                    continue;
                }
            };
            let replay = frame(FRAME_REPLAY, &kept.bytes);
            if self.holder == Holder::Public {
                self.streams.pacer.take(replay.len()).await;
            }
            self.streams.meter.replay_sent();
            let flags = GAME_RECORDED | if game.flipped { GAME_FLIPPED } else { 0 };
            let start = self.game_frame(game.number, flags, match_id, number);
            self.pending.push_back((replay, Sent::Replay));
            self.pending.push_back(live(FRAME_END, &[]));
            return Some((start, Sent::Live));
        }
    }

    /// The set and its players' matches, again: as all its spectators share
    /// them, but a set that is over is looked at anew on the first look (to
    /// play its recording). A database that fails keeps what was known.
    async fn look(&mut self) {
        let first = self.passing_over;
        let (streams, pool, set_id) = (self.streams.clone(), &self.pool, self.set_id);
        let looked = async {
            let (set, matches) = streams
                .set_looks
                .get(set_id, || async {
                    let Some(set) = watched::set(pool, set_id).await? else {
                        return Ok((None, Vec::new()));
                    };
                    let matches = watched::matches(pool, &set).await?;
                    Ok::<_, sqlx::Error>((Some(set), matches))
                })
                .await?;
            let Some(set) = set else {
                return Ok((None, Vec::new(), None));
            };
            if !first || (set.running && set.ended.is_none() && !set.recorded) {
                return Ok((Some(set), matches, None));
            }
            // Over: its recording plays. One not recorded yet (the server
            // records them every half minute) is recorded now.
            let Some(mut set) = watched::set(pool, set_id).await? else {
                return Ok((None, Vec::new(), None));
            };
            if !set.recorded && watched::record(pool, set_id).await? {
                set.recorded = true;
            }
            if set.recorded {
                let games = watched::recorded_games(pool, set_id).await?;
                return Ok((Some(set), Vec::new(), Some(games)));
            }
            let matches = watched::matches(pool, &set).await?;
            Ok::<_, sqlx::Error>((Some(set), matches, None))
        };
        // The match its players are about to play is one of its matches.
        let looked = async {
            let (set, mut matches, recorded) = looked.await?;
            if let Some(set) = set.as_ref().filter(|_| recorded.is_none()) {
                watched::add_coming(pool, set, &mut matches, &streams.coming.list()).await?;
            }
            Ok::<_, sqlx::Error>((set, matches, recorded))
        };
        match looked.await {
            Ok((set, matches, recorded)) => {
                self.gone = set.is_none();
                self.set = set;
                self.matches = matches;
                if let Some(games) = recorded {
                    self.passing_over = false;
                    let mut games: VecDeque<RecordedGame> = games.into();
                    // Back after a lost connection: from that game on.
                    if let Some(from) = self.from
                        && let Some(at) = games.iter().position(|game| {
                            (game.match_id, game.game) == (Some(from.0), Some(from.1))
                        })
                    {
                        games.drain(..at);
                    }
                    self.recording = Some(games);
                } else if self.passing_over {
                    self.passing_over = false;
                    // Back after a lost connection: the games before that one
                    // are passed over, it and those after it are not.
                    let resuming = self.from.is_some_and(|from| {
                        self.matches.iter().any(|set_match| {
                            set_match.match_id == from.0
                                && self.streams.games_of(from.0).contains(&from.1)
                        })
                    });
                    let mut before_from = resuming;
                    for set_match in &self.matches {
                        let games = self.streams.games_of(set_match.match_id);
                        for &game in &games {
                            if before_from {
                                if self.from == Some((set_match.match_id, game)) {
                                    before_from = false;
                                } else {
                                    self.seen.insert((set_match.match_id, game));
                                }
                                continue;
                            }
                            // Over already: its end came, or a later game began.
                            if !resuming
                                && (self.streams.complete(set_match.match_id, game)
                                    || games.last() != Some(&game))
                            {
                                self.seen.insert((set_match.match_id, game));
                            }
                        }
                    }
                }
            }
            Err(error) => warn!(target: "streams", %error, set_id = self.set_id, "database error"),
        }
        self.looked = Some(Instant::now());
    }

    /// The first game of the set's matches the server holds that was not
    /// followed yet: its match, its number there, and whether the set's
    /// away player has its home side.
    fn unseen(&self) -> Option<(i64, i32, bool)> {
        self.matches.iter().find_map(|set_match| {
            self.streams
                .games_of(set_match.match_id)
                .into_iter()
                .find(|&game| !self.seen.contains(&(set_match.match_id, game)))
                .map(|game| (set_match.match_id, game, set_match.flipped))
        })
    }

    /// Nothing more comes: the set is gone or over, and none of its
    /// players' matches is still played.
    fn over(&self) -> bool {
        if self.gone {
            return true;
        }
        // Not known yet (the database failed): waits.
        let Some(set) = &self.set else {
            return false;
        };
        watched::over(set, &self.matches)
            && !self
                .matches
                .iter()
                .any(|set_match| set_match.in_progress && self.streams.live(set_match.match_id))
    }
}

fn frame(kind: u8, payload: &[u8]) -> Bytes {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(kind);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    Bytes::from(out)
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

/// The ticket file the Watch button hands out (Recharged's
/// `src/platform/match_replay_file.h`): a replay file of version 2, whose
/// header says what to watch instead of holding a match.
pub fn ticket_file(match_id: i64, ticket: &str, release: &str) -> Vec<u8> {
    ticket_with(serde_json::json!({ "match": match_id, "ticket": ticket, "release": release }))
}

/// A ticket to watch the kept replay of game `game` of a match, then the
/// match's later kept games: the same file, its header naming the game.
pub fn replay_ticket_file(match_id: i64, game: i32, ticket: &str, release: &str) -> Vec<u8> {
    ticket_with(serde_json::json!({
        "match": match_id, "game": game, "ticket": ticket, "release": release,
    }))
}

fn ticket_with(header: serde_json::Value) -> Vec<u8> {
    let header = header.to_string();
    let mut file = b"MSCRPLY\x1a".to_vec();
    file.extend_from_slice(&2u16.to_le_bytes());
    file.extend_from_slice(&(header.len() as u16).to_le_bytes());
    file.extend_from_slice(header.as_bytes());
    file
}

/// The same ticket as a link: `recharged://watch/<match>?ticket=...&release=R4QE`,
/// which Recharged registers itself for (opening it starts the watching).
pub fn watch_link(match_id: i64, ticket: &str, release: &str) -> String {
    format!("recharged://watch/{match_id}?ticket={ticket}&release={release}")
}

/// A ticket to watch a tournament set: the same file, its header naming the
/// set.
pub fn set_ticket_file(set_id: i64, ticket: &str, release: &str) -> Vec<u8> {
    ticket_with(serde_json::json!({ "set": set_id, "ticket": ticket, "release": release }))
}

/// The set's ticket as a link: `recharged://watch-set/<set>?ticket=...&release=R4QE`.
pub fn watch_set_link(set_id: i64, ticket: &str, release: &str) -> String {
    format!("recharged://watch-set/{set_id}?ticket={ticket}&release={release}")
}

/// The replay ticket as a link: `recharged://replay/<match>?game=2&ticket=...&release=R4QE`.
pub fn replay_link(match_id: i64, game: i32, ticket: &str, release: &str) -> String {
    format!("recharged://replay/{match_id}?game={game}&ticket={ticket}&release={release}")
}

/// The Unix time now, for tickets.
pub fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

#[cfg(test)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_holds_for_its_match_until_it_expires() {
        let streams = Streams::default();
        let ticket = streams.ticket(12, 1_800_000_000);
        assert!(streams.ticket_valid(&ticket, 12, 1_800_000_000));
        assert!(streams.ticket_valid(&ticket, 12, 1_800_000_000 + 4 * 3600));
        assert!(!streams.ticket_valid(&ticket, 12, 1_800_000_000 + 4 * 3600 + 1));
        assert!(!streams.ticket_valid(&ticket, 13, 1_800_000_000));
        let mut forged = ticket.clone().into_bytes();
        forged[40] = if forged[40] == b'0' { b'1' } else { b'0' };
        assert!(!streams.ticket_valid(&String::from_utf8(forged).unwrap(), 12, 1_800_000_000));
        assert!(!streams.ticket_valid("zz", 12, 1_800_000_000));
        // Another server's key.
        assert!(!Streams::default().ticket_valid(&ticket, 12, 1_800_000_000));
    }

    #[test]
    fn a_live_page_ticket_is_no_admins_nor_a_sets() {
        let streams = Streams::default();
        let public = streams.public_ticket(12, 1_800_000_000);
        assert!(streams.public_ticket_valid(&public, 12, 1_800_000_000));
        assert!(!streams.ticket_valid(&public, 12, 1_800_000_000));
        assert!(!streams.public_set_ticket_valid(&public, 12, 1_800_000_000));
        let admin = streams.ticket(12, 1_800_000_000);
        assert!(!streams.public_ticket_valid(&admin, 12, 1_800_000_000));
        let set = streams.public_set_ticket(12, 1_800_000_000);
        assert!(streams.public_set_ticket_valid(&set, 12, 1_800_000_000));
        assert!(!streams.set_ticket_valid(&set, 12, 1_800_000_000));
    }

    #[test]
    fn both_sides_feed_one_stream_by_offset() {
        let streams = Streams::default();
        streams.feed(1, 1, 0, b"abcdef").unwrap();
        // The other side, behind, then ahead.
        streams.feed(1, 1, 0, b"abc").unwrap();
        streams.feed(1, 1, 4, b"efgh").unwrap();
        assert_eq!(streams.feed(1, 1, 12, b"x"), Err(Refused::Gap(8)));
        let live = streams.game(1, 1).unwrap();
        assert_eq!(live.state.lock().unwrap().bytes(), b"abcdefgh");
        assert_eq!(streams.total.load(Ordering::Relaxed), 8);
        assert_eq!(
            streams.feed(1, 1, 8, &vec![0; MAX_GAME_BYTES]),
            Err(Refused::TooBig)
        );
        assert!(streams.live(1) && !streams.live(2));
    }

    /// A side's stream as its game writes it: a start whose setup has `size`
    /// bytes of `mark`, then the steps.
    fn stream(mark: u8, size: usize, steps: &[u8]) -> Vec<u8> {
        let mut bytes = 1u32.to_le_bytes().to_vec();
        bytes.extend_from_slice(&(size as u32).to_le_bytes());
        bytes.resize(8 + size, mark);
        bytes.extend_from_slice(steps);
        bytes
    }

    /// What the server has of game 1 of match 1.
    fn held(streams: &Streams) -> Vec<u8> {
        let live = streams.game(1, 1).unwrap();
        let state = live.state.lock().unwrap();
        state.bytes()
    }

    #[test]
    fn sides_whose_starts_have_other_sizes_feed_one_stream() {
        let steps: Vec<u8> = (0..=255u8).cycle().take(3000).collect();
        // Two versions of Recharged: one writes a byte more than the other.
        for (first, second) in [(246, 247), (247, 246), (246, 246)] {
            let streams = Streams::default();
            let home = stream(b'h', first, &steps);
            let away = stream(b'a', second, &steps);
            let (mut a, mut b) = (Sender::new(1, 0), Sender::new(2, 0));
            // Turn by turn, each some bytes further than the other.
            for from in (0..home.len().max(away.len())).step_by(200) {
                for (sender, bytes) in [(&mut a, &home), (&mut b, &away)] {
                    for at in [from, from + 100] {
                        let part = at.min(bytes.len())..(at + 100).min(bytes.len());
                        streams.send(1, 1, sender, &bytes[part]).unwrap();
                    }
                }
            }
            assert_eq!((a.at(), b.at()), (home.len(), away.len()));
            assert_eq!(held(&streams), home, "{first} and {second}");
        }
    }

    #[test]
    fn a_side_goes_on_where_the_server_is_in_its_own_stream() {
        let steps = [5u8; 600];
        let home = stream(b'h', 246, &steps);
        let away = stream(b'a', 250, &steps);
        let streams = Streams::default();
        // The away side's start comes first, but not whole: the home side's is
        // the game's.
        let mut b = Sender::new(2, 0);
        streams.send(1, 1, &mut b, &away[..90]).unwrap();
        assert!(!streams.live(1));
        let mut a = Sender::new(1, 0);
        streams.send(1, 1, &mut a, &home[..300]).unwrap();
        streams.send(1, 1, &mut b, &away[90..280]).unwrap();
        assert_eq!(held(&streams), home[..300]);
        // Its connection broke and it goes on too far: it is told where, 4
        // bytes later than for the other.
        let mut b = Sender::new(2, 400);
        assert_eq!(
            streams.send(1, 1, &mut b, &away[400..500]),
            Err(Refused::Gap(304))
        );
        let mut b = Sender::new(2, 304);
        streams.send(1, 1, &mut b, &away[304..]).unwrap();
        assert_eq!(held(&streams), home);
        // One whose start never came is asked for all of its stream.
        let mut c = Sender::new(3, 280);
        assert_eq!(
            streams.send(1, 1, &mut c, &away[280..]),
            Err(Refused::Gap(0))
        );
    }

    #[test]
    fn a_game_keeps_each_skipped_part_once() {
        let streams = Streams::default();
        // Only a game that streams.
        assert!(!streams.skip(1, 1, 3, 150));
        streams.feed(1, 1, 0, b"abcd").unwrap();
        assert!(streams.skip(1, 1, 3, 150));
        assert!(!streams.skip(1, 1, 3, 90));
        assert!(streams.skip(1, 1, 4, 0));
        let skips = |streams: &Streams| {
            streams
                .game(1, 1)
                .unwrap()
                .state
                .lock()
                .unwrap()
                .skips
                .clone()
        };
        assert_eq!(skips(&streams), [(3, 150), (4, 0)]);
        for section in 5..MAX_SKIPS as u16 + 10 {
            streams.skip(1, 1, section, 0);
        }
        assert_eq!(skips(&streams).len(), MAX_SKIPS);
        // Its bytes are not touched.
        assert_eq!(
            streams.game(1, 1).unwrap().state.lock().unwrap().bytes(),
            b"abcd"
        );
    }

    #[test]
    fn a_set_ticket_holds_for_its_set_and_passes_for_no_match() {
        let streams = Streams::default();
        let ticket = streams.set_ticket(12, 1_800_000_000);
        assert!(streams.set_ticket_valid(&ticket, 12, 1_800_000_000));
        assert!(!streams.set_ticket_valid(&ticket, 13, 1_800_000_000));
        assert!(!streams.set_ticket_valid(&ticket, 12, 1_800_000_000 + 4 * 3600 + 1));
        assert!(!streams.ticket_valid(&ticket, 12, 1_800_000_000));
        let match_ticket = streams.ticket(12, 1_800_000_000);
        assert!(!streams.set_ticket_valid(&match_ticket, 12, 1_800_000_000));
    }

    #[test]
    fn a_set_is_watched_by_a_link_or_a_file_that_names_it() {
        assert_eq!(
            watch_set_link(7, "00ff", "R4QP"),
            "recharged://watch-set/7?ticket=00ff&release=R4QP"
        );
        let file = set_ticket_file(7, "00ff", "R4QP");
        let size = usize::from(u16::from_le_bytes([file[10], file[11]]));
        let header: serde_json::Value = serde_json::from_slice(&file[12..12 + size]).unwrap();
        assert_eq!(
            header,
            serde_json::json!({"set": 7, "ticket": "00ff", "release": "R4QP"})
        );
    }

    #[test]
    fn a_watch_link_names_the_match_its_ticket_and_release() {
        assert_eq!(
            watch_link(7, "00ff", "R4QE"),
            "recharged://watch/7?ticket=00ff&release=R4QE"
        );
    }

    #[test]
    fn a_ticket_file_is_a_replay_file_of_version_2() {
        let file = ticket_file(7, "00ff", "R4QE");
        assert_eq!(&file[..8], b"MSCRPLY\x1a");
        assert_eq!(u16::from_le_bytes([file[8], file[9]]), 2);
        let size = usize::from(u16::from_le_bytes([file[10], file[11]]));
        let header: serde_json::Value = serde_json::from_slice(&file[12..12 + size]).unwrap();
        assert_eq!(
            header,
            serde_json::json!({"match": 7, "ticket": "00ff", "release": "R4QE"})
        );
    }
}
