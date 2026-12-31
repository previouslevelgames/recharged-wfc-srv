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
//! tokens ([`link`]). Where RANKED needs Discord, it needs that profile too
//! ([`ranked_profile`]): the site rates RANKED results by it.
//!
//! The season's whole ladder comes from the site's public leaderboard
//! ([`ladder`]). RANKED results go to the site while an owner has them
//! switched on (`reports`), which gives the players XP for them ([`xp`]):
//! each player's own alone, so never part of a [`Standing`].

use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use reqwest::{StatusCode, Url, header::RETRY_AFTER};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use tracing::{info, warn};

use super::discord::AccessToken;

pub mod ladder;
mod nations;
mod reports;
mod titles;
mod xp;

pub use ladder::ladder;
pub use titles::{PickError, pick_title, titles};
pub use xp::{Unavailable, xp, xp_of_match};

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
/// After a RANKED result the site took, its players are asked again this
/// long after, while it works their new rating out.
const RATED_AFTER: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(45),
];
/// Players asked at most a minute, one of the site's asks each (it takes 600
/// a minute for the key): for their standing, and as many for their XP.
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
/// it. A player who hides their statistics there has a title only: the
/// server knows their ELO ([`elo`]) but tells nobody.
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
    /// Their season reward level this season.
    pub season_reward: Option<SeasonReward>,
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

/// A season reward level: `number` 0 while the placement matches are
/// played, then 1 (Bronze) to 7 (Strikers Titan), with the `wins` of the
/// `required` ones the level asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct SeasonReward {
    #[serde(default)]
    pub number: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub wins: i64,
    #[serde(default)]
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
    /// The Discord account's id (a title pick's answer says whose it is).
    #[serde(default)]
    discord_id: String,
    /// The site's `""` for none, and for a title of another game.
    #[serde(default)]
    title: String,
    #[serde(default)]
    title_style: String,
    /// They hide their statistics there: the site still gives our key their
    /// rating, which only the server uses.
    #[serde(default)]
    stats_hidden: bool,
    msc_1v1: Option<Rating>,
}

#[derive(Deserialize)]
struct Rating {
    elo: f64,
    rank: Rank,
    placement: Option<PlacementAnswer>,
    #[serde(default)]
    season_reward_level: Option<SeasonReward>,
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
    /// None: no profile there, or nothing to show of it.
    standing: Option<Standing>,
    /// The ELO the site gave, shown or hidden.
    elo: Option<i64>,
    /// The site has a profile for the account: it answered with one, or
    /// took its login.
    profile: bool,
    /// When the site gave the standing.
    answered: Option<Instant>,
    /// When the site last took the account's login.
    logged_in: Option<Instant>,
    /// When it is asked again.
    until: Instant,
    /// An ask is on its way.
    asking: bool,
    /// The site failed before its first answer: none counts as known (no
    /// profile there) until it answers, so a RANKED ticket says no ELO.
    failed: bool,
}

impl Kept {
    /// Nothing known yet, asked from `now`.
    fn new(now: Instant) -> Self {
        Self {
            standing: None,
            elo: None,
            profile: false,
            answered: None,
            logged_in: None,
            until: now,
            asking: false,
            failed: false,
        }
    }

    fn ranked_profile(&self) -> RankedProfile {
        if self.profile || (self.answered.is_none() && self.failed) {
            RankedProfile::Ready
        } else if self.answered.is_some() {
            RankedProfile::Missing
        } else {
            RankedProfile::Unknown
        }
    }
}

/// Whether a Discord account may play RANKED as far as the site goes, where
/// RANKED needs Discord (docs/profiles.md, "RANKED needs Discord").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RankedProfile {
    /// It has its profile there. Also without a key, and while the site has
    /// failed before its first answer: RANKED goes on while the site is down.
    Ready,
    /// The site answered that it has no profile: no login reached it.
    Missing,
    /// The site has not answered yet (it is being asked).
    Unknown,
}

/// What one kind of ask may take of the site: [`BUDGET`] a minute.
#[derive(Default)]
struct Budget {
    /// The minute's asks so far, and when the minute began.
    asked: u32,
    minute: Option<Instant>,
    /// The site said to wait (429) until then.
    paused_until: Option<Instant>,
}

impl Budget {
    /// Whether one more player may be asked now (and counts it).
    fn take(&mut self, now: Instant) -> bool {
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
}

#[derive(Default)]
struct Cache {
    players: HashMap<String, Kept>,
    /// The rank ladder, and when it is asked again.
    ranks: Option<(Vec<LadderRank>, Instant)>,
    asks: Budget,
    /// The Discord accounts [`link`] gave their profile there in this run.
    linked: HashSet<String>,
    /// The ladder as last read, and when; whether a read is on its way.
    ladder: Option<(std::sync::Arc<ladder::Ladder>, Instant)>,
    ladder_asking: bool,
}

impl Cache {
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
    /// The players' XP, which only its player is given ([`xp`]).
    xp: Mutex<xp::Cache>,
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
        tokio::spawn(nations::run(site, pool.clone()));
        tokio::spawn(reports::run(site, pool));
    }
}

/// A RANKED match just finished: its result goes to the site now, if it
/// goes ([`reports`]), not at the next minute.
pub fn ranked_finished() {
    if SITE.get().is_some() {
        reports::wake();
    }
}

/// Keeps the ELO the player of a RANKED match's side has now, the first time
/// that side reports (docs/reports.md, "ELO at the start"): the site rates the
/// match only after it ends, so this is the ELO it was played at, hidden or
/// not ([`elo`]). A side whose player has none (no Discord, no key, the site
/// not answered yet) is looked at once too, and keeps none.
pub async fn note_elo(pool: &PgPool, match_id: i64, side: &str) -> Result<(), sqlx::Error> {
    note_elo_by(pool, match_id, side, elo).await
}

/// [`note_elo`], with the ELO of a Discord account from `elo`.
async fn note_elo_by(
    pool: &PgPool,
    match_id: i64,
    side: &str,
    elo: impl Fn(&str) -> Option<i64>,
) -> Result<(), sqlx::Error> {
    let Some(row) = sqlx::query!(
        r#"SELECT account.external_id AS "discord?"
           FROM online_match_sides s
           LEFT JOIN player_wfc_profiles bound ON bound.profile_id = s.profile_id
           LEFT JOIN player_identities account
             ON account.player_id = bound.player_id AND account.provider = 'discord'
           WHERE s.match_id = $1 AND s.side = $2 AND s.elo_at IS NULL
           LIMIT 1"#,
        match_id,
        side,
    )
    .fetch_optional(pool)
    .await?
    else {
        return Ok(());
    };
    let elo = row
        .discord
        .as_deref()
        .and_then(&elo)
        .and_then(|elo| i32::try_from(elo).ok());
    sqlx::query!(
        "UPDATE online_match_sides SET elo = $3, elo_at = now()
         WHERE match_id = $1 AND side = $2 AND elo_at IS NULL",
        match_id,
        side,
        elo,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// The standing of the Discord account `discord_id` as kept, none without a
/// key, before the first answer, or without a profile there.
pub fn standing(discord_id: &str) -> Option<Standing> {
    look(discord_id).standing
}

/// The ELO of the Discord account `discord_id`, for the server's own use
/// (RANKED by skill, a Ranked Rush's opponents): theirs also when they hide
/// their statistics, which the launcher and the game never get. None without
/// a key, before the site's first answer, or between two seasons.
pub fn elo(discord_id: &str) -> Option<i64> {
    look(discord_id).elo
}

/// What is kept of a Discord account; asks the site again when that is
/// missing or old.
pub struct Look {
    pub standing: Option<Standing>,
    /// [`elo`].
    pub elo: Option<i64>,
    /// Whether the standing is known: false before the site's first answer
    /// for the account, when none means "not yet", not "no profile there".
    /// Without a key nobody has one, which is known.
    pub known: bool,
    pub ranked: RankedProfile,
}

impl Look {
    /// Of a player the site has nothing of, known so.
    pub fn nothing() -> Look {
        Look {
            standing: None,
            elo: None,
            known: true,
            ranked: RankedProfile::Ready,
        }
    }
}

/// [`Look`] of the Discord account `discord_id`.
pub fn look(discord_id: &str) -> Look {
    match SITE.get() {
        Some(site) if is_discord_id(discord_id) => site.look(discord_id),
        _ => Look::nothing(),
    }
}

/// Whether `id` can be a Discord account's: digits, which go into the site's
/// paths.
fn is_discord_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
}

/// Whether the Discord account `discord_id` may play RANKED as far as the
/// site goes; asks the site when it has not yet.
pub fn ranked_profile(discord_id: &str) -> RankedProfile {
    look(discord_id).ranked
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

/// [`log_in`] once a run for each Discord account the site has no profile
/// for that we know of (again after a login that failed): for the launcher's
/// Discord tokens, which it trades at every start, so that a player who
/// signed in before the site knew our application gets their profile too.
pub fn link(discord_id: &str, token: AccessToken) {
    let Some(site) = SITE.get() else {
        return;
    };
    if site.wants_login(discord_id)
        && site
            .cache
            .lock()
            .unwrap()
            .linked
            .insert(discord_id.to_owned())
    {
        log_in(discord_id, token);
    }
}

/// Whether [`link`] would pass the Discord account `discord_id`'s token on:
/// for a trade that has to ask Discord whose its token is first.
pub fn wants_login(discord_id: &str) -> bool {
    SITE.get().is_some_and(|site| site.wants_login(discord_id))
}

/// The ladder read after the standing has the newer ELO and rank: a minute
/// old at most. A player who hides their statistics there (no rank) keeps
/// them hidden.
fn newer_from_ladder(
    standing: &mut Standing,
    answered: Option<Instant>,
    ladder: &ladder::Ladder,
    read: Instant,
    discord_id: &str,
) {
    if standing.rank.is_none() || answered.is_some_and(|answered| answered >= read) {
        return;
    }
    let Some(row) = ladder.row(discord_id) else {
        return;
    };
    standing.elo = Some(row.elo);
    if row.rank.is_some() {
        standing.rank = row.rank.clone();
        standing.tier = row.tier.clone();
        standing.placement = None;
    }
}

impl MarioStrikers {
    fn new(settings: Settings, http: reqwest::Client) -> Self {
        Self {
            settings,
            http,
            cache: Mutex::default(),
            xp: Mutex::default(),
            ladder: tokio::sync::Mutex::default(),
        }
    }

    /// What is kept of `discord_id`; asks the site when it is missing or old.
    fn look(&'static self, discord_id: &str) -> Look {
        let now = Instant::now();
        let mut cache = self.cache.lock().unwrap();
        let (mut kept, elo, answered, failed, ranked, ask) = match cache.players.get(discord_id) {
            Some(kept) => (
                kept.standing.clone(),
                kept.elo,
                kept.answered,
                kept.failed,
                kept.ranked_profile(),
                !kept.asking && now >= kept.until,
            ),
            None => (None, None, None, false, RankedProfile::Unknown, true),
        };
        if let (Some(standing), Some((ladder, read))) = (kept.as_mut(), &cache.ladder) {
            newer_from_ladder(standing, answered, ladder, *read, discord_id);
        }
        // The ladder's when it is newer; a hidden one only as answered.
        let elo = kept.as_ref().and_then(|standing| standing.elo).or(elo);
        let ladder_old = cache
            .ladder
            .as_ref()
            .is_none_or(|(_, read)| now.duration_since(*read) >= ladder::FRESH);
        if ladder_old && !cache.ladder_asking {
            cache.ladder_asking = true;
            tokio::spawn(async move {
                self.ladder().await;
            });
        }
        if ask && cache.asks.take(now) {
            cache.make_room(now);
            let entry = cache
                .players
                .entry(discord_id.to_owned())
                .or_insert_with(|| Kept::new(now));
            entry.asking = true;
            let discord_id = discord_id.to_owned();
            tokio::spawn(async move { self.refresh(discord_id).await });
        }
        Look {
            standing: kept,
            elo,
            known: answered.is_some() || failed,
            ranked,
        }
    }

    /// Whether the site may lack a profile for `discord_id`, which no login
    /// in this run reached yet.
    fn wants_login(&self, discord_id: &str) -> bool {
        let cache = self.cache.lock().unwrap();
        !cache.linked.contains(discord_id)
            && !cache
                .players
                .get(discord_id)
                .is_some_and(|kept| kept.profile)
    }

    /// The site took a RANKED result of these players: their standings are
    /// asked again a few times ([`RATED_AFTER`]), within the budget, so that
    /// the new ELO shows without waiting for [`FRESH`].
    fn rated(&'static self, discord_ids: [String; 2]) {
        tokio::spawn(async move {
            let began = Instant::now();
            for after in RATED_AFTER {
                tokio::time::sleep_until((began + after).into()).await;
                for discord_id in &discord_ids {
                    let now = Instant::now();
                    {
                        let mut cache = self.cache.lock().unwrap();
                        if cache
                            .players
                            .get(discord_id)
                            .is_some_and(|kept| kept.asking)
                            || !cache.asks.take(now)
                        {
                            continue;
                        }
                        cache.make_room(now);
                        cache
                            .players
                            .entry(discord_id.clone())
                            .or_insert_with(|| Kept::new(now))
                            .asking = true;
                    }
                    self.refresh(discord_id.clone()).await;
                }
            }
        });
    }

    /// Asks the site for `discord_id`'s standing and keeps the answer.
    async fn refresh(&self, discord_id: String) {
        let began = Instant::now();
        let answer = self.ask_standing(&discord_id).await;
        let now = Instant::now();
        let mut cache = self.cache.lock().unwrap();
        // On a failure, the standing kept until now stays.
        let kept = cache
            .players
            .remove(&discord_id)
            .unwrap_or_else(|| Kept::new(now));
        // A login the site took while this ask was on its way made the
        // profile the ask may not have found: asked again at the next look.
        let logged_in_since = kept.logged_in.is_some_and(|at| at >= began);
        let failed = answer.is_err() && kept.answered.is_none();
        let (standing, elo, profile, answered, until) = match answer {
            Ok(Answer::Profile { standing, elo }) => (standing, elo, true, Some(now), now + FRESH),
            Ok(Answer::NoProfile) if logged_in_since => {
                (kept.standing, kept.elo, true, kept.answered, now)
            }
            Ok(Answer::NoProfile) => (None, None, false, Some(now), now + MISSING_FRESH),
            Err(Failure::Wait(wait)) => {
                cache.asks.paused_until = Some(now + wait);
                (
                    kept.standing,
                    kept.elo,
                    kept.profile,
                    kept.answered,
                    now + wait,
                )
            }
            Err(Failure::Other(error)) => {
                warn!("mariostrikers.gg: no standing for a player: {error}");
                (
                    kept.standing,
                    kept.elo,
                    kept.profile,
                    kept.answered,
                    now + RETRY,
                )
            }
        };
        cache.players.insert(
            discord_id,
            Kept {
                standing,
                elo,
                profile,
                answered,
                logged_in: kept.logged_in,
                until,
                asking: false,
                failed,
            },
        );
    }

    /// Whether the site has a profile for `discord_id`, and its standing.
    async fn ask_standing(&self, discord_id: &str) -> Result<Answer, Failure> {
        let path = format!("api/recharged/v1/players/{discord_id}");
        let Some(PlayerAnswer { player }) = self.get(&path, true).await? else {
            return Ok(Answer::NoProfile);
        };
        let elo = player
            .msc_1v1
            .as_ref()
            .map(|rating| rating.elo.round() as i64);
        Ok(Answer::Profile {
            standing: self.standing_of(player).await,
            elo,
        })
    }

    /// The standing of the site's `player` as shown; none with nothing to
    /// show. Without the statistics of one who hides them.
    async fn standing_of(&self, player: RatedPlayer) -> Option<Standing> {
        let mut standing = Standing::default();
        if let Some(rating) = player.msc_1v1.filter(|_| !player.stats_hidden) {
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
            standing.season_reward = rating.season_reward_level;
        }
        let given = |text: String| Some(text.trim().to_owned()).filter(|text| !text.is_empty());
        standing.title = given(player.title);
        if standing.title.is_some() {
            standing.title_style = given(player.title_style);
        }
        (!standing.is_empty()).then_some(standing)
    }

    async fn log_in(&self, discord_id: String, token: AccessToken) {
        let began = Instant::now();
        let result = self.post_player(&token).await;
        if let Ok((_, answer)) = &result
            && let Some(xp) = xp::of_player(answer)
        {
            self.keep_xp(&discord_id, xp, began);
        }
        let now = Instant::now();
        let mut cache = self.cache.lock().unwrap();
        match result {
            Ok((created, _)) => {
                info!(created, "mariostrikers.gg: a Discord player logged in");
                cache.make_room(now);
                let kept = cache
                    .players
                    .entry(discord_id)
                    .or_insert_with(|| Kept::new(now));
                kept.profile = true;
                kept.logged_in = Some(now);
                // The standing is asked again from the next look, and is not
                // known until then: the profile may be new.
                kept.answered = None;
                kept.failed = false;
                kept.until = now;
            }
            Err(error) => {
                warn!("mariostrikers.gg: a Discord player's login failed: {error}");
                // The launcher's next trade tries again.
                cache.linked.remove(&discord_id);
            }
        }
    }

    /// The site's `POST /players` with `token`: whether it made the profile
    /// now (`201`) or had it (`200`), and its answer.
    async fn post_player(&self, token: &AccessToken) -> Result<(bool, Value), String> {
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
            // The login counts whatever the answer's body has.
            status @ (StatusCode::CREATED | StatusCode::OK) => Ok((
                status == StatusCode::CREATED,
                response.json().await.unwrap_or_default(),
            )),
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

/// What the site says of a Discord account.
enum Answer {
    /// No profile there (404).
    NoProfile,
    /// Its profile: its standing as shown (none: nothing to show), and its
    /// ELO, shown or hidden.
    Profile {
        standing: Option<Standing>,
        elo: Option<i64>,
    },
}

enum Failure {
    /// The site asks to wait this long (429).
    Wait(Duration),
    Other(String),
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::sync::Semaphore;

    use super::*;

    #[test]
    fn a_newer_ladder_gives_the_elo_and_rank() {
        let row = |discord_id: &str, elo| ladder::Row {
            position: 1,
            name: "goldcobra".into(),
            discord_id: Some(discord_id.into()),
            site_id: None,
            rank: Some("Silver II".into()),
            tier: Some("Silver".into()),
            elo,
            wins: 3,
            losses: 1,
        };
        let ladder = ladder::Ladder::new(None, vec![row("1", 640), row("2", 700)]);
        let kept = Standing {
            rank: Some("Unranked".into()),
            elo: Some(500),
            placement: Some(Placement {
                played: 4,
                required: 5,
            }),
            title: Some("TOURNAMENT WINNER".into()),
            ..Standing::default()
        };
        let answered = Instant::now();
        let read = answered + Duration::from_secs(30);

        let mut standing = kept.clone();
        newer_from_ladder(&mut standing, Some(answered), &ladder, read, "2");
        assert_eq!(standing.elo, Some(700));
        assert_eq!(standing.rank.as_deref(), Some("Silver II"));
        assert_eq!(standing.tier.as_deref(), Some("Silver"));
        assert!(standing.placement.is_none());
        assert_eq!(standing.title, kept.title);

        // A ladder read before the standing, a player not on it, or one who
        // hides their statistics: as kept.
        let mut standing = kept.clone();
        newer_from_ladder(&mut standing, Some(read), &ladder, answered, "2");
        assert_eq!(standing, kept);
        let mut standing = kept.clone();
        newer_from_ladder(&mut standing, Some(answered), &ladder, read, "3");
        assert_eq!(standing, kept);
        let hidden = Standing {
            title: Some("TOURNAMENT WINNER".into()),
            ..Standing::default()
        };
        let mut standing = hidden.clone();
        newer_from_ladder(&mut standing, Some(answered), &ladder, read, "2");
        assert_eq!(standing, hidden);
    }

    #[test]
    fn the_budget_is_a_minute_s() {
        let mut asks = Budget::default();
        let now = Instant::now();
        for _ in 0..BUDGET {
            assert!(asks.take(now));
        }
        assert!(!asks.take(now + Duration::from_secs(59)));
        assert!(asks.take(now + Duration::from_secs(60)));
    }

    #[test]
    fn a_pause_holds_every_ask() {
        let mut asks = Budget::default();
        let now = Instant::now();
        asks.paused_until = Some(now + Duration::from_secs(30));
        assert!(!asks.take(now));
        assert!(asks.take(now + Duration::from_secs(30)));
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
        let Ok(Answer::Profile {
            standing: Some(standing),
            ..
        }) = site.ask_standing(&discord_id).await
        else {
            panic!("a standing");
        };
        println!("{standing:?}");
        assert!(standing.rank.is_some() || standing.title.is_some());
        assert!(matches!(
            site.ask_standing("100000000000000001").await,
            Ok(Answer::NoProfile)
        ));
    }

    /// What [`MarioStrikers::look`] says of `discord_id`.
    fn looked(
        site: &'static MarioStrikers,
        discord_id: &str,
    ) -> (Option<Standing>, bool, RankedProfile) {
        let look = site.look(discord_id);
        (look.standing, look.known, look.ranked)
    }

    #[tokio::test]
    async fn a_site_that_fails_before_answering_counts_as_no_standing() {
        // Nobody listens on the discard port.
        let site: &'static MarioStrikers = Box::leak(Box::new(MarioStrikers::new(
            Settings {
                url: Url::parse("http://127.0.0.1:9/").unwrap(),
                key: "k".into(),
            },
            reqwest::Client::new(),
        )));
        assert_eq!(looked(site, "123"), (None, false, RankedProfile::Unknown));
        site.refresh("123".to_owned()).await;
        // RANKED goes on while the site is down.
        assert_eq!(looked(site, "123"), (None, true, RankedProfile::Ready));
    }

    #[tokio::test]
    async fn a_hidden_elo_is_the_server_s_alone() {
        use axum::{Json, Router, routing::get};
        use serde_json::json;

        let app = Router::new().route(
            "/api/recharged/v1/players/{id}",
            get(|| async {
                Json(
                    json!({"player": {"title": "TOURNAMENT WINNER", "title_style": "tournament",
                    "stats_hidden": true, "msc_1v1": {"elo": 1311.6,
                    "rank": {"number": 9, "name": "Gold I"}, "placement": null}}}),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let site: &'static MarioStrikers = Box::leak(Box::new(MarioStrikers::new(
            Settings {
                url: Url::parse(&url).unwrap(),
                key: "k".into(),
            },
            reqwest::Client::new(),
        )));
        site.refresh("123".to_owned()).await;
        let look = site.look("123");
        // The launcher and the game get the title alone.
        assert_eq!(
            look.standing,
            Some(Standing {
                title: Some("TOURNAMENT WINNER".into()),
                title_style: Some("tournament".into()),
                ..Standing::default()
            })
        );
        assert_eq!(look.elo, Some(1312));
    }

    /// A site of our own for one Discord account: no profile until a login
    /// (`POST /players`) answered with `login`; the profile has no title or
    /// rating. Each ask of the profile waits for a permit of `gate`.
    async fn site_with_login(
        login: axum::http::StatusCode,
        gate: Arc<tokio::sync::Semaphore>,
    ) -> (&'static MarioStrikers, Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        use axum::{
            Json, Router,
            routing::{get, post},
        };
        use serde_json::json;

        let has_profile = Arc::new(AtomicBool::new(false));
        let asks = Arc::new(AtomicUsize::new(0));
        let (made, seen, counted) = (has_profile.clone(), has_profile, asks.clone());
        let app = Router::new()
            .route(
                "/api/recharged/v1/players",
                post(move || {
                    if login.is_success() {
                        made.store(true, Ordering::SeqCst);
                    }
                    async move { (login, Json(json!({"code": "INVALID_DISCORD_TOKEN"}))) }
                }),
            )
            .route(
                "/api/recharged/v1/players/{id}",
                get(move || {
                    // Answered as the site was when the ask came.
                    let found = seen.load(Ordering::SeqCst);
                    counted.fetch_add(1, Ordering::SeqCst);
                    let gate = gate.clone();
                    async move {
                        gate.acquire().await.unwrap().forget();
                        if found {
                            (
                                axum::http::StatusCode::OK,
                                Json(json!({"player": {"title": ""}})),
                            )
                        } else {
                            (
                                axum::http::StatusCode::NOT_FOUND,
                                Json(json!({"code": "PLAYER_NOT_FOUND"})),
                            )
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let site = MarioStrikers::new(
            Settings {
                url: Url::parse(&url).unwrap(),
                key: "k".into(),
            },
            reqwest::Client::new(),
        );
        (Box::leak(Box::new(site)), asks)
    }

    const KIKI: &str = "195905866527014912";

    #[tokio::test]
    async fn ranked_waits_for_the_site_s_profile() {
        let open = Arc::new(tokio::sync::Semaphore::new(Semaphore::MAX_PERMITS));
        let (site, _) = site_with_login(axum::http::StatusCode::CREATED, open).await;
        site.refresh(KIKI.to_owned()).await;
        // Asked without a login: none there, which is known.
        assert_eq!(looked(site, KIKI), (None, true, RankedProfile::Missing));
        assert!(site.wants_login(KIKI));

        site.log_in(KIKI.to_owned(), AccessToken::for_tests("t"))
            .await;
        // The profile is there; its standing is asked again before a RANKED
        // ticket says its ELO.
        assert_eq!(looked(site, KIKI), (None, false, RankedProfile::Ready));
        assert!(!site.wants_login(KIKI));
        site.refresh(KIKI.to_owned()).await;
        // A profile with nothing to show still is one.
        assert_eq!(looked(site, KIKI), (None, true, RankedProfile::Ready));
    }

    #[tokio::test]
    async fn an_ask_on_its_way_before_a_login_does_not_undo_it() {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let (site, asks) = site_with_login(axum::http::StatusCode::OK, gate.clone()).await;
        let asking = tokio::spawn(site.refresh(KIKI.to_owned()));
        while asks.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        site.log_in(KIKI.to_owned(), AccessToken::for_tests("t"))
            .await;
        // The ask left before the login and finds no profile: it stays.
        gate.add_permits(1);
        asking.await.unwrap();
        assert_eq!(site.look(KIKI).ranked, RankedProfile::Ready);
        gate.add_permits(Semaphore::MAX_PERMITS - 1);
    }

    #[tokio::test]
    async fn a_login_that_failed_is_tried_again() {
        let open = Arc::new(tokio::sync::Semaphore::new(Semaphore::MAX_PERMITS));
        let (site, _) = site_with_login(axum::http::StatusCode::UNAUTHORIZED, open).await;
        site.cache.lock().unwrap().linked.insert(KIKI.to_owned());
        assert!(!site.wants_login(KIKI));
        site.log_in(KIKI.to_owned(), AccessToken::for_tests("t"))
            .await;
        assert!(site.wants_login(KIKI));
        site.refresh(KIKI.to_owned()).await;
        assert_eq!(site.look(KIKI).ranked, RankedProfile::Missing);
    }

    #[test]
    fn the_site_s_answers_are_read() {
        let answer: PlayerAnswer = serde_json::from_str(
            r#"{"player": {"discord_id": "195905866527014912", "player_id": 223, "name": "GoldCobra",
                "title": "WFC 200-0 SEASON WORLD RECORD", "title_style": "special",
                "stats_hidden": false, "msc_1v1": {"season": {"id": 3}, "elo": 811.6,
                "rank": {"number": 5, "name": "Silver II"}, "placement": {"played": 5},
                "season_reward_level": {"number": 2, "name": "Silver", "wins": 3, "required": 5}}}}"#,
        )
        .unwrap();
        assert_eq!(answer.player.title, "WFC 200-0 SEASON WORLD RECORD");
        assert_eq!(answer.player.title_style, "special");
        let rating = answer.player.msc_1v1.unwrap();
        assert_eq!((rating.elo.round() as i64, rating.rank.number), (812, 5));
        assert_eq!(rating.rank.name, "Silver II");
        assert_eq!(
            rating.season_reward_level,
            Some(SeasonReward {
                number: 2,
                name: "Silver".into(),
                wins: 3,
                required: 5
            })
        );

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

    /// A RANKED match whose home side plays for a Discord player and whose
    /// away side for a Mii player: its id.
    async fn ranked_match(pool: &PgPool) -> i64 {
        let mut profiles = Vec::new();
        for (user_id, gsbrcd) in [(11, "R4QEaaaaaaa"), (12, "R4QEbbbbbbb")] {
            crate::accounts::log_in(pool, user_id).await.unwrap();
            let profile =
                crate::accounts::profile_login(pool, user_id, gsbrcd, Some("Mii"), "10.0.0.1")
                    .await
                    .unwrap();
            profiles.push(profile.profile_id);
        }
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "INSERT INTO players (display_name) VALUES ('Birnen'), ('Sam');
             INSERT INTO player_identities (provider, external_id, player_id, username) VALUES
                 ('discord', '195905866527014912', 1, 'birnen');
             INSERT INTO player_wfc_profiles (profile_id, player_id) VALUES ({}, 1), ({}, 2);",
            profiles[0], profiles[1],
        )))
        .execute(pool)
        .await
        .unwrap();
        let id = sqlx::query_scalar!(
            "INSERT INTO online_matches (release, mode, best_of, home_mii, away_mii,
                                         home_captain, away_captain)
             VALUES ('R4QE', 'ranked', 3, 'A', 'B', 'mario', 'bowser') RETURNING match_id"
        )
        .fetch_one(pool)
        .await
        .unwrap();
        for (side, profile) in [("home", profiles[0]), ("away", profiles[1])] {
            sqlx::query!(
                "INSERT INTO online_match_sides (match_id, side, profile_id, series, mii, opponent_mii,
                                                 home_captain, away_captain, release)
                 VALUES ($1, $2, $3, $1, 'A', 'B', 'mario', 'bowser', 'R4QE')",
                id,
                side,
                profile,
            )
            .execute(pool)
            .await
            .unwrap();
        }
        id
    }

    async fn elos(pool: &PgPool, id: i64) -> Vec<(Option<i32>, bool)> {
        sqlx::query!(
            "SELECT elo, elo_at FROM online_match_sides WHERE match_id = $1 ORDER BY side DESC",
            id,
        )
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.elo, row.elo_at.is_some()))
        .collect()
    }

    #[sqlx::test]
    async fn a_side_keeps_the_elo_it_began_at(pool: PgPool) {
        let id = ranked_match(&pool).await;
        let at =
            |elo: i64| move |discord_id: &str| (discord_id == "195905866527014912").then_some(elo);

        note_elo_by(&pool, id, "home", at(812)).await.unwrap();
        note_elo_by(&pool, id, "away", at(812)).await.unwrap();
        // Home's Discord player has 812; away's Mii player has none, looked at
        // all the same.
        assert_eq!(elos(&pool, id).await, [(Some(812), true), (None, true)]);

        // The site rated the match since: the sides keep what they began at.
        note_elo_by(&pool, id, "home", at(830)).await.unwrap();
        assert_eq!(elos(&pool, id).await, [(Some(812), true), (None, true)]);
    }
}
