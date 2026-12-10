//! The Players page: the accounts consoles registered, their profiles (one per
//! Mii slot) with their friend codes, who is logged in to GPCM, and whose
//! Recharged player has the launcher or game open without that login. A
//! profile's own page adds its record in the matches Recharged builds report
//! (docs/reports.md), its standing on the leaderboards, its matches, the
//! NAT relay's matches of its games (src/relay_store.rs), and the technical
//! details for diagnosing: its login's addresses, its games' master-server
//! sessions now with their version, the builds and systems its game
//! reported, its launcher's last word, the errors its client sent, its
//! refused reports and its latest matchmaking events.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use time::OffsetDateTime;

use super::{matchup, page::snapshot};
use crate::{
    accounts,
    activity::{Activity, Event},
    bans,
    gamestats::submission::Submission,
    gpcm::{Gpcm, Matchmaking, Presence},
    master::Master,
    online::RECHARGED_SECS,
    pairing::Pairings,
    relay_store::{self, Relayed},
    reports::{
        self,
        record::{self, Record},
        report::{Side, Teams, UNKNOWN},
    },
};

/// Profiles shown, the last logins first.
const SHOWN: i64 = 200;
/// A profile's matches shown, the newest first; its record counts them all.
const MATCHES_SHOWN: i64 = 100;
/// A profile's relayed matches shown, the newest first.
const RELAYED_SHOWN: i64 = 50;
/// A profile's builds, client errors and matchmaking events shown, the
/// latest first.
const BUILDS_SHOWN: i64 = 10;
const ERRORS_SHOWN: i64 = 50;
const EVENTS_SHOWN: usize = 50;

#[derive(Serialize)]
pub struct Players {
    totals: Totals,
    /// The [`SHOWN`] profiles that logged in last (of those the search
    /// finds, with one), online ones first.
    profiles: Vec<Player>,
}

/// The search box of the Players and Leaderboards pages (`?q=`): any part of
/// a Mii's or a Recharged player's name or of an address, or digits in a
/// profile, a friend code (dashes and spaces left out) or a console.
#[derive(Deserialize, Default)]
pub struct Search {
    #[serde(default)]
    q: String,
}

impl Search {
    /// A search for `q`, as the box sends it.
    #[cfg(test)]
    pub fn new(q: &str) -> Self {
        Self { q: q.to_owned() }
    }

    /// The text looked for, in lower case; none for an empty box.
    pub fn text(&self) -> Option<String> {
        let text = self.q.trim();
        (!text.is_empty()).then(|| text.chars().take(64).collect::<String>().to_lowercase())
    }

    /// The digits typed, when the box holds only digits (dashes and spaces
    /// left out): part of a profile, a friend code or a console.
    pub fn digits(&self) -> Option<String> {
        let digits: String = self.q.chars().filter(|c| !matches!(c, '-' | ' ')).collect();
        (!digits.is_empty()
            && digits.len() <= 12
            && digits.bytes().all(|byte| byte.is_ascii_digit()))
        .then_some(digits)
    }

    /// The profiles whose number or friend code holds the digits typed.
    /// Friend codes are not stored: they are worked out from each profile
    /// (`accounts::friend_code`).
    pub async fn profiles(&self, conn: &mut PgConnection) -> Result<Vec<i32>, sqlx::Error> {
        let Some(digits) = self.digits() else {
            return Ok(Vec::new());
        };
        let rows = sqlx::query!("SELECT profile_id, gsbrcd FROM profiles")
            .fetch_all(conn)
            .await?;
        Ok(rows
            .into_iter()
            .filter(|row| {
                row.profile_id.to_string().contains(&digits)
                    || accounts::friend_code(
                        row.profile_id,
                        row.gsbrcd.get(..4).unwrap_or_default(),
                    )
                    .replace('-', "")
                    .contains(&digits)
            })
            .map(|row| row.profile_id)
            .collect())
    }
}

#[derive(Serialize)]
pub struct Totals {
    accounts: i64,
    profiles: i64,
    /// Logged in to GPCM now; the CPU buddy does not count.
    online: usize,
    /// Recharged players with their launcher or game open now (a heartbeat
    /// in the last [`RECHARGED_SECS`]), logged in to WFC or not, as
    /// Monitoring counts them.
    recharged: i64,
    #[serde(with = "time::serde::rfc3339::option")]
    last_login: Option<OffsetDateTime>,
}

#[derive(Serialize)]
struct Player {
    profile_id: i32,
    user_id: i64,
    gsbrcd: String,
    /// The code a player of the profile's own release enters.
    friend_code: String,
    mii_name: Option<String>,
    /// The Recharged player the profile is bound to: the dashboard shows
    /// their name first, the Mii's after it.
    player: Option<String>,
    /// Answered by the server itself (docs/login.md, "The CPU buddy").
    cpu_buddy: bool,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    last_login_at: OffsetDateTime,
    last_ip: Option<String>,
    /// Rows in `scores`.
    scores: i64,
    online: Option<Online>,
    /// Its Recharged player has the launcher or game open, and plays with
    /// this profile (see [`in_recharged`]).
    recharged: Option<InRecharged>,
    /// Its console is banned (docs/profiles.md, "Deleting a player").
    banned: bool,
}

/// A Recharged player with the launcher or game open, as their last
/// heartbeat says (docs/profiles.md, "Activity").
#[derive(Clone, Serialize)]
struct InRecharged {
    player_id: i64,
    name: String,
    /// `launcher`, `game` or `match`.
    activity: &'static str,
    /// In the game: the screens it shows; in a match: its kind; when the
    /// game says.
    screen: Option<String>,
    match_kind: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    heartbeat_at: OffsetDateTime,
}

/// The Recharged players with the launcher or game open, by the WFC profile
/// each plays with: of the profiles bound to them, one of the game their
/// Recharged says it plays (`Recharged-Game`), else any; the one that logged
/// in last. A player without a WFC profile is in no row (but in
/// [`Totals::recharged`]).
async fn in_recharged(conn: &mut PgConnection) -> Result<HashMap<i32, InRecharged>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT DISTINCT ON (players.player_id)
                  bound.profile_id, players.player_id, players.display_name, players.activity,
                  players.screen, players.match_kind, players.heartbeat_at AS "heartbeat_at!"
           FROM players
           JOIN player_wfc_profiles bound USING (player_id)
           JOIN profiles USING (profile_id)
           WHERE players.heartbeat_at > now() - make_interval(secs => $1)
           ORDER BY players.player_id,
                    coalesce(left(profiles.gsbrcd, 4) = players.game, false) DESC,
                    profiles.last_login_at DESC, profiles.profile_id"#,
        RECHARGED_SECS,
    )
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let activity = match row.activity.as_deref() {
                Some("game") => "game",
                Some("match") => "match",
                _ => "launcher",
            };
            let player = InRecharged {
                player_id: row.player_id,
                name: row.display_name,
                activity,
                screen: (activity == "game").then_some(row.screen).flatten(),
                match_kind: (activity == "match").then_some(row.match_kind).flatten(),
                heartbeat_at: row.heartbeat_at,
            };
            (row.profile_id, player)
        })
        .collect())
}

/// A login to GPCM.
#[derive(Serialize)]
struct Online {
    #[serde(with = "time::serde::rfc3339")]
    since: OffsetDateTime,
    status: Option<u8>,
    /// When `status` began.
    #[serde(with = "time::serde::rfc3339::option")]
    status_since: Option<OffsetDateTime>,
    /// Whom the matchmaking (and the match it led to) is with: `anybody`
    /// (RANKED), `friends` (the game's friend rooms) or `set` (a Recharged
    /// set, whose search finds only its opponent).
    matchmaking: Option<&'static str>,
    /// With `set`: which set, and its kind.
    set: Option<PlayedSet>,
    /// A friend room it hosts: its players, the host too.
    room_players: Option<u8>,
    friend_requests: usize,
    mutual_friends: usize,
}

/// The Recharged set a login searches for or plays.
#[derive(Serialize)]
struct PlayedSet {
    match_id: i64,
    /// `challenge` (a challenge or a rematch), `random` (a search's),
    /// `tournament` (a tournament's set) or `coop` (a party against the CPU);
    /// none for a set no longer there.
    kind: Option<&'static str>,
}

impl Online {
    /// `presence`, with the kinds of the sets [`set_kinds`] found.
    fn new(presence: &Presence, kinds: &HashMap<i64, &'static str>) -> Self {
        let (matchmaking, set) = match presence.matchmaking {
            None => (None, None),
            Some(Matchmaking::Anybody) => (Some("anybody"), None),
            Some(Matchmaking::Friends) => (Some("friends"), None),
            Some(Matchmaking::Set(match_id)) => (
                Some("set"),
                Some(PlayedSet {
                    match_id,
                    kind: kinds.get(&match_id).copied(),
                }),
            ),
        };
        Self {
            since: presence.logged_in_at,
            status: presence.status,
            status_since: presence.status_since,
            matchmaking,
            set,
            room_players: presence.room_players,
            friend_requests: presence.friend_requests,
            mutual_friends: presence.mutual_friends,
        }
    }
}

/// The kind of each set the logins of `presence` search for or play:
/// `challenge`, `random`, `tournament` or `coop`, by match id.
async fn set_kinds<'a>(
    conn: &mut PgConnection,
    presence: impl IntoIterator<Item = &'a Presence>,
) -> Result<HashMap<i64, &'static str>, sqlx::Error> {
    let ids: Vec<i64> = presence
        .into_iter()
        .filter_map(|presence| match presence.matchmaking? {
            Matchmaking::Set(match_id) => Some(match_id),
            _ => None,
        })
        .collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query!(
        r#"SELECT match_id, random, tournament_set_id IS NOT NULL AS "tournament!", coop
           FROM matches WHERE match_id = ANY($1)"#,
        &ids,
    )
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let kind = if row.coop {
                "coop"
            } else if row.tournament {
                "tournament"
            } else if row.random {
                "random"
            } else {
                "challenge"
            };
            (row.match_id, kind)
        })
        .collect())
}

pub async fn read(pool: &PgPool, gpcm: &Gpcm, search: &Search) -> Result<Players, sqlx::Error> {
    let presence = gpcm.presence();
    let mut tx = snapshot(pool).await?;
    let players = Players {
        totals: totals(&mut tx, &presence).await?,
        profiles: profiles(&mut tx, &presence, search).await?,
    };
    tx.commit().await?;
    Ok(players)
}

pub async fn totals(
    conn: &mut PgConnection,
    presence: &HashMap<i32, Presence>,
) -> Result<Totals, sqlx::Error> {
    let row = sqlx::query!(
        r#"SELECT (SELECT count(*) FROM accounts WHERE user_id <> $1) AS "accounts!",
                  (SELECT count(*) FROM profiles WHERE profile_id <> $2) AS "profiles!",
                  (SELECT max(last_login_at) FROM profiles WHERE profile_id <> $2) AS last_login,
                  (SELECT count(*) FROM players
                   WHERE heartbeat_at > now() - make_interval(secs => $3)) AS "recharged!""#,
        accounts::CPU_BUDDY_ACCOUNT,
        accounts::CPU_BUDDY,
        RECHARGED_SECS,
    )
    .fetch_one(conn)
    .await?;
    Ok(Totals {
        accounts: row.accounts,
        profiles: row.profiles,
        online: presence.len(),
        recharged: row.recharged,
        last_login: row.last_login,
    })
}

async fn profiles(
    conn: &mut PgConnection,
    presence: &HashMap<i32, Presence>,
    search: &Search,
) -> Result<Vec<Player>, sqlx::Error> {
    // Every profile without a search; with one, those whose Mii, Recharged
    // player, profile, friend code, console or address it names (any part).
    // The CPU buddy and those online come first, however long ago their WFC
    // login was.
    let numbered = search.profiles(&mut *conn).await?;
    let recharged = in_recharged(&mut *conn).await?;
    let first: Vec<i32> = std::iter::once(accounts::CPU_BUDDY)
        .chain(presence.keys().copied())
        .chain(recharged.keys().copied())
        .collect();
    let rows = sqlx::query!(
        r#"SELECT p.profile_id, p.user_id, p.gsbrcd, p.ingamesn, p.created_at,
                  p.last_login_at, p.last_ip,
                  (SELECT count(*) FROM scores s WHERE s.profile_id = p.profile_id) AS "scores!",
                  EXISTS (SELECT 1 FROM banned_accounts b WHERE b.user_id = p.user_id) AS "banned!"
           FROM profiles p
           WHERE $2::TEXT IS NULL
              OR strpos(lower(coalesce(p.ingamesn, '')), $2) > 0
              OR strpos(lower(coalesce(p.last_ip, '')), $2) > 0
              OR p.profile_id = ANY($3) OR strpos(p.user_id::TEXT, $4) > 0
              OR EXISTS (SELECT 1 FROM player_wfc_profiles JOIN players USING (player_id)
                         WHERE player_wfc_profiles.profile_id = p.profile_id
                           AND strpos(lower(players.display_name), $2) > 0)
           ORDER BY p.profile_id = ANY($5) DESC, p.last_login_at DESC, p.profile_id
           LIMIT $1"#,
        SHOWN,
        search.text(),
        &numbered,
        search.digits(),
        &first,
    )
    .fetch_all(&mut *conn)
    .await?;
    let ids: Vec<i32> = rows.iter().map(|row| row.profile_id).collect();
    let bound = crate::profiles::players::names_of_profiles(&mut *conn, &ids).await?;
    let kinds = set_kinds(conn, presence.values()).await?;
    let mut players: Vec<Player> = rows
        .into_iter()
        .map(|row| Player {
            friend_code: accounts::friend_code(
                row.profile_id,
                row.gsbrcd.get(..4).unwrap_or_default(),
            ),
            cpu_buddy: row.profile_id == accounts::CPU_BUDDY,
            online: presence
                .get(&row.profile_id)
                .map(|presence| Online::new(presence, &kinds)),
            recharged: recharged.get(&row.profile_id).cloned(),
            player: bound.get(&row.profile_id).cloned(),
            profile_id: row.profile_id,
            user_id: row.user_id,
            gsbrcd: row.gsbrcd,
            mii_name: row.ingamesn,
            created_at: row.created_at,
            last_login_at: row.last_login_at,
            last_ip: row.last_ip,
            scores: row.scores,
            banned: row.banned,
        })
        .collect();
    // The CPU buddy, then who is logged in to WFC, then who has Recharged
    // open; each in the order of their logins.
    players.sort_by_key(|player| {
        let rank = match (&player.online, &player.recharged) {
            (Some(_), _) => 0,
            (None, Some(_)) => 1,
            (None, None) => 2,
        };
        (!player.cpu_buddy, rank)
    });
    Ok(players)
}

/// A profile with its record.
#[derive(Serialize)]
pub struct Detail {
    profile: Profile,
    /// Its record in the reported matches, ranked and with friends.
    stats: Vec<ModeStats>,
    /// Its rows in the leaderboards, ranked as the Leaderboards page ranks.
    standing: Vec<Standing>,
    /// Its latest [`MATCHES_SHOWN`] matches, the newest first.
    matches: Vec<Played>,
    /// The NAT relay's latest [`RELAYED_SHOWN`] matches of its games, the
    /// newest first, each with the match it reported then.
    relayed: Vec<Relayed>,
    /// The days the server keeps them.
    relay_kept_days: i32,
    technical: Technical,
}

/// What the server holds in memory about the games now, for a profile's
/// technical details.
pub struct Now<'a> {
    pub master: &'a Master,
    pub activity: &'a Activity,
    pub pairings: &'a Pairings,
}

/// Everything the server knows about a profile's game and connection.
#[derive(Serialize)]
struct Technical {
    /// The GPCM profile's nick and DWC's login id (its `lastname`).
    unique_nick: String,
    login_id: Option<String>,
    /// While logged in: where GPCM's connection and the NAS login came from.
    gpcm_from: Option<String>,
    nas_from: Option<String>,
    /// Its games now, as the master server and the sets see them.
    #[serde(flatten)]
    live: matchup::Live,
    /// The builds and systems its game reported with its series (older builds say
    /// neither), the latest first.
    builds: Vec<Build>,
    /// What the launcher or game of its Recharged player said last.
    recharged: Option<Recharged>,
    /// The errors its client sent, the latest first, and the days the
    /// server keeps them.
    errors: Vec<ClientError>,
    errors_kept_days: i32,
    /// Its reports the server did not take.
    refusals: Vec<Refusal>,
    /// Its latest matchmaking events among the server's (in memory), and
    /// the Mii names of the profiles in them and their Recharged players'.
    events: Vec<Event>,
    names: HashMap<i32, String>,
    players: HashMap<i32, String>,
}

#[derive(Serialize)]
struct Build {
    build: Option<String>,
    os: Option<String>,
    /// The release the series were of.
    release: String,
    series: i64,
    #[serde(with = "time::serde::rfc3339")]
    last_at: OffsetDateTime,
}

#[derive(Serialize)]
struct Recharged {
    /// The release it says it plays (`Recharged-Game`), its screen and
    /// activity, the set game, whether it is open to challenges.
    game: Option<String>,
    screen: Option<String>,
    activity: Option<String>,
    match_kind: Option<String>,
    set_game: Option<i16>,
    available: bool,
    country: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    heartbeat_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    last_seen_at: OffsetDateTime,
}

#[derive(Serialize)]
struct ClientError {
    #[serde(with = "time::serde::rfc3339")]
    received_at: OffsetDateTime,
    code: i32,
    phase: Option<String>,
    release: String,
    build: Option<String>,
    address: String,
}

#[derive(Serialize)]
struct Refusal {
    kind: String,
    count: i64,
    problem: String,
    address: String,
    #[serde(with = "time::serde::rfc3339")]
    first_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    last_at: OffsetDateTime,
}

#[derive(Serialize)]
struct Profile {
    profile_id: i32,
    /// The account of the console.
    user_id: i64,
    gsbrcd: String,
    /// The game code its game plays.
    release: String,
    friend_code: String,
    mii_name: Option<String>,
    cpu_buddy: bool,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    last_login_at: OffsetDateTime,
    last_ip: Option<String>,
    online: Option<Online>,
    /// Its Recharged player has the launcher or game open, and plays with
    /// this profile (as on the Players page).
    recharged: Option<InRecharged>,
    /// The Recharged player who proved the profile theirs
    /// (docs/profiles.md, "Friend codes").
    player: Option<Bound>,
    /// The ban of its console (docs/profiles.md, "Deleting a player").
    ban: Option<bans::Ban>,
}

#[derive(Serialize)]
struct Bound {
    player_id: i64,
    name: String,
    discord: Option<String>,
    /// All the WFC profiles that play for them, this one too.
    profiles: Vec<BoundProfile>,
}

#[derive(Serialize)]
struct BoundProfile {
    profile_id: i32,
    mii_name: Option<String>,
    release: String,
}

#[derive(Default, Serialize)]
struct ModeStats {
    mode: &'static str,
    /// `series` and `games`.
    #[serde(flatten)]
    record: Record,
    /// The captains the profile's team played its games with, most used
    /// first.
    captains: Vec<CaptainUse>,
}

#[derive(Serialize)]
struct CaptainUse {
    captain: String,
    games: u32,
}

#[derive(Serialize)]
struct Standing {
    category: i32,
    /// Equal scores share a rank.
    rank: i64,
    /// Rows on the board.
    entries: i64,
    score: i32,
    wins: Option<i32>,
    losses: Option<i32>,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

/// A match the profile reported, from its side.
#[derive(Serialize)]
struct Played {
    id: i64,
    mode: String,
    release: String,
    best_of: i32,
    state: String,
    side: Side,
    /// Once finished: `won`, `lost` or `drawn`.
    result: Option<&'static str>,
    captain: String,
    opponent: Opponent,
    /// Games won by the profile's side and by the opponent's.
    games_won: i32,
    games_lost: i32,
    #[serde(with = "time::serde::rfc3339")]
    started_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    ended_at: Option<OffsetDateTime>,
}

#[derive(Serialize)]
struct Opponent {
    mii: String,
    /// The Recharged player its profile is bound to.
    player: Option<String>,
    captain: String,
    /// The profile whose game reported the other side; none when no game did.
    profile_id: Option<i32>,
}

/// The profile `profile_id`, if there is one.
pub async fn detail(
    pool: &PgPool,
    gpcm: &Gpcm,
    now: &Now<'_>,
    profile_id: i32,
) -> Result<Option<Detail>, sqlx::Error> {
    let presence = gpcm.presence().remove(&profile_id);
    let addresses = gpcm.login_addresses(profile_id);
    let sessions = now.master.sessions();
    let live = matchup::live(&sessions, now.pairings, profile_id);
    let mut events = matchup::events_of(now.activity.events(), &sessions, &[profile_id]);
    events.truncate(EVENTS_SHOWN);
    reports::settle_idle(pool).await?;
    let mut tx = snapshot(pool).await?;
    let Some(row) = sqlx::query!(
        r#"SELECT p.profile_id, p.user_id, p.gsbrcd, p.ingamesn, p.created_at, p.last_login_at,
                  p.last_ip, p.unique_nick, p.lastname,
                  players.player_id AS "player_id?", players.display_name AS "player?",
                  discord.username AS "discord?"
           FROM profiles p
           LEFT JOIN player_wfc_profiles bound ON bound.profile_id = p.profile_id
           LEFT JOIN players ON players.player_id = bound.player_id
           LEFT JOIN player_identities discord
                  ON discord.player_id = players.player_id AND discord.provider = 'discord'
           WHERE p.profile_id = $1"#,
        profile_id,
    )
    .fetch_optional(&mut *tx)
    .await?
    else {
        tx.commit().await?;
        return Ok(None);
    };
    let release: String = row.gsbrcd.chars().take(4).collect();
    let mut bound = None;
    if let (Some(player_id), Some(name)) = (row.player_id, row.player) {
        let profiles = sqlx::query!(
            "SELECT profiles.profile_id, profiles.ingamesn, profiles.gsbrcd
             FROM player_wfc_profiles JOIN profiles USING (profile_id)
             WHERE player_wfc_profiles.player_id = $1 ORDER BY profiles.profile_id",
            player_id
        )
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|profile| BoundProfile {
            profile_id: profile.profile_id,
            mii_name: profile.ingamesn,
            release: profile.gsbrcd.chars().take(4).collect(),
        })
        .collect();
        bound = Some(Bound {
            player_id,
            name,
            discord: row.discord,
            profiles,
        });
    }
    let ban = bans::of_console(&mut tx, row.user_id).await?;
    let recharged = in_recharged(&mut tx).await?.remove(&row.profile_id);
    let kinds = set_kinds(&mut tx, &presence).await?;
    let online = presence
        .as_ref()
        .map(|presence| Online::new(presence, &kinds));
    let profile = Profile {
        profile_id: row.profile_id,
        user_id: row.user_id,
        friend_code: accounts::friend_code(row.profile_id, &release),
        release,
        gsbrcd: row.gsbrcd,
        mii_name: row.ingamesn,
        cpu_buddy: row.profile_id == accounts::CPU_BUDDY,
        created_at: row.created_at,
        last_login_at: row.last_login_at,
        last_ip: row.last_ip,
        online,
        recharged,
        player: bound,
        ban,
    };
    let standing = standing(&mut tx, profile_id).await?;
    let (stats, matches) = record(&mut tx, profile_id).await?;
    let relayed = relay_store::of_profile(&mut tx, profile_id, RELAYED_SHOWN).await?;
    let builds = sqlx::query_as!(
        Build,
        r#"SELECT s.build, s.os, m.release, count(*) AS "series!",
                  max(s.last_report_at) AS "last_at!"
           FROM online_match_sides s JOIN online_matches m USING (match_id)
           WHERE s.profile_id = $1 AND (s.build IS NOT NULL OR s.os IS NOT NULL)
           GROUP BY s.build, s.os, m.release
           ORDER BY max(s.last_report_at) DESC
           LIMIT $2"#,
        profile_id,
        BUILDS_SHOWN,
    )
    .fetch_all(&mut *tx)
    .await?;
    let recharged = match row.player_id {
        Some(player_id) => {
            sqlx::query_as!(
                Recharged,
                "SELECT game, screen, activity, match_kind, set_game, available, country,
                        heartbeat_at, last_seen_at
                 FROM players WHERE player_id = $1",
                player_id,
            )
            .fetch_optional(&mut *tx)
            .await?
        }
        None => None,
    };
    let errors = sqlx::query_as!(
        ClientError,
        "SELECT received_at, code, phase, release, build, address FROM client_errors
         WHERE profile_id = $1 ORDER BY received_at DESC LIMIT $2",
        profile_id,
        ERRORS_SHOWN,
    )
    .fetch_all(&mut *tx)
    .await?;
    let refusals = sqlx::query_as!(
        Refusal,
        "SELECT kind, count, problem, address, first_at, last_at FROM report_refusals
         WHERE profile_id = $1 ORDER BY last_at DESC",
        profile_id,
    )
    .fetch_all(&mut *tx)
    .await?;
    let names = matchup::names(&mut tx, &events).await?;
    let ids: Vec<i32> = names.keys().copied().collect();
    let players = crate::profiles::players::names_of_profiles(&mut *tx, &ids).await?;
    tx.commit().await?;
    Ok(Some(Detail {
        profile,
        stats,
        standing,
        matches,
        relayed,
        relay_kept_days: relay_store::KEPT_DAYS,
        technical: Technical {
            unique_nick: row.unique_nick,
            login_id: Some(row.lastname).filter(|id| !id.is_empty()),
            gpcm_from: addresses
                .as_ref()
                .map(|addresses| addresses.gpcm.to_string()),
            nas_from: addresses.map(|addresses| addresses.nas.to_string()),
            live,
            builds,
            recharged,
            errors,
            errors_kept_days: reports::errors::KEPT_DAYS,
            refusals,
            events,
            names,
            players,
        },
    }))
}

async fn standing(conn: &mut PgConnection, profile_id: i32) -> Result<Vec<Standing>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT category AS "category!", rank AS "rank!", entries AS "entries!",
                  score AS "score!", userdata AS "userdata!", updated_at AS "updated_at!"
           FROM (SELECT profile_id, category, score, userdata, updated_at,
                        RANK() OVER (PARTITION BY category ORDER BY score DESC) AS rank,
                        count(*) OVER (PARTITION BY category) AS entries
                 FROM scores) ranked
           WHERE profile_id = $1
           ORDER BY category"#,
        profile_id,
    )
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let Submission { wins, losses, .. } = Submission::parse(&row.userdata);
            Standing {
                category: row.category,
                rank: row.rank,
                entries: row.entries,
                score: row.score,
                wins,
                losses,
                updated_at: row.updated_at,
            }
        })
        .collect())
}

/// The profile's record by mode, from every match it reported, and its
/// latest matches.
async fn record(
    conn: &mut PgConnection,
    profile_id: i32,
) -> Result<(Vec<ModeStats>, Vec<Played>), sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT m.match_id, m.mode, m.release, m.best_of, m.state, m.winner, m.home_mii,
                  m.away_mii, m.home_captain, m.away_captain, m.home_wins, m.away_wins,
                  m.started_at, m.ended_at, mine.side, other.profile_id AS "other_profile?"
           FROM online_match_sides mine
           JOIN online_matches m ON m.match_id = mine.match_id
           LEFT JOIN online_match_sides other
                  ON other.match_id = mine.match_id AND other.side <> mine.side
           WHERE mine.profile_id = $1
           ORDER BY mine.opened_at DESC"#,
        profile_id,
    )
    .fetch_all(&mut *conn)
    .await?;
    let ids: Vec<i64> = rows.iter().map(|row| row.match_id).collect();
    let reporters = reports::sides(conn, &ids).await?;

    let mut stats: Vec<ModeStats> = record::MODES
        .iter()
        .map(|&mode| ModeStats {
            mode,
            ..Default::default()
        })
        .collect();
    let mut captains: Vec<BTreeMap<String, u32>> = vec![BTreeMap::new(); record::MODES.len()];
    let mut played = Vec::new();
    for row in rows {
        let Some(side) = Side::parse(&row.side) else {
            continue;
        };
        let Some(mode) = record::MODES.iter().position(|mode| *mode == row.mode) else {
            continue;
        };
        let series = record::Series {
            state: &row.state,
            winner: row.winner.as_deref().and_then(Side::parse),
            side,
        };
        let result = series.result();
        let games = record::counted(reporters.get(&row.match_id));
        stats[mode].record.add(&series, &games);
        for game in &games {
            let captain = game.captains.get(side);
            if captain != UNKNOWN {
                *captains[mode].entry(captain.clone()).or_default() += 1;
            }
        }

        if played.len() < MATCHES_SHOWN as usize {
            let teams = Teams {
                home: (
                    row.home_mii.clone(),
                    row.home_captain.clone(),
                    row.home_wins,
                ),
                away: (
                    row.away_mii.clone(),
                    row.away_captain.clone(),
                    row.away_wins,
                ),
            };
            let (_, captain, games_won) = teams.get(side).clone();
            let (mii, opponent_captain, games_lost) = teams.get(side.other()).clone();
            played.push(Played {
                id: row.match_id,
                mode: row.mode,
                release: row.release,
                best_of: row.best_of,
                state: row.state,
                side,
                result,
                captain,
                opponent: Opponent {
                    mii,
                    player: None,
                    captain: opponent_captain,
                    profile_id: row.other_profile,
                },
                games_won,
                games_lost,
                started_at: row.started_at,
                ended_at: row.ended_at,
            });
        }
    }
    for (stats, captains) in stats.iter_mut().zip(captains) {
        let mut used: Vec<CaptainUse> = captains
            .into_iter()
            .map(|(captain, games)| CaptainUse { captain, games })
            .collect();
        used.sort_by_key(|used| std::cmp::Reverse(used.games));
        stats.captains = used;
    }
    let opponents: Vec<i32> = played
        .iter()
        .filter_map(|played| played.opponent.profile_id)
        .collect();
    let players = crate::profiles::players::names_of_profiles(conn, &opponents).await?;
    for played in &mut played {
        played.opponent.player = played
            .opponent
            .profile_id
            .and_then(|profile| players.get(&profile).cloned());
    }
    Ok((stats, played))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nas::Tickets;
    use std::sync::Arc;

    #[sqlx::test]
    async fn players_list_profiles_with_friend_codes_and_the_cpu_buddy_first(pool: PgPool) {
        accounts::log_in(&pool, 42).await.unwrap();
        let profile = accounts::profile_login(&pool, 42, "R4QEaaaaaaa", Some("Mario"), "10.0.0.1")
            .await
            .unwrap();
        let gpcm = Gpcm::new(pool.clone(), Arc::new(Tickets::default()), Arc::default());

        let players = read(&pool, &gpcm, &Search::default()).await.unwrap();
        assert_eq!((players.totals.accounts, players.totals.profiles), (1, 1));
        assert_eq!(players.totals.online, 0);
        let [buddy, mario] = &players.profiles[..] else {
            panic!("two profiles");
        };
        assert!(buddy.cpu_buddy);
        assert_eq!(buddy.friend_code, "1770-9365-9135");
        assert_eq!(mario.profile_id, profile.profile_id);
        assert_eq!(mario.friend_code, "0868-9934-5920");
        assert_eq!(mario.mii_name.as_deref(), Some("Mario"));
        assert!(mario.online.is_none());

        // A search finds a profile by any part of its Mii, profile, friend code
        // (with or without dashes), console or address, and nothing else.
        let found = |q: &str| {
            let (pool, gpcm) = (pool.clone(), &gpcm);
            let search = Search::new(q);
            async move {
                read(&pool, gpcm, &search)
                    .await
                    .unwrap()
                    .profiles
                    .iter()
                    .map(|player| player.profile_id)
                    .collect::<Vec<_>>()
            }
        };
        let id = profile.profile_id;
        for q in [
            "mar",
            "rio",
            " MARIO ",
            &id.to_string(),
            "0868-9934-5920",
            "086899345920",
            "0868",
            "9934-59",
            "42",
            "10.0.0",
        ] {
            assert_eq!(found(q).await, [id], "{q}");
        }
        assert!(found("luigi").await.is_empty());
        assert!(found("1234-5678").await.is_empty());
    }

    #[sqlx::test]
    async fn a_profile_shows_its_record_standing_and_matches(pool: PgPool) {
        use crate::admin::matches::tests::Games;

        let games = Games::new(pool).await;
        // Anosch wins a ranked series 2-1 against Sam, both reporting.
        let mut home = games.report(games.anosch, 100, "home", "start");
        home["build"] = serde_json::json!("1.1.0+g0123456789ab");
        home["os"] = serde_json::json!("Linux (SteamOS), x86_64");
        let away = games.report(games.sam, 200, "away", "start");
        let won = games.send(&home).await;
        games.send(&away).await;
        for (number, mine, theirs) in [(1, 3, 1), (2, 0, 2), (3, 4, 2)] {
            games
                .send(&Games::game(home.clone(), number, mine, theirs))
                .await;
            games
                .send(&Games::game(away.clone(), number, mine, theirs))
                .await;
        }
        // Then a friend battle against a retail game, still going.
        let mut friendly = games.report(games.anosch, 300, "away", "start");
        friendly["mode"] = serde_json::json!("friends");
        let going = games.send(&friendly).await;
        sqlx::query!(
            "INSERT INTO scores (profile_id, category, region, score, userdata)
             VALUES ($1, 0, 2, 13, $2), (7, 0, 2, 20, $2), (8, 0, 2, 13, $2)",
            games.anosch,
            &vec![0u8; 128],
        )
        .execute(&games.pool)
        .await
        .unwrap();

        sqlx::query!(
            "INSERT INTO client_errors (code, phase, release, build, profile_id, address)
             VALUES (86420, 'matchmaking', 'R4QE', '1.1.0+g0123456789ab', $1, '10.0.0.1')",
            games.anosch,
        )
        .execute(&games.pool)
        .await
        .unwrap();

        let gpcm = Gpcm::new(
            games.pool.clone(),
            Arc::new(Tickets::default()),
            Arc::default(),
        );
        // Its game searches RANKED with the US disc.
        let master = Master::default();
        let mut heartbeat = b"\x03\x01\x02\x03\x04".to_vec();
        for part in [
            "localip0",
            "10.0.0.2",
            "localport",
            "40000",
            "gamename",
            "mschargedwii",
            "dwc_pid",
            &games.anosch.to_string(),
            "dwc_mtype",
            "0",
            "AP",
            "463715253",
        ] {
            heartbeat.extend_from_slice(part.as_bytes());
            heartbeat.push(0);
        }
        heartbeat.extend_from_slice(&[0; 3]);
        master.answer(&heartbeat, "203.0.113.5:40000".parse().unwrap());
        let (activity, pairings) = (Activity::default(), Pairings::default());
        let now = Now {
            master: &master,
            activity: &activity,
            pairings: &pairings,
        };
        let detail = detail(&games.pool, &gpcm, &now, games.anosch)
            .await
            .unwrap()
            .unwrap();
        let technical = &detail.technical;
        let [build] = &technical.builds[..] else {
            panic!("one build: {:?}", technical.builds.len());
        };
        assert_eq!(build.build.as_deref(), Some("1.1.0+g0123456789ab"));
        assert_eq!(build.os.as_deref(), Some("Linux (SteamOS), x86_64"));
        assert_eq!((build.release.as_str(), build.series), ("R4QE", 1));
        assert_eq!(technical.errors[0].code, 86420);
        assert!(technical.refusals.is_empty());
        let json = serde_json::to_value(technical).unwrap();
        assert_eq!(json["sessions"][0]["version"]["region"], "US");
        assert_eq!(json["sees"], "everyone");
        assert_eq!(detail.profile.mii_name.as_deref(), Some("Anosch"));
        assert_eq!(detail.profile.friend_code, "0868-9934-5920");
        assert_eq!(
            (detail.profile.user_id, detail.profile.release.as_str()),
            (1, "R4QE")
        );

        let [ranked, friends] = &detail.stats[..] else {
            panic!("two modes");
        };
        assert_eq!((ranked.mode, friends.mode), ("ranked", "friends"));
        let series = &ranked.record.series;
        assert_eq!(
            (series.played, series.won, series.lost, series.drawn),
            (1, 1, 0, 0)
        );
        let played = &ranked.record.games;
        assert_eq!((played.played, played.won, played.lost), (3, 2, 1));
        assert_eq!((played.goals_for, played.goals_against), (7, 5));
        assert_eq!(ranked.captains[0].captain, "mario");
        assert_eq!(ranked.captains[0].games, 3);
        assert_eq!(
            (
                friends.record.series.played,
                friends.record.series.in_progress
            ),
            (1, 1)
        );
        // The page reads each mode's record as `series` and `games`.
        assert_eq!(
            serde_json::to_value(&detail.stats).unwrap()[0],
            serde_json::json!({
                "mode": "ranked",
                "series": {"played": 1, "won": 1, "lost": 0, "drawn": 0, "disputed": 0,
                           "abandoned": 0, "in_progress": 0},
                "games": {"played": 3, "won": 2, "lost": 1, "drawn": 0, "goals_for": 7,
                          "goals_against": 5},
                "captains": [{"captain": "mario", "games": 3}],
            })
        );

        // 13 points: second with Profile 8, behind 20.
        let [season] = &detail.standing[..] else {
            panic!("one board");
        };
        assert_eq!((season.rank, season.entries, season.score), (2, 3, 13));

        let ids: Vec<_> = detail.matches.iter().map(|played| played.id).collect();
        assert_eq!(ids, [going, won]);
        let last = &detail.matches[1];
        assert_eq!(
            (last.result, last.games_won, last.games_lost),
            (Some("won"), 2, 1)
        );
        assert_eq!(
            (last.opponent.mii.as_str(), last.opponent.profile_id),
            ("Sam", Some(games.sam))
        );
        let first = &detail.matches[0];
        assert_eq!((first.side, first.result), (Side::Away, None));
        assert_eq!(
            (first.opponent.mii.as_str(), first.opponent.profile_id),
            ("Sam", None)
        );

        // Sam lost the same series.
        let sam = detail_of(&games, games.sam).await;
        assert_eq!(sam.stats[0].record.series.lost, 1);
        assert_eq!(sam.stats[0].record.games.goals_for, 5);
        assert!(
            super::detail(&games.pool, &gpcm, &now, 1_234_567_890)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[sqlx::test]
    async fn a_player_with_recharged_open_shows_on_the_profile_they_play_with(pool: PgPool) {
        // Ruffus has a US and a European Mii on one console (the US one
        // logged in last), Sam one; nobody is logged in to WFC.
        accounts::log_in(&pool, 42).await.unwrap();
        accounts::log_in(&pool, 43).await.unwrap();
        let login = |gsbrcd: &'static str, mii: &'static str, user_id: i64| {
            let pool = pool.clone();
            async move {
                accounts::profile_login(&pool, user_id, gsbrcd, Some(mii), "10.0.0.1")
                    .await
                    .unwrap()
                    .profile_id
            }
        };
        let eu = login("R4QPbbbbbbb", "anosch", 42).await;
        let us = login("R4QEaaaaaaa", "Ruffus", 42).await;
        let sam = login("R4QEccccccc", "Sam", 43).await;
        sqlx::query!(
            "UPDATE profiles SET last_login_at = now() - interval '3 days' WHERE profile_id = $1",
            eu,
        )
        .execute(&pool)
        .await
        .unwrap();
        // Ruffus's game runs the European disc, in its menus; Sam closed
        // Recharged two minutes ago; Nelly has the launcher open but no Mii.
        let ruffus = sqlx::query_scalar!(
            "INSERT INTO players (display_name, heartbeat_at, activity, screen, game)
             VALUES ('Ruffus', now(), 'game', 'menus', 'R4QP') RETURNING player_id"
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let sam_player = sqlx::query_scalar!(
            "INSERT INTO players (display_name, heartbeat_at, activity)
             VALUES ('Sam', now() - interval '2 minutes', 'game') RETURNING player_id"
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query!("INSERT INTO players (display_name, heartbeat_at) VALUES ('Nelly', now())")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query!(
            "INSERT INTO player_wfc_profiles (profile_id, player_id)
             VALUES ($1, $3), ($2, $3), ($4, $5)",
            eu,
            us,
            ruffus,
            sam,
            sam_player,
        )
        .execute(&pool)
        .await
        .unwrap();
        let gpcm = Gpcm::new(pool.clone(), Arc::new(Tickets::default()), Arc::default());

        let players = read(&pool, &gpcm, &Search::default()).await.unwrap();
        assert_eq!((players.totals.online, players.totals.recharged), (0, 2));
        let order: Vec<i32> = players.profiles.iter().map(|p| p.profile_id).collect();
        assert_eq!(
            order,
            [accounts::CPU_BUDDY, eu, sam, us],
            "online first, then by login"
        );
        let shown = |id: i32| {
            players
                .profiles
                .iter()
                .find(|p| p.profile_id == id)
                .unwrap()
                .recharged
                .clone()
        };
        let playing = shown(eu).expect("the European Mii is the one in the game");
        assert_eq!(
            (
                playing.name.as_str(),
                playing.activity,
                playing.screen.as_deref()
            ),
            ("Ruffus", "game", Some("menus"))
        );
        assert_eq!(playing.player_id, ruffus);
        assert!(shown(us).is_none() && shown(sam).is_none());
        // Every profile bound to a player names them, Recharged open or not.
        let player = |id: i32| {
            let profile = players
                .profiles
                .iter()
                .find(|p| p.profile_id == id)
                .unwrap();
            profile.player.clone()
        };
        assert_eq!(
            [eu, us, sam, accounts::CPU_BUDDY].map(player),
            [
                Some("Ruffus".into()),
                Some("Ruffus".into()),
                Some("Sam".into()),
                None
            ]
        );

        // A launcher that says no game: the Mii that logged in last.
        sqlx::query!(
            "UPDATE players SET activity = NULL, screen = NULL, game = NULL WHERE player_id = $1",
            ruffus,
        )
        .execute(&pool)
        .await
        .unwrap();
        let players = read(&pool, &gpcm, &Search::default()).await.unwrap();
        let open = players.profiles.iter().find_map(|p| {
            p.recharged
                .as_ref()
                .map(|r| (p.profile_id, r.activity, r.screen.clone()))
        });
        assert_eq!(open, Some((us, "launcher", None)));
        assert_eq!(players.profiles[1].profile_id, us);

        // A profile's own page says the same.
        let (master, activity, pairings) =
            (Master::default(), Activity::default(), Pairings::default());
        let now = Now {
            master: &master,
            activity: &activity,
            pairings: &pairings,
        };
        let page = |id| detail(&pool, &gpcm, &now, id);
        let us_page = page(us).await.unwrap().unwrap();
        assert_eq!(
            us_page.profile.recharged.map(|r| r.activity),
            Some("launcher")
        );
        assert!(page(eu).await.unwrap().unwrap().profile.recharged.is_none());
    }

    #[sqlx::test]
    async fn a_sets_match_shows_as_the_set_not_ranked(pool: PgPool) {
        // Mario challenged Luigi; Bowser found Wario by a search; Peach plays
        // RANKED. All their games searched as for RANKED (3), then played (2).
        let mut profiles = vec![];
        for (account, game, mii) in [
            (1, "R4QEaaaaaaa", "Mario"),
            (2, "R4QEbbbbbbb", "Bowser"),
            (3, "R4QEccccccc", "Peach"),
        ] {
            accounts::log_in(&pool, account).await.unwrap();
            let profile = accounts::profile_login(&pool, account, game, Some(mii), "10.0.0.1")
                .await
                .unwrap();
            profiles.push(profile.profile_id);
        }
        let [mario, bowser, peach] = profiles[..] else {
            unreachable!()
        };
        let players: Vec<i64> = sqlx::query_scalar!(
            "INSERT INTO players (display_name) VALUES ('Mario'), ('Luigi') RETURNING player_id"
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let set = |random: bool| {
            let pool = pool.clone();
            let (home, away) = (players[0], players[1]);
            async move {
                sqlx::query_scalar!(
                    "INSERT INTO matches (kind, state, home, away, rule_set, rules, rules_hash, random)
                     VALUES ('test', 'accepted', $1, $2, 'Casual', '{}', 'hash', $3)
                     RETURNING match_id",
                    home,
                    away,
                    random,
                )
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        let (challenge, search) = (set(false).await, set(true).await);
        let pairings = Arc::<Pairings>::default();
        let gpcm = Gpcm::new(pool.clone(), Arc::new(Tickets::default()), Arc::default())
            .with_pairings(pairings.clone());
        pairings.ready_one_on_one(challenge, 0, mario, "R4QE");
        pairings.ready_one_on_one(search, 0, bowser, "R4QE");
        for profile_id in profiles.iter().copied() {
            gpcm.fake_login(profile_id, std::net::IpAddr::from([10, 0, 0, 1]));
            gpcm.fake_status(profile_id, 3);
            gpcm.fake_status(profile_id, 2);
        }

        let listed = read(&pool, &gpcm, &Search::default()).await.unwrap();
        let online = |profile_id| {
            let player = listed.profiles.iter().find(|p| p.profile_id == profile_id);
            serde_json::to_value(&player.unwrap().online).unwrap()
        };
        assert_eq!(online(mario)["matchmaking"], "set");
        assert_eq!(
            online(mario)["set"],
            serde_json::json!({"match_id": challenge, "kind": "challenge"})
        );
        assert_eq!(online(bowser)["set"]["kind"], "random");
        assert_eq!(online(peach)["matchmaking"], "anybody");
        assert!(online(peach)["set"].is_null());

        // A profile's page says the same.
        let (master, activity) = (Master::default(), Activity::default());
        let now = Now {
            master: &master,
            activity: &activity,
            pairings: &pairings,
        };
        let page = detail(&pool, &gpcm, &now, mario).await.unwrap().unwrap();
        let online = serde_json::to_value(&page.profile.online).unwrap();
        assert_eq!(online["set"]["kind"], "challenge");
    }

    async fn detail_of(games: &crate::admin::matches::tests::Games, profile_id: i32) -> Detail {
        let gpcm = Gpcm::new(
            games.pool.clone(),
            Arc::new(Tickets::default()),
            Arc::default(),
        );
        let (master, activity, pairings) =
            (Master::default(), Activity::default(), Pairings::default());
        let now = Now {
            master: &master,
            activity: &activity,
            pairings: &pairings,
        };
        detail(&games.pool, &gpcm, &now, profile_id)
            .await
            .unwrap()
            .unwrap()
    }
}
