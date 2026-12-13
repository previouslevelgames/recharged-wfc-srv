//! GPCM (`gpcm.gs.nintendowifi.net`, TCP 29900): GameSpy's presence server.
//! A console logs in with its NAS token and gets the profile of its game
//! (docs/login.md). On a profile's first login DWC also stores its login id
//! in the profile's `lastname`, then logs in again.
//!
//! Friends (docs/login.md): a request (`addbuddy`) is kept for the login. Two
//! logins that asked for each other become mutual friends, get each other's
//! status, and the offline one when either leaves or deletes the other
//! (`delbuddy`); their matchmaking messages (`\bm\1\`) pass between them.
//! The CPU buddy accepts every request at once. The rest comes later: those
//! commands are accepted and ignored.
//!
//! A login outlives its connection (docs/login.md, "Coming back"): a game
//! whose connection broke off, as a server that restarts breaks all of them,
//! opens another and shows its login ticket (`resume`). The logins are in the
//! database for that ([`logins`]); a server that starts reads those of the run
//! before it back, and they count as logins for [`RESUME_FOR`], so that the
//! reports and replays of the matches that went on are taken.

mod logins;
mod message;

use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    fmt,
    net::{IpAddr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use md5::{Digest, Md5};
use rand::distr::{Alphanumeric, SampleString};
use socket2::{SockRef, TcpKeepalive};
use sqlx::PgPool;
use time::OffsetDateTime;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, tcp::OwnedWriteHalf},
    sync::{Notify, mpsc},
    time::MissedTickBehavior,
};
use tracing::{debug, info, trace, warn};

use crate::{
    accounts::{self, Profile},
    activity::{Activity, Via},
    bans,
    nas::{TicketError, Tickets},
    pairing::Pairings,
    reports,
    runs::Run,
};
use logins::{Record, Recorder, Stored, Ticket, ticket};
use message::{Message, split};

/// A client sends short messages: more than this unread means it is not one.
const MAX_BUFFER: usize = 0x4000;
/// The game sends nothing while it idles, and the server writes to a login
/// only to pass on a friend's message, so a console that went to sleep or lost
/// its network would stay logged in. After this long without traffic the
/// system probes it with TCP keepalives…
const KEEPALIVE_IDLE: Duration = Duration::from_secs(60);
/// …this often…
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
/// …and ends the login when this many go unanswered.
const KEEPALIVE_PROBES: u32 = 3;
/// How long a game may come back to a login whose connection ended, or that
/// the server before this one held, from the start on.
pub(crate) const RESUME_FOR: Duration = Duration::from_secs(3 * 60);
/// A server killed instead of stopped is taken for gone half a minute later
/// only: a start looks for its logins this often…
const TAKE_OVER_EVERY: Duration = Duration::from_secs(5);
/// …for this long.
const TAKE_OVER_FOR: Duration = Duration::from_secs(60);
/// DWC's partner id: Nintendo.
const PARTNER_ID: u32 = 11;
/// The game's friend roster holds 64 friend codes (`DWC_InitFriendsMatch` in
/// `NetworkSession.cpp`).
const MAX_FRIENDS: usize = 64;
/// `\bm\` kinds: a message between friends, a friend request accepted, a
/// friend's status.
const BM_MESSAGE: u32 = 1;
const BM_AUTH: u32 = 4;
const BM_STATUS: u32 = 100;
/// A match command between friends is `GPCM3vMAT`, the command byte, then its
/// values (`DWCi_SendGPBuddyMsgCommand`).
const MATCH_COMMAND_AT: usize = "GPCM3vMAT".len();
/// The CPU buddy's status: online (`|s|1`), with the status data the game
/// sends from its menus as `locstring` (`SC2` and 1).
const CPU_BUDDY_STATUS: &str = "|s|1|ss||ls|U0MyAQ**|ip|0|p|0|qm|0";
/// The status friends get when a login ends.
const OFFLINE_STATUS: &str = "|s|0|ss|Offline|ls||ip|0|p|0|qm|0";

/// GPCM's state: who is logged in where.
pub struct Gpcm {
    pool: PgPool,
    tickets: Arc<Tickets>,
    /// Where the match commands relayed are told.
    activity: Arc<Activity>,
    /// The games kept for a Recharged set: their ranked search is the set's.
    pairings: Arc<Pairings>,
    /// The connection logged in to each profile, to log out by a new login.
    sessions: Mutex<HashMap<i32, Session>>,
    next_connection: AtomicU64,
    /// This run and where its logins go to the database; none in a server on
    /// its own, as in tests, whose logins end with their connections.
    kept: Option<(Run, Recorder)>,
}

struct Session {
    /// 0, no connection's, while the game has not come back ([`Self::away`]).
    connection: u64,
    /// Where the console logged in from. gamestats2 and the reports take its
    /// requests only from there or from `nas_address`.
    address: IpAddr,
    /// Where the NAS login whose token it logged in with came from: the
    /// game's HTTP, which some networks send out by another address.
    nas_address: IpAddr,
    kick: Arc<Notify>,
    logged_in_at: OffsetDateTime,
    /// Messages to the connection from other logins: friends' answers and
    /// statuses.
    outbox: mpsc::UnboundedSender<Message>,
    /// The profiles this login has asked to add (`addbuddy`). DWC asks again
    /// at every login for each friend code of its roster that is not a buddy.
    friends: HashSet<i32>,
    /// The friends online who have asked to add this profile too.
    mutual: HashSet<i32>,
    /// What mutual friends get from the last `\status\`.
    status: Option<String>,
    /// Its `locstring`, which the game's own `getprofile` tells.
    locstring: String,
    /// That `\status\`'s DWC status, for `/admin`.
    dwc_status: Option<u8>,
    /// When the DWC status last changed.
    status_since: Option<OffsetDateTime>,
    /// Whom its matchmaking was with, kept while it plays.
    matchmaking: Option<Matchmaking>,
    /// A friend room it hosts (DWC status 6): its players, the host too.
    room_players: Option<u8>,
    /// The login ticket (`lt`) the login got, as its hash. The game's own use
    /// of it is SAKE, which this game does not have; the port shows it to the
    /// profile service to prove which login is its own (docs/profiles.md),
    /// and to GPCM to come back to the login.
    ticket: Ticket,
    /// An admin deleted the profile's scores during this login: the game
    /// still holds its old totals, so its puts stay off the boards.
    off_boards: bool,
    /// A login of the run before this one whose game has not come back yet:
    /// when that run was last there.
    away: Option<OffsetDateTime>,
    /// The friends who went offline while it was away, to tell it.
    missed: HashSet<i32>,
}

/// Whom a game's matchmaking is with, by its DWC status: anybody (3), or
/// friends (4), in a room one of them hosts (6) and the others join (5). A
/// Recharged set's games search as for RANKED (3), but the server keeps
/// them for their set: each finds only its opponent (docs/profiles.md,
/// "Meeting in RANKED").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matchmaking {
    Anybody,
    Friends,
    /// The set (its match id) that keeps the game.
    Set(i64),
}

/// The players of a friend room from its host's status string
/// (DWCi_GPSetServerStatus: `/SCM/<most>/SCN/<players>/VER/3`).
fn room_players(statstring: &str) -> Option<u8> {
    let mut parts = statstring.split('/');
    while let Some(key) = parts.next() {
        if key == "SCN" {
            return parts.next()?.parse().ok();
        }
    }
    None
}

/// What `/admin` shows of a profile's login.
pub struct Presence {
    pub logged_in_at: OffsetDateTime,
    /// DWC's status from the last `\status\`: 1 online, 2 playing, 3 to 6
    /// matchmaking.
    pub status: Option<u8>,
    /// When that status began: a `\status\` that repeats it keeps the time.
    pub status_since: Option<OffsetDateTime>,
    /// Whom the matchmaking was with, while matchmaking or playing.
    pub matchmaking: Option<Matchmaking>,
    /// A friend room it hosts: its players, the host too.
    pub room_players: Option<u8>,
    /// Friend codes asked for in this login, and how many of them are mutual.
    pub friend_requests: usize,
    pub mutual_friends: usize,
}

/// Where a login came from. Usually one address; some networks send the
/// game's HTTP out by another one than its GPCM connection (carrier NAT, a
/// provider's web proxy).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoginAddresses {
    /// The GPCM connection's.
    pub gpcm: IpAddr,
    /// The NAS login's, whose token the GPCM login presented.
    pub nas: IpAddr,
}

impl LoginAddresses {
    /// Whether a request from `address` may be the login's own: gamestats2's
    /// puts and the reports come over HTTP like the NAS login, so either
    /// address counts. Both are the login's: the NAS address is signed into
    /// the token, which only that login's game has.
    pub fn contains(&self, address: IpAddr) -> bool {
        address == self.gpcm || address == self.nas
    }
}

impl fmt::Display for LoginAddresses {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.gpcm == self.nas {
            write!(f, "{}", self.gpcm)
        } else {
            write!(f, "{} (NAS {})", self.gpcm, self.nas)
        }
    }
}

impl Session {
    fn new(
        connection: u64,
        address: IpAddr,
        nas_address: IpAddr,
        kick: Arc<Notify>,
        outbox: mpsc::UnboundedSender<Message>,
        login_ticket: String,
    ) -> Self {
        Self {
            connection,
            address,
            nas_address,
            kick,
            logged_in_at: OffsetDateTime::now_utc(),
            outbox,
            friends: HashSet::new(),
            mutual: HashSet::new(),
            status: None,
            locstring: String::new(),
            dwc_status: None,
            status_since: None,
            matchmaking: None,
            room_players: None,
            ticket: ticket(&login_ticket),
            off_boards: false,
            away: None,
            missed: HashSet::new(),
        }
    }

    /// The login `stored` without a connection, until its game comes back:
    /// what others send it is lost. `away` as in the session.
    fn restored(stored: Stored, away: Option<OffsetDateTime>) -> Self {
        Self {
            connection: 0,
            address: stored.address,
            nas_address: stored.nas_address,
            kick: Arc::default(),
            logged_in_at: stored.logged_in_at,
            outbox: mpsc::unbounded_channel().0,
            friends: stored.friends.into_iter().collect(),
            mutual: HashSet::new(),
            status: stored.status,
            locstring: stored.locstring,
            dwc_status: stored.dwc_status,
            status_since: stored.status_since,
            matchmaking: stored.matchmaking,
            room_players: stored.room_players,
            ticket: stored.ticket,
            off_boards: stored.off_boards,
            away,
            missed: HashSet::new(),
        }
    }

    fn stored(&self, profile_id: i32) -> Stored {
        let mut friends: Vec<i32> = self.friends.iter().copied().collect();
        friends.sort_unstable();
        Stored {
            profile_id,
            ticket: self.ticket,
            address: self.address,
            nas_address: self.nas_address,
            logged_in_at: self.logged_in_at,
            friends,
            status: self.status.clone(),
            locstring: self.locstring.clone(),
            dwc_status: self.dwc_status,
            status_since: self.status_since,
            matchmaking: self.matchmaking,
            room_players: self.room_players,
            off_boards: self.off_boards,
        }
    }

    /// Records a request to add `friend`. Whether it is new.
    fn add_friend(&mut self, friend: i32) -> bool {
        if self.friends.len() >= MAX_FRIENDS && !self.friends.contains(&friend) {
            return false;
        }
        self.friends.insert(friend)
    }

    /// Records the DWC status of a `\status\` and its status string, and
    /// when the status changed. `set` is the set that keeps the game, if one
    /// does.
    fn set_dwc_status(&mut self, status: Option<u8>, statstring: &str, set: Option<i64>) {
        if self.status_since.is_none() || status != self.dwc_status {
            self.status_since = Some(OffsetDateTime::now_utc());
        }
        self.dwc_status = status;
        // Playing (2) keeps the matchmaking that led to it, a set's too
        // after the set ended (the results).
        self.matchmaking = match status {
            Some(2) => self.matchmaking,
            Some(3) => Some(set.map_or(Matchmaking::Anybody, Matchmaking::Set)),
            Some(4..=6) => Some(Matchmaking::Friends),
            _ => None,
        };
        self.room_players = (status == Some(6))
            .then(|| room_players(statstring))
            .flatten();
    }
}

impl Gpcm {
    pub fn new(pool: PgPool, tickets: Arc<Tickets>, activity: Arc<Activity>) -> Self {
        Self {
            pool,
            tickets,
            activity,
            pairings: Arc::default(),
            sessions: Mutex::default(),
            next_connection: AtomicU64::new(1),
            kept: None,
        }
    }

    /// Keeps the logins in the database as `run`'s: a game can come back to
    /// its login, and the next run knows it.
    pub fn keeping(mut self, run: Run) -> Self {
        self.kept = Some((run, Recorder::start(self.pool.clone(), run)));
        self
    }

    /// Tells a set's search from RANKED by `pairings`, the games kept for
    /// sets.
    pub fn with_pairings(mut self, pairings: Arc<Pairings>) -> Self {
        self.pairings = pairings;
        self
    }

    /// `profile_id`'s game said it is ready for the set `match_id`: a ranked
    /// search it began before that (or the match it found) is the set's.
    pub fn plays_set(&self, profile_id: i32, match_id: i64) {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(session) = sessions.get_mut(&profile_id)
            && (session.matchmaking == Some(Matchmaking::Anybody) || session.dwc_status == Some(3))
        {
            session.matchmaking = Some(Matchmaking::Set(match_id));
            self.changed(profile_id, session);
        }
    }

    /// Writes `profile_id`'s login as it is now.
    fn changed(&self, profile_id: i32, session: &Session) {
        if let Some((_, recorder)) = &self.kept {
            recorder.send(Record::Is(Box::new(session.stored(profile_id))));
        }
    }

    /// Who is logged in, by profile. Of those not back yet since the server
    /// restarted, only who was playing: their matches go on.
    pub fn presence(&self) -> HashMap<i32, Presence> {
        let sessions = self.sessions.lock().unwrap();
        sessions
            .iter()
            .filter(|(_, session)| session.away.is_none() || session.dwc_status == Some(2))
            .map(|(&profile_id, session)| {
                let presence = Presence {
                    logged_in_at: session.logged_in_at,
                    status: session.dwc_status,
                    status_since: session.status_since,
                    matchmaking: session.matchmaking,
                    room_players: session.room_players,
                    friend_requests: session.friends.len(),
                    mutual_friends: session.mutual.len(),
                };
                (profile_id, presence)
            })
            .collect()
    }

    /// Where `profile_id` is logged in from, if it is.
    pub fn logged_in_from(&self, profile_id: i32) -> Option<IpAddr> {
        let sessions = self.sessions.lock().unwrap();
        sessions.get(&profile_id).map(|session| session.address)
    }

    /// The profiles whose GPCM connection comes from `address`.
    pub fn logged_in_at(&self, address: IpAddr) -> Vec<i32> {
        let sessions = self.sessions.lock().unwrap();
        sessions
            .iter()
            .filter(|(_, session)| session.address == address)
            .map(|(&profile_id, _)| profile_id)
            .collect()
    }

    /// Whether an HTTP request from `address` (a report, a gamestats2 put)
    /// may be some login's own: its GPCM connection's or its NAS login's, as
    /// [`LoginAddresses::contains`]. Only for the game's HTTP, which some
    /// networks send out by another address: what comes over GPCM's own
    /// connection is [`Gpcm::logged_in_at`]'s, the GPCM address alone.
    pub fn any_http_login_at(&self, address: IpAddr) -> bool {
        let sessions = self.sessions.lock().unwrap();
        sessions
            .values()
            .any(|session| session.address == address || session.nas_address == address)
    }

    /// Where `profile_id`'s login came from, GPCM's connection and its NAS
    /// login, if it is logged in.
    pub fn login_addresses(&self, profile_id: i32) -> Option<LoginAddresses> {
        let sessions = self.sessions.lock().unwrap();
        sessions.get(&profile_id).map(|session| LoginAddresses {
            gpcm: session.address,
            nas: session.nas_address,
        })
    }

    /// Whether `profile_id` is logged in with the login ticket
    /// `login_ticket`.
    pub fn logged_in_with(&self, profile_id: i32, login_ticket: &str) -> bool {
        let ticket = ticket(login_ticket);
        let sessions = self.sessions.lock().unwrap();
        sessions
            .get(&profile_id)
            .is_some_and(|session| session.ticket == ticket)
    }

    /// Whether some login's game holds `login_ticket` (GPCM's `lt`): an
    /// upload that proves a login so may come from any address, as
    /// [`Gpcm::logged_in_with`] tells for its own profile.
    pub fn any_login_with(&self, login_ticket: &str) -> bool {
        let ticket = ticket(login_ticket);
        let sessions = self.sessions.lock().unwrap();
        sessions.values().any(|session| session.ticket == ticket)
    }

    /// Keeps the puts of these profiles' logins off the boards from now on:
    /// an admin deletes their scores, and a game puts its whole running total,
    /// so its next match would put the old one back. Its next login reads no
    /// row of its own and starts again from 0 (docs/gamestats2.md,
    /// "Seasons"). Returns the profiles it flagged now.
    pub fn keep_off_boards(&self, profiles: &[i32]) -> Vec<i32> {
        let mut sessions = self.sessions.lock().unwrap();
        profiles
            .iter()
            .copied()
            .filter(|profile_id| {
                sessions.get_mut(profile_id).is_some_and(|session| {
                    let flagged = !std::mem::replace(&mut session.off_boards, true);
                    self.changed(*profile_id, session);
                    flagged
                })
            })
            .collect()
    }

    /// Ends the logins of `profiles`, whose consoles an admin banned: each
    /// game gets a GP error and goes offline. Returns those logged in to this
    /// server; another server sharing the database keeps its own.
    pub fn disconnect(&self, profiles: &[i32]) -> Vec<i32> {
        let mut sessions = self.sessions.lock().unwrap();
        profiles
            .iter()
            .copied()
            .filter(|&profile_id| {
                let Some(session) = sessions.get(&profile_id) else {
                    return false;
                };
                session.kick.notify_one();
                if session.away.is_some() {
                    self.end_session(&mut sessions, profile_id, false);
                }
                true
            })
            .collect()
    }

    /// Ends `profile_id`'s session: its friends online see it offline. The
    /// game may come back to the login, or not (`over`).
    fn end_session(
        &self,
        sessions: &mut HashMap<i32, Session>,
        profile_id: i32,
        may_come_back: bool,
    ) {
        let Some(session) = sessions.remove(&profile_id) else {
            return;
        };
        for friend in session.mutual {
            if let Some(friend) = sessions.get_mut(&friend)
                && friend.mutual.remove(&profile_id)
            {
                if friend.away.is_some() {
                    friend.missed.insert(profile_id);
                }
                let _ = friend
                    .outbox
                    .send(buddy_message(BM_STATUS, profile_id, OFFLINE_STATUS));
            }
        }
        if let Some((_, recorder)) = &self.kept {
            let ticket = session.ticket;
            recorder.send(if may_come_back {
                Record::Ended { profile_id, ticket }
            } else {
                Record::Over { profile_id, ticket }
            });
        }
    }

    /// Undoes [`Self::keep_off_boards`] for `profiles` (a delete that failed).
    pub fn back_on_boards(&self, profiles: &[i32]) {
        let mut sessions = self.sessions.lock().unwrap();
        for profile_id in profiles {
            if let Some(session) = sessions.get_mut(profile_id) {
                session.off_boards = false;
                self.changed(*profile_id, session);
            }
        }
    }

    /// Whether `profile_id`'s login keeps its puts off the boards.
    pub fn off_boards(&self, profile_id: i32) -> bool {
        let sessions = self.sessions.lock().unwrap();
        sessions
            .get(&profile_id)
            .is_some_and(|session| session.off_boards)
    }

    /// Reads the logins of the runs that are gone back, those not known yet:
    /// their games may come back ([`Self::resume`]), and what they send over
    /// HTTP counts until then. How many. Nothing without a run of its own.
    pub async fn take_over(&self) -> Result<usize, sqlx::Error> {
        if self.kept.is_none() {
            return Ok(0);
        }
        let left = logins::of_gone_runs(&self.pool).await?;
        let mut sessions = self.sessions.lock().unwrap();
        let mut restored = Vec::new();
        for left in left {
            let profile_id = left.login.profile_id;
            if let Entry::Vacant(vacant) = sessions.entry(profile_id) {
                vacant.insert(Session::restored(left.login, Some(left.last_at)));
                restored.push(profile_id);
            }
        }
        for &profile_id in &restored {
            befriend(&mut sessions, profile_id);
        }
        if !restored.is_empty() {
            info!(target: "gpcm", logins = restored.len(), "logins taken over from the run before");
        }
        Ok(restored.len())
    }

    /// Takes over the logins of the runs that are gone in the first minute
    /// after the start, ends those whose games did not come back within
    /// [`RESUME_FOR`], and drops the rows no game can come back to; for as
    /// long as the server runs.
    pub async fn keep_logins(&self) -> std::io::Result<()> {
        let started = tokio::time::Instant::now();
        let mut every = tokio::time::interval(TAKE_OVER_EVERY);
        every.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            let up = started.elapsed();
            if up <= TAKE_OVER_FOR
                && let Err(error) = self.take_over().await
            {
                warn!(target: "gpcm", %error, "logins not taken over");
            }
            if up >= RESUME_FOR {
                self.end_away().await;
            }
            if let Err(error) = logins::drop_ended(&self.pool).await {
                warn!(target: "gpcm", %error, "ended logins not dropped");
            }
        }
    }

    /// Ends the logins of the runs before whose games did not come back.
    async fn end_away(&self) {
        let Some((run, _)) = &self.kept else {
            return;
        };
        let gone: Vec<(i32, Ticket, OffsetDateTime)> = {
            let mut sessions = self.sessions.lock().unwrap();
            let gone: Vec<_> = sessions
                .iter()
                .filter_map(|(&id, session)| Some((id, session.ticket, session.away?)))
                .collect();
            for &(profile_id, ..) in &gone {
                self.end_session(&mut sessions, profile_id, true);
            }
            gone
        };
        for (profile_id, ticket, last_at) in gone {
            match logins::give_up(&self.pool, *run, profile_id, &ticket).await {
                Ok(true) => {
                    info!(target: "gpcm", profile_id, "did not come back after the restart");
                    self.left(profile_id, "restart", Some(last_at)).await;
                }
                // Back at another server.
                Ok(false) => {}
                Err(error) => warn!(target: "gpcm", profile_id, %error, "login not ended"),
            }
        }
    }

    /// Once the logins are written as they are now.
    pub async fn flush(&self) {
        if let Some((_, recorder)) = &self.kept {
            recorder.flush().await;
        }
    }

    /// Notes in the matches `profile_id` plays that its login ended, `how`,
    /// now or `at` a time before.
    async fn left(&self, profile_id: i32, how: &str, at: Option<OffsetDateTime>) {
        match reports::left(&self.pool, profile_id, how, at).await {
            Ok(matches) => {
                for match_id in matches {
                    info!(target: "reports", match_id, profile_id, how, "left WFC during the match");
                }
            }
            Err(error) => warn!(target: "reports", %error, "database error"),
        }
    }

    pub async fn serve(self: Arc<Self>, listener: TcpListener) -> std::io::Result<()> {
        loop {
            let (stream, peer) = listener.accept().await?;
            let gpcm = self.clone();
            tokio::spawn(async move {
                if let Err(error) = gpcm.connection(stream, peer).await {
                    debug!(target: "gpcm", %peer, %error, "connection failed");
                }
            });
        }
    }

    async fn connection(
        self: Arc<Self>,
        stream: TcpStream,
        peer: SocketAddr,
    ) -> std::io::Result<()> {
        if let Err(error) = keep_alive(&stream) {
            warn!(target: "gpcm", %peer, %error, "no keepalive");
        }
        let (mut reader, writer) = stream.into_split();
        let (outbox, mut inbox) = mpsc::unbounded_channel();
        let mut connection = Connection {
            id: self.next_connection.fetch_add(1, Ordering::Relaxed),
            peer: peer.ip(),
            challenge: uppercase(10),
            writer,
            outbox,
            login: None,
            ended: "closed",
        };
        debug!(target: "gpcm", %peer, "connected");
        connection
            .send(
                &Message::new("lc", 1)
                    .with("challenge", &connection.challenge)
                    .with("id", 1),
            )
            .await?;

        let mut buffer = Vec::new();
        let mut chunk = [0; 2048];
        let result = loop {
            let kick = connection.login.as_ref().map(|login| login.kick.clone());
            let read = tokio::select! {
                read = reader.read(&mut chunk) => read,
                () = async { kick.unwrap().notified().await }, if kick.is_some() => {
                    // Another login took the profile over, the game came back
                    // on another connection, or (the session still this
                    // one's) a ban ended it.
                    let login = connection.login.as_ref().unwrap();
                    let (banned, came_back) = {
                        let sessions = self.sessions.lock().unwrap();
                        let session = sessions.get(&login.profile.profile_id);
                        let banned = session.is_some_and(|session| session.connection == connection.id);
                        (banned, session.is_some_and(|session| session.ticket == login.ticket))
                    };
                    if came_back && !banned {
                        break Ok(());
                    }
                    if banned {
                        connection.ended = "banned";
                        break connection.fail(Error::BANNED, None).await;
                    }
                    connection.ended = "replaced";
                    break connection.fail(Error::FORCED_DISCONNECT, None).await;
                }
                Some(message) = inbox.recv() => match connection.send(&message).await {
                    Ok(()) => continue,
                    Err(error) => {
                        connection.ended = "lost";
                        break Err(error);
                    }
                },
            };
            let read = match read {
                Ok(0) => break Ok(()),
                Ok(read) => read,
                Err(error) => {
                    connection.ended = "lost";
                    break Err(error);
                }
            };
            buffer.extend_from_slice(&chunk[..read]);
            if buffer.len() > MAX_BUFFER {
                break connection.fail(Error::PARSE, None).await;
            }
            match self.handle_all(&mut connection, split(&mut buffer)).await {
                Ok(true) => continue,
                Ok(false) => break Ok(()),
                Err(error) => break Err(error),
            }
        };

        if let Some(login) = &connection.login {
            self.logged_out(&connection, login).await;
        }
        debug!(target: "gpcm", %peer, "disconnected");
        result
    }

    /// The connection of `login` ended: so does its session, unless the game
    /// is back on another one already.
    async fn logged_out(&self, connection: &Connection, login: &Login) {
        let profile_id = login.profile.profile_id;
        let how = connection.ended;
        let back = |sessions: &HashMap<i32, Session>| {
            sessions
                .get(&profile_id)
                .is_some_and(|session| session.ticket == login.ticket)
        };
        {
            let mut sessions = self.sessions.lock().unwrap();
            if sessions.get(&profile_id).map(|session| session.connection) == Some(connection.id) {
                let broke_off = matches!(how, "closed" | "lost");
                self.end_session(&mut sessions, profile_id, broke_off);
            } else if back(&sessions) {
                info!(target: "gpcm", profile_id, "back on another connection");
                return;
            }
        }
        info!(target: "gpcm", profile_id, how, "logged out");
        self.left(profile_id, how, None).await;
        // Back meanwhile: it did not leave.
        let back = back(&self.sessions.lock().unwrap());
        if back && let Err(error) = reports::back(&self.pool, profile_id).await {
            warn!(target: "reports", %error, "database error");
        }
    }

    /// Handles a read's messages. `Ok(false)` once the connection is done.
    async fn handle_all(
        &self,
        connection: &mut Connection,
        messages: Vec<Result<Message, ()>>,
    ) -> std::io::Result<bool> {
        for message in messages {
            let Ok(message) = message else {
                connection.fail(Error::PARSE, None).await?;
                return Ok(false);
            };
            trace!(target: "raw::gpcm", peer = %connection.peer, %message, "message");
            if !self.handle(connection, message).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Handles a message. `Ok(false)` once the connection is done.
    async fn handle(&self, connection: &mut Connection, message: Message) -> std::io::Result<bool> {
        let id = message.get("id").unwrap_or("1").to_owned();
        match message.command() {
            "ka" => connection
                .send(&Message::new("ka", ""))
                .await
                .map(|()| true),
            "logout" => {
                connection.ended = "logout";
                Ok(false)
            }
            "login" => match self.log_in(connection, &message).await {
                Ok(()) => Ok(true),
                Err(error) => connection.fail(error, Some(&id)).await.map(|()| false),
            },
            "resume" => {
                let resumed = self.resume(connection, &message).await;
                let answer = match &resumed {
                    Ok(()) => 1,
                    Err(problem) => {
                        info!(target: "gpcm", profile_id = message.get("profileid"), peer = %connection.peer, problem, "not back");
                        0
                    }
                };
                connection
                    .send(&Message::new("resume", answer).with("id", &id))
                    .await?;
                Ok(resumed.is_ok())
            }
            _ if connection.login.is_none() => connection
                .fail(Error::NOT_LOGGED_IN, Some(&id))
                .await
                .map(|()| false),
            "getprofile" => {
                let reply = self.profile_info(connection, &message, &id).await;
                match reply {
                    Ok(reply) => connection.send(&reply).await,
                    Err(error) => connection.fail(error, Some(&id)).await,
                }
                .map(|()| true)
            }
            "updatepro" => {
                let login = connection.login.as_mut().unwrap();
                let (firstname, lastname) = (message.get("firstname"), message.get("lastname"));
                if let Err(error) =
                    accounts::set_names(&self.pool, login.profile.profile_id, firstname, lastname)
                        .await
                {
                    warn!(target: "gpcm", %error, "database error");
                    return connection
                        .fail(Error::DATABASE, Some(&id))
                        .await
                        .map(|()| false);
                }
                if let Some(firstname) = firstname {
                    login.profile.firstname = firstname.to_owned();
                }
                if let Some(lastname) = lastname {
                    login.profile.lastname = lastname.to_owned();
                }
                Ok(true)
            }
            "status" => {
                self.set_status(connection, &message);
                Ok(true)
            }
            "addbuddy" => {
                if self.add_friend(connection, &message) == Some(accounts::CPU_BUDDY) {
                    connection.accept_as_cpu_buddy().await?;
                }
                Ok(true)
            }
            "delbuddy" => {
                self.delete_friend(connection, &message);
                Ok(true)
            }
            "bm" => {
                self.relay_message(connection, &message);
                Ok(true)
            }
            command => {
                debug!(target: "gpcm", command, "not implemented yet");
                Ok(true)
            }
        }
    }

    /// `\login\`: checks the NAS token and the client's proof, then answers
    /// with the profile and the server's proof.
    async fn log_in(&self, connection: &mut Connection, message: &Message) -> Result<(), Error> {
        let token = message.get("authtoken").filter(|token| !token.is_empty());
        let (Some(token), Some(client_challenge), Some(response)) =
            (token, message.get("challenge"), message.get("response"))
        else {
            return Err(Error::LOGIN);
        };
        let ticket = self.tickets.redeem(token).map_err(|error| match error {
            TicketError::Invalid => Error::BAD_PREAUTH,
            TicketError::Expired => Error::EXPIRED_TICKET,
        })?;
        let proof = |first: &str, second: &str| proof(&ticket.challenge, token, first, second);
        if response != proof(client_challenge, &connection.challenge) {
            return Err(Error::LOGIN);
        }
        // A token NAS gave before the ban.
        match bans::console_banned(&self.pool, ticket.user_id).await {
            Ok(false) => {}
            Ok(true) => return Err(Error::BANNED),
            Err(error) => {
                warn!(target: "gpcm", %error, "database error");
                return Err(Error::DATABASE);
            }
        }

        let profile = accounts::profile_login(
            &self.pool,
            ticket.user_id,
            &ticket.gsbrcd,
            ticket.ingamesn.as_deref(),
            &connection.peer.to_string(),
        )
        .await
        .map_err(|error| {
            warn!(target: "gpcm", %error, "database error");
            Error::DATABASE
        })?;
        let sesskey = rand::random_range(10_000_000..300_000_000);
        let login_ticket = Alphanumeric.sample_string(&mut rand::rng(), 24);
        let reply = Message::new("lc", 2)
            .with("sesskey", sesskey)
            .with("proof", proof(&connection.challenge, client_challenge))
            .with("userid", profile.user_id)
            .with("profileid", profile.profile_id)
            .with("uniquenick", &profile.unique_nick)
            .with("lt", &login_ticket)
            .with("id", message.get("id").unwrap_or("1"));

        // Take over the profile before answering: once the client has the
        // answer, a login elsewhere must find this one.
        info!(target: "gpcm", profile_id = profile.profile_id, user_id = profile.user_id, peer = %connection.peer, "logged in");
        let kick = Arc::new(Notify::new());
        let session = Session::new(
            connection.id,
            connection.peer,
            ticket.address,
            kick.clone(),
            connection.outbox.clone(),
            login_ticket,
        );
        let (profile_id, ticket) = (profile.profile_id, session.ticket);
        let previous = {
            let mut sessions = self.sessions.lock().unwrap();
            self.changed(profile_id, &session);
            sessions.insert(profile_id, session)
        };
        let mut away = None;
        if let Some(previous) = previous.filter(|previous| previous.connection != connection.id) {
            previous.kick.notify_one();
            away = previous.away;
        }
        connection.login = Some(Login {
            profile,
            kick,
            ticket,
        });
        if away.is_some() {
            // A login of the run before this one: no connection of it ends.
            self.left(profile_id, "restart", away).await;
        }
        connection.send(&reply).await.map_err(|_| Error::NETWORK)
    }

    /// `\resume\`: a game whose connection broke off comes back to its
    /// login with the login ticket (`lt`) it got. It finds everything as it
    /// was: its friends and who of them is online, and the matches it plays.
    /// Otherwise what keeps it from that.
    async fn resume(
        &self,
        connection: &mut Connection,
        message: &Message,
    ) -> Result<(), &'static str> {
        const NEWER: &str = "the profile has a newer login";
        const NONE: &str = "no such login";
        let failed = |error: sqlx::Error| {
            warn!(target: "gpcm", %error, "database error");
            "the database failed"
        };
        let profile_id: i32 = message
            .get("profileid")
            .and_then(|profile_id| profile_id.parse().ok())
            .ok_or(NONE)?;
        let ticket = ticket(message.get("lt").filter(|lt| !lt.is_empty()).ok_or(NONE)?);
        if connection.login.is_some() || self.kept.is_none() {
            return Err(NONE);
        }
        let here = {
            let sessions = self.sessions.lock().unwrap();
            sessions
                .get(&profile_id)
                .map(|session| session.ticket == ticket)
        };
        let stored = match here {
            Some(true) => None,
            Some(false) => return Err(NEWER),
            None => {
                // A logout just now may not be written yet.
                self.flush().await;
                Some(
                    logins::of_ticket(&self.pool, profile_id, &ticket)
                        .await
                        .map_err(failed)?
                        .ok_or(NONE)?,
                )
            }
        };
        let profile = accounts::profile(&self.pool, profile_id)
            .await
            .map_err(failed)?
            .ok_or(NONE)?;
        if bans::console_banned(&self.pool, profile.user_id)
            .await
            .map_err(failed)?
        {
            return Err("banned");
        }

        let kick = Arc::new(Notify::new());
        let after_restart = {
            let mut sessions = self.sessions.lock().unwrap();
            let mut session = match (sessions.remove(&profile_id), stored) {
                (Some(session), _) if session.ticket == ticket => session,
                (Some(newer), _) => {
                    sessions.insert(profile_id, newer);
                    return Err(NEWER);
                }
                (None, Some(stored)) => Session::restored(stored, None),
                (None, None) => return Err(NONE),
            };
            // The connection before, if it is still there.
            session.kick.notify_one();
            session.connection = connection.id;
            session.address = connection.peer;
            session.kick = kick.clone();
            session.outbox = connection.outbox.clone();
            let after_restart = session.away.take().is_some();
            let missed = std::mem::take(&mut session.missed);
            sessions.insert(profile_id, session);
            befriend(&mut sessions, profile_id);
            tell_friends(&sessions, profile_id, &missed);
            self.changed(profile_id, &sessions[&profile_id]);
            after_restart
        };
        connection.login = Some(Login {
            profile,
            kick,
            ticket,
        });
        info!(target: "gpcm", profile_id, peer = %connection.peer, after_restart, "back");
        if let Err(error) = reports::back(&self.pool, profile_id).await {
            warn!(target: "reports", %error, "database error");
        }
        Ok(())
    }

    /// `\addbuddy\`: a friend code of the game's roster, as `newprofileid`.
    /// Kept for the login. Returns the friend, `None` for a bad request: no
    /// error goes back, as DWC takes any GP error, even one that is not fatal,
    /// as a network error and goes offline.
    fn add_friend(&self, connection: &Connection, message: &Message) -> Option<i32> {
        let profile = &connection.login.as_ref().unwrap().profile;
        let profile_id = profile.profile_id;
        let newprofileid = message.get("newprofileid");
        let Some(friend) = newprofileid
            .and_then(|friend| friend.parse::<i32>().ok())
            .filter(|&friend| friend > 0 && friend != profile_id)
        else {
            debug!(target: "gpcm", profile_id, newprofileid, "bad friend request");
            return None;
        };
        let mut sessions = self.sessions.lock().unwrap();
        let session = sessions
            .get_mut(&profile_id)
            .filter(|session| session.connection == connection.id)?;
        if session.add_friend(friend) {
            let game = profile.gsbrcd.get(..4).unwrap_or_default();
            let friend_code = accounts::friend_code(friend, game);
            info!(target: "gpcm", profile_id, friend, friend_code, "friend request");
        } else if !session.friends.contains(&friend) {
            debug!(target: "gpcm", profile_id, friend, "too many friend requests");
            return Some(friend);
        }
        self.changed(profile_id, session);
        let status = session.status.clone();

        // Mutual once the friend, online, has asked for this profile too.
        // Each then gets the other's acceptance and status.
        let Some(other) = sessions
            .get_mut(&friend)
            .filter(|other| other.friends.contains(&profile_id))
        else {
            return Some(friend);
        };
        other.mutual.insert(profile_id);
        let _ = other.outbox.send(buddy_message(BM_AUTH, profile_id, ""));
        if let Some(status) = &status {
            let _ = other
                .outbox
                .send(buddy_message(BM_STATUS, profile_id, status));
        }
        let other_status = other.status.clone();
        let session = sessions.get_mut(&profile_id).unwrap();
        session.mutual.insert(friend);
        let _ = session.outbox.send(buddy_message(BM_AUTH, friend, ""));
        if let Some(status) = &other_status {
            let _ = session
                .outbox
                .send(buddy_message(BM_STATUS, friend, status));
        }
        info!(target: "gpcm", profile_id, friend, "mutual friends");
        Some(friend)
    }

    /// `\delbuddy\`: a friend deleted from the roster, as `delprofileid`;
    /// DWC sends it only for a buddy of GP. The request ends, and a mutual
    /// friend sees the player offline. Never answered, like `addbuddy`.
    fn delete_friend(&self, connection: &Connection, message: &Message) {
        let profile_id = connection.login.as_ref().unwrap().profile.profile_id;
        let delprofileid = message.get("delprofileid");
        let Some(friend) = delprofileid.and_then(|friend| friend.parse::<i32>().ok()) else {
            debug!(target: "gpcm", profile_id, delprofileid, "bad friend deletion");
            return;
        };
        let mut sessions = self.sessions.lock().unwrap();
        let Some(session) = sessions
            .get_mut(&profile_id)
            .filter(|session| session.connection == connection.id)
        else {
            return;
        };
        session.friends.remove(&friend);
        session.mutual.remove(&friend);
        self.changed(profile_id, session);
        info!(target: "gpcm", profile_id, friend, "friend deleted");
        if let Some(other) = sessions.get_mut(&friend)
            && other.mutual.remove(&profile_id)
        {
            let _ = other
                .outbox
                .send(buddy_message(BM_STATUS, profile_id, OFFLINE_STATUS));
        }
    }

    /// `\bm\1\`: a message to the mutual friend `t`. DWC's matchmaking sends
    /// its commands this way (`GPCM3vMAT`, a command byte and its values: a
    /// reservation for a place in the friend's group and the answers). The
    /// friend gets it from the player (`f`); anything else is dropped without
    /// an error, which DWC would take as a network error.
    fn relay_message(&self, connection: &Connection, message: &Message) {
        let profile_id = connection.login.as_ref().unwrap().profile.profile_id;
        let to = message.get("t").and_then(|to| to.parse::<i32>().ok());
        let msg = message.get("msg").unwrap_or_default();
        if message.get("bm") != Some("1") || !msg.starts_with("GPCM") {
            debug!(target: "gpcm", profile_id, kind = message.get("bm"), "message dropped");
            return;
        }
        let sessions = self.sessions.lock().unwrap();
        let friend = sessions
            .get(&profile_id)
            .filter(|session| session.connection == connection.id)
            .zip(to)
            .filter(|(session, to)| session.mutual.contains(to))
            .and_then(|(_, to)| sessions.get(&to).map(|friend| (to, friend)))
            .filter(|(_, friend)| friend.mutual.contains(&profile_id));
        let Some((to, friend)) = friend else {
            debug!(target: "gpcm", profile_id, to, "message to no mutual friend dropped");
            return;
        };
        let _ = friend
            .outbox
            .send(buddy_message(BM_MESSAGE, profile_id, msg));
        debug!(target: "gpcm", profile_id, to, "message relayed");
        // `GPCM3vMAT`, then the command byte.
        if let Some(&command) = msg.as_bytes().get(MATCH_COMMAND_AT) {
            self.activity
                .command(Some(profile_id), Some(to), command, Via::Gpcm);
        }
    }

    /// `\status\`: what the game is doing, for mutual friends. The values go
    /// into GP's `|key|value` form, so they lose any `|`.
    fn set_status(&self, connection: &Connection, message: &Message) {
        let profile_id = connection.login.as_ref().unwrap().profile.profile_id;
        let value = |key| message.get(key).unwrap_or_default().replace('|', "");
        let status = format!(
            "|s|{}|ss|{}|ls|{}|ip|0|p|0|qm|0",
            value("status"),
            value("statstring"),
            value("locstring")
        );
        let set = self.pairings.set_of(profile_id);
        let mut sessions = self.sessions.lock().unwrap();
        let Some(session) = sessions
            .get_mut(&profile_id)
            .filter(|session| session.connection == connection.id)
        else {
            return;
        };
        session.status = Some(status.clone());
        session.locstring = message.get("locstring").unwrap_or_default().to_owned();
        session.set_dwc_status(
            message.get("status").and_then(|status| status.parse().ok()),
            message.get("statstring").unwrap_or_default(),
            set,
        );
        self.changed(profile_id, session);
        for friend in session.mutual.clone() {
            if let Some(friend) = sessions
                .get(&friend)
                .filter(|friend| friend.mutual.contains(&profile_id))
            {
                let _ = friend
                    .outbox
                    .send(buddy_message(BM_STATUS, profile_id, &status));
            }
        }
    }

    /// `\getprofile\`: the profile asked for, all of it only for its owner.
    async fn profile_info(
        &self,
        connection: &Connection,
        message: &Message,
        id: &str,
    ) -> Result<Message, Error> {
        let login = connection.login.as_ref().unwrap();
        let profile_id: i32 = message
            .get("profileid")
            .and_then(|profile_id| profile_id.parse().ok())
            .ok_or(Error::BAD_PROFILE)?;
        let (profile, own) = if profile_id == login.profile.profile_id {
            (login.profile.clone(), true)
        } else {
            let profile = accounts::profile(&self.pool, profile_id)
                .await
                .map_err(|error| {
                    warn!(target: "gpcm", %error, "database error");
                    Error::DATABASE
                })?
                .ok_or(Error::BAD_PROFILE)?;
            (profile, false)
        };
        // Others see the game code, not the account.
        let masked = format!("000000000{}0000000", &profile.gsbrcd[..4]);
        let (nick, user_id, lastname) = if own {
            (
                profile.unique_nick.clone(),
                profile.user_id,
                profile.lastname.clone(),
            )
        } else {
            (masked.clone(), 0, masked)
        };
        let locstring = if own {
            let sessions = self.sessions.lock().unwrap();
            sessions
                .get(&profile_id)
                .map(|session| session.locstring.clone())
                .unwrap_or_default()
        } else {
            String::new()
        };
        Ok(Message::new("pi", "")
            .with("profileid", profile.profile_id)
            .with("nick", &nick)
            .with("userid", user_id)
            .with("email", format!("{nick}@nds"))
            .with("sig", uppercase(32).to_lowercase())
            .with("uniquenick", &nick)
            .with("firstname", &profile.firstname)
            .with("lastname", lastname)
            .with("pid", PARTNER_ID)
            .with("lon", "0.000000")
            .with("lat", "0.000000")
            .with("loc", locstring)
            .with("id", id))
    }
}

/// A client's connection.
struct Connection {
    id: u64,
    peer: IpAddr,
    /// Sent on connect; both login proofs include it.
    challenge: String,
    writer: OwnedWriteHalf,
    /// For the session, so other logins can send to this connection.
    outbox: mpsc::UnboundedSender<Message>,
    login: Option<Login>,
    /// How it ended, for a match it leaves (`reports::left`): `closed` until
    /// something else is known.
    ended: &'static str,
}

struct Login {
    profile: Profile,
    /// Notified when another connection logs in to the profile.
    kick: Arc<Notify>,
    /// Its login ticket, as the session has it.
    ticket: Ticket,
}

/// Makes `profile_id` and those of its friends logged in who asked for it
/// too mutual friends again.
fn befriend(sessions: &mut HashMap<i32, Session>, profile_id: i32) {
    let Some(session) = sessions.get(&profile_id) else {
        return;
    };
    for friend in session.friends.clone() {
        if let Some(other) = sessions.get_mut(&friend)
            && other.friends.contains(&profile_id)
        {
            other.mutual.insert(profile_id);
            other.missed.remove(&profile_id);
            let session = sessions.get_mut(&profile_id).unwrap();
            session.mutual.insert(friend);
            session.missed.remove(&friend);
        }
    }
}

/// Tells `profile_id`, back on its login, what its mutual friends do, and
/// who of them went offline while it was away (`missed`), and tells them what
/// it does.
fn tell_friends(sessions: &HashMap<i32, Session>, profile_id: i32, missed: &HashSet<i32>) {
    let session = &sessions[&profile_id];
    for friend in missed.difference(&session.mutual) {
        let _ = session
            .outbox
            .send(buddy_message(BM_STATUS, *friend, OFFLINE_STATUS));
    }
    for friend in &session.mutual {
        let other = &sessions[friend];
        // It may not know yet that the friend accepted.
        let _ = session.outbox.send(buddy_message(BM_AUTH, *friend, ""));
        if let Some(status) = &other.status {
            let _ = session
                .outbox
                .send(buddy_message(BM_STATUS, *friend, status));
        }
        if let Some(status) = &session.status {
            let _ = other
                .outbox
                .send(buddy_message(BM_STATUS, profile_id, status));
        }
    }
}

impl Connection {
    async fn send(&mut self, message: &Message) -> std::io::Result<()> {
        trace!(target: "raw::gpcm", peer = %self.peer, %message, "reply");
        self.writer.write_all(message.to_string().as_bytes()).await
    }

    /// Nothing logs in as the CPU buddy yet, so it accepts every request
    /// itself (`\bm\4\`) and is online. DWC then asks for its profile and
    /// makes the friend code a buddy (`DWCi_GPGetInfoCallback_RecvAuthMessage`
    /// in `dwc_friend.c`); the status makes it a GP buddy, which DWC asks no
    /// more of in this login.
    async fn accept_as_cpu_buddy(&mut self) -> std::io::Result<()> {
        let profile_id = self.login.as_ref().map(|login| login.profile.profile_id);
        info!(target: "gpcm", profile_id, "the CPU buddy accepts");
        let from = accounts::CPU_BUDDY;
        self.send(&buddy_message(BM_AUTH, from, "")).await?;
        self.send(&buddy_message(BM_STATUS, from, CPU_BUDDY_STATUS))
            .await
    }

    /// Sends `error`; the client then gives up the connection.
    async fn fail(&mut self, error: Error, id: Option<&str>) -> std::io::Result<()> {
        warn!(target: "gpcm", peer = %self.peer, code = error.code, error = error.message, "refused");
        let mut message = Message::new("error", "")
            .with("err", error.code)
            .with("errmsg", error.message)
            .with("fatal", "");
        if let Some(id) = id {
            message = message.with("id", id);
        }
        self.send(&message).await
    }
}

/// A GameSpy error. All of these end the connection.
#[derive(Clone, Copy, Debug)]
struct Error {
    code: u16,
    message: &'static str,
}

impl Error {
    const PARSE: Self = Self::new(0x0001, "There was an error parsing an incoming request.");
    const NOT_LOGGED_IN: Self = Self::new(
        0x0002,
        "This request cannot be processed because you are not logged in.",
    );
    const DATABASE: Self = Self::new(
        0x0004,
        "This request cannot be processed because of a database error.",
    );
    const NETWORK: Self = Self::new(0x0005, "There was an error connecting a network socket.");
    const FORCED_DISCONNECT: Self = Self::new(
        0x0006,
        "This profile has been disconnected by another login.",
    );
    const LOGIN: Self = Self::new(0x0100, "There was an error logging in to the GP backend.");
    const BAD_PREAUTH: Self = Self::new(
        0x010A,
        "There was an error validating the pre-authentication.",
    );
    const EXPIRED_TICKET: Self = Self::new(
        0x010C,
        "The login ticket had expired and could not be used.",
    );
    const BAD_PROFILE: Self = Self::new(0x0A01, "The profile info was requested on is invalid.");
    /// The console is banned (docs/profiles.md, "Deleting a player"). GP has
    /// no code of its own for it: a login error.
    const BANNED: Self = Self::new(0x0100, "This console is banned from this server.");

    const fn new(code: u16, message: &'static str) -> Self {
        Self { code, message }
    }
}

/// A login proof: from the client (`response`) with its challenge first,
/// from the server (`proof`) with the server's first.
fn proof(nas_challenge: &str, token: &str, first: &str, second: &str) -> String {
    let password = md5_hex(nas_challenge);
    md5_hex(format!(
        "{password}{}{token}{first}{second}{password}",
        " ".repeat(48)
    ))
}

/// `\bm\<kind>\f\<from>\msg\<msg>\final\`: a message from a buddy.
fn buddy_message(kind: u32, from: i32, msg: &str) -> Message {
    Message::new("bm", kind).with("f", from).with("msg", msg)
}

fn md5_hex(data: impl AsRef<[u8]>) -> String {
    Md5::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Makes the system end the connection of a console that stopped answering
/// ([`KEEPALIVE_IDLE`]).
fn keep_alive(stream: &TcpStream) -> std::io::Result<()> {
    let socket = SockRef::from(stream);
    socket.set_tcp_keepalive(
        &TcpKeepalive::new()
            .with_time(KEEPALIVE_IDLE)
            .with_interval(KEEPALIVE_INTERVAL)
            .with_retries(KEEPALIVE_PROBES),
    )?;
    // No probe goes out while a friend's message waits for its ack: the
    // same limit then ends the login, instead of minutes of retransmission.
    #[cfg(target_os = "linux")]
    socket.set_tcp_user_timeout(Some(KEEPALIVE_IDLE + KEEPALIVE_INTERVAL * KEEPALIVE_PROBES))?;
    Ok(())
}

fn uppercase(len: usize) -> String {
    (0..len)
        .map(|_| char::from(rand::random_range(b'A'..=b'Z')))
        .collect()
}

#[cfg(test)]
impl Gpcm {
    /// A login of `profile_id` from `address` with no connection behind it,
    /// for other modules' tests. Its login ticket is `ticket-<profile_id>`.
    pub(crate) fn fake_login(&self, profile_id: i32, address: IpAddr) {
        self.fake_login_via(profile_id, address, address);
    }

    /// [`Self::fake_login`] whose NAS login came from `nas`, another address
    /// than its GPCM connection's (`gpcm`).
    pub(crate) fn fake_login_via(&self, profile_id: i32, gpcm: IpAddr, nas: IpAddr) {
        let session = Session::new(
            0,
            gpcm,
            nas,
            Arc::new(Notify::new()),
            mpsc::unbounded_channel().0,
            format!("ticket-{profile_id}"),
        );
        self.sessions.lock().unwrap().insert(profile_id, session);
    }

    /// The `\status\` of `profile_id`'s fake login: DWC's `status`.
    pub(crate) fn fake_status(&self, profile_id: i32, status: u8) {
        let set = self.pairings.set_of(profile_id);
        if let Some(session) = self.sessions.lock().unwrap().get_mut(&profile_id) {
            session.set_dwc_status(Some(status), "", set);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay_store::tests::profile;

    #[tokio::test]
    async fn presence_tells_who_is_logged_in() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy_with(sqlx::postgres::PgConnectOptions::new());
        let gpcm = Gpcm::new(pool, Arc::default(), Arc::default());
        let mut session = Session::new(
            1,
            IpAddr::from([10, 0, 0, 1]),
            IpAddr::from([10, 0, 0, 1]),
            Arc::new(Notify::new()),
            mpsc::unbounded_channel().0,
            String::new(),
        );
        session.add_friend(1_000_000_001);
        session.mutual.insert(1_000_000_001);
        session.set_dwc_status(Some(2), "", None);
        let status_since = session.status_since;
        gpcm.sessions.lock().unwrap().insert(1_000_000_000, session);

        let presence = gpcm.presence();
        let online = &presence[&1_000_000_000];
        assert_eq!(online.status, Some(2));
        assert_eq!(online.status_since, status_since);
        assert_eq!((online.friend_requests, online.mutual_friends), (1, 1));
        assert!(!presence.contains_key(&1_000_000_001));
        assert_eq!(
            gpcm.logged_in_from(1_000_000_000),
            Some(IpAddr::from([10, 0, 0, 1]))
        );
        assert_eq!(gpcm.logged_in_from(1_000_000_001), None);
    }

    /// A start of the server.
    async fn start(pool: &PgPool) -> Gpcm {
        let run = Run::begin(pool).await.unwrap();
        Gpcm::new(pool.clone(), Arc::default(), Arc::default()).keeping(run)
    }

    /// `profile_id` logs in to `gpcm` with `login_ticket`, its DWC status
    /// then `status`.
    fn log_in(gpcm: &Gpcm, profile_id: i32, login_ticket: &str, status: u8) {
        let mut session = Session::new(
            1,
            IpAddr::from([10, 0, 0, 1]),
            IpAddr::from([10, 0, 0, 2]),
            Arc::new(Notify::new()),
            mpsc::unbounded_channel().0,
            login_ticket.to_owned(),
        );
        session.set_dwc_status(Some(status), "", None);
        gpcm.changed(profile_id, &session);
        gpcm.sessions.lock().unwrap().insert(profile_id, session);
    }

    #[sqlx::test]
    async fn the_next_start_knows_the_logins_until_they_do_not_come_back(pool: PgPool) {
        let playing = profile(&pool, 1, "Anosch").await;
        let online = profile(&pool, 2, "Sam").await;
        let before = start(&pool).await;
        log_in(&before, playing, "anosch's", 2);
        log_in(&before, online, "sam's", 1);
        before.flush().await;

        let after = start(&pool).await;
        assert_eq!(after.take_over().await.unwrap(), 2);
        assert_eq!(after.take_over().await.unwrap(), 0, "once");
        // Their games' reports and replays count, by the ticket and the
        // addresses.
        assert!(after.logged_in_with(playing, "anosch's"));
        assert!(after.any_login_with("sam's"));
        assert!(!after.logged_in_with(online, "anosch's"));
        let addresses = after.login_addresses(playing).unwrap();
        assert!(addresses.contains(IpAddr::from([10, 0, 0, 2])));
        // Online are only those who play: the others may be gone.
        let presence = after.presence();
        assert_eq!(presence.keys().copied().collect::<Vec<_>>(), [playing]);

        after.end_away().await;
        assert!(after.presence().is_empty());
        assert!(!after.any_login_with("anosch's"));
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM logins")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 0);
    }

    /// Two servers share the database: the game came back to the other one.
    #[sqlx::test]
    async fn a_login_back_at_another_server_goes_on(pool: PgPool) {
        let profile_id = profile(&pool, 1, "Anosch").await;
        let before = start(&pool).await;
        log_in(&before, profile_id, "anosch's", 2);
        before.flush().await;
        let after = start(&pool).await;
        assert_eq!(after.take_over().await.unwrap(), 1);

        let other = crate::runs::tests::other(&pool, "another-server", 0).await;
        let other = Gpcm::new(pool.clone(), Arc::default(), Arc::default()).keeping(other);
        log_in(&other, profile_id, "anosch's", 2);
        other.flush().await;
        after.end_away().await;
        assert!(!after.any_login_with("anosch's"), "not here");
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM logins")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 1);
        // A server that runs keeps its logins.
        assert_eq!(after.take_over().await.unwrap(), 0);
    }

    #[sqlx::test]
    async fn a_login_is_written_as_it_is_last(pool: PgPool) {
        let profile_id = profile(&pool, 1, "Anosch").await;
        let gpcm = start(&pool).await;
        log_in(&gpcm, profile_id, "first", 1);
        log_in(&gpcm, profile_id, "second", 2);
        // The first's end, which comes late, is not the second's.
        let (_, recorder) = gpcm.kept.as_ref().unwrap();
        gpcm.flush().await;
        recorder.send(Record::Over {
            profile_id,
            ticket: ticket("first"),
        });
        gpcm.flush().await;
        let stored = logins::of_ticket(&pool, profile_id, &ticket("second"))
            .await
            .unwrap()
            .unwrap();
        let session = gpcm.sessions.lock().unwrap()[&profile_id].stored(profile_id);
        assert_eq!(stored.dwc_status, Some(2));
        assert_eq!(
            (stored.ticket, stored.address, stored.nas_address),
            (session.ticket, session.address, session.nas_address)
        );
        assert!(
            logins::of_ticket(&pool, profile_id, &ticket("first"))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_match_keeps_whom_its_matchmaking_was_with() {
        let mut session = Session::new(
            1,
            IpAddr::from([10, 0, 0, 1]),
            IpAddr::from([10, 0, 0, 1]),
            Arc::new(Notify::new()),
            mpsc::unbounded_channel().0,
            String::new(),
        );
        let mut seen = vec![];
        // The set that keeps the game at each status, if one does.
        for (status, statstring, set) in [
            (1, "", None),
            (3, "", None),
            (2, "", None),
            (1, "", None),
            (2, "", None),
            (5, "", None),
            (2, "", None),
            (6, "/SCM/2/SCN/1/VER/3", None),
            (6, "/SCM/2/SCN/2/VER/3", None),
            (1, "", None),
            // A set's search, its match, and its results after it ended.
            (3, "", Some(7)),
            (2, "", Some(7)),
            (2, "", None),
            (1, "", None),
        ] {
            session.set_dwc_status(Some(status), statstring, set);
            seen.push((session.matchmaking, session.room_players));
        }
        use Matchmaking::{Anybody, Friends, Set};
        assert_eq!(
            seen,
            [
                (None, None),
                (Some(Anybody), None),
                (Some(Anybody), None),
                (None, None),
                (None, None),
                (Some(Friends), None),
                (Some(Friends), None),
                (Some(Friends), Some(1)),
                (Some(Friends), Some(2)),
                (None, None),
                (Some(Set(7)), None),
                (Some(Set(7)), None),
                (Some(Set(7)), None),
                (None, None),
            ]
        );
        assert_eq!(room_players("/SCM/4/SCN/x/VER/3"), None);
        assert_eq!(room_players(""), None);
    }

    #[tokio::test]
    async fn a_sets_search_is_not_ranked() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy_with(sqlx::postgres::PgConnectOptions::new());
        let pairings = Arc::<Pairings>::default();
        let gpcm = Gpcm::new(pool, Arc::default(), Arc::default()).with_pairings(pairings.clone());
        let matchmaking = |profile_id| gpcm.presence()[&profile_id].matchmaking;
        let (kept, searched_first, ranked) = (1_000_000_000, 1_000_000_001, 1_000_000_002);
        for profile_id in [kept, searched_first, ranked] {
            gpcm.fake_login(profile_id, IpAddr::from([10, 0, 0, 1]));
        }

        // Kept for set 7 before it searches: the search and the match are
        // the set's.
        pairings.ready_one_on_one(7, 0, kept, "R4QE");
        gpcm.fake_status(kept, 3);
        assert_eq!(matchmaking(kept), Some(Matchmaking::Set(7)));
        gpcm.fake_status(kept, 2);
        pairings.end(7);
        assert_eq!(matchmaking(kept), Some(Matchmaking::Set(7)));

        // Searching before its first ready: the ready says whose it is.
        gpcm.fake_status(searched_first, 3);
        assert_eq!(matchmaking(searched_first), Some(Matchmaking::Anybody));
        gpcm.plays_set(searched_first, 8);
        assert_eq!(matchmaking(searched_first), Some(Matchmaking::Set(8)));
        gpcm.fake_status(searched_first, 2);
        assert_eq!(matchmaking(searched_first), Some(Matchmaking::Set(8)));

        // RANKED, kept by no set.
        gpcm.fake_status(ranked, 3);
        gpcm.fake_status(ranked, 2);
        assert_eq!(matchmaking(ranked), Some(Matchmaking::Anybody));
        // A ready in the menus changes nothing.
        gpcm.fake_status(kept, 1);
        gpcm.plays_set(kept, 9);
        assert_eq!(matchmaking(kept), None);
    }

    #[test]
    fn friend_requests_are_kept_once_up_to_the_roster_size() {
        let mut session = Session::new(
            1,
            IpAddr::from([10, 0, 0, 1]),
            IpAddr::from([10, 0, 0, 1]),
            Arc::new(Notify::new()),
            mpsc::unbounded_channel().0,
            String::new(),
        );
        assert!(session.add_friend(1_000_000_001));
        assert!(!session.add_friend(1_000_000_001));
        for friend in 1..MAX_FRIENDS as i32 {
            assert!(session.add_friend(friend));
        }
        assert!(!session.add_friend(2_000_000_000));
        assert_eq!(session.friends.len(), MAX_FRIENDS);
    }

    #[test]
    fn a_status_keeps_its_time_until_it_changes() {
        let mut session = Session::new(
            1,
            IpAddr::from([10, 0, 0, 1]),
            IpAddr::from([10, 0, 0, 1]),
            Arc::new(Notify::new()),
            mpsc::unbounded_channel().0,
            String::new(),
        );
        assert_eq!(session.status_since, None);
        session.set_dwc_status(Some(2), "", None);
        let playing = OffsetDateTime::UNIX_EPOCH;
        session.status_since = Some(playing);
        session.set_dwc_status(Some(2), "", None);
        assert_eq!(session.status_since, Some(playing));
        session.set_dwc_status(Some(1), "", None);
        assert!(session.status_since > Some(playing));
        assert_eq!(session.dwc_status, Some(1));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn logins_are_probed_when_idle() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (stream, _) = listener.accept().await.unwrap();
        keep_alive(&stream).unwrap();

        let socket = SockRef::from(&stream);
        assert!(socket.keepalive().unwrap());
        assert_eq!(socket.tcp_keepalive_time().unwrap(), KEEPALIVE_IDLE);
        assert_eq!(socket.tcp_keepalive_interval().unwrap(), KEEPALIVE_INTERVAL);
        assert_eq!(socket.tcp_keepalive_retries().unwrap(), KEEPALIVE_PROBES);
        assert_eq!(
            socket.tcp_user_timeout().unwrap(),
            Some(Duration::from_secs(90))
        );
    }

    #[test]
    fn proofs_follow_gamespy() {
        // printf '%s' ABCDEFGH | md5sum
        assert_eq!(md5_hex("ABCDEFGH"), "4783e784b4fa2fba9e4d6502dbc64f8f");
        // p=4783e784b4fa2fba9e4d6502dbc64f8f; printf '%s' "$p$(printf '%48s')NDStokenclientserver$p" | md5sum
        assert_eq!(
            proof("ABCDEFGH", "NDStoken", "client", "server"),
            "6f6368922e17ce1b214fe6f2063f7958"
        );
    }
}
