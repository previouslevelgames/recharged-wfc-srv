//! The relay for two games that cannot reach each other. NAT negotiation tells
//! each game the other's public address, and the two ping there. Some routers,
//! carrier-grade NAT above all, give a socket a new public port for every
//! address it sends to: the other game's pings then go to a port nobody
//! listens on, and the game stops with error 86070. For such a pair the
//! CONNECTs name this server instead. Each game then sends its pings, and the
//! match after them, to the NAT negotiation port its game socket has already
//! talked to, and the relay passes every packet on to the other game, from
//! that same port, which both routers have already let through.
//!
//! A relayed game is known by the address its game socket's INIT came from.
//! Packets from it go to the other game of its negotiation, and nowhere else.
//! Each relayed pair goes to the database (src/relay_store.rs), for `/admin`
//! and for the server's next run, which relays it on.
//!
//! On that one port a game can be relayed to one other game only: both would
//! be the same address to it. With `NATNEG_RELAY_PORTS` each relayed pair gets
//! a port of its own instead, so a game of three or four computers can be
//! relayed to each of the others; the port tells the pair. A game's router
//! may give its packets to that new port another public port: its first ping
//! there moves the game, as on the shared port.

use std::{
    collections::{HashMap, VecDeque},
    env,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Mutex,
    time::{Duration, Instant},
};

use time::OffsetDateTime;
use tracing::{info, warn};

use crate::relay_store::{Record, Recorder, Stored};

/// The variables the relay reads.
pub const VARIABLES: [&str; 4] = [
    "NATNEG_RELAY",
    "NATNEG_RELAY_ADDRESS",
    "NATNEG_RELAY_MAX",
    "NATNEG_RELAY_PORTS",
];

/// The port games send NAT negotiation to, whatever port the server listens
/// on inside its container: the game has it built in.
const GAME_PORT: u16 = 27901;
/// Relayed matches at once, unless `NATNEG_RELAY_MAX` says otherwise.
const DEFAULT_MAX: usize = 16;
/// Ports `NATNEG_RELAY_PORTS` names at most.
const MAX_PORTS: usize = 1024;
/// A relayed match not heard from for this long is over.
const IDLE: Duration = Duration::from_secs(60);
/// How long a host name in `NATNEG_RELAY_ADDRESS` stays resolved.
const RESOLVED_FOR: Duration = Duration::from_secs(60);

/// Which pairs the relay takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The pairs that would not reach each other: one game's router gives
    /// it a new port per address, or the two failed without the relay before;
    /// in a set of three or four computers also those of a game that failed
    /// with several others.
    Auto,
    /// Every pair, to try the relay out.
    Always,
}

/// Why the relay takes a pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    /// `NATNEG_RELAY=always`.
    Always,
    /// A game's router gives it a new port per address.
    NewPort,
    /// The two public addresses failed without the relay lately.
    FailedBefore,
    /// One of the two failed without the relay with several others lately,
    /// and they play a set of three or four computers: one pair that fails
    /// ends it for all.
    FailedWithSeveral,
}

impl Reason {
    /// As the log says it.
    pub fn text(self) -> &'static str {
        match self {
            Reason::Always => "always",
            Reason::NewPort => "new port per address",
            Reason::FailedBefore => "failed without it before",
            Reason::FailedWithSeveral => "one failed without it with several others",
        }
    }

    /// As `relay_sessions` keeps it.
    pub fn code(self) -> &'static str {
        match self {
            Reason::Always => "always",
            Reason::NewPort => "new_port",
            Reason::FailedBefore => "failed_before",
            Reason::FailedWithSeveral => "failed_with_several",
        }
    }
}

/// Why the relay lets a pair go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// Nothing came for [`IDLE`].
    Idle,
    /// One of its games began another relayed negotiation (on the shared
    /// port), or both did (on pair ports).
    Replaced,
    /// The server restarted without room for it.
    Restart,
}

impl End {
    /// As the log says it.
    fn text(self) -> &'static str {
        match self {
            End::Idle => "idle",
            End::Replaced => "a new one",
            End::Restart => "the restart",
        }
    }

    /// As `relay_sessions` keeps it.
    pub fn code(self) -> &'static str {
        match self {
            End::Idle => "idle",
            End::Replaced => "replaced",
            End::Restart => "restart",
        }
    }
}

/// A pair the relay takes: why, and the profiles that play, by client index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Taken {
    pub reason: Reason,
    pub profiles: [Option<i32>; 2],
}

/// The relay's settings, from the environment.
#[derive(Clone, Debug)]
pub struct Config {
    pub mode: Mode,
    /// The address games reach this server at, as their `online.server`
    /// names it: an IPv4 address or a host name.
    pub address: String,
    /// Relayed matches at once, at most; more pairs try without the relay.
    pub max: usize,
    /// The port games send NAT negotiation to: 27901, another in tests.
    pub port: u16,
    /// The ports a relayed pair gets one of, the same inside the container
    /// as outside (`NATNEG_RELAY_PORTS`); none: every pair shares `port`.
    pub ports: Vec<u16>,
}

impl Config {
    /// Reads [`VARIABLES`]. `Ok(None)` when the relay is off: `NATNEG_RELAY`
    /// is `off`, or `NATNEG_RELAY_ADDRESS` unset.
    pub fn from_env() -> Result<Option<Self>, String> {
        Self::from_vars(|name| env::var(name).ok())
    }

    fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, String> {
        let get = |name: &str| {
            var(name)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let mode = match get("NATNEG_RELAY").map(|value| value.to_lowercase()) {
            None => Mode::Auto,
            Some(value) if value == "auto" => Mode::Auto,
            Some(value) if value == "always" => Mode::Always,
            Some(value) if value == "off" => return Ok(None),
            Some(value) => {
                return Err(format!("NATNEG_RELAY: {value} is not auto, always or off"));
            }
        };
        let Some(address) = get("NATNEG_RELAY_ADDRESS") else {
            if mode == Mode::Always {
                return Err("NATNEG_RELAY=always needs NATNEG_RELAY_ADDRESS".into());
            }
            return Ok(None);
        };
        if let Ok(IpAddr::V6(_)) = address.parse::<IpAddr>() {
            return Err(format!(
                "NATNEG_RELAY_ADDRESS: {address} is IPv6; games reach the server over IPv4"
            ));
        }
        let max = match get("NATNEG_RELAY_MAX") {
            None => DEFAULT_MAX,
            Some(value) => value
                .parse()
                .ok()
                .filter(|max| *max > 0)
                .ok_or_else(|| format!("NATNEG_RELAY_MAX: {value} is not a positive number"))?,
        };
        let ports = match get("NATNEG_RELAY_PORTS") {
            None => Vec::new(),
            Some(value) => {
                parse_ports(&value).map_err(|error| format!("NATNEG_RELAY_PORTS: {error}"))?
            }
        };
        Ok(Some(Self {
            mode,
            address,
            max,
            port: GAME_PORT,
            ports,
        }))
    }

    /// Relayed matches at once, at most: `max`, and one per pair port.
    pub fn capacity(&self) -> usize {
        if self.ports.is_empty() {
            self.max
        } else {
            self.max.min(self.ports.len())
        }
    }
}

/// `27910-27925`, `27910,27912` or both, comma-separated: each port once,
/// not the NAT negotiation port, at most [`MAX_PORTS`].
fn parse_ports(text: &str) -> Result<Vec<u16>, String> {
    let mut ports = Vec::new();
    for part in text
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let port = |text: &str| {
            text.trim()
                .parse::<u16>()
                .ok()
                .filter(|port| *port > 0)
                .ok_or_else(|| format!("{text} is not a port"))
        };
        let (first, last) = match part.split_once('-') {
            Some((first, last)) => (port(first)?, port(last)?),
            None => (port(part)?, port(part)?),
        };
        if first > last {
            return Err(format!("{part} goes down"));
        }
        if usize::from(last - first) + 1 + ports.len() > MAX_PORTS {
            return Err(format!("more than {MAX_PORTS} ports"));
        }
        ports.extend(first..=last);
    }
    if ports.is_empty() {
        return Err(format!("{text} names no port"));
    }
    let mut sorted = ports.clone();
    sorted.sort_unstable();
    if let Some(twice) = sorted.windows(2).find(|pair| pair[0] == pair[1]) {
        return Err(format!("{} twice", twice[0]));
    }
    if ports.contains(&GAME_PORT) {
        return Err(format!("{GAME_PORT} is NAT negotiation's own"));
    }
    Ok(ports)
}

/// The relayed matches.
pub(crate) struct Relays {
    pub config: Config,
    state: Mutex<State>,
    /// `config.address` as an IPv4 address, and when it was resolved.
    resolved: Mutex<Option<(Ipv4Addr, Instant)>>,
}

#[derive(Default)]
struct State {
    /// By their negotiation's cookie.
    matches: HashMap<u32, Relayed>,
    /// On the shared port: each relayed game's address, and the cookie of
    /// its match.
    games: HashMap<SocketAddr, u32>,
    /// The pair ports in use, and the cookie of each one's match.
    ports: HashMap<u16, u32>,
    /// The pair ports free, the one free the longest first: a late packet of
    /// an ended match finds no new one there.
    free: VecDeque<u16>,
    /// Where each match's start and end go, in that order: both are sent
    /// under the state's lock.
    recorder: Option<Recorder>,
}

struct Relayed {
    /// By client index.
    games: [SocketAddr; 2],
    /// Its pair port; none: the shared port.
    port: Option<u16>,
    started: Instant,
    last: Instant,
    packets: u64,
    bytes: u64,
}

/// Why a pair is not relayed after all.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Full;

impl Relays {
    /// With a `recorder`, each relayed match goes to the database.
    pub fn new(config: Config, recorder: Option<Recorder>) -> Self {
        let free = config.ports.iter().copied().collect();
        Self {
            config,
            state: Mutex::new(State {
                recorder,
                free,
                ..State::default()
            }),
            resolved: Mutex::default(),
        }
    }

    /// The address to give the games, `config.address` resolved if it is a
    /// name. A failed lookup keeps the last address, if there was one.
    pub async fn address(&self) -> Option<Ipv4Addr> {
        if let Ok(address) = self.config.address.parse() {
            return Some(address);
        }
        let last = *self.resolved.lock().unwrap();
        if let Some((address, at)) = last
            && at.elapsed() < RESOLVED_FOR
        {
            return Some(address);
        }
        let found = tokio::net::lookup_host((self.config.address.as_str(), 0))
            .await
            .ok()
            .and_then(|mut addresses| {
                addresses.find_map(|address| match address.ip() {
                    IpAddr::V4(address) => Some(address),
                    IpAddr::V6(_) => None,
                })
            });
        match found {
            Some(address) => {
                *self.resolved.lock().unwrap() = Some((address, Instant::now()));
                Some(address)
            }
            None => {
                warn!(target: "natneg", address = self.config.address, "relay address not found");
                last.map(|(address, _)| address)
            }
        }
    }

    /// Relays the games of the negotiation `cookie`, by client index, from
    /// now on, for the reason and the profiles `taken` tells, and gives the
    /// port to name to them. On the shared port, a match either game was
    /// relayed in before ends; on pair ports, one of the same two games.
    pub fn open(&self, cookie: u32, games: [SocketAddr; 2], taken: Taken) -> Result<u16, Full> {
        let mut state = self.state.lock().unwrap();
        let now = Instant::now();
        state.end_idle(now);
        let pair_ports = !self.config.ports.is_empty();
        let old: Vec<u32> = if pair_ports {
            state
                .matches
                .iter()
                .filter(|(_, relayed)| {
                    relayed.games == games || relayed.games == [games[1], games[0]]
                })
                .map(|(&cookie, _)| cookie)
                .collect()
        } else {
            games
                .iter()
                .filter_map(|game| state.games.get(game).copied())
                .collect()
        };
        for old in old {
            state.end(old, End::Replaced);
        }
        if state.matches.len() >= self.config.max {
            return Err(Full);
        }
        let port = if pair_ports {
            let port = state.free.pop_front().ok_or(Full)?;
            state.ports.insert(port, cookie);
            Some(port)
        } else {
            for game in games {
                state.games.insert(game, cookie);
            }
            None
        };
        state.matches.insert(
            cookie,
            Relayed {
                games,
                port,
                started: now,
                last: now,
                packets: 0,
                bytes: 0,
            },
        );
        if let Some(recorder) = &state.recorder {
            recorder.send(Record::Opened {
                cookie,
                reason: taken.reason,
                games,
                port,
                profiles: taken.profiles,
                at: OffsetDateTime::now_utc(),
            });
        }
        Ok(port.unwrap_or(self.config.port))
    }

    /// Relays `matches` again, which a run of the server before this one did:
    /// their games send on, and the relay knows them by their addresses. One
    /// whose games went quiet meanwhile ends [`IDLE`] from now. How many: not
    /// those whose port is no pair port any longer, nor those beyond the most.
    pub fn restore(&self, matches: Vec<Stored>) -> usize {
        let mut state = self.state.lock().unwrap();
        let now = Instant::now();
        let mut restored = 0;
        for Stored {
            relay_id,
            cookie,
            games,
            port,
        } in matches
        {
            if let Some(recorder) = &state.recorder {
                recorder.send(Record::TakenOver { cookie, relay_id });
            }
            let free = match port {
                Some(port) => state.free.iter().position(|&free| free == port),
                None if self.config.ports.is_empty() => Some(0),
                None => None,
            };
            let taken = state.matches.contains_key(&cookie)
                || port.is_none() && games.iter().any(|game| state.games.contains_key(game));
            let (Some(free), false) = (free, taken || state.matches.len() >= self.config.max)
            else {
                if let Some(recorder) = &state.recorder {
                    recorder.send(Record::Ended {
                        cookie,
                        why: End::Restart,
                        at: OffsetDateTime::now_utc(),
                        packets: 0,
                        bytes: 0,
                    });
                }
                continue;
            };
            if let Some(port) = port {
                state.free.remove(free);
                state.ports.insert(port, cookie);
            } else {
                for game in games {
                    state.games.insert(game, cookie);
                }
            }
            state.matches.insert(
                cookie,
                Relayed {
                    games,
                    port,
                    started: now,
                    last: now,
                    packets: 0,
                    bytes: 0,
                },
            );
            info!(target: "natneg", cookie = format!("{cookie:08x}"), first = %games[0], second = %games[1], ?port, "relayed on after the restart");
            restored += 1;
        }
        restored
    }

    /// Where a packet of `len` bytes from `from` to the shared port goes:
    /// the other game of its relayed match, if `from` is a relayed game.
    pub fn destination(&self, from: SocketAddr, len: usize) -> Option<SocketAddr> {
        let mut state = self.state.lock().unwrap();
        let cookie = *state.games.get(&from)?;
        let relayed = state.matches.get_mut(&cookie)?;
        Some(relayed.pass(from, len))
    }

    /// Where a packet of `len` bytes from `from` to the pair port `port`
    /// goes: the other game of the port's match, if `from` is one of its
    /// games. A ping of that match (`ping`: its cookie) from another port of
    /// one game's IP moves that game there.
    pub fn pair_destination(
        &self,
        port: u16,
        from: SocketAddr,
        ping: Option<u32>,
        len: usize,
    ) -> Option<SocketAddr> {
        let mut state = self.state.lock().unwrap();
        let cookie = *state.ports.get(&port)?;
        let relayed = state.matches.get_mut(&cookie)?;
        if !relayed.games.contains(&from) {
            if ping != Some(cookie) {
                return None;
            }
            let same_ip: Vec<usize> = (0..2)
                .filter(|&index| relayed.games[index].ip() == from.ip())
                .collect();
            let [index] = same_ip[..] else {
                return None;
            };
            let old = std::mem::replace(&mut relayed.games[index], from);
            info!(target: "natneg", cookie = format!("{cookie:08x}"), port, %old, new = %from, "relayed game moved");
            let games = relayed.games;
            if let Some(recorder) = &state.recorder {
                recorder.send(Record::Moved { cookie, games });
            }
        }
        let relayed = state.matches.get_mut(&cookie)?;
        Some(relayed.pass(from, len))
    }

    /// A ping of the relayed match `cookie` from an address the relay does
    /// not know: when it comes from the IP of one of the two games only, that
    /// game's router has given its pings another port, which is the game's
    /// address from now on. Whether it was.
    pub fn moved(&self, cookie: u32, from: SocketAddr) -> bool {
        let mut state = self.state.lock().unwrap();
        let Some(relayed) = state.matches.get_mut(&cookie) else {
            return false;
        };
        let same_ip: Vec<usize> = (0..2)
            .filter(|&index| relayed.games[index].ip() == from.ip())
            .collect();
        let [index] = same_ip[..] else {
            return false;
        };
        let old = std::mem::replace(&mut relayed.games[index], from);
        let games = relayed.games;
        state.games.remove(&old);
        state.games.insert(from, cookie);
        if let Some(recorder) = &state.recorder {
            recorder.send(Record::Moved { cookie, games });
        }
        info!(target: "natneg", cookie = format!("{cookie:08x}"), %old, new = %from, "relayed game moved");
        true
    }

    /// Ends the matches not heard from lately.
    pub fn end_idle(&self) {
        self.state.lock().unwrap().end_idle(Instant::now());
    }

    /// The matches relayed now.
    #[cfg(test)]
    pub fn active(&self) -> usize {
        self.state.lock().unwrap().matches.len()
    }
}

impl Relayed {
    /// Counts a packet of `len` bytes from `from`, one of its games, and
    /// gives the other game.
    fn pass(&mut self, from: SocketAddr, len: usize) -> SocketAddr {
        self.last = Instant::now();
        self.packets += 1;
        self.bytes += len as u64;
        let index = usize::from(self.games[0] == from);
        self.games[index]
    }
}

impl State {
    fn end_idle(&mut self, now: Instant) {
        let idle: Vec<u32> = self
            .matches
            .iter()
            .filter(|(_, relayed)| now.duration_since(relayed.last) >= IDLE)
            .map(|(&cookie, _)| cookie)
            .collect();
        for cookie in idle {
            self.end(cookie, End::Idle);
        }
    }

    fn end(&mut self, cookie: u32, why: End) {
        let Some(relayed) = self.matches.remove(&cookie) else {
            return;
        };
        match relayed.port {
            Some(port) => {
                if self.ports.get(&port) == Some(&cookie) {
                    self.ports.remove(&port);
                    self.free.push_back(port);
                }
            }
            None => {
                for game in relayed.games {
                    if self.games.get(&game) == Some(&cookie) {
                        self.games.remove(&game);
                    }
                }
            }
        }
        info!(
            target: "natneg",
            cookie = format!("{cookie:08x}"),
            port = relayed.port,
            why = why.text(),
            seconds = relayed.last.duration_since(relayed.started).as_secs(),
            packets = relayed.packets,
            kib = relayed.bytes / 1024,
            "relay ended"
        );
        if let Some(recorder) = &self.recorder {
            recorder.send(Record::Ended {
                cookie,
                why,
                // The last packet it passed on.
                at: OffsetDateTime::now_utc() - relayed.last.elapsed(),
                packets: relayed.packets,
                bytes: relayed.bytes,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(vars: &[(&str, &str)]) -> Result<Option<Config>, String> {
        Config::from_vars(|name| {
            vars.iter()
                .find(|(var, _)| *var == name)
                .map(|(_, value)| value.to_string())
        })
    }

    fn relays(max: usize) -> Relays {
        relays_on(max, Vec::new())
    }

    fn relays_on(max: usize, ports: Vec<u16>) -> Relays {
        Relays::new(
            Config {
                mode: Mode::Auto,
                address: "198.51.100.1".into(),
                max,
                port: GAME_PORT,
                ports,
            },
            None,
        )
    }

    const TAKEN: Taken = Taken {
        reason: Reason::Always,
        profiles: [None, None],
    };

    fn address(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn the_relay_needs_its_address() {
        assert!(config(&[]).unwrap().is_none());
        assert!(
            config(&[("NATNEG_RELAY", "off"), ("NATNEG_RELAY_ADDRESS", "1.2.3.4")])
                .unwrap()
                .is_none()
        );
        assert!(config(&[("NATNEG_RELAY", "always")]).is_err());
        assert!(
            config(&[
                ("NATNEG_RELAY", "sometimes"),
                ("NATNEG_RELAY_ADDRESS", "1.2.3.4")
            ])
            .is_err()
        );
        assert!(config(&[("NATNEG_RELAY_ADDRESS", "2001:db8::1")]).is_err());
        assert!(
            config(&[
                ("NATNEG_RELAY_ADDRESS", "1.2.3.4"),
                ("NATNEG_RELAY_MAX", "0")
            ])
            .is_err()
        );

        let auto = config(&[("NATNEG_RELAY_ADDRESS", " wfc.example.com ")])
            .unwrap()
            .unwrap();
        assert_eq!(
            (auto.mode, auto.address.as_str(), auto.max, auto.port),
            (Mode::Auto, "wfc.example.com", 16, 27901)
        );
        assert!(auto.ports.is_empty());
        let always = config(&[
            ("NATNEG_RELAY", "Always"),
            ("NATNEG_RELAY_ADDRESS", "1.2.3.4"),
            ("NATNEG_RELAY_MAX", "3"),
        ])
        .unwrap()
        .unwrap();
        assert_eq!((always.mode, always.max), (Mode::Always, 3));
    }

    #[test]
    fn pair_ports_are_ranges_and_single_ports() {
        let ports = |value: &str| {
            config(&[
                ("NATNEG_RELAY_ADDRESS", "1.2.3.4"),
                ("NATNEG_RELAY_PORTS", value),
            ])
            .map(|config| config.unwrap().ports)
        };
        assert_eq!(ports("27910-27913").unwrap(), [27910, 27911, 27912, 27913]);
        assert_eq!(
            ports(" 27910 , 27920-27921,").unwrap(),
            [27910, 27920, 27921]
        );
        assert!(ports("27913-27910").is_err(), "goes down");
        assert!(ports("27900-27910").is_err(), "NAT negotiation's own");
        assert!(ports("27910,27910").is_err(), "twice");
        assert!(ports("27910-27911,27911").is_err(), "twice");
        assert!(ports("0").is_err());
        assert!(ports("27910-70000").is_err());
        assert!(ports("1000-3000").is_err(), "too many");
        assert!(ports(",").is_err(), "none");

        let config = config(&[
            ("NATNEG_RELAY_ADDRESS", "1.2.3.4"),
            ("NATNEG_RELAY_PORTS", "27910-27913"),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(config.capacity(), 4, "one match per port");
        assert_eq!(relays(16).config.capacity(), 16);
    }

    #[test]
    fn a_game_is_relayed_to_each_of_its_peers_on_pair_ports() {
        let relays = relays_on(16, vec![27910, 27911, 27912]);
        let (one, two, three) = (
            address("203.0.113.7:21982"),
            address("198.51.100.9:65116"),
            address("192.0.2.5:50000"),
        );
        assert_eq!(relays.open(7, [one, two], TAKEN), Ok(27910));
        assert_eq!(relays.open(8, [three, one], TAKEN), Ok(27911));
        assert_eq!(relays.active(), 2, "the first goes on");
        assert_eq!(relays.pair_destination(27910, one, None, 20), Some(two));
        assert_eq!(relays.pair_destination(27910, two, None, 20), Some(one));
        assert_eq!(relays.pair_destination(27911, one, None, 20), Some(three));
        assert_eq!(relays.pair_destination(27911, three, None, 20), Some(one));
        assert_eq!(
            relays.pair_destination(27911, two, None, 20),
            None,
            "not its pair"
        );
        assert_eq!(
            relays.pair_destination(27912, one, None, 20),
            None,
            "a free port"
        );
        assert_eq!(relays.destination(one, 20), None, "not on the shared port");

        // The same two games again: the new negotiation ends the old one,
        // whose port goes to the end of the free ones.
        assert_eq!(relays.open(9, [two, one], TAKEN), Ok(27912));
        assert_eq!(relays.active(), 2);
        assert_eq!(relays.pair_destination(27910, one, None, 20), None);
        assert_eq!(relays.pair_destination(27912, two, None, 20), Some(one));
        assert_eq!(relays.open(10, [two, three], TAKEN), Ok(27910));
        assert_eq!(
            relays.open(11, [address("192.0.2.6:1"), address("192.0.2.7:2")], TAKEN),
            Err(Full),
            "no port free"
        );
    }

    #[test]
    fn a_game_moves_on_its_pair_port_with_a_ping_of_its_match() {
        let relays = relays_on(16, vec![27910]);
        let (one, two) = (address("203.0.113.7:21982"), address("198.51.100.9:65116"));
        relays.open(7, [one, two], TAKEN).unwrap();
        let moved = address("203.0.113.7:30000");
        assert_eq!(
            relays.pair_destination(27910, moved, None, 20),
            None,
            "no ping"
        );
        assert_eq!(
            relays.pair_destination(27910, moved, Some(8), 20),
            None,
            "another match"
        );
        assert_eq!(
            relays.pair_destination(27910, address("192.0.2.5:30000"), Some(7), 20),
            None,
            "another IP"
        );
        assert_eq!(
            relays.pair_destination(27910, moved, Some(7), 20),
            Some(two)
        );
        assert_eq!(relays.pair_destination(27910, two, None, 20), Some(moved));
        assert_eq!(relays.pair_destination(27910, one, None, 20), None);
    }

    fn stored(relay_id: i64, cookie: u32, games: [SocketAddr; 2], port: Option<u16>) -> Stored {
        Stored {
            relay_id,
            cookie,
            games,
            port,
        }
    }

    #[test]
    fn the_matches_of_the_run_before_go_on() {
        let (one, two, three) = (
            address("203.0.113.7:21982"),
            address("198.51.100.9:65116"),
            address("192.0.2.5:50000"),
        );
        // Each on the port its games send to, so on the shared one a game
        // once only.
        let relays = relays(2);
        let matches = vec![
            stored(1, 7, [one, two], None),
            stored(2, 8, [three, one], None),
            stored(3, 9, [three, address("192.0.2.6:1")], Some(27910)),
        ];
        assert_eq!(relays.restore(matches), 1);
        assert_eq!(relays.destination(one, 20), Some(two));
        assert_eq!(relays.destination(three, 20), None);

        let relays = relays_on(16, vec![27910, 27911]);
        let matches = vec![
            stored(1, 7, [one, two], Some(27911)),
            stored(2, 8, [three, one], Some(27999)),
            stored(3, 9, [three, two], None),
        ];
        assert_eq!(relays.restore(matches), 1);
        assert_eq!(relays.pair_destination(27911, one, None, 20), Some(two));
        assert_eq!(relays.open(10, [three, one], TAKEN), Ok(27910));
        assert_eq!(
            relays.open(11, [three, two], TAKEN),
            Err(Full),
            "its port is taken"
        );
    }

    #[test]
    fn a_match_whose_games_do_not_send_on_after_a_restart_ends() {
        let relays = relays(4);
        let games = [address("203.0.113.7:21982"), address("198.51.100.9:65116")];
        assert_eq!(relays.restore(vec![stored(1, 7, games, None)]), 1);
        relays.state.lock().unwrap().end_idle(Instant::now() + IDLE);
        assert_eq!(relays.active(), 0);
    }

    #[test]
    fn an_idle_pair_frees_its_port() {
        let relays = relays_on(16, vec![27910]);
        let (one, two) = (address("203.0.113.7:21982"), address("198.51.100.9:65116"));
        relays.open(7, [one, two], TAKEN).unwrap();
        relays.state.lock().unwrap().end_idle(Instant::now() + IDLE);
        assert_eq!(relays.active(), 0);
        assert_eq!(relays.open(8, [one, two], TAKEN), Ok(27910));
    }

    #[test]
    fn each_game_reaches_the_other() {
        let relays = relays(4);
        let (one, two) = (address("203.0.113.7:21982"), address("198.51.100.9:65116"));
        relays.open(7, [one, two], TAKEN).unwrap();
        assert_eq!(relays.destination(one, 20), Some(two));
        assert_eq!(relays.destination(two, 20), Some(one));
        assert_eq!(relays.destination(address("203.0.113.7:21983"), 20), None);
    }

    #[test]
    fn a_new_match_ends_the_old_one() {
        let relays = relays(4);
        let (one, two, three) = (
            address("203.0.113.7:21982"),
            address("198.51.100.9:65116"),
            address("192.0.2.5:50000"),
        );
        relays.open(7, [one, two], TAKEN).unwrap();
        relays.open(8, [three, one], TAKEN).unwrap();
        assert_eq!(relays.active(), 1);
        assert_eq!(relays.destination(one, 20), Some(three));
        assert_eq!(relays.destination(two, 20), None);
    }

    #[test]
    fn at_most_max_matches() {
        let relays = relays(1);
        relays
            .open(
                7,
                [address("203.0.113.7:1"), address("198.51.100.9:2")],
                TAKEN,
            )
            .unwrap();
        assert_eq!(
            relays.open(8, [address("192.0.2.5:3"), address("192.0.2.6:4")], TAKEN),
            Err(Full)
        );
    }

    #[test]
    fn a_game_whose_pings_take_another_port_moves() {
        let relays = relays(4);
        let (one, two) = (address("203.0.113.7:21982"), address("198.51.100.9:65116"));
        relays.open(7, [one, two], TAKEN).unwrap();
        let moved = address("203.0.113.7:21990");
        assert!(!relays.moved(8, moved), "another negotiation");
        assert!(!relays.moved(7, address("192.0.2.5:21990")), "another IP");
        assert!(relays.moved(7, moved));
        assert_eq!(relays.destination(two, 20), Some(moved));
        assert_eq!(relays.destination(moved, 20), Some(two));
        assert_eq!(relays.destination(one, 20), None);

        // Two games behind one IP: which one moved is unknown.
        let relays = self::relays(4);
        relays
            .open(
                9,
                [address("203.0.113.7:1"), address("203.0.113.7:2")],
                TAKEN,
            )
            .unwrap();
        assert!(!relays.moved(9, address("203.0.113.7:3")));
    }
}
