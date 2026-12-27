//! The public API (docs/public-api.md; `openapi.yaml` describes it for
//! tools): what the server offers outside it, to whoever has a key an owner
//! made on the API keys page of `/admin` ([`api_keys`]). Its first action,
//! `replays`: the replays the server kept of ranked games, listed by when
//! they came within the last [`MAX_AGE`], and each one's file; when asked,
//! those of friends' sets all their players made viewable (docs/profiles.md,
//! "Viewable sets") too. Any other game between friends is never listed or
//! given, whatever `REPLAYS` keeps.
//!
//! It answers over HTTPS only: through the server's own proxy (a Cloudflare
//! Tunnel's connector, a reverse proxy on its network), which says so in
//! `X-Forwarded-Proto` or `CF-Visitor`; never on the plain HTTP the game
//! uses, where a key would travel in the clear. A key asks [`PER_MINUTE`]
//! times a minute at most, and each request with it notes its address for
//! the dashboard. Errors are problem details (RFC 9457) with a `code`.

use std::{
    collections::HashMap,
    convert::Infallible,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{ConnectInfo, FromRequestParts, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tracing::{info, warn};

use crate::{
    api_keys::{self, Action, Found, State as KeyState},
    profiles::{countries::Countries, mii_sign_in},
    replays::Replays,
    streams::{Holder, NoSeat, Streams, Watched},
};

/// How far back the list reaches, and which replays may be downloaded.
pub const MAX_AGE: time::Duration = time::Duration::days(7);
/// The span listed without `from`: the last day.
const DEFAULT_SPAN: time::Duration = time::Duration::days(1);
/// Requests one key may make in a minute.
pub const PER_MINUTE: u32 = 60;
const MINUTE: Duration = Duration::from_secs(60);
/// Replays in a page: without `limit`, and at most.
const DEFAULT_LIMIT: i64 = 100;
const MAX_LIMIT: i64 = 500;
const OPENAPI: &str = include_str!("openapi.yaml");
/// The realm 401 answers name in `WWW-Authenticate`.
const REALM: &str = "Recharged WFC";

struct ApiState {
    pool: PgPool,
    /// None on a server that keeps no replays.
    replays: Option<Arc<Replays>>,
    /// A download holds a seat of the streams, as a spectator does.
    streams: Option<Arc<Streams>>,
    /// The country of a key's address, for the dashboard.
    countries: Arc<Countries>,
    asks: PerKey,
}

/// `GET /api/public/v1/openapi.yaml`, without a key, and the `replays`
/// action's `GET /api/public/v1/replays` and
/// `GET /api/public/v1/replays/{match_id}/{game}`. They need the caller's
/// address: serve them with `into_make_service_with_connect_info::<SocketAddr>()`.
pub(crate) fn router(
    pool: PgPool,
    replays: Option<Arc<Replays>>,
    streams: Option<Arc<Streams>>,
    countries: Arc<Countries>,
) -> Router {
    let state = Arc::new(ApiState {
        pool,
        replays,
        streams,
        countries,
        asks: PerKey::default(),
    });
    Router::new()
        .route("/api/public/v1/openapi.yaml", get(openapi))
        .route("/api/public/v1/replays", get(list))
        .route("/api/public/v1/replays/{match_id}/{game}", get(download))
        .with_state(state)
}

/// The OpenAPI description, with the server's version. Any site may read
/// it, for API tools in a browser.
async fn openapi() -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/yaml; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        ],
        OPENAPI.replace("{{version}}", crate::VERSION),
    )
        .into_response()
}

/// Where a request comes from: the client's address (behind the server's
/// proxy, the one it names), and whether it spoke HTTPS to that proxy.
struct Requester {
    address: IpAddr,
    https: bool,
}

impl<S: Send + Sync> FromRequestParts<S> for Requester {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let peer = ConnectInfo::<SocketAddr>::from_request_parts(parts, state)
            .await
            .ok()
            .map(|ConnectInfo(peer)| peer.ip().to_canonical());
        Ok(Self {
            address: mii_sign_in::client_address(peer, &parts.headers),
            // Only the server's own proxy is believed.
            https: peer.is_some_and(mii_sign_in::is_local) && forwarded_https(&parts.headers),
        })
    }
}

/// Whether the proxy says its client spoke HTTPS: `X-Forwarded-Proto` (the
/// last proxy's word), or Cloudflare's `CF-Visitor`.
fn forwarded_https(headers: &HeaderMap) -> bool {
    let last = |name: &str| {
        headers
            .get_all(name)
            .iter()
            .next_back()
            .and_then(|value| value.to_str().ok())
    };
    last("x-forwarded-proto")
        .and_then(|value| value.rsplit(',').next())
        .is_some_and(|proto| proto.trim().eq_ignore_ascii_case("https"))
        || last("cf-visitor")
            .is_some_and(|visitor| visitor.replace(' ', "").contains(r#""scheme":"https""#))
}

/// The key of `Authorization: Bearer <key>`.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, key) = value.trim().split_once(' ')?;
    let key = key.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !key.is_empty()).then_some(key)
}

impl ApiState {
    /// The key a request came with, once it may take `action`; else the
    /// answer that refuses it.
    async fn caller(
        &self,
        requester: &Requester,
        headers: &HeaderMap,
        action: Action,
    ) -> Result<Found, Response> {
        if !requester.https {
            return Err(problem(
                StatusCode::FORBIDDEN,
                "https_required",
                "the public API answers over HTTPS only: a key sent over plain HTTP travels in the clear",
            ));
        }
        let Some(key) = bearer(headers) else {
            return Err(unauthorized(
                None,
                "missing_key",
                "send your key as Authorization: Bearer <key>",
            ));
        };
        let key = match api_keys::find(&self.pool, key).await {
            Ok(Some(key)) => key,
            Ok(None) => {
                warn!(target: "api", address = %requester.address, "unknown key");
                return Err(unauthorized(
                    Some("invalid_token"),
                    "invalid_key",
                    "the server knows no such key",
                ));
            }
            Err(error) => return Err(database_failed(&error)),
        };
        if let Err(wait) = self.asks.allow(key.id) {
            return Err(too_many(wait));
        }
        let refused = match key.state {
            KeyState::Revoked => Some(unauthorized(
                Some("invalid_token"),
                "key_revoked",
                "the key was revoked",
            )),
            KeyState::Expired => Some(unauthorized(
                Some("invalid_token"),
                "key_expired",
                "the key expired",
            )),
            KeyState::Active if !key.may(action) => {
                let mut refused = problem(
                    StatusCode::FORBIDDEN,
                    "action_not_allowed",
                    &format!("the key may not take the action {}", action.as_str()),
                );
                let challenge = format!(
                    r#"Bearer realm="{REALM}", error="insufficient_scope", scope="{}""#,
                    action.as_str()
                );
                if let Ok(challenge) = HeaderValue::from_str(&challenge) {
                    refused
                        .headers_mut()
                        .insert(header::WWW_AUTHENTICATE, challenge);
                }
                Some(refused)
            }
            KeyState::Active => None,
        };
        if let Some(refused) = refused {
            info!(target: "api", key = key.id, name = %key.name, address = %requester.address,
                  state = ?key.state, "key refused");
            self.note(&key, requester, false).await;
            return Err(refused);
        }
        Ok(key)
    }

    /// Notes a request with `key` for the dashboard; a database error is
    /// only logged.
    async fn note(&self, key: &Found, requester: &Requester, download: bool) {
        let country = self.countries.of(requester.address);
        if let Err(error) =
            api_keys::note_use(&self.pool, key.id, requester.address, country, download).await
        {
            warn!(target: "api", %error, key = key.id, "the key's use not noted");
        }
    }
}

/// How often each key asked in its current minute.
#[derive(Default)]
struct PerKey {
    windows: Mutex<HashMap<i64, (Instant, u32)>>,
}

impl PerKey {
    /// Whether key `id` may ask once more now (it counts), else how long it
    /// waits.
    fn allow(&self, id: i64) -> Result<(), Duration> {
        let now = Instant::now();
        let mut windows = self.windows.lock().unwrap();
        windows.retain(|_, (since, _)| now.duration_since(*since) < MINUTE);
        let (since, asked) = windows.entry(id).or_insert((now, 0));
        if *asked >= PER_MINUTE {
            return Err(MINUTE.saturating_sub(now.duration_since(*since)));
        }
        *asked += 1;
        Ok(())
    }
}

/// The list's query: all optional.
#[derive(Debug, Default, Deserialize)]
struct ListParams {
    from: Option<String>,
    to: Option<String>,
    cursor: Option<String>,
    limit: Option<String>,
    friendly: Option<String>,
}

/// A page of the list.
#[derive(Debug, Serialize)]
struct Page {
    /// The span listed: from the last [`MAX_AGE`] at most, and never after
    /// now.
    #[serde(with = "time::serde::rfc3339")]
    from: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    to: OffsetDateTime,
    replays: Vec<Listed>,
    /// For the next page; none on the last.
    next_cursor: Option<String>,
}

/// A kept replay of a ranked game, or of a viewable set's.
#[derive(Debug, Serialize)]
struct Listed {
    match_id: i64,
    /// `ranked` or `friendly`.
    kind: &'static str,
    game: i32,
    /// When the server kept it, right after the game.
    #[serde(with = "time::serde::rfc3339")]
    kept_at: OffsetDateTime,
    /// The game code of the game that recorded it (`R4QE`, `R4QP`, `R4QJ`,
    /// `R4QK`), which plays it again.
    release: Option<String>,
    best_of: i32,
    stadium: Option<String>,
    /// The game's length on its clock.
    seconds: Option<i32>,
    /// `normal`, `disconnect` or `desync`.
    ending: Option<String>,
    home: Team,
    away: Team,
    /// The game steps it holds.
    steps: Option<i32>,
    bytes: i32,
    sha256: String,
    /// The file's path on this server.
    url: String,
}

#[derive(Debug, Serialize)]
struct Team {
    /// The player's name as their game showed it.
    name: String,
    captain: String,
    goals: Option<i32>,
}

/// Where a page begins: after the replay kept at `at` of `match_id`'s game
/// `game`, of the listing from `from` to `to`, with viewable sets or not.
#[derive(Debug, PartialEq, Eq)]
struct Cursor {
    from: OffsetDateTime,
    to: OffsetDateTime,
    friendly: bool,
    at: OffsetDateTime,
    match_id: i64,
    game: i32,
}

fn micros(at: OffsetDateTime) -> i64 {
    (at.unix_timestamp_nanos() / 1000) as i64
}

fn from_micros(micros: i64) -> Option<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(micros) * 1000).ok()
}

impl Cursor {
    fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(format!(
            "1.{}.{}.{}.{}.{}{}",
            micros(self.from),
            micros(self.to),
            micros(self.at),
            self.match_id,
            self.game,
            if self.friendly { ".friendly" } else { "" },
        ))
    }

    fn decode(text: &str) -> Option<Self> {
        let text = String::from_utf8(URL_SAFE_NO_PAD.decode(text).ok()?).ok()?;
        let mut parts = text.split('.');
        if parts.next()? != "1" {
            return None;
        }
        let mut time = || from_micros(parts.next()?.parse().ok()?);
        let (from, to, at) = (time()?, time()?, time()?);
        let (match_id, game) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
        let friendly = match parts.next() {
            None => false,
            Some("friendly") => true,
            Some(_) => return None,
        };
        parts.next().is_none().then_some(Self {
            from,
            to,
            friendly,
            at,
            match_id,
            game,
        })
    }
}

/// What a list request asks for: its span (within the last [`MAX_AGE`]),
/// whether viewable sets are in it, where it goes on from, and how many at
/// most.
#[derive(Debug, PartialEq, Eq)]
struct Listing {
    from: OffsetDateTime,
    to: OffsetDateTime,
    friendly: bool,
    after: Option<Cursor>,
    limit: i64,
}

impl Listing {
    /// `params` at `now`, or what is wrong with them. A cursor carries its
    /// listing's span and `friendly`: they are not read with one.
    fn read(params: &ListParams, now: OffsetDateTime) -> Result<Self, String> {
        let limit = match &params.limit {
            None => DEFAULT_LIMIT,
            Some(limit) => limit
                .trim()
                .parse()
                .ok()
                .filter(|limit| (1..=MAX_LIMIT).contains(limit))
                .ok_or(format!("limit: a number from 1 to {MAX_LIMIT}"))?,
        };
        let earliest = now - MAX_AGE;
        if let Some(cursor) = &params.cursor {
            let cursor = Cursor::decode(cursor.trim())
                .ok_or("cursor: give it as a page's next_cursor gave it")?;
            return Ok(Self {
                from: cursor.from.max(earliest),
                to: cursor.to.min(now),
                friendly: cursor.friendly,
                after: Some(cursor),
                limit,
            });
        }
        let parse_time = |name: &str, value: &Option<String>| {
            value
                .as_deref()
                .map(|value| {
                    OffsetDateTime::parse(value.trim(), &Rfc3339).map_err(|_| {
                        format!("{name}: a time in RFC 3339, e.g. 2026-12-06T12:00:00Z")
                    })
                })
                .transpose()
        };
        let (from, to) = (
            parse_time("from", &params.from)?,
            parse_time("to", &params.to)?,
        );
        if let (Some(from), Some(to)) = (from, to)
            && from >= to
        {
            return Err("from: a time before to".into());
        }
        let friendly = match params.friendly.as_deref().map(str::trim) {
            None | Some("false") => false,
            Some("true") => true,
            Some(_) => return Err("friendly: true or false".into()),
        };
        let to = to.unwrap_or(now).min(now);
        let from = from.unwrap_or(to - DEFAULT_SPAN).max(earliest);
        Ok(Self {
            from,
            to,
            friendly,
            after: None,
            limit,
        })
    }
}

/// `GET /api/public/v1/replays`: the ranked games' replays kept in a span,
/// in the order they came, with `friendly=true` the viewable sets' too.
async fn list(
    State(state): State<Arc<ApiState>>,
    requester: Requester,
    headers: HeaderMap,
    Query(params): Query<ListParams>,
) -> Response {
    let key = match state.caller(&requester, &headers, Action::Replays).await {
        Ok(key) => key,
        Err(refused) => return refused,
    };
    let answer = state.page(&params).await;
    if answer.status() == StatusCode::OK {
        info!(target: "api", key = key.id, name = %key.name, address = %requester.address, "replays listed");
    }
    state.note(&key, &requester, false).await;
    answer
}

impl ApiState {
    async fn page(&self, params: &ListParams) -> Response {
        if self.replays.is_none() {
            return no_replays();
        }
        let listing = match Listing::read(params, OffsetDateTime::now_utc()) {
            Ok(listing) => listing,
            Err(wrong) => return problem(StatusCode::BAD_REQUEST, "invalid_parameter", &wrong),
        };
        let after = listing.after.as_ref();
        let rows = match sqlx::query!(
            r#"SELECT r.match_id, m.mode, r.game, r.received_at AS "kept_at!", r.bytes AS "bytes!",
                      r.sha256 AS "sha256!", r.steps, s.release AS "release?", m.best_of,
                      m.home_mii, m.away_mii, m.home_captain, m.away_captain,
                      g.home_score AS "home_goals?", g.away_score AS "away_goals?",
                      g.home_captain AS "game_home_captain?", g.away_captain AS "game_away_captain?",
                      g.stadium AS "stadium?", g.ending AS "ending?", g.seconds AS "seconds?"
               FROM replays r
               JOIN online_matches m ON m.match_id = r.match_id
               LEFT JOIN online_match_sides s ON s.match_id = r.match_id AND s.side = r.side
               -- The game as the recording side reported it, else as the other.
               LEFT JOIN LATERAL (
                   SELECT g.* FROM online_match_games g
                   WHERE g.match_id = r.match_id AND g.number = r.game
                   ORDER BY g.side = r.side DESC LIMIT 1
               ) g ON true
               WHERE r.file IS NOT NULL
                 AND (m.mode = 'ranked' OR $7 AND viewable_online_match(m.match_id))
                 AND NOT coop_online_match(m.match_id)
                 AND r.received_at >= $1 AND r.received_at < $2
                 AND ($3::TIMESTAMPTZ IS NULL
                      OR (r.received_at, r.match_id, r.game) > ($3, $4::BIGINT, $5::INTEGER))
               ORDER BY r.received_at, r.match_id, r.game
               LIMIT $6"#,
            listing.from,
            listing.to,
            after.map(|cursor| cursor.at),
            after.map(|cursor| cursor.match_id),
            after.map(|cursor| cursor.game),
            listing.limit + 1,
            listing.friendly,
        )
        .fetch_all(&self.pool)
        .await
        {
            Ok(rows) => rows,
            Err(error) => return database_failed(&error),
        };
        let more = rows.len() as i64 > listing.limit;
        let replays: Vec<Listed> = rows
            .into_iter()
            .take(listing.limit as usize)
            .map(|row| Listed {
                url: format!("/api/public/v1/replays/{}/{}", row.match_id, row.game),
                match_id: row.match_id,
                kind: if row.mode == "ranked" {
                    "ranked"
                } else {
                    "friendly"
                },
                game: row.game,
                kept_at: row.kept_at,
                release: row.release,
                best_of: row.best_of,
                stadium: row.stadium,
                seconds: row.seconds,
                ending: row.ending,
                home: Team {
                    name: row.home_mii,
                    captain: row.game_home_captain.unwrap_or(row.home_captain),
                    goals: row.home_goals,
                },
                away: Team {
                    name: row.away_mii,
                    captain: row.game_away_captain.unwrap_or(row.away_captain),
                    goals: row.away_goals,
                },
                steps: row.steps,
                bytes: row.bytes,
                sha256: hex(&row.sha256),
            })
            .collect();
        let next_cursor = more.then(|| replays.last()).flatten().map(|last| {
            Cursor {
                from: listing.from,
                to: listing.to,
                friendly: listing.friendly,
                at: last.kept_at,
                match_id: last.match_id,
                game: last.game,
            }
            .encode()
        });
        no_store(
            Json(Page {
                from: listing.from,
                to: listing.to,
                replays,
                next_cursor,
            })
            .into_response(),
        )
    }
}

/// `GET /api/public/v1/replays/{match_id}/{game}`: the replay file of a
/// ranked game or of a viewable set's kept within the last [`MAX_AGE`].
async fn download(
    State(state): State<Arc<ApiState>>,
    requester: Requester,
    headers: HeaderMap,
    Path((match_id, game)): Path<(String, String)>,
) -> Response {
    let key = match state.caller(&requester, &headers, Action::Replays).await {
        Ok(key) => key,
        Err(refused) => return refused,
    };
    let (answer, downloaded) = state
        .file(&match_id, &game, &headers, requester.address)
        .await;
    if downloaded {
        info!(target: "api", key = key.id, name = %key.name, address = %requester.address,
              match_id, game, "replay downloaded");
    }
    state.note(&key, &requester, downloaded).await;
    answer
}

impl ApiState {
    /// The answer, and whether it is the file.
    async fn file(
        &self,
        match_id: &str,
        game: &str,
        headers: &HeaderMap,
        address: IpAddr,
    ) -> (Response, bool) {
        let Some(replays) = &self.replays else {
            return (no_replays(), false);
        };
        let not_found = || {
            problem(
                StatusCode::NOT_FOUND,
                "not_found",
                "no public replay with this match and game was kept in the last 7 days",
            )
        };
        let (Ok(match_id), Ok(game)) = (match_id.parse::<i64>(), game.parse::<i32>()) else {
            return (not_found(), false);
        };
        let kept = match sqlx::query!(
            r#"SELECT r.file AS "file!", r.sha256 AS "sha256!"
               FROM replays r JOIN online_matches m ON m.match_id = r.match_id
               WHERE r.match_id = $1 AND r.game = $2 AND r.file IS NOT NULL
                 AND (m.mode = 'ranked' OR viewable_online_match(m.match_id))
                 AND NOT coop_online_match(m.match_id)
                 AND r.received_at >= $3"#,
            match_id,
            game,
            OffsetDateTime::now_utc() - MAX_AGE,
        )
        .fetch_optional(&self.pool)
        .await
        {
            Ok(Some(kept)) => kept,
            Ok(None) => return (not_found(), false),
            Err(error) => return (database_failed(&error), false),
        };
        let etag = format!(r#""{}""#, hex(&kept.sha256));
        let headers_out = [
            (header::ETAG, etag.clone()),
            (header::CACHE_CONTROL, "private, no-cache".to_owned()),
        ];
        let unchanged = headers
            .get_all(header::IF_NONE_MATCH)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .any(|tag| matches!(tag.trim(), "*") || tag.trim() == etag);
        if unchanged {
            return (
                (StatusCode::NOT_MODIFIED, headers_out).into_response(),
                false,
            );
        }
        // A seat of the streams while it goes (docs/reports.md, "Streams").
        let seat = match &self.streams {
            Some(streams) => {
                match streams
                    .seats
                    .take(Watched::Replay(match_id, game), Holder::Public, address)
                {
                    Ok(seat) => Some((streams, seat)),
                    Err(refused) => return (no_seat(refused), false),
                }
            }
            None => None,
        };
        match replays.read(&kept.file).await {
            Ok(bytes) => {
                let mut answer = match seat {
                    Some((streams, seat)) => {
                        crate::reports::replay_response(streams, bytes.into(), seat, Holder::Public)
                    }
                    None => bytes.into_response(),
                };
                let headers = answer.headers_mut();
                for (name, value) in headers_out {
                    if let Ok(value) = HeaderValue::from_str(&value) {
                        headers.insert(name, value);
                    }
                }
                headers.insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/octet-stream"),
                );
                if let Ok(disposition) = HeaderValue::from_str(&format!(
                    r#"attachment; filename="match-{match_id}-game-{game}.msc""#
                )) {
                    headers.insert(header::CONTENT_DISPOSITION, disposition);
                }
                (answer, true)
            }
            Err(error) => {
                warn!(target: "api", %error, match_id, game, "replay unreadable");
                (
                    problem(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "the server could not read the replay",
                    ),
                    false,
                )
            }
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// An error as problem details (RFC 9457): the status's title, what went
/// wrong, and a `code` to tell errors apart.
fn problem(status: StatusCode, code: &str, detail: &str) -> Response {
    let body = serde_json::json!({
        "type": "about:blank",
        "title": status.canonical_reason().unwrap_or("Error"),
        "status": status.as_u16(),
        "detail": detail,
        "code": code,
    });
    let mut answer = (status, body.to_string()).into_response();
    answer.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    no_store(answer)
}

/// 401 with the challenge of RFC 6750: `error` once a key came.
fn unauthorized(error: Option<&str>, code: &str, detail: &str) -> Response {
    let mut answer = problem(StatusCode::UNAUTHORIZED, code, detail);
    let challenge = match error {
        Some(error) => format!(r#"Bearer realm="{REALM}", error="{error}""#),
        None => format!(r#"Bearer realm="{REALM}""#),
    };
    if let Ok(challenge) = HeaderValue::from_str(&challenge) {
        answer
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, challenge);
    }
    answer
}

fn too_many(wait: Duration) -> Response {
    let mut answer = problem(
        StatusCode::TOO_MANY_REQUESTS,
        "rate_limited",
        &format!("a key asks {PER_MINUTE} times a minute at most"),
    );
    let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    answer
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(seconds.max(1)));
    answer
}

/// No seat for a download: the server's seats are taken (429, a while), or
/// an owner stopped the streams (503, longer).
fn no_seat(refused: NoSeat) -> Response {
    let (status, code, wait) = match refused {
        NoSeat::Paused => (StatusCode::SERVICE_UNAVAILABLE, "streams_stopped", 300u32),
        _ => (StatusCode::TOO_MANY_REQUESTS, "server_busy", 30),
    };
    let detail = match refused {
        NoSeat::Paused => "the server stopped its streams and downloads for a while",
        _ => "the server sends as many streams and downloads as it may: try again soon",
    };
    let mut answer = problem(status, code, detail);
    answer
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(wait));
    answer
}

fn no_replays() -> Response {
    problem(
        StatusCode::NOT_FOUND,
        "no_replays",
        "this server keeps no replays",
    )
}

fn database_failed(error: &sqlx::Error) -> Response {
    warn!(target: "api", %error, "database error");
    problem(
        StatusCode::INTERNAL_SERVER_ERROR,
        "server_error",
        "the database failed",
    )
}

fn no_store(mut answer: Response) -> Response {
    answer
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    answer
}

#[cfg(test)]
mod tests;
