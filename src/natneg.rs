//! NAT negotiation (`natneg1/2/3.gs.nintendowifi.net`, UDP 27901): tells two
//! games that want to play their public addresses, so they can open their
//! routers to each other (docs/login.md). `P/src/RVL_SDK/gamespy/natneg/
//! natneg.c` is the client, protocol version 3. Two games that will not
//! reach each other get the relay's address instead (src/relay.rs).

use std::{
    collections::HashMap,
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use time::OffsetDateTime;
use tokio::net::UdpSocket;
use tracing::{debug, info, trace, warn};

use crate::{
    activity::Activity,
    gpcm::Gpcm,
    master::Master,
    pairing::Pairings,
    relay::{self, Mode, Reason, Relays, Taken},
    relay_store::{Record, Recorder, Stored},
};

/// Every packet starts with this, then the version, the type and the cookie
/// the two games share (big-endian).
const MAGIC: [u8; 6] = [0xFD, 0xFC, 0x1E, 0x66, 0x6A, 0xB2];
const HEADER_LEN: usize = 12;
/// Packet types (`nninternal.h`).
const INIT: u8 = 0x00;
const INIT_ACK: u8 = 0x01;
const CONNECT: u8 = 0x05;
const CONNECT_ACK: u8 = 0x06;
/// The games' pings to each other, which the relay passes on.
const CONNECT_PING: u8 = 0x07;
const REPORT: u8 = 0x0D;
const REPORT_ACK: u8 = 0x0E;
/// An INIT's port: the game's own socket, or one of the three of the
/// negotiation socket.
const GAME_PORT: u8 = 0;
/// A CONNECT is sent again this often until its game acks it.
const CONNECT_RETRY: Duration = Duration::from_millis(500);
const CONNECT_TRIES: u32 = 20;
/// A negotiation older than this is over.
const SESSION_TTL: Duration = Duration::from_secs(30);
/// Negotiations kept at most.
const MAX_SESSIONS: usize = 4096;
/// Two IPs whose games failed to reach each other get the relay for this long.
pub(crate) const FAILED_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// Such pairs kept at most.
const MAX_FAILED: usize = 4096;
/// A game that failed to reach this many others within [`FAILED_FOR`] gets
/// the relay to everyone in a set of three or four computers. Two failures
/// also happen to players who reach nearly everybody.
const SEVERAL: usize = 3;
/// How often the relay looks for matches that are over.
const RELAY_SWEEP: Duration = Duration::from_secs(10);
/// A pair port that failed to receive waits this long before it tries again.
const RELAY_RETRY: Duration = Duration::from_millis(10);

/// The negotiations under way, by cookie.
#[derive(Default)]
pub struct Natneg {
    sessions: Mutex<HashMap<u32, Session>>,
    activity: Arc<Activity>,
    /// Its sessions tell where each game socket's heartbeats come from, and
    /// the profile that plays there.
    master: Arc<Master>,
    /// Its logins tell the profile at a game's IP when no heartbeats do.
    gpcm: Option<Arc<Gpcm>>,
    /// The sets' games: which negotiations are of a set of three or four.
    pairings: Arc<Pairings>,
    relays: Option<Relays>,
    /// The pairs of IPs whose games failed without the relay, and when.
    failed: Mutex<HashMap<(IpAddr, IpAddr), OffsetDateTime>>,
    /// Keeps those for the server's next run.
    recorder: Option<Recorder>,
}

struct Session {
    version: u8,
    started: Instant,
    /// The two games, by their client index (0 and 1).
    clients: HashMap<u8, Client>,
    /// Whether the CONNECTs went out.
    connecting: bool,
    /// Whether they named the relay.
    relayed: bool,
}

#[derive(Default)]
struct Client {
    /// Where its negotiation socket's INITs come from: CONNECTs go there.
    negotiate: Option<SocketAddr>,
    /// Where its game socket's INIT comes from: the other game pings it.
    game: Option<SocketAddr>,
    /// The game socket's own address, as the negotiation socket's INITs
    /// carry it.
    local: Option<SocketAddrV4>,
    acked: bool,
}

impl Client {
    fn mapped(&self) -> bool {
        self.negotiate.is_some() && self.game.is_some()
    }
}

/// Whether a game socket's public port stays the same for every address
/// it sends to, as far as the master server can tell.
enum Mapping {
    /// No heartbeats from that socket.
    Unknown,
    /// Its heartbeats come from the same port.
    Kept,
    /// They come from this other port: the router gives each address its
    /// own port, so the other game's pings would not arrive.
    Changes(SocketAddr),
}

impl fmt::Display for Mapping {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Mapping::Unknown => f.write_str("no heartbeats"),
            Mapping::Kept => f.write_str("same port as its heartbeats"),
            Mapping::Changes(heard) => write!(f, "heartbeats from {heard}: new port per address"),
        }
    }
}

impl Natneg {
    /// With a `recorder`, the relayed matches go to the database, and the
    /// pairs that failed without the relay.
    pub fn new(
        activity: Arc<Activity>,
        master: Arc<Master>,
        gpcm: Option<Arc<Gpcm>>,
        pairings: Arc<Pairings>,
        relay: Option<relay::Config>,
        recorder: Option<Recorder>,
    ) -> Self {
        Self {
            sessions: Mutex::default(),
            activity,
            master,
            gpcm,
            pairings,
            relays: relay.map(|config| Relays::new(config, recorder.clone())),
            failed: Mutex::default(),
            recorder,
        }
    }

    /// Remembers the pairs of IPs that `failed` without the relay before the
    /// server restarted, and when.
    pub fn recall(&self, failed: Vec<((IpAddr, IpAddr), OffsetDateTime)>) {
        if !failed.is_empty() {
            info!(target: "natneg", pairs = failed.len(), "failures without the relay recalled");
        }
        let mut known = self.failed.lock().unwrap();
        for ((first, second), at) in failed.into_iter().take(MAX_FAILED) {
            known.entry(pair(first, second)).or_insert(at);
        }
    }

    /// Goes on with the `matches` the server relayed before it restarted.
    pub fn relay_on(&self, matches: Vec<Stored>) {
        if let Some(relays) = &self.relays
            && !matches.is_empty()
        {
            let (all, restored) = (matches.len(), relays.restore(matches));
            info!(target: "natneg", matches = all, restored, "relayed matches taken over");
        }
    }

    pub async fn serve(self: Arc<Self>, socket: UdpSocket) -> std::io::Result<()> {
        let socket = Arc::new(socket);
        if let Some(relays) = &self.relays {
            for &port in &relays.config.ports {
                let pair = UdpSocket::bind(("0.0.0.0", port)).await.map_err(|error| {
                    std::io::Error::new(error.kind(), format!("relay port {port}: {error}"))
                })?;
                tokio::spawn(self.clone().serve_pair_port(pair, port));
            }
            let natneg = self.clone();
            tokio::spawn(async move {
                let mut sweep = tokio::time::interval(RELAY_SWEEP);
                loop {
                    sweep.tick().await;
                    if let Some(relays) = &natneg.relays {
                        relays.end_idle();
                    }
                }
            });
        }
        // Relayed matches send packets of any size up to a datagram.
        let mut packet = vec![0; 2048];
        loop {
            let (len, peer) = socket.recv_from(&mut packet).await?;
            let packet = &packet[..len];
            if let Some(to) = self.relayed_to(packet, peer) {
                trace!(target: "raw::relay", %peer, %to, len, "relayed");
                if let Err(error) = socket.send_to(packet, to).await {
                    debug!(target: "natneg", %to, %error, "relay failed");
                }
                continue;
            }
            trace!(target: "raw::natneg", %peer, ?packet, "packet");
            for (to, reply) in self.answer(packet, peer) {
                trace!(target: "raw::natneg", %to, ?reply, "reply");
                if let Err(error) = socket.send_to(&reply, to).await {
                    debug!(target: "natneg", %to, %error, "reply failed");
                }
            }
            if let Some(cookie) = self.ready(packet) {
                tokio::spawn(self.clone().connect(socket.clone(), cookie));
            }
        }
    }

    /// Where the relay sends a packet from `peer`: to the other game, when
    /// `peer` is a relayed game and the packet is not for NAT negotiation
    /// itself, apart from the games' pings.
    fn relayed_to(&self, packet: &[u8], peer: SocketAddr) -> Option<SocketAddr> {
        let relays = self.relays.as_ref()?;
        match parse(packet) {
            Some((_, CONNECT_PING, cookie, _)) => {
                relays.destination(peer, packet.len()).or_else(|| {
                    relays
                        .moved(cookie, peer)
                        .then(|| relays.destination(peer, packet.len()))
                        .flatten()
                })
            }
            Some(_) => None,
            None => relays.destination(peer, packet.len()),
        }
    }

    /// The relay's pair port `port`: passes each packet of its match on.
    async fn serve_pair_port(self: Arc<Self>, socket: UdpSocket, port: u16) {
        let mut packet = vec![0; 2048];
        loop {
            let (len, peer) = match socket.recv_from(&mut packet).await {
                Ok(received) => received,
                Err(error) => {
                    debug!(target: "natneg", port, %error, "relay port failed to receive");
                    tokio::time::sleep(RELAY_RETRY).await;
                    continue;
                }
            };
            let packet = &packet[..len];
            if let Some(to) = self.pair_relayed_to(port, packet, peer) {
                trace!(target: "raw::relay", port, %peer, %to, len, "relayed");
                if let Err(error) = socket.send_to(packet, to).await {
                    debug!(target: "natneg", port, %to, %error, "relay failed");
                }
            }
        }
    }

    /// Where the relay sends a packet from `peer` to its pair port `port`:
    /// to the other game of that port's match. Of NAT negotiation's own
    /// packets only the games' pings go on.
    fn pair_relayed_to(&self, port: u16, packet: &[u8], peer: SocketAddr) -> Option<SocketAddr> {
        let relays = self.relays.as_ref()?;
        let ping = match parse(packet) {
            Some((_, CONNECT_PING, cookie, _)) => Some(cookie),
            Some(_) => return None,
            None => None,
        };
        relays.pair_destination(port, peer, ping, packet.len())
    }

    /// The replies to a packet from `peer`, and where they go.
    fn answer(&self, packet: &[u8], peer: SocketAddr) -> Vec<(SocketAddr, Vec<u8>)> {
        let Some((version, kind, cookie, body)) = parse(packet) else {
            debug!(target: "natneg", %peer, "not a NAT negotiation packet");
            return Vec::new();
        };
        match kind {
            INIT => self.init(version, cookie, body, peer),
            CONNECT_ACK => {
                let index = body.get(1).copied();
                let mut sessions = self.sessions.lock().unwrap();
                if let Some(client) =
                    index.and_then(|index| sessions.get_mut(&cookie)?.clients.get_mut(&index))
                {
                    client.acked = true;
                }
                Vec::new()
            }
            REPORT => {
                // The game's result: 1 when the two reached each other.
                let (index, result) = (body.get(1), body.get(2));
                let relayed = self.reported(cookie, result.copied());
                info!(target: "natneg", cookie = format!("{cookie:08x}"), %peer, ?index, ?result, relayed, "report");
                self.activity
                    .report(cookie, index.copied(), result.copied());
                let mut reply = header(version, REPORT_ACK, cookie);
                let mut echo = [0; 9];
                let len = body.len().min(echo.len());
                echo[..len].copy_from_slice(&body[..len]);
                echo[2] = 0;
                reply.extend_from_slice(&echo);
                vec![(peer, reply)]
            }
            kind => {
                debug!(target: "natneg", %peer, kind, "not implemented yet");
                Vec::new()
            }
        }
    }

    /// `INIT`: one of a game's sockets, with its port type, its client
    /// index, whether it negotiates for its game socket, and its local
    /// address. Each gets an `INIT_ACK`.
    fn init(
        &self,
        version: u8,
        cookie: u32,
        body: &[u8],
        peer: SocketAddr,
    ) -> Vec<(SocketAddr, Vec<u8>)> {
        let (Some(&port_type), Some(&index), Some(&use_game_port)) =
            (body.first(), body.get(1), body.get(2))
        else {
            return Vec::new();
        };
        if port_type > 3 || index > 1 {
            debug!(target: "natneg", %peer, port_type, index, "bad init");
            return Vec::new();
        }
        let mut sessions = self.sessions.lock().unwrap();
        let now = Instant::now();
        if sessions.len() >= MAX_SESSIONS && !sessions.contains_key(&cookie) {
            sessions.retain(|_, session| now.duration_since(session.started) < SESSION_TTL);
            if sessions.len() >= MAX_SESSIONS {
                return Vec::new();
            }
        }
        let session = sessions.entry(cookie).or_insert_with(|| {
            debug!(target: "natneg", cookie = format!("{cookie:08x}"), "negotiation");
            Session {
                version,
                started: now,
                clients: HashMap::new(),
                connecting: false,
                relayed: false,
            }
        });
        let client = session.clients.entry(index).or_default();
        if port_type != GAME_PORT {
            client.negotiate = Some(peer);
            if use_game_port != 0
                && let Some(&[a, b, c, d, high, low]) = body.get(3..9)
                && (high, low) != (0, 0)
            {
                client.local = Some(SocketAddrV4::new(
                    Ipv4Addr::new(a, b, c, d),
                    u16::from_be_bytes([high, low]),
                ));
            }
        }
        if use_game_port == 0 || port_type == GAME_PORT {
            client.game = Some(peer);
        }
        self.activity.negotiation(cookie, client.game);

        let mut ack = header(version, INIT_ACK, cookie);
        ack.extend_from_slice(&[port_type, index, 0xFF, 0xFF, 0x6D, 0x16, 0xB5, 0x7D, 0xEA]);
        vec![(peer, ack)]
    }

    /// The cookie of a negotiation whose two games are both known now, once.
    fn ready(&self, packet: &[u8]) -> Option<u32> {
        let (_, INIT, cookie, _) = parse(packet)? else {
            return None;
        };
        let mut sessions = self.sessions.lock().unwrap();
        let session = sessions.get_mut(&cookie)?;
        let both = session.clients.len() == 2 && session.clients.values().all(Client::mapped);
        if !both || session.connecting {
            return None;
        }
        session.connecting = true;
        Some(cookie)
    }

    /// Sends each game of the negotiation a `CONNECT` with the other's game
    /// address, or the relay's, again until it acks.
    async fn connect(self: Arc<Self>, socket: Arc<UdpSocket>, cookie: u32) {
        let relay = self.relay_for(cookie).await;
        self.activity.connected(cookie, relay.is_some());
        for _ in 0..CONNECT_TRIES {
            let packets = {
                let sessions = self.sessions.lock().unwrap();
                let Some(session) = sessions.get(&cookie) else {
                    return;
                };
                connects(session, cookie, relay)
            };
            if packets.is_empty() {
                return;
            }
            for (to, packet) in packets {
                trace!(target: "raw::natneg", %to, ?packet, "connect");
                let _ = socket.send_to(&packet, to).await;
            }
            tokio::time::sleep(CONNECT_RETRY).await;
        }
        debug!(target: "natneg", cookie = format!("{cookie:08x}"), "connect not acked");
    }

    /// The relay's address for the negotiation `cookie`, if the relay takes
    /// it: always, or when the two failed without it before, or when one's
    /// router gives a new port per address, or when one of them failed with
    /// several others and the two play a set of three or four computers.
    /// Logs the two games either way.
    async fn relay_for(&self, cookie: u32) -> Option<SocketAddrV4> {
        let games = {
            let sessions = self.sessions.lock().unwrap();
            let session = sessions.get(&cookie)?;
            [0, 1].map(|index| {
                let client = session.clients.get(&index)?;
                Some((client.game?, client.local))
            })
        };
        let [Some((first, first_local)), Some((second, second_local))] = games else {
            return None;
        };
        let mappings = [
            self.mapping(first, first_local),
            self.mapping(second, second_local),
        ];
        let profiles = [
            self.profile(first, &mappings[0]),
            self.profile(second, &mappings[1]),
        ];
        let reason = match &self.relays {
            None => None,
            Some(relays) if relays.config.mode == Mode::Always => Some(Reason::Always),
            Some(_) if self.failed_before(first.ip(), second.ip()) => Some(Reason::FailedBefore),
            Some(_)
                if mappings
                    .iter()
                    .any(|mapping| matches!(mapping, Mapping::Changes(_))) =>
            {
                Some(Reason::NewPort)
            }
            Some(relays) if self.would_fail_a_set(relays, [first.ip(), second.ip()], profiles) => {
                Some(Reason::FailedWithSeveral)
            }
            Some(_) => None,
        };
        let cookie_text = format!("{cookie:08x}");
        info!(
            target: "natneg",
            cookie = cookie_text,
            %first,
            first_nat = %mappings[0],
            %second,
            second_nat = %mappings[1],
            relay = reason.map_or("no", Reason::text),
            "connect"
        );
        let relays = self.relays.as_ref()?;
        let reason = reason?;
        let address = relays.address().await?;
        let taken = Taken { reason, profiles };
        let Ok(port) = relays.open(cookie, [first, second], taken) else {
            warn!(target: "natneg", cookie = cookie_text, max = relays.config.capacity(), "relay full: the games try without it");
            return None;
        };
        if let Some(session) = self.sessions.lock().unwrap().get_mut(&cookie) {
            session.relayed = true;
        }
        Some(SocketAddrV4::new(address, port))
    }

    /// Whether the game socket at `game`, whose own address is `local`, sends
    /// its heartbeats from the same public port.
    fn mapping(&self, game: SocketAddr, local: Option<SocketAddrV4>) -> Mapping {
        let Some(local) = local else {
            return Mapping::Unknown;
        };
        match self.master.heard_at(game.ip(), local) {
            None => Mapping::Unknown,
            Some(heard) if heard == game => Mapping::Kept,
            Some(heard) => Mapping::Changes(heard),
        }
    }

    /// The profile that plays at the game socket `game`: the one its
    /// master-server session names (`dwc_pid`, from where its heartbeats
    /// come), else the only GPCM login from its IP.
    fn profile(&self, game: SocketAddr, mapping: &Mapping) -> Option<i32> {
        let heartbeats = match mapping {
            Mapping::Changes(heard) => *heard,
            Mapping::Kept | Mapping::Unknown => game,
        };
        self.master
            .session(heartbeats)
            .and_then(|session| session.field("dwc_pid")?.parse().ok())
            .filter(|&profile_id: &i32| profile_id > 0)
            .or_else(|| match self.gpcm.as_ref()?.logged_in_at(game.ip())[..] {
                [profile_id] => Some(profile_id),
                _ => None,
            })
    }

    /// A game's report on the negotiation `cookie`: a failure without the
    /// relay gives the two IPs the relay next time. Whether it was relayed.
    fn reported(&self, cookie: u32, result: Option<u8>) -> bool {
        let sessions = self.sessions.lock().unwrap();
        let Some(session) = sessions.get(&cookie) else {
            return false;
        };
        if result != Some(1) && session.connecting {
            let game = |index| session.clients.get(&index).and_then(|client| client.game);
            if session.relayed {
                warn!(target: "natneg", cookie = format!("{cookie:08x}"), "failed although relayed");
            } else if self.relays.is_some()
                && let (Some(first), Some(second)) = (game(0), game(1))
            {
                self.remember_failure(first.ip(), second.ip());
            }
        }
        session.relayed
    }

    fn remember_failure(&self, first: IpAddr, second: IpAddr) {
        let now = OffsetDateTime::now_utc();
        let mut failed = self.failed.lock().unwrap();
        let pair = pair(first, second);
        if failed.len() >= MAX_FAILED && !failed.contains_key(&pair) {
            failed.retain(|_, at| now - *at < FAILED_FOR);
            if failed.len() >= MAX_FAILED {
                return;
            }
        }
        if failed.insert(pair, now).is_none() {
            info!(target: "natneg", %first, %second, "failed without the relay: relayed next time");
        }
        if let Some(recorder) = &self.recorder {
            recorder.send(Record::Failed { ips: pair, at: now });
        }
    }

    fn failed_before(&self, first: IpAddr, second: IpAddr) -> bool {
        self.failed
            .lock()
            .unwrap()
            .get(&pair(first, second))
            .is_some_and(|at| OffsetDateTime::now_utc() - *at < FAILED_FOR)
    }

    /// How many other IPs `ip`'s games failed to reach without the relay
    /// lately.
    fn failed_with(&self, ip: IpAddr) -> usize {
        let now = OffsetDateTime::now_utc();
        self.failed
            .lock()
            .unwrap()
            .iter()
            .filter(|((first, second), at)| {
                (*first == ip) != (*second == ip) && now - **at < FAILED_FOR
            })
            .count()
    }

    /// Whether the games at `ips`, of `profiles`, get the relay because one
    /// of them failed with [`SEVERAL`] others: only in a set of three or four
    /// computers, where each must reach every other and one pair that fails
    /// ends it for all. Two players alone try without it, as ever. So do two
    /// computers at one IP, whatever others' routers do. And on the shared
    /// port a second relayed pair of the set would end the first.
    fn would_fail_a_set(
        &self,
        relays: &Relays,
        ips: [IpAddr; 2],
        profiles: [Option<i32>; 2],
    ) -> bool {
        let [Some(first), Some(second)] = profiles else {
            return false;
        };
        !relays.config.ports.is_empty()
            && ips[0] != ips[1]
            && self
                .pairings
                .games_with([first, second])
                .is_some_and(|games| games > 2)
            && ips.iter().any(|&ip| self.failed_with(ip) >= SEVERAL)
    }
}

/// Two IPs in either order, as one key.
fn pair(first: IpAddr, second: IpAddr) -> (IpAddr, IpAddr) {
    (first.min(second), first.max(second))
}

/// The `CONNECT`s still unacked: to a game's negotiation socket, the other
/// game's public address, or the relay's (IP and port, big-endian), "got
/// your data" and "finished" (no error).
fn connects(
    session: &Session,
    cookie: u32,
    relay: Option<SocketAddrV4>,
) -> Vec<(SocketAddr, Vec<u8>)> {
    let (Some(first), Some(second)) = (session.clients.get(&0), session.clients.get(&1)) else {
        return Vec::new();
    };
    [(first, second), (second, first)]
        .into_iter()
        .filter(|(to, _)| !to.acked)
        .filter_map(|(to, other)| {
            let (Some(to), Some(SocketAddr::V4(other))) = (to.negotiate, other.game) else {
                return None;
            };
            let other = relay.unwrap_or(other);
            let mut packet = header(session.version, CONNECT, cookie);
            packet.extend_from_slice(&other.ip().octets());
            packet.extend_from_slice(&other.port().to_be_bytes());
            packet.extend_from_slice(&[0x42, 0]);
            Some((to, packet))
        })
        .collect()
}

/// A packet's version, type, cookie and body.
fn parse(packet: &[u8]) -> Option<(u8, u8, u32, &[u8])> {
    if packet.len() < HEADER_LEN || packet[..6] != MAGIC {
        return None;
    }
    let cookie = u32::from_be_bytes(packet[8..12].try_into().ok()?);
    Some((packet[6], packet[7], cookie, &packet[HEADER_LEN..]))
}

fn header(version: u8, kind: u8, cookie: u32) -> Vec<u8> {
    let mut packet = MAGIC.to_vec();
    packet.extend_from_slice(&[version, kind]);
    packet.extend_from_slice(&cookie.to_be_bytes());
    packet
}

/// A local address as an `INIT` carries it, for the tests.
#[cfg(test)]
fn local(address: std::net::SocketAddrV4) -> [u8; 6] {
    let mut local = [0; 6];
    local[..4].copy_from_slice(&address.ip().octets());
    local[4..].copy_from_slice(&address.port().to_be_bytes());
    local
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddrV4};

    use super::*;

    const COOKIE: u32 = 0x1234_5678;

    fn init(port_type: u8, index: u8) -> Vec<u8> {
        init_for(COOKIE, port_type, index)
    }

    fn init_for(cookie: u32, port_type: u8, index: u8) -> Vec<u8> {
        let mut packet = header(3, INIT, cookie);
        packet.extend_from_slice(&[port_type, index, 1]);
        packet.extend_from_slice(&local(SocketAddrV4::new(
            Ipv4Addr::new(192, 168, 1, 131),
            51021,
        )));
        packet.extend_from_slice(b"mschargedwii\0");
        packet
    }

    fn address(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn inits_are_acked_with_their_port_type() {
        let natneg = Natneg::default();
        let replies = natneg.answer(&init(2, 1), address("203.0.113.7:40000"));
        let [(to, ack)] = &replies[..] else {
            panic!("one ack");
        };
        assert_eq!(*to, address("203.0.113.7:40000"));
        assert_eq!(ack[..12], header(3, INIT_ACK, COOKIE)[..]);
        assert_eq!(ack[12..14], [2, 1]);
        assert_eq!(ack.len(), 21);
    }

    #[test]
    fn the_two_games_get_each_others_game_address() {
        let natneg = Natneg::default();
        // Each game: its game socket, then its negotiation socket's three.
        for (index, game, negotiate) in [
            (0, "203.0.113.7:51021", "203.0.113.7:40000"),
            (1, "198.51.100.9:52000", "198.51.100.9:41000"),
        ] {
            assert_eq!(natneg.ready(&init(0, index)), None);
            natneg.answer(&init(0, index), address(game));
            for port_type in 1..=3 {
                natneg.answer(&init(port_type, index), address(negotiate));
            }
        }
        assert_eq!(natneg.ready(&init(1, 1)), Some(COOKIE));
        assert_eq!(natneg.ready(&init(1, 1)), None, "only once");

        let sessions = natneg.sessions.lock().unwrap();
        let packets = connects(&sessions[&COOKIE], COOKIE, None);
        assert_eq!(packets.len(), 2);
        let (to, connect) = &packets[0];
        assert_eq!(*to, address("203.0.113.7:40000"));
        assert_eq!(connect[7], CONNECT);
        // 198.51.100.9:52000, got your data, no error.
        assert_eq!(connect[12..], [198, 51, 100, 9, 0xCB, 0x20, 0x42, 0]);
        assert_eq!(packets[1].0, address("198.51.100.9:41000"));
    }

    #[test]
    fn reports_are_acked() {
        let natneg = Natneg::default();
        let mut report = header(3, REPORT, COOKIE);
        report.extend_from_slice(&[1, 0, 1, 2, 0, 0, 0, 1, 0, 0, 0]);
        report.extend_from_slice(&[0; 50]);
        let replies = natneg.answer(&report, address("203.0.113.7:40000"));
        let [(_, ack)] = &replies[..] else {
            panic!("one ack");
        };
        assert_eq!(ack[7], REPORT_ACK);
        assert_eq!(ack[12..], [1, 0, 0, 2, 0, 0, 0, 1, 0]);
    }

    #[test]
    fn other_packets_get_nothing() {
        let natneg = Natneg::default();
        for packet in [&b""[..], b"\xFD\xFC\x1E\x66\x6A", b"0123456789ab"] {
            assert!(
                natneg
                    .answer(packet, address("203.0.113.7:40000"))
                    .is_empty()
            );
        }
    }

    fn natneg(mode: Option<Mode>) -> Natneg {
        natneg_at(mode, "192.0.2.1", Vec::new())
    }

    fn natneg_at(mode: Option<Mode>, address: &str, ports: Vec<u16>) -> Natneg {
        Natneg::new(
            Arc::default(),
            Arc::default(),
            None,
            Arc::default(),
            mode.map(|mode| relay::Config {
                mode,
                address: address.into(),
                max: 4,
                port: 27901,
                ports,
            }),
            None,
        )
    }

    /// The INITs of both games of the negotiation `cookie`, each from its
    /// game socket and its negotiation socket, all with the local address
    /// 192.168.1.131:51021.
    fn negotiate(natneg: &Natneg, cookie: u32, games: [(&str, &str); 2]) {
        for (index, (game, negotiate)) in (0..).zip(games) {
            natneg.answer(&init_for(cookie, 0, index), address(game));
            for port_type in 1..=3 {
                natneg.answer(&init_for(cookie, port_type, index), address(negotiate));
            }
        }
        assert_eq!(natneg.ready(&init_for(cookie, 1, 1)), Some(cookie));
    }

    const GAMES: [(&str, &str); 2] = [
        ("203.0.113.7:21982", "203.0.113.7:40000"),
        ("198.51.100.9:65116", "198.51.100.9:41000"),
    ];

    fn report(cookie: u32, index: u8, result: u8) -> Vec<u8> {
        let mut report = header(3, REPORT, cookie);
        report.extend_from_slice(&[1, index, result, 0, 0, 0, 0, 0, 0, 0, 0]);
        report.extend_from_slice(&[0; 50]);
        report
    }

    /// A heartbeat from the game socket at 192.168.1.131:51021.
    fn heartbeat(master: &Master, from: &str) {
        let mut packet = b"\x03KEY!".to_vec();
        packet.extend_from_slice(
            b"localip0\x00192.168.1.131\x00localport\x0051021\x00gamename\x00mschargedwii\x00\x00",
        );
        assert!(master.answer(&packet, address(from)).is_some());
    }

    #[tokio::test]
    async fn without_the_relay_the_games_get_each_others_address() {
        let natneg = natneg(None);
        negotiate(&natneg, COOKIE, GAMES);
        assert_eq!(natneg.relay_for(COOKIE).await, None);
        let auto = self::natneg(Some(Mode::Auto));
        negotiate(&auto, COOKIE, GAMES);
        assert_eq!(
            auto.relay_for(COOKIE).await,
            None,
            "nothing says they need it"
        );
    }

    #[tokio::test]
    async fn the_relay_names_itself_and_passes_pings_and_matches_on() {
        let natneg = natneg(Some(Mode::Always));
        negotiate(&natneg, COOKIE, GAMES);
        let relay = natneg.relay_for(COOKIE).await;
        assert_eq!(relay, Some("192.0.2.1:27901".parse().unwrap()));
        {
            let sessions = natneg.sessions.lock().unwrap();
            for (_, connect) in connects(&sessions[&COOKIE], COOKIE, relay) {
                assert_eq!(connect[12..], [192, 0, 2, 1, 0x6C, 0xFD, 0x42, 0]);
            }
        }

        let (first, second) = (address(GAMES[0].0), address(GAMES[1].0));
        let mut ping = header(3, CONNECT_PING, COOKIE);
        ping.extend_from_slice(&[192, 0, 2, 1, 0x6C, 0xFD, 0, 0]);
        assert_eq!(natneg.relayed_to(&ping, first), Some(second));
        assert_eq!(natneg.relayed_to(b"\xFE\xFEmatch", second), Some(first));
        assert_eq!(
            natneg.relayed_to(&init(0, 0), first),
            None,
            "NAT negotiation's own"
        );
        assert_eq!(
            natneg.relayed_to(b"\xFE\xFEmatch", address(GAMES[0].1)),
            None
        );

        // The pings of a game whose router took another port for them.
        let moved = address("203.0.113.7:21990");
        assert_eq!(natneg.relayed_to(b"\xFE\xFEmatch", moved), None);
        assert_eq!(natneg.relayed_to(&ping, moved), Some(second));
        assert_eq!(natneg.relayed_to(b"\xFE\xFEmatch", second), Some(moved));

        natneg.answer(&report(COOKIE, 0, 1), address(GAMES[0].1));
        assert!(natneg.reported(COOKIE, Some(1)));
    }

    /// Ports nothing listens on now, for pair ports.
    fn free_ports(count: usize) -> Vec<u16> {
        let sockets: Vec<std::net::UdpSocket> = (0..count)
            .map(|_| std::net::UdpSocket::bind("127.0.0.1:0").unwrap())
            .collect();
        sockets
            .iter()
            .map(|socket| socket.local_addr().unwrap().port())
            .collect()
    }

    async fn receive(socket: &UdpSocket) -> (Vec<u8>, SocketAddr) {
        let mut packet = vec![0; 64];
        let (len, from) =
            tokio::time::timeout(Duration::from_secs(5), socket.recv_from(&mut packet))
                .await
                .expect("a packet")
                .unwrap();
        packet.truncate(len);
        (packet, from)
    }

    #[tokio::test]
    async fn a_game_is_relayed_to_two_others_on_their_pair_ports() {
        let ports = free_ports(2);
        let natneg = Arc::new(natneg_at(Some(Mode::Always), "127.0.0.1", ports.clone()));
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        tokio::spawn(natneg.clone().serve(server));
        let mut games = Vec::new();
        for _ in 0..3 {
            games.push(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        }
        let at: Vec<String> = games
            .iter()
            .map(|game| game.local_addr().unwrap().to_string())
            .collect();
        // The first game negotiates with each of the others, as in a match of
        // three computers.
        negotiate(
            &natneg,
            COOKIE,
            [
                (at[0].as_str(), "127.0.0.1:1"),
                (at[1].as_str(), "127.0.0.1:2"),
            ],
        );
        negotiate(
            &natneg,
            COOKIE + 1,
            [
                (at[2].as_str(), "127.0.0.1:3"),
                (at[0].as_str(), "127.0.0.1:4"),
            ],
        );
        let first = natneg.relay_for(COOKIE).await.unwrap();
        let second = natneg.relay_for(COOKIE + 1).await.unwrap();
        assert_eq!(
            [first.port(), second.port()],
            [ports[0], ports[1]],
            "a port each"
        );
        {
            let sessions = natneg.sessions.lock().unwrap();
            for (_, connect) in connects(&sessions[&(COOKIE + 1)], COOKIE + 1, Some(second)) {
                assert_eq!(connect[16..18], ports[1].to_be_bytes());
            }
        }
        // The server binds its pair ports as it starts.
        tokio::time::sleep(Duration::from_millis(100)).await;

        let mut ping = header(3, CONNECT_PING, COOKIE);
        ping.extend_from_slice(&[0; 8]);
        games[0].send_to(&ping, first).await.unwrap();
        assert_eq!(
            receive(&games[1]).await,
            (ping.clone(), SocketAddr::V4(first))
        );
        games[0].send_to(b"\xFE\xFEto three", second).await.unwrap();
        assert_eq!(
            receive(&games[2]).await,
            (b"\xFE\xFEto three".to_vec(), SocketAddr::V4(second))
        );
        games[1].send_to(b"\xFE\xFEback", first).await.unwrap();
        assert_eq!(
            receive(&games[0]).await,
            (b"\xFE\xFEback".to_vec(), SocketAddr::V4(first))
        );
        games[2].send_to(b"\xFE\xFEback", second).await.unwrap();
        assert_eq!(
            receive(&games[0]).await,
            (b"\xFE\xFEback".to_vec(), SocketAddr::V4(second))
        );
        // NAT negotiation's own packets do not go on.
        assert_eq!(
            natneg.pair_relayed_to(first.port(), &init(0, 0), address(&at[0])),
            None
        );
    }

    #[tokio::test]
    async fn a_router_with_a_new_port_per_address_gets_the_relay() {
        let natneg = natneg(Some(Mode::Auto));
        // The second game's heartbeats come from its natneg port, the
        // first's from another one.
        heartbeat(&natneg.master, "198.51.100.9:65116");
        negotiate(&natneg, COOKIE, GAMES);
        assert_eq!(natneg.relay_for(COOKIE).await, None, "both keep their port");
        heartbeat(&natneg.master, "203.0.113.7:21980");
        assert!(matches!(
            natneg.mapping(address(GAMES[0].0), Some("192.168.1.131:51021".parse().unwrap())),
            Mapping::Changes(heard) if heard == address("203.0.113.7:21980")
        ));
        negotiate(&natneg, COOKIE + 1, GAMES);
        assert!(natneg.relay_for(COOKIE + 1).await.is_some());
    }

    #[sqlx::test]
    async fn a_relayed_match_is_recorded_with_the_profiles_that_play(pool: sqlx::PgPool) {
        let gpcm = Arc::new(Gpcm::new(pool, Arc::default(), Arc::default()));
        let (recorder, mut records) = Recorder::new();
        let natneg = Natneg::new(
            Arc::default(),
            Arc::default(),
            Some(gpcm.clone()),
            Arc::default(),
            Some(relay::Config {
                mode: Mode::Always,
                address: "192.0.2.1".into(),
                max: 4,
                port: 27901,
                ports: Vec::new(),
            }),
            Some(recorder),
        );
        // The first game's heartbeats name its profile; the second sends
        // none, but only one profile is logged in from its IP.
        let mut heartbeat = b"\x03KEY!".to_vec();
        heartbeat.extend_from_slice(
            b"localip0\x00192.168.1.131\x00localport\x0051021\x00gamename\x00mschargedwii\x00dwc_pid\x001000000007\x00\x00",
        );
        assert!(
            natneg
                .master
                .answer(&heartbeat, address(GAMES[0].0))
                .is_some()
        );
        gpcm.fake_login(1_000_000_009, "198.51.100.9".parse().unwrap());
        negotiate(&natneg, COOKIE, GAMES);
        assert!(natneg.relay_for(COOKIE).await.is_some());
        let Ok(Record::Opened {
            cookie,
            reason,
            games,
            profiles,
            ..
        }) = records.try_recv()
        else {
            panic!("the start");
        };
        assert_eq!((cookie, reason), (COOKIE, Reason::Always));
        assert_eq!(games, [address(GAMES[0].0), address(GAMES[1].0)]);
        assert_eq!(profiles, [Some(1_000_000_007), Some(1_000_000_009)]);

        // Two logins from that IP: which one plays is unknown.
        gpcm.fake_login(1_000_000_010, "198.51.100.9".parse().unwrap());
        negotiate(&natneg, COOKIE + 1, GAMES);
        assert!(natneg.relay_for(COOKIE + 1).await.is_some());
        // The new negotiation of the same games ends the first.
        assert!(matches!(
            records.try_recv(),
            Ok(Record::Ended {
                cookie: COOKIE,
                why: relay::End::Replaced,
                ..
            })
        ));
        let Ok(Record::Opened { profiles, .. }) = records.try_recv() else {
            panic!("the second start");
        };
        assert_eq!(profiles, [Some(1_000_000_007), None]);
    }

    #[tokio::test]
    async fn two_that_failed_get_the_relay_next_time() {
        let natneg = natneg(Some(Mode::Auto));
        negotiate(&natneg, COOKIE, GAMES);
        assert_eq!(natneg.relay_for(COOKIE).await, None);
        for index in 0..2 {
            natneg.answer(
                &report(COOKIE, index, 0),
                address(GAMES[usize::from(index)].1),
            );
        }
        // The same two IPs, other ports, either way round.
        negotiate(
            &natneg,
            COOKIE + 1,
            [
                ("198.51.100.9:50000", "198.51.100.9:50001"),
                ("203.0.113.7:50002", "203.0.113.7:50003"),
            ],
        );
        assert!(natneg.relay_for(COOKIE + 1).await.is_some());
        // A failure although relayed is not remembered again.
        natneg.answer(&report(COOKIE + 1, 0, 0), address("198.51.100.9:50001"));
        assert!(natneg.reported(COOKIE + 1, Some(0)));
    }

    /// Four players' IPs, then three more that the first, the weak one, fails
    /// with in these tests.
    const PLAYERS: [&str; 7] = [
        "203.0.113.1",
        "203.0.113.2",
        "203.0.113.3",
        "203.0.113.4",
        "198.51.100.1",
        "198.51.100.2",
        "198.51.100.3",
    ];

    /// The profile that plays at `PLAYERS[player]`.
    fn profile_of(player: usize) -> i32 {
        1_000_000_000 + i32::try_from(player).unwrap()
    }

    /// NAT negotiation with the relay on `ports`, whose players are logged in.
    fn with_players(pool: sqlx::PgPool, ports: Vec<u16>, recorder: Option<Recorder>) -> Natneg {
        let gpcm = Arc::new(Gpcm::new(pool, Arc::default(), Arc::default()));
        for (player, ip) in PLAYERS.iter().enumerate() {
            gpcm.fake_login(profile_of(player), ip.parse().unwrap());
        }
        Natneg::new(
            Arc::default(),
            Arc::default(),
            Some(gpcm),
            Arc::default(),
            Some(relay::Config {
                mode: Mode::Auto,
                address: "192.0.2.1".into(),
                max: 16,
                port: 27901,
                ports,
            }),
            recorder,
        )
    }

    /// The negotiation `cookie` of two of the [`PLAYERS`]: whether the relay
    /// takes it.
    async fn relays(natneg: &Natneg, cookie: u32, players: [usize; 2]) -> bool {
        let at = players.map(|player| {
            (
                format!("{}:21982", PLAYERS[player]),
                format!("{}:40000", PLAYERS[player]),
            )
        });
        negotiate(
            natneg,
            cookie,
            [0, 1].map(|index| (at[index].0.as_str(), at[index].1.as_str())),
        );
        natneg.relay_for(cookie).await.is_some()
    }

    /// Two of the [`PLAYERS`] meet directly and don't reach each other.
    async fn fails(natneg: &Natneg, cookie: u32, players: [usize; 2]) {
        assert!(!relays(natneg, cookie, players).await, "{players:?}");
        natneg.answer(
            &report(cookie, 0, 0),
            address(&format!("{}:40000", PLAYERS[players[0]])),
        );
    }

    /// The set `match_id` of `players`, a game each: the leaders of sides
    /// with `games` games, then their partners.
    fn plays_set(natneg: &Natneg, match_id: i64, games: [usize; 2], players: &[usize]) {
        use crate::pairing::{Pairing, Seat};

        let seats = [
            Seat::leader(0),
            Seat::leader(1),
            Seat::partner(0),
            Seat::partner(1),
        ];
        let mut pairing = Pairing::Waiting;
        for (seat, &player) in seats.into_iter().zip(players) {
            pairing = natneg
                .pairings
                .ready(match_id, seat, games, profile_of(player), "R4QE");
        }
        assert_eq!(pairing, Pairing::Paired);
    }

    /// Every pair of `players`, in order.
    fn pairs(players: &[usize]) -> Vec<[usize; 2]> {
        players
            .iter()
            .enumerate()
            .flat_map(|(index, &first)| {
                players[index + 1..]
                    .iter()
                    .map(move |&other| [first, other])
            })
            .collect()
    }

    #[sqlx::test]
    async fn a_player_who_failed_with_several_gets_the_relay_in_a_set_of_four(pool: sqlx::PgPool) {
        let natneg = with_players(pool, free_ports(16), None);
        // Two failures don't make a weak player yet, the third does.
        fails(&natneg, 1, [0, 4]).await;
        fails(&natneg, 2, [5, 0]).await;
        plays_set(&natneg, 7, [2, 2], &[0, 1, 2, 3]);
        assert!(!relays(&natneg, 3, [0, 1]).await);
        fails(&natneg, 4, [0, 6]).await;

        // Their connections in the set are relayed, whichever game is first;
        // the others' stay direct.
        for (cookie, players) in (10..).zip(pairs(&[0, 1, 2, 3])) {
            assert_eq!(
                relays(&natneg, cookie, players).await,
                players.contains(&0),
                "{players:?}"
            );
        }
        assert!(relays(&natneg, 20, [3, 0]).await);

        // A set of three computers too.
        natneg.pairings.end(7);
        plays_set(&natneg, 8, [2, 1], &[1, 0, 2]);
        assert!(relays(&natneg, 21, [1, 0]).await);
        assert!(!relays(&natneg, 22, [1, 2]).await);
    }

    /// Two players alone connect as ever, whoever they failed with: directly,
    /// and through the relay only once these two failed.
    #[sqlx::test]
    async fn two_players_alone_try_without_the_relay_whoever_they_failed_with(pool: sqlx::PgPool) {
        let natneg = with_players(pool, free_ports(16), None);
        for (cookie, other) in [(1, 4), (2, 5), (3, 6)] {
            fails(&natneg, cookie, [0, other]).await;
        }
        assert_eq!(natneg.failed_with(PLAYERS[0].parse().unwrap()), 3);

        // In RANKED with anybody, in a set of two computers, and with a
        // player whose set is another one.
        assert!(!relays(&natneg, 10, [0, 1]).await);
        plays_set(&natneg, 7, [1, 1], &[0, 1]);
        assert!(!relays(&natneg, 11, [0, 1]).await);
        assert!(!relays(&natneg, 12, [1, 0]).await);
        plays_set(&natneg, 8, [2, 2], &[2, 3, 4, 5]);
        assert!(!relays(&natneg, 13, [0, 2]).await);

        // The same two after a failure: as before this rule.
        fails(&natneg, 14, [0, 1]).await;
        assert!(relays(&natneg, 15, [0, 1]).await);
    }

    #[sqlx::test]
    async fn a_failure_counts_for_a_day_and_once_per_player(pool: sqlx::PgPool) {
        let natneg = with_players(pool, free_ports(16), None);
        plays_set(&natneg, 7, [2, 2], &[0, 1, 2, 3]);
        let ip = |player: usize| -> IpAddr { PLAYERS[player].parse().unwrap() };
        let hours_ago = |hours: i64| OffsetDateTime::now_utc() - time::Duration::hours(hours);
        natneg.recall(vec![
            ((ip(0), ip(4)), hours_ago(1)),
            ((ip(5), ip(0)), hours_ago(23)),
            ((ip(0), ip(6)), hours_ago(25)),
        ]);
        // The same player again, and one in the same household.
        natneg.remember_failure(ip(4), ip(0));
        natneg.remember_failure(ip(0), ip(0));
        assert_eq!(natneg.failed_with(ip(0)), 2);
        assert!(!relays(&natneg, 1, [0, 1]).await);
        natneg.remember_failure(ip(6), ip(0));
        assert!(relays(&natneg, 2, [0, 1]).await);
    }

    #[sqlx::test]
    async fn the_shared_port_relays_no_player_to_several(pool: sqlx::PgPool) {
        let natneg = with_players(pool, Vec::new(), None);
        for (cookie, other) in [(1, 4), (2, 5), (3, 6)] {
            fails(&natneg, cookie, [0, other]).await;
        }
        plays_set(&natneg, 7, [2, 2], &[0, 1, 2, 3]);
        assert!(!relays(&natneg, 4, [0, 1]).await);
    }

    #[sqlx::test]
    async fn the_next_run_knows_who_failed(pool: sqlx::PgPool) {
        use crate::relay_store::{Here, failures, run};

        let (recorder, records) = Recorder::new();
        let before = with_players(pool.clone(), free_ports(16), Some(recorder));
        for (cookie, other) in [(1, 4), (2, 5), (3, 6)] {
            fails(&before, cookie, [0, other]).await;
        }
        drop(before);
        run(pool.clone(), Here::default(), records).await;

        let after = with_players(pool.clone(), free_ports(16), None);
        after.recall(failures(&pool).await.unwrap());
        // The same two again, and the weak player's set of four.
        assert!(relays(&after, 4, [4, 0]).await);
        assert!(!relays(&after, 5, [0, 1]).await);
        plays_set(&after, 7, [2, 2], &[0, 1, 2, 3]);
        assert!(relays(&after, 6, [0, 1]).await);
        assert!(!relays(&after, 7, [2, 3]).await);
    }
}
