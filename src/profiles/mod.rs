//! Recharged profiles: players who sign in from the launcher, for competitive
//! play (docs/profiles.md). It is no part of WFC: the game's own logins stay
//! NAS and GPCM's.
//!
//! The launcher asks for a sign-in ([`sign_in`]), opens its page in the
//! browser and asks again until the session arrives. The page shows the
//! launcher's code and goes on to Discord ([`discord`]), or, on test servers,
//! takes a name. A player can also start without Discord, under a name of
//! its own, and come back by its game's WFC login ([`mii_sign_in`]).
//! Players, their accounts and sessions are in the database ([`players`]);
//! the launcher sends its session as a bearer token. It also sends the Miis
//! of the player's WFC profiles, which show the player ([`mii_data`]), and
//! reads the player's record in the online series ([`stats`]). Its Play page
//! shows the message owners post ([`crate::launcher_message`]) and offers the
//! texture pack they set ([`crate::texture_pack`]).
//!
//! Signed in, a player challenges another to a test match ([`matches`]) by
//! a rule set the server's admins keep ([`rules`]). The port proves which
//! WFC profile its game is logged in as, says when the game is ready, and
//! reports the games it played ([`play`]); two ready games find only each
//! other in RANKED ([`crate::pairing`]). Two friends play 2v2 as a party, or
//! a player with a local player 2 ([`parties`]).

mod blocks;
mod chat;
mod config;
pub(crate) mod countries;
mod discord;
#[cfg(test)]
mod flow_tests;
mod friends;
mod leaderboard;
pub(crate) mod mariostrikers;
pub(crate) mod matches;
mod mii_data;
pub(crate) mod mii_sign_in;
mod miis;
mod name_search;
mod names;
mod parties;
mod play;
pub(crate) mod players;
mod queue_posts;
pub(crate) mod ranked_queue;
mod ranked_ticket;
pub(crate) mod rules;
pub(crate) mod rushes;
mod search;
mod sign_in;
mod social;
mod stadiums;
mod stats;
pub(crate) mod tournaments;
mod versions;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Form, Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware,
    response::{Html, IntoResponse, Redirect, Response},
    routing::{delete, get, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use tracing::{info, warn};

use crate::{
    bans,
    gpcm::Gpcm,
    html::{escape, label_page},
    master::Master,
    pairing::Pairings,
};

pub use config::{Config, DiscordClient, DiscordEndpoints, VARIABLES};
use discord::SignInError;
pub(crate) use mii_sign_in::ClientAddress;
/// Where a request comes from and how often each address asks, for the
/// spectators' seats (src/streams/seats.rs).
pub(crate) use mii_sign_in::{PerAddress, bucket as address_bucket};
pub(crate) use players::names as player_names;
use players::{Identity, LinkRefusal, Player};
use sign_in::{Link, Outcome, Poll, SIGN_IN_TTL, SignIns};

/// How often the launcher should ask whether a sign-in has ended, in seconds.
const POLL_INTERVAL: u64 = 2;
/// Test names: short, and safe to show anywhere.
const MAX_TEST_NAME: usize = 16;

const PAGE: &str = include_str!("assets/page.html");
const STYLESHEET: &str = include_str!("assets/sign-in.css");
/// The launcher's logo (assets/README.md).
const LOGO: &[u8] = include_bytes!("assets/logo.webp");
/// The failed sign-in page's mark: an exclamation point in a ring.
const PROBLEM: &str = r#"<div class="hero problem" aria-hidden="true"><svg viewBox="0 0 24 24"><path d="M12 6.5v7M12 17.5h.01"/></svg></div>"#;
/// Discord's mark, on its button.
const DISCORD_MARK: &str = r#"<svg viewBox="0 0 127.14 96.36" aria-hidden="true"><path d="M107.7 8.07A105.15 105.15 0 0 0 81.47 0a72.06 72.06 0 0 0-3.36 6.83 97.68 97.68 0 0 0-29.11 0A72.37 72.37 0 0 0 45.64 0a105.89 105.89 0 0 0-26.25 8.09C2.79 32.65-1.71 56.6.54 80.21a105.73 105.73 0 0 0 32.17 16.15 77.7 77.7 0 0 0 6.89-11.11 68.42 68.42 0 0 1-10.85-5.18c.91-.66 1.8-1.34 2.66-2a75.57 75.57 0 0 0 64.32 0c.87.71 1.76 1.39 2.66 2a68.68 68.68 0 0 1-10.87 5.19 77 77 0 0 0 6.89 11.1 105.25 105.25 0 0 0 32.19-16.14c2.64-27.38-4.51-51.11-18.9-72.15ZM42.45 65.69C36.18 65.69 31 60 31 53s5-12.74 11.43-12.74S54 46 53.89 53s-5.05 12.69-11.44 12.69Zm42.24 0C78.41 65.69 73.25 60 73.25 53s5-12.74 11.44-12.74S96.23 46 96.12 53s-5.04 12.69-11.43 12.69Z"/></svg>"#;

/// The pages' scripts and styles only from here.
const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; style-src 'self'; \
    img-src 'self' data: https://cdn.discordapp.com; form-action 'self'; \
    frame-ancestors 'none'; base-uri 'none'";

struct ProfilesState {
    config: Config,
    pool: PgPool,
    /// For Discord's token and user endpoints.
    http: reqwest::Client,
    sign_ins: SignIns,
    /// The Mii players each address made lately.
    mii_players: mii_sign_in::PerAddress,
    /// The known-Mii asks each address made lately.
    known_asks: mii_sign_in::PerAddress,
    /// The name asks each address made lately.
    name_asks: mii_sign_in::PerAddress,
    /// The sign-ins from game saves each address made lately.
    save_sign_ins: mii_sign_in::PerAddress,
    /// Who is logged in to WFC with which login ticket.
    gpcm: Arc<Gpcm>,
    /// The games' sessions: who is in the game's own RANKED search.
    master: Arc<Master>,
    /// Matches' games kept for RANKED, which the server browser reads.
    pairings: Arc<Pairings>,
    /// The country of an address, for players' flags.
    countries: Arc<countries::Countries>,
    /// [`PAGE`] with the server's label.
    page: String,
    /// The key that signs RANKED tickets.
    ranked_tickets: ranked_ticket::TicketKey,
    /// The parties of two and local players 2, in memory.
    parties: Arc<parties::Parties>,
    /// The online version each player's Recharged plays, in memory.
    versions: Arc<versions::Versions>,
    /// The Discord channel that hears when someone waits in the RANKED queue.
    queue_posts: queue_posts::QueuePosts,
    /// Until then no set ends because a player was not heard from: nobody was
    /// while the server was gone ([`SWEEP_AFTER_START`]).
    unheard_until: Option<Instant>,
}

/// How long after a restart the players' requests may take to come again
/// (docs/install.md, "Updates and restarts"): Recharged's every 20 seconds,
/// and those of a game whose try just failed later still.
const SWEEP_AFTER_START: Duration = Duration::from_secs(2 * 60);

/// `ranked_key` signs the RANKED tickets unless the configuration has a key.
/// `restarted`: the server may have been gone just now, not new.
#[allow(clippy::too_many_arguments)]
pub(crate) fn router(
    pool: PgPool,
    gpcm: Arc<Gpcm>,
    master: Arc<Master>,
    pairings: Arc<Pairings>,
    countries: Arc<countries::Countries>,
    mut config: Config,
    ranked_key: [u8; 32],
    restarted: bool,
) -> Router {
    config.ranked_ticket_key.get_or_insert(ranked_key);
    let unheard_until = restarted.then(|| Instant::now() + SWEEP_AFTER_START);
    router_with(
        pool,
        gpcm,
        master,
        pairings,
        countries,
        config,
        Arc::default(),
        Arc::default(),
        unheard_until,
    )
}

/// [`router`] with `parties` and `versions`, which the tests keep a hand on.
#[allow(clippy::too_many_arguments)]
fn router_with(
    pool: PgPool,
    gpcm: Arc<Gpcm>,
    master: Arc<Master>,
    pairings: Arc<Pairings>,
    countries: Arc<countries::Countries>,
    config: Config,
    parties: Arc<parties::Parties>,
    versions: Arc<versions::Versions>,
    unheard_until: Option<Instant>,
) -> Router {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("the TLS backend initializes");
    let discord = config.discord.is_some();
    if let Some(settings) = config.mariostrikers.clone() {
        mariostrikers::start(settings, http.clone(), pool.clone());
    }
    let page = label_page(PAGE, config.label.as_deref());
    let ranked_tickets = match &config.ranked_ticket_key {
        Some(seed) => ranked_ticket::TicketKey::from_seed(seed),
        None => ranked_ticket::TicketKey::for_this_run(),
    };
    info!(target: "profiles", public_key = %ranked_ticket::hex(&ranked_tickets.public_key()), "RANKED tickets signed");
    let queue_posts = queue_posts::QueuePosts::new(config.ranked_queue_webhook.clone());
    let state = Arc::new(ProfilesState {
        config,
        pool,
        http,
        sign_ins: SignIns::default(),
        mii_players: mii_sign_in::PerAddress::creations(),
        known_asks: mii_sign_in::PerAddress::known(),
        name_asks: names::asks(),
        save_sign_ins: mii_sign_in::PerAddress::save_sign_ins(),
        gpcm,
        master,
        pairings,
        countries,
        page,
        ranked_tickets,
        parties,
        versions,
        queue_posts,
        unheard_until,
    });
    let mut router = Router::new()
        .route("/api/v1/server", get(server))
        .route("/api/v1/message", get(launcher_message))
        .route("/api/v1/texture-pack", get(texture_pack))
        .route("/api/v1/sign-in", post(start_sign_in))
        .route("/api/v1/sign-in/test", post(api_test_sign_in))
        .route("/api/v1/sign-in/mii", post(mii_sign_in::sign_in_mii))
        .route("/api/v1/sign-in/wfc", post(mii_sign_in::sign_in_wfc))
        .route("/api/v1/sign-in/wfc/known", post(mii_sign_in::known_wfc))
        .route("/api/v1/sign-in/save", post(mii_sign_in::sign_in_save))
        .route("/api/v1/sign-in/take-over", post(take_over))
        .route(
            "/api/v1/me/take-over-save",
            post(mii_sign_in::take_over_save),
        )
        .route("/api/v1/sign-in/{id}", get(poll_sign_in))
        .route("/api/v1/sign-out", post(sign_out))
        .route("/api/v1/me", get(me))
        .route("/api/v1/me/country", put(choose_country))
        .route(
            "/api/v1/me/stadiums",
            get(stadiums::get).put(stadiums::choose),
        )
        .route("/api/v1/me/mariostrikers/titles", get(mariostrikers_titles))
        .route(
            "/api/v1/me/mariostrikers/title",
            put(pick_mariostrikers_title),
        )
        .route("/api/v1/me/mariostrikers/xp", get(mariostrikers_xp))
        .route("/api/v1/me/name", put(names::rename))
        .route("/api/v1/me/discord", delete(unlink_discord))
        .route("/api/v1/names", get(names::free))
        .route("/api/v1/me/available", put(play::set_available))
        .route("/api/v1/me/miis", post(mii_data::upload))
        .route("/api/v1/me/mii", put(mii_data::choose_mii))
        .route("/api/v1/me/restore", get(mii_data::restore))
        .route("/api/v1/me/stats", get(stats::stats))
        .route("/api/v1/rules", get(play::rule_sets))
        .route("/api/v1/wfc", post(play::bind))
        .route(
            "/api/v1/wfc/{profile_id}/mariostrikers",
            get(play::profile_standing),
        )
        .route("/api/v1/matches", post(play::challenge))
        .route(
            "/api/v1/search",
            post(play::search_start).delete(play::search_stop),
        )
        .route(
            "/api/v1/ranked/queue",
            post(play::queue_join).delete(play::queue_leave),
        )
        .route("/api/v1/ranked/queue/answer", post(play::queue_answer))
        .route("/api/v1/ranked/queue/ready", post(play::queue_ready))
        .route("/api/v1/ranked/queue/failed", post(play::queue_failed))
        .route("/api/v1/ranked/stadium", post(stadiums::pick))
        .route("/api/v1/matches/current", get(play::current))
        .route("/api/v1/matches/{id}", get(play::get_match))
        .route("/api/v1/matches/{id}/accept", post(play::accept))
        .route("/api/v1/matches/{id}/decline", post(play::decline))
        .route("/api/v1/matches/{id}/cancel", post(play::cancel))
        .route("/api/v1/matches/{id}/ready", post(play::ready))
        .route(
            "/api/v1/matches/{id}/ready-to-play",
            post(play::ready_to_play),
        )
        .route("/api/v1/matches/{id}/rematch", post(play::rematch))
        .route("/api/v1/matches/{id}/ready-check", post(play::ready_check))
        .route(
            "/api/v1/party",
            get(parties::routes::get).delete(parties::routes::leave),
        )
        .route("/api/v1/party/invites", post(parties::routes::invite))
        .route(
            "/api/v1/party/invites/{player_id}",
            delete(parties::routes::decline),
        )
        .route(
            "/api/v1/party/invites/{player_id}/accept",
            post(parties::routes::accept),
        )
        .route("/api/v1/party/leader", put(parties::routes::hand_over))
        .route(
            "/api/v1/party/members/{player_id}",
            delete(parties::routes::kick),
        )
        .route("/api/v1/party/guest", put(parties::routes::guest))
        .route("/api/v1/rushes", get(rushes::routes::on_boards))
        .route("/api/v1/rushes/current", get(rushes::routes::current))
        .route("/api/v1/rushes/{id}", get(rushes::routes::get))
        .route("/api/v1/tournaments", get(tournaments::routes::list))
        .route("/api/v1/tournaments/{id}", get(tournaments::routes::get))
        .route(
            "/api/v1/tournaments/{id}/join",
            post(tournaments::routes::join).delete(tournaments::routes::leave),
        )
        .route(
            "/api/v1/tournaments/{id}/sets/{set}/ready",
            post(tournaments::routes::ready),
        )
        .route("/api/v1/players", get(play::players))
        .route("/api/v1/players/discord", post(social::players_by_discord))
        .route("/api/v1/players/search", get(play::search_players))
        .route("/api/v1/leaderboard", get(leaderboard::leaderboard))
        .route("/api/v1/discord/token", post(social::discord_token))
        .route("/api/v1/friends", post(play::add_friend))
        .route("/api/v1/friends/{id}", delete(play::remove_friend))
        .route("/api/v1/friends/miis", post(play::add_mii_friend))
        .route(
            "/api/v1/friends/miis/{profile_id}",
            delete(play::remove_mii_friend),
        )
        .route("/api/v1/blocks", post(play::block))
        .route("/api/v1/blocks/{id}", delete(play::unblock))
        .route(
            "/api/v1/chat/{id}",
            get(play::chat_messages).post(play::send_chat),
        )
        .route("/api/v1/matches/{id}/report", post(play::report))
        .route("/api/v1/matches/{id}/forfeit", post(play::forfeit))
        .route("/sign-in", get(sign_in_page))
        .route("/sign-in/test", post(page_test_sign_in))
        .route("/sign-in/sign-in.css", get(stylesheet))
        .route("/sign-in/logo.webp", get(|| image(LOGO)));
    if discord {
        router = router
            .route("/sign-in/discord", get(to_discord))
            .route("/sign-in/discord/callback", get(discord_callback));
    }
    router
        .layer(middleware::map_response(security_headers))
        .with_state(state)
}

/// A JSON error: `{"error": message}`.
fn json_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// A JSON error the launcher and the game tell apart by its `code`:
/// `{"error": message, "code": code}`.
fn coded_error(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": message, "code": code }))).into_response()
}

fn database_error(error: sqlx::Error) -> Response {
    warn!(target: "profiles", %error, "database error");
    json_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "the server's database failed",
    )
}

impl ProfilesState {
    /// `player_id`'s launcher or game asked from `address`: their country
    /// follows it (none for an address the database doesn't know).
    async fn observe_country(
        &self,
        player_id: i64,
        address: std::net::IpAddr,
    ) -> Result<(), Response> {
        let Some(country) = self.countries.of(address) else {
            return Ok(());
        };
        players::observe_country(&self.pool, player_id, &country)
            .await
            .map_err(database_error)
    }

    /// Whether players may sign in with a name alone: the owner's switch on
    /// the Settings page, else `PROFILES_TEST_SIGN_IN`. Off when the
    /// database cannot say.
    async fn test_sign_in(&self) -> bool {
        crate::switches::enabled(
            &self.pool,
            crate::switches::TEST_SIGN_IN,
            self.config.test_sign_in,
        )
        .await
        .unwrap_or_else(|error| {
            warn!(target: "profiles", %error, "database error");
            false
        })
    }

    /// The player of the request's bearer token, or the 401 to answer. The
    /// request is the player's heartbeat: their Recharged is open, doing what
    /// its `Recharged-Activity` header says.
    /// WFC profile `profile_id`'s RANKED ticket with `elo` (none: no ELO),
    /// signed now, and the key that checks it, both in base64.
    fn ranked_ticket(&self, profile_id: i32, elo: Option<i64>) -> Value {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        json!({
            "ticket": STANDARD.encode(self.ranked_tickets.sign_now(profile_id, elo)),
            "key": STANDARD.encode(self.ranked_tickets.public_key()),
        })
    }

    async fn signed_in(&self, headers: &HeaderMap) -> Result<Player, Response> {
        let unauthorized = || json_error(StatusCode::UNAUTHORIZED, "signed out");
        let token = bearer(headers).ok_or_else(unauthorized)?;
        let player_id = players::session(&self.pool, token)
            .await
            .map_err(database_error)?
            .ok_or_else(unauthorized)?;
        players::heartbeat(
            &self.pool,
            player_id,
            players::Doing::from_headers(headers),
            players::game_from_headers(headers).as_deref(),
        )
        .await
        .map_err(database_error)?;
        self.versions.heard(player_id, headers);
        players::player(&self.pool, player_id)
            .await
            .map_err(database_error)?
            .ok_or_else(unauthorized)
    }

    /// Signs in with `identity` and opens a session. The player, its token,
    /// and whether the sign-in made the player.
    async fn open(&self, identity: &Identity<'_>) -> Result<(i64, String, bool), sqlx::Error> {
        let (player_id, created) = players::sign_in_or_create(&self.pool, identity).await?;
        let token = players::open_session(&self.pool, player_id).await?;
        info!(target: "profiles", player_id, provider = identity.provider, created, "signed in");
        Ok((player_id, token, created))
    }

    /// Ends the sign-in `id` with a session for `identity`, and the Discord
    /// Social SDK's tokens for the launcher. A sign-in that links (`link`)
    /// links `identity` to its player first.
    async fn finish(
        &self,
        id: &str,
        identity: &Identity<'_>,
        discord: Option<discord::SdkTokens>,
        link: Option<&Link>,
    ) -> Result<Finished, sqlx::Error> {
        // An account banned with its player (docs/profiles.md, "Deleting a
        // player") makes no new one, nor joins another.
        if bans::identity_banned(&self.pool, identity.provider, identity.external_id).await? {
            info!(target: "profiles", provider = identity.provider, "banned account refused");
            self.sign_ins.finish(id, Outcome::Conflict(BANNED.into()));
            return Ok(Finished::Banned);
        }
        let mut welcome_back = false;
        let (player_id, token, created) = match link {
            Some(link) => match players::link(&self.pool, link.player_id, identity).await? {
                Ok(()) => {
                    info!(target: "profiles", player_id = link.player_id, provider = identity.provider, "account linked");
                    let token = players::open_session(&self.pool, link.player_id).await?;
                    (link.player_id, token, false)
                }
                Err(LinkRefusal::Taken) => {
                    // Discord has a profile of its own (docs/profiles.md,
                    // "Connecting Discord"): the one signed in goes into it
                    // when it has played nothing yet, else its player chooses.
                    let Some(owner) =
                        players::by_identity(&self.pool, identity.provider, identity.external_id)
                            .await?
                    else {
                        let refusal = LinkRefusal::Taken;
                        self.sign_ins
                            .finish(id, Outcome::Conflict(link_refusal(&refusal).into()));
                        return Ok(Finished::Refused(refusal));
                    };
                    if !players::played_nothing(&self.pool, link.player_id).await? {
                        let takeover = self.sign_ins.offer_takeover(link.player_id, owner, discord);
                        let asked = self.sign_ins.finish(
                            id,
                            Outcome::DiscordHasProfile {
                                player_id: owner,
                                takeover,
                            },
                        );
                        return Ok(if asked {
                            Finished::Asked
                        } else {
                            Finished::Expired
                        });
                    }
                    if let Err(refusal) =
                        players::take_over(&self.pool, link.player_id, owner, false).await?
                    {
                        self.sign_ins.finish(id, Outcome::Conflict(refusal.into()));
                        return Ok(Finished::Asked);
                    }
                    info!(target: "profiles", from = link.player_id, player_id = owner, "new profile went into Discord's");
                    welcome_back = true;
                    let token = players::open_session(&self.pool, owner).await?;
                    (owner, token, false)
                }
                Err(refusal) => {
                    self.sign_ins
                        .finish(id, Outcome::Conflict(link_refusal(&refusal).into()));
                    return Ok(Finished::Refused(refusal));
                }
            },
            None => self.open(identity).await?,
        };
        if self.sign_ins.finish(
            id,
            Outcome::SignedIn {
                token: token.clone(),
                player_id,
                discord,
                created,
                welcome_back,
            },
        ) {
            return Ok(Finished::SignedIn);
        }
        // It expired meanwhile: nobody will pick the session up.
        players::close_session(&self.pool, &token).await?;
        Ok(Finished::Expired)
    }

    /// The Mii player signed in with `token`, for a sign-in that links
    /// Discord to it; none for any other player, or without a session.
    async fn mii_player(&self, token: &str) -> Result<Option<Link>, sqlx::Error> {
        let Some(player_id) = players::session(&self.pool, token).await? else {
            return Ok(None);
        };
        Ok(players::player(&self.pool, player_id)
            .await?
            .filter(|player| player.account == "mii")
            .map(|player| Link {
                player_id: player.id,
                name: player.name,
            }))
    }

    /// The Discord callback: the sign-in it ends, the account and the SDK's
    /// tokens, or why not. A sign-in found but refused is ended with the
    /// reason, which the launcher then shows too.
    async fn discord_account(
        &self,
        params: CallbackParams,
    ) -> Result<
        (
            String,
            discord::Account,
            discord::AccessToken,
            Option<discord::SdkTokens>,
        ),
        SignInError,
    > {
        let (id, authorization) = params
            .state
            .as_deref()
            .and_then(|state| self.sign_ins.take_authorization(state))
            .ok_or(SignInError::Expired)?;
        let refuse = |error: SignInError| {
            self.sign_ins.finish(&id, Outcome::Refused(error.message()));
            error
        };
        if let Some(error) = params.error {
            return Err(refuse(SignInError::Discord(error)));
        }
        let code = params
            .code
            .ok_or(SignInError::BadCallback)
            .map_err(refuse)?;
        let discord = self
            .config
            .discord
            .as_ref()
            .expect("the route needs Discord");
        match discord::exchange(&self.http, &self.config, discord, &authorization, &code).await {
            Ok((account, access_token, tokens)) => Ok((id, account, access_token, tokens)),
            Err(error) => Err(refuse(error)),
        }
    }

    /// A page on the sign-in's design: `hero` (HTML) above `title`, then
    /// `content` (HTML). `tone` is the card's class.
    fn page(
        &self,
        status: StatusCode,
        tone: &str,
        hero: &str,
        title: &str,
        content: &str,
    ) -> Response {
        // The text that may come from anyone goes in last.
        let page = self
            .page
            .replace("{{tone}}", tone)
            .replace("{{title}}", &escape(title))
            .replace("{{hero}}", hero)
            .replace("{{content}}", content);
        (status, Html(page)).into_response()
    }

    fn notice_page(&self, status: StatusCode, message: &str) -> Response {
        let content = format!(r#"<p class="notice" role="alert">{}</p>"#, escape(message));
        self.page(status, "failed", PROBLEM, "Sign-in failed", &content)
    }

    /// Discord has a profile of its own: the launcher asks what to do.
    fn back_to_launcher_page(&self) -> Response {
        let content = r#"<p class="lead">This Discord account has a Recharged profile already.</p>
<p class="hint">Go back to the launcher: it asks which profile to keep.</p>"#;
        self.page(
            StatusCode::OK,
            "done",
            PROBLEM,
            "Back to the launcher",
            content,
        )
    }

    /// `avatar_url`: the player's picture, else their initial.
    fn signed_in_page(&self, name: &str, avatar_url: Option<&str>) -> Response {
        let picture = match avatar_url {
            Some(url) => format!(
                r#"<img src="{}" alt="" width="96" height="96">"#,
                escape(url)
            ),
            None => format!(
                r#"<span class="initial">{}</span>"#,
                escape(
                    &name
                        .chars()
                        .next()
                        .map(char::to_uppercase)
                        .map(String::from_iter)
                        .unwrap_or_default()
                )
            ),
        };
        let hero = format!(
            r#"<div class="hero avatar" aria-hidden="true">{picture}<span class="check"><svg viewBox="0 0 24 24"><path d="m6 12.5 4 4 8-9"/></svg></span></div>"#
        );
        let content = format!(
            r#"<p class="lead">Signed in as <b>{}</b>.</p>
<div class="linked">
<span class="linked-icon" aria-hidden="true"><svg viewBox="0 0 24 24"><rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20h8M12 16v4"/></svg></span>
<span class="linked-text"><b>Launcher connected</b>Your launcher signed in too, by itself.</span>
<span class="live" aria-hidden="true"></span>
</div>
<p class="hint">You can close this tab and go back to the launcher.</p>"#,
            escape(name)
        );
        self.page(StatusCode::OK, "done", &hero, "You're signed in", &content)
    }
}

/// How [`ProfilesState::finish`] ended a sign-in.
enum Finished {
    SignedIn,
    /// The launcher asks its player which profile to keep, or says why it
    /// can't be done.
    Asked,
    /// It expired before.
    Expired,
    /// The link it was for can't be made.
    Refused(LinkRefusal),
    /// The account is banned.
    Banned,
}

/// What the launcher and the page say to a banned account.
pub(super) const BANNED: &str = "This account is banned from this server";

/// What the launcher and the page say when a link can't be made.
fn link_refusal(refusal: &LinkRefusal) -> &'static str {
    match refusal {
        LinkRefusal::Taken => "This Discord account already has a Recharged profile",
        LinkRefusal::NotMii => "Your Recharged profile has a Discord account already",
    }
}

/// The token of an `Authorization: Bearer` header.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(str::trim)
}

/// What the launcher asks first: whether this server has profiles, and how
/// players sign in to it.
async fn server(State(state): State<Arc<ProfilesState>>) -> Response {
    Json(json!({
        "version": crate::VERSION,
        "revision": crate::REVISION,
        "sign_in": {
            "discord": state.config.discord.is_some(),
            "test": state.test_sign_in().await,
            "mii": true,
        },
        // The launcher's Discord Social SDK signs in to this application
        // (docs/profiles.md, "Discord friends").
        "discord_application": state.config.discord.as_ref().map(|discord| &discord.client_id),
        // RANKED outside a set meets only Discord players (docs/profiles.md,
        // "RANKED needs Discord").
        "ranked_needs_discord": state.config.ranked_discord_only(),
    }))
    .into_response()
}

/// The message for the launcher's Play page, without a session:
/// `{"message": null}` when none shows.
async fn launcher_message(State(state): State<Arc<ProfilesState>>) -> Response {
    match crate::launcher_message::current(&state.pool).await {
        Ok(posted) => {
            Json(json!({ "message": posted.map(|posted| posted.message) })).into_response()
        }
        Err(error) => database_error(error),
    }
}

/// The HD texture pack for the launcher's Extras page, without a session:
/// `{"pack": null}` when none is offered.
async fn texture_pack(State(state): State<Arc<ProfilesState>>) -> Response {
    match crate::texture_pack::current(&state.pool).await {
        Ok(posted) => Json(json!({ "pack": posted.map(|posted| posted.pack) })).into_response(),
        Err(error) => database_error(error),
    }
}

/// A new sign-in: the page for the browser and the code it shows. With a
/// Mii player's session it links Discord to that player.
async fn start_sign_in(State(state): State<Arc<ProfilesState>>, headers: HeaderMap) -> Response {
    let link = match bearer(&headers) {
        Some(token) if state.config.discord.is_some() => match state.mii_player(token).await {
            Ok(link) => link,
            Err(error) => return database_error(error),
        },
        _ => None,
    };
    let linking = link.is_some();
    let Some((id, code)) = state.sign_ins.start(link) else {
        warn!(target: "profiles", "too many sign-ins waiting");
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "too many sign-ins at once; try again in a minute",
        );
    };
    Json(json!({
        "id": id,
        "code": sign_in::display_code(&code),
        "url": format!("{}/sign-in?id={id}", state.config.public_url),
        "expires_in": SIGN_IN_TTL.as_secs(),
        "poll_interval": POLL_INTERVAL,
        "link": linking,
    }))
    .into_response()
}

/// Whether the sign-in `id` has ended: the session, once.
async fn poll_sign_in(State(state): State<Arc<ProfilesState>>, Path(id): Path<String>) -> Response {
    match state.sign_ins.poll(&id) {
        Poll::Waiting => Json(json!({ "status": "waiting" })).into_response(),
        Poll::Ended(Outcome::SignedIn {
            token,
            player_id,
            discord,
            created,
            welcome_back,
        }) => match players::player(&state.pool, player_id).await {
            Ok(Some(player)) => {
                let mut answer = signed_in(&token, &player, discord.as_ref());
                if created {
                    answer["created"] = json!(true);
                }
                if welcome_back {
                    answer["welcome_back"] = json!(true);
                }
                Json(answer).into_response()
            }
            Ok(None) => json_error(StatusCode::NOT_FOUND, "unknown sign-in"),
            Err(error) => database_error(error),
        },
        Poll::Ended(Outcome::DiscordHasProfile {
            player_id,
            takeover,
        }) => match players::player(&state.pool, player_id).await {
            Ok(Some(player)) => Json(json!({
                "status": "discord_has_profile",
                "player": player,
                "takeover": takeover,
            }))
            .into_response(),
            Ok(None) => json_error(StatusCode::NOT_FOUND, "unknown sign-in"),
            Err(error) => database_error(error),
        },
        Poll::Ended(Outcome::Refused(message)) => {
            Json(json!({ "status": "refused", "message": message })).into_response()
        }
        Poll::Ended(Outcome::Conflict(message)) => json_error(StatusCode::CONFLICT, &message),
        Poll::Unknown => json_error(StatusCode::NOT_FOUND, "unknown sign-in"),
    }
}

/// The launcher's session; with `discord`, the Discord Social SDK's tokens,
/// which connect its Discord friends without a second authorization.
fn signed_in(token: &str, player: &Player, discord: Option<&discord::SdkTokens>) -> Value {
    let mut body = json!({ "status": "signed_in", "token": token, "player": player });
    if let Some(tokens) = discord {
        body["discord"] = json!(tokens);
    }
    body
}

#[derive(Deserialize)]
struct TestSignIn {
    name: String,
}

/// Test sign-in without a browser, for scripts and a second game on one PC.
async fn api_test_sign_in(
    State(state): State<Arc<ProfilesState>>,
    Json(request): Json<TestSignIn>,
) -> Response {
    if !state.test_sign_in().await {
        return json_error(StatusCode::FORBIDDEN, "this server has no test sign-in");
    }
    let Some(name) = test_name(&request.name) else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "a test name has 1 to 16 letters, digits, - or _",
        );
    };
    let external_id = name.to_lowercase();
    match state.open(&test_identity(&name, &external_id)).await {
        Ok((player_id, token, _)) => match players::player(&state.pool, player_id).await {
            Ok(Some(player)) => Json(signed_in(&token, &player, None)).into_response(),
            Ok(None) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "the player went away"),
            Err(error) => database_error(error),
        },
        Err(error) => database_error(error),
    }
}

async fn sign_out(State(state): State<Arc<ProfilesState>>, headers: HeaderMap) -> Response {
    let Some(token) = bearer(&headers) else {
        return json_error(StatusCode::UNAUTHORIZED, "signed out");
    };
    // Signing out leaves the party (docs/profiles.md, "Parties"). Without
    // any party, local player 2 or invite, nobody has one to leave.
    let player_id = if state.parties.is_empty() {
        None
    } else {
        match players::session_owner(&state.pool, token).await {
            Ok(player_id) => player_id,
            Err(error) => return database_error(error),
        }
    };
    match players::close_session(&state.pool, token).await {
        Ok(true) => {
            if let Some(player_id) = player_id {
                state.parties.sign_out(player_id);
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => json_error(StatusCode::UNAUTHORIZED, "signed out"),
        Err(error) => database_error(error),
    }
}

/// The player, with the WFC profiles proven theirs and their Discord
/// account id.
/// What a player chooses for their flag.
#[derive(Deserialize)]
struct CountryChoice {
    country: String,
}

/// The player chooses their flag: `auto` (the country they connect from),
/// `none`, a country's two letters, or a home nation (`GB-ENG`). Answers like
/// `/api/v1/me`'s fields.
async fn choose_country(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(choice): Json<CountryChoice>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    match players::choose_country(&state.pool, player.id, &choice.country).await {
        Ok(true) => {}
        Ok(false) => {
            return json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "a country is auto, none, two capital letters or a home nation (GB-ENG)",
            );
        }
        Err(error) => return database_error(error),
    }
    let shown = match players::player(&state.pool, player.id).await {
        Ok(player) => player.map(|player| player.flag).unwrap_or_default(),
        Err(error) => return database_error(error),
    };
    match players::country_choice(&state.pool, player.id).await {
        Ok((detected, choice)) => {
            let mut answer = json!(shown);
            put_country_choice(&mut answer, &detected, &choice);
            Json(answer).into_response()
        }
        Err(error) => database_error(error),
    }
}

/// The player's choice of flag for their launcher: `country_choice`, and the
/// flag `auto` shows, `country_detected` with `region_detected` for a home
/// nation.
fn put_country_choice(view: &mut Value, detected: &countries::Flag, choice: &str) {
    view["country_detected"] = json!(detected.country);
    if let Some(region) = &detected.region {
        view["region_detected"] = json!(region);
    }
    view["country_choice"] = json!(choice);
}

/// A title pick's (or the titles') refusal for the launcher and the game:
/// what to say, and a `code` to tell them apart.
fn title_refusal(error: mariostrikers::PickError) -> Response {
    use mariostrikers::PickError;
    let (status, code, message) = match &error {
        PickError::NoSite => (
            StatusCode::NOT_FOUND,
            "no_site",
            "this server has no mariostrikers.gg",
        ),
        PickError::NoProfile => (
            StatusCode::NOT_FOUND,
            "no_profile",
            "mariostrikers.gg has no profile for the player's Discord",
        ),
        PickError::Token => (
            StatusCode::UNAUTHORIZED,
            "discord_token",
            "Discord does not accept the player's token",
        ),
        PickError::WrongApplication => (
            StatusCode::FORBIDDEN,
            "discord_application",
            "the Discord token is another application's",
        ),
        PickError::Locked(_) => (
            StatusCode::CONFLICT,
            "locked",
            "a moderator's title of shame keeps the player's title for now",
        ),
        PickError::NotAvailable => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "not_available",
            "the player cannot pick that title",
        ),
        PickError::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "mariostrikers.gg can't answer now",
        ),
    };
    let mut body = json!({ "error": message, "code": code });
    if let PickError::Locked(Some(until)) = error {
        body["locked_until"] = json!(until);
    }
    (status, Json(body)).into_response()
}

/// The titles the signed-in Discord player can pick on mariostrikers.gg
/// (docs/profiles.md, "Titles").
async fn mariostrikers_titles(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let discord_id = match players::discord_id(&state.pool, player.id).await {
        Ok(Some(discord_id)) => discord_id,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "the player has no Discord"),
        Err(error) => return database_error(error),
    };
    match mariostrikers::titles(&discord_id).await {
        Ok(titles) => Json(titles).into_response(),
        Err(error) => title_refusal(error),
    }
}

#[derive(Deserialize)]
struct XpAsked {
    /// A RANKED match's number, from the answer to its game's report.
    match_id: Option<i64>,
}

/// The signed-in player's XP on mariostrikers.gg, and what a match of theirs
/// gave them (docs/profiles.md, "XP"). A player's XP is private: it is in no
/// answer but this one, which only that player gets.
async fn mariostrikers_xp(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Query(asked): Query<XpAsked>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let discord_id = match players::discord_id(&state.pool, player.id).await {
        Ok(Some(discord_id)) => discord_id,
        // Only Discord players earn XP.
        Ok(None) => return Json(json!({ "xp": null, "match": null })).into_response(),
        Err(error) => return database_error(error),
    };
    let of_match = match asked.match_id {
        Some(match_id) => {
            mariostrikers::xp_of_match(&state.pool, player.id, &discord_id, match_id).await
        }
        None => Ok(None),
    };
    let of_match = match of_match {
        Ok(of_match) => of_match,
        Err(error) => return database_error(error),
    };
    match mariostrikers::xp(&discord_id).await {
        Ok(xp) => Json(json!({ "xp": xp, "match": of_match })).into_response(),
        Err(mariostrikers::Unavailable) => coded_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "mariostrikers.gg can't answer now",
        ),
    }
}

#[derive(Deserialize)]
struct TitlePick {
    discord_access_token: String,
    title: String,
}

/// The signed-in Discord player picks their title with their Discord access
/// token, which goes to mariostrikers.gg with this one request: their
/// standing with it.
async fn pick_mariostrikers_title(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(pick): Json<TitlePick>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let discord_id = match players::discord_id(&state.pool, player.id).await {
        Ok(Some(discord_id)) => discord_id,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "the player has no Discord"),
        Err(error) => return database_error(error),
    };
    if pick.discord_access_token.is_empty() {
        return title_refusal(mariostrikers::PickError::Token);
    }
    let token = discord::AccessToken::given(pick.discord_access_token);
    match mariostrikers::pick_title(token, &pick.title).await {
        // The site acted for the token's account, which is the player's own.
        Ok((picked, _)) if !picked.is_empty() && picked != discord_id => {
            warn!(target: "profiles", "a title pick came with another Discord account's token");
            json_error(
                StatusCode::FORBIDDEN,
                "the Discord token is another account's",
            )
        }
        Ok((_, standing)) => Json(json!({ "mariostrikers": standing })).into_response(),
        Err(error) => title_refusal(error),
    }
}

async fn me(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    ClientAddress(address): ClientAddress,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    if let Err(response) = state.observe_country(player.id, address).await {
        return response;
    }
    let player = match players::player(&state.pool, player.id).await {
        Ok(Some(player)) => player,
        Ok(None) => return json_error(StatusCode::UNAUTHORIZED, "signed out"),
        Err(error) => return database_error(error),
    };
    let (country_detected, country_choice) =
        match players::country_choice(&state.pool, player.id).await {
            Ok(countries) => countries,
            Err(error) => return database_error(error),
        };
    let discord_id = match players::discord_id(&state.pool, player.id).await {
        Ok(discord_id) => discord_id,
        Err(error) => return database_error(error),
    };
    let available = match players::available(&state.pool, player.id).await {
        Ok(available) => available,
        Err(error) => return database_error(error),
    };
    match players::wfc_profiles(&state.pool, player.id).await {
        Ok(wfc) => {
            let mut me = serde_json::to_value(&player).expect("a player serializes");
            me["wfc"] = json!(wfc);
            me["discord_id"] = json!(discord_id);
            me["available"] = json!(available);
            put_country_choice(&mut me, &country_detected, &country_choice);
            Json(me).into_response()
        }
        Err(error) => database_error(error),
    }
}

#[derive(Deserialize)]
struct TakeOver {
    takeover: String,
}

/// `POST /api/v1/sign-in/take-over`: the player chose to keep the profile they
/// are signed in with: it goes into the Discord account's (docs/profiles.md,
/// "Connecting Discord"), and the result is theirs (its name, face and friend
/// code). The answer is a sign-in that ended, as the Discord profile.
async fn take_over(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(request): Json<TakeOver>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let Some(takeover) = state.sign_ins.take_over(&request.takeover, player.id) else {
        return json_error(
            StatusCode::NOT_FOUND,
            "this choice expired: connect Discord again",
        );
    };
    match players::take_over(&state.pool, takeover.from, takeover.into, true).await {
        Ok(Ok(())) => {}
        Ok(Err(refusal)) => return json_error(StatusCode::CONFLICT, refusal),
        Err(error) => return database_error(error),
    }
    info!(target: "profiles", from = takeover.from, player_id = takeover.into, "profile went into Discord's");
    let token = match players::open_session(&state.pool, takeover.into).await {
        Ok(token) => token,
        Err(error) => return database_error(error),
    };
    match players::player(&state.pool, takeover.into).await {
        Ok(Some(player)) => {
            Json(signed_in(&token, &player, takeover.discord.as_ref())).into_response()
        }
        Ok(None) => json_error(StatusCode::NOT_FOUND, "the profile went away"),
        Err(error) => database_error(error),
    }
}

/// `DELETE /api/v1/me/discord`: the player goes on without Discord, signed in
/// here, and signs in again by its Miis. The answer is the player.
async fn unlink_discord(State(state): State<Arc<ProfilesState>>, headers: HeaderMap) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    match players::unlink_discord(&state.pool, player.id).await {
        Ok(Ok(())) => {}
        Ok(Err(players::UnlinkRefusal::NotLinked)) => {
            return json_error(StatusCode::CONFLICT, "this profile has no Discord account");
        }
        Ok(Err(players::UnlinkRefusal::LastWay)) => {
            return json_error(
                StatusCode::CONFLICT,
                "play online once first: then your Mii signs you in again without Discord",
            );
        }
        Err(error) => return database_error(error),
    }
    info!(target: "profiles", player_id = player.id, "Discord disconnected");
    match players::player(&state.pool, player.id).await {
        Ok(Some(player)) => Json(player).into_response(),
        Ok(None) => json_error(StatusCode::UNAUTHORIZED, "signed out"),
        Err(error) => database_error(error),
    }
}

#[derive(Deserialize)]
struct SignInParams {
    id: Option<String>,
}

/// The page the launcher opens: its code, then Discord or a test name.
async fn sign_in_page(
    State(state): State<Arc<ProfilesState>>,
    Query(params): Query<SignInParams>,
) -> Response {
    let id = params.id.unwrap_or_default();
    let Some(code) = state.sign_ins.code(&id) else {
        return state.notice_page(
            StatusCode::NOT_FOUND,
            "This sign-in expired or has ended. Start again in Recharged's launcher.",
        );
    };
    let mut content = format!(
        r#"<p class="lead">Check that Recharged's launcher shows this code:</p>
{}
<p class="hint">A different code? Close this page: someone else started this sign-in.</p>"#,
        code_tiles(&sign_in::display_code(&code))
    );
    let link = state.sign_ins.link(&id);
    if let Some(link) = &link {
        content += &format!(
            r#"<p class="hint">Discord joins your Recharged profile <b>{}</b>: your friends and sets stay, and you sign in with Discord from now on.</p>"#,
            escape(&link.name)
        );
    }
    if state.config.discord.is_some() {
        content += &format!(
            r#"<a class="button discord" href="/sign-in/discord?id={}">{DISCORD_MARK}Continue with Discord</a>"#,
            escape(&id)
        );
    }
    // Marked as the test server's extra, not a second way in: a test
    // player has no Discord account behind it. A link is Discord's only.
    if link.is_none() && state.test_sign_in().await {
        content += &format!(
            r#"<form class="test-only" method="post" action="/sign-in/test">
<p class="test-head"><span class="tag">Test server</span>Sign in without Discord</p>
<p class="hint">Only for tests: a test player has no Discord friends and nobody finds it by its Discord name.</p>
<input type="hidden" name="id" value="{}">
<label>Test player name <input name="name" maxlength="{MAX_TEST_NAME}" required autocomplete="off"></label>
<button type="submit">Sign in as test player</button>
</form>"#,
            escape(&id)
        );
    }
    state.page(StatusCode::OK, "sign-in", "", "Sign in", &content)
}

/// Sends the browser to Discord for the sign-in `id`.
async fn to_discord(
    State(state): State<Arc<ProfilesState>>,
    Query(params): Query<SignInParams>,
) -> Response {
    let id = params.id.unwrap_or_default();
    let discord = state
        .config
        .discord
        .as_ref()
        .expect("the route needs Discord");
    match state.sign_ins.authorize(&id) {
        Some(authorization) => {
            Redirect::to(authorization.url(&state.config, discord).as_str()).into_response()
        }
        None => state.notice_page(StatusCode::NOT_FOUND, &SignInError::Expired.message()),
    }
}

/// What Discord adds to the callback: `code` and `state`, or `error`.
#[derive(Deserialize)]
struct CallbackParams {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

async fn discord_callback(
    State(state): State<Arc<ProfilesState>>,
    Query(params): Query<CallbackParams>,
) -> Response {
    let (id, account, access_token, tokens) = match state.discord_account(params).await {
        Ok(found) => found,
        Err(error) => {
            warn!(target: "profiles", %error, "Discord sign-in refused");
            return state.notice_page(error.status(), &error.message());
        }
    };
    let identity = Identity {
        provider: "discord",
        external_id: &account.id,
        username: &account.username,
        display_name: &account.display_name,
        avatar_url: Some(&account.avatar_url),
    };
    let link = state.sign_ins.link(&id);
    let finished = state.finish(&id, &identity, tokens, link.as_ref()).await;
    // Discord vouched for the account: it gets its mariostrikers.gg profile,
    // whichever Recharged profile it ends up with.
    if matches!(finished, Ok(Finished::SignedIn | Finished::Asked)) {
        mariostrikers::log_in(&account.id, access_token);
    }
    match finished {
        Ok(Finished::SignedIn) => {
            state.signed_in_page(&account.display_name, Some(&account.avatar_url))
        }
        Ok(Finished::Expired) => {
            state.notice_page(StatusCode::NOT_FOUND, &SignInError::Expired.message())
        }
        Ok(Finished::Banned) => state.notice_page(StatusCode::FORBIDDEN, &format!("{BANNED}.")),
        Ok(Finished::Asked) => state.back_to_launcher_page(),
        Ok(Finished::Refused(refusal)) => {
            info!(target: "profiles", ?refusal, "Discord not linked");
            state.notice_page(
                StatusCode::CONFLICT,
                &format!("{}. Nothing changed.", link_refusal(&refusal)),
            )
        }
        Err(error) => {
            warn!(target: "profiles", %error, "database error");
            state.notice_page(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The server could not finish signing you in. Please try again.",
            )
        }
    }
}

#[derive(Deserialize)]
struct TestSignInForm {
    id: String,
    name: String,
}

/// The sign-in page's test form.
async fn page_test_sign_in(
    State(state): State<Arc<ProfilesState>>,
    Form(form): Form<TestSignInForm>,
) -> Response {
    if !state.test_sign_in().await {
        return state.notice_page(StatusCode::FORBIDDEN, "This server has no test sign-in.");
    }
    let Some(name) = test_name(&form.name) else {
        return state.notice_page(
            StatusCode::BAD_REQUEST,
            "A test name has 1 to 16 letters, digits, - or _.",
        );
    };
    if state.sign_ins.code(&form.id).is_none() {
        return state.notice_page(StatusCode::NOT_FOUND, &SignInError::Expired.message());
    }
    if state.sign_ins.link(&form.id).is_some() {
        return state.notice_page(
            StatusCode::BAD_REQUEST,
            "This sign-in joins Discord to your Recharged profile: continue with Discord.",
        );
    }
    let external_id = name.to_lowercase();
    match state
        .finish(&form.id, &test_identity(&name, &external_id), None, None)
        .await
    {
        Ok(Finished::SignedIn) => state.signed_in_page(&name, None),
        Ok(Finished::Banned) => state.notice_page(StatusCode::FORBIDDEN, &format!("{BANNED}.")),
        Ok(Finished::Asked) => state.back_to_launcher_page(),
        Ok(Finished::Expired | Finished::Refused(_)) => {
            state.notice_page(StatusCode::NOT_FOUND, &SignInError::Expired.message())
        }
        Err(error) => {
            warn!(target: "profiles", %error, "database error");
            state.notice_page(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The server could not finish signing you in. Please try again.",
            )
        }
    }
}

/// The sign-in code as one tile per character; screen readers get it whole.
fn code_tiles(code: &str) -> String {
    let tiles: String = code
        .chars()
        .map(|character| match character {
            '-' => r#"<span class="dash"></span>"#.to_owned(),
            _ => format!("<span>{}</span>", escape(&character.to_string())),
        })
        .collect();
    format!(
        r#"<p class="code" role="img" aria-label="{}">{tiles}</p>"#,
        escape(code)
    )
}

/// `name` as a test name, if it is one.
fn test_name(name: &str) -> Option<String> {
    let name = name.trim();
    let valid = (1..=MAX_TEST_NAME).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    valid.then(|| name.to_owned())
}

fn test_identity<'a>(name: &'a str, external_id: &'a str) -> Identity<'a> {
    Identity {
        provider: "test",
        external_id,
        username: name,
        display_name: name,
        avatar_url: None,
    }
}

async fn stylesheet() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLESHEET,
    )
}

async fn image(bytes: &'static [u8]) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "image/webp")], bytes)
}

/// Every response of the service: never cached, never framed.
async fn security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_names_are_short_and_plain() {
        assert_eq!(test_name(" Mario_2 ").as_deref(), Some("Mario_2"));
        for name in ["", " ", "seventeen-letters", "a b", "<b>", "Mário"] {
            assert!(test_name(name).is_none(), "{name}");
        }
    }

    #[test]
    fn a_bearer_token_is_read_from_its_header() {
        let mut headers = HeaderMap::new();
        assert!(bearer(&headers).is_none());
        headers.insert(header::AUTHORIZATION, "Bearer abc".parse().unwrap());
        assert_eq!(bearer(&headers), Some("abc"));
        headers.insert(header::AUTHORIZATION, "Basic abc".parse().unwrap());
        assert!(bearer(&headers).is_none());
    }
}
