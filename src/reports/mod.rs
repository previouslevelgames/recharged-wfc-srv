//! WFC match reports (docs/reports.md): Recharged builds report every series
//! they play online, ranked or with friends, which retail games never tell
//! the server. Both games of a match report, each from the address it is
//! logged in to GPCM from; the server pairs their sides into one match and
//! works its result out from the games both saw the same ([`store`],
//! [`outcome`]). They also tell what went wrong; with the error codes the
//! games showed ([`errors`]), the Monitoring page of `/admin` shows it.

pub(crate) mod coming;
pub(crate) mod dossiers;
pub(crate) mod errors;
mod live;
pub(crate) mod outcome;
pub(crate) mod record;
pub(crate) mod report;
mod store;

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{
        ConnectInfo, DefaultBodyLimit, Path, Query, Request, State,
        rejection::{BytesRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use time::format_description::well_known::Rfc3339;
use tracing::{debug, info, trace, warn};

use crate::{
    gpcm::Gpcm,
    profiles::ClientAddress,
    replays::{self, Header, KeepError, Kept, Replays},
    streams::{self, Holder, NoSeat, Refused, Seat, Sender, Streams, Watched},
};
use report::{Event, Report};
#[cfg(test)]
pub(crate) use store::record as record_report;
pub(crate) use store::{back, join_split, keep_settled, left, settle_idle, sides};

/// A report is a few hundred bytes.
const MAX_BODY: usize = 16 * 1024;

#[derive(Clone)]
struct ReportsState {
    pool: PgPool,
    /// Who is logged in where: the reports they may send.
    gpcm: Arc<Gpcm>,
    /// The errors each address sent lately.
    limits: Arc<errors::Limits>,
    /// Replays of ranked games with a top player, when kept.
    replays: Option<Arc<Replays>>,
    /// The games streaming as they are played, with replays.
    streams: Option<Arc<Streams>>,
    /// The Live page's list, as the database said it last.
    live: Arc<live::Cache>,
}

/// `POST /api/v1/wfc/reports`, `POST /api/v1/wfc/errors`,
/// `POST /api/v1/wfc/desyncs`, `GET /api/v1/wfc/forfeit` and, with
/// `replays`, `POST /api/v1/wfc/replays`, for any host name: the game sends
/// them to its server's address. They need the caller's address: serve them with
/// `into_make_service_with_connect_info::<SocketAddr>()`.
pub fn router(
    pool: PgPool,
    gpcm: Arc<Gpcm>,
    replays: Option<Arc<Replays>>,
    streams: Option<Arc<Streams>>,
) -> Router {
    let state = ReportsState {
        pool,
        gpcm,
        limits: Arc::default(),
        replays,
        streams,
        live: Arc::default(),
    };
    // A dossier is bigger than a report: its body is read only from where
    // some profile is logged in.
    let desyncs = Router::new()
        .route("/api/v1/wfc/desyncs", post(receive_dossier))
        .layer(DefaultBodyLimit::max(dossiers::MAX_BYTES))
        .route_layer(middleware::from_fn_with_state(state.clone(), from_a_login));
    let mut router = Router::new()
        .route("/api/v1/wfc/reports", post(receive))
        .route("/api/v1/wfc/errors", post(receive_error))
        .route("/api/v1/wfc/forfeit", get(forfeit))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .merge(desyncs);
    // Without replays the path is unknown: 404 tells the game not to send any.
    if state.replays.is_some() {
        router = router.merge(
            Router::new()
                .route("/api/v1/wfc/replays", post(receive_replay))
                .layer(DefaultBodyLimit::max(replays::MAX_BYTES))
                .route_layer(middleware::from_fn_with_state(state.clone(), from_a_login)),
        );
    }
    if state.streams.is_some() {
        // A game's stream is read as it comes (streams::MAX_GAME_BYTES at
        // most); a spectator needs a ticket, not a login.
        router = router
            .merge(
                Router::new()
                    .route("/api/v1/wfc/streams", post(receive_stream))
                    .route("/api/v1/wfc/streams/skips", post(receive_skip))
                    .route(
                        "/api/v1/wfc/streams/coming",
                        post(receive_coming).layer(DefaultBodyLimit::max(MAX_BODY)),
                    )
                    .route_layer(middleware::from_fn_with_state(state.clone(), from_a_login)),
            )
            .route("/api/v1/wfc/live", get(live_games))
            .route("/api/v1/wfc/streams/{match_id}", get(watch_stream))
            .route("/api/v1/wfc/streams/{match_id}/info", get(watch_info))
            .route("/api/v1/wfc/streams/sets/{set_id}", get(watch_set_stream))
            .route(
                "/api/v1/wfc/streams/sets/{set_id}/info",
                get(watch_set_info),
            )
            .route("/api/v1/wfc/replays/{match_id}/{game}", get(kept_replay));
    }
    router.with_state(state)
}

/// Before an upload's body is read: a request with no login's ticket, from no
/// login's address, is refused as one from another profile's would be,
/// without reading its bytes. The handler then checks the upload's own
/// profile.
async fn from_a_login(
    State(state): State<ReportsState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    let ticket =
        login_ticket(request.headers()).is_some_and(|ticket| state.gpcm.any_login_with(ticket));
    if !ticket && !state.gpcm.any_http_login_at(peer.ip()) {
        warn!(target: "reports", %peer, path = request.uri().path(), "upload from no login");
        return json_error(
            StatusCode::FORBIDDEN,
            "profile not logged in from this address",
        );
    }
    next.run(request).await
}

async fn receive(
    State(state): State<ReportsState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let body = match body {
        Ok(body) => body,
        Err(rejection) => return refuse(peer, &rejection.body_text()),
    };
    let text = String::from_utf8_lossy(&body);
    trace!(target: "raw::reports", %peer, body = %text, "report");
    let report = match Report::parse(&body) {
        Ok(report) => report,
        Err(problem) => {
            // Counted for a game logged in from here only: a stranger could
            // name any profile.
            if let Some(profile_id) = profile_id(&body)
                && from_login(&state.gpcm, profile_id, peer.ip(), &headers)
            {
                state
                    .count_refusal(profile_id, "invalid", &problem, peer)
                    .await;
            }
            return refuse(peer, &problem);
        }
    };

    // A profile id is easy to learn; the login's ticket and addresses are
    // not (Trust in docs/reports.md).
    let login = state.gpcm.login_addresses(report.profile_id);
    let ticket = login_ticket(&headers);
    let by_ticket =
        ticket.is_some_and(|ticket| state.gpcm.logged_in_with(report.profile_id, ticket));
    let by_address = login.is_some_and(|login| login.contains(peer.ip()));
    if by_ticket && !by_address {
        debug!(target: "reports", profile_id = report.profile_id, %peer, "report by its login ticket from another address");
    }
    if !by_ticket && !by_address {
        let logged_in_from = login.map(|login| login.to_string());
        let with_ticket = ticket.is_some();
        warn!(target: "reports", profile_id = report.profile_id, %peer, ?logged_in_from, with_ticket, "report from elsewhere");
        let problem = match (login, with_ticket) {
            (Some(login), false) => format!("logged in from {login}"),
            (Some(login), true) => format!("logged in from {login}, with another login ticket"),
            (None, _) => "not logged in".to_owned(),
        };
        state
            .count_refusal(report.profile_id, "elsewhere", &problem, peer)
            .await;
        return json_error(
            StatusCode::FORBIDDEN,
            "profile not logged in from this address",
        );
    }

    // The number its match has since its games told that it comes.
    let coming = state.streams.as_ref().map(|streams| &streams.coming);
    let number = coming.and_then(|coming| coming.number(&report));
    match store::record(&state.pool, &report, &text, number).await {
        Ok(recorded) => {
            let (match_id, side) = (recorded.match_id, recorded.side.as_str());
            if let (Some(coming), Some(number)) = (coming, number) {
                coming.started(number);
            }
            let (event, game) = (report.event.name(), report.event.game());
            if recorded.repeated {
                debug!(target: "reports", match_id, profile_id = report.profile_id, series = report.series, event, game, "report repeated");
            } else {
                info!(target: "reports", match_id, profile_id = report.profile_id, series = report.series, side, event, game, state = recorded.state, "report stored");
                if report.mode == "ranked"
                    && let Err(error) =
                        crate::profiles::mariostrikers::note_elo(&state.pool, match_id, side).await
                {
                    warn!(target: "reports", match_id, side, %error, "the side's ELO not kept");
                }
                if report.mode == "ranked" && recorded.state == "finished" {
                    crate::profiles::mariostrikers::ranked_finished();
                }
            }
            let mut answer = json!({ "match_id": match_id });
            if state.replay_wanted(&report, match_id).await {
                answer["replay"] = json!(true);
            }
            if state.stream_wanted(&report, match_id).await {
                answer["stream"] = json!(true);
            }
            Json(answer).into_response()
        }
        Err(error) => {
            warn!(target: "reports", %error, "database error");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the server's database failed",
            )
        }
    }
}

/// An error code a game showed its player.
async fn receive_error(
    State(state): State<ReportsState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let body = match body {
        Ok(body) => body,
        Err(rejection) => return refuse(peer, &rejection.body_text()),
    };
    trace!(target: "raw::reports", %peer, body = %String::from_utf8_lossy(&body), "error");
    let error = match errors::ClientError::parse(&body) {
        Ok(error) => error,
        Err(problem) => return refuse(peer, &problem),
    };
    if !state.limits.allow(peer.ip()) {
        debug!(target: "reports", %peer, code = error.code, "error dropped: too many");
        return json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "too many errors from this address",
        );
    }
    // Only a profile whose login sent the error is kept.
    let profile_id = error
        .profile_id
        .filter(|&id| from_login(&state.gpcm, id, peer.ip(), &headers));
    let address = peer.ip().to_string();
    match errors::store(&state.pool, &error, profile_id, &address).await {
        Ok(()) => {
            info!(target: "reports", code = error.code, phase = error.phase, ?profile_id, %peer, build = error.build, "error code reported");
            Json(json!({})).into_response()
        }
        Err(failure) => {
            warn!(target: "reports", error = %failure, "database error");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the server's database failed",
            )
        }
    }
}

/// A game's desync dossier (docs/reports.md, "Desync dossiers"). The game
/// deletes it on 200, 400, 413 and 422, and sends it again on 403, 429 and
/// 5xx: never 404, which tells it the server takes none.
async fn receive_dossier(
    State(state): State<ReportsState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let body = match body {
        Ok(body) => body,
        // 413 for one too big: the game gives it up.
        Err(rejection) => {
            warn!(target: "reports", %peer, problem = rejection.body_text(), "dossier refused");
            return json_error(rejection.status(), &rejection.body_text());
        }
    };
    trace!(target: "raw::reports", %peer, bytes = body.len(), "dossier");
    let dossier = match dossiers::Dossier::parse(&body) {
        Ok(dossier) => dossier,
        Err(problem) => return refuse(peer, &problem),
    };
    let profile_id = dossier.profile_id;
    if !from_login(&state.gpcm, profile_id, peer.ip(), &headers) {
        warn!(target: "reports", profile_id, %peer, "dossier from elsewhere");
        return json_error(
            StatusCode::FORBIDDEN,
            "profile not logged in from this address",
        );
    }

    let (series, game, frame) = (dossier.series, dossier.game, dossier.frame);
    let address = peer.ip().to_string();
    match dossiers::store(&state.pool, &dossier, &body, &address).await {
        Ok(dossiers::Stored::Kept { match_id, diverged }) => {
            let diverged = diverged.map(dossiers::Kind::as_str);
            info!(target: "reports", match_id, profile_id, series, game, frame, side = dossier.side.as_str(), build = dossier.build, ?diverged, "desync dossier stored");
            Json(json!({ "match_id": match_id })).into_response()
        }
        Ok(dossiers::Stored::NoSeries) => {
            debug!(target: "reports", profile_id, series, "dossier of no series");
            json_error(StatusCode::UNPROCESSABLE_ENTITY, "no such series")
        }
        Ok(dossiers::Stored::WrongSide) => {
            debug!(target: "reports", profile_id, series, "dossier of the other side");
            json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "the series was played on the other side",
            )
        }
        Ok(dossiers::Stored::TooMany(quota)) => {
            debug!(target: "reports", profile_id, %peer, ?quota, "dossier dropped: too many");
            json_error(StatusCode::TOO_MANY_REQUESTS, quota.as_str())
        }
        Err(failure) => {
            warn!(target: "reports", error = %failure, "database error");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the server's database failed",
            )
        }
    }
}

/// Which replay a game sends: the profile's series and its game.
#[derive(Deserialize)]
struct ReplayQuery {
    profile_id: i32,
    series: i64,
    game: i32,
}

/// A game's replay (docs/reports.md, "Replays"), sent after the server asked
/// for it in its answer to the game's report. The game deletes it on 200,
/// 400, 413 and 422, and sends it again on 403 and 5xx: never 404, which
/// tells it the server takes none.
async fn receive_replay(
    State(state): State<ReportsState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    query: Result<Query<ReplayQuery>, QueryRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let Ok(Query(ReplayQuery {
        profile_id,
        series,
        game,
    })) = query
    else {
        warn!(target: "replays", %peer, "replay without its game");
        return json_error(
            StatusCode::BAD_REQUEST,
            "profile_id, series and game: the replay's game",
        );
    };
    let body = match body {
        Ok(body) => body,
        // 413 for one too big: the game gives it up.
        Err(rejection) => {
            warn!(target: "replays", %peer, profile_id, problem = rejection.body_text(), "replay refused");
            return json_error(rejection.status(), &rejection.body_text());
        }
    };
    let Some(replays) = state.replays.as_ref() else {
        return json_error(StatusCode::NOT_FOUND, "no replays here");
    };
    if !from_login(&state.gpcm, profile_id, peer.ip(), &headers) {
        warn!(target: "replays", profile_id, %peer, "replay from elsewhere");
        return json_error(
            StatusCode::FORBIDDEN,
            "profile not logged in from this address",
        );
    }
    let header = match Header::parse(&body) {
        Ok(header) => header,
        Err(problem) => {
            warn!(target: "replays", %peer, profile_id, series, game, problem, "replay refused");
            return json_error(StatusCode::BAD_REQUEST, problem);
        }
    };
    match replays
        .keep(&state.pool, profile_id, series, game, &header, body)
        .await
    {
        Ok(Kept::First { match_id, .. } | Kept::Before { match_id }) => {
            Json(json!({ "match_id": match_id })).into_response()
        }
        Ok(Kept::NoSeries) => {
            debug!(target: "replays", profile_id, series, "replay of no series");
            json_error(StatusCode::UNPROCESSABLE_ENTITY, "no such series")
        }
        Ok(Kept::NotAsked { match_id }) => {
            debug!(target: "replays", match_id, profile_id, game, "replay not asked for");
            json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "the server did not ask for this game's replay",
            )
        }
        Err(failure) => {
            warn!(target: "replays", profile_id, series, game, error = %failure, "replay not kept");
            let message = match failure {
                KeepError::Database(_) => "the server's database failed",
                KeepError::Io(_) => "the server could not write the replay",
            };
            json_error(StatusCode::INTERNAL_SERVER_ERROR, message)
        }
    }
}

/// Which game a stream is of, and where its bytes start.
#[derive(Deserialize)]
struct StreamQuery {
    profile_id: i32,
    series: i64,
    game: i32,
    #[serde(default)]
    offset: u64,
}

/// A game's live stream (docs/reports.md, "Live streams"): the bytes of its
/// replay stream as the game's steps become final, in one request that lasts
/// the game, its body ending when the game's recording does. A request that
/// starts past what the server has is answered 409 with the bytes it has.
async fn receive_stream(
    State(state): State<ReportsState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    query: Result<Query<StreamQuery>, QueryRejection>,
    body: Body,
) -> Response {
    let Ok(Query(StreamQuery {
        profile_id,
        series,
        game,
        offset,
    })) = query
    else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "profile_id, series and game: the stream's game",
        );
    };
    let Some(streams) = &state.streams else {
        return json_error(StatusCode::NOT_FOUND, "no streams here");
    };
    let match_id = match streamed_game(&state, peer, &headers, profile_id, series, game).await {
        Ok(match_id) => match_id,
        Err(refused) => return refused,
    };
    debug!(target: "streams", match_id, game, profile_id, offset, "stream begins");
    let mut sender = Sender::new(profile_id, offset as usize);
    let mut chunks = body.into_data_stream();
    while let Some(chunk) = futures_util::StreamExt::next(&mut chunks).await {
        let Ok(chunk) = chunk else {
            // The game left without ending its stream: what came stays.
            debug!(target: "streams", match_id, game, profile_id, bytes = sender.at(), "stream broke off");
            return StatusCode::BAD_REQUEST.into_response();
        };
        match streams.send(match_id, game, &mut sender, &chunk) {
            Ok(()) => {}
            Err(Refused::Gap(have)) => {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({ "error": "the stream starts past what the server has", "have": have })),
                )
                    .into_response();
            }
            Err(Refused::TooBig) => {
                warn!(target: "streams", match_id, game, profile_id, "stream too big");
                return json_error(StatusCode::PAYLOAD_TOO_LARGE, "the stream is too big");
            }
        }
    }
    streams.end(match_id, game);
    let bytes = sender.at();
    info!(target: "streams", match_id, game, profile_id, bytes, "stream complete");
    Json(json!({ "match_id": match_id, "bytes": bytes })).into_response()
}

/// The match of a game a side streams, from what it says (`profile_id`,
/// `series`, `game`) and where it says it from: the checks of a stream and of
/// its skips. Otherwise the answer that refuses it.
async fn streamed_game(
    state: &ReportsState,
    peer: SocketAddr,
    headers: &HeaderMap,
    profile_id: i32,
    series: i64,
    game: i32,
) -> Result<i64, Response> {
    let Some(replays) = &state.replays else {
        return Err(json_error(StatusCode::NOT_FOUND, "no streams here"));
    };
    if !(1..=9).contains(&game) {
        return Err(json_error(StatusCode::BAD_REQUEST, "game: 1 to 9"));
    }
    if !from_login(&state.gpcm, profile_id, peer.ip(), headers) {
        warn!(target: "streams", profile_id, %peer, "stream from elsewhere");
        return Err(json_error(
            StatusCode::FORBIDDEN,
            "profile not logged in from this address",
        ));
    }
    match replays
        .streamed_match(&state.pool, profile_id, series)
        .await
    {
        Ok(Some(match_id)) => Ok(match_id),
        Ok(None) => {
            // A match streams from before its start on.
            let coming = state.streams.as_ref().map(|streams| &streams.coming);
            if let Some(match_id) = coming.and_then(|coming| coming.of(profile_id, series)) {
                return Ok(match_id);
            }
            debug!(target: "streams", profile_id, series, "stream of no streamed series");
            Err(json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "the server takes no stream of this series",
            ))
        }
        Err(error) => {
            warn!(target: "streams", %error, "database error");
            Err(json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the server's database failed",
            ))
        }
    }
}

/// A side's word that its series is about to be played, or is not after all
/// (docs/reports.md, "Coming matches"). The answer is its start's: the
/// match's number and whether its games stream; without `stream` the server
/// has not noted it.
async fn receive_coming(
    State(state): State<ReportsState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let body = match body {
        Ok(body) => body,
        Err(rejection) => return refuse(peer, &rejection.body_text()),
    };
    let (report, phase) = match Report::parse_coming(&body) {
        Ok(parsed) => parsed,
        Err(problem) => return refuse(peer, &problem),
    };
    let (profile_id, series) = (report.profile_id, report.series);
    let (Some(replays), Some(streams)) = (&state.replays, &state.streams) else {
        return json_error(StatusCode::NOT_FOUND, "no streams here");
    };
    if !from_login(&state.gpcm, profile_id, peer.ip(), &headers) {
        warn!(target: "streams", profile_id, %peer, "coming match from elsewhere");
        return json_error(
            StatusCode::FORBIDDEN,
            "profile not logged in from this address",
        );
    }
    let Some(phase) = phase else {
        if let Some(match_id) = streams.coming.gone(profile_id, series) {
            info!(target: "streams", match_id, profile_id, series, "the match does not come");
            streams.end(match_id, 1);
        }
        return Json(json!({})).into_response();
    };
    let noted = async {
        let ranked = report.mode == "ranked";
        if !report.replays
            || !replays
                .stream_comes(&state.pool, profile_id, ranked)
                .await?
        {
            return Ok(None);
        }
        streams
            .coming
            .say(&state.pool, &report, phase)
            .await
            .map(Some)
    };
    match noted.await {
        Ok(Some(match_id)) => {
            let phase = phase.as_str();
            info!(target: "streams", match_id, profile_id, series, phase, "a match comes");
            Json(json!({ "match_id": match_id, "stream": true })).into_response()
        }
        Ok(None) => Json(json!({})).into_response(),
        Err(error) => {
            warn!(target: "streams", %error, "database error");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the server's database failed",
            )
        }
    }
}

/// A part of a cutscene a side skipped in a game it streams, and when.
#[derive(Deserialize)]
struct SkipQuery {
    profile_id: i32,
    series: i64,
    game: i32,
    section: u16,
    #[serde(default)]
    after: u16,
}

/// A side skipped a part of a cutscene of a game it streams (docs/reports.md,
/// "Live streams"): the game's spectators skip it too. Each part counts once.
async fn receive_skip(
    State(state): State<ReportsState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    query: Result<Query<SkipQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(SkipQuery {
        profile_id,
        series,
        game,
        section,
        after,
    })) = query
    else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "profile_id, series, game and section: the part skipped",
        );
    };
    let Some(streams) = &state.streams else {
        return json_error(StatusCode::NOT_FOUND, "no streams here");
    };
    let match_id = match streamed_game(&state, peer, &headers, profile_id, series, game).await {
        Ok(match_id) => match_id,
        Err(refused) => return refused,
    };
    if streams.skip(match_id, game, section, after) {
        debug!(target: "streams", match_id, game, profile_id, section, after, "cutscene part skipped");
    }
    StatusCode::NO_CONTENT.into_response()
}

/// Where a spectator who lost the connection was: `from`, the game it had
/// last (`<game>` of a match, `<match>.<game>` of a tournament set).
#[derive(Deserialize)]
struct WatchQuery {
    from: Option<String>,
}

impl WatchQuery {
    fn game(&self) -> Option<i32> {
        self.from.as_deref()?.parse().ok().filter(|&game| game >= 1)
    }

    fn set_game(&self) -> Option<(i64, i32)> {
        let (match_id, game) = self.from.as_deref()?.split_once('.')?;
        Some((
            match_id.parse().ok()?,
            game.parse().ok().filter(|&game| game >= 1)?,
        ))
    }
}

/// A match as it is played, for a spectator (docs/reports.md, "Live
/// streams"): frames of its games' streams, one game after another. The
/// ticket the Matches page of `/admin` handed out comes as `Authorization:
/// Bearer`, out of the request logs.
async fn watch_stream(
    State(state): State<ReportsState>,
    Path(match_id): Path<i64>,
    query: Result<Query<WatchQuery>, QueryRejection>,
    ClientAddress(address): ClientAddress,
    headers: axum::http::HeaderMap,
) -> Response {
    let Some(streams) = &state.streams else {
        return json_error(StatusCode::NOT_FOUND, "no streams here");
    };
    let holder = match match_ticket(streams, &headers, match_id) {
        Ok(holder) => holder,
        Err(refused) => return *refused,
    };
    let seat = match take_seat(streams, holder, Watched::Match(match_id), address) {
        Ok(seat) => seat,
        Err(refused) => return *refused,
    };
    let from = query.ok().and_then(|Query(query)| query.game());
    info!(target: "streams", match_id, ?from, ?holder, "spectator joins");
    let frames = streams
        .clone()
        .watch(match_id, state.pool.clone(), from, holder);
    stream_response(frames, seat)
}

/// What a launcher's Live page can show.
#[derive(Deserialize)]
struct LiveQuery {
    /// `1`: matches whose stream has not begun too: its Recharged waits.
    #[serde(default)]
    coming: Option<String>,
}

/// The live games anyone may watch, for the launcher's Live page
/// (docs/reports.md, "Live games").
async fn live_games(
    State(state): State<ReportsState>,
    query: Result<Query<LiveQuery>, QueryRejection>,
) -> Response {
    let coming = query.is_ok_and(|Query(query)| query.coming.as_deref() == Some("1"));
    let Some(streams) = &state.streams else {
        return json_error(StatusCode::NOT_FOUND, "no streams here");
    };
    match live::list(&state.pool, streams, &state.live, coming).await {
        Ok(list) => (
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(list),
        )
            .into_response(),
        Err(error) => {
            warn!(target: "streams", %error, "database error");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the server's database failed",
            )
        }
    }
}

/// A seat of `watched` for `holder` at `address` (docs/reports.md,
/// "Streams"): anyone's within the owner's limits, an admin's always. The
/// refusal's answer when there is none: 429, which Recharged shows and does
/// not try again.
pub(crate) fn take_seat(
    streams: &Arc<Streams>,
    holder: Holder,
    watched: Watched,
    address: IpAddr,
) -> Result<Seat, Box<Response>> {
    streams
        .seats
        .take(watched, holder, address)
        .map_err(|refused| {
            info!(target: "streams", ?watched, ?refused, "spectator without a seat");
            let mut response = json_error(StatusCode::TOO_MANY_REQUESTS, &refused.message());
            if refused == NoSeat::TooOften {
                response.headers_mut().insert(
                    axum::http::header::RETRY_AFTER,
                    axum::http::HeaderValue::from(60),
                );
            }
            Box::new(response)
        })
}

/// A spectator's stream of `frames`, which holds `seat` while it runs and
/// ends, cleanly, when another connection of the address takes the seat over
/// or an owner ends it (Recharged does not come back then).
fn stream_response(
    frames: impl futures_util::Stream<Item = Result<Bytes, std::convert::Infallible>> + Send + 'static,
    seat: Seat,
) -> Response {
    use futures_util::StreamExt;
    let ended = seat.ended();
    let body = Body::from_stream(frames.take_until(ended).map(move |frame| {
        let _held = &seat;
        frame
    }));
    (
        [
            (axum::http::header::CONTENT_TYPE, "application/octet-stream"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

/// A kept replay's file, sent as the meter counts it and, for anyone, at the
/// catch-up speed ([`Streams::send_replay`]); `seat` is held until it went.
/// Its length is known: Recharged and the public API's clients see it.
pub(crate) fn replay_response(
    streams: &Arc<Streams>,
    bytes: Bytes,
    seat: Seat,
    holder: Holder,
) -> Response {
    let length = bytes.len();
    let body = Body::from_stream(streams.clone().send_replay(bytes, seat, holder));
    (
        [
            (
                axum::http::header::CONTENT_TYPE,
                "application/octet-stream".to_owned(),
            ),
            (axum::http::header::CACHE_CONTROL, "no-store".to_owned()),
            (axum::http::header::CONTENT_LENGTH, length.to_string()),
        ],
        body,
    )
        .into_response()
}

/// What a spectator shows over a match it watches (docs/reports.md,
/// "Watching"): its players by name and flag, how many games it has and the
/// goals of those played. With a ticket of the match, as its stream.
async fn watch_info(
    State(state): State<ReportsState>,
    Path(match_id): Path<i64>,
    headers: axum::http::HeaderMap,
) -> Response {
    let Some(streams) = &state.streams else {
        return json_error(StatusCode::NOT_FOUND, "no streams here");
    };
    if let Err(refused) = match_ticket(streams, &headers, match_id) {
        return *refused;
    }
    match info(streams, &state.pool, Watched::Match(match_id)).await {
        Ok(Some(info)) => (
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(info),
        )
            .into_response(),
        Ok(None) => json_error(StatusCode::NOT_FOUND, "no such match"),
        Err(error) => {
            warn!(target: "streams", %error, match_id, "database error");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the server's database failed",
            )
        }
    }
}

/// What a match's or set's spectators are shown over it (`/info`); none for
/// no such match or set (nor a replay). Every spectator asks, at least every
/// half minute: the database tells them all at most every few seconds.
pub(crate) async fn info(
    streams: &Streams,
    pool: &PgPool,
    watched: Watched,
) -> Result<streams::Info, sqlx::Error> {
    streams
        .infos
        .get(watched, || async {
            Ok(match watched {
                Watched::Match(match_id) => match streams.coming.get(match_id) {
                    Some(coming) => {
                        let playing = coming.playing(pool).await?;
                        Some(crate::admin::Spectated::coming(playing, coming.miis))
                    }
                    None => crate::admin::spectated(pool, match_id).await?,
                }
                .map(|spectated| Arc::new(json!(spectated))),
                Watched::Set(set_id) => crate::profiles::tournaments::watched::view(pool, set_id)
                    .await?
                    .map(|view| Arc::new(json!(view))),
                Watched::Replay(..) => None,
            })
        })
        .await
}

/// A tournament set as it is played, for a spectator (docs/tournaments.md,
/// "Watching a set"): its players' games one after the other, as frames of
/// a match's stream, until the set is over. The ticket the Tournaments page
/// of `/admin` handed out comes as `Authorization: Bearer`.
async fn watch_set_stream(
    State(state): State<ReportsState>,
    Path(set_id): Path<i64>,
    query: Result<Query<WatchQuery>, QueryRejection>,
    ClientAddress(address): ClientAddress,
    headers: axum::http::HeaderMap,
) -> Response {
    let Some(streams) = &state.streams else {
        return json_error(StatusCode::NOT_FOUND, "no streams here");
    };
    let holder = match set_ticket(streams, &headers, set_id) {
        Ok(holder) => holder,
        Err(refused) => return *refused,
    };
    let seat = match take_seat(streams, holder, Watched::Set(set_id), address) {
        Ok(seat) => seat,
        Err(refused) => return *refused,
    };
    let from = query.ok().and_then(|Query(query)| query.set_game());
    info!(target: "streams", set_id, ?from, ?holder, "spectator joins a tournament set");
    let frames = streams.clone().watch_set(
        set_id,
        state.pool.clone(),
        state.replays.clone(),
        from,
        holder,
    );
    stream_response(frames, seat)
}

/// What a spectator shows over a tournament set (docs/tournaments.md,
/// "Watching a set"): its players, its best of and the games it counted.
async fn watch_set_info(
    State(state): State<ReportsState>,
    Path(set_id): Path<i64>,
    headers: axum::http::HeaderMap,
) -> Response {
    let Some(streams) = &state.streams else {
        return json_error(StatusCode::NOT_FOUND, "no streams here");
    };
    if let Err(refused) = set_ticket(streams, &headers, set_id) {
        return *refused;
    }
    match info(streams, &state.pool, Watched::Set(set_id)).await {
        Ok(Some(view)) => (
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(view),
        )
            .into_response(),
        Ok(None) => json_error(StatusCode::NOT_FOUND, "no such set"),
        Err(error) => {
            warn!(target: "streams", %error, set_id, "database error");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the server's database failed",
            )
        }
    }
}

/// The answer that refuses a request without a watch ticket of `match_id`
/// from the Matches page of `/admin` (`Authorization: Bearer`, out of the
/// request logs); none for one with it.
fn refuse_ticket(
    streams: &Streams,
    headers: &axum::http::HeaderMap,
    match_id: i64,
) -> Option<Response> {
    refuse_unless(headers, "match", |ticket| {
        streams.ticket_valid(ticket, match_id, streams::now())
    })
}

/// Who holds the ticket of a request to watch `match_id`: one of the
/// dashboard's Matches page or of the launcher's Live page; else the answer
/// that refuses it.
fn match_ticket(
    streams: &Streams,
    headers: &axum::http::HeaderMap,
    match_id: i64,
) -> Result<Holder, Box<Response>> {
    let now = streams::now();
    holder_of(headers, "match", |ticket| {
        if streams.ticket_valid(ticket, match_id, now) {
            Some(Holder::Admin)
        } else {
            streams
                .public_ticket_valid(ticket, match_id, now)
                .then_some(Holder::Public)
        }
    })
}

/// The same for a tournament set's ticket, from the Tournaments page or the
/// Live page.
fn set_ticket(
    streams: &Streams,
    headers: &axum::http::HeaderMap,
    set_id: i64,
) -> Result<Holder, Box<Response>> {
    let now = streams::now();
    holder_of(headers, "set", |ticket| {
        if streams.set_ticket_valid(ticket, set_id, now) {
            Some(Holder::Admin)
        } else {
            streams
                .public_set_ticket_valid(ticket, set_id, now)
                .then_some(Holder::Public)
        }
    })
}

fn refuse_unless(
    headers: &axum::http::HeaderMap,
    what: &str,
    valid: impl Fn(&str) -> bool,
) -> Option<Response> {
    holder_of(headers, what, |ticket| {
        valid(ticket).then_some(Holder::Admin)
    })
    .err()
    .map(|refused| *refused)
}

fn holder_of(
    headers: &axum::http::HeaderMap,
    what: &str,
    holder: impl Fn(&str) -> Option<Holder>,
) -> Result<Holder, Box<Response>> {
    let Some(ticket) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    else {
        return Err(Box::new(json_error(
            StatusCode::UNAUTHORIZED,
            "a ticket from the dashboard or the launcher's Live page",
        )));
    };
    holder(ticket.trim()).ok_or_else(|| {
        Box::new(json_error(
            StatusCode::FORBIDDEN,
            &format!("the ticket does not let you watch this {what}"),
        ))
    })
}

/// A game's kept replay for a spectator (docs/reports.md, "Watching"): the
/// file as the game sent it, with a ticket of its match; `X-Next-Game` names
/// the match's next game whose replay the server keeps.
async fn kept_replay(
    State(state): State<ReportsState>,
    Path((match_id, game)): Path<(i64, i32)>,
    ClientAddress(address): ClientAddress,
    headers: axum::http::HeaderMap,
) -> Response {
    let (Some(replays), Some(streams)) = (&state.replays, &state.streams) else {
        return json_error(StatusCode::NOT_FOUND, "no replays here");
    };
    if let Some(refused) = refuse_ticket(streams, &headers, match_id) {
        return refused;
    }
    // An admin's ticket: a seat that is counted, never refused.
    let seat = match take_seat(
        streams,
        Holder::Admin,
        Watched::Replay(match_id, game),
        address,
    ) {
        Ok(seat) => seat,
        Err(refused) => return *refused,
    };
    match replays.kept(&state.pool, match_id, game).await {
        Ok(Some(kept)) => {
            info!(target: "replays", match_id, game, "replay watched");
            let mut response = replay_response(streams, kept.bytes.into(), seat, Holder::Admin);
            if let Some(next) = kept.next {
                response
                    .headers_mut()
                    .insert("x-next-game", axum::http::HeaderValue::from(next));
            }
            response
        }
        Ok(None) => json_error(
            StatusCode::NOT_FOUND,
            "the server keeps no replay of this game",
        ),
        Err(error) => {
            warn!(target: "replays", ?error, match_id, game, "replay unreadable");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the server could not read the replay",
            )
        }
    }
}

#[derive(Deserialize)]
struct ForfeitQuery {
    profile_id: i32,
}

/// The game whose match broke off asks whether its opponent forfeited it
/// (docs/reports.md, "Forfeit"): the latest forfeit against `profile_id`
/// in the last 3 minutes, `{"forfeit": {"by": "<Mii>", "at": "<RFC 3339>"}}`,
/// else `{"forfeit": null}`. Only from the profile's login, as a report.
async fn forfeit(
    State(state): State<ReportsState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    query: Result<Query<ForfeitQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(ForfeitQuery { profile_id })) = query else {
        debug!(target: "reports", %peer, "forfeit asked without a profile");
        return json_error(StatusCode::BAD_REQUEST, "profile_id: a WFC profile");
    };
    if !from_login(&state.gpcm, profile_id, peer.ip(), &headers) {
        debug!(target: "reports", profile_id, %peer, "forfeit asked from elsewhere");
        return json_error(
            StatusCode::FORBIDDEN,
            "profile not logged in from this address",
        );
    }
    match store::forfeit_against(&state.pool, profile_id).await {
        Ok(found) => {
            let forfeit = found.map(|(by, at)| {
                json!({
                    "by": by,
                    "at": at.format(&Rfc3339).expect("a date formats"),
                })
            });
            debug!(target: "reports", profile_id, ?forfeit, "forfeit asked");
            Json(json!({ "forfeit": forfeit })).into_response()
        }
        Err(error) => {
            warn!(target: "reports", %error, "database error");
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the server's database failed",
            )
        }
    }
}

impl ReportsState {
    /// Whether the server asks for the replay of the game `report` tells of
    /// (in `match_id`): only of a game that can send one, while replays are
    /// kept ([`Replays::wanted`]). A database error asks for none.
    async fn replay_wanted(&self, report: &Report, match_id: i64) -> bool {
        let (Some(replays), Event::Game(game)) = (&self.replays, &report.event) else {
            return false;
        };
        if !report.replays {
            return false;
        }
        let ranked = report.mode == "ranked";
        let normally = game.ending == "normal";
        match replays
            .wanted(&self.pool, match_id, game.number, ranked, normally)
            .await
        {
            Ok(wanted) => wanted,
            Err(error) => {
                warn!(target: "replays", %error, "database error");
                false
            }
        }
    }

    /// Whether the series a start report opens streams its games as they are
    /// played: only from a game that can, while replays are kept
    /// ([`Replays::streamed`]). A database error streams none.
    async fn stream_wanted(&self, report: &Report, match_id: i64) -> bool {
        let (Some(replays), Some(_), Event::Start) = (&self.replays, &self.streams, &report.event)
        else {
            return false;
        };
        if !report.replays {
            return false;
        }
        match replays
            .streamed(
                &self.pool,
                match_id,
                report.profile_id,
                report.mode == "ranked",
            )
            .await
        {
            Ok(streamed) => streamed,
            Err(error) => {
                warn!(target: "streams", %error, "database error");
                false
            }
        }
    }

    /// Keeps a refusal for the Monitoring page; the log has it anyway.
    async fn count_refusal(&self, profile_id: i32, kind: &str, problem: &str, peer: SocketAddr) {
        let address = peer.ip().to_string();
        if let Err(error) = store::refused(&self.pool, profile_id, kind, problem, &address).await {
            warn!(target: "reports", %error, "database error");
        }
    }
}

/// The header a Recharged game proves its WFC login with: the login ticket
/// (`lt`) GPCM gave that login (Trust in docs/reports.md).
pub const LOGIN_TICKET_HEADER: &str = "x-login-ticket";

/// The login ticket a request carries, if it carries one.
fn login_ticket(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(LOGIN_TICKET_HEADER)?
        .to_str()
        .ok()
        .map(str::trim)
        .filter(|ticket| !ticket.is_empty())
}

/// Whether a request from `address` with `headers` is `profile_id`'s login's
/// own: it carries that login's ticket, from any address, or else it comes
/// from one of the login's addresses (games that send no ticket).
fn from_login(gpcm: &Gpcm, profile_id: i32, address: IpAddr, headers: &HeaderMap) -> bool {
    login_ticket(headers).is_some_and(|ticket| gpcm.logged_in_with(profile_id, ticket))
        || logged_in_at(gpcm, profile_id, address)
}

/// Whether `profile_id` is logged in and `address` is one of its login's.
fn logged_in_at(gpcm: &Gpcm, profile_id: i32, address: IpAddr) -> bool {
    gpcm.login_addresses(profile_id)
        .is_some_and(|login| login.contains(address))
}

/// The profile a body that is not a report names, if it names one.
fn profile_id(body: &[u8]) -> Option<i32> {
    let body: serde_json::Value = serde_json::from_slice(body).ok()?;
    i32::try_from(body.get("profile_id")?.as_i64()?).ok()
}

fn refuse(peer: SocketAddr, problem: &str) -> Response {
    warn!(target: "reports", %peer, problem, "report refused");
    json_error(StatusCode::BAD_REQUEST, problem)
}

fn json_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

#[cfg(test)]
mod tests {
    use std::{net::IpAddr, path::Path};

    use axum::{
        body::Body,
        extract::connect_info::MockConnectInfo,
        http::{Request, header},
    };
    use serde_json::Value;
    use tower::ServiceExt;

    use super::*;
    use crate::{
        accounts,
        replays::Games,
        reports::{
            dossiers::tests::{FP, dossier, losses, machine_input, step},
            report::{Side, tests::start},
        },
    };

    const ANOSCH_HOME: [u8; 4] = [203, 0, 113, 4];
    const SAM_HOME: [u8; 4] = [198, 51, 100, 7];

    struct Server {
        pool: PgPool,
        gpcm: Arc<Gpcm>,
        replays: Option<Arc<Replays>>,
        streams: Option<Arc<Streams>>,
    }

    impl Server {
        fn new(pool: PgPool) -> Self {
            let gpcm = Gpcm::new(pool.clone(), Arc::default(), Arc::default());
            Self {
                pool,
                gpcm: Arc::new(gpcm),
                replays: None,
                streams: None,
            }
        }

        /// A profile of a console of its own, logged in to GPCM from `address`.
        async fn log_in(&self, user_id: i64, mii: &str, address: [u8; 4]) -> i32 {
            accounts::log_in(&self.pool, user_id).await.unwrap();
            let profile =
                accounts::profile_login(&self.pool, user_id, "R4QEaaaaaaa", Some(mii), "x")
                    .await
                    .unwrap();
            self.gpcm
                .fake_login(profile.profile_id, IpAddr::from(address));
            profile.profile_id
        }

        /// POSTs `body` to the reports from `address`, to the server's bare
        /// IP as the game does. The status and the JSON answered.
        async fn post(&self, address: [u8; 4], body: impl Into<Body>) -> (StatusCode, Value) {
            self.post_to("/api/v1/wfc/reports", address, body).await
        }

        async fn post_to(
            &self,
            path: &str,
            address: [u8; 4],
            body: impl Into<Body>,
        ) -> (StatusCode, Value) {
            self.post_with(path, address, None, body).await
        }

        /// [`Self::post_to`] with the login ticket `ticket` in its header, as
        /// Recharged games send it.
        async fn post_with(
            &self,
            path: &str,
            address: [u8; 4],
            ticket: Option<&str>,
            body: impl Into<Body>,
        ) -> (StatusCode, Value) {
            let app = router(
                self.pool.clone(),
                self.gpcm.clone(),
                self.replays.clone(),
                self.streams.clone(),
            )
            .layer(MockConnectInfo(SocketAddr::from((address, 51000))));
            let mut request = Request::post(path)
                .header(header::HOST, "2.31.48.136")
                .header(header::CONTENT_TYPE, "application/json");
            if let Some(ticket) = ticket {
                request = request.header(LOGIN_TICKET_HEADER, ticket);
            }
            let request = request.body(body.into()).unwrap();
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            // No body (204): null.
            let value = if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes).unwrap()
            };
            (status, value)
        }

        async fn report(&self, address: [u8; 4], body: &Value) -> (StatusCode, Value) {
            self.post(address, body.to_string()).await
        }

        /// GETs `path` from `address`, as the game asks.
        async fn get(&self, path: &str, address: [u8; 4]) -> (StatusCode, Value) {
            let app = router(
                self.pool.clone(),
                self.gpcm.clone(),
                self.replays.clone(),
                self.streams.clone(),
            )
            .layer(MockConnectInfo(SocketAddr::from((address, 51000))));
            let request = Request::get(path)
                .header(header::HOST, "2.31.48.136")
                .body(Body::empty())
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            (status, serde_json::from_slice(&bytes).unwrap())
        }

        /// Keeps the replays of `games` in a folder of its own.
        fn with_replays(mut self, games: replays::Games, dir: &Path) -> Self {
            self.replays = Some(Arc::new(Replays::new(replays::Config {
                games,
                dir: dir.to_owned(),
            })));
            self.streams = Some(Arc::default());
            self
        }

        /// Sends `replay` as `profile_id`'s replay of `game` of `series`.
        async fn replay(
            &self,
            address: [u8; 4],
            profile_id: i32,
            series: i64,
            game: i32,
            replay: Vec<u8>,
        ) -> (StatusCode, Value) {
            let path =
                format!("/api/v1/wfc/replays?profile_id={profile_id}&series={series}&game={game}");
            self.post_to(&path, address, replay).await
        }

        /// Sends `bytes` as `profile_id`'s stream of `game` of `series` from
        /// `offset` on, ending it.
        async fn stream(
            &self,
            address: [u8; 4],
            profile_id: i32,
            series: i64,
            game: i32,
            offset: usize,
            bytes: &[u8],
        ) -> (StatusCode, Value) {
            let path = format!(
                "/api/v1/wfc/streams?profile_id={profile_id}&series={series}&game={game}&offset={offset}"
            );
            self.post_to(&path, address, bytes.to_vec()).await
        }

        /// `profile_id` skipped part `section` of a cutscene of `game` of
        /// `series`, `after` hundredths of a second into it.
        async fn skip(
            &self,
            address: [u8; 4],
            profile_id: i32,
            series: i64,
            game: i32,
            section: u16,
            after: u16,
        ) -> StatusCode {
            let path = format!(
                "/api/v1/wfc/streams/skips?profile_id={profile_id}&series={series}&game={game}&section={section}&after={after}"
            );
            self.post_to(&path, address, Vec::new()).await.0
        }

        /// The kept replay of `game` of `match_id`, as a spectator asks with
        /// `ticket`: the status, the headers and the body.
        async fn kept(
            &self,
            match_id: i64,
            game: i32,
            ticket: Option<&str>,
        ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
            let app = router(
                self.pool.clone(),
                self.gpcm.clone(),
                self.replays.clone(),
                self.streams.clone(),
            )
            .layer(MockConnectInfo(SocketAddr::from(([192, 0, 2, 1], 51000))));
            let mut request = Request::get(format!("/api/v1/wfc/replays/{match_id}/{game}"));
            if let Some(ticket) = ticket {
                request = request.header(header::AUTHORIZATION, format!("Bearer {ticket}"));
            }
            let response = app
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let (status, headers) = (response.status(), response.headers().clone());
            let body = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            (status, headers, body.to_vec())
        }

        /// A spectator's stream of `match_id` with `ticket`: the status, and
        /// the body to read frames from.
        async fn watch(&self, match_id: i64, ticket: &str) -> (StatusCode, Body) {
            let app = router(
                self.pool.clone(),
                self.gpcm.clone(),
                self.replays.clone(),
                self.streams.clone(),
            )
            .layer(MockConnectInfo(SocketAddr::from(([192, 0, 2, 1], 51000))));
            let request = Request::get(format!("/api/v1/wfc/streams/{match_id}"))
                .header(header::AUTHORIZATION, format!("Bearer {ticket}"))
                .body(Body::empty())
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            (response.status(), response.into_body())
        }

        /// What a spectator of `match_id` with `ticket` shows over it.
        async fn watch_info(&self, match_id: i64, ticket: Option<&str>) -> (StatusCode, Value) {
            let app = router(
                self.pool.clone(),
                self.gpcm.clone(),
                self.replays.clone(),
                self.streams.clone(),
            )
            .layer(MockConnectInfo(SocketAddr::from(([192, 0, 2, 1], 51000))));
            let mut request = Request::get(format!("/api/v1/wfc/streams/{match_id}/info"));
            if let Some(ticket) = ticket {
                request = request.header(header::AUTHORIZATION, format!("Bearer {ticket}"));
            }
            let response = app
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            (status, serde_json::from_slice(&bytes).unwrap())
        }

        /// The latest forfeit against `profile_id`, as its game asks.
        async fn forfeit(&self, address: [u8; 4], profile_id: i32) -> (StatusCode, Value) {
            self.get(
                &format!("/api/v1/wfc/forfeit?profile_id={profile_id}"),
                address,
            )
            .await
        }
    }

    fn as_sam(profile_id: i32) -> Value {
        let mut body = start();
        body["profile_id"] = json!(profile_id);
        body["series"] = json!(1_792_000_002);
        body["side"] = json!("away");
        body["mii"] = json!("Sam");
        body["opponent_mii"] = json!("Anosch");
        body
    }

    fn game(mut body: Value, number: i32, home: i32, away: i32) -> Value {
        body["event"] = json!("game");
        body["game"] = json!({
            "number": number, "score": {"home": home, "away": away},
            "captains": {"home": "mario", "away": "bowser"},
            "stadium": "unknown", "ending": "normal", "seconds": 180,
        });
        body
    }

    #[sqlx::test]
    async fn refusals_are_kept_for_the_monitoring(pool: PgPool) {
        let server = Server::new(pool.clone());
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let mut body = start();
        body["profile_id"] = json!(anosch);
        assert_eq!(
            server.report(SAM_HOME, &body).await.0,
            StatusCode::FORBIDDEN
        );
        body["mode"] = json!("casual");
        assert_eq!(
            server.report(ANOSCH_HOME, &body).await.0,
            StatusCode::BAD_REQUEST
        );

        let rows = sqlx::query!(
            "SELECT kind, count, problem, address FROM report_refusals WHERE profile_id = $1
             ORDER BY kind",
            anosch,
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let rows: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row.kind.as_str(),
                    row.count,
                    row.problem.as_str(),
                    row.address.as_str(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("elsewhere", 1, "logged in from 203.0.113.4", "198.51.100.7"),
                ("invalid", 1, "mode: one of ranked, friends", "203.0.113.4"),
            ]
        );
    }

    #[sqlx::test]
    async fn an_error_keeps_its_profile_only_from_its_login(pool: PgPool) {
        let server = Server::new(pool.clone());
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let error = json!({
            "release": "R4QE", "build": "1.1.0+g0123456789ab", "code": 86420,
            "phase": "matchmaking", "profile_id": anosch,
        });
        for address in [ANOSCH_HOME, SAM_HOME] {
            let answer = server
                .post_to("/api/v1/wfc/errors", address, error.to_string())
                .await;
            assert_eq!(answer, (StatusCode::OK, json!({})));
        }
        let (status, _) = server
            .post_to(
                "/api/v1/wfc/errors",
                ANOSCH_HOME,
                r#"{"release":"R4QE","code":0}"#,
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let rows = sqlx::query!(
            "SELECT code, phase, build, profile_id, address FROM client_errors ORDER BY error_id"
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let rows: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row.code,
                    row.phase.as_deref(),
                    row.profile_id,
                    row.address.as_str(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                (86420, Some("matchmaking"), Some(anosch), "203.0.113.4"),
                (86420, Some("matchmaking"), None, "198.51.100.7"),
            ]
        );
    }

    /// A network that sends the game's HTTP out by another address than its
    /// GPCM connection: reports and errors come from where its NAS login did.
    #[sqlx::test]
    async fn a_report_counts_from_where_its_nas_login_came_from(pool: PgPool) {
        const GPCM: [u8; 4] = [12, 75, 123, 129];
        const NAS: [u8; 4] = [12, 75, 115, 108];
        let server = Server::new(pool.clone());
        let anosch = server.log_in(1, "Anosch", GPCM).await;
        server
            .gpcm
            .fake_login_via(anosch, IpAddr::from(GPCM), IpAddr::from(NAS));
        let mut body = start();
        body["profile_id"] = json!(anosch);

        assert_eq!(
            server.report(SAM_HOME, &body).await.0,
            StatusCode::FORBIDDEN
        );
        let (status, answer) = server.report(NAS, &body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");

        let error = json!({"release": "R4QE", "code": 86420, "profile_id": anosch});
        let answer = server
            .post_to("/api/v1/wfc/errors", NAS, error.to_string())
            .await;
        assert_eq!(answer, (StatusCode::OK, json!({})));
        let kept: Option<i32> = sqlx::query_scalar("SELECT profile_id FROM client_errors")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(kept, Some(anosch));

        let refusal: String =
            sqlx::query_scalar("SELECT problem FROM report_refusals WHERE profile_id = $1")
                .bind(anosch)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(refusal, "logged in from 12.75.123.129 (NAS 12.75.115.108)");
    }

    #[sqlx::test]
    async fn a_report_comes_from_the_profiles_login(pool: PgPool) {
        let server = Server::new(pool);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let mut body = start();
        body["profile_id"] = json!(anosch);

        // From another address, or for a profile not logged in.
        let refused = json!({"error": "profile not logged in from this address"});
        assert_eq!(
            server.report(SAM_HOME, &body).await,
            (StatusCode::FORBIDDEN, refused.clone())
        );
        let mut stranger = body.clone();
        stranger["profile_id"] = json!(1_000_000_050);
        assert_eq!(
            server.report(ANOSCH_HOME, &stranger).await,
            (StatusCode::FORBIDDEN, refused)
        );
        let none = sqlx::query_scalar!(r#"SELECT count(*) AS "count!" FROM online_matches"#)
            .fetch_one(&server.pool)
            .await
            .unwrap();
        assert_eq!(none, 0);

        let (status, answer) = server.report(ANOSCH_HOME, &body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert!(answer["match_id"].as_i64().unwrap() > 0);
        // The same report again: the same match.
        assert_eq!(server.report(ANOSCH_HOME, &body).await, (status, answer));
    }

    /// Some networks send each connection out by another address of theirs
    /// (2026-12-06: half of a player's reports came from neither of his
    /// login's): the login's ticket proves the report wherever it comes from.
    #[sqlx::test]
    async fn a_report_with_its_login_ticket_counts_from_any_address(pool: PgPool) {
        const ELSEWHERE: [u8; 4] = [192, 0, 2, 9];
        const REPORTS: &str = "/api/v1/wfc/reports";
        let server = Server::new(pool);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        let mut body = start();
        body["profile_id"] = json!(anosch);
        let body = body.to_string();

        // An empty ticket, another login's or a made-up one proves nothing.
        let refused = json!({"error": "profile not logged in from this address"});
        for ticket in [
            String::new(),
            format!("ticket-{sam}"),
            "ticket-1".to_owned(),
        ] {
            assert_eq!(
                server
                    .post_with(REPORTS, ELSEWHERE, Some(&ticket), body.clone())
                    .await,
                (StatusCode::FORBIDDEN, refused.clone()),
                "{ticket}"
            );
        }
        let refusal = sqlx::query_scalar!(
            "SELECT problem FROM report_refusals WHERE profile_id = $1",
            anosch
        )
        .fetch_one(&server.pool)
        .await
        .unwrap();
        assert_eq!(
            refusal,
            "logged in from 203.0.113.4, with another login ticket"
        );

        let ticket = format!("ticket-{anosch}");
        let (status, answer) = server
            .post_with(REPORTS, ELSEWHERE, Some(&ticket), body.clone())
            .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        // From the login's address a stale ticket still counts, as no ticket.
        assert_eq!(
            server
                .post_with(REPORTS, ANOSCH_HOME, Some("ticket-1"), body)
                .await,
            (status, answer)
        );
        // The ticket is not kept with the report.
        let kept = sqlx::query_scalar!("SELECT body FROM online_match_events")
            .fetch_one(&server.pool)
            .await
            .unwrap();
        assert!(!kept.contains(&ticket), "{kept}");
    }

    /// An upload with a login's ticket is read from any address; the handler
    /// then wants its own profile's ticket.
    #[sqlx::test]
    async fn an_upload_with_a_login_ticket_is_read_from_any_address(pool: PgPool) {
        const DESYNCS: &str = "/api/v1/wfc/desyncs";
        const ELSEWHERE: [u8; 4] = [192, 0, 2, 9];
        let server = Server::new(pool);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        let too_big = vec![0u8; dossiers::MAX_BYTES + 1];
        let (status, _) = server
            .post_with(DESYNCS, ELSEWHERE, Some("ticket-1"), too_big.clone())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let ticket = format!("ticket-{anosch}");
        let (status, _) = server
            .post_with(DESYNCS, ELSEWHERE, Some(&ticket), too_big)
            .await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

        let mut d = dossier(Side::Home);
        d.profile_id = sam;
        let (status, answer) = server
            .post_with(DESYNCS, ELSEWHERE, Some(&ticket), d.encode())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
        d.profile_id = anosch;
        let (status, answer) = server
            .post_with(DESYNCS, ELSEWHERE, Some(&ticket), d.encode())
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    }

    #[sqlx::test]
    async fn malformed_reports_say_what_is_wrong(pool: PgPool) {
        let server = Server::new(pool);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let mut body = start();
        body["profile_id"] = json!(anosch);

        let mut wrong = body.clone();
        wrong["mode"] = json!("cup");
        let (status, answer) = server.report(ANOSCH_HOME, &wrong).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(answer["error"], "mode: one of ranked, friends");

        for raw in ["{", "null", ""] {
            let (status, answer) = server.post(ANOSCH_HOME, raw).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{raw}");
            assert!(answer["error"].as_str().is_some(), "{raw}: {answer}");
        }
        // Checked before the login: a broken report is 400 from anywhere.
        assert_eq!(server.post(SAM_HOME, "{").await.0, StatusCode::BAD_REQUEST);

        let mut padded = body.clone();
        padded["padding"] = json!("x".repeat(MAX_BODY));
        let (status, answer) = server.report(ANOSCH_HOME, &padded).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(answer["error"].as_str().is_some());
    }

    fn end(mut body: Value, reason: &str, cause: &str) -> Value {
        body["event"] = json!("end");
        body["reason"] = json!(reason);
        body["cause"] = json!(cause);
        body
    }

    #[sqlx::test]
    async fn a_forfeit_gives_the_match_to_the_opponent_who_asks(pool: PgPool) {
        let server = Server::new(pool);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        let mut home = start();
        home["profile_id"] = json!(anosch);
        let away = as_sam(sam);
        let (_, opened) = server.report(ANOSCH_HOME, &home).await;
        server.report(SAM_HOME, &away).await;
        for (address, body) in [(ANOSCH_HOME, &home), (SAM_HOME, &away)] {
            server.report(address, &game(body.clone(), 1, 3, 0)).await;
        }
        let none = (StatusCode::OK, json!({"forfeit": null}));
        assert_eq!(server.forfeit(SAM_HOME, sam).await, none);

        // Anosch won game 1 and leaves game 2 on purpose, leading 1-0: Sam's
        // game sees it broken off.
        let (status, answer) = server
            .report(ANOSCH_HOME, &end(home.clone(), "abandoned", "forfeit"))
            .await;
        assert_eq!((status, &answer), (StatusCode::OK, &opened));
        let mut broke_off = game(away.clone(), 2, 1, 0);
        broke_off["game"]["ending"] = json!("disconnect");
        server.report(SAM_HOME, &broke_off).await;
        server
            .report(SAM_HOME, &end(away.clone(), "abandoned", "disconnect"))
            .await;
        let match_id = opened["match_id"].as_i64().unwrap();
        let row = sqlx::query!(
            "SELECT state, winner, home_wins, away_wins, forfeited_by FROM online_matches
             WHERE match_id = $1",
            match_id
        )
        .fetch_one(&server.pool)
        .await
        .unwrap();
        assert_eq!(
            (
                row.state.as_str(),
                row.winner.as_deref(),
                row.home_wins,
                row.away_wins,
                row.forfeited_by
            ),
            ("finished", Some("away"), 2, 0, Some(anosch))
        );

        // Sam's game asks, from its login: Anosch forfeited, just now.
        let (status, answer) = server.forfeit(SAM_HOME, sam).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(answer["forfeit"]["by"], "Anosch");
        let at = answer["forfeit"]["at"].as_str().unwrap();
        let at = time::OffsetDateTime::parse(at, &Rfc3339).unwrap();
        assert!((time::OffsetDateTime::now_utc() - at).whole_seconds() < 10);
        // Not against Anosch; not from elsewhere; not without a profile.
        assert_eq!(server.forfeit(ANOSCH_HOME, anosch).await, none);
        assert_eq!(
            server.forfeit(ANOSCH_HOME, sam).await,
            (
                StatusCode::FORBIDDEN,
                json!({"error": "profile not logged in from this address"})
            )
        );
        assert_eq!(
            server.get("/api/v1/wfc/forfeit", SAM_HOME).await.0,
            StatusCode::BAD_REQUEST
        );
        // Three minutes later it is no news.
        sqlx::query!(
            "UPDATE online_matches SET forfeited_at = now() - interval '181 seconds'
             WHERE match_id = $1",
            match_id
        )
        .execute(&server.pool)
        .await
        .unwrap();
        assert_eq!(server.forfeit(SAM_HOME, sam).await, none);
    }

    #[sqlx::test]
    async fn both_games_report_a_series_into_one_match(pool: PgPool) {
        let server = Server::new(pool);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        let mut home = start();
        home["profile_id"] = json!(anosch);
        let away = as_sam(sam);

        let (_, opened) = server.report(ANOSCH_HOME, &home).await;
        let (_, joined) = server.report(SAM_HOME, &away).await;
        assert_eq!(joined, opened);
        // Sam's game can't report Anosch's side: it is not logged in there.
        assert_eq!(
            server
                .report(SAM_HOME, &game(home.clone(), 1, 3, 0))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        for number in [1, 2] {
            assert_eq!(
                server
                    .report(ANOSCH_HOME, &game(home.clone(), number, 3, 0))
                    .await
                    .1,
                opened
            );
            assert_eq!(
                server
                    .report(SAM_HOME, &game(away.clone(), number, 3, 0))
                    .await
                    .1,
                opened
            );
        }

        let match_id = opened["match_id"].as_i64().unwrap();
        let row = sqlx::query!(
            "SELECT state, winner, home_wins, away_wins FROM online_matches WHERE match_id = $1",
            match_id
        )
        .fetch_one(&server.pool)
        .await
        .unwrap();
        assert_eq!(
            (
                row.state.as_str(),
                row.winner.as_deref(),
                row.home_wins,
                row.away_wins
            ),
            ("finished", Some("home"), 2, 0)
        );
        // Nobody forfeited: Sam's game, which lost, asks for nothing.
        assert_eq!(
            server.forfeit(SAM_HOME, sam).await,
            (StatusCode::OK, json!({"forfeit": null}))
        );
    }

    /// Nor more than so many bytes a day, however few dossiers they make.
    #[sqlx::test]
    async fn a_profile_sends_so_many_bytes_a_day(pool: PgPool) {
        let server = Server::new(pool.clone());
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let mut body = start();
        body["profile_id"] = json!(anosch);
        server.report(ANOSCH_HOME, &body).await;
        // Nine large dossiers of another match, 2.1 MiB together.
        sqlx::query!(
            "WITH m AS (
                 INSERT INTO online_matches (release, mode, best_of, home_mii, away_mii,
                                             home_captain, away_captain)
                 VALUES ('R4QE', 'ranked', 3, 'Anosch', 'Sam', 'mario', 'luigi')
                 RETURNING match_id)
             INSERT INTO desync_dossiers
                 (match_id, side, game, profile_id, release, build, platform, frame,
                  written_at, body)
             SELECT m.match_id, 'home', game, $1, 'R4QE', '1.1.6', '', 1, now(),
                    convert_to(repeat('x', 250000), 'UTF8')
             FROM m, generate_series(1, 9) AS game",
            anosch,
        )
        .execute(&pool)
        .await
        .unwrap();

        let mut home = dossier(Side::Home);
        home.profile_id = anosch;
        home.series = 1_792_000_000;
        let (status, _) = server
            .post_to("/api/v1/wfc/desyncs", ANOSCH_HOME, home.encode())
            .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);

        // With two of them gone, it fits.
        sqlx::query!("DELETE FROM desync_dossiers WHERE game > 7")
            .execute(&pool)
            .await
            .unwrap();
        let (status, answer) = server
            .post_to("/api/v1/wfc/desyncs", ANOSCH_HOME, home.encode())
            .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
    }

    /// A dossier from where no profile is logged in is refused before its
    /// body is read: one too big gets the 403, not the 413 its reading
    /// would. From a login's NAS address it is read.
    #[sqlx::test]
    async fn a_dossier_from_no_login_is_not_read(pool: PgPool) {
        const DESYNCS: &str = "/api/v1/wfc/desyncs";
        const GPCM: [u8; 4] = [12, 75, 123, 129];
        const NAS: [u8; 4] = [12, 75, 115, 108];
        let server = Server::new(pool);
        let anosch = server.log_in(1, "Anosch", GPCM).await;
        let too_big = vec![0u8; dossiers::MAX_BYTES + 1];
        let (status, answer) = server.post_to(DESYNCS, SAM_HOME, too_big.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
        assert_eq!(answer["error"], "profile not logged in from this address");
        let (status, _) = server.post_to(DESYNCS, NAS, too_big.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        server
            .gpcm
            .fake_login_via(anosch, IpAddr::from(GPCM), IpAddr::from(NAS));
        let (status, _) = server.post_to(DESYNCS, NAS, too_big).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        let mut d = dossier(Side::Home);
        d.profile_id = anosch;
        let (status, answer) = server.post_to(DESYNCS, NAS, d.encode()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    }

    /// Both sides' dossiers of a game, and where they diverge.
    #[sqlx::test]
    async fn the_two_dossiers_of_a_desync_meet(pool: PgPool) {
        const DESYNCS: &str = "/api/v1/wfc/desyncs";
        let server = Server::new(pool.clone());
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        let mut body = start();
        body["profile_id"] = json!(anosch);
        server.report(ANOSCH_HOME, &body).await;
        server.report(SAM_HOME, &as_sam(sam)).await;

        let mut home = dossier(Side::Home);
        home.profile_id = anosch;
        home.series = 1_792_000_000;
        let mut away = dossier(Side::Away);
        away.profile_id = sam;
        away.series = 1_792_000_002;
        // The largest dossiers: every field, every machine's inputs.
        let values: Vec<u32> = (1..=512).collect();
        let mut nine = values.clone();
        nine[1] = 9;
        for (d, last) in [(&mut home, &values), (&mut away, &nine)] {
            d.steps = (4797..4812).map(|frame| step(frame, &values)).collect();
            d.steps.push(step(4812, last));
            d.version = 3;
            let netplay = d.netplay.as_mut().unwrap();
            netplay.machines = 4;
            for step in &mut netplay.inputs {
                step.machines.resize(4, machine_input(0));
            }
            netplay.losses = Some(losses(8));
            netplay.fp_control = Some(FP);
        }
        assert_eq!(away.encode().len(), dossiers::MAX_BYTES);

        // Only from its login, of a series its profile played, on its side.
        let (status, _) = server.post_to(DESYNCS, SAM_HOME, home.encode()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let mut unknown = home.clone();
        unknown.series += 1;
        let (status, _) = server.post_to(DESYNCS, ANOSCH_HOME, unknown.encode()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let mut other = home.clone();
        other.side = Side::Away;
        let (status, _) = server.post_to(DESYNCS, ANOSCH_HOME, other.encode()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let (status, _) = server
            .post_to(DESYNCS, ANOSCH_HOME, vec![0u8; dossiers::MAX_BYTES + 1])
            .await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        let (status, _) = server.post_to(DESYNCS, ANOSCH_HOME, vec![0u8; 200]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // Twice: its answer was lost.
        for _ in 0..2 {
            let (status, answer) = server.post_to(DESYNCS, ANOSCH_HOME, home.encode()).await;
            assert_eq!(status, StatusCode::OK);
            assert!(answer["match_id"].is_i64());
        }
        let diverged = sqlx::query_scalar!("SELECT count(*) AS \"count!\" FROM desync_divergences")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(diverged, 0);
        let (status, _) = server.post_to(DESYNCS, SAM_HOME, away.encode()).await;
        assert_eq!(status, StatusCode::OK);

        let kept = sqlx::query_scalar!("SELECT count(*) AS \"count!\" FROM desync_dossiers")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(kept, 2);
        let row = sqlx::query!(
            "SELECT kind, frame, field_index, home_caller, away_bytes FROM desync_divergences"
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            (
                row.kind.as_str(),
                row.frame,
                row.field_index,
                row.home_caller
            ),
            ("value", Some(4812), Some(1), Some(0x0012_3404))
        );
        assert_eq!(row.away_bytes.unwrap()[..4], 9u32.to_le_bytes());
    }

    /// A profile's dossiers of the last day: the next is refused, and kept
    /// by the game for later.
    #[sqlx::test]
    async fn a_profile_sends_so_many_dossiers_a_day(pool: PgPool) {
        let server = Server::new(pool.clone());
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let mut body = start();
        body["profile_id"] = json!(anosch);
        server.report(ANOSCH_HOME, &body).await;
        // Two other matches, each with ten dossiers of the profile.
        for _ in 0..2 {
            sqlx::query!(
                "WITH m AS (
                     INSERT INTO online_matches (release, mode, best_of, home_mii, away_mii,
                                                 home_captain, away_captain)
                     VALUES ('R4QE', 'ranked', 3, 'Anosch', 'Sam', 'mario', 'luigi')
                     RETURNING match_id)
                 INSERT INTO desync_dossiers
                     (match_id, side, game, profile_id, release, build, platform, frame,
                      written_at, body)
                 SELECT m.match_id, side, game, $1, 'R4QE', '1.1.6', '', 1, now(), ''
                 FROM m, unnest(ARRAY['home', 'away']) AS side, generate_series(1, 5) AS game",
                anosch,
            )
            .execute(&pool)
            .await
            .unwrap();
        }

        let mut home = dossier(Side::Home);
        home.profile_id = anosch;
        home.series = 1_792_000_000;
        let (status, _) = server
            .post_to("/api/v1/wfc/desyncs", ANOSCH_HOME, home.encode())
            .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        let kept = sqlx::query_scalar!(r#"SELECT count(*) AS "count!" FROM desync_dossiers"#)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(kept, 20);

        // A day later, it is taken.
        sqlx::query!("UPDATE desync_dossiers SET received_at = now() - interval '25 hours'")
            .execute(&pool)
            .await
            .unwrap();
        let (status, _) = server
            .post_to("/api/v1/wfc/desyncs", ANOSCH_HOME, home.encode())
            .await;
        assert_eq!(status, StatusCode::OK);
    }

    /// `matches` dossiers of a day from both sides of as many matches, of
    /// `bytes` each and from `address`, or each match from an address of its
    /// own.
    async fn seed_dossiers(pool: &PgPool, matches: i32, bytes: i32, address: Option<&str>) {
        sqlx::query!(
            "WITH m AS (
                 INSERT INTO online_matches (release, mode, best_of, home_mii, away_mii,
                                             home_captain, away_captain)
                 SELECT 'R4QE', 'ranked', 3, 'Sam', 'Sam', 'mario', 'luigi'
                 FROM generate_series(1, $1)
                 RETURNING match_id)
             INSERT INTO desync_dossiers
                 (match_id, side, game, profile_id, release, build, platform, frame,
                  written_at, body, address)
             SELECT m.match_id, side, 1, 999, 'R4QE', '1.2.0', '', 1, now(),
                    convert_to(repeat('x', $2), 'UTF8'), coalesce($3, 'seed-' || m.match_id)
             FROM m, unnest(ARRAY['home', 'away']) AS side",
            matches,
            bytes,
            address,
        )
        .execute(pool)
        .await
        .unwrap();
    }

    /// An address's dossiers of the last day, whatever profiles sent them:
    /// the next is refused, and kept by the game for later.
    #[sqlx::test]
    async fn an_address_sends_so_many_dossiers_a_day(pool: PgPool) {
        let server = Server::new(pool.clone());
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let mut body = start();
        body["profile_id"] = json!(anosch);
        server.report(ANOSCH_HOME, &body).await;
        // Other profiles from the same address.
        seed_dossiers(&pool, 20, 0, Some("203.0.113.4")).await;

        let mut home = dossier(Side::Home);
        home.profile_id = anosch;
        home.series = 1_792_000_000;
        let (status, answer) = server
            .post_to("/api/v1/wfc/desyncs", ANOSCH_HOME, home.encode())
            .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(answer["error"], "too many dossiers from this address");
    }

    /// All dossiers' bytes of the last day, whatever their profiles and
    /// addresses: the next is refused, and kept by the game for later.
    #[sqlx::test]
    async fn the_server_takes_so_many_dossier_bytes_a_day(pool: PgPool) {
        let server = Server::new(pool.clone());
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let mut body = start();
        body["profile_id"] = json!(anosch);
        server.report(ANOSCH_HOME, &body).await;
        // 64 MiB and a little more, from as many addresses.
        let largest = 258_000;
        let matches = (dossiers::SERVER_BYTES_PER_DAY / (2 * largest as i64)) as i32 + 1;
        seed_dossiers(&pool, matches, largest, None).await;

        let mut home = dossier(Side::Home);
        home.profile_id = anosch;
        home.series = 1_792_000_000;
        let (status, answer) = server
            .post_to("/api/v1/wfc/desyncs", ANOSCH_HOME, home.encode())
            .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(answer["error"], "too many dossiers today");
    }

    /// A folder of its own under the system's temporary one, gone when
    /// dropped.
    struct Folder(std::path::PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!("{name}-{}-{unique}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        /// The files under it, as paths relative to it.
        fn files(&self) -> Vec<String> {
            fn walk(root: &Path, dir: &Path, found: &mut Vec<String>) {
                for entry in std::fs::read_dir(dir).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        walk(root, &path, found);
                    } else {
                        found.push(path.strip_prefix(root).unwrap().display().to_string());
                    }
                }
            }
            let mut found = Vec::new();
            walk(&self.0, &self.0, &mut found);
            found.sort();
            found
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Puts `profile_id` on the season's board today with `score` and a won
    /// game.
    async fn on_the_board(pool: &PgPool, profile_id: i32, score: i32) {
        let today = time::OffsetDateTime::now_utc().date();
        let mut userdata = vec![0; 128];
        userdata[0] = today.day();
        userdata[1] = u8::from(today.month());
        userdata[2..4].copy_from_slice(&(today.year() as u16).to_le_bytes());
        userdata[4..8].copy_from_slice(&1i32.to_le_bytes());
        sqlx::query!(
            "INSERT INTO scores (profile_id, category, region, score, userdata)
             VALUES ($1, 0, 2, $2, $3)",
            profile_id,
            score,
            &userdata,
        )
        .execute(pool)
        .await
        .unwrap();
    }

    #[sqlx::test]
    async fn a_ranked_game_of_a_top_player_keeps_its_first_replay(pool: PgPool) {
        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::Top(10), &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        on_the_board(&pool, sam, 120).await;
        server
            .replays
            .as_ref()
            .unwrap()
            .refresh(&pool)
            .await
            .unwrap();

        let mut home = start();
        home["profile_id"] = json!(anosch);
        home["replays"] = json!(true);
        let mut away = as_sam(sam);
        away["replays"] = json!(true);
        for (address, body) in [(ANOSCH_HOME, &home), (SAM_HOME, &away)] {
            assert_eq!(server.report(address, body).await.0, StatusCode::OK);
        }
        // Both sides are asked: either may send it first.
        let (status, answer) = server
            .report(ANOSCH_HOME, &game(home.clone(), 1, 2, 1))
            .await;
        assert_eq!(status, StatusCode::OK);
        let match_id = answer["match_id"].as_i64().unwrap();
        assert_eq!(answer, json!({ "match_id": match_id, "replay": true }));
        let answer = server
            .report(SAM_HOME, &game(away.clone(), 1, 2, 1))
            .await
            .1;
        assert_eq!(answer, json!({ "match_id": match_id, "replay": true }));

        // Only from the profile's own login, only a replay, only one asked for.
        let file = crate::replays::tests::replay("1.2.0 (abc1234)", 9150, &[7; 300]);
        let series = home["series"].as_i64().unwrap();
        for (address, game, body, status) in [
            (SAM_HOME, 1, file.clone(), StatusCode::FORBIDDEN),
            (ANOSCH_HOME, 1, b"RCDS".to_vec(), StatusCode::BAD_REQUEST),
            (
                ANOSCH_HOME,
                2,
                file.clone(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
        ] {
            assert_eq!(
                server.replay(address, anosch, series, game, body).await.0,
                status
            );
        }
        assert_eq!(
            server
                .replay(ANOSCH_HOME, anosch, series + 1, 1, file.clone())
                .await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({ "error": "no such series" })
            )
        );
        assert!(folder.files().is_empty());

        assert_eq!(
            server
                .replay(ANOSCH_HOME, anosch, series, 1, file.clone())
                .await,
            (StatusCode::OK, json!({ "match_id": match_id }))
        );
        let now = time::OffsetDateTime::now_utc();
        let kept = format!(
            "{:04}/{:02}/{match_id}-1.msc",
            now.year(),
            u8::from(now.month())
        );
        assert_eq!(folder.files(), std::slice::from_ref(&kept));
        assert_eq!(std::fs::read(folder.0.join(&kept)).unwrap(), file);

        // Once a copy came, a report asks for none; the other side's copy is
        // only counted, and the same copy sent again changes nothing.
        let answer = server
            .report(SAM_HOME, &game(away.clone(), 1, 2, 1))
            .await
            .1;
        assert_eq!(answer, json!({ "match_id": match_id }));
        let other = crate::replays::tests::replay("1.2.0 (def5678)", 9150, &[9; 200]);
        assert_eq!(
            server.replay(SAM_HOME, sam, 1_792_000_002, 1, other).await,
            (StatusCode::OK, json!({ "match_id": match_id }))
        );
        assert_eq!(
            server
                .replay(ANOSCH_HOME, anosch, series, 1, file.clone())
                .await,
            (StatusCode::OK, json!({ "match_id": match_id }))
        );
        assert_eq!(folder.files(), std::slice::from_ref(&kept));
        assert_eq!(std::fs::read(folder.0.join(&kept)).unwrap(), file);

        let row = sqlx::query!(
            "SELECT home_place, away_place, side, file, bytes, steps, both_sides, sha256
             FROM replays WHERE match_id = $1 AND game = 1",
            match_id
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            (
                row.home_place,
                row.away_place,
                row.side.as_deref(),
                row.file.as_deref(),
                row.bytes,
                row.steps,
                row.both_sides,
            ),
            (
                None,
                Some(1),
                Some("home"),
                Some(kept.as_str()),
                Some(file.len() as i32),
                Some(9150),
                true,
            )
        );
        use sha2::Digest;
        assert_eq!(row.sha256.unwrap(), sha2::Sha256::digest(&file).to_vec());

        // A spectator with the match's ticket gets the kept file; with none,
        // another match's or of a game not kept, nothing.
        let streams = server.streams.clone().unwrap();
        let ticket = streams.ticket(match_id, streams::now());
        let (status, headers, body) = server.kept(match_id, 1, Some(&ticket)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, file);
        assert!(headers.get("x-next-game").is_none());
        assert_eq!(
            server.kept(match_id, 1, None).await.0,
            StatusCode::UNAUTHORIZED
        );
        let other = streams.ticket(match_id + 1, streams::now());
        assert_eq!(
            server.kept(match_id, 1, Some(&other)).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            server.kept(match_id, 2, Some(&ticket)).await.0,
            StatusCode::NOT_FOUND
        );
        // A later game kept: the file names it.
        sqlx::query(
            "INSERT INTO replays (match_id, game, side, file, bytes, steps, received_at)
             VALUES ($1, 3, 'away', $2, 300, 9150, now())",
        )
        .bind(match_id)
        .bind(&kept)
        .execute(&pool)
        .await
        .unwrap();
        let (status, headers, _) = server.kept(match_id, 1, Some(&ticket)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["x-next-game"], "3");
        let (status, headers, _) = server.kept(match_id, 3, Some(&ticket)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(headers.get("x-next-game").is_none());
    }

    #[sqlx::test]
    async fn only_ranked_games_of_top_players_that_ended_normally_are_asked_for(pool: PgPool) {
        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::Top(10), &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        let replays = server.replays.as_ref().unwrap();
        replays.refresh(&pool).await.unwrap();

        // No one on the board yet.
        let mut home = start();
        home["profile_id"] = json!(anosch);
        home["replays"] = json!(true);
        assert_eq!(server.report(ANOSCH_HOME, &home).await.0, StatusCode::OK);
        let answer = server
            .report(ANOSCH_HOME, &game(home.clone(), 1, 1, 0))
            .await
            .1;
        assert_eq!(answer.get("replay"), None);

        // Anosch leads, but the game broke off; and a friends' series.
        on_the_board(&pool, anosch, 50).await;
        replays.refresh(&pool).await.unwrap();
        let mut broken = game(home.clone(), 2, 1, 1);
        broken["game"]["ending"] = json!("disconnect");
        let answer = server.report(ANOSCH_HOME, &broken).await.1;
        assert_eq!(answer.get("replay"), None);
        let mut friends = as_sam(sam);
        friends["replays"] = json!(true);
        friends["mode"] = json!("friends");
        friends["opponent_mii"] = json!("Anosch");
        assert_eq!(server.report(SAM_HOME, &friends).await.0, StatusCode::OK);
        on_the_board(&pool, sam, 40).await;
        replays.refresh(&pool).await.unwrap();
        let answer = server.report(SAM_HOME, &game(friends, 1, 0, 2)).await.1;
        assert_eq!(answer.get("replay"), None);

        // The ranked game that ended normally is.
        let answer = server
            .report(ANOSCH_HOME, &game(home.clone(), 3, 2, 1))
            .await
            .1;
        assert_eq!(answer["replay"], json!(true));
        let rows = sqlx::query_scalar!("SELECT game FROM replays ORDER BY game")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(rows, [3]);
    }

    /// The frames a spectator reads next, until `kinds` of them came, each as
    /// its kind and payload; keepalives are skipped.
    async fn frames(body: &mut Body, mut wanted: usize) -> Vec<(u8, Vec<u8>)> {
        let mut read = Vec::new();
        let mut frames = Vec::new();
        let mut chunks = std::mem::take(body).into_data_stream();
        while wanted > 0 {
            let chunk = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                futures_util::StreamExt::next(&mut chunks),
            )
            .await
            .expect("a frame in time")
            .expect("the stream goes on")
            .unwrap();
            read.extend_from_slice(&chunk);
            while read.len() >= 5 {
                let size = u32::from_le_bytes(read[1..5].try_into().unwrap()) as usize;
                if read.len() < 5 + size {
                    break;
                }
                let frame: Vec<u8> = read.drain(..5 + size).collect();
                if frame[0] != streams::FRAME_KEEPALIVE {
                    frames.push((frame[0], frame[5..].to_vec()));
                    wanted -= 1;
                }
            }
        }
        *body = Body::from_stream(chunks);
        frames
    }

    #[sqlx::test]
    async fn both_games_stream_a_series_and_a_spectator_follows_it(pool: PgPool) {
        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::All, &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;

        // A game that cannot stream is not asked to; one that can is.
        let mut home = start();
        home["profile_id"] = json!(anosch);
        let answer = server.report(ANOSCH_HOME, &home).await.1;
        assert_eq!(answer.get("stream"), None);
        let match_id = answer["match_id"].as_i64().unwrap();
        home["replays"] = json!(true);
        let mut away = as_sam(sam);
        away["replays"] = json!(true);
        let answer = server.report(SAM_HOME, &away).await.1;
        assert_eq!(answer["match_id"], json!(match_id));
        assert_eq!(answer["stream"], json!(true));

        // Both sides send game 1, each from where it is; the server keeps one
        // copy.
        let game1: Vec<u8> = (0..200u8).collect();
        let streams = server.streams.clone().unwrap();
        streams.feed(match_id, 1, 0, &game1[..50]).unwrap();
        let (status, answer) = server
            .stream(SAM_HOME, sam, 1_792_000_002, 1, 120, &game1[120..])
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(answer["have"], json!(50));
        assert_eq!(
            server
                .stream(SAM_HOME, sam, 1_792_000_002, 1, 30, &game1[30..150])
                .await
                .0,
            StatusCode::OK
        );

        // A spectator comes in game 1: all of it so far.
        let ticket = streams.ticket(match_id, streams::now());
        let (status, mut body) = server.watch(match_id, &ticket).await;
        assert_eq!(status, StatusCode::OK);
        let seen = frames(&mut body, 2).await;
        assert_eq!(seen[0], (streams::FRAME_GAME, 1u32.to_le_bytes().to_vec()));
        assert_eq!(seen[1], (streams::FRAME_DATA, game1[..150].to_vec()));

        // A side skips part 3 of a cutscene 1.5 s into it: the spectator hears
        // it at once, once, whoever else says it later.
        assert_eq!(
            server.skip(SAM_HOME, sam, 1_792_000_002, 1, 3, 150).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            server
                .skip(ANOSCH_HOME, anosch, 1_792_000_000, 1, 3, 170)
                .await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            server.skip(SAM_HOME, anosch, 1_792_000_000, 1, 4, 0).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            server
                .skip(ANOSCH_HOME, anosch, 1_792_000_000, 0, 4, 0)
                .await,
            StatusCode::BAD_REQUEST
        );
        let mut part = 3u16.to_le_bytes().to_vec();
        part.extend_from_slice(&150u16.to_le_bytes());
        assert_eq!(frames(&mut body, 1).await, [(streams::FRAME_SKIP, part)]);

        // The rest as it comes, then the next game from its start.
        let (status, answer) = server
            .stream(ANOSCH_HOME, anosch, 1_792_000_000, 1, 0, &game1)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(answer["bytes"], json!(200));
        let game2 = [7u8; 40];
        streams.feed(match_id, 2, 0, &game2).unwrap();
        let seen = frames(&mut body, 4).await;
        assert_eq!(
            seen,
            [
                (streams::FRAME_DATA, game1[150..].to_vec()),
                (streams::FRAME_END, Vec::new()),
                (streams::FRAME_GAME, 2u32.to_le_bytes().to_vec()),
                (streams::FRAME_DATA, game2.to_vec()),
            ]
        );

        // A game whose senders gave up stays unfinished: the next one ends it
        // for the spectator, at once.
        streams.feed(match_id, 3, 0, b"third").unwrap();
        let seen = frames(&mut body, 3).await;
        assert_eq!(
            seen,
            [
                (streams::FRAME_END, Vec::new()),
                (streams::FRAME_GAME, 3u32.to_le_bytes().to_vec()),
                (streams::FRAME_DATA, b"third".to_vec()),
            ]
        );

        // One who lost the connection in game 2 gets it again from its start
        // (Recharged takes what it had not), then game 3; one back from a game
        // the server no longer holds, the latest.
        let (status, mut back) = server
            .watch_path(&format!("/api/v1/wfc/streams/{match_id}?from=2"), &ticket)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            frames(&mut back, 5).await,
            [
                (streams::FRAME_GAME, 2u32.to_le_bytes().to_vec()),
                (streams::FRAME_DATA, game2.to_vec()),
                (streams::FRAME_END, Vec::new()),
                (streams::FRAME_GAME, 3u32.to_le_bytes().to_vec()),
                (streams::FRAME_DATA, b"third".to_vec()),
            ]
        );
        let (_, mut gone) = server
            .watch_path(&format!("/api/v1/wfc/streams/{match_id}?from=9"), &ticket)
            .await;
        assert_eq!(
            frames(&mut gone, 1).await,
            [(streams::FRAME_GAME, 3u32.to_le_bytes().to_vec())]
        );
    }

    #[sqlx::test]
    async fn streams_take_only_logged_in_games_of_streamed_series_and_spectators_with_a_ticket(
        pool: PgPool,
    ) {
        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::Ranked, &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let mut friends = start();
        friends["profile_id"] = json!(anosch);
        friends["mode"] = json!("friends");
        friends["replays"] = json!(true);
        let answer = server.report(ANOSCH_HOME, &friends).await.1;
        assert_eq!(answer.get("stream"), None);
        let match_id = answer["match_id"].as_i64().unwrap();

        // A friends' series streams nothing with `ranked`.
        assert_eq!(
            server
                .stream(ANOSCH_HOME, anosch, 1_792_000_000, 1, 0, b"abc")
                .await
                .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        // Not from elsewhere, nor a game 0.
        assert_eq!(
            server
                .stream(SAM_HOME, anosch, 1_792_000_000, 1, 0, b"abc")
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            server
                .stream(ANOSCH_HOME, anosch, 1_792_000_000, 0, 0, b"abc")
                .await
                .0,
            StatusCode::BAD_REQUEST
        );

        // A spectator needs the match's ticket of this server.
        let streams = server.streams.clone().unwrap();
        let other = streams.ticket(match_id + 1, streams::now());
        assert_eq!(
            server.watch(match_id, &other).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(server.watch(match_id, "00").await.0, StatusCode::FORBIDDEN);
        let foreign = Streams::default().ticket(match_id, streams::now());
        assert_eq!(
            server.watch(match_id, &foreign).await.0,
            StatusCode::FORBIDDEN
        );

        // A server without replays streams nothing.
        let app = router(pool.clone(), server.gpcm.clone(), None, None)
            .layer(MockConnectInfo(SocketAddr::from((ANOSCH_HOME, 51000))));
        let request = Request::post(format!(
            "/api/v1/wfc/streams?profile_id={anosch}&series=1792000000&game=1"
        ))
        .body(Body::from("abc"))
        .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[sqlx::test]
    async fn a_spectator_sees_the_players_and_the_games_played(pool: PgPool) {
        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::All, &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        // Anosch plays as the Recharged player Birnen, from Switzerland; Sam
        // is a WFC profile of no player.
        sqlx::query!(
            "WITH named AS (INSERT INTO players (display_name, country) VALUES ('Birnen', 'CH')
                            RETURNING player_id)
             INSERT INTO player_wfc_profiles (profile_id, player_id) SELECT $1, player_id FROM named",
            anosch,
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut home = start();
        home["profile_id"] = json!(anosch);
        let match_id = server.report(ANOSCH_HOME, &home).await.1["match_id"]
            .as_i64()
            .unwrap();
        let away = as_sam(sam);
        assert_eq!(server.report(SAM_HOME, &away).await.0, StatusCode::OK);

        // Before a game ended: the players and the match's length.
        let streams = server.streams.clone().unwrap();
        let ticket = streams.ticket(match_id, streams::now());
        let (status, info) = server.watch_info(match_id, Some(&ticket)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            info,
            json!({
                "match": match_id, "mode": "ranked", "best_of": 3, "state": "in_progress",
                "home": {"name": "Birnen", "mii": "Anosch", "country": "CH"},
                "away": {"name": "Sam", "mii": "Sam", "country": null},
                "games": [],
            })
        );

        // Game 1 as both saw it; the flag as the player chose it.
        assert_eq!(
            server.report(ANOSCH_HOME, &game(home, 1, 2, 1)).await.0,
            StatusCode::OK
        );
        assert_eq!(
            server.report(SAM_HOME, &game(away, 1, 2, 1)).await.0,
            StatusCode::OK
        );
        sqlx::query!("UPDATE players SET country_choice = 'AT'")
            .execute(&pool)
            .await
            .unwrap();
        // The spectators share an answer for a few seconds.
        let info = server.watch_info(match_id, Some(&ticket)).await.1;
        assert_eq!(info["games"], json!([]), "still the shared answer");
        streams.forget_shared();
        let info = server.watch_info(match_id, Some(&ticket)).await.1;
        assert_eq!(
            info["games"],
            json!([{"number": 1, "score": {"home": 2, "away": 1}}])
        );
        assert_eq!(info["home"]["country"], json!("AT"));
        sqlx::query!("UPDATE players SET country_choice = 'none'")
            .execute(&pool)
            .await
            .unwrap();
        streams.forget_shared();
        let info = server.watch_info(match_id, Some(&ticket)).await.1;
        assert_eq!(info["home"]["country"], json!(null));

        // Only with the match's ticket; none for a match there is not.
        assert_eq!(
            server.watch_info(match_id, None).await.0,
            StatusCode::UNAUTHORIZED
        );
        let other = streams.ticket(match_id + 1, streams::now());
        assert_eq!(
            server.watch_info(match_id, Some(&other)).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            server.watch_info(match_id + 1, Some(&other)).await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[sqlx::test]
    async fn a_spectator_sees_a_partys_partner(pool: PgPool) {
        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::All, &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        // Birnen (Anosch's profile) leads a party with Kiki from Austria;
        // Sam (player 2) plays with a local player 2, no partner. An older
        // set, over before the match, had Toad as Birnen's partner.
        sqlx::query!(
            "INSERT INTO players (display_name, country) VALUES ('Birnen', 'CH'), ('Sam', NULL), ('Kiki', 'AT'),
                                                                ('Toad', 'IT')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query!(
            "INSERT INTO player_wfc_profiles (profile_id, player_id) VALUES ($1, 1), ($2, 2)",
            anosch,
            sam,
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query!(
            "INSERT INTO matches (kind, state, home, away, rule_set, rules, rules_hash, home_partner,
                                  playing_at, updated_at) VALUES
                 ('test', 'finished', 1, 2, 'x', '{}', 'h', 4, now() - interval '2 hours',
                  now() - interval '1 hour'),
                 ('test', 'accepted', 1, 2, 'x', '{}', 'h', 3, now() - interval '1 minute', now())",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut home = start();
        home["profile_id"] = json!(anosch);
        let match_id = server.report(ANOSCH_HOME, &home).await.1["match_id"]
            .as_i64()
            .unwrap();
        assert_eq!(
            server.report(SAM_HOME, &as_sam(sam)).await.0,
            StatusCode::OK
        );

        let streams = server.streams.clone().unwrap();
        let ticket = streams.ticket(match_id, streams::now());
        let info = server.watch_info(match_id, Some(&ticket)).await.1;
        assert_eq!(
            (&info["home"], &info["away"]),
            (
                &json!({"name": "Birnen", "mii": "Anosch", "country": "CH",
                        "partner": {"name": "Kiki", "country": "AT"}}),
                &json!({"name": "Sam", "mii": "Sam", "country": null}),
            )
        );

        // Sam leads a party too, with Toad.
        sqlx::query!("UPDATE matches SET away_partner = 4 WHERE state = 'accepted'")
            .execute(&pool)
            .await
            .unwrap();
        streams.forget_shared();
        let info = server.watch_info(match_id, Some(&ticket)).await.1;
        assert_eq!(
            info["away"]["partner"],
            json!({"name": "Toad", "country": "IT"})
        );
    }

    #[sqlx::test]
    async fn a_server_without_replays_asks_for_none_and_takes_none(pool: PgPool) {
        let server = Server::new(pool.clone());
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        on_the_board(&pool, anosch, 50).await;
        let mut home = start();
        home["profile_id"] = json!(anosch);
        assert_eq!(server.report(ANOSCH_HOME, &home).await.0, StatusCode::OK);
        let answer = server
            .report(ANOSCH_HOME, &game(home.clone(), 1, 1, 0))
            .await
            .1;
        assert_eq!(answer.get("replay"), None);

        let app = router(pool.clone(), server.gpcm.clone(), None, None)
            .layer(MockConnectInfo(SocketAddr::from((ANOSCH_HOME, 51000))));
        let request = Request::post(format!(
            "/api/v1/wfc/replays?profile_id={anosch}&series=1792000000&game=1"
        ))
        .body(Body::from(crate::replays::tests::replay(
            "1.2.0", 100, &[1; 10],
        )))
        .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[sqlx::test]
    async fn a_kept_replay_s_game_stats_are_stored(pool: PgPool) {
        use crate::game_stats::tests::{sample, stats_replay};

        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::All, &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        let mut home = start();
        home["profile_id"] = json!(anosch);
        home["replays"] = json!(true);
        home["rules"] = json!(7);
        home["build"] = json!("1.2.3+gabcdef123456");
        let mut away = as_sam(sam);
        away["replays"] = json!(true);
        for (address, body) in [(ANOSCH_HOME, &home), (SAM_HOME, &away)] {
            assert_eq!(server.report(address, body).await.0, StatusCode::OK);
        }
        let mut match_id = 0;
        for (address, body) in [(ANOSCH_HOME, &home), (SAM_HOME, &away)] {
            for number in 1..=3 {
                let answer = server
                    .report(address, &game(body.clone(), number, 3, 10))
                    .await
                    .1;
                match_id = answer["match_id"].as_i64().unwrap();
            }
        }
        let series = home["series"].as_i64().unwrap();

        // A replay with stats: ten rows as it is kept, one per character.
        let stats = sample();
        assert_eq!(
            server
                .replay(ANOSCH_HOME, anosch, series, 1, stats_replay(&stats))
                .await,
            (StatusCode::OK, json!({ "match_id": match_id }))
        );
        let characters: Vec<String> = sqlx::query_scalar(
            "SELECT concat_ws(' ', side, slot, role, character) FROM game_stats
             WHERE match_id = $1 AND game = 1 ORDER BY side DESC, slot",
        )
        .bind(match_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            characters,
            [
                "home 0 captain mario",
                "home 1 sidekick hammer_bro",
                "home 2 sidekick koopa",
                "home 3 sidekick dry_bones",
                "home 4 goalie kritter",
                "away 0 captain luigi",
                "away 1 sidekick shy_guy",
                "away 2 sidekick boo",
                "away 3 sidekick boo",
                "away 4 goalie kritter",
            ]
        );
        // Each team the same on its five rows.
        type Team = (String, String, i32, i32, String, String, String);
        let teams: Vec<Team> = sqlx::query_as(
            "SELECT DISTINCT side, captain, profile_id, opponent_profile_id, sidekick_1,
                             opponent_captain, result
             FROM game_stats WHERE match_id = $1 AND game = 1 ORDER BY side DESC",
        )
        .bind(match_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        let team = |side: &str,
                    captain: &str,
                    profile,
                    opponent,
                    sidekick: &str,
                    against: &str,
                    result: &str|
         -> Team {
            (
                side.into(),
                captain.into(),
                profile,
                opponent,
                sidekick.into(),
                against.into(),
                result.into(),
            )
        };
        assert_eq!(
            teams,
            [
                team("home", "mario", anosch, sam, "hammer_bro", "luigi", "loss"),
                team("away", "luigi", sam, anosch, "shy_guy", "mario", "win"),
            ]
        );
        // mode, stadium, build, rules, best_of, release, seconds, ending and goals.
        type Context = (
            String,
            String,
            Option<String>,
            Option<i64>,
            i32,
            String,
            i32,
            Option<String>,
            i32,
            i32,
        );
        let first: Context =
            sqlx::query_as(
                "SELECT mode, stadium, build, rules, best_of, release, seconds, ending, team_goals, opponent_goals
                 FROM game_stats WHERE match_id = $1 AND game = 1 AND side = 'home' AND slot = 0",
            )
            .bind(match_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            first,
            (
                "ranked".into(),
                "bowser_stadium".into(),
                Some("1.2.3+gabcdef123456".into()),
                Some(7),
                3,
                "R4QE".into(),
                220,
                Some("normal".into()),
                3,
                10
            )
        );
        // Each character's counters, in the game's order.
        let counts: Vec<(i32, i32, i32, i32, i32, i32, i32)> = sqlx::query_as(
            "SELECT high_charge_shots, regular_goals, skillshots, possession, mega_strikes, steals, stat_38
             FROM game_stats WHERE match_id = $1 AND game = 1 ORDER BY side DESC, slot",
        )
        .bind(match_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        let mut expected = vec![(0, 0, 0, 0, 0, 0, 0); 10];
        expected[0] = (7, 2, 0, 0, 0, 0, 0);
        expected[1].2 = 2;
        expected[4].3 = 902;
        expected[5].4 = 1;
        expected[7].6 = 5;
        expected[8].5 = 4;
        assert_eq!(counts, expected);
        // The settings and players it was played with.
        let settings: (String, i32, bool, String, Option<i32>, Option<String>) = sqlx::query_as(
            "SELECT limit_type, game_time, mega_strikes_on, environment_cheat, series_wins, name
             FROM game_stats WHERE match_id = $1 AND game = 1 AND side = 'away' AND slot = 0",
        )
        .bind(match_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            settings,
            (
                "time".into(),
                180,
                false,
                "power".into(),
                Some(0),
                Some("BKXO".into())
            )
        );
        // Its moments: Mario's shot, Luigi's goal, a banana.
        let moments: Vec<String> = sqlx::query_scalar(
            "SELECT concat_ws(' ', moment, side, character, stat, step, clock, goal_type,
                              assist_character, item, x, y, goal_line, profile_id)
             FROM game_moments WHERE match_id = $1 AND game = 1 ORDER BY moment",
        )
        .bind(match_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            moments,
            [
                format!("0 home mario high_charge_shots 120 2.25 12.5 -3.25 30.5 {anosch}"),
                format!("1 away luigi goals_for 500 10 one_timer boo 30.5 {sam}"),
                format!("2 home hammer_bro items 1500 30.5 banana -5 2 30.5 {anosch}"),
            ]
        );

        // Replays kept before are read in the background, the oldest first,
        // once they are a minute old; one gone from the folder adds nothing,
        // and every replay is read once.
        let replays = server.replays.as_ref().unwrap();
        let older = "2026/11/older.msc";
        std::fs::create_dir_all(folder.0.join("2026/11")).unwrap();
        std::fs::write(folder.0.join(older), stats_replay(&stats)).unwrap();
        for (number, file, age) in [
            (2, older, "2 minutes"),
            (3, "2026/11/gone.msc", "3 minutes"),
        ] {
            sqlx::query(
                "UPDATE replays SET side = 'home', file = $3, bytes = 1, steps = 1,
                        received_at = now() - $4::interval
                 WHERE match_id = $1 AND game = $2",
            )
            .bind(match_id)
            .bind(number)
            .bind(file)
            .bind(age)
            .execute(&pool)
            .await
            .unwrap();
        }
        assert_eq!(replays.read_pending_stats(&pool).await.unwrap(), (2, 10));
        assert_eq!(replays.read_pending_stats(&pool).await.unwrap(), (0, 0));
        let per_game: Vec<(i32, i64)> = sqlx::query_as(
            "SELECT game, count(*) FROM game_stats WHERE match_id = $1 GROUP BY game ORDER BY game",
        )
        .bind(match_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(per_game, [(1, 10), (2, 10)]);
        let moments: i64 =
            sqlx::query_scalar("SELECT count(*) FROM game_moments WHERE match_id = $1")
                .bind(match_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(moments, 6);
        let unread: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM replays WHERE match_id = $1 AND stats_read_at IS NULL",
        )
        .bind(match_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(unread, 0);

        // A friends' game keeps its stats, not its moments.
        sqlx::query("UPDATE online_matches SET mode = 'friends' WHERE match_id = $1")
            .bind(match_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO replays (match_id, game, side, file, bytes, steps, received_at)
             VALUES ($1, 4, 'home', $2, 1, 1, now() - interval '2 minutes')",
        )
        .bind(match_id)
        .bind(older)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(replays.read_pending_stats(&pool).await.unwrap(), (1, 10));
        let friends: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM game_stats WHERE match_id = $1 AND game = 4),
                    (SELECT count(*) FROM game_moments WHERE match_id = $1 AND game = 4)",
        )
        .bind(match_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(friends, (10, 0));

        // A replay without stats is read too, and adds nothing.
        let mut plain = start();
        plain["profile_id"] = json!(anosch);
        plain["series"] = json!(1_792_000_100);
        plain["replays"] = json!(true);
        assert_eq!(server.report(ANOSCH_HOME, &plain).await.0, StatusCode::OK);
        let other = server
            .report(ANOSCH_HOME, &game(plain.clone(), 1, 1, 0))
            .await
            .1["match_id"]
            .as_i64()
            .unwrap();
        let file = crate::replays::tests::replay("1.1.7", 9000, &[7; 50]);
        assert_eq!(
            server
                .replay(ANOSCH_HOME, anosch, 1_792_000_100, 1, file)
                .await
                .0,
            StatusCode::OK
        );
        let read: (i64, bool) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM game_stats WHERE match_id = $1),
                    (SELECT stats_read_at IS NOT NULL FROM replays WHERE match_id = $1 AND game = 1)",
        )
        .bind(other)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(read, (0, true));

        // A co-op set's game is read and keeps nothing (docs/profiles.md,
        // "Co-op against the CPU").
        let mut ids = Vec::new();
        for name in ["mario", "peach"] {
            let identity = crate::profiles::players::Identity {
                provider: "test",
                external_id: name,
                username: name,
                display_name: name,
                avatar_url: None,
            };
            ids.push(
                crate::profiles::players::sign_in(&pool, &identity)
                    .await
                    .unwrap(),
            );
        }
        crate::profiles::players::bind_wfc(&pool, ids[0], anosch)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO matches (kind, state, home, away, rule_set, rules, rules_hash,
                                  playing_at, coop)
             VALUES ('test', 'accepted', $1, $2, 'x', '{}', 'h', now() - interval '1 hour', true)",
        )
        .bind(ids[0])
        .bind(ids[1])
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO replays (match_id, game, side, file, bytes, steps, received_at)
             VALUES ($1, 5, 'home', $2, 1, 1, now() - interval '2 minutes')",
        )
        .bind(match_id)
        .bind(older)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(replays.read_pending_stats(&pool).await.unwrap(), (1, 0));
        let coop: (i64, bool) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM game_stats WHERE match_id = $1 AND game = 5),
                    (SELECT stats_read_at IS NOT NULL FROM replays WHERE match_id = $1 AND game = 5)",
        )
        .bind(match_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(coop, (0, true));
    }

    #[sqlx::test]
    async fn a_game_that_cannot_send_a_replay_is_never_asked(pool: PgPool) {
        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::All, &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let mut home = start();
        home["profile_id"] = json!(anosch);
        assert_eq!(server.report(ANOSCH_HOME, &home).await.0, StatusCode::OK);
        // A 1.1 game says nothing; a value that is not true counts as nothing.
        let answer = server
            .report(ANOSCH_HOME, &game(home.clone(), 1, 1, 0))
            .await
            .1;
        assert_eq!(answer.get("replay"), None);
        home["replays"] = json!("yes");
        let answer = server
            .report(ANOSCH_HOME, &game(home.clone(), 2, 1, 1))
            .await
            .1;
        assert_eq!(answer.get("replay"), None);
        let rows = sqlx::query_scalar!(r#"SELECT count(*) AS "count!" FROM replays"#)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[sqlx::test]
    async fn all_takes_every_game_and_ranked_every_ranked_one(pool: PgPool) {
        // With `all`, a friends' game that broke off too.
        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::All, &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let mut friends = start();
        friends["profile_id"] = json!(anosch);
        friends["mode"] = json!("friends");
        friends["replays"] = json!(true);
        assert_eq!(server.report(ANOSCH_HOME, &friends).await.0, StatusCode::OK);
        let mut broken = game(friends.clone(), 1, 0, 0);
        broken["game"]["ending"] = json!("desync");
        let answer = server.report(ANOSCH_HOME, &broken).await.1;
        assert_eq!(answer["replay"], json!(true));

        // With `ranked`, the ranked games that ended normally, whoever plays.
        let server = Server {
            gpcm: server.gpcm.clone(),
            ..Server::new(pool.clone()).with_replays(Games::Ranked, &folder.0)
        };
        let answer = server
            .report(ANOSCH_HOME, &game(friends.clone(), 2, 1, 0))
            .await
            .1;
        assert_eq!(answer.get("replay"), None);
        let mut ranked = friends.clone();
        ranked["mode"] = json!("ranked");
        ranked["series"] = json!(1_792_000_100);
        assert_eq!(server.report(ANOSCH_HOME, &ranked).await.0, StatusCode::OK);
        let mut lost = game(ranked.clone(), 1, 0, 0);
        lost["game"]["ending"] = json!("disconnect");
        let answer = server.report(ANOSCH_HOME, &lost).await.1;
        assert_eq!(answer.get("replay"), None);
        let answer = server.report(ANOSCH_HOME, &game(ranked, 2, 1, 0)).await.1;
        assert_eq!(answer["replay"], json!(true));
        let rows = sqlx::query!("SELECT game, home_place, away_place FROM replays ORDER BY game")
            .fetch_all(&pool)
            .await
            .unwrap();
        let rows: Vec<_> = rows
            .iter()
            .map(|row| (row.game, row.home_place, row.away_place))
            .collect();
        assert_eq!(rows, [(1, None, None), (2, None, None)]);
    }

    /// A single elimination of Mario (Anosch's WFC profile) and Luigi
    /// (Sam's), started: its one set, a best of three, and the two players.
    async fn tournament_set(pool: &PgPool, anosch: i32, sam: i32) -> (i64, i64, i64) {
        use crate::profiles::{
            players::{self, Identity},
            rules,
            tournaments::{bracket::Format, store},
        };
        let mut ids = Vec::new();
        for (name, profile) in [("Mario", anosch), ("Luigi", sam)] {
            let id = name.to_lowercase();
            let player = players::sign_in(
                pool,
                &Identity {
                    provider: "test",
                    external_id: &id,
                    username: name,
                    display_name: name,
                    avatar_url: None,
                },
            )
            .await
            .unwrap();
            players::bind_wfc(pool, player, profile).await.unwrap();
            ids.push(player);
        }
        let rule_set = rules::list(pool)
            .await
            .unwrap()
            .into_iter()
            .find(|set| set.name == "Competitive")
            .unwrap();
        let tournament = store::create(
            pool,
            &store::NewTournament {
                name: "Cup".into(),
                organizer: None,
                format: Format::Single,
                rule_set,
                best_of: 3,
                semifinals_best_of: 3,
                finals_best_of: 3,
                max_entrants: None,
                registration_ends_at: None,
                starts_at: None,
            },
        )
        .await
        .unwrap();
        for &player in &ids {
            store::join(pool, tournament, player)
                .await
                .unwrap()
                .unwrap();
        }
        store::start(pool, tournament, store::Seeding::Joined)
            .await
            .unwrap()
            .unwrap();
        let set = store::sets(pool, tournament).await.unwrap().remove(0);
        assert_eq!((set.home, set.away), (Some(ids[0]), Some(ids[1])));
        (set.id, ids[0], ids[1])
    }

    impl Server {
        /// A best of one of Anosch and Sam, `sam_home` or not, as series
        /// `series` of both: its match.
        async fn best_of_one(&self, anosch: i32, sam: i32, series: i64, sam_home: bool) -> i64 {
            let side = |home: bool| if home { "home" } else { "away" };
            let mut theirs = Vec::new();
            for (profile, mii, other, home) in [
                (anosch, "Anosch", "Sam", !sam_home),
                (sam, "Sam", "Anosch", sam_home),
            ] {
                let mut body = start();
                body["profile_id"] = json!(profile);
                body["series"] = json!(series);
                body["mode"] = json!("friends");
                body["best_of"] = json!(1);
                body["side"] = json!(side(home));
                body["mii"] = json!(mii);
                body["opponent_mii"] = json!(other);
                body["replays"] = json!(true);
                theirs.push(body);
            }
            let (anosch_home, sam_home_address) = (ANOSCH_HOME, SAM_HOME);
            let match_id = self.report(anosch_home, &theirs[0]).await.1["match_id"]
                .as_i64()
                .unwrap();
            assert_eq!(
                self.report(sam_home_address, &theirs[1]).await.1["match_id"],
                json!(match_id)
            );
            match_id
        }

        /// Both games of `match_id`'s series `series` report its one game
        /// `home`-`away` and the end.
        async fn finish_best_of_one(
            &self,
            anosch: i32,
            sam: i32,
            series: i64,
            sam_home: bool,
            home: i32,
            away: i32,
        ) {
            let side = |home: bool| if home { "home" } else { "away" };
            for (profile, mii, other, at_home, address) in [
                (anosch, "Anosch", "Sam", !sam_home, ANOSCH_HOME),
                (sam, "Sam", "Anosch", sam_home, SAM_HOME),
            ] {
                let mut body = start();
                body["profile_id"] = json!(profile);
                body["series"] = json!(series);
                body["mode"] = json!("friends");
                body["best_of"] = json!(1);
                body["side"] = json!(side(at_home));
                body["mii"] = json!(mii);
                body["opponent_mii"] = json!(other);
                body["replays"] = json!(true);
                assert_eq!(
                    self.report(address, &game(body.clone(), 1, home, away))
                        .await
                        .0,
                    StatusCode::OK
                );
                assert_eq!(
                    self.report(address, &end(body, "decided", "decided"))
                        .await
                        .0,
                    StatusCode::OK
                );
            }
        }

        /// A spectator of tournament set `set_id` with `ticket`.
        async fn watch_set(&self, set_id: i64, ticket: &str) -> (StatusCode, Body) {
            self.watch_path(&format!("/api/v1/wfc/streams/sets/{set_id}"), ticket)
                .await
        }

        /// One who comes back after losing the connection in game `from`
        /// (`<match>.<game>`).
        async fn watch_set_from(
            &self,
            set_id: i64,
            ticket: &str,
            from: &str,
        ) -> (StatusCode, Body) {
            self.watch_path(
                &format!("/api/v1/wfc/streams/sets/{set_id}?from={from}"),
                ticket,
            )
            .await
        }

        async fn watch_path(&self, path: &str, ticket: &str) -> (StatusCode, Body) {
            let app = router(
                self.pool.clone(),
                self.gpcm.clone(),
                self.replays.clone(),
                self.streams.clone(),
            )
            .layer(MockConnectInfo(SocketAddr::from(([192, 0, 2, 1], 51000))));
            let request = Request::get(path)
                .header(header::AUTHORIZATION, format!("Bearer {ticket}"))
                .body(Body::empty())
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            (response.status(), response.into_body())
        }

        /// What a spectator of tournament set `set_id` with `ticket` shows.
        async fn watch_set_info(&self, set_id: i64, ticket: &str) -> (StatusCode, Value) {
            let app = router(
                self.pool.clone(),
                self.gpcm.clone(),
                self.replays.clone(),
                self.streams.clone(),
            )
            .layer(MockConnectInfo(SocketAddr::from(([192, 0, 2, 1], 51000))));
            let request = Request::get(format!("/api/v1/wfc/streams/sets/{set_id}/info"))
                .header(header::AUTHORIZATION, format!("Bearer {ticket}"))
                .body(Body::empty())
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            (status, serde_json::from_slice(&bytes).unwrap())
        }
    }

    /// A set stream's game frame: the game's number in the stream, its
    /// number in the set, whether the set's away player is at home, and the
    /// online match and its game.
    fn set_game(followed: u32, number: u32, flipped: bool, match_id: i64) -> (u8, Vec<u8>) {
        set_frame(followed, number, u8::from(flipped), match_id)
    }

    /// The same for a game of the set's recording.
    fn recorded_game(followed: u32, number: u32, flipped: bool, match_id: i64) -> (u8, Vec<u8>) {
        set_frame(
            followed,
            number,
            streams::GAME_RECORDED | u8::from(flipped),
            match_id,
        )
    }

    fn set_frame(followed: u32, number: u32, flags: u8, match_id: i64) -> (u8, Vec<u8>) {
        let mut payload = followed.to_le_bytes().to_vec();
        payload.extend_from_slice(&number.to_le_bytes());
        payload.push(flags);
        payload.extend_from_slice(&match_id.to_le_bytes());
        payload.extend_from_slice(&1u32.to_le_bytes());
        (streams::FRAME_GAME, payload)
    }

    /// Reads the rest of a stream: it ends (keepalives only before).
    async fn ends(body: Body) {
        let mut chunks = body.into_data_stream();
        let ended = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            while let Some(chunk) = futures_util::StreamExt::next(&mut chunks).await {
                let chunk = chunk.unwrap();
                assert_eq!(chunk[0], streams::FRAME_KEEPALIVE);
            }
        })
        .await;
        assert!(ended.is_ok(), "the stream ends");
    }

    #[sqlx::test]
    async fn a_spectator_of_a_tournament_set_follows_its_best_of_ones_in_either_order(
        pool: PgPool,
    ) {
        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::All, &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        let streams = server.streams.clone().unwrap();
        // Anosch and Sam played each other before: not the set's.
        let before = server.best_of_one(anosch, sam, 1_792_000_000, false).await;
        streams.feed(before, 1, 0, b"earlier").unwrap();
        streams.end(before, 1);
        server
            .finish_best_of_one(anosch, sam, 1_792_000_000, false, 5, 0)
            .await;
        sqlx::query!(
            "UPDATE online_matches SET started_at = now() - interval '1 hour' WHERE match_id = $1",
            before
        )
        .execute(&pool)
        .await
        .unwrap();
        let (set_id, _mario, _luigi) = tournament_set(&pool, anosch, sam).await;

        // A ticket of the set, not of a match of the same number.
        let ticket = streams.set_ticket(set_id, streams::now());
        let (status, _) = server.watch(set_id, &ticket).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let wrong = streams.ticket(set_id, streams::now());
        assert_eq!(
            server.watch_set(set_id, &wrong).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            server.watch_set_info(set_id, &wrong).await.0,
            StatusCode::FORBIDDEN
        );

        // Before their first game: the players and the set's best of.
        let (status, info) = server.watch_set_info(set_id, &ticket).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            (
                &info["home"]["name"],
                &info["away"]["name"],
                &info["best_of"]
            ),
            (&json!("Mario"), &json!("Luigi"), &json!(3)),
            "{info}"
        );
        assert_eq!((&info["games"], &info["over"]), (&json!([]), &json!(false)));
        assert_eq!(info["tournament"]["name"], json!("Cup"));
        let (status, mut body) = server.watch_set(set_id, &ticket).await;
        assert_eq!(status, StatusCode::OK);

        // Game 1: Sam's game hosts it, so Luigi (the set's away player) is
        // at home. Luigi wins.
        let first = server.best_of_one(anosch, sam, 1_792_000_100, true).await;
        streams.feed(first, 1, 0, b"one").unwrap();
        assert_eq!(
            frames(&mut body, 2).await,
            [
                set_game(1, 1, true, first),
                (streams::FRAME_DATA, b"one".to_vec())
            ]
        );
        streams.end(first, 1);
        server
            .finish_best_of_one(anosch, sam, 1_792_000_100, true, 3, 1)
            .await;
        assert_eq!(
            frames(&mut body, 1).await,
            [(streams::FRAME_END, Vec::new())]
        );

        // Game 2, the other way round: Mario wins.
        let second = server.best_of_one(anosch, sam, 1_792_000_200, false).await;
        streams.feed(second, 1, 0, b"two").unwrap();
        assert_eq!(
            frames(&mut body, 2).await,
            [
                set_game(2, 2, false, second),
                (streams::FRAME_DATA, b"two".to_vec())
            ]
        );
        streams.end(second, 1);
        server
            .finish_best_of_one(anosch, sam, 1_792_000_200, false, 2, 0)
            .await;
        assert_eq!(
            frames(&mut body, 1).await,
            [(streams::FRAME_END, Vec::new())]
        );

        // The set counts them by player: 1-1, in its places.
        let info = server.watch_set_info(set_id, &ticket).await.1;
        assert_eq!(
            info["games"],
            json!([
                {"number": 1, "score": {"home": 1, "away": 3}, "winner": "away"},
                {"number": 2, "score": {"home": 2, "away": 0}, "winner": "home"},
            ])
        );

        // A spectator who comes now waits for game 3, without the games over.
        let (_, mut late) = server.watch_set(set_id, &ticket).await;
        // One who lost the connection in game 1 gets it again (Recharged
        // takes what it had not), and game 2, which it missed.
        let (status, mut back) = server
            .watch_set_from(set_id, &ticket, &format!("{first}.1"))
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            frames(&mut back, 6).await,
            [
                set_game(1, 1, true, first),
                (streams::FRAME_DATA, b"one".to_vec()),
                (streams::FRAME_END, Vec::new()),
                set_game(2, 2, false, second),
                (streams::FRAME_DATA, b"two".to_vec()),
                (streams::FRAME_END, Vec::new()),
            ]
        );

        // Game 3 decides it; then the stream is over.
        let third = server.best_of_one(anosch, sam, 1_792_000_300, true).await;
        streams.feed(third, 1, 0, b"three").unwrap();
        assert_eq!(
            frames(&mut body, 2).await,
            [
                set_game(3, 3, true, third),
                (streams::FRAME_DATA, b"three".to_vec())
            ]
        );
        assert_eq!(
            frames(&mut late, 2).await,
            [
                set_game(1, 3, true, third),
                (streams::FRAME_DATA, b"three".to_vec())
            ]
        );
        assert_eq!(
            frames(&mut back, 2).await,
            [
                set_game(3, 3, true, third),
                (streams::FRAME_DATA, b"three".to_vec())
            ]
        );
        streams.end(third, 1);
        server
            .finish_best_of_one(anosch, sam, 1_792_000_300, true, 0, 4)
            .await;
        assert_eq!(
            frames(&mut body, 1).await,
            [(streams::FRAME_END, Vec::new())]
        );
        let mut chunks = body.into_data_stream();
        let ended = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            while let Some(chunk) = futures_util::StreamExt::next(&mut chunks).await {
                let chunk = chunk.unwrap();
                assert_eq!(chunk[0], streams::FRAME_KEEPALIVE);
            }
        })
        .await;
        assert!(ended.is_ok(), "the stream ends with the set");
        let info = server.watch_set_info(set_id, &ticket).await.1;
        assert_eq!(
            (&info["over"], info["games"].as_array().unwrap().len()),
            (&json!(true), 3)
        );
    }

    impl Server {
        /// The launcher's Live page asks for its list.
        async fn live(&self) -> Value {
            self.live_at("/api/v1/wfc/live").await
        }

        async fn live_at(&self, path: &str) -> Value {
            let (status, list) = self.get(path, [192, 0, 2, 50]).await;
            assert_eq!(status, StatusCode::OK, "{list}");
            list
        }

        /// A spectator at `address` follows `link`, a Live page's Watch link:
        /// the status, and the body to read frames from (or the refusal).
        async fn tune_in(&self, link: &str, address: [u8; 4]) -> (StatusCode, Body) {
            let (path, query) = link
                .strip_prefix("recharged://")
                .unwrap()
                .split_once('?')
                .unwrap();
            let ticket = query
                .split('&')
                .find_map(|pair| pair.strip_prefix("ticket="))
                .unwrap();
            let path = match path.split_once('/').unwrap() {
                ("watch", id) => format!("/api/v1/wfc/streams/{id}"),
                ("watch-set", id) => format!("/api/v1/wfc/streams/sets/{id}"),
                other => panic!("{other:?}"),
            };
            let app = router(
                self.pool.clone(),
                self.gpcm.clone(),
                self.replays.clone(),
                self.streams.clone(),
            )
            .layer(MockConnectInfo(SocketAddr::from((address, 51000))));
            let request = Request::get(path)
                .header(header::AUTHORIZATION, format!("Bearer {ticket}"))
                .body(Body::empty())
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            (response.status(), response.into_body())
        }
    }

    /// The error a refusal answers.
    async fn refusal(body: Body) -> String {
        let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
        let answer: Value = serde_json::from_slice(&bytes).unwrap();
        answer["error"].as_str().unwrap().to_owned()
    }

    #[sqlx::test]
    async fn the_live_page_lists_ranked_streams_whose_spectators_take_seats(pool: PgPool) {
        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::All, &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        let streams = server.streams.clone().unwrap();
        assert_eq!(server.live().await["games"], json!([]));

        // A RANKED best of three, in its first game.
        let mut home = start();
        home["profile_id"] = json!(anosch);
        home["replays"] = json!(true);
        let match_id = server.report(ANOSCH_HOME, &home).await.1["match_id"]
            .as_i64()
            .unwrap();
        let mut away = as_sam(sam);
        away["replays"] = json!(true);
        assert_eq!(
            server.report(SAM_HOME, &away).await.1["match_id"],
            json!(match_id)
        );
        // Not before it streams.
        assert_eq!(server.live().await["games"], json!([]));
        streams.feed(match_id, 1, 0, b"one").unwrap();

        // A friends' match streams too, but is not for everyone.
        let kim_home = [203, 0, 113, 9];
        let kim = server.log_in(3, "Kim", kim_home).await;
        let mut friends = start();
        friends["profile_id"] = json!(kim);
        friends["series"] = json!(1_792_000_500);
        friends["mode"] = json!("friends");
        friends["mii"] = json!("Kim");
        friends["opponent_mii"] = json!("Lou");
        let friends_match = server.report(kim_home, &friends).await.1["match_id"]
            .as_i64()
            .unwrap();
        streams.feed(friends_match, 1, 0, b"theirs").unwrap();

        let list = server.live().await;
        let games = list["games"].as_array().unwrap();
        assert_eq!(games.len(), 1, "{list}");
        let game = &games[0];
        assert_eq!(
            (
                &game["kind"],
                &game["match"],
                &game["set"],
                &game["best_of"]
            ),
            (&json!("ranked"), &json!(match_id), &json!(null), &json!(3)),
            "{game}"
        );
        assert_eq!(
            (&game["home"]["captain"], &game["home"]["sidekicks"]),
            (&json!("mario"), &json!(["toad", "koopa", "boo"])),
            "{game}"
        );
        assert_eq!(
            (&game["away"]["captain"], &game["away"]["sidekicks"]),
            (&json!("bowser"), &json!(["birdo", "boo", "dry_bones"])),
            "{game}"
        );
        assert_eq!(game["series"], json!({"home": 0, "away": 0}));
        // Game 1 streams, no goal told yet.
        assert_eq!(
            game["game"],
            json!({"number": 1, "score": {"home": 0, "away": 0}})
        );
        assert_eq!(
            (&game["watching"], &game["seats"], &game["full"]),
            (&json!(0), &json!(null), &json!(false))
        );
        assert_eq!(
            list["seats"],
            json!({"taken": 0, "total": null, "stopped": false})
        );
        let link = game["watch"].as_str().unwrap().to_owned();
        assert!(
            link.starts_with(&format!("recharged://watch/{match_id}?ticket=")),
            "{link}"
        );
        // Its goals as a side's game tells them.
        let mut score = home.clone();
        score["event"] = json!("score");
        score["game"] = json!({"number": 1, "score": {"home": 1, "away": 0}});
        assert_eq!(server.report(ANOSCH_HOME, &score).await.0, StatusCode::OK);
        assert_eq!(
            server.live().await["games"][0]["game"],
            json!({"number": 1, "score": {"home": 1, "away": 0}})
        );
        assert!(link.ends_with("&release=R4QE"), "{link}");

        // The link is anyone's, for this match alone and not the dashboard's
        // kept replays.
        let (status, mut first) = server.tune_in(&link, [192, 0, 2, 10]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(frames(&mut first, 1).await[0].0, streams::FRAME_GAME);
        let other = link.replace(
            &format!("watch/{match_id}"),
            &format!("watch/{friends_match}"),
        );
        assert_eq!(
            server.tune_in(&other, [192, 0, 2, 11]).await.0,
            StatusCode::FORBIDDEN
        );
        let ticket = link
            .split("ticket=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap();
        assert_eq!(
            server.kept(match_id, 1, Some(ticket)).await.0,
            StatusCode::FORBIDDEN
        );
        let list = server.live().await;
        assert_eq!(list["games"][0]["watching"], json!(1));
        assert_eq!(list["seats"]["taken"], json!(1));

        // One seat a game: the next spectator is turned away, but one more
        // connection of the same address takes its own seat over, and the
        // dashboard always watches.
        streams.seats.set_limits(streams::SeatLimits {
            per_stream: Some(1),
            ..Default::default()
        });
        let list = server.live().await;
        assert_eq!(
            (&list["games"][0]["seats"], &list["games"][0]["full"]),
            (&json!(1), &json!(true))
        );
        let (status, body) = server.tune_in(&link, [192, 0, 2, 12]).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(refusal(body).await.contains("seat"));
        let (status, mut again) = server.tune_in(&link, [192, 0, 2, 10]).await;
        assert_eq!(status, StatusCode::OK);
        // The old connection gives its seat up.
        ends(first).await;
        assert_eq!(frames(&mut again, 1).await[0].0, streams::FRAME_GAME);
        assert_eq!(server.live().await["games"][0]["watching"], json!(1));
        let admin = streams.ticket(match_id, streams::now());
        let (status, mut watching) = server.watch(match_id, &admin).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(frames(&mut watching, 1).await[0].0, streams::FRAME_GAME);
        assert_eq!(server.live().await["games"][0]["watching"], json!(1));
        assert_eq!(streams.seats.counts().admins, 1, "the admin's is counted");

        // A seat frees when its spectator leaves.
        drop(again);
        tokio::task::yield_now().await;
        let list = server.live().await;
        assert_eq!(
            (&list["games"][0]["watching"], &list["games"][0]["full"]),
            (&json!(0), &json!(false))
        );
        let (status, held) = server.tune_in(&link, [192, 0, 2, 12]).await;
        assert_eq!(status, StatusCode::OK);

        // A lower limit, applied now: the newest spectator over it goes,
        // the admin stays.
        streams.apply_limits(streams::SeatLimits::default());
        let (status, mut newer) = server.tune_in(&link, [192, 0, 2, 13]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(frames(&mut newer, 1).await[0].0, streams::FRAME_GAME);
        assert_eq!(streams.seats.trim(), 0, "no limit, nobody over it");
        streams.apply_limits(streams::SeatLimits {
            per_stream: Some(1),
            ..Default::default()
        });
        assert_eq!(streams.seats.trim(), 1);
        ends(newer).await;
        assert_eq!(server.live().await["games"][0]["watching"], json!(1));

        // An owner stops the streams: every live stream ends, cleanly (the
        // admin's too), the next spectator is told why, and the list says
        // so; an admin still watches.
        streams.apply_limits(streams::SeatLimits::default());
        assert_eq!(streams.seats.set_paused(true), 2);
        ends(held).await;
        ends(watching).await;
        let (status, body) = server.tune_in(&link, [192, 0, 2, 12]).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(refusal(body).await.contains("paused"));
        let list = server.live().await;
        assert_eq!(
            (&list["seats"]["stopped"], &list["games"][0]["full"]),
            (&json!(true), &json!(true))
        );
        assert_eq!(server.watch(match_id, &admin).await.0, StatusCode::OK);
        streams.seats.set_paused(false);
        let (status, _held) = server.tune_in(&link, [192, 0, 2, 12]).await;
        assert_eq!(status, StatusCode::OK);
    }

    /// `start` before it: the series comes, `phase`; or, with none, it does
    /// not after all.
    fn coming(start: &Value, phase: Option<&str>) -> String {
        let mut body = start.clone();
        body["event"] = json!(phase.map_or("gone", |_| "coming"));
        if let Some(phase) = phase {
            body["phase"] = json!(phase);
        }
        body.to_string()
    }

    const COMING: &str = "/api/v1/wfc/streams/coming";

    #[sqlx::test]
    async fn a_ranked_match_is_watched_before_its_kickoff(pool: PgPool) {
        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::Ranked, &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        let mut home = start();
        home["profile_id"] = json!(anosch);
        home["replays"] = json!(true);
        let mut away = as_sam(sam);
        away["replays"] = json!(true);

        // Only from its own login, and only what says how far it is.
        let captains = coming(&home, Some("captains"));
        assert_eq!(
            server.post_to(COMING, SAM_HOME, captains.clone()).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            server
                .post_to(COMING, ANOSCH_HOME, home.to_string())
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        // A friends' match streams for nobody: the server notes nothing.
        let mut friends = home.clone();
        friends["mode"] = json!("friends");
        let answer = server
            .post_to(COMING, ANOSCH_HOME, coming(&friends, Some("captains")))
            .await;
        assert_eq!(answer, (StatusCode::OK, json!({})));

        // Both sides chose their captains: one match, for the launchers whose
        // Recharged waits for its stream.
        let (status, answer) = server.post_to(COMING, ANOSCH_HOME, captains).await;
        assert_eq!((status, &answer["stream"]), (StatusCode::OK, &json!(true)));
        let match_id = answer["match_id"].as_i64().unwrap();
        let (_, answer) = server
            .post_to(COMING, SAM_HOME, coming(&away, Some("captains")))
            .await;
        assert_eq!(answer["match_id"], json!(match_id));
        assert_eq!(server.live().await["games"], json!([]));
        let list = server.live_at("/api/v1/wfc/live?coming=1").await;
        let game = &list["games"][0];
        assert_eq!(
            (&game["match"], &game["coming"], &game["game"]),
            (&json!(match_id), &json!("captains"), &json!(null)),
            "{list}"
        );
        assert_eq!(
            (&game["home"]["name"], &game["away"]["captain"]),
            (&json!("Anosch"), &json!("bowser")),
            "{list}"
        );
        assert_eq!(list["games"].as_array().unwrap().len(), 1);

        // A spectator joins now and waits.
        let link = game["watch"].as_str().unwrap().to_owned();
        let (status, mut body) = server.tune_in(&link, [192, 0, 2, 10]).await;
        assert_eq!(status, StatusCode::OK);
        let ticket = server
            .streams
            .as_ref()
            .unwrap()
            .ticket(match_id, streams::now());
        let (status, info) = server.watch_info(match_id, Some(&ticket)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            (&info["state"], &info["home"]["mii"], &info["games"]),
            (&json!("coming"), &json!("Anosch"), &json!([])),
            "{info}"
        );

        // The match loads: its stream begins before any start is reported,
        // and every launcher lists it.
        server
            .post_to(COMING, SAM_HOME, coming(&away, Some("loading")))
            .await;
        let streams = server.streams.clone().unwrap();
        streams
            .feed(match_id, 1, 0, b"a game's first bytes")
            .unwrap();
        assert_eq!(
            frames(&mut body, 2).await,
            [
                (streams::FRAME_GAME, 1u32.to_le_bytes().to_vec()),
                (streams::FRAME_DATA, b"a game's first bytes".to_vec()),
            ]
        );
        let list = server.live().await;
        assert_eq!(
            (&list["games"][0]["coming"], &list["games"][0]["game"]),
            (
                &json!("loading"),
                &json!({"number": 1, "score": {"home": 0, "away": 0}})
            ),
            "{list}"
        );

        let (status, answer) = server
            .stream(SAM_HOME, sam, 1_792_000_002, 1, 0, b"a game's first bytes")
            .await;
        assert_eq!(
            (status, &answer["match_id"]),
            (StatusCode::OK, &json!(match_id)),
            "the game may stream before its start"
        );

        // The kickoff: both starts open the match under its number.
        for (address, body) in [(SAM_HOME, &away), (ANOSCH_HOME, &home)] {
            let answer = server.report(address, body).await.1;
            assert_eq!(answer["match_id"], json!(match_id), "{answer}");
            assert_eq!(answer["stream"], json!(true));
        }
        assert_eq!(
            sqlx::query_scalar!("SELECT match_id FROM online_matches")
                .fetch_all(&pool)
                .await
                .unwrap(),
            [match_id]
        );
        let list = server.live().await;
        assert_eq!(list["games"].as_array().unwrap().len(), 1, "{list}");
        assert_eq!(list["games"][0]["match"], json!(match_id), "{list}");
        assert_eq!(list["games"][0].get("coming"), None, "{list}");
    }

    #[sqlx::test]
    async fn a_match_that_does_not_come_ends_for_its_spectators(pool: PgPool) {
        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::Ranked, &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let mut home = start();
        home["profile_id"] = json!(anosch);
        home["replays"] = json!(true);
        let (_, answer) = server
            .post_to(COMING, ANOSCH_HOME, coming(&home, Some("loading")))
            .await;
        let match_id = answer["match_id"].as_i64().unwrap();
        let streams = server.streams.clone().unwrap();
        streams.feed(match_id, 1, 0, b"setup").unwrap();
        let ticket = streams.ticket(match_id, streams::now());
        let (_, mut body) = server.watch(match_id, &ticket).await;
        assert_eq!(frames(&mut body, 2).await.len(), 2);

        let (status, _) = server
            .post_to(COMING, ANOSCH_HOME, coming(&home, None))
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            frames(&mut body, 1).await,
            [(streams::FRAME_END, Vec::new())]
        );
        ends(body).await;
        assert_eq!(
            server.watch_info(match_id, Some(&ticket)).await.0,
            StatusCode::NOT_FOUND
        );
        let list = server.live_at("/api/v1/wfc/live?coming=1").await;
        assert_eq!(list["games"], json!([]));

        // Played after all, as a match of its own.
        let answer = server.report(ANOSCH_HOME, &home).await.1;
        assert!(answer["match_id"].as_i64().unwrap() > match_id);
    }

    /// The Live page lists a set between friends its players made viewable
    /// (docs/profiles.md, "Viewable sets") from its captains on, and its
    /// replays are asked for, on a server that keeps ranked games' only; a
    /// private set's match, and one of the two from before the set, it does
    /// not.
    #[sqlx::test]
    async fn a_viewable_set_is_watched_as_a_friendly(pool: PgPool) {
        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::Ranked, &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        sqlx::query("INSERT INTO players (display_name) VALUES ('Anosch'), ('Sam')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO player_wfc_profiles (profile_id, player_id) VALUES ($1, 1), ($2, 2)",
        )
        .bind(anosch)
        .bind(sam)
        .execute(&pool)
        .await
        .unwrap();
        let streams = server.streams.clone().unwrap();
        let sides = |series: i64| {
            let mut home = start();
            home["profile_id"] = json!(anosch);
            let mut away = as_sam(sam);
            for body in [&mut home, &mut away] {
                body["mode"] = json!("friends");
                body["series"] = json!(series);
                body["replays"] = json!(true);
            }
            (home, away)
        };
        let set = async |viewable: bool| {
            sqlx::query("UPDATE matches SET state = 'finished', updated_at = now()")
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO matches (kind, state, home, away, rule_set, rules, rules_hash,
                                      viewable, playing_at)
                 VALUES ('test', 'accepted', 1, 2, 'x', '{}', 'h', $1, now())",
            )
            .bind(viewable)
            .execute(&pool)
            .await
            .unwrap();
        };
        // What the Live page lists, freshly looked up.
        let listed = async || {
            streams.forget_shared();
            server.live_at("/api/v1/wfc/live?coming=1").await["games"].clone()
        };

        // A match from before the set, still said to be played.
        let (home, _) = sides(1_792_000_000);
        let before = server.report(ANOSCH_HOME, &home).await.1["match_id"]
            .as_i64()
            .unwrap();
        streams.feed(before, 1, 0, b"before").unwrap();

        // A private set: nobody is told to stream.
        set(false).await;
        let (home, _) = sides(1_792_000_100);
        let answer = server
            .post_to(COMING, ANOSCH_HOME, coming(&home, Some("captains")))
            .await;
        assert_eq!(answer, (StatusCode::OK, json!({})));
        assert_eq!(listed().await, json!([]));

        // The viewable one: from the captains on, then as it streams.
        set(true).await;
        let (home, away) = sides(1_792_000_200);
        let mut match_id = 0;
        for (address, body) in [(ANOSCH_HOME, &home), (SAM_HOME, &away)] {
            let (_, answer) = server
                .post_to(COMING, address, coming(body, Some("captains")))
                .await;
            assert_eq!(answer["stream"], json!(true), "{answer}");
            match_id = answer["match_id"].as_i64().unwrap();
            let games = listed().await;
            assert_eq!(games.as_array().unwrap().len(), 1, "{games}");
            assert_eq!(
                (
                    &games[0]["kind"],
                    &games[0]["match"],
                    &games[0]["coming"],
                    &games[0]["set"]
                ),
                (
                    &json!("friendly"),
                    &json!(match_id),
                    &json!("captains"),
                    &json!(null)
                ),
                "{games}"
            );
        }
        for (address, body) in [(ANOSCH_HOME, &home), (SAM_HOME, &away)] {
            let answer = server.report(address, body).await.1;
            assert_eq!(answer["match_id"], json!(match_id), "{answer}");
            assert_eq!(answer["stream"], json!(true), "{answer}");
        }
        streams.feed(match_id, 1, 0, b"theirs").unwrap();
        let games = listed().await;
        assert_eq!(games.as_array().unwrap().len(), 1, "{games}");
        assert_eq!(
            (&games[0]["kind"], &games[0]["match"], &games[0]["game"]),
            (
                &json!("friendly"),
                &json!(match_id),
                &json!({"number": 1, "score": {"home": 0, "away": 0}})
            )
        );
        let link = games[0]["watch"].as_str().unwrap().to_owned();
        let (status, mut body) = server.tune_in(&link, [192, 0, 2, 10]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(frames(&mut body, 1).await[0].0, streams::FRAME_GAME);

        // Its replay is asked for, though only ranked games' are kept.
        let answer = server.report(ANOSCH_HOME, &game(home, 1, 2, 1)).await.1;
        assert_eq!(answer["replay"], json!(true), "{answer}");

        // The next set is private again.
        set(false).await;
        let (home, away) = sides(1_792_000_300);
        let mut match_id = 0;
        for (address, body) in [(ANOSCH_HOME, &home), (SAM_HOME, &away)] {
            match_id = server.report(address, body).await.1["match_id"]
                .as_i64()
                .unwrap();
        }
        streams.feed(match_id, 1, 0, b"private").unwrap();
        assert_eq!(listed().await, json!([]));
        let answer = server.report(ANOSCH_HOME, &game(home, 1, 2, 1)).await.1;
        assert_eq!(answer.get("replay"), None, "{answer}");
    }

    /// The players of a tournament set are about to play its next game: the
    /// Live page lists the set, and its spectators get the game from before
    /// the kickoff on.
    #[sqlx::test]
    async fn a_set_s_next_game_is_watched_before_its_kickoff(pool: PgPool) {
        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::Ranked, &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        let (set_id, _mario, _luigi) = tournament_set(&pool, anosch, sam).await;
        let streams = server.streams.clone().unwrap();

        // Sam, the set's away player, hosts: at home in the match.
        let mut home = as_sam(sam);
        home["side"] = json!("home");
        let mut away = start();
        away["profile_id"] = json!(anosch);
        away["side"] = json!("away");
        let mut match_id = 0;
        for (address, body) in [(SAM_HOME, &mut home), (ANOSCH_HOME, &mut away)] {
            body["mode"] = json!("friends");
            body["best_of"] = json!(1);
            body["replays"] = json!(true);
            let (_, answer) = server
                .post_to(COMING, address, coming(body, Some("captains")))
                .await;
            assert_eq!(answer["stream"], json!(true), "{answer}");
            match_id = answer["match_id"].as_i64().unwrap();
        }
        let list = server.live().await;
        let game = &list["games"][0];
        assert_eq!(
            (&game["set"], &game["coming"], &game["game"]),
            (&json!(set_id), &json!("captains"), &json!(null)),
            "{list}"
        );
        assert_eq!(
            (&game["home"]["name"], &game["home"]["captain"]),
            (&json!("Mario"), &json!("bowser")),
            "{list}"
        );

        let ticket = streams.set_ticket(set_id, streams::now());
        let (_, mut body) = server.watch_set(set_id, &ticket).await;
        let watching = tokio::spawn(async move { frames(&mut body, 2).await });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        streams.feed(match_id, 1, 0, b"setup").unwrap();
        let seen = watching.await.unwrap();
        assert_eq!(seen[0].0, streams::FRAME_GAME);
        // The set's game 1, its places turned round.
        assert_eq!(seen[0].1[4..9], [1, 0, 0, 0, streams::GAME_FLIPPED]);
        assert_eq!(seen[1], (streams::FRAME_DATA, b"setup".to_vec()));
    }

    #[sqlx::test]
    async fn the_live_page_lists_a_tournament_set_under_way_once(pool: PgPool) {
        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::All, &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        let streams = server.streams.clone().unwrap();
        let (set_id, _mario, _luigi) = tournament_set(&pool, anosch, sam).await;
        assert_eq!(server.live().await["games"], json!([]));

        // Game 1: Sam's game hosts it, so Luigi (the set's away player) is
        // at home.
        let first = server.best_of_one(anosch, sam, 1_792_000_100, true).await;
        streams.feed(first, 1, 0, b"one").unwrap();
        let list = server.live().await;
        let games = list["games"].as_array().unwrap();
        assert_eq!(games.len(), 1, "{list}");
        let game = &games[0];
        assert_eq!(
            (
                &game["kind"],
                &game["set"],
                &game["match"],
                &game["best_of"]
            ),
            (
                &json!("tournament"),
                &json!(set_id),
                &json!(null),
                &json!(3)
            ),
            "{game}"
        );
        assert_eq!(game["tournament"]["name"], json!("Cup"));
        assert_eq!(
            (&game["home"]["name"], &game["away"]["name"]),
            (&json!("Mario"), &json!("Luigi")),
            "{game}"
        );
        // Sam's side of the match is the set's away player: in the set's
        // places, Luigi is Sam's captain (the match's home one).
        assert_eq!(
            (&game["home"]["captain"], &game["away"]["captain"]),
            (&json!("bowser"), &json!("mario")),
            "{game}"
        );
        assert_eq!(game["game"]["number"], json!(1), "{game}");
        let link = game["watch"].as_str().unwrap();
        assert!(
            link.starts_with(&format!("recharged://watch-set/{set_id}?ticket=")),
            "{link}"
        );

        let (status, mut body) = server.tune_in(link, [192, 0, 2, 10]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(frames(&mut body, 1).await[0].0, streams::FRAME_GAME);
        assert_eq!(server.live().await["games"][0]["watching"], json!(1));
    }

    #[sqlx::test]
    async fn a_set_over_is_recorded_and_its_watch_plays_its_games_again(pool: PgPool) {
        // Only ranked games are kept, but a tournament set's games stream and
        // are kept all the same.
        let folder = Folder::new("replays");
        let server = Server::new(pool.clone()).with_replays(Games::Ranked, &folder.0);
        let anosch = server.log_in(1, "Anosch", ANOSCH_HOME).await;
        let sam = server.log_in(2, "Sam", SAM_HOME).await;
        let (set_id, _mario, _luigi) = tournament_set(&pool, anosch, sam).await;
        let mut matches = Vec::new();
        let mut files = Vec::new();
        // Luigi (the set's away player) wins game 1 at home, Mario game 2,
        // Luigi game 3 at home again: 1-2.
        for (n, (series, sam_home, home, away)) in [
            (1_792_000_100, true, 3, 1),
            (1_792_000_200, false, 2, 0),
            (1_792_000_300, true, 4, 0),
        ]
        .into_iter()
        .enumerate()
        {
            let match_id = server.best_of_one(anosch, sam, series, sam_home).await;
            let bytes = format!("game {}", n + 1).into_bytes();
            assert_eq!(
                server
                    .stream(ANOSCH_HOME, anosch, series, 1, 0, &bytes)
                    .await
                    .0,
                StatusCode::OK,
                "a tournament game streams"
            );
            server
                .finish_best_of_one(anosch, sam, series, sam_home, home, away)
                .await;
            let file =
                crate::replays::tests::replay("1.2.0 (abc1234)", 9000 + n as u32, &[n as u8; 64]);
            assert_eq!(
                server
                    .replay(ANOSCH_HOME, anosch, series, 1, file.clone())
                    .await
                    .0,
                StatusCode::OK,
                "a tournament game's replay is kept"
            );
            matches.push(match_id);
            files.push(file);
        }

        // Not while the set is still to be finished.
        use crate::profiles::tournaments::watched;
        assert!(!watched::record(&pool, set_id).await.unwrap());
        sqlx::query!(
            "UPDATE tournament_sets SET state = 'finished', updated_at = now() WHERE tournament_set_id = $1",
            set_id
        )
        .execute(&pool)
        .await
        .unwrap();
        // A friendly of the two after the set: not one of its games.
        let after = server.best_of_one(anosch, sam, 1_792_000_400, false).await;
        sqlx::query!(
            "UPDATE online_matches SET started_at = now() + interval '1 minute' WHERE match_id = $1",
            after
        )
        .execute(&pool)
        .await
        .unwrap();
        server
            .finish_best_of_one(anosch, sam, 1_792_000_400, false, 9, 0)
            .await;

        // Its Watch records it (the server would within half a minute), once.
        let streams = server.streams.clone().unwrap();
        let ticket = streams.set_ticket(set_id, streams::now());
        let (status, mut body) = server.watch_set(set_id, &ticket).await;
        assert_eq!(status, StatusCode::OK);
        let first = frames(&mut body, 3).await;
        assert!(!watched::record(&pool, set_id).await.unwrap());
        let recorded = watched::recorded_games(&pool, set_id).await.unwrap();
        assert_eq!(
            recorded
                .iter()
                .map(|game| (
                    game.number,
                    game.match_id,
                    game.game,
                    game.flipped,
                    game.winner
                ))
                .collect::<Vec<_>>(),
            [
                (1, Some(matches[0]), Some(1), true, Side::Away),
                (2, Some(matches[1]), Some(1), false, Side::Home),
                (3, Some(matches[2]), Some(1), true, Side::Away),
            ]
        );

        // Its games again, each whole from its kept replay, then the end.
        let mut wanted = Vec::new();
        for (n, (&match_id, file)) in matches.iter().zip(&files).enumerate() {
            wanted.push(recorded_game(n as u32 + 1, n as u32 + 1, n != 1, match_id));
            wanted.push((streams::FRAME_REPLAY, file.clone()));
            wanted.push((streams::FRAME_END, Vec::new()));
        }
        let mut seen = first;
        seen.extend(frames(&mut body, 6).await);
        assert_eq!(seen, wanted);
        ends(body).await;

        // Back after a lost connection in game 2: from there.
        let (_, mut back) = server
            .watch_set_from(set_id, &ticket, &format!("{}.1", matches[1]))
            .await;
        assert_eq!(
            frames(&mut back, 3).await,
            [
                recorded_game(1, 2, false, matches[1]),
                (streams::FRAME_REPLAY, files[1].clone()),
                (streams::FRAME_END, Vec::new()),
            ]
        );

        // Its info tells the recording: over, three games.
        let info = server.watch_set_info(set_id, &ticket).await.1;
        assert_eq!(
            (&info["over"], &info["state"], &info["games"]),
            (
                &json!(true),
                &json!("finished"),
                &json!([
                    {"number": 1, "score": {"home": 1, "away": 3}, "winner": "away"},
                    {"number": 2, "score": {"home": 2, "away": 0}, "winner": "home"},
                    {"number": 3, "score": {"home": 0, "away": 4}, "winner": "away"},
                ])
            )
        );

        // Opened again by the organizer: the recording goes.
        sqlx::query!(
            "UPDATE tournament_sets SET state = 'ready', recorded_at = NULL WHERE tournament_set_id = $1",
            set_id
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(!watched::set(&pool, set_id).await.unwrap().unwrap().recorded);
    }
}
