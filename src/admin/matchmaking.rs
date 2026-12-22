//! The Matchmaking page: the master server's sessions, one per game that
//! sends heartbeats, and what each is doing in matchmaking (docs/login.md,
//! "Sessions" and "Filters"). DWC adds its keys to the heartbeats once
//! matchmaking starts; before that a session is only online. Then the latest
//! searches, match commands and NAT negotiations ([`Activity`]), and the
//! RANKED queue, which lives in the database: its players show up in the
//! sessions only once their games go to RANKED for an offer ([`queue`]).

use std::{collections::HashMap, net::SocketAddr};

use serde::Serialize;
use sqlx::{PgConnection, PgPool};
use time::OffsetDateTime;

use super::{page::snapshot, queue};
use crate::{
    activity::{Activity, Event, What},
    gpcm::Gpcm,
    master::{Master, Session},
    pairing::Pairings,
};

/// Events the page shows, the latest (a set's timeline reads further back).
const SHOWN_EVENTS: usize = 100;

/// DWC's `dwc_mtype` (`dwc_match.h`): a ranked search, a search among
/// friends, hosting a friend battle, joining one.
const ANYBODY: u8 = 0;
const JOINING: u8 = 3;

/// The services the page reads, besides the database.
pub struct Services<'a> {
    /// Who is in the game's own online matchmaking or match, for the queue.
    pub gpcm: &'a Gpcm,
    pub master: &'a Master,
    pub activity: &'a Activity,
    /// The games kept for sets and for the queue's offers.
    pub pairings: &'a Pairings,
}

#[derive(Serialize)]
pub struct Matchmaking {
    totals: Totals,
    /// Matchmaking first, then the games heard from last.
    sessions: Vec<Game>,
    /// The latest first.
    activity: Vec<Event>,
    /// The Mii names of the profiles in the activity, and the names of
    /// the Recharged players they are bound to.
    names: HashMap<i32, String>,
    players: HashMap<i32, String>,
    queue: queue::Queue,
}

#[derive(Serialize)]
pub struct Totals {
    /// Games sending heartbeats.
    sessions: usize,
    /// In a ranked search.
    searching: usize,
    /// Searching among friends, hosting a friend battle or joining one.
    with_friends: usize,
    /// In the RANKED queue.
    queued: i64,
}

#[derive(Serialize)]
struct Game {
    /// Where its heartbeats come from.
    address: String,
    /// Its own address in its network: `localip0` and `localport`.
    local_address: Option<String>,
    profile_id: Option<i32>,
    mii_name: Option<String>,
    /// The Recharged player its profile is bound to.
    player: Option<String>,
    /// `dwc_mtype`; none before matchmaking starts.
    match_type: Option<u8>,
    /// `numplayers` and `maxplayers`: the others in its group, and how many
    /// it wants.
    players: Option<u8>,
    max_players: Option<u8>,
    /// `dwc_mresv`: the profile it reserved a place with.
    reserved_with: Option<i32>,
    /// The game's own keys (`NetworkLobby.cpp`): `GT` (1 tournament, 2 two
    /// players at one console), `CO` (the region group) and `PT` (points).
    mode: Option<u32>,
    region_group: Option<u32>,
    points: Option<u32>,
    natneg: bool,
    /// Whether it answered the challenge.
    listed: bool,
    /// The set its game is kept for, or the RANKED queue's offer: then its
    /// ranked search lists only the other game.
    set: Option<i64>,
    queue_offer: Option<i64>,
    #[serde(with = "time::serde::rfc3339")]
    heard_at: OffsetDateTime,
}

pub async fn totals(conn: &mut PgConnection, master: &Master) -> Result<Totals, sqlx::Error> {
    let sessions = games(master);
    let count = |matching: fn(u8) -> bool| {
        sessions
            .iter()
            .filter(|(_, session)| number(session, "dwc_mtype").is_some_and(matching))
            .count()
    };
    Ok(Totals {
        sessions: sessions.len(),
        searching: count(|kind| kind == ANYBODY),
        with_friends: count(|kind| (ANYBODY + 1..=JOINING).contains(&kind)),
        queued: queue::queued(conn).await?,
    })
}

pub async fn read(pool: &PgPool, services: &Services<'_>) -> Result<Matchmaking, sqlx::Error> {
    let Services {
        gpcm,
        master,
        activity,
        pairings,
    } = *services;
    let busy: Vec<i32> = gpcm
        .presence()
        .into_iter()
        .filter(|(_, presence)| matches!(presence.status, Some(2..=6)))
        .map(|(profile_id, _)| profile_id)
        .collect();
    let mut tx = snapshot(pool).await?;
    let totals = totals(&mut tx, master).await?;
    let now = OffsetDateTime::now_utc();
    let sessions = games(master);
    let mut games: Vec<Game> = sessions
        .iter()
        .map(|(address, session)| Game::new(*address, session, now))
        .collect();
    for game in &mut games {
        if let Some(profile_id) = game.profile_id {
            game.set = pairings.set_of(profile_id);
            game.queue_offer = pairings.offer_of(profile_id);
        }
    }

    // A negotiation's games by the profile of the session at their address.
    let by_address: HashMap<String, i32> = games
        .iter()
        .filter_map(|game| Some((game.address.clone(), game.profile_id?)))
        .collect();
    let mut activity: Vec<Event> = activity.events().into_iter().take(SHOWN_EVENTS).collect();
    for event in &mut activity {
        if let What::Negotiation { games, .. } = &mut event.what {
            for party in games {
                party.profile_id = by_address.get(&party.address).copied();
            }
        }
    }

    let mut profiles: Vec<i32> = games.iter().filter_map(|game| game.profile_id).collect();
    profiles.extend(
        activity
            .iter()
            .flat_map(|event| match &event.what {
                What::Search {
                    profile_id,
                    found_profiles,
                    missed,
                    ..
                } => std::iter::once(*profile_id)
                    .chain(found_profiles.iter().map(|&profile| Some(profile)))
                    .chain(missed.iter().map(|miss| Some(miss.profile_id)))
                    .collect(),
                What::Command { from, to, .. } => vec![*from, *to],
                What::Negotiation { games, .. } => {
                    games.iter().map(|party| party.profile_id).collect()
                }
            })
            .flatten(),
    );
    profiles.sort_unstable();
    profiles.dedup();
    let names: HashMap<i32, Option<String>> = sqlx::query!(
        "SELECT profile_id, ingamesn FROM profiles WHERE profile_id = ANY($1)",
        &profiles,
    )
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|row| (row.profile_id, row.ingamesn))
    .collect();
    let players = crate::profiles::players::names_of_profiles(&mut *tx, &profiles).await?;
    let queue = queue::read(&mut tx, pairings, &busy).await?;
    tx.commit().await?;
    for game in &mut games {
        game.mii_name = game
            .profile_id
            .and_then(|profile| names.get(&profile).cloned().flatten());
        game.player = game
            .profile_id
            .and_then(|profile| players.get(&profile).cloned());
    }

    games.sort_by(|a, b| {
        (a.match_type.is_none(), b.heard_at).cmp(&(b.match_type.is_none(), a.heard_at))
    });
    Ok(Matchmaking {
        totals,
        sessions: games,
        activity,
        names: names
            .into_iter()
            .filter_map(|(profile, name)| Some((profile, name?)))
            .collect(),
        players,
        queue,
    })
}

/// The master server's sessions of this game.
fn games(master: &Master) -> Vec<(SocketAddr, Session)> {
    let mut sessions = master.sessions();
    sessions.retain(|(_, session)| session.field("gamename") == Some(crate::GAME_NAME));
    sessions
}

fn number<T: std::str::FromStr>(session: &Session, field: &str) -> Option<T> {
    session.field(field)?.parse().ok()
}

impl Game {
    fn new(address: SocketAddr, session: &Session, now: OffsetDateTime) -> Self {
        let profile_id = number(session, "dwc_pid");
        let local_address = session
            .field("localip0")
            .zip(session.field("localport"))
            .map(|(ip, port)| format!("{ip}:{port}"));
        Self {
            address: address.to_string(),
            local_address,
            profile_id,
            mii_name: None,
            player: None,
            match_type: number(session, "dwc_mtype"),
            players: number(session, "numplayers"),
            max_players: number(session, "maxplayers"),
            reserved_with: number(session, "dwc_mresv")
                .filter(|&with| with != 0 && Some(with) != profile_id),
            mode: number(session, "GT"),
            region_group: number(session, "CO"),
            points: number(session, "PT"),
            natneg: session.field("natneg").is_some_and(|natneg| natneg != "0"),
            listed: session.listed,
            set: None,
            queue_offer: None,
            heard_at: now - session.quiet_for(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts;

    /// Player 2's heartbeat during a ranked search.
    const SEARCHING: &[u8] = b"\x03\x5c\xd6s\x9flocalip0\x00192.168.1.131\x00localport\x0053103\x00natneg\x001\x00statechanged\x001\x00gamename\x00mschargedwii\x00publicip\x00-1062731389\x00publicport\x0053103\x00numplayers\x000\x00maxplayers\x001\x00dwc_pid\x001000000001\x00dwc_mtype\x000\x00dwc_mresv\x000\x00dwc_mver\x003\x00dwc_eval\x001\x00GT\x000\x00PI\x001000000001\x00AP\x00463715253\x00PT\x000\x00CO\x000\x00\x00\x00\x00\x00\x00\x00\x00";
    /// A host's heartbeat once its friend reserved a place.
    const HOSTING: &[u8] = b"\x03-\x1e\xa3\x05localip0\x00192.168.1.131\x00localport\x0051021\x00natneg\x001\x00statechanged\x001\x00gamename\x00mschargedwii\x00publicip\x00-1408172031\x00publicport\x0044719\x00numplayers\x000\x00maxplayers\x001\x00dwc_pid\x001000000000\x00dwc_mtype\x002\x00dwc_mresv\x001000000001\x00dwc_mver\x003\x00dwc_eval\x001\x00\x00\x00\x00\x00\x00\x00\x00";
    /// A game that is online, before matchmaking.
    const ONLINE: &[u8] = b"\x03\x01\x02\x03\x04localip0\x0010.0.0.2\x00localport\x0040000\x00natneg\x001\x00gamename\x00mschargedwii\x00publicip\x000\x00publicport\x000\x00numplayers\x000\x00maxplayers\x000\x00\x00\x00\x00";

    #[sqlx::test]
    async fn sessions_show_what_each_game_does(pool: PgPool) {
        accounts::log_in(&pool, 42).await.unwrap();
        let profile = accounts::profile_login(&pool, 42, "R4QEaaaaaaa", Some("Mario"), "10.0.0.1")
            .await
            .unwrap();
        assert_eq!(profile.profile_id, 1000000000);
        // Mario's profile belongs to the Recharged player Birnen.
        sqlx::raw_sql(
            "INSERT INTO players (display_name) VALUES ('Birnen');
             INSERT INTO player_wfc_profiles (profile_id, player_id)
             SELECT 1000000000, player_id FROM players",
        )
        .execute(&pool)
        .await
        .unwrap();

        let master = Master::default();
        master.answer(ONLINE, "203.0.113.9:40000".parse().unwrap());
        master.answer(SEARCHING, "192.168.1.131:53103".parse().unwrap());
        master.answer(HOSTING, "172.17.0.1:44719".parse().unwrap());

        let mut conn = pool.acquire().await.unwrap();
        let totals = totals(&mut conn, &master).await.unwrap();
        drop(conn);
        assert_eq!(
            (
                totals.sessions,
                totals.searching,
                totals.with_friends,
                totals.queued
            ),
            (3, 1, 1, 0)
        );
        let activity = Activity::default();
        activity.search(
            Some(1000000001),
            "dwc_pid != 1000000001",
            crate::activity::Listed {
                count: 1,
                ..Default::default()
            },
        );
        activity.negotiation(1, "172.17.0.1:44719".parse().ok());
        let gpcm = Gpcm::new(pool.clone(), Default::default(), Default::default());
        let pairings = Pairings::default();
        let services = Services {
            gpcm: &gpcm,
            master: &master,
            activity: &activity,
            pairings: &pairings,
        };
        let page = read(&pool, &services).await.unwrap();
        assert!(page.queue.is_empty());
        let [first, second, online] = &page.sessions[..] else {
            panic!("three sessions");
        };
        // The two in matchmaking first.
        assert!(first.match_type.is_some() && second.match_type.is_some());
        let (searching, hosting) = if first.match_type == Some(ANYBODY) {
            (first, second)
        } else {
            (second, first)
        };

        assert_eq!(searching.address, "192.168.1.131:53103");
        assert_eq!(searching.profile_id, Some(1000000001));
        assert_eq!(searching.mii_name, None); // No such profile here.
        assert_eq!(searching.player, None);
        assert_eq!(
            (searching.players, searching.max_players),
            (Some(0), Some(1))
        );
        assert_eq!(searching.reserved_with, None);
        assert_eq!(
            (searching.mode, searching.region_group, searching.points),
            (Some(0), Some(0), Some(0))
        );
        assert!(searching.natneg);

        assert_eq!(hosting.profile_id, Some(1000000000));
        assert_eq!(hosting.mii_name.as_deref(), Some("Mario"));
        assert_eq!(hosting.player.as_deref(), Some("Birnen"));
        assert_eq!(hosting.match_type, Some(2));
        assert_eq!(hosting.reserved_with, Some(1000000001));
        assert_eq!(
            hosting.local_address.as_deref(),
            Some("192.168.1.131:51021")
        );

        assert_eq!(online.match_type, None);
        assert_eq!(online.profile_id, None);
        assert!(!online.listed);

        // The negotiation's game is the host, by its session's address.
        let [negotiation, search] = &page.activity[..] else {
            panic!("two events");
        };
        let What::Negotiation { games, .. } = &negotiation.what else {
            panic!("{negotiation:?}");
        };
        assert_eq!(games[0].profile_id, Some(1000000000));
        assert!(matches!(search.what, What::Search { .. }));
        assert_eq!(
            page.names.get(&1000000000).map(String::as_str),
            Some("Mario")
        );
        assert_eq!(page.names.get(&1000000001), None);
        assert_eq!(
            page.players.get(&1000000000).map(String::as_str),
            Some("Birnen")
        );
        assert_eq!(page.players.get(&1000000001), None);
    }
}
