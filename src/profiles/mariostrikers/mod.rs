//! mariostrikers.gg, the community's site, which keeps MSC's rated play: a
//! player's rank, ELO and title there, shown beside their name
//! (docs/profiles.md, "mariostrikers.gg"). The site knows players by their
//! Discord account, so only Discord players have one.
//!
//! Its Recharged API (`/api/recharged/v1`, behind `MARIOSTRIKERS_API_KEY`)
//! gives the rating and the title (MSC's titles only) in one answer, and the
//! rank ladder. Nothing waits for the site: [`standing`] answers from
//! what is kept and asks the site again in the background when that is
//! missing or old, within a budget of asks a minute, so a player's rank shows
//! from the next time the launcher asks.
//!
//! A player who signs in with Discord gets their profile there too, the one
//! they have or a new one ([`log_in`]): the server passes the login's access
//! token on to the site once, which asks Discord whose it is. A player who
//! signed in before gets theirs when their launcher next trades its Discord
//! tokens ([`link`]).
//!
//! The season's whole ladder comes from the site's public leaderboard
//! ([`ladder`]). RANKED results go to the site while an owner has them
//! switched on (`reports`).

use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use reqwest::{StatusCode, Url, header::RETRY_AFTER};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::{info, warn};

use super::discord::AccessToken;

pub mod ladder;
mod reports;

pub use ladder::ladder;

/// The site, unless `MARIOSTRIKERS_URL` names another (a test server's).
pub const DEFAULT_URL: &str = "https://mariostrikers.gg";
/// A standing is asked again after this.
const FRESH: Duration = Duration::from_secs(5 * 60);
/// A Discord account without a profile there is asked again after this.
const MISSING_FRESH: Duration = Duration::from_secs(15 * 60);
/// An ask that failed is tried again after this.
const RETRY: Duration = Duration::from_secs(60);
/// The rank ladder is asked again after this.
const RANKS_FRESH: Duration = Duration::from_secs(60 * 60);
/// Players asked at most a minute, one of the site's asks each (it takes 600
/// a minute for the key).
const BUDGET: u32 = 100;
/// Players kept at most; beyond, those not asked for lately go.
const MAX_KEPT: usize = 20_000;

/// `MARIOSTRIKERS_API_KEY` and `MARIOSTRIKERS_URL`.
#[derive(Clone)]
pub struct Settings {
    pub url: Url,
    pub key: String,
}

impl std::fmt::Debug for Settings {
    /// The key stays out of logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings")
            .field("url", &self.url.as_str())
            .finish_non_exhaustive()
    }
}

/// A player's standing on mariostrikers.gg, as the launcher and the game show
/// it. A player who hides their statistics there has a title only.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Standing {
    /// Their MSC 1v1 rank this season, e.g. `Silver II` (`Unranked` until
    /// their placement matches are played).
    pub rank: Option<String>,
    /// The rank's tier, e.g. `Silver`, for its colour.
    pub tier: Option<String>,
    pub elo: Option<i64>,
    /// Their placement matches, while they are still to be played.
    pub placement: Option<Placement>,
    /// The title they chose, in capitals, e.g. `TOURNAMENT WINNER`.
    pub title: Option<String>,
    /// Its look on the site (`free`, `season`, `special`, ...).
    pub title_style: Option<String>,
}

/// The placement matches played of those a rank needs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Placement {
    pub played: i64,
    pub required: i64,
}

impl Standing {
    fn is_empty(&self) -> bool {
        self.rank.is_none() && self.title.is_none()
    }
}

/// The site's answers, as far as they are read.
#[derive(Deserialize)]
struct PlayerAnswer {
    player: RatedPlayer,
}

#[derive(Deserialize)]
struct RatedPlayer {
    /// The site's `""` for none, and for a title of another game.
    #[serde(default)]
    title: String,
    #[serde(default)]
    title_style: String,
    msc_1v1: Option<Rating>,
}

#[derive(Deserialize)]
struct Rating {
    elo: f64,
    rank: Rank,
    placement: Option<PlacementAnswer>,
}

#[derive(Deserialize)]
struct PlacementAnswer {
    #[serde(default)]
    played: i64,
    #[serde(default)]
    required: i64,
    #[serde(default)]
    complete: bool,
}

#[derive(Deserialize)]
struct Rank {
    number: i64,
    name: String,
}

#[derive(Deserialize)]
struct RanksAnswer {
    ranks: Vec<LadderRank>,
}

#[derive(Clone, Deserialize)]
struct LadderRank {
    number: i64,
    #[serde(default)]
    name: String,
    tier: String,
}

/// An error answer: its `code` (`INVALID_DISCORD_TOKEN`, ...) and message.
#[derive(Deserialize)]
struct SiteError {
    code: String,
    #[serde(default)]
    error: String,
}

/// A player's standing as asked.
struct Kept {
    /// None: no profile there.
    standing: Option<Standing>,
    /// When it is asked again.
    until: Instant,
    /// An ask is on its way.
    asking: bool,
}

#[derive(Default)]
struct Cache {
    players: HashMap<String, Kept>,
    /// The rank ladder, and when it is asked again.
    ranks: Option<(Vec<LadderRank>, Instant)>,
    /// The minute's asks so far, and when the minute began.
    asked: u32,
    minute: Option<Instant>,
    /// The site said to wait (429) until then.
    paused_until: Option<Instant>,
    /// The Discord accounts [`link`] gave their profile there in this run.
    linked: HashSet<String>,
}

impl Cache {
    /// Whether one more player may be asked now (and counts it).
    fn take_budget(&mut self, now: Instant) -> bool {
        if self.paused_until.is_some_and(|until| now < until) {
            return false;
        }
        if self
            .minute
            .is_none_or(|began| now.duration_since(began) >= Duration::from_secs(60))
        {
            self.minute = Some(now);
            self.asked = 0;
        }
        if self.asked >= BUDGET {
            return false;
        }
        self.asked += 1;
        true
    }

    /// Room for one more player: those whose time has long passed go first.
    fn make_room(&mut self, now: Instant) {
        if self.players.len() < MAX_KEPT {
            return;
        }
        self.players
            .retain(|_, kept| kept.asking || kept.until + FRESH > now);
        if self.players.len() >= MAX_KEPT {
            self.players.clear();
        }
    }
}

pub struct MarioStrikers {
    settings: Settings,
    http: reqwest::Client,
    cache: Mutex<Cache>,
    ladder: tokio::sync::Mutex<ladder::Kept>,
}

/// The site for the process, once the profile service starts with a key.
static SITE: OnceLock<MarioStrikers> = OnceLock::new();

/// Uses `settings` from now on (the first call only), and sends RANKED
/// results while an owner has them switched on.
pub fn start(settings: Settings, http: reqwest::Client, pool: PgPool) {
    info!("mariostrikers.gg standings from {}", settings.url);
    if SITE.set(MarioStrikers::new(settings, http)).is_ok()
        && let Some(site) = SITE.get()
    {
        tokio::spawn(reports::run(site, pool));
    }
}

/// The standing of the Discord account `discord_id` as kept, none without a
/// key, before the first answer, or without a profile there.
pub fn standing(discord_id: &str) -> Option<Standing> {
    // A Discord account id is digits, which go into the site's paths.
    if discord_id.is_empty() || !discord_id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    SITE.get()?.standing(discord_id)
}

/// Gives the Discord account `discord_id`, which just signed in with `token`
/// (our Discord application's, with `identify`), its profile on the site: the
/// one it has, or a new one. In the background; the token goes with this one
/// request and is then dropped. Nothing without a key.
pub fn log_in(discord_id: &str, token: AccessToken) {
    let Some(site) = SITE.get() else {
        return;
    };
    let discord_id = discord_id.to_owned();
    tokio::spawn(async move { site.log_in(discord_id, token).await });
}

/// [`log_in`] once a run for each Discord account: for the launcher's Discord
/// tokens, which it trades at every start, so that a player who signed in
/// before the site knew our application gets their profile too.
pub fn link(discord_id: &str, token: AccessToken) {
    let Some(site) = SITE.get() else {
        return;
    };
    if site
        .cache
        .lock()
        .unwrap()
        .linked
        .insert(discord_id.to_owned())
    {
        log_in(discord_id, token);
    }
}

impl MarioStrikers {
    fn new(settings: Settings, http: reqwest::Client) -> Self {
        Self {
            settings,
            http,
            cache: Mutex::default(),
            ladder: tokio::sync::Mutex::default(),
        }
    }

    fn standing(&'static self, discord_id: &str) -> Option<Standing> {
        let now = Instant::now();
        let mut cache = self.cache.lock().unwrap();
        let (kept, ask) = match cache.players.get(discord_id) {
            Some(kept) => (kept.standing.clone(), !kept.asking && now >= kept.until),
            None => (None, true),
        };
        if ask && cache.take_budget(now) {
            cache.make_room(now);
            let entry = cache.players.entry(discord_id.to_owned()).or_insert(Kept {
                standing: None,
                until: now,
                asking: false,
            });
            entry.asking = true;
            let discord_id = discord_id.to_owned();
            tokio::spawn(async move { self.refresh(discord_id).await });
        }
        kept
    }

    /// Asks the site for `discord_id`'s standing and keeps the answer.
    async fn refresh(&self, discord_id: String) {
        let answer = self.ask_standing(&discord_id).await;
        let now = Instant::now();
        let mut cache = self.cache.lock().unwrap();
        // On a failure, the standing kept until now stays.
        let kept = cache
            .players
            .get(&discord_id)
            .and_then(|kept| kept.standing.clone());
        let (standing, until) = match answer {
            Ok(Some(standing)) => (Some(standing), now + FRESH),
            Ok(None) => (None, now + MISSING_FRESH),
            Err(Failure::Wait(wait)) => {
                cache.paused_until = Some(now + wait);
                (kept, now + wait)
            }
            Err(Failure::Other(error)) => {
                warn!("mariostrikers.gg: no standing for a player: {error}");
                (kept, now + RETRY)
            }
        };
        cache.players.insert(
            discord_id,
            Kept {
                standing,
                until,
                asking: false,
            },
        );
    }

    /// The standing, none without a profile.
    async fn ask_standing(&self, discord_id: &str) -> Result<Option<Standing>, Failure> {
        let path = format!("api/recharged/v1/players/{discord_id}");
        let Some(PlayerAnswer { player }) = self.get(&path, true).await? else {
            return Ok(None);
        };
        let mut standing = Standing::default();
        if let Some(rating) = player.msc_1v1 {
            standing.tier = self.tier(rating.rank.number).await;
            standing.rank = Some(rating.rank.name);
            standing.elo = Some(rating.elo.round() as i64);
            standing.placement = rating
                .placement
                .filter(|placement| !placement.complete && placement.required > 0)
                .map(|placement| Placement {
                    played: placement.played,
                    required: placement.required,
                });
        }
        let given = |text: String| Some(text.trim().to_owned()).filter(|text| !text.is_empty());
        standing.title = given(player.title);
        if standing.title.is_some() {
            standing.title_style = given(player.title_style);
        }
        Ok((!standing.is_empty()).then_some(standing))
    }

    async fn log_in(&self, discord_id: String, token: AccessToken) {
        match self.post_player(&token).await {
            Ok(created) => {
                info!(created, "mariostrikers.gg: a Discord player logged in");
                // Asked again from the next look: the profile may be new.
                self.cache.lock().unwrap().players.remove(&discord_id);
            }
            Err(error) => warn!("mariostrikers.gg: a Discord player's login failed: {error}"),
        }
    }

    /// The site's `POST /players` with `token`: whether it made the profile
    /// now (`201`) or had it (`200`).
    async fn post_player(&self, token: &AccessToken) -> Result<bool, String> {
        #[derive(Serialize)]
        struct Login<'a> {
            discord_access_token: &'a str,
        }
        let url = self
            .settings
            .url
            .join("api/recharged/v1/players")
            .map_err(|error| error.to_string())?;
        let response = self
            .http
            .post(url)
            .bearer_auth(&self.settings.key)
            .json(&Login {
                discord_access_token: token.secret(),
            })
            .send()
            .await
            .map_err(|error| error.without_url().to_string())?;
        match response.status() {
            StatusCode::CREATED => Ok(true),
            StatusCode::OK => Ok(false),
            // Until the site registers our Discord application, the route
            // is unknown.
            StatusCode::NOT_FOUND => Err("our Discord application is not registered there".into()),
            status => {
                let code = response
                    .json::<SiteError>()
                    .await
                    .map(|error| error.code)
                    .unwrap_or_default();
                Err(format!("{status} {code}"))
            }
        }
    }

    /// The tier of rank `number`, from the ladder.
    async fn tier(&self, number: i64) -> Option<String> {
        let ranks = self.ranks().await;
        ranks
            .into_iter()
            .find(|rank| rank.number == number)
            .map(|rank| rank.tier)
    }

    /// The rank ladder (asked once an hour), none while the site fails.
    async fn ranks(&self) -> Vec<LadderRank> {
        let now = Instant::now();
        {
            let cache = self.cache.lock().unwrap();
            if let Some((ranks, until)) = &cache.ranks
                && now < *until
            {
                return ranks.clone();
            }
        }
        let ranks = match self
            .get::<RanksAnswer>("api/recharged/v1/ranks", true)
            .await
        {
            Ok(Some(answer)) => answer.ranks,
            Ok(None) | Err(_) => Vec::new(),
        };
        let until = now + if ranks.is_empty() { RETRY } else { RANKS_FRESH };
        self.cache.lock().unwrap().ranks = Some((ranks.clone(), until));
        ranks
    }

    /// The site's answer at `path`, with the key when `keyed`; none for 404.
    async fn get<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        keyed: bool,
    ) -> Result<Option<T>, Failure> {
        let url = self
            .settings
            .url
            .join(path)
            .map_err(|error| Failure::Other(error.to_string()))?;
        let mut request = self.http.get(url);
        if keyed {
            request = request.bearer_auth(&self.settings.key);
        }
        let response = request
            .send()
            .await
            .map_err(|error| Failure::Other(error.without_url().to_string()))?;
        match response.status() {
            StatusCode::NOT_FOUND => Ok(None),
            StatusCode::TOO_MANY_REQUESTS => {
                let wait = response
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|value| value.to_str().ok()?.trim().parse().ok())
                    .map_or(RETRY, Duration::from_secs);
                Err(Failure::Wait(
                    wait.clamp(Duration::from_secs(1), RETRY * 10),
                ))
            }
            status if status.is_success() => response
                .json()
                .await
                .map(Some)
                .map_err(|error| Failure::Other(error.without_url().to_string())),
            status => Err(Failure::Other(format!("{path}: {status}"))),
        }
    }
}

enum Failure {
    /// The site asks to wait this long (429).
    Wait(Duration),
    Other(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_budget_is_a_minute_s() {
        let mut cache = Cache::default();
        let now = Instant::now();
        for _ in 0..BUDGET {
            assert!(cache.take_budget(now));
        }
        assert!(!cache.take_budget(now + Duration::from_secs(59)));
        assert!(cache.take_budget(now + Duration::from_secs(60)));
    }

    #[test]
    fn a_pause_holds_every_ask() {
        let mut cache = Cache::default();
        let now = Instant::now();
        cache.paused_until = Some(now + Duration::from_secs(30));
        assert!(!cache.take_budget(now));
        assert!(cache.take_budget(now + Duration::from_secs(30)));
    }

    /// Against the site itself, with `MARIOSTRIKERS_API_KEY` (and
    /// `MARIOSTRIKERS_DISCORD_ID`, a Discord account with a profile there):
    /// `cargo test mariostrikers -- --ignored`.
    #[tokio::test]
    #[ignore = "asks mariostrikers.gg"]
    async fn the_site_answers() {
        let key = std::env::var("MARIOSTRIKERS_API_KEY").expect("MARIOSTRIKERS_API_KEY");
        let discord_id =
            std::env::var("MARIOSTRIKERS_DISCORD_ID").expect("MARIOSTRIKERS_DISCORD_ID");
        let site = MarioStrikers::new(
            Settings {
                url: Url::parse(DEFAULT_URL).unwrap(),
                key,
            },
            reqwest::Client::new(),
        );
        let standing = site
            .ask_standing(&discord_id)
            .await
            .ok()
            .flatten()
            .expect("a standing");
        println!("{standing:?}");
        assert!(standing.rank.is_some() || standing.title.is_some());
        assert!(matches!(
            site.ask_standing("100000000000000001").await,
            Ok(None)
        ));
    }

    #[test]
    fn the_site_s_answers_are_read() {
        let answer: PlayerAnswer = serde_json::from_str(
            r#"{"player": {"discord_id": "195905866527014912", "player_id": 223, "name": "GoldCobra",
                "title": "WFC 200-0 SEASON WORLD RECORD", "title_style": "special",
                "stats_hidden": false, "msc_1v1": {"season": {"id": 3}, "elo": 811.6,
                "rank": {"number": 5, "name": "Silver II"}, "placement": {"played": 5}}}}"#,
        )
        .unwrap();
        assert_eq!(answer.player.title, "WFC 200-0 SEASON WORLD RECORD");
        assert_eq!(answer.player.title_style, "special");
        let rating = answer.player.msc_1v1.unwrap();
        assert_eq!((rating.elo.round() as i64, rating.rank.number), (812, 5));
        assert_eq!(rating.rank.name, "Silver II");

        let placing: PlacementAnswer =
            serde_json::from_str(r#"{"played": 1, "required": 5, "complete": false}"#).unwrap();
        assert_eq!(
            (placing.played, placing.required, placing.complete),
            (1, 5, false)
        );

        let hidden: PlayerAnswer = serde_json::from_str(
            r#"{"player": {"player_id": 7, "title": "", "title_style": "", "stats_hidden": true,
                "msc_1v1": null}}"#,
        )
        .unwrap();
        assert!(hidden.player.msc_1v1.is_none());
        assert_eq!(hidden.player.title, "");

        let error: SiteError = serde_json::from_str(
            r#"{"error": "Discord does not accept the access token", "code": "INVALID_DISCORD_TOKEN"}"#,
        )
        .unwrap();
        assert_eq!(error.code, "INVALID_DISCORD_TOKEN");
    }
}
