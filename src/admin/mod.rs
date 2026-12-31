//! `/admin`: the dashboard of the WFC server, behind Google sign-in.
//!
//! Only the Google accounts in `ADMIN_GOOGLE_EMAILS` or `OWNER_GOOGLE_EMAILS`
//! get in ([`google`]).
//! Sessions live in memory ([`session`]). Every page in [`PAGES`] is the same
//! static page; its script shows the section for its path and polls that
//! section's JSON under `/admin/api/` ([`page`]): [`overview`], [`players`],
//! [`matchmaking`], [`matches`], [`monitoring`], [`leaderboards`], [`stats`],
//! [`competitive`], [`database`], [`logs`], [`streams_page`], [`settings`],
//! [`maintenance`] and [`keys`]. A section's rows may open a page of their
//! own, its path and an id ([`DETAILS`]). The Competitive page also
//! edits the rule sets matches are played by.
//!
//! Owners, in `OWNER_GOOGLE_EMAILS`, are above admins: they alone see the
//! pages in [`OWNER_PAGES`]: Settings, which change at once and back;
//! Maintenance, the daily maintenance and operations that cannot be undone,
//! which ask twice ([`maintenance::Confirmations`]); and the public API's
//! keys.

mod competitive;
mod config;
mod database;
mod deletion;
mod google;
mod keys;
mod leaderboards;
mod logs;
mod maintenance;
mod matches;
mod matchmaking;
mod matchup;
pub(crate) mod merge;
mod monitoring;
mod overview;
mod page;
mod players;
#[cfg(test)]
mod preview;
mod queue;
mod rushes;
mod session;
mod sets;
mod settings;
mod stats;
mod streams_page;
mod suspects;
mod tournaments;

/// Reported matches for tests elsewhere, e.g. a player's stats.
#[cfg(test)]
pub(crate) use matches::tests::Games;
/// The matches in progress, for the launcher's Live page.
pub(crate) use matches::{Playing, PlayingSide, playing};
/// What a spectator's Recharged shows over a match it watches.
pub(crate) use matches::{Spectated, spectated};

use std::{fmt::Display, future::Future, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{delete, get, post, put},
};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use time::OffsetDateTime;
use tracing::{info, warn};

use crate::{
    activity::Activity,
    bans,
    gpcm::Gpcm,
    html::{escape, label_page},
    launcher_message::{self, Tone},
    master::Master,
    pairing::Pairings,
    profiles::{
        ClientAddress,
        rules::{self, Rules, SaveError},
    },
    replays::Replays,
    streams::Streams,
    texture_pack,
};
pub use config::{Config, GoogleEndpoints, VARIABLES};
use google::{Account, Login, SignInError};
pub(crate) use leaderboards::season_leaders;
use maintenance::{Confirmations, Operation, Refusal};
use page::PageData;
use session::{SESSION_TTL, Sessions};

/// The dashboard's pages, Overview first. The script in `assets/admin.js`
/// knows the same list.
const PAGES: [&str; 15] = [
    "/admin",
    "/admin/players",
    "/admin/matchmaking",
    "/admin/matches",
    "/admin/monitoring",
    "/admin/streams",
    "/admin/leaderboards",
    "/admin/stats",
    "/admin/competitive",
    "/admin/events",
    "/admin/database",
    "/admin/logs",
    "/admin/settings",
    "/admin/maintenance",
    "/admin/keys",
];

/// The pages for owners only: anyone else gets a 404.
const OWNER_PAGES: [&str; 3] = ["/admin/settings", "/admin/maintenance", "/admin/keys"];

/// The sections whose rows open a page of their own: `/admin/matches/12`.
const DETAILS: [&str; 2] = ["/admin/players", "/admin/matches"];

const SESSION_COOKIE: &str = "wfc_admin";
/// The viewer the pages name for the diagnostics token.
const DIAGNOSTICS_READER: &str = "diagnostics";
const LOGIN_COOKIE: &str = "wfc_admin_login";
/// Time to choose an account on Google's page.
const LOGIN_TTL: Duration = Duration::from_secs(10 * 60);

const LOGIN_PAGE: &str = include_str!("assets/login.html");
const DASHBOARD_PAGE: &str = include_str!("assets/dashboard.html");
const STYLESHEET: &str = include_str!("assets/admin.css");
const SCRIPT: &str = include_str!("assets/admin.js");

/// Scripts and styles only from `/admin`; Google's profile photos.
const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; script-src 'self'; \
    style-src 'self'; img-src 'self' data: https://*.googleusercontent.com; \
    connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'";

struct AdminState {
    config: Config,
    /// The dashboard's connections...
    pool: PgPool,
    /// ...and the games' endpoints', only to show how busy they are.
    game_pool: PgPool,
    /// Who is logged in, for the Players page.
    gpcm: Arc<Gpcm>,
    /// The games' sessions and what they did lately, for the Matchmaking
    /// page.
    master: Arc<Master>,
    activity: Arc<Activity>,
    /// The games the profile service keeps for sets, for a set's timeline.
    pairings: Arc<Pairings>,
    /// For Google's token endpoint.
    http: reqwest::Client,
    sessions: Sessions,
    /// The Maintenance page's operations waiting for their second ask.
    confirmations: Confirmations,
    /// `PROFILES_TEST_SIGN_IN` while profiles run, for the Settings
    /// page's switch and the launcher's message; none without profiles.
    test_sign_in: Option<bool>,
    /// Whether profiles run with a mariostrikers.gg key, for the
    /// Settings page's switch of its reports.
    mariostrikers: bool,
    started_at: OffsetDateTime,
    /// [`LOGIN_PAGE`] and [`DASHBOARD_PAGE`] with the server's label.
    login_page: String,
    dashboard_page: String,
    /// The games streaming as they are played, for the Watch button, and
    /// the replays the server keeps, for the Replay and Download buttons;
    /// none when the server keeps no replays.
    streams: Option<Arc<Streams>>,
    replays: Option<Arc<Replays>>,
}

// The server's services, each its own argument as lib.rs hands them out.
#[allow(clippy::too_many_arguments)]
pub(crate) fn router(
    pool: PgPool,
    game_pool: PgPool,
    gpcm: Arc<Gpcm>,
    master: Arc<Master>,
    activity: Arc<Activity>,
    pairings: Arc<Pairings>,
    config: Config,
    test_sign_in: Option<bool>,
    mariostrikers: bool,
    streams: Option<Arc<Streams>>,
    replays: Option<Arc<Replays>>,
) -> Router {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("the TLS backend initializes");
    let label = config.label.as_deref();
    let login_page = label_page(LOGIN_PAGE, label);
    let dashboard_page = label_page(DASHBOARD_PAGE, label);
    let state = Arc::new(AdminState {
        config,
        pool,
        game_pool,
        gpcm,
        master,
        activity,
        pairings,
        http,
        sessions: Sessions::default(),
        confirmations: Confirmations::default(),
        test_sign_in,
        mariostrikers,
        started_at: OffsetDateTime::now_utc(),
        login_page,
        dashboard_page,
        streams,
        replays,
    });
    let mut router = Router::new();
    for path in PAGES {
        router = router.route(path, get(home));
    }
    for path in DETAILS {
        router = router.route(&format!("{path}/{{id}}"), get(home));
    }
    router
        .route("/admin/", get(|| async { Redirect::permanent("/admin") }))
        // The Events page was Tournaments up to 1.3.36.
        .route(
            "/admin/tournaments",
            get(|| async { Redirect::permanent("/admin/events") }),
        )
        .route("/admin/login", get(login))
        .route("/admin/callback", get(callback))
        .route("/admin/logout", post(logout))
        .route("/admin/api/overview", get(api_overview))
        .route("/admin/api/players", get(api_players))
        .route("/admin/api/players/{id}", get(api_player))
        .route("/admin/api/matchmaking", get(api_matchmaking))
        .route("/admin/api/matchmaking/profiles/{id}", get(api_matchup))
        .route("/admin/api/matches", get(api_matches))
        .route("/admin/api/matches/{id}", get(api_match))
        .route("/admin/api/matches/{id}/watch", get(watch_ticket))
        .route("/admin/api/matches/{id}/replays/{game}", get(replay_file))
        .route("/admin/api/monitoring", get(api_monitoring))
        .route("/admin/api/streams", get(api_streams))
        .route("/admin/api/streams/stop", put(stop_streams))
        .route("/admin/api/streams/limits", put(set_stream_limits))
        .route("/admin/api/database", get(api_database))
        .route("/admin/api/leaderboards", get(api_leaderboards))
        .route("/admin/api/stats", get(api_stats))
        .route("/admin/api/stats.csv", get(stats_csv))
        .route("/admin/api/moments.csv", get(moments_csv))
        .route("/admin/api/competitive", get(api_competitive))
        .route("/admin/api/events", get(api_events))
        .route(
            "/admin/api/tournaments",
            get(api_tournaments).post(tournaments::create),
        )
        .route(
            "/admin/api/tournaments/{id}/start",
            post(tournaments::start),
        )
        .route(
            "/admin/api/tournaments/{id}/cancel",
            post(tournaments::cancel),
        )
        .route("/admin/api/tournaments/{id}/hide", post(tournaments::hide))
        .route(
            "/admin/api/tournaments/{id}/archive",
            post(tournaments::archive),
        )
        .route(
            "/admin/api/tournaments/{id}/settings",
            post(tournaments::update),
        )
        .route(
            "/admin/api/tournaments/{id}/delete",
            post(tournaments::arm_delete),
        )
        .route(
            "/admin/api/tournaments/{id}/delete/confirm",
            post(tournaments::delete),
        )
        .route(
            "/admin/api/tournaments/{id}/entrants",
            post(tournaments::enter),
        )
        .route(
            "/admin/api/tournaments/{id}/invites/{discord_id}",
            delete(tournaments::uninvite),
        )
        .route(
            "/admin/api/tournaments/{id}/entrants/{player}/drop",
            post(tournaments::drop_entrant),
        )
        .route(
            "/admin/api/tournaments/{id}/sets/{set}/decide",
            post(tournaments::decide),
        )
        .route(
            "/admin/api/tournaments/{id}/sets/{set}/watch",
            get(watch_set_ticket),
        )
        .route("/admin/api/rushes", post(rushes::create))
        .route("/admin/api/rushes/{id}/settings", post(rushes::update))
        .route("/admin/api/rushes/{id}/cancel", post(rushes::cancel))
        .route("/admin/api/rushes/{id}/tiebreak", post(rushes::tiebreak))
        .route("/admin/api/rushes/{id}/publish", post(rushes::publish))
        .route("/admin/api/rushes/{id}/delete", post(rushes::delete))
        .route("/admin/api/logs", get(api_logs))
        .route("/admin/api/logs/{day}", get(log_file))
        .route("/admin/api/desyncs/{match_id}/{game}", get(dossier_text))
        .route(
            "/admin/api/desyncs/{match_id}/{game}/{side}",
            get(dossier_file),
        )
        .route("/admin/api/sets/{id}", get(api_set))
        .route("/admin/api/settings", get(api_settings))
        .route("/admin/api/settings/test-sign-in", put(switch_test_sign_in))
        .route(
            "/admin/api/settings/ranked-by-skill",
            put(switch_ranked_by_skill),
        )
        .route(
            "/admin/api/settings/mariostrikers-reports",
            put(switch_mariostrikers_reports),
        )
        .route(
            "/admin/api/settings/launcher-message",
            post(post_launcher_message).delete(remove_launcher_message),
        )
        .route(
            "/admin/api/settings/texture-pack",
            post(post_texture_pack).delete(remove_texture_pack),
        )
        .route("/admin/api/maintenance", get(api_maintenance))
        .route("/admin/api/maintenance/run", post(run_maintenance))
        .route(
            "/admin/api/maintenance/wipe-leaderboards",
            post(arm_wipe_leaderboards),
        )
        .route(
            "/admin/api/maintenance/wipe-leaderboards/confirm",
            post(wipe_leaderboards),
        )
        .route("/admin/api/keys", get(api_keys_page).post(create_api_key))
        .route("/admin/api/keys/{id}/revoke", post(revoke_api_key))
        .route("/admin/api/wfc-profiles/{id}/player", put(link_profile))
        .route("/admin/api/players/merge", post(arm_merge_players))
        .route("/admin/api/players/merge/confirm", post(merge_players))
        .route("/admin/api/players/delete", post(arm_delete_player))
        .route("/admin/api/players/delete/confirm", post(delete_player))
        .route("/admin/api/bans/{id}", delete(lift_ban))
        .route("/admin/api/rules", post(create_rule_set))
        .route(
            "/admin/api/rules/{id}",
            put(update_rule_set).delete(delete_rule_set),
        )
        .route("/admin/admin.css", get(stylesheet))
        .route("/admin/admin.js", get(script))
        .layer(middleware::map_response(security_headers))
        .layer(middleware::from_fn(note_bearer))
        .with_state(state)
}

impl AdminState {
    fn signed_in(&self, jar: &CookieJar) -> Option<Account> {
        self.sessions.get(jar.get(SESSION_COOKIE)?.value())
    }

    /// Who reads a page's data: the signed-in admin, or the diagnostics
    /// token (`Authorization: Bearer`), which reads every page but the
    /// owners' and changes nothing.
    fn reader(&self, jar: &CookieJar, headers: &HeaderMap) -> Option<Account> {
        self.signed_in(jar).or_else(|| {
            let token = headers
                .get(header::AUTHORIZATION)?
                .to_str()
                .ok()?
                .strip_prefix("Bearer ")?;
            self.config
                .is_diagnostics_token(token.trim())
                .then(|| Account {
                    email: DIAGNOSTICS_READER.to_owned(),
                    name: Some("Diagnostics token".to_owned()),
                    picture: None,
                    owner: false,
                })
        })
    }

    /// A cookie for `/admin` only, out of reach of scripts.
    fn cookie(&self, name: &'static str, value: String, max_age: Duration) -> Cookie<'static> {
        Cookie::build((name, value))
            .path("/admin")
            .http_only(true)
            .secure(self.config.secure())
            // Lax: sent on Google's redirect back to the callback.
            .same_site(SameSite::Lax)
            .max_age(time::Duration::seconds(max_age.as_secs() as i64))
            .build()
    }

    /// The sign-in page, for coming back to `return_to`, a [`page`].
    fn login_page(&self, status: StatusCode, message: Option<&str>, return_to: &str) -> Response {
        let message = message
            .map(|message| format!(r#"<p class="notice" role="alert">{}</p>"#, escape(message)))
            .unwrap_or_default();
        // On PUBLIC_URL, where Google returns to, so the sign-in cookie is
        // there too, whichever address shows this page.
        let mut login_url = format!("{}/admin/login", self.config.public_url);
        if return_to != PAGES[0] {
            login_url = format!("{login_url}?next={return_to}");
        }
        let page = self
            .login_page
            .replace("{{message}}", &message)
            .replace("{{login_url}}", &escape(&login_url));
        (status, Html(page)).into_response()
    }

    async fn sign_in(
        &self,
        login: Option<Login>,
        params: CallbackParams,
    ) -> Result<Account, SignInError> {
        if let Some(error) = params.error {
            return Err(SignInError::Google(error));
        }
        let login = login.ok_or(SignInError::NoLogin)?;
        let code = params
            .code
            .filter(|_| params.state.as_deref() == Some(login.state.as_str()))
            .ok_or(SignInError::BadCallback)?;
        let mut account = google::exchange(&self.http, &self.config, &login, &code).await?;
        if !self.config.may_sign_in(&account.email) {
            return Err(SignInError::NotAdmin(account.email));
        }
        account.owner = self.config.is_owner(&account.email);
        Ok(account)
    }

    /// A page's JSON, with its content from `read`, or 401 when signed out.
    async fn page_data<T: Serialize, E: Display>(
        &self,
        jar: &CookieJar,
        headers: &HeaderMap,
        read: impl Future<Output = Result<T, E>>,
    ) -> Response {
        let Some(viewer) = self.reader(jar, headers) else {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({"error": "signed out"})),
            )
                .into_response();
        };
        Json(PageData::read(&self.game_pool, viewer, self.started_at, read).await).into_response()
    }
}

/// `path` if it is one of [`PAGES`] or a page of one of [`DETAILS`]' rows,
/// else the Overview. Redirects only ever go to these.
fn page(path: &str) -> String {
    let detail = DETAILS.into_iter().any(|section| {
        path.strip_prefix(section)
            .and_then(|rest| rest.strip_prefix('/'))
            .is_some_and(|id| {
                (1..=18).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
            })
    });
    if detail || PAGES.contains(&path) {
        path.to_owned()
    } else {
        PAGES[0].to_owned()
    }
}

/// The dashboard, or the sign-in page. A row's page is there for a number
/// only.
async fn home(State(state): State<Arc<AdminState>>, jar: CookieJar, uri: Uri) -> Response {
    let path = page(uri.path());
    if path != uri.path() {
        return StatusCode::NOT_FOUND.into_response();
    }
    match state.signed_in(&jar) {
        Some(viewer) if !viewer.owner && OWNER_PAGES.contains(&path.as_str()) => {
            StatusCode::NOT_FOUND.into_response()
        }
        Some(_) => Html(state.dashboard_page.clone()).into_response(),
        None => state.login_page(StatusCode::OK, None, &path),
    }
}

/// Where to go once signed in.
#[derive(Deserialize)]
struct LoginParams {
    next: Option<String>,
}

/// Sends the browser to Google, with the sign-in's secrets in a cookie.
async fn login(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    Query(params): Query<LoginParams>,
) -> (CookieJar, Redirect) {
    let login = Login::new(&page(params.next.as_deref().unwrap_or_default()));
    let cookie = state.cookie(LOGIN_COOKIE, login.to_cookie(), LOGIN_TTL);
    (
        jar.add(cookie),
        Redirect::to(login.authorize_url(&state.config).as_str()),
    )
}

/// What Google adds to the callback: `code` and `state`, or `error`.
#[derive(Deserialize)]
struct CallbackParams {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

async fn callback(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    Query(params): Query<CallbackParams>,
) -> Response {
    let login = jar
        .get(LOGIN_COOKIE)
        .and_then(|cookie| Login::from_cookie(cookie.value()));
    let return_to = page(login.as_ref().map_or("", |login| login.return_to.as_str()));
    let jar = jar.remove(Cookie::build(LOGIN_COOKIE).path("/admin"));
    match state.sign_in(login, params).await {
        Ok(account) => {
            info!(target: "admin", email = %account.email, owner = account.owner, "signed in");
            let session = state.sessions.open(account);
            let jar = jar.add(state.cookie(SESSION_COOKIE, session, SESSION_TTL));
            (jar, Redirect::to(&return_to)).into_response()
        }
        Err(error) => {
            warn!(target: "admin", %error, "sign-in refused");
            let page = state.login_page(error.status(), Some(&error.message()), &return_to);
            (jar, page).into_response()
        }
    }
}

async fn logout(
    State(state): State<Arc<AdminState>>,
    headers: HeaderMap,
    jar: CookieJar,
) -> Response {
    // SameSite already keeps the cookie off other sites' forms.
    let origin = headers.get(header::ORIGIN);
    if origin.is_some_and(|origin| origin != state.config.public_url.as_str()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(account) = jar
        .get(SESSION_COOKIE)
        .and_then(|cookie| state.sessions.close(cookie.value()))
    {
        info!(target: "admin", email = %account.email, "signed out");
    }
    let jar = jar.remove(Cookie::build(SESSION_COOKIE).path("/admin"));
    (jar, Redirect::to("/admin")).into_response()
}

async fn api_overview(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
) -> Response {
    state
        .page_data(
            &jar,
            &headers,
            overview::read(&state.pool, &state.gpcm, &state.master),
        )
        .await
}

async fn api_players(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Query(search): Query<players::Search>,
) -> Response {
    state
        .page_data(
            &jar,
            &headers,
            players::read(&state.pool, &state.gpcm, &search),
        )
        .await
}

/// A profile's detail; `null` for none.
async fn api_player(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i32>,
) -> Response {
    state
        .page_data(
            &jar,
            &headers,
            players::detail(
                &state.pool,
                &state.gpcm,
                &players::Now {
                    master: &state.master,
                    activity: &state.activity,
                    pairings: &state.pairings,
                },
                id,
            ),
        )
        .await
}

async fn api_matchmaking(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
) -> Response {
    state
        .page_data(
            &jar,
            &headers,
            matchmaking::read(
                &state.pool,
                &matchmaking::Services {
                    gpcm: &state.gpcm,
                    master: &state.master,
                    activity: &state.activity,
                    pairings: &state.pairings,
                },
            ),
        )
        .await
}

/// A profile's matchmaking now, and with `?with=<profile>` whether each
/// one's ranked search lists the other's game, for diagnosing.
async fn api_matchup(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i32>,
    Query(with): Query<matchup::With>,
) -> Response {
    state
        .page_data(
            &jar,
            &headers,
            matchup::read(
                &state.pool,
                &state.gpcm,
                &state.master,
                &state.activity,
                &state.pairings,
                id,
                with,
            ),
        )
        .await
}

async fn api_matches(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
) -> Response {
    let streamed = streamed(state.streams.clone());
    state
        .page_data(&jar, &headers, matches::read(&state.pool, streamed))
        .await
}

/// How the Watch button wants its ticket: as a file (the default) or as a
/// `recharged://` link that opens Recharged at once (`?as=link`); with
/// `game`, for the kept replay of that game (the Replay button), then the
/// match's later kept games.
#[derive(Deserialize)]
struct WatchAs {
    #[serde(rename = "as")]
    format: Option<String>,
    game: Option<i32>,
}

/// A ticket to watch a match as it is played, as a file Recharged opens like
/// a replay, or as a link Recharged registers itself for (src/streams.rs):
/// for an admin or the diagnostics token, while the match's games stream.
async fn watch_ticket(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(WatchAs { format, game }): Query<WatchAs>,
) -> Response {
    let Some(viewer) = state.reader(&jar, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(streams) = &state.streams else {
        return (StatusCode::NOT_FOUND, "The server keeps no replays.").into_response();
    };
    match game {
        None if !streams.live(id) => {
            return (StatusCode::NOT_FOUND, "No game of this match streams.").into_response();
        }
        Some(game) => match sqlx::query_scalar!(
            "SELECT 1 FROM replays WHERE match_id = $1 AND game = $2 AND file IS NOT NULL",
            id,
            game,
        )
        .fetch_optional(&state.pool)
        .await
        {
            Ok(Some(_)) => {}
            Ok(None) => {
                return (
                    StatusCode::NOT_FOUND,
                    "The server keeps no replay of this game.",
                )
                    .into_response();
            }
            Err(error) => {
                warn!(target: "admin", %error, "database error");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        },
        None => {}
    }
    let release =
        match sqlx::query_scalar!("SELECT release FROM online_matches WHERE match_id = $1", id)
            .fetch_optional(&state.pool)
            .await
        {
            Ok(Some(release)) => release,
            Ok(None) => return StatusCode::NOT_FOUND.into_response(),
            Err(error) => {
                warn!(target: "admin", %error, "database error");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        };
    info!(target: "admin", admin = %viewer.email, match_id = id, game, "watch ticket");
    let ticket = streams.ticket(id, crate::streams::now());
    if format.as_deref() == Some("link") {
        let url = match game {
            Some(game) => crate::streams::replay_link(id, game, &ticket, &release),
            None => crate::streams::watch_link(id, &ticket, &release),
        };
        return Json(serde_json::json!({ "url": url })).into_response();
    }
    let (name, file) = match game {
        Some(game) => (
            format!("watch-match-{id}-game-{game}.msc"),
            crate::streams::replay_ticket_file(id, game, &ticket, &release),
        ),
        None => (
            format!("watch-match-{id}.msc"),
            crate::streams::ticket_file(id, &ticket, &release),
        ),
    };
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!(r#"attachment; filename="{name}""#),
            ),
        ],
        file,
    )
        .into_response()
}

/// A ticket to watch a tournament set as it is played (docs/tournaments.md,
/// "Watching a set"), as a file or a link like a match's: for an admin or
/// the diagnostics token, while both players are known and the set is to be
/// played. It may come before their first game: Recharged waits for it.
async fn watch_set_ticket(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path((tournament_id, set_id)): Path<(i64, i64)>,
    Query(WatchAs { format, .. }): Query<WatchAs>,
) -> Response {
    let Some(viewer) = state.reader(&jar, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(streams) = &state.streams else {
        return (StatusCode::NOT_FOUND, "The server keeps no replays.").into_response();
    };
    use crate::profiles::tournaments::watched;
    let set = match watched::set(&state.pool, set_id).await {
        Ok(Some(set)) if set.tournament_id == tournament_id => set,
        Ok(_) => return StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            warn!(target: "admin", %error, "database error");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    // A set over: Watch plays its recording again (recorded now if the
    // server has not yet; it does every half minute), if a game of it does.
    if !set.watchable() {
        let replayable = async {
            if !set.recorded && !watched::record(&state.pool, set_id).await? {
                return Ok(0);
            }
            watched::replayable(&state.pool, set_id).await
        };
        match replayable.await {
            Ok(0) => {
                return (
                    StatusCode::NOT_FOUND,
                    "Nobody plays this set now, and it has no recording.",
                )
                    .into_response();
            }
            Ok(_) => {}
            Err(error) => {
                warn!(target: "admin", %error, "database error");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        }
    }
    let release = match watched::release(&state.pool, &set).await {
        Ok(release) => release,
        Err(error) => {
            warn!(target: "admin", %error, "database error");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    info!(target: "admin", admin = %viewer.email, set_id, "set watch ticket");
    let ticket = streams.set_ticket(set_id, crate::streams::now());
    if format.as_deref() == Some("link") {
        let url = crate::streams::watch_set_link(set_id, &ticket, &release);
        return Json(serde_json::json!({ "url": url })).into_response();
    }
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!(r#"attachment; filename="watch-set-{set_id}.msc""#),
            ),
        ],
        crate::streams::set_ticket_file(set_id, &ticket, &release),
    )
        .into_response()
}

/// The kept replay of a game of a match as the game sent it (the Download
/// button): a replay file to open with Recharged 1.2 or drop on its launcher.
async fn replay_file(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    ClientAddress(address): ClientAddress,
    Path((id, game)): Path<(i64, i32)>,
) -> Response {
    let Some(viewer) = state.reader(&jar, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let (Some(replays), Some(streams)) = (&state.replays, &state.streams) else {
        return (StatusCode::NOT_FOUND, "The server keeps no replays.").into_response();
    };
    // An admin's seat: counted on the Streams page, never refused.
    let Ok(seat) = streams.seats.take(
        crate::streams::Watched::Replay(id, game),
        crate::streams::Holder::Admin,
        address,
    ) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match replays.kept(&state.pool, id, game).await {
        Ok(Some(kept)) => {
            info!(target: "admin", admin = %viewer.email, match_id = id, game, "replay downloaded");
            let mut response = crate::reports::replay_response(
                streams,
                kept.bytes.into(),
                seat,
                crate::streams::Holder::Admin,
            );
            if let Ok(disposition) = HeaderValue::from_str(&format!(
                r#"attachment; filename="match-{id}-game-{game}.msc""#
            )) {
                response
                    .headers_mut()
                    .insert(header::CONTENT_DISPOSITION, disposition);
            }
            response
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            "The server keeps no replay of this game.",
        )
            .into_response(),
        Err(error) => {
            warn!(target: "admin", ?error, match_id = id, game, "replay unreadable");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// A match's detail; `null` for none.
async fn api_match(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let streamed = streamed(state.streams.clone());
    state
        .page_data(&jar, &headers, matches::detail(&state.pool, id, streamed))
        .await
}

/// How each match's games stream, for the Matches pages' Watch and Replay.
fn streamed(streams: Option<Arc<Streams>>) -> impl Fn(i64) -> matches::Streamed {
    move |match_id| match &streams {
        Some(streams) => matches::Streamed {
            lately: streams.live(match_id),
            now: streams.streaming(match_id).is_some(),
        },
        None => matches::Streamed::default(),
    }
}

async fn api_monitoring(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
) -> Response {
    state
        .page_data(&jar, &headers, monitoring::read(&state.pool, &state.gpcm))
        .await
}

/// The Streams page: any admin's to see, its controls an owner's.
async fn api_streams(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
) -> Response {
    state
        .page_data(
            &jar,
            &headers,
            streams_page::read(&state.pool, state.streams.as_ref()),
        )
        .await
}

async fn api_database(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
) -> Response {
    state
        .page_data(&jar, &headers, database::read(&state.pool))
        .await
}

async fn api_leaderboards(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Query(search): Query<players::Search>,
    Query(shown): Query<leaderboards::Shown>,
) -> Response {
    state
        .page_data(
            &jar,
            &headers,
            leaderboards::read(&state.pool, &search, &shown),
        )
        .await
}

async fn api_stats(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Query(query): Query<stats::Query>,
) -> Response {
    let keeps_replays = state.replays.is_some();
    state
        .page_data(
            &jar,
            &headers,
            stats::read(&state.pool, &query, keeps_replays),
        )
        .await
}

/// The Stats page's span as CSV, to save: a row per character of each game.
async fn stats_csv(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Query(query): Query<stats::Query>,
) -> Response {
    stats_download(&state, &jar, &headers, &query, stats::Table::Games).await
}

/// The Stats page's span as CSV, to save: a row per moment of each game.
async fn moments_csv(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Query(query): Query<stats::Query>,
) -> Response {
    stats_download(&state, &jar, &headers, &query, stats::Table::Moments).await
}

async fn stats_download(
    state: &AdminState,
    jar: &CookieJar,
    headers: &HeaderMap,
    query: &stats::Query,
    table: stats::Table,
) -> Response {
    let Some(viewer) = state.reader(jar, headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    info!(target: "admin", admin = %viewer.email, csv = table.name(), "stats CSV");
    stats::csv(&state.pool, query, table).await
}

async fn api_competitive(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
) -> Response {
    state
        .page_data(&jar, &headers, competitive::read(&state.pool))
        .await
}

async fn api_tournaments(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Query(query): Query<tournaments::Query>,
) -> Response {
    let streams = state.streams.clone();
    let live = move |match_id| {
        streams
            .as_ref()
            .is_some_and(|streams| streams.live(match_id))
    };
    state
        .page_data(&jar, &headers, tournaments::read(&state.pool, &query, live))
        .await
}

/// The Events page's tab: its tournaments and its Ranked Rushes.
#[derive(Serialize)]
struct Events {
    #[serde(flatten)]
    tournaments: tournaments::Tournaments,
    #[serde(flatten)]
    rushes: rushes::Rushes,
}

async fn api_events(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Query(query): Query<tournaments::Query>,
) -> Response {
    let streams = state.streams.clone();
    let live = move |match_id| {
        streams
            .as_ref()
            .is_some_and(|streams| streams.live(match_id))
    };
    let pool = &state.pool;
    let read = async {
        let (tournaments, rushes) = tokio::try_join!(
            tournaments::read(pool, &query, live),
            rushes::read(pool, query.tab()),
        )?;
        Ok::<_, sqlx::Error>(Events {
            tournaments,
            rushes,
        })
    };
    state.page_data(&jar, &headers, read).await
}

async fn api_logs(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Query(filter): Query<logs::Filter>,
) -> Response {
    let dir = state.config.log_dir.clone();
    state
        .page_data(&jar, &headers, logs::read(dir, filter))
        .await
}

/// A set's live state, for diagnosing; `null` for none.
async fn api_set(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    state
        .page_data(
            &jar,
            &headers,
            sets::timeline(
                &state.pool,
                &state.gpcm,
                &state.master,
                &state.activity,
                &state.pairings,
                id,
            ),
        )
        .await
}

/// A day's whole log file, to save.
async fn log_file(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(day): Path<String>,
) -> Response {
    if state.reader(&jar, &headers).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match logs::file(state.config.log_dir.clone(), day).await {
        Ok(Some((name, bytes))) => (
            [
                (header::CONTENT_TYPE, "text/plain; charset=utf-8".to_owned()),
                (
                    header::CONTENT_DISPOSITION,
                    format!(r#"attachment; filename="{name}""#),
                ),
            ],
            bytes,
        )
            .into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            warn!(target: "admin", %error, "log file unreadable");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// A side's desync dossier as the game sent it, to save.
async fn dossier_file(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path((match_id, game, side)): Path<(i64, i32, String)>,
) -> Response {
    if state.reader(&jar, &headers).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match monitoring::dossier(&state.pool, match_id, game, &side).await {
        Ok(Some((name, bytes))) => (
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                (
                    header::CONTENT_DISPOSITION,
                    format!(r#"attachment; filename="{name}""#),
                ),
            ],
            bytes,
        )
            .into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            warn!(target: "admin", %error, "database error");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// A game's desync dossiers as text, to save or hand to a debugger.
async fn dossier_text(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path((match_id, game)): Path<(i64, i32)>,
) -> Response {
    if state.reader(&jar, &headers).is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match monitoring::dossier_text(&state.pool, match_id, game).await {
        Ok(Some((name, text))) => (
            [
                (header::CONTENT_TYPE, "text/plain; charset=utf-8".to_owned()),
                (
                    header::CONTENT_DISPOSITION,
                    format!(r#"attachment; filename="{name}""#),
                ),
            ],
            text,
        )
            .into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            warn!(target: "admin", %error, "database error");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// A rule set as the Competitive page sends it. `official`: whether RANKED
/// plays by it outside a set (left out: as it was).
#[derive(Deserialize)]
struct RuleSetForm {
    name: String,
    rules: Rules,
    #[serde(default)]
    official: Option<bool>,
}

impl AdminState {
    /// Who may change things: a signed-in admin, from this server's own
    /// pages. Otherwise 403, or 401 when signed out.
    fn editor(&self, jar: &CookieJar, headers: &HeaderMap) -> Result<Account, StatusCode> {
        let origin = headers.get(header::ORIGIN);
        if origin.is_none_or(|origin| origin != self.config.public_url.as_str()) {
            return Err(StatusCode::FORBIDDEN);
        }
        self.signed_in(jar).ok_or(StatusCode::UNAUTHORIZED)
    }

    /// Who may run an owner's operation: an [`AdminState::editor`] who is an
    /// owner. Otherwise 403, or 401 when signed out.
    fn owner(&self, jar: &CookieJar, headers: &HeaderMap) -> Result<Account, StatusCode> {
        Some(self.editor(jar, headers)?)
            .filter(|account| account.owner)
            .ok_or(StatusCode::FORBIDDEN)
    }

    /// The Ranked Rush that began and plays by rule set `id`, by its name,
    /// when `rules` would change its rules (docs/events.md, "Rules"): its
    /// matches count by them until its standings are final.
    async fn rush_keeps_rules(
        &self,
        id: i64,
        rules: &Rules,
    ) -> Result<Option<String>, sqlx::Error> {
        // Rules that don't do: the save says what is wrong.
        let Ok(new) = rules.clone().check() else {
            return Ok(None);
        };
        match rules::get(&self.pool, id).await? {
            Some(old) if old.hash != new.hash() => {
                crate::profiles::rushes::store::playing_by(&self.pool, id, true).await
            }
            _ => Ok(None),
        }
    }

    async fn save_rule_set(
        &self,
        jar: &CookieJar,
        headers: &HeaderMap,
        id: Option<i64>,
        form: RuleSetForm,
    ) -> Response {
        let editor = match self.editor(jar, headers) {
            Ok(editor) => editor,
            Err(StatusCode::UNAUTHORIZED) => return error(StatusCode::UNAUTHORIZED, "signed out"),
            Err(status) => return status.into_response(),
        };
        if let Some(id) = id {
            match self.rush_keeps_rules(id, &form.rules).await {
                Ok(None) => {}
                Ok(Some(rush)) => {
                    return error(
                        StatusCode::CONFLICT,
                        &format!(
                            "{rush} plays RANKED by these rules until its standings are final: save the change as a new rule set"
                        ),
                    );
                }
                Err(failure) => {
                    warn!(target: "admin", error = %failure, "database error");
                    return error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed");
                }
            }
        }
        match rules::save(&self.pool, id, &form.name, form.rules, form.official).await {
            Ok(Ok(saved)) => {
                info!(target: "admin", email = %editor.email, rule_set = saved.name, official = saved.official, "rule set saved");
                Json(saved).into_response()
            }
            Ok(Err(SaveError::Invalid(problem))) => error(StatusCode::BAD_REQUEST, &problem),
            Ok(Err(SaveError::NameTaken)) => {
                error(StatusCode::CONFLICT, "another rule set has this name")
            }
            Ok(Err(SaveError::NotFound)) => error(StatusCode::NOT_FOUND, "no such rule set"),
            Err(failure) => {
                warn!(target: "admin", error = %failure, "database error");
                error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
            }
        }
    }
}

async fn create_rule_set(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(form): Json<RuleSetForm>,
) -> Response {
    state.save_rule_set(&jar, &headers, None, form).await
}

async fn update_rule_set(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(form): Json<RuleSetForm>,
) -> Response {
    state.save_rule_set(&jar, &headers, Some(id), form).await
}

/// Matches made with the rule set keep their copy of it.
async fn delete_rule_set(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let editor = match state.editor(&jar, &headers) {
        Ok(editor) => editor,
        Err(status) => return status.into_response(),
    };
    // A Ranked Rush still to be settled plays by it.
    match crate::profiles::rushes::store::playing_by(&state.pool, id, false).await {
        Ok(None) => {}
        Ok(Some(rush)) => {
            return error(
                StatusCode::CONFLICT,
                &format!("{rush} plays RANKED by it until its standings are final"),
            );
        }
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    }
    match rules::delete(&state.pool, id).await {
        Ok(true) => {
            info!(target: "admin", email = %editor.email, id, "rule set deleted");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            warn!(target: "admin", %error, "database error");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// The Settings page, for owners only.
async fn api_settings(State(state): State<Arc<AdminState>>, jar: CookieJar) -> Response {
    if state.signed_in(&jar).is_some_and(|viewer| !viewer.owner) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // An owner's sign-in only: not the diagnostics token.
    state
        .page_data(
            &jar,
            &HeaderMap::new(),
            settings::read(&state.pool, state.test_sign_in, state.mariostrikers),
        )
        .await
}

/// The Maintenance page, for owners only.
async fn api_maintenance(State(state): State<Arc<AdminState>>, jar: CookieJar) -> Response {
    if state.signed_in(&jar).is_some_and(|viewer| !viewer.owner) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // An owner's sign-in only: not the diagnostics token.
    state
        .page_data(
            &jar,
            &HeaderMap::new(),
            maintenance::read(&state.pool, &state.gpcm),
        )
        .await
}

/// The daily maintenance, now, for an owner: 202 while it goes on, 409 while
/// a run is going on already.
async fn run_maintenance(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    match crate::maintenance::start(&state.pool, state.replays.clone(), &owner.email).await {
        Ok(true) => {
            info!(target: "admin", email = %owner.email, "maintenance started");
            StatusCode::ACCEPTED.into_response()
        }
        Ok(false) => error(StatusCode::CONFLICT, "a maintenance run is going on"),
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
        }
    }
}

/// The API keys page, for owners only.
async fn api_keys_page(State(state): State<Arc<AdminState>>, jar: CookieJar) -> Response {
    if state.signed_in(&jar).is_some_and(|viewer| !viewer.owner) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // An owner's sign-in only: not the diagnostics token.
    state
        .page_data(
            &jar,
            &HeaderMap::new(),
            keys::read(&state.pool, state.replays.is_some()),
        )
        .await
}

/// Makes a key of the public API. The answer holds the key itself, which
/// nothing shows again.
async fn create_api_key(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(form): Json<crate::api_keys::NewKey>,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    if let Some(problem) = form.problem(OffsetDateTime::now_utc()) {
        return error(StatusCode::BAD_REQUEST, &problem);
    }
    match crate::api_keys::create(&state.pool, &form, &owner.email).await {
        Ok((key, id)) => {
            info!(target: "admin", email = %owner.email, id, name = form.name.trim(),
                  actions = ?form.actions, expires_at = ?form.expires_at, "API key made");
            (
                StatusCode::CREATED,
                Json(serde_json::json!({ "id": id, "key": key })),
            )
                .into_response()
        }
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
        }
    }
}

/// Revokes a key of the public API for good: its next request is refused.
async fn revoke_api_key(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    match crate::api_keys::revoke(&state.pool, id, &owner.email).await {
        Ok(crate::api_keys::Revoked::Now) => {
            info!(target: "admin", email = %owner.email, id, "API key revoked");
            Json(serde_json::json!({ "revoked": true })).into_response()
        }
        Ok(crate::api_keys::Revoked::Before) => {
            error(StatusCode::CONFLICT, "the key was revoked before")
        }
        Ok(crate::api_keys::Revoked::Unknown) => error(StatusCode::NOT_FOUND, "no such key"),
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
        }
    }
}

/// The first ask: arms the wipe and answers with what it would delete, the
/// phrase to type and the token for the second ask.
async fn arm_wipe_leaderboards(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    let leaderboards = match maintenance::leaderboards(&state.pool, &state.gpcm).await {
        Ok(leaderboards) => leaderboards,
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed");
        }
    };
    let asked = state
        .confirmations
        .arm(Operation::WipeLeaderboards, &owner.email, leaderboards);
    info!(target: "admin", email = %owner.email, "leaderboard wipe asked");
    Json(asked).into_response()
}

/// The second ask: the first one's token and the phrase typed out.
#[derive(Deserialize)]
struct Confirmation {
    token: String,
    phrase: String,
}

async fn wipe_leaderboards(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(confirmation): Json<Confirmation>,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    let operation = Operation::WipeLeaderboards;
    let confirmed = state.confirmations.confirm(
        operation,
        &owner.email,
        &confirmation.token,
        &confirmation.phrase,
    );
    if let Err(refusal) = confirmed {
        warn!(target: "admin", email = %owner.email, ?refusal, "leaderboard wipe refused");
        return refused(operation, refusal);
    }
    match maintenance::wipe_leaderboards(&state.pool).await {
        Ok(wiped) => {
            warn!(target: "admin", email = %owner.email, ?wiped, "leaderboards wiped");
            Json(wiped).into_response()
        }
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
        }
    }
}

/// A WFC profile's player, set by hand: a player id, or `null` for none; or
/// another WFC profile (`profile_id`) to play for one player with.
#[derive(Deserialize)]
struct LinkForm {
    #[serde(default)]
    player_id: Option<i64>,
    #[serde(default)]
    profile_id: Option<i32>,
}

async fn link_profile(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(profile_id): Path<i32>,
    Json(form): Json<LinkForm>,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    if let Some(other) = form.profile_id {
        return match merge::pair(&state.pool, profile_id, other).await {
            Ok(Ok(paired)) => {
                info!(target: "admin", email = %owner.email, profile_id, other, player_id = paired.player_id,
                      created = paired.created, "WFC profiles linked by hand");
                Json(paired).into_response()
            }
            Ok(Err(refusal)) => error(StatusCode::CONFLICT, refusal),
            Err(failure) => {
                warn!(target: "admin", error = %failure, "database error");
                error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
            }
        };
    }
    match merge::link(&state.pool, profile_id, form.player_id).await {
        Ok(Ok(())) => {
            info!(target: "admin", email = %owner.email, profile_id, player_id = ?form.player_id,
                  "WFC profile linked by hand");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(Err(refusal)) => error(StatusCode::NOT_FOUND, refusal),
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
        }
    }
}

/// A merge's players: `from` goes into `into`.
#[derive(Deserialize)]
struct MergeForm {
    from: i64,
    into: i64,
}

/// The first ask: what the merge would move, the phrase to type and the
/// token for the second ask; or why it can't be.
async fn arm_merge_players(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(form): Json<MergeForm>,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    match merge::plan(&state.pool, form.from, form.into).await {
        Ok(Ok(plan)) => {
            let operation = Operation::MergePlayers {
                from: form.from,
                into: form.into,
            };
            Json(state.confirmations.arm(operation, &owner.email, plan)).into_response()
        }
        Ok(Err(refusal)) => error(StatusCode::CONFLICT, refusal),
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
        }
    }
}

/// The second ask: the players again, the first ask's token and the phrase.
#[derive(Deserialize)]
struct MergeConfirmation {
    from: i64,
    into: i64,
    token: String,
    phrase: String,
}

async fn merge_players(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(confirmation): Json<MergeConfirmation>,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    let operation = Operation::MergePlayers {
        from: confirmation.from,
        into: confirmation.into,
    };
    if let Err(refusal) = state.confirmations.confirm(
        operation,
        &owner.email,
        &confirmation.token,
        &confirmation.phrase,
    ) {
        return refused(operation, refusal);
    }
    match merge::merge(&state.pool, confirmation.from, confirmation.into).await {
        Ok(Ok(merged)) => {
            warn!(target: "admin", email = %owner.email, from = confirmation.from,
                  into = confirmation.into, "players merged");
            Json(merged).into_response()
        }
        Ok(Err(refusal)) => error(StatusCode::CONFLICT, refusal),
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
        }
    }
}

/// A delete's WFC profile: the player it plays for goes.
#[derive(Deserialize)]
struct DeleteForm {
    profile_id: i32,
}

/// The first ask: what the delete would remove, the phrase to type and the
/// token for the second ask; or why it can't be.
async fn arm_delete_player(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(form): Json<DeleteForm>,
) -> Response {
    // Any admin, not only an owner: a player on the boards who must go
    // shouldn't wait for one.
    let admin = match state.editor(&jar, &headers) {
        Ok(admin) => admin,
        Err(status) => return status.into_response(),
    };
    match deletion::plan(&state.pool, &state.gpcm, form.profile_id).await {
        Ok(Ok(plan)) => {
            let operation = Operation::DeletePlayer {
                profile_id: form.profile_id,
            };
            info!(target: "admin", email = %admin.email, profile_id = form.profile_id,
                  "player deletion asked");
            Json(state.confirmations.arm(operation, &admin.email, plan)).into_response()
        }
        Ok(Err(refusal)) => error(StatusCode::CONFLICT, refusal),
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
        }
    }
}

/// The second ask: the profile again, the first ask's token and the phrase.
#[derive(Deserialize)]
struct DeleteConfirmation {
    profile_id: i32,
    token: String,
    phrase: String,
}

async fn delete_player(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(confirmation): Json<DeleteConfirmation>,
) -> Response {
    // Any admin, not only an owner: a player on the boards who must go
    // shouldn't wait for one.
    let admin = match state.editor(&jar, &headers) {
        Ok(admin) => admin,
        Err(status) => return status.into_response(),
    };
    let operation = Operation::DeletePlayer {
        profile_id: confirmation.profile_id,
    };
    if let Err(refusal) = state.confirmations.confirm(
        operation,
        &admin.email,
        &confirmation.token,
        &confirmation.phrase,
    ) {
        return refused(operation, refusal);
    }
    match deletion::delete(
        &state.pool,
        &state.gpcm,
        confirmation.profile_id,
        &admin.email,
    )
    .await
    {
        Ok(Ok(deleted)) => {
            warn!(target: "admin", email = %admin.email, profile_id = confirmation.profile_id,
                  player_id = ?deleted.player.as_ref().map(|player| player.player_id),
                  profiles = deleted.profiles.len(), scores = deleted.scores,
                  past_scores = deleted.past_scores, online_matches = deleted.online_matches,
                  sets = deleted.sets, ban_id = ?deleted.ban_id, consoles = deleted.consoles,
                  identities = deleted.identities, "player deleted and banned");
            Json(deleted).into_response()
        }
        Ok(Err(refusal)) => error(StatusCode::CONFLICT, refusal),
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
        }
    }
}

/// Lifts a ban (any admin, as a delete bans): its consoles log in again, and
/// its Discord accounts make a new player.
async fn lift_ban(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(ban_id): Path<i64>,
) -> Response {
    let admin = match state.editor(&jar, &headers) {
        Ok(admin) => admin,
        Err(status) => return status.into_response(),
    };
    match bans::lift(&state.pool, ban_id).await {
        Ok(Some(ban)) => {
            warn!(target: "admin", email = %admin.email, ban_id, name = %ban.name,
                  banned_by = %ban.banned_by, "ban lifted");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(None) => error(StatusCode::NOT_FOUND, "no such ban"),
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
        }
    }
}

/// The answer to a second ask that was refused.
fn refused(operation: Operation, refusal: Refusal) -> Response {
    match refusal {
        Refusal::Expired => error(
            StatusCode::CONFLICT,
            "this confirmation expired: start again",
        ),
        Refusal::Phrase => error(
            StatusCode::BAD_REQUEST,
            &format!("type \"{}\" to confirm: start again", operation.phrase()),
        ),
    }
}

/// The Settings page's switches.
#[derive(Deserialize)]
struct SwitchForm {
    enabled: bool,
}

/// Switches test sign-in on or off: it stays so across restarts.
async fn switch_test_sign_in(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(form): Json<SwitchForm>,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    let Some(default) = state.test_sign_in else {
        return error(StatusCode::NOT_FOUND, "this server has no profiles");
    };
    let switched = crate::switches::set(
        &state.pool,
        crate::switches::TEST_SIGN_IN,
        form.enabled,
        &owner.email,
    )
    .await;
    if let Err(failure) = switched {
        warn!(target: "admin", error = %failure, "database error");
        return error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed");
    }
    if form.enabled {
        warn!(target: "admin", email = %owner.email, "test sign-in switched on");
    } else {
        info!(target: "admin", email = %owner.email, "test sign-in switched off");
    }
    match settings::test_sign_in(&state.pool, default).await {
        Ok(test_sign_in) => Json(test_sign_in).into_response(),
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
        }
    }
}

/// Switches RANKED by skill on or off: the next ranked search lists so
/// (docs/profiles.md, "RANKED by skill").
async fn switch_ranked_by_skill(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(form): Json<SwitchForm>,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    if state.test_sign_in.is_none() {
        return error(StatusCode::NOT_FOUND, "this server has no profiles");
    }
    let switched = crate::switches::set(
        &state.pool,
        crate::switches::RANKED_BY_SKILL,
        form.enabled,
        &owner.email,
    )
    .await;
    if let Err(failure) = switched {
        return tournaments::database(failure);
    }
    if form.enabled {
        info!(target: "admin", email = %owner.email, "RANKED by skill switched on");
    } else {
        warn!(target: "admin", email = %owner.email, "RANKED by skill switched off");
    }
    match settings::ranked_by_skill(&state.pool).await {
        Ok(ranked_by_skill) => Json(ranked_by_skill).into_response(),
        Err(failure) => tournaments::database(failure),
    }
}

/// Switches RANKED results to mariostrikers.gg on or off: on, they go for
/// the matches that end from now on (docs/reports.md, "mariostrikers.gg").
async fn switch_mariostrikers_reports(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(form): Json<SwitchForm>,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    if !state.mariostrikers {
        return error(
            StatusCode::NOT_FOUND,
            "this server has no mariostrikers.gg key",
        );
    }
    let switched = crate::switches::set(
        &state.pool,
        crate::switches::MARIOSTRIKERS_REPORTS,
        form.enabled,
        &owner.email,
    )
    .await;
    if let Err(failure) = switched {
        warn!(target: "admin", error = %failure, "database error");
        return error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed");
    }
    if form.enabled {
        warn!(target: "admin", email = %owner.email, "mariostrikers.gg reports switched on");
    } else {
        info!(target: "admin", email = %owner.email, "mariostrikers.gg reports switched off");
    }
    match settings::mariostrikers_reports(&state.pool).await {
        Ok(reports) => Json(reports).into_response(),
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
        }
    }
}

/// The Streams page's switch: stopped, every live stream ends at once (the
/// admins' too) and anyone but an admin is refused, across restarts, until
/// an owner lets them go on (docs/reports.md, "Streams").
async fn stop_streams(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(form): Json<SwitchForm>,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    let Some(streams) = &state.streams else {
        return error(
            StatusCode::NOT_FOUND,
            "the server keeps no replays: no game streams",
        );
    };
    // At once, the database or not: in an emergency, it may be the one
    // that is down.
    let ended = streams.seats.set_paused(form.enabled);
    if form.enabled {
        warn!(target: "admin", email = %owner.email, ended, "streams stopped");
    } else {
        info!(target: "admin", email = %owner.email, "streams go on");
    }
    let switched = crate::switches::set(
        &state.pool,
        crate::switches::STREAMS_PAUSED,
        form.enabled,
        &owner.email,
    )
    .await;
    if let Err(failure) = switched {
        warn!(target: "admin", error = %failure, "database error");
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "done for now, but the database failed: a restart goes back to what it keeps",
        );
    }
    Json(serde_json::json!({ "ended": ended })).into_response()
}

/// The streams' limits as the Streams page sets them: with `trim`, the
/// newest of anyone's live streams over them end at once.
#[derive(Deserialize)]
struct LimitsForm {
    #[serde(flatten)]
    limits: crate::streams::SeatLimits,
    #[serde(default)]
    trim: bool,
}

/// Sets the streams' limits (docs/reports.md, "Streams"): at once, for the
/// next spectator (and, with `trim`, for those watching), and kept across
/// restarts.
async fn set_stream_limits(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(form): Json<LimitsForm>,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    let Some(streams) = &state.streams else {
        return error(
            StatusCode::NOT_FOUND,
            "the server keeps no replays: no game streams",
        );
    };
    let limits = form.limits;
    if !limits.valid() {
        return error(
            StatusCode::BAD_REQUEST,
            &format!(
                "a limit is a number of seats up to {}, an address's at least 1, the \
                 catch-up speed 1 to {} KiB/s; empty for none",
                crate::streams::MOST_SEATS,
                crate::streams::MOST_KIB,
            ),
        );
    }
    if let Err(failure) = crate::streams::store_seat_limits(&state.pool, limits, &owner.email).await
    {
        warn!(target: "admin", error = %failure, "database error");
        return error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed");
    }
    streams.apply_limits(limits);
    let ended = if form.trim { streams.seats.trim() } else { 0 };
    info!(target: "admin", email = %owner.email, ?limits, ended, "streams' limits set");
    Json(serde_json::json!({ "ended": ended })).into_response()
}

/// A message for the launcher's Play page, as the Settings page posts it.
#[derive(Deserialize)]
struct MessageForm {
    markdown: String,
    tone: Tone,
    /// RFC 3339; none: until it is removed.
    #[serde(default, with = "time::serde::rfc3339::option")]
    ends_at: Option<OffsetDateTime>,
}

/// Posts the launcher's message: launchers show it from their next ask, in
/// place of the one before.
async fn post_launcher_message(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(form): Json<MessageForm>,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    if state.test_sign_in.is_none() {
        return error(StatusCode::NOT_FOUND, "this server has no profiles");
    }
    let posted = launcher_message::post(
        &state.pool,
        &form.markdown,
        form.tone,
        form.ends_at,
        &owner.email,
    )
    .await;
    match posted {
        Ok(Ok(posted)) => {
            let message = &posted.message;
            info!(target: "admin", email = %owner.email, id = message.id, tone = ?message.tone,
                  ends_at = ?message.ends_at, characters = message.markdown.chars().count(),
                  "launcher message posted");
        }
        Ok(Err(refusal)) => return error(StatusCode::BAD_REQUEST, &refusal.message()),
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed");
        }
    }
    launcher_message_now(&state.pool).await
}

/// Removes the launcher's message: launchers show none from their next ask.
async fn remove_launcher_message(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    if state.test_sign_in.is_none() {
        return error(StatusCode::NOT_FOUND, "this server has no profiles");
    }
    match launcher_message::remove(&state.pool, &owner.email).await {
        Ok(Some(removed)) => {
            info!(target: "admin", email = %owner.email, id = removed.message.id,
                  "launcher message removed");
        }
        Ok(None) => return error(StatusCode::NOT_FOUND, "no message shows now"),
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed");
        }
    }
    launcher_message_now(&state.pool).await
}

/// The Settings page's launcher message after a change.
async fn launcher_message_now(pool: &PgPool) -> Response {
    match settings::launcher_message(pool).await {
        Ok(message) => Json(message).into_response(),
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
        }
    }
}

/// Sets the HD texture pack: launchers offer it from their next ask, in place
/// of the one before.
async fn post_texture_pack(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(form): Json<texture_pack::Form>,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    if state.test_sign_in.is_none() {
        return error(StatusCode::NOT_FOUND, "this server has no profiles");
    }
    match texture_pack::post(&state.pool, &form, &owner.email).await {
        Ok(Ok(())) => {
            info!(target: "admin", email = %owner.email, name = %form.name, link = %form.link,
                  bytes = form.bytes, "texture pack set");
        }
        Ok(Err(refusal)) => return error(StatusCode::BAD_REQUEST, &refusal.message()),
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed");
        }
    }
    texture_pack_now(&state.pool).await
}

/// Removes the HD texture pack: launchers offer none from their next ask.
async fn remove_texture_pack(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
) -> Response {
    let owner = match state.owner(&jar, &headers) {
        Ok(owner) => owner,
        Err(status) => return status.into_response(),
    };
    if state.test_sign_in.is_none() {
        return error(StatusCode::NOT_FOUND, "this server has no profiles");
    }
    match texture_pack::remove(&state.pool, &owner.email).await {
        Ok(true) => info!(target: "admin", email = %owner.email, "texture pack removed"),
        Ok(false) => return error(StatusCode::NOT_FOUND, "no texture pack is offered now"),
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed");
        }
    }
    texture_pack_now(&state.pool).await
}

/// The Settings page's texture pack after a change.
async fn texture_pack_now(pool: &PgPool) -> Response {
    match settings::texture_pack(pool).await {
        Ok(pack) => Json(pack).into_response(),
        Err(failure) => {
            warn!(target: "admin", error = %failure, "database error");
            error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
        }
    }
}

/// A JSON error the dashboard's script shows.
fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

async fn stylesheet() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLESHEET,
    )
}

async fn script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        SCRIPT,
    )
}

/// Every `/admin` response: never cached, never framed, and only this
/// server's own scripts.
/// A request with a bearer token (the diagnostics token, or a wrong one)
/// goes to the log with its path.
async fn note_bearer(request: Request, next: Next) -> Response {
    if request.headers().contains_key(header::AUTHORIZATION) {
        info!(target: "admin", method = %request.method(), path = %request.uri().path(), "bearer token");
    }
    next.run(request).await
}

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
