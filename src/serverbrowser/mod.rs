//! The server browser (`<game>.ms11.gs.nintendowifi.net`, TCP 28910): lists
//! the master server's sessions that pass a game's filter. A friend who got a
//! place in a host's group asks for the host's session by profile
//! (`dwc_pid = <pid>`) to learn its addresses; a ranked search asks for every
//! game searching like it (`filter.rs`). The game then sends the session
//! messages through the server browser, which the master server passes on
//! (docs/login.md). Other requests are read and not answered.
//!
//! Games kept for a Recharged set ([`crate::pairing`]) change what a ranked
//! search lists: a kept game's search lists only the set's other games, and
//! nobody else's lists a kept game (docs/profiles.md, "Meeting in RANKED").
//! Where RANKED needs Discord ([`DiscordGate`]), any other ranked search lists
//! only Discord players' games. Any other ranked search lists only the games
//! that play RANKED by the same rules (`RR`, docs/profiles.md, "Official
//! RANKED rules").
//!
//! RANKED by skill ([`SkillGate`]): any other ranked search lists only the
//! games whose player's ELO is near its own player's, within a window that
//! widens as the two search.
//!
//! For diagnosing, a search tells the activity and the log whom it found and
//! why it left out each other game in a ranked search; [`explain`] says the
//! same for a search and a session the admin asks about.

mod crypt;
mod discord;
mod filter;
pub(crate) mod skill;

use std::{
    collections::HashSet,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::Arc,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tracing::{debug, info, trace};

use crate::{
    activity::{Activity, Listed, Miss, Via},
    master::{Master, Session},
    pairing::{Pairings, Visible},
};
use crypt::CHALLENGE_LEN;
pub use discord::DiscordGate;
use discord::RankedPlayers;
use filter::{Failed, Filter};
pub use skill::SkillGate;
use skill::Skills;

/// The game's secret key, which also keys its QR2 challenges.
const SECRET_KEY: &[u8] = b"B4LdGW";
/// Requests are short: one longer than this is not one.
const MAX_REQUEST: usize = 0x1000;
/// Request types: the third byte, after the request's length.
const LIST_REQUEST: u8 = 0x00;
/// A message for a session's game: its public IP and port, then the message.
const SEND_MESSAGE_REQUEST: u8 = 0x02;
/// Messages DWC sends are short; WiiLink allows 148 bytes.
const MAX_MESSAGE: usize = 0x200;
/// DWC's match commands start `SBCM`, then the version (4 bytes), the command
/// and the sender's QR2 address and profile (`DWCSBMessageHeader`), in the
/// port's little-endian order.
const MATCH_COMMAND: &[u8; 4] = b"SBCM";
const MATCH_COMMAND_HEADER: usize = 20;
/// List request options.
const NO_SERVER_LIST: u32 = 0x02;
/// `dwc_mtype` of a game in a ranked search (`dwc_match.h`).
const RANKED_SEARCH: &str = "0";
/// The field a Recharged game says the rules it plays RANKED by in: their
/// hash's first 31 bits, which its search's filter asks for (`RR = <n>`);
/// none or 0 for the game's own rules, whose search asks for none.
const RANKED_RULES: &str = "RR";

/// Server flags in a list (`sb_internal.h`).
const PRIVATE_IP: u8 = 0x02;
const CONNECT_NEGOTIATE: u8 = 0x04;
const ICMP_IP: u8 = 0x08;
const NONSTANDARD_PORT: u8 = 0x10;
const NONSTANDARD_PRIVATE_PORT: u8 = 0x20;
const HAS_KEYS: u8 = 0x40;
/// A string field's value follows as text (not an index into popular values).
const STRING_VALUE: u8 = 0xFF;
/// The list ends with a server of no flags at 255.255.255.255.
const LAST_SERVER: [u8; 5] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF];

/// `discord`: RANKED needs Discord; `skill`: RANKED by skill.
pub async fn serve(
    master: Arc<Master>,
    activity: Arc<Activity>,
    pairings: Arc<Pairings>,
    discord: Option<Arc<DiscordGate>>,
    skill: Option<Arc<SkillGate>>,
    listener: TcpListener,
) -> std::io::Result<()> {
    loop {
        let (stream, peer) = listener.accept().await?;
        let (master, activity, pairings) = (master.clone(), activity.clone(), pairings.clone());
        let (discord, skill) = (discord.clone(), skill.clone());
        tokio::spawn(async move {
            if let Err(error) =
                connection(master, activity, pairings, discord, skill, stream, peer).await
            {
                debug!(target: "serverbrowser", %peer, %error, "connection failed");
            }
        });
    }
}

async fn connection(
    master: Arc<Master>,
    activity: Arc<Activity>,
    pairings: Arc<Pairings>,
    discord: Option<Arc<DiscordGate>>,
    skill: Option<Arc<SkillGate>>,
    mut stream: TcpStream,
    peer: SocketAddr,
) -> std::io::Result<()> {
    let mut buffer = Vec::new();
    let mut chunk = [0; 2048];
    loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        buffer.extend_from_slice(&chunk[..read]);
        // Each request starts with its length, these two bytes included.
        while let Some(&[high, low]) = buffer.first_chunk::<2>() {
            let len = usize::from(u16::from_be_bytes([high, low]));
            if !(3..=MAX_REQUEST).contains(&len) {
                debug!(target: "serverbrowser", %peer, len, "not a request");
                return Ok(());
            }
            if buffer.len() < len {
                break;
            }
            let request: Vec<u8> = buffer.drain(..len).collect();
            trace!(target: "raw::serverbrowser", %peer, ?request, "request");
            let players = match &discord {
                Some(gate) => discord_players(gate, &master, &request).await,
                None => None,
            };
            let skills = match &skill {
                Some(gate) => ranked_skills(gate, &master, &request).await,
                None => None,
            };
            let steering = Steer { players, skills };
            if let Some(reply) = answer(&master, &activity, &pairings, steering, &request, peer) {
                stream.write_all(&reply).await?;
            }
        }
        if buffer.len() > MAX_REQUEST {
            return Ok(());
        }
    }
}

/// For a ranked search where RANKED needs Discord: which of the searcher and
/// the games' profiles play for a Discord player. None for any other request.
async fn discord_players(
    gate: &DiscordGate,
    master: &Master,
    request: &[u8],
) -> Option<RankedPlayers> {
    let searcher = ranked_search(request)?;
    let mut profiles: Vec<i32> = master
        .sessions()
        .iter()
        .filter_map(|(_, session)| profile(session))
        .chain(searcher)
        .collect();
    profiles.sort_unstable();
    profiles.dedup();
    Some(gate.players(&profiles).await)
}

/// For a ranked search by a game: its player's and the searching games'
/// players' ELOs, and their searches' windows. None for any other request.
async fn ranked_skills(gate: &SkillGate, master: &Master, request: &[u8]) -> Option<Skills> {
    let searcher = ranked_search(request)??;
    let mut profiles: Vec<i32> = master
        .sessions()
        .iter()
        .filter(|(_, session)| session.field("dwc_mtype") == Some(RANKED_SEARCH))
        .filter_map(|(_, session)| profile(session))
        .filter(|&profile_id| profile_id != searcher)
        .collect();
    profiles.sort_unstable();
    profiles.dedup();
    gate.skills(searcher, &profiles).await
}

/// What the server knows besides the sessions for a ranked search:
/// `players`, where RANKED needs Discord, the profiles of Discord players
/// among the searcher and the games; `skills`, for RANKED by skill.
#[derive(Default)]
struct Steer {
    players: Option<RankedPlayers>,
    skills: Option<Skills>,
}

/// For a ranked search ([`is_ranked_search`]), its searcher as [`searcher`]
/// says; None for any other request.
fn ranked_search(request: &[u8]) -> Option<Option<i32>> {
    if request.get(2) != Some(&LIST_REQUEST) {
        return None;
    }
    let list = ListRequest::parse(request)?;
    if !is_ranked_search(&list.filter) {
        return None;
    }
    searcher(&list.filter)
}

/// A search for anybody searching like the game (`dwc_mtype = 0`), as
/// RANKED's is.
fn is_ranked_search(filter: &str) -> bool {
    filter.contains(&format!("dwc_mtype = {RANKED_SEARCH}"))
}

fn answer(
    master: &Arc<Master>,
    activity: &Arc<Activity>,
    pairings: &Pairings,
    steer: Steer,
    request: &[u8],
    peer: SocketAddr,
) -> Option<Vec<u8>> {
    match request[2] {
        LIST_REQUEST => {
            let list = ListRequest::parse(request)?;
            let searcher = searcher(&list.filter);
            let sessions = master.sessions();
            let steering = match searcher {
                // A lookup of one host: a friend's, kept or not.
                None => Steering::None,
                Some(profile_id) => Steering::search(pairings, profile_id, &sessions)
                    .needing_discord(profile_id, steer.players)
                    .by_rules(&list.filter)
                    .by_skill(steer.skills),
            };
            let (reply, listed) = list.reply(&sessions, peer, &steering, searcher.flatten())?;
            if let Some(profile_id) = searcher {
                activity.search(profile_id, &list.filter, listed);
            }
            Some(crypt::encrypt(
                SECRET_KEY,
                &list.challenge,
                rand::random(),
                &reply,
            ))
        }
        SEND_MESSAGE_REQUEST => {
            send_message(master, activity, request, peer);
            None
        }
        kind => {
            debug!(target: "serverbrowser", %peer, kind, "not implemented yet");
            None
        }
    }
}

/// `SEND_MESSAGE_REQUEST`: a message, such as DWC's `SBCM` match commands
/// and NAT negotiation's cookie, for the game of the session at the public
/// address given. The master server delivers it; the client hears nothing.
/// Whether a match command reached its game goes to the activity.
fn send_message(master: &Arc<Master>, activity: &Arc<Activity>, request: &[u8], peer: SocketAddr) {
    let (Some(ip), Some(port), Some(message)) = (
        request.get(3..7),
        request.get(7..9),
        request
            .get(9..)
            .filter(|message| (1..=MAX_MESSAGE).contains(&message.len())),
    ) else {
        debug!(target: "serverbrowser", %peer, "bad message");
        return;
    };
    let to = SocketAddr::V4(SocketAddrV4::new(
        Ipv4Addr::new(ip[0], ip[1], ip[2], ip[3]),
        u16::from_be_bytes([port[0], port[1]]),
    ));
    let kind = match message {
        [0xFD, 0xFC, ..] => "NAT negotiation cookie",
        [b'S', b'B', b'C', b'M', ..] => "match command",
        _ => "other",
    };
    info!(target: "serverbrowser", %peer, %to, kind, "message");
    let command = match_command(message).map(|(command, from)| {
        let to_profile = master
            .session(to)
            .and_then(|session| session.field("dwc_pid")?.parse().ok());
        activity.command(from, to_profile, command, Via::ServerBrowser);
        (from, to_profile, command)
    });
    let (master, activity) = (master.clone(), activity.clone());
    let message = message.to_vec();
    tokio::spawn(async move {
        let acked = master.send_client_message(to, &message).await;
        if let Some((from, to_profile, command)) = command {
            activity.delivered(from, to_profile, command, acked);
            if !acked {
                info!(target: "serverbrowser", %to, command, "match command not acknowledged");
            }
        }
    });
}

/// A DWC match command's command byte and sender's profile.
fn match_command(message: &[u8]) -> Option<(u8, Option<i32>)> {
    let header = message.get(..MATCH_COMMAND_HEADER)?;
    if !header.starts_with(MATCH_COMMAND) {
        return None;
    }
    let profile = i32::from_le_bytes(header[16..20].try_into().ok()?);
    Some((header[8], (profile > 0).then_some(profile)))
}

/// The profile a search is by: the one its filter leaves out
/// (`dwc_pid != <pid>`). A lookup of one profile (`dwc_pid = <pid>`) is no
/// search: `None`.
fn searcher(filter: &str) -> Option<Option<i32>> {
    let filter = filter.trim();
    if filter.starts_with("dwc_pid =") && !filter.contains(" and ") {
        return None;
    }
    Some(filter.split_once("dwc_pid != ").and_then(|(_, rest)| {
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        rest[..end].parse().ok()
    }))
}

/// What a list holds besides what its filter says.
enum Steering {
    /// The filter alone: a lookup of one host.
    None,
    /// A search by a game in no match: no game kept for one, and where
    /// RANKED needs Discord only the games of these profiles' `ready`,
    /// Discord players' with their mariostrikers.gg profile. A ranked
    /// search's: only the games of its `rules` (`RR`; none: an older
    /// Recharged's, which meets only games without one), and by `skills`
    /// only those near its player's ELO.
    Unkept {
        kept: Vec<i32>,
        discord: Option<RankedPlayers>,
        rules: Option<Option<i64>>,
        skills: Option<Skills>,
    },
    /// A ranked search by a game in no match whose player has no Discord,
    /// where RANKED needs it: nothing.
    NoDiscord,
    /// A ranked search by a game in no match whose Discord player has no
    /// mariostrikers.gg profile, where RANKED needs it: nothing.
    NoSiteProfile,
    /// A search by a kept game whose set's other games are all ready: those
    /// games alone, by profile, which may be in another region group (`CO`)
    /// of the release.
    Only {
        others: Vec<i32>,
        region: Option<String>,
    },
    /// A search by a kept game while another game of its set is not ready:
    /// nothing.
    Nothing,
}

impl Steering {
    fn search(
        pairings: &Pairings,
        searcher: Option<i32>,
        sessions: &[(SocketAddr, Session)],
    ) -> Self {
        match searcher.map(|profile_id| pairings.search_visible_to(profile_id)) {
            Some(Visible::Only(others)) => Self::Only {
                others,
                // The searcher's own region group, from its heartbeat.
                region: sessions
                    .iter()
                    .find(|(_, session)| profile(session) == searcher)
                    .and_then(|(_, session)| session.field("CO"))
                    .map(str::to_owned),
            },
            Some(Visible::Nobody) => Self::Nothing,
            Some(Visible::Everyone) | None => Self::Unkept {
                kept: sessions
                    .iter()
                    .filter_map(|(_, session)| profile(session))
                    .filter(|&profile_id| pairings.search_kept(profile_id))
                    .collect(),
                discord: None,
                rules: None,
                skills: None,
            },
        }
    }

    /// A search by `searcher` in no match lists only the profiles `discord`
    /// has ready (Discord players' with their mariostrikers.gg profile), and
    /// nothing when the searcher is none of them. Without `discord`, or for a
    /// kept game, as it is.
    fn needing_discord(self, searcher: Option<i32>, discord: Option<RankedPlayers>) -> Self {
        match (self, discord) {
            (
                Self::Unkept {
                    kept,
                    rules,
                    skills,
                    ..
                },
                Some(players),
            ) => {
                let among = |profiles: &HashSet<i32>| {
                    searcher.is_some_and(|profile_id| profiles.contains(&profile_id))
                };
                if among(&players.ready) {
                    Self::Unkept {
                        kept,
                        discord: Some(players),
                        rules,
                        skills,
                    }
                } else if among(&players.without_site_profile) {
                    Self::NoSiteProfile
                } else {
                    Self::NoDiscord
                }
            }
            (steering, _) => steering,
        }
    }

    /// A ranked search with `filter` by a game in no match lists only the
    /// games that play RANKED by its rules: the `RR` its filter asks for;
    /// a search without one (an older Recharged) only the games without one.
    /// Another search, or a kept game's, as it is.
    fn by_rules(self, filter: &str) -> Self {
        match self {
            Self::Unkept {
                kept,
                discord,
                skills,
                ..
            } if is_ranked_search(filter) => Self::Unkept {
                kept,
                discord,
                rules: Some(searched_rules(filter)),
                skills,
            },
            steering => steering,
        }
    }

    /// A ranked search by a game in no match lists by `skills` (RANKED by
    /// skill) only the games near its player's ELO. Another search, or a
    /// kept game's, as it is.
    fn by_skill(self, skills: Option<Skills>) -> Self {
        match self {
            Self::Unkept {
                kept,
                discord,
                rules: Some(rules),
                ..
            } => Self::Unkept {
                kept,
                discord,
                rules: Some(rules),
                skills,
            },
            steering => steering,
        }
    }
}

/// The rules a search's filter asks for (`RR = <n>`, 0 for the game's
/// own), none from an older Recharged.
fn searched_rules(filter: &str) -> Option<i64> {
    filter
        .split_once(&format!("{RANKED_RULES} = "))
        .and_then(|(_, rest)| {
            let end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            rest[..end].parse().ok()
        })
}

/// The rules a session's game plays RANKED by (`RR`), none from an older
/// Recharged.
fn session_rules(session: &Session) -> Option<i64> {
    session
        .field(RANKED_RULES)
        .and_then(|rules| rules.parse().ok())
}

/// `RR` as the log says it.
fn rules_text(rules: Option<i64>) -> String {
    rules.map_or_else(|| "none".to_owned(), |rules| rules.to_string())
}

/// `SERVER_LIST_REQUEST`: after the length and type, the protocol and
/// encoding versions and the game's version, then NUL-terminated the game
/// listed and the game asking, the client's challenge, the filter and the
/// fields (`\name\name`), and the options.
#[derive(Debug, PartialEq)]
struct ListRequest {
    game: String,
    challenge: [u8; CHALLENGE_LEN],
    filter: String,
    fields: Vec<String>,
    options: u32,
}

impl ListRequest {
    fn parse(request: &[u8]) -> Option<Self> {
        let mut rest = request.get(9..)?;
        let game = text(&mut rest)?;
        let _asking = text(&mut rest)?;
        let (&challenge, after) = rest.split_first_chunk::<CHALLENGE_LEN>()?;
        rest = after;
        let filter = text(&mut rest)?;
        let fields = text(&mut rest)?;
        let options = u32::from_be_bytes(*rest.first_chunk::<4>()?);
        Some(Self {
            game,
            challenge,
            filter,
            fields: fields
                .split('\\')
                .filter(|field| !field.trim().is_empty())
                .map(str::to_owned)
                .collect(),
            options,
        })
    }

    /// The list, before encryption: the client's own address, the fields'
    /// names, no popular values, the matching sessions, and the end; and
    /// what it holds, with the other games in a ranked search that a search
    /// by `searcher` left out.
    fn reply(
        &self,
        sessions: &[(SocketAddr, Session)],
        peer: SocketAddr,
        steering: &Steering,
        searcher: Option<i32>,
    ) -> Option<(Vec<u8>, Listed)> {
        if self.game != crate::GAME_NAME {
            debug!(target: "serverbrowser", %peer, game = self.game, "list of another game");
            return None;
        }
        let SocketAddr::V4(client) = peer else {
            return None;
        };
        let mut out = client.ip().octets().to_vec();
        out.extend_from_slice(&client.port().to_be_bytes());
        if self.options & NO_SERVER_LIST != 0 {
            return Some((out, Listed::default()));
        }

        // The addresses are in the server's own bytes, not fields.
        let fields: Vec<&str> = self
            .fields
            .iter()
            .map(String::as_str)
            .filter(|field| {
                !matches!(*field, "publicip" | "publicport" | "localport")
                    && !field.starts_with("localip")
            })
            .collect();
        out.push(fields.len() as u8);
        for field in &fields {
            out.push(0); // A string.
            out.extend_from_slice(field.as_bytes());
            out.push(0);
        }
        out.push(0); // No popular values.

        let Selection { found, missed } = self.select(sessions, steering, searcher);
        let mut profiles: Vec<i32> = found
            .iter()
            .filter_map(|(_, session)| profile(session))
            .collect();
        profiles.sort_unstable();
        profiles.dedup();
        info!(
            target: "serverbrowser",
            %peer,
            filter = self.filter,
            found = found.len(),
            profiles = ?profiles,
            missed = %Misses(&missed),
            "list"
        );
        let count = found.len();
        for (address, session) in found {
            if let Some(server) = server(address, session, &fields) {
                out.extend_from_slice(&server);
            }
        }
        out.extend_from_slice(&LAST_SERVER);
        Some((
            out,
            Listed {
                count,
                profiles,
                missed,
            },
        ))
    }

    /// The game's sessions that pass the filter and the steering; none for a
    /// filter it does not understand.
    #[cfg(test)]
    fn matches<'a>(
        &self,
        sessions: &'a [(SocketAddr, Session)],
        steering: &Steering,
    ) -> Vec<(SocketAddr, &'a Session)> {
        self.select(sessions, steering, None).found
    }

    /// The game's sessions that pass the filter and the steering (none for a
    /// filter it does not understand), and for a search by `searcher` each
    /// other profile in a ranked search that none of them is, with why.
    fn select<'a>(
        &self,
        sessions: &'a [(SocketAddr, Session)],
        steering: &Steering,
        searcher: Option<i32>,
    ) -> Selection<'a> {
        let filter = Filter::parse(&self.filter);
        if filter.is_none() {
            debug!(target: "serverbrowser", filter = self.filter, "filter not understood");
        }
        let mut found = Vec::new();
        let mut missed: Vec<Miss> = Vec::new();
        for (address, session) in sessions {
            if session.field("gamename") != Some(crate::GAME_NAME) {
                continue;
            }
            let Some(skip) = skip(filter.as_ref(), steering, session) else {
                found.push((*address, session));
                continue;
            };
            if let (Some(searcher), Some(profile_id)) = (searcher, profile(session))
                && profile_id != searcher
                && session.field("dwc_mtype") == Some(RANKED_SEARCH)
                && !missed.iter().any(|miss| miss.profile_id == profile_id)
            {
                missed.push(Miss {
                    profile_id,
                    why: skip.describe(steering, session),
                });
            }
        }
        // A profile one of whose sessions is listed is not left out.
        missed.retain(|miss| {
            !found
                .iter()
                .any(|(_, session)| profile(session) == Some(miss.profile_id))
        });
        Selection { found, missed }
    }
}

/// What a list holds, and the games in a ranked search it left out.
struct Selection<'a> {
    found: Vec<(SocketAddr, &'a Session)>,
    missed: Vec<Miss>,
}

/// Why a search leaves out a session of this game.
enum Skip<'f> {
    /// The server does not understand the filter: it lists nothing.
    NotUnderstood,
    /// The searching game is kept for a set while another of its games is
    /// not ready.
    Waiting,
    /// The searching game is kept for a set this game is not one of.
    KeptFor,
    /// This game is kept for a set.
    Kept,
    /// The searching game's player has no Discord, which RANKED needs.
    NoDiscord,
    /// This game's player has no Discord, which RANKED needs.
    WithoutDiscord,
    /// The searching game's Discord player has no mariostrikers.gg profile
    /// (yet), which RANKED needs.
    NoSiteProfile,
    /// This game's Discord player has no mariostrikers.gg profile (yet).
    WithoutSiteProfile,
    /// This game plays RANKED by other rules than the searching game, or
    /// one of the two is an older Recharged (no `RR`).
    OtherRules,
    /// This game's player's ELO and the searching game's player's are
    /// further apart than the wider of their two searches' windows.
    Skill { mine: i64, theirs: i64, window: i64 },
    /// The session fails this part of the filter.
    Filter(Failed<'f>),
}

impl Skip<'_> {
    fn describe(&self, steering: &Steering, session: &Session) -> String {
        match self {
            Self::NotUnderstood => "the server does not understand the filter".to_owned(),
            Self::Waiting => {
                "the searching game is kept for a set whose other games are not all ready"
                    .to_owned()
            }
            Self::KeptFor => match steering {
                Steering::Only { others, .. } if others.len() == 1 => {
                    format!("the searching game is kept for a set against {}", others[0])
                }
                Steering::Only { others, .. } => {
                    let others: Vec<String> = others.iter().map(i32::to_string).collect();
                    format!(
                        "the searching game is kept for a set with {}",
                        others.join(", ")
                    )
                }
                _ => "the searching game is kept for a set".to_owned(),
            },
            Self::Kept => "kept for a set: only the searches of its set's games list it".to_owned(),
            Self::NoDiscord => {
                "the searching game's player has no Discord, which RANKED needs".to_owned()
            }
            Self::WithoutDiscord => "its player has no Discord, which RANKED needs".to_owned(),
            Self::NoSiteProfile => "the searching game's player has no mariostrikers.gg profile \
                                    (yet), which RANKED needs"
                .to_owned(),
            Self::WithoutSiteProfile => {
                "its player has no mariostrikers.gg profile (yet), which RANKED needs".to_owned()
            }
            Self::OtherRules => {
                let searched = match steering {
                    Steering::Unkept {
                        rules: Some(rules), ..
                    } => *rules,
                    _ => None,
                };
                format!(
                    "it plays RANKED by other rules ({RANKED_RULES} {}, the search's {})",
                    rules_text(session_rules(session)),
                    rules_text(searched)
                )
            }
            Self::Skill {
                mine,
                theirs,
                window,
            } => format!(
                "its player's ELO {theirs} is more than {window} from the searching player's \
                 {mine} (RANKED by skill)"
            ),
            Self::Filter(failed) => failed.describe(seen(steering, session)),
        }
    }
}

/// Why a search with `filter` (none: not understood) and `steering` leaves
/// out a session of this game; none when it lists it.
fn skip<'f>(
    filter: Option<&'f Filter>,
    steering: &Steering,
    session: &Session,
) -> Option<Skip<'f>> {
    let Some(filter) = filter else {
        return Some(Skip::NotUnderstood);
    };
    match steering {
        Steering::Nothing => return Some(Skip::Waiting),
        Steering::Only { others, .. }
            if !profile(session).is_some_and(|profile_id| others.contains(&profile_id)) =>
        {
            return Some(Skip::KeptFor);
        }
        Steering::NoDiscord => return Some(Skip::NoDiscord),
        Steering::NoSiteProfile => return Some(Skip::NoSiteProfile),
        Steering::Unkept { kept, .. } if profile(session).is_some_and(|p| kept.contains(&p)) => {
            return Some(Skip::Kept);
        }
        _ => {}
    }
    if let Some(failed) = filter.failed(seen(steering, session)) {
        return Some(Skip::Filter(failed));
    }
    match steering {
        Steering::Unkept {
            discord: Some(players),
            ..
        } if !profile(session).is_some_and(|p| players.ready.contains(&p)) => Some(
            if profile(session).is_some_and(|p| players.without_site_profile.contains(&p)) {
                Skip::WithoutSiteProfile
            } else {
                Skip::WithoutDiscord
            },
        ),
        Steering::Unkept {
            rules: Some(rules), ..
        } if session_rules(session) != *rules => Some(Skip::OtherRules),
        Steering::Unkept {
            skills: Some(skills),
            ..
        } => profile(session)
            .and_then(|profile_id| skills.apart(profile_id))
            .map(|(mine, theirs, window)| Skip::Skill {
                mine,
                theirs,
                window,
            }),
        _ => None,
    }
}

/// A session's fields as a search sees them: a kept game's search takes its
/// set's other games as in its own region group (`CO`).
fn seen<'s>(steering: &'s Steering, session: &'s Session) -> impl Fn(&str) -> Option<&'s str> {
    move |name| match (name, steering) {
        (
            "CO",
            Steering::Only {
                region: Some(region),
                ..
            },
        ) => Some(region.as_str()),
        _ => session.field(name),
    }
}

/// A session's profile, from its heartbeat's `dwc_pid`.
fn profile(session: &Session) -> Option<i32> {
    session.field("dwc_pid")?.parse().ok()
}

/// Left-out games for the log: `<pid>: <why>; …`, `none` for none.
struct Misses<'m>(&'m [Miss]);

impl std::fmt::Display for Misses<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0.is_empty() {
            return f.write_str("none");
        }
        for (at, miss) in self.0.iter().enumerate() {
            if at > 0 {
                f.write_str("; ")?;
            }
            write!(f, "{}: {}", miss.profile_id, miss.why)?;
        }
        Ok(())
    }
}

/// Whether a ranked search by `searcher` with `filter` lists `session` now,
/// as the server browser would answer it with the games' `sessions` and
/// the sets' `pairings`: `None` when it does, else why not.
pub fn explain(
    pairings: &Pairings,
    sessions: &[(SocketAddr, Session)],
    searcher: i32,
    filter: &str,
    session: &Session,
) -> Option<String> {
    if session.field("gamename") != Some(crate::GAME_NAME) {
        return Some("a session of another game".to_owned());
    }
    let steering = Steering::search(pairings, Some(searcher), sessions).by_rules(filter);
    let filter = Filter::parse(filter);
    skip(filter.as_ref(), &steering, session).map(|skip| skip.describe(&steering, session))
}

/// The WFC profiles in the game's own RANKED search for one player that a
/// RANKED search by a game of `version` (`AP`, the online version word)
/// playing by `rules` (`RR`, 0 the game's own) would list now, with the
/// games' `sessions` and the sets' `pairings`: no game kept for a set, and
/// only as the filter of such a search asks (`NetworkLobby.cpp`; `CO` 0, the
/// group of every game on a PC, which has no Wii address). Not by Discord or
/// skill: their gates are the caller's.
pub fn ranked_searchers(
    pairings: &Pairings,
    sessions: &[(SocketAddr, Session)],
    version: u32,
    rules: i64,
) -> Vec<i32> {
    let filter = format!(
        "dwc_mver = 3 and maxplayers = 1 and numplayers < 1 and dwc_mtype = {RANKED_SEARCH} \
         and dwc_mresv != dwc_pid and (AP = {version} and GT = 0 and CO = 0 \
         and {RANKED_RULES} = {rules})"
    );
    let steering = Steering::search(pairings, None, sessions).by_rules(&filter);
    let filter = Filter::parse(&filter);
    let mut profiles: Vec<i32> = sessions
        .iter()
        .filter(|(_, session)| {
            session.field("gamename") == Some(crate::GAME_NAME)
                && skip(filter.as_ref(), &steering, session).is_none()
        })
        .filter_map(|(_, session)| profile(session))
        .collect();
    profiles.sort_unstable();
    profiles.dedup();
    profiles
}

/// Takes a NUL-terminated text off the front of `rest`.
fn text(rest: &mut &[u8]) -> Option<String> {
    let end = rest.iter().position(|&byte| byte == 0)?;
    let text = String::from_utf8_lossy(&rest[..end]).into_owned();
    *rest = &rest[end + 1..];
    Some(text)
}

/// A session in the list: its flags, its public address (where its
/// heartbeats come from), its local one, and the fields asked for.
fn server(address: SocketAddr, session: &Session, fields: &[&str]) -> Option<Vec<u8>> {
    let SocketAddr::V4(public) = address else {
        return None;
    };
    let local_ip: Ipv4Addr = session.field("localip0")?.parse().ok()?;
    let local_port: u16 = session.field("localport")?.parse().ok()?;
    let mut flags = HAS_KEYS | NONSTANDARD_PORT | PRIVATE_IP | NONSTANDARD_PRIVATE_PORT | ICMP_IP;
    if session.field("natneg").is_some_and(|natneg| natneg != "0") {
        flags |= CONNECT_NEGOTIATE;
    }
    let mut out = vec![flags];
    out.extend_from_slice(&public.ip().octets());
    out.extend_from_slice(&public.port().to_be_bytes());
    out.extend_from_slice(&local_ip.octets());
    out.extend_from_slice(&local_port.to_be_bytes());
    out.extend_from_slice(&[0; 4]); // No ICMP address.
    for field in fields {
        out.push(STRING_VALUE);
        out.extend_from_slice(session.field(field).unwrap_or_default().as_bytes());
        out.push(0);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pairing::Seat;
    use std::collections::HashMap;

    /// The port's request for its host's session, as the server received it.
    const LOOKUP: &[u8] = b"\x00\x8d\x00\x01\x03\x00\x00\x00\x00mschargedwii\x00mschargedwii\x00Y];98goldwc_pid = 1000000000\x00\\numplayers\\maxplayers\\dwc_pid\\dwc_mtype\\dwc_mresv\\dwc_mver\\dwc_eval\x00\x00\x00\x00\x80\x06\x00\x00\x00";
    /// A ranked search, as player 1 sent it.
    const RANKED: &str = "dwc_mver = 3 and dwc_pid != 1000000000 and maxplayers = 1 and numplayers < 1 and dwc_mtype = 0 and dwc_mresv != dwc_pid and (AP = 463715253 and GT = 0 and CO = 0)";
    /// Player 2's heartbeat while it searched.
    const SEARCHING: &[u8] = b"\x03\x5c\xd6s\x9flocalip0\x00192.168.1.131\x00localport\x0053103\x00natneg\x001\x00statechanged\x001\x00gamename\x00mschargedwii\x00publicip\x00-1062731389\x00publicport\x0053103\x00numplayers\x000\x00maxplayers\x001\x00dwc_pid\x001000000001\x00dwc_mtype\x000\x00dwc_mresv\x000\x00dwc_mver\x003\x00dwc_eval\x001\x00GT\x000\x00PI\x001000000001\x00AP\x00463715253\x00PT\x000\x00CO\x000\x00\x00\x00\x00\x00\x00\x00\x00";
    /// The host's heartbeat once its friend reserved a place.
    const HOSTING: &[u8] = b"\x03-\x1e\xa3\x05localip0\x00192.168.1.131\x00localport\x0051021\x00natneg\x001\x00statechanged\x001\x00gamename\x00mschargedwii\x00publicip\x00-1408172031\x00publicport\x0044719\x00numplayers\x000\x00maxplayers\x001\x00dwc_pid\x001000000000\x00dwc_mtype\x002\x00dwc_mresv\x001000000001\x00dwc_mver\x003\x00dwc_eval\x001\x00\x00\x00\x00\x00\x00\x00\x00";

    fn host() -> SocketAddr {
        "172.17.0.1:44719".parse().unwrap()
    }

    fn client() -> SocketAddr {
        "172.17.0.1:37418".parse().unwrap()
    }

    #[test]
    fn list_requests_are_read() {
        let request = ListRequest::parse(LOOKUP).unwrap();
        assert_eq!(request.game, "mschargedwii");
        assert_eq!(&request.challenge, b"Y];98gol");
        assert_eq!(request.filter, "dwc_pid = 1000000000");
        assert_eq!(
            request.fields,
            [
                "numplayers",
                "maxplayers",
                "dwc_pid",
                "dwc_mtype",
                "dwc_mresv",
                "dwc_mver",
                "dwc_eval"
            ]
        );
        assert_eq!(request.options, 0x80);
    }

    #[test]
    fn a_lookup_lists_the_hosts_session() {
        let master = Master::default();
        master.answer(HOSTING, host());
        let (reply, found) = ListRequest::parse(LOOKUP)
            .unwrap()
            .reply(&master.sessions(), client(), &Steering::None, None)
            .unwrap();
        assert_eq!((found.count, found.profiles), (1, vec![1000000000]));

        let mut expected = vec![172, 17, 0, 1, 0x92, 0x2A, 7];
        for field in [
            "numplayers",
            "maxplayers",
            "dwc_pid",
            "dwc_mtype",
            "dwc_mresv",
            "dwc_mver",
            "dwc_eval",
        ] {
            expected.push(0);
            expected.extend_from_slice(field.as_bytes());
            expected.push(0);
        }
        expected.push(0);
        // Every flag but unsolicited UDP and full rules: 0x7E.
        expected.extend_from_slice(&[
            0x7E, 172, 17, 0, 1, 0xAE, 0xAF, 192, 168, 1, 131, 0xC7, 0x4D, 0, 0, 0, 0,
        ]);
        for value in ["0", "1", "1000000000", "2", "1000000001", "3", "1"] {
            expected.push(0xFF);
            expected.extend_from_slice(value.as_bytes());
            expected.push(0);
        }
        expected.extend_from_slice(&LAST_SERVER);
        assert_eq!(reply, expected);
    }

    #[test]
    fn a_ranked_search_lists_the_other_searching_game() {
        let master = Master::default();
        let searching: SocketAddr = "192.168.1.131:53103".parse().unwrap();
        master.answer(SEARCHING, searching);
        master.answer(HOSTING, host());
        let request = ListRequest {
            filter: RANKED.to_owned(),
            ..ListRequest::parse(LOOKUP).unwrap()
        };
        let sessions = master.sessions();
        let found = request.matches(&sessions, &Steering::None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, searching);

        // The same search from player 2 finds nothing: it skips itself.
        let own = ListRequest {
            filter: RANKED.replace("1000000000", "1000000001"),
            ..request
        };
        assert_eq!(own.matches(&sessions, &Steering::None).len(), 0);
    }

    /// `bytes` with each `from` replaced by `to`, of the same length.
    fn replace(bytes: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
        let mut out = bytes.to_vec();
        let mut at = 0;
        while let Some(found) = out[at..]
            .windows(from.len())
            .position(|window| window == from)
        {
            out[at + found..at + found + to.len()].copy_from_slice(to);
            at += found + to.len();
        }
        out
    }

    #[test]
    fn games_kept_for_a_match_see_only_each_other() {
        let master = Master::default();
        // Player 2 searching, as captured; player 3 searching in the same
        // region group; player 1 searching in another one.
        let player_2: SocketAddr = "192.168.1.131:53103".parse().unwrap();
        master.answer(SEARCHING, player_2);
        let player_3: SocketAddr = "192.168.1.133:53105".parse().unwrap();
        master.answer(&replace(SEARCHING, b"1000000001", b"1000000002"), player_3);
        let player_1: SocketAddr = "192.168.1.132:53104".parse().unwrap();
        let own = replace(
            &replace(SEARCHING, b"1000000001", b"1000000000"),
            b"CO\x000",
            b"CO\x002",
        );
        master.answer(&own, player_1);
        let sessions = master.sessions();
        let found = |profile_id: i32, pairings: &Pairings| -> Vec<SocketAddr> {
            let region = if profile_id == 1000000000 {
                "CO = 2"
            } else {
                "CO = 0"
            };
            let request = ListRequest {
                filter: RANKED
                    .replace("1000000000", &profile_id.to_string())
                    .replace("CO = 0", region),
                ..ListRequest::parse(LOOKUP).unwrap()
            };
            let steering = Steering::search(pairings, Some(profile_id), &sessions);
            let mut found: Vec<SocketAddr> = request
                .matches(&sessions, &steering)
                .into_iter()
                .map(|(address, _)| address)
                .collect();
            found.sort();
            found
        };

        // Without matches, the region groups keep them apart.
        let pairings = Pairings::default();
        assert!(found(1000000000, &pairings).is_empty());
        assert_eq!(found(1000000002, &pairings), [player_2]);

        // Player 2 is ready for a match whose other game is not: nobody
        // finds it, and it finds nobody.
        pairings.ready_one_on_one(7, 0, 1000000001, "R4QE");
        assert!(found(1000000002, &pairings).is_empty());
        assert!(found(1000000001, &pairings).is_empty());

        // Player 1, its opponent, is ready too: they find each other across
        // the region groups, and player 3 still finds neither.
        pairings.ready_one_on_one(7, 1, 1000000000, "R4QE");
        assert_eq!(found(1000000000, &pairings), [player_2]);
        assert_eq!(found(1000000001, &pairings), [player_1]);
        assert!(found(1000000002, &pairings).is_empty());

        pairings.end(7);
        assert_eq!(found(1000000002, &pairings), [player_2]);
    }

    /// A set between two parties of two has four games: once all are ready,
    /// each one's search lists the three others, whatever region group each
    /// is in, as long as DWC's own filter takes them (a match of as many
    /// games, with a place left); nobody else's lists them.
    #[test]
    fn the_games_of_a_party_set_see_all_the_others() {
        let master = Master::default();
        // Searching for a match of four: three others wanted.
        let four = replace(SEARCHING, b"maxplayers\x001", b"maxplayers\x003");
        let games: [(&[u8], &str); 5] = [
            (b"1000000000", "0"),
            (b"1000000001", "1"),
            (b"1000000002", "2"),
            (b"1000000003", "0"),
            (b"1000000004", "0"),
        ];
        let mut addresses = Vec::new();
        for (at, (profile_id, region)) in games.iter().enumerate() {
            let heartbeat = replace(
                &replace(&four, b"1000000001", profile_id),
                b"CO\x000",
                format!("CO\x00{region}").as_bytes(),
            );
            let address: SocketAddr = format!("192.168.1.{}:53103", 130 + at).parse().unwrap();
            master.answer(&heartbeat, address);
            addresses.push(address);
        }
        let found = |at: usize, pairings: &Pairings| -> Vec<SocketAddr> {
            let sessions = master.sessions();
            let profile_id: i32 = 1000000000 + at as i32;
            let request = ListRequest {
                filter: RANKED
                    .replace("1000000000", &profile_id.to_string())
                    .replace(
                        "maxplayers = 1 and numplayers < 1",
                        "maxplayers = 3 and numplayers < 3",
                    )
                    .replace("CO = 0", &format!("CO = {}", games[at].1)),
                ..ListRequest::parse(LOOKUP).unwrap()
            };
            let steering = Steering::search(pairings, Some(profile_id), &sessions);
            let mut found: Vec<SocketAddr> = request
                .matches(&sessions, &steering)
                .into_iter()
                .map(|(address, _)| address)
                .collect();
            found.sort();
            found
        };

        // Without sets, the region groups keep them apart.
        let pairings = Pairings::default();
        assert_eq!(found(0, &pairings), [addresses[3], addresses[4]]);
        assert!(found(1, &pairings).is_empty());

        // Three of the set's four games are ready: they find nobody, and
        // nobody finds them.
        let seats = [
            Seat::leader(0),
            Seat::leader(1),
            Seat::partner(0),
            Seat::partner(1),
        ];
        for (profile_id, &seat) in (1000000000..).zip(&seats[..3]) {
            pairings.ready(7, seat, [2, 2], profile_id, "R4QE");
        }
        assert!(found(0, &pairings).is_empty());
        assert!(found(2, &pairings).is_empty());
        assert_eq!(found(4, &pairings), [addresses[3]]);

        // The fourth is ready: each finds the three others, across the
        // region groups; the game outside the set finds none of them.
        pairings.ready(7, seats[3], [2, 2], 1000000003, "R4QE");
        for at in 0..4 {
            let others: Vec<SocketAddr> = (0..4)
                .filter(|&other| other != at)
                .map(|other| addresses[other])
                .collect();
            assert_eq!(found(at, &pairings), others, "game {at}");
        }
        assert!(found(4, &pairings).is_empty());

        // DWC's own filter still applies: a game with no place left is not
        // listed.
        let full = replace(
            &replace(&four, b"1000000001", b"1000000003"),
            b"numplayers\x000",
            b"numplayers\x003",
        );
        master.answer(&full, addresses[3]);
        assert_eq!(found(0, &pairings), [addresses[1], addresses[2]]);

        pairings.end(7);
        assert_eq!(found(4, &pairings), [addresses[0]]);
    }

    #[test]
    fn where_ranked_needs_discord_only_discord_players_meet_outside_a_match() {
        let master = Master::default();
        // Player 2 and player 3 searching in the same region group.
        let player_2: SocketAddr = "192.168.1.131:53103".parse().unwrap();
        master.answer(SEARCHING, player_2);
        let player_3: SocketAddr = "192.168.1.133:53105".parse().unwrap();
        master.answer(&replace(SEARCHING, b"1000000001", b"1000000002"), player_3);
        let sessions = master.sessions();
        let request = ListRequest {
            filter: RANKED.replace("1000000000", "1000000002"),
            ..ListRequest::parse(LOOKUP).unwrap()
        };
        assert!(is_ranked_search(&request.filter));
        assert!(!is_ranked_search(
            &ListRequest::parse(LOOKUP).unwrap().filter
        ));
        let listed_with = |pairings: &Pairings, discord: &[i32], no_site: &[i32]| {
            let players = RankedPlayers {
                ready: discord.iter().copied().collect(),
                without_site_profile: no_site.iter().copied().collect(),
            };
            let steering = Steering::search(pairings, Some(1000000002), &sessions)
                .needing_discord(Some(1000000002), Some(players));
            request
                .reply(&sessions, client(), &steering, Some(1000000002))
                .unwrap()
                .1
        };
        let listed = |pairings: &Pairings, discord: &[i32]| listed_with(pairings, discord, &[]);

        let pairings = Pairings::default();
        let both = listed(&pairings, &[1000000001, 1000000002]);
        assert_eq!(both.profiles, [1000000001]);
        // Player 2 has no Discord: player 3 finds nobody, and the log says why.
        let without = listed(&pairings, &[1000000002]);
        assert_eq!(without.count, 0);
        assert_eq!(
            without.missed[0].why,
            "its player has no Discord, which RANKED needs"
        );
        // Player 3 has none: it finds nobody either.
        let searcher_without = listed(&pairings, &[1000000001]);
        assert_eq!(searcher_without.count, 0);
        assert_eq!(
            searcher_without.missed[0].why,
            "the searching game's player has no Discord, which RANKED needs"
        );
        // Discord players without their mariostrikers.gg profile: the same,
        // with that reason.
        let without_site = listed_with(&pairings, &[1000000002], &[1000000001]);
        assert_eq!(without_site.count, 0);
        assert_eq!(
            without_site.missed[0].why,
            "its player has no mariostrikers.gg profile (yet), which RANKED needs"
        );
        let searcher_without_site = listed_with(&pairings, &[1000000001], &[1000000002]);
        assert_eq!(searcher_without_site.count, 0);
        assert_eq!(
            searcher_without_site.missed[0].why,
            "the searching game's player has no mariostrikers.gg profile (yet), which RANKED needs"
        );

        // Games kept for a match meet whoever their players are.
        pairings.ready_one_on_one(7, 0, 1000000001, "R4QE");
        pairings.ready_one_on_one(7, 1, 1000000002, "R4QE");
        assert_eq!(listed(&pairings, &[]).profiles, [1000000001]);
    }

    #[test]
    fn a_search_says_why_it_left_out_the_other_searching_games() {
        let master = Master::default();
        master.answer(
            &replace(SEARCHING, b"CO\x000", b"CO\x001"),
            "192.168.1.131:53103".parse().unwrap(),
        );
        // A host is in no ranked search: no reason for it.
        master.answer(HOSTING, host());
        let sessions = master.sessions();
        let request = ListRequest {
            filter: RANKED.to_owned(),
            ..ListRequest::parse(LOOKUP).unwrap()
        };
        let listed = |steering: &Steering| {
            request
                .reply(&sessions, client(), steering, Some(1000000000))
                .unwrap()
                .1
        };

        let free = listed(&Steering::Unkept {
            kept: Vec::new(),
            discord: None,
            rules: None,
            skills: None,
        });
        assert_eq!((free.count, free.profiles.len()), (0, 0));
        assert_eq!(
            free.missed,
            [Miss {
                profile_id: 1000000001,
                why: "CO = 0 (CO is 1)".to_owned(),
            }]
        );
        let kept = listed(&Steering::Unkept {
            kept: vec![1000000001],
            discord: None,
            rules: None,
            skills: None,
        });
        assert_eq!(
            kept.missed[0].why,
            "kept for a set: only the searches of its set's games list it"
        );
        let waiting = listed(&Steering::Nothing);
        assert_eq!(
            waiting.missed[0].why,
            "the searching game is kept for a set whose other games are not all ready"
        );

        // A lookup of one host says nothing about the others.
        let lookup = ListRequest::parse(LOOKUP).unwrap();
        let (_, found) = lookup
            .reply(&sessions, client(), &Steering::None, None)
            .unwrap();
        assert!(found.missed.is_empty());
    }

    #[test]
    fn ranked_searches_meet_only_games_with_their_rules() {
        let master = Master::default();
        // Player 2 searching as captured, an older Recharged (no RR); player
        // 3 by the official rules 12345, player 4 by 67890, player 5 by the
        // game's own (0).
        let player_2: SocketAddr = "192.168.1.131:53103".parse().unwrap();
        master.answer(SEARCHING, player_2);
        let official = |profile: &[u8], rules: &[u8]| {
            let mut heartbeat = replace(SEARCHING, b"1000000001", profile);
            let end = heartbeat.len() - 7;
            let field = [b"RR\x00".as_slice(), rules, b"\x00"].concat();
            heartbeat.splice(end..end, field);
            heartbeat
        };
        let player_3: SocketAddr = "192.168.1.133:53105".parse().unwrap();
        master.answer(&official(b"1000000002", b"12345"), player_3);
        let player_4: SocketAddr = "192.168.1.134:53106".parse().unwrap();
        master.answer(&official(b"1000000003", b"67890"), player_4);
        let player_5: SocketAddr = "192.168.1.135:53107".parse().unwrap();
        master.answer(&official(b"1000000004", b"0"), player_5);
        let sessions = master.sessions();
        let pairings = Pairings::default();
        let found = |rules: Option<&str>| {
            let filter = match rules {
                Some(rules) => RANKED.replace("CO = 0", &format!("CO = 0 and RR = {rules}")),
                None => RANKED.to_owned(),
            };
            let request = ListRequest {
                filter: filter.clone(),
                ..ListRequest::parse(LOOKUP).unwrap()
            };
            let steering =
                Steering::search(&pairings, Some(1000000000), &sessions).by_rules(&filter);
            request
                .reply(&sessions, client(), &steering, Some(1000000000))
                .unwrap()
                .1
        };

        assert_eq!(searched_rules(RANKED), None);
        // An older Recharged's search meets only player 2, the other older
        // one; a search by the game's own rules only player 5; by the
        // official ones, only their game.
        let older = found(None);
        assert_eq!(older.profiles, [1000000001]);
        assert!(older.missed.iter().any(|miss| miss.profile_id == 1000000004
            && miss.why == "it plays RANKED by other rules (RR 0, the search's none)"));
        // (The other rules fail its filter already; the older games lack RR.)
        assert_eq!(found(Some("0")).profiles, [1000000004]);
        assert_eq!(found(Some("12345")).profiles, [1000000002]);
        assert_eq!(found(Some("67890")).profiles, [1000000003]);
        assert!(found(Some("1")).profiles.is_empty());

        // Games kept for a match meet whatever their rules.
        pairings.ready_one_on_one(7, 0, 1000000000, "R4QE");
        pairings.ready_one_on_one(7, 1, 1000000002, "R4QE");
        assert_eq!(found(None).profiles, [1000000002]);
    }

    #[test]
    fn ranked_searchers_are_those_a_search_would_list() {
        let master = Master::default();
        // Recharged's games (protocol 2) searching: player 2 by the game's
        // own rules, player 3 by the official rules 12345, player 4 by them
        // with two players at one console, player 5 in a game already
        // connected; player 6 an original Wii; a friend's host.
        let recharged = |pid: &str, rules: &str, players: &str, couch: &str| {
            let mut heartbeat = b"\x03\x5c\xd6s\x9f".to_vec();
            for (name, value) in [
                ("localip0", "192.168.1.131"),
                ("localport", "53103"),
                ("gamename", "mschargedwii"),
                ("numplayers", players),
                ("maxplayers", "1"),
                ("dwc_pid", pid),
                ("dwc_mtype", "0"),
                ("dwc_mresv", "0"),
                ("dwc_mver", "3"),
                ("GT", couch),
                ("AP", "1380122626"),
                ("CO", "0"),
                ("RR", rules),
            ] {
                for part in [name, value] {
                    heartbeat.extend_from_slice(part.as_bytes());
                    heartbeat.push(0);
                }
            }
            heartbeat.extend_from_slice(&[0; 3]);
            heartbeat
        };
        let at = |port: u16| SocketAddr::from(([192, 168, 1, 131], port));
        master.answer(&recharged("1000000001", "0", "0", "0"), at(53102));
        master.answer(&recharged("1000000002", "12345", "0", "0"), at(53103));
        master.answer(&recharged("1000000003", "12345", "0", "2"), at(53104));
        master.answer(&recharged("1000000004", "12345", "1", "0"), at(53105));
        master.answer(&replace(SEARCHING, b"1000000001", b"1000000005"), at(53106));
        master.answer(HOSTING, host());
        let sessions = master.sessions();
        let pairings = Pairings::default();

        assert_eq!(
            ranked_searchers(&pairings, &sessions, 1380122626, 0),
            [1000000001]
        );
        assert_eq!(
            ranked_searchers(&pairings, &sessions, 1380122626, 12345),
            [1000000002]
        );
        // Another protocol meets none of them.
        assert!(ranked_searchers(&pairings, &sessions, 1380122627, 12345).is_empty());

        // A game kept for a set is nobody's to meet.
        pairings.ready_one_on_one(7, 0, 1000000002, "R4QE");
        assert!(ranked_searchers(&pairings, &sessions, 1380122626, 12345).is_empty());
    }

    #[test]
    fn ranked_searches_meet_by_skill() {
        let master = Master::default();
        // Players 2, 3 and 4 searching (older Recharged, as captured).
        let addresses: [SocketAddr; 3] = [
            "192.168.1.131:53103".parse().unwrap(),
            "192.168.1.133:53105".parse().unwrap(),
            "192.168.1.134:53106".parse().unwrap(),
        ];
        for (n, address) in addresses.into_iter().enumerate() {
            let profile = format!("100000000{}", n + 1);
            master.answer(
                &replace(SEARCHING, b"1000000001", profile.as_bytes()),
                address,
            );
        }
        let sessions = master.sessions();
        let pairings = Pairings::default();
        let found = |skills: Option<Skills>| {
            let request = ListRequest {
                filter: RANKED.to_owned(),
                ..ListRequest::parse(LOOKUP).unwrap()
            };
            let steering = Steering::search(&pairings, Some(1000000000), &sessions)
                .by_rules(RANKED)
                .by_skill(skills);
            request
                .reply(&sessions, client(), &steering, Some(1000000000))
                .unwrap()
                .1
        };
        // The searcher's player is at 1000; 2's at 1090, 3's at 1400, and
        // 4's has none. All searches are new: 100 apart at most.
        let skills = Skills {
            searcher: 1000000000,
            elos: HashMap::from([(1000000000, 1000), (1000000001, 1090), (1000000002, 1400)]),
            windows: HashMap::new(),
        };
        let listed = found(Some(skills.clone()));
        assert_eq!(listed.profiles, [1000000001, 1000000003]);
        assert_eq!(
            listed.missed,
            [Miss {
                profile_id: 1000000002,
                why: "its player's ELO 1400 is more than 100 from the searching player's 1000 \
                      (RANKED by skill)"
                    .to_owned(),
            }]
        );
        // 3 searched for a minute: anybody meets them.
        let open = Skills {
            windows: HashMap::from([(1000000002, None)]),
            ..skills
        };
        assert_eq!(found(Some(open)).profiles.len(), 3);
        // Switched off: as before.
        assert_eq!(found(None).profiles.len(), 3);

        // Games kept for a match meet whatever their skill.
        pairings.ready_one_on_one(7, 0, 1000000000, "R4QE");
        pairings.ready_one_on_one(7, 1, 1000000002, "R4QE");
        let far = Skills {
            searcher: 1000000000,
            elos: HashMap::from([(1000000000, 1000), (1000000002, 1400)]),
            windows: HashMap::new(),
        };
        assert_eq!(found(Some(far)).profiles, [1000000002]);
    }

    #[test]
    fn searches_are_by_the_profile_they_leave_out() {
        assert_eq!(searcher(RANKED), Some(Some(1000000000)));
        assert_eq!(searcher("dwc_pid = 1000000000"), None);
        assert_eq!(searcher(" numplayers < 2 "), Some(None));
    }

    #[test]
    fn match_commands_give_their_command_and_sender() {
        // A TELL_ADDR from profile 1000000001, as the port sent it.
        let message = b"SBCM\x03\x00\x00\x00\x06\x08\x5b\xa3\xac\x11\x00\x01\x01\xca\x9a\x3b\xc0\xa8\x01\x83\x2a\xdf\x00\x00";
        assert_eq!(match_command(message), Some((0x06, Some(1000000001))));
        assert_eq!(match_command(b"\xfd\xfc\x1e\x66\x6a\xb2\x03\x00"), None);
        assert_eq!(match_command(b"SBCM\x03"), None);
    }

    #[test]
    fn other_filters_find_nothing() {
        let master = Master::default();
        master.answer(HOSTING, host());
        let request = ListRequest::parse(LOOKUP).unwrap();
        for filter in [
            "dwc_pid = 1000000001",
            "dwc_mver = 3 and dwc_mtype = 0",
            "dwc_pid =",
        ] {
            let request = ListRequest {
                filter: filter.to_owned(),
                ..ListRequest::parse(LOOKUP).unwrap()
            };
            let (reply, _) = request
                .reply(&master.sessions(), client(), &Steering::None, None)
                .unwrap();
            assert!(reply.ends_with(&[0, 0, 0xFF, 0xFF, 0xFF, 0xFF]), "{filter}");
            assert_eq!(
                request.matches(&master.sessions(), &Steering::None).len(),
                0,
                "{filter}"
            );
        }
        let other_game = ListRequest {
            game: "othergame".to_owned(),
            ..request
        };
        assert_eq!(
            other_game
                .reply(&master.sessions(), client(), &Steering::None, None)
                .map(|(reply, _)| reply),
            None
        );
    }
}
