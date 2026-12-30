//! The launcher's and the port's requests for playing (docs/profiles.md):
//! the rule sets, proving a WFC login, who is online, and sets from the
//! challenge through Ready to play! to the result.

use std::{collections::HashMap, sync::Arc, time::Instant};

use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use time::OffsetDateTime;
use tracing::info;

use super::{
    ProfilesState,
    blocks::{self, Blocked},
    chat, coded_error, database_error, friends, json_error,
    mariostrikers::{self, Look, RankedProfile},
    matches::{self, Game, Match, Refusal, Side},
    mii_sign_in::{ClientAddress, MAX_NAME},
    miis,
    parties::{self, Role},
    players::{self, Player},
    ranked_queue::{self, Answered},
    rules::{self, RuleSet, Rules},
    rushes, search,
    versions::Apart,
};
use crate::{
    pairing::{Pairing, Seat},
    serverbrowser,
};

/// The rule sets a challenge can pick, and the one RANKED plays by: while a
/// Ranked Rush with rules of its own runs, its rule set is the official one
/// (docs/events.md, "Rules").
pub(super) async fn rule_sets(State(state): State<Arc<ProfilesState>>) -> Response {
    let (mut sets, rush) = match tokio::try_join!(
        rules::list(&state.pool),
        rushes::store::running_rule_set(&state.pool)
    ) {
        Ok(found) => found,
        Err(error) => return database_error(error),
    };
    if let Some(id) = rush
        && sets.iter().any(|set| set.id == id)
    {
        for set in &mut sets {
            set.official = set.id == id;
        }
    }
    Json(json!({ "rule_sets": sets })).into_response()
}

#[derive(Deserialize)]
pub(super) struct WfcLogin {
    pub(super) profile_id: i32,
    pub(super) login_ticket: String,
}

/// The port proves that its game is logged in to WFC as `profile_id`: that
/// WFC profile is the player's from now on. A Mii player's first one also
/// identifies it (docs/profiles.md, "Playing without Discord").
pub(super) async fn bind(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(login): Json<WfcLogin>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    if !state
        .gpcm
        .logged_in_with(login.profile_id, &login.login_ticket)
    {
        return json_error(
            StatusCode::FORBIDDEN,
            "that profile is not logged in to WFC with this login ticket",
        );
    }
    if let Err(error) = players::bind_wfc(&state.pool, player.id, login.profile_id).await {
        return database_error(error);
    }
    info!(target: "profiles", player_id = player.id, profile_id = login.profile_id, "WFC profile bound");
    let profile = match players::wfc_profiles(&state.pool, player.id).await {
        Ok(profiles) => profiles
            .into_iter()
            .find(|profile| profile.profile_id == login.profile_id),
        Err(error) => return database_error(error),
    };
    let Some(profile) = profile else {
        return json_error(StatusCode::NOT_FOUND, "the profile went away");
    };
    match players::bind_identity(
        &state.pool,
        player.id,
        profile.profile_id,
        &profile.friend_code,
    )
    .await
    {
        Ok(true) => {
            info!(target: "profiles", player_id = player.id, profile_id = profile.profile_id, "WFC profile identifies the player")
        }
        Ok(false) => {}
        Err(error) => return database_error(error),
    }
    Json(profile).into_response()
}

#[derive(Deserialize)]
pub(super) struct Challenge {
    /// The Discord username (or test name) of the player challenged...
    #[serde(default)]
    opponent: Option<String>,
    /// ...or their player id, from the lists of `GET /api/v1/players`.
    #[serde(default)]
    opponent_id: Option<i64>,
    /// One of the server's rule sets...
    #[serde(default)]
    rule_set: Option<i64>,
    /// ...or rules of the challenger's own, under `name` (the preset they
    /// started from; `Custom` without one).
    #[serde(default)]
    rules: Option<Rules>,
    #[serde(default)]
    name: Option<String>,
    /// The challenger's Discord says the two are friends there, which lets
    /// them challenge. The server keeps no Discord friends, so it takes the
    /// challenger's word (docs/profiles.md, "Challenges").
    #[serde(default)]
    discord_friend: bool,
    /// A co-op set instead: the player's party of two against the game's
    /// CPU, without an opponent (docs/profiles.md, "Co-op against the CPU").
    #[serde(default)]
    coop: bool,
    /// Every computer of the set answers READY before it goes
    /// (docs/profiles.md, "Ready checks").
    #[serde(default)]
    ready_check: bool,
    /// The challenger's game plays two against one (docs/profiles.md, "Two
    /// against one").
    #[serde(default)]
    uneven: bool,
    /// The challenger would let anyone watch the set's games (docs/profiles.md,
    /// "Viewable sets"); a co-op set stays private.
    #[serde(default)]
    viewable: bool,
}

/// A challenge's or a search's rules: one of the server's rule sets, or rules
/// of the player's own under `name` (`Custom` without one).
async fn rules_of(
    state: &ProfilesState,
    own: Option<Rules>,
    rule_set: Option<i64>,
    name: Option<String>,
) -> Result<RuleSet, Response> {
    match (own, rule_set) {
        (Some(own), _) => {
            let name = name.as_deref().map(str::trim).unwrap_or("");
            let name = if name.is_empty() { "Custom" } else { name };
            if name.chars().count() > 48 {
                return Err(json_error(
                    StatusCode::BAD_REQUEST,
                    "name: up to 48 characters",
                ));
            }
            match own.check() {
                Ok(rules) => Ok(RuleSet {
                    id: 0,
                    name: name.to_owned(),
                    hash: rules.hash(),
                    rules,
                    official: false,
                }),
                Err(problem) => Err(json_error(StatusCode::BAD_REQUEST, &problem)),
            }
        }
        (None, Some(id)) => match rules::get(&state.pool, id).await {
            Ok(Some(rule_set)) => Ok(rule_set),
            Ok(None) => Err(json_error(StatusCode::NOT_FOUND, "no such rule set")),
            Err(error) => Err(database_error(error)),
        },
        (None, None) => Err(json_error(StatusCode::BAD_REQUEST, "which rules?")),
    }
}

#[derive(Deserialize)]
pub(super) struct SearchRequest {
    /// The rules, as a challenge's.
    #[serde(default)]
    rule_set: Option<i64>,
    #[serde(default)]
    rules: Option<Rules>,
    #[serde(default)]
    name: Option<String>,
    /// The searcher's game: the first four characters of its id (R4QE).
    game: String,
}

/// The player searches for a random opponent by their rules (docs/profiles.md,
/// "Random opponents"); again: starts over with these rules.
pub(super) async fn search_start(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(request): Json<SearchRequest>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    if let Err(response) = state.sweep().await {
        return response;
    }
    if let Some(refusal) = state.refuses_one_on_one(player.id) {
        return refusal;
    }
    if request.game.len() != 4
        || !request
            .game
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric())
    {
        return json_error(
            StatusCode::BAD_REQUEST,
            "game: the first four characters of the game's id",
        );
    }
    let rule_set = match rules_of(&state, request.rules, request.rule_set, request.name).await {
        Ok(rule_set) => rule_set,
        Err(response) => return response,
    };
    match matches::keeps(&state.pool, player.id).await {
        Ok(true) => return json_error(StatusCode::CONFLICT, "you have a set to play"),
        Ok(false) => {}
        Err(error) => return database_error(error),
    }
    if let Err(error) = search::start(
        &state.pool,
        player.id,
        &rule_set,
        &request.game,
        &state.busy_profiles(),
        &state.parties.shapes(),
        &state.versions,
    )
    .await
    {
        return database_error(error);
    }
    // A party formed meanwhile: the search stops at once.
    if let Some(refusal) = state.refuses_one_on_one(player.id) {
        match search::stop(&state.pool, player.id).await {
            Ok(Some(match_id)) => state.pairings.end(match_id),
            Ok(None) => {}
            Err(error) => return database_error(error),
        }
        return refusal;
    }
    info!(target: "profiles", player = player.id, rule_set = rule_set.name, "search");
    match search::get(&state.pool, player.id).await {
        Ok(found) => Json(json!({ "search": found })).into_response(),
        Err(error) => database_error(error),
    }
}

/// The player stops searching; a random challenge still waiting for an answer
/// is withdrawn.
pub(super) async fn search_stop(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    match search::stop(&state.pool, player.id).await {
        Ok(withdrawn) => {
            if let Some(match_id) = withdrawn {
                state.pairings.end(match_id);
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => database_error(error),
    }
}

/// The RANKED search the player's game would make, as their Recharged says
/// it (`Recharged-Ranked-Search: <AP> <RR>`): the game's online version word
/// and the rules it plays RANKED by (`RR`, 0 the game's own; left out: 0).
#[derive(Clone, Copy, Debug, PartialEq)]
struct RankedSearch {
    version: u32,
    rules: i64,
}

impl RankedSearch {
    fn of(headers: &HeaderMap) -> Option<Self> {
        let text = headers.get("recharged-ranked-search")?.to_str().ok()?;
        let mut parts = text.split_ascii_whitespace();
        let version = parts.next()?.parse().ok()?;
        let rules = match parts.next() {
            Some(rules) => rules.parse().ok().filter(|rules| *rules >= 0)?,
            None => 0,
        };
        parts.next().is_none().then_some(Self { version, rules })
    }
}

/// The player's place in the RANKED queue as `GET /api/v1/matches/current`
/// and the queue's routes answer it.
struct QueueView {
    entry: Option<ranked_queue::Entry>,
    ended: Option<ranked_queue::Ended>,
    /// How many others wait in the queue whom the player would be put
    /// together with, and since when the longest of them does: `{"count",
    /// "since"}`, or null when nobody waits.
    waiting: Value,
    /// Who is in the game's own RANKED search whom the player's game would
    /// meet there ([`ProfilesState::ranked_searching`]), when their Recharged
    /// says how it would search ([`RankedSearch`]).
    searching: Option<Value>,
    /// An offer to answer or games on their way: the player's Recharged asks
    /// again soon.
    busy: bool,
}

impl QueueView {
    /// The queue's fields in an answer.
    fn put(self, body: &mut Value) {
        body["ranked_queue"] = json!(self.entry);
        body["ranked_queue_ended"] = json!(self.ended);
        body["ranked_waiting"] = self.waiting;
        if let Some(searching) = self.searching {
            body["ranked_searching"] = searching;
        }
    }
}

async fn queue_view(
    state: &ProfilesState,
    player_id: i64,
    search: Option<RankedSearch>,
) -> Result<QueueView, sqlx::Error> {
    let (entry, ended) = ranked_queue::get(&state.pool, player_id).await?;
    let (count, since) =
        ranked_queue::waiting(&state.pool, player_id, &state.busy_profiles()).await?;
    let searching = match search {
        Some(search) => Some(state.ranked_searching(player_id, search).await?),
        None => None,
    };
    let busy = entry.as_ref().is_some_and(|entry| entry.state != "waiting");
    Ok(QueueView {
        entry,
        ended,
        waiting: if count > 0 {
            json!({ "count": count, "since": since })
        } else {
            Value::Null
        },
        searching,
        busy,
    })
}

fn queue_answer_body(view: QueueView) -> Response {
    let mut body = json!({});
    view.put(&mut body);
    Json(body).into_response()
}

#[derive(Deserialize)]
pub(super) struct QueueJoin {
    /// The player's game: the first four characters of its id (R4QE).
    game: String,
    /// Where they join from: `game` (the default), `launcher`, or `notice`
    /// (a notice that someone waits).
    #[serde(default = "game_via")]
    via: String,
}

fn game_via() -> String {
    "game".to_owned()
}

/// The player joins the RANKED queue (docs/profiles.md, "RANKED queue"), as
/// for RANKED itself only without a party and, where RANKED needs Discord, a
/// Discord player with a mariostrikers.gg profile. A search for a random
/// opponent stops. Already in the queue: their place stays.
pub(super) async fn queue_join(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(request): Json<QueueJoin>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    if let Err(response) = state.sweep().await {
        return response;
    }
    if let Some(refusal) = state.refuses_one_on_one(player.id) {
        return refusal;
    }
    if request.game.len() != 4
        || !request
            .game
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric())
    {
        return json_error(
            StatusCode::BAD_REQUEST,
            "game: the first four characters of the game's id",
        );
    }
    if !ranked_queue::via_known(&request.via) {
        return json_error(StatusCode::BAD_REQUEST, "via: game, launcher or notice");
    }
    match matches::keeps(&state.pool, player.id).await {
        Ok(true) => return json_error(StatusCode::CONFLICT, "you have a set to play"),
        Ok(false) => {}
        Err(error) => return database_error(error),
    }
    if state.config.ranked_discord_only() {
        let discord = match ranked_queue::discord_id(&state.pool, player.id).await {
            Ok(discord) => discord,
            Err(error) => return database_error(error),
        };
        let Some(discord) = discord else {
            return coded_error(
                StatusCode::FORBIDDEN,
                "ranked_needs_discord",
                "RANKED needs Discord: sign in with Discord to play it.",
            );
        };
        if mariostrikers::look(&discord).ranked == RankedProfile::Missing {
            return coded_error(
                StatusCode::FORBIDDEN,
                "mariostrikers_profile",
                "RANKED needs your mariostrikers.gg profile: log in there once.",
            );
        }
    }
    match search::stop(&state.pool, player.id).await {
        Ok(Some(match_id)) => state.pairings.end(match_id),
        Ok(None) => {}
        Err(error) => return database_error(error),
    }
    let joined = match ranked_queue::join(&state.pool, player.id, &request.via, &request.game).await
    {
        Ok(joined) => joined,
        Err(error) => return database_error(error),
    };
    // Somebody waits already: the offer goes out at once. TAKE IT on a notice
    // was this player's yes to it: only the one who waited is asked.
    if let Err(response) = state.advance_ranked_queue(true).await {
        return response;
    }
    if request.via == "notice"
        && let Err(error) = ranked_queue::answer(&state.pool, player.id, true).await
    {
        return database_error(error);
    }
    match queue_view(&state, player.id, RankedSearch::of(&headers)).await {
        Ok(mut view) => {
            // Alone in the queue. From a notice that someone waits, they are
            // too late: the player is told, and their game or launcher asks
            // whether they stay. Else the channel hears that someone waits.
            let nobody = view.waiting.is_null();
            if let Some(entry) = view
                .entry
                .as_mut()
                .filter(|entry| nobody && entry.state == "waiting")
            {
                if request.via != "notice" {
                    state.queue_posts.someone_waits(&state.http);
                } else if joined {
                    match ranked_queue::too_late(&state.pool, player.id).await {
                        Ok(true) => entry.notice = Some("already_gone".to_owned()),
                        Ok(false) => {}
                        Err(error) => return database_error(error),
                    }
                }
            }
            queue_answer_body(view)
        }
        Err(error) => database_error(error),
    }
}

#[derive(Deserialize)]
pub(super) struct QueueLeave {
    /// What the player leaves for, as their game says: `cup`, `challenge`,
    /// `local`, ...
    #[serde(default, rename = "for")]
    left_for: Option<String>,
}

/// The player leaves the RANKED queue; an offer they had ends, and its
/// other player goes back to waiting.
pub(super) async fn queue_leave(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Query(request): Query<QueueLeave>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let left_for = request.left_for.filter(|left_for| {
        (1..=20).contains(&left_for.len())
            && left_for
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
    });
    match ranked_queue::leave(&state.pool, player.id, "left", left_for.as_deref()).await {
        Ok(ended) => {
            state.pairings.end_offers(ended);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(error) => database_error(error),
    }
}

#[derive(Deserialize)]
pub(super) struct QueueAnswer {
    accept: bool,
}

/// The player answers the offer of the RANKED queue: accept, or not now
/// (which leaves the queue).
pub(super) async fn queue_answer(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(request): Json<QueueAnswer>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    if let Err(response) = state.sweep().await {
        return response;
    }
    match ranked_queue::answer(&state.pool, player.id, request.accept).await {
        Ok(Answered::NoOffer) => {
            return json_error(StatusCode::CONFLICT, "no offer to answer");
        }
        Ok(Answered::Declined { offer_id }) => state.pairings.end_offers(offer_id),
        Ok(Answered::Accepted { .. }) => {}
        Err(error) => return database_error(error),
    }
    match queue_view(&state, player.id, RankedSearch::of(&headers)).await {
        Ok(view) => queue_answer_body(view),
        Err(error) => database_error(error),
    }
}

#[derive(Deserialize)]
pub(super) struct QueueFailed {
    why: ranked_queue::Failure,
}

/// The match of the offer both accepted fell through after the games met,
/// before it started (docs/profiles.md, "RANKED queue"): both wait again, and
/// their games ask whether they stay.
pub(super) async fn queue_failed(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(request): Json<QueueFailed>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    match ranked_queue::failed(&state.pool, player.id, request.why).await {
        Ok(ended) => state.pairings.end_offers(ended),
        Err(error) => return database_error(error),
    }
    match queue_view(&state, player.id, RankedSearch::of(&headers)).await {
        Ok(view) => queue_answer_body(view),
        Err(error) => database_error(error),
    }
}

#[derive(Deserialize)]
pub(super) struct QueueReady {
    profile_id: i32,
    /// The game is connected to the opponent's: they choose their teams.
    #[serde(default)]
    met: bool,
}

/// The player's game is online for the offer both accepted: keep it for its
/// match in RANKED. The port says it again every few seconds, as for a set.
/// Once both are, the answer has the opponent's WFC profile, which their
/// game's search finds alone.
pub(super) async fn queue_ready(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(request): Json<QueueReady>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let (offer_id, side) = match ranked_queue::going(&state.pool, player.id).await {
        Ok(Some(going)) => going,
        Ok(None) => return json_error(StatusCode::CONFLICT, "no offer on its way"),
        Err(error) => return database_error(error),
    };
    let profile = match players::wfc_profiles(&state.pool, player.id).await {
        Ok(profiles) => profiles
            .into_iter()
            .find(|profile| profile.profile_id == request.profile_id),
        Err(error) => return database_error(error),
    };
    let Some(profile) = profile else {
        return json_error(
            StatusCode::CONFLICT,
            "that WFC profile is not yours: prove its login first",
        );
    };
    if state.gpcm.logged_in_from(profile.profile_id).is_none() {
        return json_error(StatusCode::CONFLICT, "that WFC profile is not online");
    }
    let pairing = state.pairings.ranked_ready(
        offer_id,
        side,
        profile.profile_id,
        &profile.game,
        request.met,
    );
    tracing::debug!(target: "ranked_queue", player = player.id, offer = offer_id, ?pairing, met = request.met, "ready");
    let paired = pairing == Pairing::Paired;
    let opponent = state
        .pairings
        .ranked_opponent(offer_id, side)
        .filter(|_| paired);
    Json(json!({ "paired": paired, "opponent_profile": opponent })).into_response()
}

pub(super) async fn challenge(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(request): Json<Challenge>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    if request.coop {
        return coop(&state, &player, request).await;
    }
    if let Err(response) = state.sweep().await {
        return response;
    }
    if let Some(refusal) = state.refuses_member(player.id) {
        return refusal;
    }
    let opponent = match (&request.opponent_id, &request.opponent) {
        (Some(id), _) => match players::player(&state.pool, *id).await {
            Ok(Some(found)) => found.id,
            Ok(None) => return json_error(StatusCode::NOT_FOUND, "no such player"),
            Err(error) => return database_error(error),
        },
        (None, Some(name)) => match players::find(&state.pool, name).await {
            Ok(Some(opponent)) => opponent,
            Ok(None) => {
                return json_error(
                    StatusCode::NOT_FOUND,
                    &format!("nobody called {} has signed in to Recharged", name.trim()),
                );
            }
            Err(error) => return database_error(error),
        },
        (None, None) => return json_error(StatusCode::BAD_REQUEST, "whom to challenge?"),
    };
    if opponent == player.id {
        return json_error(StatusCode::BAD_REQUEST, "you can't challenge yourself");
    }
    // A set lasts while both have Recharged open; a match in the game is
    // played to its end first.
    match players::activity(&state.pool, opponent).await {
        Ok(Some(players::Activity::Match)) => {
            return json_error(
                StatusCode::CONFLICT,
                "that player is playing a match right now",
            );
        }
        Ok(Some(_)) => {}
        Ok(None) => {
            return json_error(
                StatusCode::CONFLICT,
                "that player doesn't have Recharged open right now",
            );
        }
        Err(error) => return database_error(error),
    }
    if let Some(refusal) = state.refuses_sides(player.id, opponent, request.uneven) {
        return refusal;
    }
    let rule_set = match rules_of(&state, request.rules, request.rule_set, request.name).await {
        Ok(rule_set) => rule_set,
        Err(response) => return response,
    };
    // Friends only (docs/profiles.md, "Challenges"), and none of them
    // blocked the other, whatever Discord says.
    match refuses_block(&state, player.id, opponent).await {
        Ok(None) => {}
        Ok(Some(refusal)) => return refusal,
        Err(error) => return database_error(error),
    }
    if !request.discord_friend {
        match players::refuses_challenge(&state.pool, opponent, player.id).await {
            Ok(true) => return only_friends(),
            Ok(false) => {}
            Err(error) => return database_error(error),
        }
    }
    if let Err(refusal) = state.can_meet(player.id, [player.id, opponent]).await {
        return refusal;
    }
    match matches::challenge_sides(
        &state.pool,
        player.id,
        opponent,
        &rule_set,
        &state.side_of(),
        request.ready_check,
        request.viewable,
    )
    .await
    {
        Ok(Ok(found)) => {
            info!(target: "profiles", match_id = found.id, home = player.id, away = opponent, partners = ?found.partners, uneven = found.uneven, rule_set = found.rule_set, ready_check = found.ready_check, viewable = found.viewable, "challenge");
            state.respond(StatusCode::CREATED, &found, &player).await
        }
        Ok(Err(refusal)) => refused(refusal),
        Err(error) => database_error(error),
    }
}

/// The refusal of a stranger's challenge, and of a blocked player's, who
/// isn't told.
fn only_friends() -> Response {
    json_error(
        StatusCode::CONFLICT,
        "only friends can be challenged: send a friend request",
    )
}

/// The refusal of what a player asks of one they blocked.
fn unblock_first() -> Response {
    json_error(
        StatusCode::CONFLICT,
        "you have blocked this player: unblock them first",
    )
}

/// The answer that refuses `player_id` a set with `opponent`, when one of them
/// blocked the other (docs/profiles.md, "Blocked players").
async fn refuses_block(
    state: &ProfilesState,
    player_id: i64,
    opponent: i64,
) -> Result<Option<Response>, sqlx::Error> {
    if blocks::blocks(&state.pool, player_id, opponent).await? {
        return Ok(Some(unblock_first()));
    }
    Ok(blocks::blocks(&state.pool, opponent, player_id)
        .await?
        .then(only_friends))
}

/// A co-op set of the player's party (docs/profiles.md, "Co-op against the
/// CPU"): its leader and their online partner against the game's CPU, at
/// once at its stage `go`, or once the partner is ready in a ready check.
async fn coop(state: &ProfilesState, player: &Player, request: Challenge) -> Response {
    if request.opponent.is_some() || request.opponent_id.is_some() {
        return json_error(
            StatusCode::BAD_REQUEST,
            "a co-op set has no opponent: the CPU plays against you",
        );
    }
    // Before the sweep, which ends the party of a partner who closed
    // Recharged: the leader learns why.
    let partner = match state.coop_partner(player.id).await {
        Ok(partner) => partner,
        Err(refusal) => return refusal,
    };
    if let Err(response) = state.sweep().await {
        return response;
    }
    let rule_set = match rules_of(state, request.rules, request.rule_set, request.name).await {
        Ok(rule_set) => rule_set,
        Err(response) => return response,
    };
    if let Err(refusal) = state.can_meet(player.id, [player.id, partner]).await {
        return refusal;
    }
    match matches::coop(
        &state.pool,
        player.id,
        partner,
        &rule_set,
        None,
        request.ready_check,
    )
    .await
    {
        Ok(Ok(found)) => {
            info!(target: "profiles", match_id = found.id, home = player.id, away = partner, rule_set = found.rule_set, skill = found.rules.skill, ready_check = found.ready_check, "co-op set");
            state.respond(StatusCode::CREATED, &found, player).await
        }
        Ok(Err(refusal)) => refused(refusal),
        Err(error) => database_error(error),
    }
}

/// The player's match still to be played, or the last one that ended, with
/// how soon to ask again (seconds) and the server's clock.
pub(super) async fn current(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    if let Err(response) = state.sweep().await {
        return response;
    }
    let server_time = OffsetDateTime::now_utc().unix_timestamp();
    // The player's search for a random opponent, if they search.
    let searching = match search::get(&state.pool, player.id).await {
        Ok(found) => found,
        Err(error) => return database_error(error),
    };
    // Their place in the RANKED queue, and whether others wait there (or
    // search in the game's own RANKED search).
    let queue = match queue_view(&state, player.id, RankedSearch::of(&headers)).await {
        Ok(queue) => queue,
        Err(error) => return database_error(error),
    };
    let queue_busy = queue.busy;
    // Their party, which its screens follow closely.
    let (party, lively) = match parties::routes::view(&state, player.id).await {
        Ok(party) => party,
        Err(error) => return database_error(error),
    };
    let soon = |interval: u32| {
        if lively || queue_busy {
            interval.min(2)
        } else {
            interval
        }
    };
    match matches::current(&state.pool, player.id).await {
        Ok(Some(found)) => {
            // The lobby follows a set waiting for its players closely.
            let poll_interval = match found.stage() {
                "invited" | "open" | "go" => 2,
                "playing" => 10,
                _ => 5,
            };
            match state.view(&found, &player).await {
                Ok(view) => {
                    let mut body = json!({
                        "match": view,
                        "search": searching,
                        "party": party,
                        "poll_interval": soon(if searching.is_some() { 2 } else { poll_interval }),
                        "server_time": server_time,
                    });
                    queue.put(&mut body);
                    Json(body).into_response()
                }
                Err(error) => database_error(error),
            }
        }
        Ok(None) => {
            let mut body = json!({
                "match": null,
                "search": searching,
                "party": party,
                "poll_interval": soon(if searching.is_some() { 2 } else { 5 }),
                "server_time": server_time,
            });
            queue.put(&mut body);
            Json(body).into_response()
        }
        Err(error) => database_error(error),
    }
}

/// `GET /api/v1/matches/<id>`: the set `id` as the player sees it, one of
/// its leaders or partners (docs/profiles.md, "Matches").
pub(super) async fn get_match(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    if let Err(response) = state.sweep().await {
        return response;
    }
    match matches::get_member(&state.pool, id, player.id).await {
        Ok(Some(found)) => state.respond(StatusCode::OK, &found, &player).await,
        Ok(None) => refused(Refusal::NotFound),
        Err(error) => database_error(error),
    }
}

/// The players last played with, the player's friends, friend requests and
/// Mii friends, and how many others are available for random games. Nobody
/// else: who else has Recharged open, or is available, stays private; a
/// search finds an opponent on the server (docs/profiles.md, "Random
/// opponents").
pub(super) async fn players(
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
    if let Err(response) = state.sweep().await {
        return response;
    }
    let mut recent = match players::recent_opponents(&state.pool, player.id).await {
        Ok(recent) => recent,
        Err(error) => return database_error(error),
    };
    let available_count = match players::available_count(&state.pool, player.id).await {
        Ok(count) => count,
        Err(error) => return database_error(error),
    };
    let mii_friends = match miis::friends(&state.pool, player.id, &state.gpcm.presence()).await {
        Ok(mii_friends) => mii_friends,
        Err(error) => return database_error(error),
    };
    if let Err(error) = friends::expire(&state.pool).await {
        return database_error(error);
    }
    match friends::lists(&state.pool, player.id).await {
        Ok(mut lists) => {
            state.mark_parties(&mut recent);
            state.mark_lists(&mut lists);
            Json(json!({
                "recent": recent,
                "friends": lists.friends,
                "requests": lists.requests,
                "requests_sent": lists.requests_sent,
                "blocked": lists.blocked,
                "mii_friends": mii_friends,
                "available_count": available_count,
            }))
            .into_response()
        }
        Err(error) => database_error(error),
    }
}

#[derive(Deserialize)]
pub(super) struct PlayerSearch {
    #[serde(default)]
    q: String,
}

/// `GET /api/v1/players/search?q=`: the players whose name has `q` in it, as
/// the lists show them, for the player to add as a friend or challenge
/// (docs/profiles.md, "Finding a player"). 400 for none or more than a name
/// has.
pub(super) async fn search_players(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Query(search): Query<PlayerSearch>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let query = search.q.trim();
    let length = query.chars().count();
    if !(players::SEARCH_MIN_CHARS..=MAX_NAME).contains(&length) {
        return json_error(
            StatusCode::BAD_REQUEST,
            &format!(
                "search for {} to {MAX_NAME} characters of a name",
                players::SEARCH_MIN_CHARS
            ),
        );
    }
    if let Err(response) = state.sweep_parties().await {
        return response;
    }
    match players::search(&state.pool, player.id, query).await {
        Ok(mut found) => {
            state.mark_parties(&mut found);
            Json(json!({ "players": found })).into_response()
        }
        Err(error) => database_error(error),
    }
}

/// The mariostrikers.gg standing of whoever the WFC profile `profile_id`
/// plays for, for the game's RANKED rows (docs/profiles.md,
/// "mariostrikers.gg"): `{"mariostrikers": null}` for a player without
/// Discord or a profile there, a profile of nobody, and until the site
/// answered. One of the player's own profiles also has its RANKED ticket
/// (`ranked_ticket`, "RANKED tickets"), once its ELO is known; where RANKED
/// needs Discord, a Discord player the site has no profile for gets
/// `"ranked_blocked": "mariostrikers_profile"` instead. Every answer has the
/// player's Discord picture (`avatar_url`) and username (`name`), null
/// without Discord, which the rows show in place of the Mii's.
pub(super) async fn profile_standing(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(profile_id): Path<i32>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let discord = match players::discord_of_profile(&state.pool, profile_id).await {
        Ok(discord) => discord,
        Err(error) => return database_error(error),
    };
    // Without Discord, no ELO: known.
    let look = discord
        .as_ref()
        .map(|discord| mariostrikers::look(&discord.discord_id))
        .unwrap_or_else(Look::nothing);
    let own = match players::wfc_profiles(&state.pool, player.id).await {
        Ok(profiles) => profiles
            .iter()
            .any(|profile| profile.profile_id == profile_id),
        Err(error) => return database_error(error),
    };
    // The flag beside the name on the game's own player rows (RANKED search,
    // DOMINATION DRAFT), like in the menus.
    let flag = match players::flags_of_profiles(&state.pool, &[profile_id]).await {
        Ok(mut flags) => flags.remove(&profile_id).unwrap_or_default(),
        Err(error) => return database_error(error),
    };
    let (name, avatar_url) = discord.map_or((None, None), |discord| {
        (Some(discord.name), discord.avatar_url)
    });
    let mut body = json!({
        "mariostrikers": look.standing,
        "avatar_url": avatar_url,
        "name": name,
    });
    flag.put(&mut body, "");
    if own && look.known {
        if look.ranked == RankedProfile::Missing && state.config.ranked_discord_only() {
            // The site would not rate the player's RANKED results: no ticket,
            // so their game doesn't search ("RANKED needs Discord").
            body["ranked_blocked"] = json!("mariostrikers_profile");
        } else {
            let elo = look.standing.as_ref().and_then(|standing| standing.elo);
            body["ranked_ticket"] = state.ranked_ticket(profile_id, elo);
        }
    }
    Json(body).into_response()
}

#[derive(Deserialize)]
pub(super) struct MiiFriend {
    profile_id: i32,
}

/// Adds a Mii profile to the friends of the one who asks; the answer is the
/// Mii friends.
pub(super) async fn add_mii_friend(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(request): Json<MiiFriend>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    match miis::add(&state.pool, player.id, request.profile_id).await {
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "no such profile"),
        Ok(Some(false)) => {
            // Already there, or the list is full.
            let count = sqlx::query_scalar!(
                r#"SELECT count(*) AS "count!" FROM friend_profiles WHERE player_id = $1"#,
                player.id
            )
            .fetch_one(&state.pool)
            .await;
            if matches!(count, Ok(count) if count >= friends::MAX_FRIENDS) {
                return json_error(StatusCode::CONFLICT, "the friends list is full");
            }
        }
        Ok(Some(true)) => {}
        Err(error) => return database_error(error),
    }
    mii_friends(&state, player.id).await
}

/// Takes a Mii profile off the friends of the one who asks.
pub(super) async fn remove_mii_friend(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(profile_id): Path<i32>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    if let Err(error) = miis::remove(&state.pool, player.id, profile_id).await {
        return database_error(error);
    }
    mii_friends(&state, player.id).await
}

async fn mii_friends(state: &ProfilesState, player_id: i64) -> Response {
    match miis::friends(&state.pool, player_id, &state.gpcm.presence()).await {
        Ok(mii_friends) => Json(json!({ "mii_friends": mii_friends })).into_response(),
        Err(error) => database_error(error),
    }
}

#[derive(Deserialize)]
pub(super) struct Available {
    available: bool,
}

/// Switches the player's availability for random games.
pub(super) async fn set_available(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(request): Json<Available>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    match players::set_available(&state.pool, player.id, request.available).await {
        Ok(()) => Json(json!({ "available": request.available })).into_response(),
        Err(error) => database_error(error),
    }
}

#[derive(Deserialize)]
pub(super) struct Friend {
    /// A player id from the lists of `GET /api/v1/players`...
    #[serde(default)]
    player_id: Option<i64>,
    /// ...or a Discord username (or test name).
    #[serde(default)]
    name: Option<String>,
}

/// Befriends a player: accepts their friend request, or sends them one
/// (docs/profiles.md, "Friends"); the answer is the lists.
pub(super) async fn add_friend(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(request): Json<Friend>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let friend = match (request.player_id, &request.name) {
        (Some(id), _) => match players::player(&state.pool, id).await {
            Ok(Some(found)) => found.id,
            Ok(None) => return json_error(StatusCode::NOT_FOUND, "no such player"),
            Err(error) => return database_error(error),
        },
        (None, Some(name)) => match players::find(&state.pool, name).await {
            Ok(Some(found)) => found,
            Ok(None) => {
                return json_error(
                    StatusCode::NOT_FOUND,
                    &format!("nobody called {} has signed in to Recharged", name.trim()),
                );
            }
            Err(error) => return database_error(error),
        },
        (None, None) => return json_error(StatusCode::BAD_REQUEST, "whom to add?"),
    };
    if friend == player.id {
        return json_error(StatusCode::BAD_REQUEST, "you can't add yourself");
    }
    match blocks::blocks(&state.pool, player.id, friend).await {
        Ok(false) => {}
        Ok(true) => return unblock_first(),
        Err(error) => return database_error(error),
    }
    if let Err(error) = friends::expire(&state.pool).await {
        return database_error(error);
    }
    match friends::befriend(&state.pool, player.id, friend).await {
        Ok(friends::Befriended::Requested) => {
            info!(target: "profiles", player_id = player.id, friend_id = friend, "friend request sent")
        }
        Ok(friends::Befriended::Accepted) => {
            info!(target: "profiles", player_id = player.id, friend_id = friend, "friend request accepted")
        }
        Ok(friends::Befriended::Already) => {}
        Ok(friends::Befriended::ListFull) => {
            return json_error(
                StatusCode::CONFLICT,
                &format!(
                    "you have {} friends and requests already: remove one first",
                    friends::MAX_FRIENDS
                ),
            );
        }
        Ok(friends::Befriended::TooManyRequests) => {
            return json_error(
                StatusCode::CONFLICT,
                &format!(
                    "{} of your friend requests wait for an answer: take one back first",
                    friends::MAX_REQUESTS
                ),
            );
        }
        Err(error) => return database_error(error),
    }
    friends_answer(&state, player.id).await
}

/// Ends what is between the one who asks and a player: their friendship (for
/// both), the request they sent, or the one they received (docs/profiles.md,
/// "Friends"); the answer is the lists.
pub(super) async fn remove_friend(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let ended = match friends::unfriend(&state.pool, player.id, id).await {
        Ok(ended) => ended,
        Err(error) => return database_error(error),
    };
    let what = match ended {
        friends::Ended::Friends => "friend removed",
        friends::Ended::Withdrawn => "friend request withdrawn",
        friends::Ended::Declined => "friend request declined",
        friends::Ended::Nothing => "",
    };
    if !what.is_empty() {
        info!(target: "profiles", player_id = player.id, friend_id = id, "{what}");
    }
    friends_answer(&state, player.id).await
}

#[derive(Deserialize)]
pub(super) struct Whom {
    player_id: i64,
}

/// The player blocks another (docs/profiles.md, "Blocked players"): what is
/// between the two ends, and a challenge still waiting is declined or
/// withdrawn; the answer is the lists.
pub(super) async fn block(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(request): Json<Whom>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let other = request.player_id;
    if other == player.id {
        return json_error(StatusCode::BAD_REQUEST, "you can't block yourself");
    }
    match players::player(&state.pool, other).await {
        Ok(Some(_)) => {}
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "no such player"),
        Err(error) => return database_error(error),
    }
    if let Err(response) = state.sweep().await {
        return response;
    }
    if let Err(refusal) = state.may_part(player.id, other).await {
        return refusal;
    }
    match blocks::block(&state.pool, player.id, other).await {
        Ok(Blocked::Added) => {
            info!(target: "profiles", player_id = player.id, blocked_id = other, "player blocked")
        }
        Ok(Blocked::Already) => {}
        Ok(Blocked::ListFull) => {
            return json_error(
                StatusCode::CONFLICT,
                &format!(
                    "you have blocked {} players already: unblock one first",
                    blocks::MAX_BLOCKED
                ),
            );
        }
        Err(error) => return database_error(error),
    }
    state.part(player.id, other);
    if let Err(error) = end_challenges(&state, player.id, other).await {
        return database_error(error);
    }
    friends_answer(&state, player.id).await
}

/// The challenges between the two still waiting end: `player_id` declines
/// `other`'s and withdraws their own. One answered meanwhile goes on.
async fn end_challenges(
    state: &ProfilesState,
    player_id: i64,
    other: i64,
) -> Result<(), sqlx::Error> {
    for (id, challenged) in blocks::challenges(&state.pool, player_id, other).await? {
        let ended = if challenged {
            matches::answer(
                &state.pool,
                id,
                player_id,
                false,
                None,
                false,
                &state.side_of(),
            )
            .await?
        } else {
            matches::cancel(&state.pool, id, player_id).await?
        };
        if ended.is_ok() {
            state.pairings.end(id);
        }
    }
    Ok(())
}

/// The player no longer blocks player `id`; the answer is the lists.
pub(super) async fn unblock(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    match blocks::unblock(&state.pool, player.id, id).await {
        Ok(true) => {
            info!(target: "profiles", player_id = player.id, blocked_id = id, "player unblocked")
        }
        Ok(false) => {}
        Err(error) => return database_error(error),
    }
    friends_answer(&state, player.id).await
}

async fn friends_answer(state: &ProfilesState, player_id: i64) -> Response {
    if let Err(response) = state.sweep_parties().await {
        return response;
    }
    match friends::lists(&state.pool, player_id).await {
        Ok(mut lists) => {
            state.mark_lists(&mut lists);
            Json(lists).into_response()
        }
        Err(error) => database_error(error),
    }
}

#[derive(Deserialize)]
pub(super) struct ChatQuery {
    /// The last message the launcher has: only later ones.
    #[serde(default)]
    after: Option<i64>,
}

/// The messages with player `id` (docs/profiles.md, "Chat"), and whether
/// the two may write (they keep each other as friends).
pub(super) async fn chat_messages(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(query): Query<ChatQuery>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let may = match chat::may_chat(&state.pool, player.id, id).await {
        Ok(may) => may,
        Err(error) => return database_error(error),
    };
    match chat::messages(&state.pool, player.id, id, query.after).await {
        Ok(messages) => Json(json!({ "messages": messages, "can_send": may })).into_response(),
        Err(error) => database_error(error),
    }
}

#[derive(Deserialize)]
pub(super) struct ChatMessage {
    body: String,
}

/// A message to player `id`, who must keep the player as a friend, as the
/// player keeps them.
pub(super) async fn send_chat(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<ChatMessage>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let Some(body) = chat::clean(&request.body) else {
        return json_error(
            StatusCode::BAD_REQUEST,
            &format!("a message has 1 to {} characters", chat::MAX_LENGTH),
        );
    };
    match chat::may_chat(&state.pool, player.id, id).await {
        Ok(true) => {}
        Ok(false) => {
            return json_error(
                StatusCode::FORBIDDEN,
                "you can write to friends who have you as a friend too",
            );
        }
        Err(error) => return database_error(error),
    }
    match chat::sent_last_minute(&state.pool, player.id).await {
        Ok(sent) if sent >= chat::PER_MINUTE => {
            return json_error(
                StatusCode::TOO_MANY_REQUESTS,
                "that's a lot of messages: wait a minute",
            );
        }
        Ok(_) => {}
        Err(error) => return database_error(error),
    }
    match chat::send(&state.pool, player.id, id, &body).await {
        Ok(message) => (StatusCode::CREATED, Json(message)).into_response(),
        Err(error) => database_error(error),
    }
}

/// What the accept of a rematch, or a rematch, may say: the stadium picked by
/// the player whose turn the new set is (docs/profiles.md, "Sets"). No body,
/// `null`, `{}` or no `stadium`: none picked. A rematch may also ask for a
/// ready check (docs/profiles.md, "Ready checks"), and either says whether
/// the player's game plays two against one ("Two against one").
#[derive(Default, Deserialize)]
pub(super) struct Pick {
    #[serde(default)]
    stadium: Option<String>,
    #[serde(default)]
    ready_check: bool,
    #[serde(default)]
    uneven: bool,
    /// The player lets anyone watch the set (docs/profiles.md, "Viewable
    /// sets").
    #[serde(default)]
    viewable: bool,
}

impl Pick {
    /// The pick a request's body says, or why it is not one.
    fn from_body(body: &[u8]) -> Result<Self, String> {
        if body.iter().all(u8::is_ascii_whitespace) {
            return Ok(Self::default());
        }
        serde_json::from_slice::<Option<Self>>(body)
            .map(Option::unwrap_or_default)
            .map_err(|error| error.to_string())
    }
}

pub(super) async fn accept(
    state: State<Arc<ProfilesState>>,
    headers: HeaderMap,
    id: Path<i64>,
    body: Bytes,
) -> Response {
    let pick = match Pick::from_body(&body) {
        Ok(pick) => pick,
        Err(problem) => return json_error(StatusCode::BAD_REQUEST, &problem),
    };
    answer(state, headers, id, true, pick).await
}

pub(super) async fn decline(
    state: State<Arc<ProfilesState>>,
    headers: HeaderMap,
    id: Path<i64>,
) -> Response {
    answer(state, headers, id, false, Pick::default()).await
}

async fn answer(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    accept: bool,
    pick: Pick,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    if let Err(response) = state.sweep().await {
        return response;
    }
    if accept {
        if let Err(response) = state.may_take(id, &player, pick.uneven).await {
            return response;
        }
        if let Err(refusal) = state.set_can_meet(id, player.id, Some("challenged")).await {
            return refusal;
        }
    }
    match matches::answer(
        &state.pool,
        id,
        player.id,
        accept,
        pick.stadium.as_deref(),
        pick.viewable,
        &state.side_of(),
    )
    .await
    {
        Ok(Ok(found)) => {
            info!(target: "profiles", match_id = id, state = found.state, partners = ?found.partners, uneven = found.uneven, viewable = found.viewable, "answered");
            if !accept {
                state.pairings.end(id);
            }
            state.respond(StatusCode::OK, &found, &player).await
        }
        Ok(Err(refusal)) => state.refused_to(refusal, id, player.id).await,
        Err(error) => database_error(error),
    }
}

pub(super) async fn cancel(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    match matches::cancel(&state.pool, id, player.id).await {
        Ok(Ok(found)) => {
            info!(target: "profiles", match_id = id, player_id = player.id, "cancelled");
            state.pairings.end(id);
            state.respond(StatusCode::OK, &found, &player).await
        }
        Ok(Err(refusal)) => state.refused_to(refusal, id, player.id).await,
        Err(error) => database_error(error),
    }
}

#[derive(Deserialize)]
pub(super) struct ReadyCheckAnswer {
    ready: bool,
    /// The challenged leader's pick of a rematch's stadium, as with their
    /// accept (docs/profiles.md, "Turns").
    #[serde(default)]
    stadium: Option<String>,
    /// The computer's game plays two against one (docs/profiles.md, "Two
    /// against one").
    #[serde(default)]
    uneven: bool,
    /// With READY: the computer's player lets anyone watch the set too
    /// (docs/profiles.md, "Viewable sets").
    #[serde(default)]
    viewable: bool,
}

/// `POST /api/v1/matches/<id>/ready-check`: a computer of the set answers its
/// ready check (docs/profiles.md, "Ready checks"), READY or NOT NOW: a
/// leader, a partner, or a co-op set's partner.
pub(super) async fn ready_check(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<ReadyCheckAnswer>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    if let Err(response) = state.sweep().await {
        return response;
    }
    if request.ready {
        match matches::get_member(&state.pool, id, player.id).await {
            Ok(Some(found)) if found.ready_check && found.state == "challenged" => {
                if let Err(refusal) = state.ready_check_fits(&found, request.uneven).await {
                    return refusal;
                }
                if let Err(refusal) = state.can_meet(player.id, [found.home, found.away]).await {
                    return refusal;
                }
            }
            Ok(_) => {}
            Err(error) => return database_error(error),
        }
    }
    match matches::answer_ready_check(
        &state.pool,
        id,
        player.id,
        request.ready,
        request.stadium.as_deref(),
        request.viewable,
        &state.side_of(),
    )
    .await
    {
        Ok(Ok(found)) => {
            info!(target: "profiles", match_id = id, player_id = player.id, ready = request.ready, state = found.state, stage = found.stage(), "ready check");
            if !found.is_open() {
                state.pairings.end(id);
            }
            state.respond(StatusCode::OK, &found, &player).await
        }
        Ok(Err(refusal)) => refused(refusal),
        Err(error) => database_error(error),
    }
}

#[derive(Deserialize)]
pub(super) struct ReadyToPlay {
    ready: bool,
}

/// The player presses (or takes back) Ready to play! in the launcher. Once
/// both are, the set's stage is `go` and both launchers start their games.
/// A partner has none: their leader's counts for their side, and they only
/// take it back, when their game stopped.
pub(super) async fn ready_to_play(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<ReadyToPlay>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    if let Err(response) = state.sweep().await {
        return response;
    }
    if request.ready
        && let Err(refusal) = state.set_can_meet(id, player.id, Some("accepted")).await
    {
        return refusal;
    }
    match matches::ready_to_play(&state.pool, id, player.id, request.ready).await {
        Ok(Ok(found)) => {
            let partner = found.is_partner(player.id);
            info!(target: "profiles", match_id = id, player_id = player.id, partner, ready = request.ready, stage = found.stage(), "ready to play");
            // Taken back: the player's game, which may have said it is ready
            // a moment ago, must not pair the set with the opponent's.
            if !request.ready
                && let Some(side) = found.member_side(player.id)
            {
                state.pairings.unready(id, Seat { side, partner });
            }
            state.respond(StatusCode::OK, &found, &player).await
        }
        Ok(Err(refusal)) => state.refused_to(refusal, id, player.id).await,
        Err(error) => database_error(error),
    }
}

/// The player plays the ended set again with the same opponent and rules;
/// the stadium is the new set's turn's pick. A co-op set's leader plays it
/// again with the same partner, at once, and picks the stadium.
pub(super) async fn rematch(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    body: Bytes,
) -> Response {
    let pick = match Pick::from_body(&body) {
        Ok(pick) => pick,
        Err(problem) => return json_error(StatusCode::BAD_REQUEST, &problem),
    };
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    // A co-op set is played again by the same party, led by the player.
    let coop = match matches::get(&state.pool, id, player.id).await {
        Ok(Some(found)) if found.coop => match state.coop_partner(player.id).await {
            Ok(partner) if partner == found.opponent(player.id) => true,
            Ok(_) => return coop_party_shape(),
            Err(refusal) => return refusal,
        },
        // Nobody plays again with a player one of them blocked since.
        Ok(Some(found)) => {
            match refuses_block(&state, player.id, found.opponent(player.id)).await {
                Ok(None) => false,
                Ok(Some(refusal)) => return refusal,
                Err(error) => return database_error(error),
            }
        }
        Ok(None) => false,
        Err(error) => return database_error(error),
    };
    if let Err(response) = state.sweep().await {
        return response;
    }
    if !coop && let Err(response) = state.may_take(id, &player, pick.uneven).await {
        return response;
    }
    if let Err(refusal) = state.set_can_meet(id, player.id, None).await {
        return refusal;
    }
    match matches::rematch(
        &state.pool,
        id,
        player.id,
        pick.stadium.as_deref(),
        &state.side_of(),
        pick.ready_check,
        pick.viewable,
    )
    .await
    {
        Ok(Ok(found)) => {
            info!(target: "profiles", match_id = found.id, rematch_of = id, player_id = player.id, stage = found.stage(), partners = ?found.partners, uneven = found.uneven, viewable = found.viewable, "rematch");
            state.respond(StatusCode::OK, &found, &player).await
        }
        Ok(Err(refusal)) => state.refused_to(refusal, id, player.id).await,
        Err(error) => database_error(error),
    }
}

#[derive(Deserialize)]
pub(super) struct Ready {
    /// The WFC profile the game is logged in as, proven with
    /// `POST /api/v1/wfc`.
    profile_id: i32,
    /// The hash of the rules the game applies.
    rules_hash: String,
}

/// The player's game is online and plays by the match's rules: keep it for
/// the match in RANKED. The port says it again every few seconds. A
/// partner's game too: it takes their seat in the set.
pub(super) async fn ready(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<Ready>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let found = match matches::get_member(&state.pool, id, player.id).await {
        Ok(Some(found)) if found.state == "accepted" => found,
        Ok(Some(found)) => return refused(Refusal::State(found.state)),
        Ok(None) => return refused(Refusal::NotFound),
        Err(error) => return database_error(error),
    };
    let side = found
        .member_side(player.id)
        .expect("the match is the player's");
    let seat = if found.is_partner(player.id) {
        Seat::partner(side)
    } else {
        Seat::leader(side)
    };
    // The game still plays the set, even if the checks below refuse it (a
    // GPCM login lost after a restart, while the match goes on): the sweep
    // ends a set only once its game stopped calling.
    if let Err(error) = matches::game_called(&state.pool, found.id, seat).await {
        return database_error(error);
    }
    if request.rules_hash != found.rules_hash {
        return json_error(
            StatusCode::CONFLICT,
            "the game applies other rules than the match's",
        );
    }
    let profile = match players::wfc_profiles(&state.pool, player.id).await {
        Ok(profiles) => profiles
            .into_iter()
            .find(|profile| profile.profile_id == request.profile_id),
        Err(error) => return database_error(error),
    };
    let Some(profile) = profile else {
        return json_error(
            StatusCode::CONFLICT,
            "that WFC profile is not yours: prove its login first",
        );
    };
    if state.gpcm.logged_in_from(profile.profile_id).is_none() {
        return json_error(StatusCode::CONFLICT, "that WFC profile is not online");
    }
    let pairing = state.pairings.ready(
        found.id,
        seat,
        found.set_games(),
        profile.profile_id,
        &profile.game,
    );
    // Its ranked search (and the match it finds) is the set's, not RANKED,
    // also when it began before this ready.
    state.gpcm.plays_set(profile.profile_id, found.id);
    // Another game of the player's took the set: this one leaves it.
    if pairing != Pairing::Replaced
        && let Err(error) =
            matches::game_ready(&state.pool, found.id, seat, pairing == Pairing::Paired).await
    {
        return database_error(error);
    }
    Json(json!({
        "paired": pairing == Pairing::Paired,
        "replaced": pairing == Pairing::Replaced,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub(super) struct Report {
    games: Vec<Game>,
}

/// The player's game reports the series it played.
pub(super) async fn report(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<Report>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    match matches::report(&state.pool, id, player.id, &request.games).await {
        Ok(Ok(found)) => {
            info!(target: "profiles", match_id = id, player_id = player.id, state = found.state, "reported");
            if !found.is_open() {
                state.pairings.end(id);
            }
            state.respond(StatusCode::OK, &found, &player).await
        }
        Ok(Err(refusal)) => state.refused_to(refusal, id, player.id).await,
        Err(error) => database_error(error),
    }
}

#[derive(Deserialize)]
pub(super) struct Forfeit {
    /// The games played to the end before the forfeit; none during the
    /// first.
    #[serde(default)]
    games: Vec<Game>,
}

/// The player gives up the set their game plays: the opponent wins it
/// (docs/profiles.md, "Forfeit").
pub(super) async fn forfeit(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(request): Json<Forfeit>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    match matches::forfeit(&state.pool, id, player.id, &request.games).await {
        Ok(Ok(found)) => {
            info!(target: "profiles", match_id = id, player_id = player.id, games = request.games.len(), "forfeited");
            state.pairings.end(id);
            state.respond(StatusCode::OK, &found, &player).await
        }
        Ok(Err(refusal)) => state.refused_to(refusal, id, player.id).await,
        Err(error) => database_error(error),
    }
}

impl ProfilesState {
    /// Ends the sets that waited too long or lost a player, and their
    /// pairings.
    pub(super) async fn sweep(&self) -> Result<(), Response> {
        let ended = if self
            .unheard_until
            .is_some_and(|until| Instant::now() < until)
        {
            matches::sweep_unanswered(&self.pool).await
        } else {
            matches::sweep(&self.pool).await
        };
        self.pairings.end_all(ended.map_err(database_error)?);
        // Tournament sets go on from their matches' ends.
        self.pairings.end_all(
            super::tournaments::store::advance(&self.pool)
                .await
                .map_err(database_error)?,
        );
        // Players an admin entered in a tournament take their places once
        // they are here.
        super::tournaments::store::seat_invited(&self.pool)
            .await
            .map_err(database_error)?;
        // Players who closed Recharged leave their parties, before the
        // searches pair players by them, and the ready checks of parties
        // that changed end.
        self.sweep_parties().await?;
        self.sweep_ready_checks().await?;
        // Searches ask their next player.
        search::advance(
            &self.pool,
            &self.busy_profiles(),
            &self.parties.shapes(),
            &self.versions,
        )
        .await
        .map_err(database_error)?;
        self.advance_ranked_queue(false).await
    }

    /// Moves the RANKED queue on (docs/profiles.md, "RANKED queue"); `wait`:
    /// after another sweep, not in its place.
    async fn advance_ranked_queue(&self, wait: bool) -> Result<(), Response> {
        ranked_queue::advance(
            &self.pool,
            &self.pairings,
            &self.busy_profiles(),
            &self.parties.shapes().paired,
            wait,
        )
        .await
        .map_err(database_error)
    }

    /// Calls off the ready checks whose parties changed since they started
    /// (docs/profiles.md, "Ready checks"): a partner left or was taken out,
    /// or a local player 2 came or went on one side only.
    async fn sweep_ready_checks(&self) -> Result<(), Response> {
        let waiting = matches::waiting_ready_checks(&self.pool)
            .await
            .map_err(database_error)?;
        for found in waiting {
            if self.ready_check_parties_fit(&found) {
                continue;
            }
            if matches::call_off_ready_check(&self.pool, found.id)
                .await
                .map_err(database_error)?
            {
                info!(target: "profiles", match_id = found.id, "ready check called off: the parties changed");
                self.pairings.end(found.id);
            }
        }
        Ok(())
    }

    /// Whether the parties are still those of `found`'s ready check: a
    /// co-op set's leader and partner one party, each side's partner as it
    /// was, and as many players on both sides, or two against one, as then.
    fn ready_check_parties_fit(&self, found: &Match) -> bool {
        if found.coop {
            return self.parties.partner(found.home) == Some(found.away);
        }
        [
            self.parties.partner(found.home),
            self.parties.partner(found.away),
        ] == found.partners
            && (self.parties.team_size(found.home) != self.parties.team_size(found.away))
                == found.uneven
    }

    /// The refusal of a READY in `found`'s ready check, if the parties no
    /// longer fit it (the sweep calls it off), it is two against one and the
    /// computer's game doesn't play that (`uneven`), or a co-op set's partner
    /// closed Recharged.
    async fn ready_check_fits(&self, found: &Match, uneven: bool) -> Result<(), Response> {
        if found.coop {
            return match self.coop_partner(found.home).await {
                Ok(partner) if partner == found.away => Ok(()),
                Ok(_) => Err(coop_party_shape()),
                Err(refusal) => Err(refusal),
            };
        }
        if !self.ready_check_parties_fit(found) {
            return Err(coded_error(
                StatusCode::CONFLICT,
                "party_shape",
                "The parties changed: start it again.",
            ));
        }
        if found.uneven && !uneven {
            return Err(needs_uneven());
        }
        Ok(())
    }

    /// The answer that refuses `player_id` a search for a random opponent:
    /// a party of two finds none (docs/profiles.md, "Parties"). Its leader
    /// challenges another party instead, and the other member starts no
    /// match.
    fn refuses_one_on_one(&self, player_id: i64) -> Option<Response> {
        match self.parties.role(player_id) {
            Role::Alone => None,
            Role::Leader => Some(coded_error(
                StatusCode::CONFLICT,
                "in_party",
                "Leave your party to play one on one.",
            )),
            Role::Member => Some(not_leader()),
        }
    }

    /// The answer that refuses `player_id` starting or answering a set: the
    /// other member of a party of two leaves that to its leader
    /// (docs/profiles.md, "Sets of a party").
    fn refuses_member(&self, player_id: i64) -> Option<Response> {
        (self.parties.role(player_id) == Role::Member).then(not_leader)
    }

    /// The answer that refuses a set of `player_id`'s side against
    /// `opponent`'s: the opponent is the other member of a party, whose
    /// leader plays for it, or the two sides have different numbers of
    /// players and `player_id`'s game doesn't play that (`uneven`;
    /// docs/profiles.md, "Two against one").
    fn refuses_sides(&self, player_id: i64, opponent: i64, uneven: bool) -> Option<Response> {
        if self.parties.role(opponent) == Role::Member {
            return Some(coded_error(
                StatusCode::CONFLICT,
                "in_party",
                "Challenge their party leader.",
            ));
        }
        (!uneven && self.parties.team_size(player_id) != self.parties.team_size(opponent))
            .then(needs_uneven)
    }

    /// The online partner `player_id` plays a co-op set with
    /// (docs/profiles.md, "Co-op against the CPU"): the other member of
    /// their party of two, which they lead, while that one has Recharged
    /// open.
    async fn coop_partner(&self, player_id: i64) -> Result<i64, Response> {
        let partner = match self.parties.role(player_id) {
            Role::Member => return Err(not_leader()),
            Role::Alone => None,
            Role::Leader => self.parties.partner(player_id),
        };
        let Some(partner) = partner else {
            return Err(coop_party_shape());
        };
        match players::is_online(&self.pool, partner).await {
            Ok(true) => Ok(partner),
            Ok(false) => Err(coded_error(
                StatusCode::CONFLICT,
                "partner_offline",
                "Your partner doesn't have Recharged open.",
            )),
            Err(error) => Err(database_error(error)),
        }
    }

    /// Whether `player` may take match `id`, a challenge or a rematch: as a
    /// challenge of theirs, by [`Self::refuses_member`] and
    /// [`Self::refuses_sides`] (`uneven`: their game plays two against one).
    /// Whether it is theirs, the answer says.
    async fn may_take(&self, id: i64, player: &Player, uneven: bool) -> Result<(), Response> {
        // Without any party or local player 2, nothing to look at.
        if self.parties.is_empty() {
            return Ok(());
        }
        if let Some(refusal) = self.refuses_member(player.id) {
            return Err(refusal);
        }
        match matches::get(&self.pool, id, player.id).await {
            Ok(Some(found)) => self
                .refuses_sides(player.id, found.opponent(player.id), uneven)
                .map_or(Ok(()), Err),
            Ok(None) => Ok(()),
            Err(error) => Err(database_error(error)),
        }
    }

    /// Refuses `player_id` a set of the two `leaders` (a co-op set's leader
    /// and partner) in which two games can't meet, as those of different
    /// online versions (docs/profiles.md, "Versions"): they would search for
    /// each other forever.
    async fn can_meet(&self, player_id: i64, leaders: [i64; 2]) -> Result<(), Response> {
        // Whoever plays for the two sides now, the player who asks first.
        let mut players = vec![player_id];
        for leader in leaders {
            for member in [Some(leader), self.parties.partner(leader)] {
                players.extend(member.filter(|member| !players.contains(member)));
            }
        }
        let Some(Apart { older, newer }) = self.versions.apart(&players) else {
            return Ok(());
        };
        info!(target: "profiles", player_id, older, newer, "refused: different online versions");
        let name = async |id| match players::player(&self.pool, id).await {
            Ok(found) => {
                Ok(found.map_or_else(|| "the other player".to_owned(), |found| found.name))
            }
            Err(error) => Err(database_error(error)),
        };
        let (older_name, newer_name) = (name(older).await?, name(newer).await?);
        let (code, who) = if older == player_id {
            ("version_older", format!("{newer_name} has a newer one"))
        } else if newer == player_id {
            ("version_newer", format!("{older_name} has an older one"))
        } else {
            (
                "version_other",
                format!("{older_name} has an older one than {newer_name}"),
            )
        };
        // Short: the game shows it for a moment, after "Your challenge to
        // Luigi didn't go out: ".
        let body = json!({
            "error": format!("You need the same version of Recharged: {who}."),
            "code": code,
            "older": older_name,
            "newer": newer_name,
        });
        Err((StatusCode::CONFLICT, Json(body)).into_response())
    }

    /// [`Self::can_meet`] for set `id` of `player_id`'s, only while it is
    /// `state` if one is given. Whether it is theirs, and open, the answer
    /// says.
    async fn set_can_meet(
        &self,
        id: i64,
        player_id: i64,
        state: Option<&str>,
    ) -> Result<(), Response> {
        match matches::get(&self.pool, id, player_id).await {
            Ok(Some(found)) if state.is_none_or(|state| found.state == state) => {
                self.can_meet(player_id, [found.home, found.away]).await
            }
            Ok(_) => Ok(()),
            Err(error) => Err(database_error(error)),
        }
    }

    /// Each player's side of a set, as the parties stand
    /// ([`matches::SideOf`]).
    fn side_of(&self) -> impl Fn(i64) -> Side + Sync + '_ {
        |player_id| self.parties.side(player_id)
    }

    /// The answer to `player_id`'s request about set `id` that `refusal`
    /// refuses: a partner of the set, who has no say in it (its leaders
    /// answer, get ready, report and forfeit for their side), is told so.
    async fn refused_to(&self, refusal: Refusal, id: i64, player_id: i64) -> Response {
        if refusal == Refusal::NotFound {
            match matches::find(&self.pool, id).await {
                Ok(Some(found)) if found.is_partner(player_id) => return not_leader(),
                Ok(_) => {}
                Err(error) => return database_error(error),
            }
        }
        refused(refusal)
    }

    /// The WFC profiles in the game's own online matchmaking or match now
    /// (DWC's status 2 to 6): their players are busy for searches.
    fn busy_profiles(&self) -> Vec<i32> {
        self.gpcm
            .presence()
            .into_iter()
            .filter(|(_, presence)| matches!(presence.status, Some(2..=6)))
            .map(|(profile_id, _)| profile_id)
            .collect()
    }

    /// Who is in the game's own RANKED search for one player whom `search`,
    /// a RANKED search by the player's game, would meet there now
    /// (docs/profiles.md, "RANKED queue"): searching by DWC's status too (a
    /// session outlasts its search a while), no game kept for a set, none of
    /// the player's own, of somebody they blocked or who blocked them, and
    /// where RANKED needs Discord only those of Discord players with their
    /// mariostrikers.gg profile. `{"count", "since"}`, since when the
    /// longest of them searches, or null for nobody.
    async fn ranked_searching(
        &self,
        player_id: i64,
        search: RankedSearch,
    ) -> Result<Value, sqlx::Error> {
        let since: HashMap<i32, Option<OffsetDateTime>> = self
            .gpcm
            .presence()
            .into_iter()
            .filter(|(_, presence)| presence.status == Some(3))
            .map(|(profile_id, presence)| (profile_id, presence.status_since))
            .collect();
        let mut profiles = serverbrowser::ranked_searchers(
            &self.pairings,
            &self.master.sessions(),
            search.version,
            search.rules,
        );
        profiles.retain(|profile_id| since.contains_key(profile_id));
        if !profiles.is_empty() {
            profiles = ranked_queue::others_to_meet(&self.pool, player_id, &profiles).await?;
        }
        if self.config.ranked_discord_only() && !profiles.is_empty() {
            let ready =
                serverbrowser::DiscordGate::new(self.pool.clone(), self.config.test_sign_in)
                    .players(&profiles)
                    .await
                    .ready;
            profiles.retain(|profile_id| ready.contains(profile_id));
        }
        if profiles.is_empty() {
            return Ok(Value::Null);
        }
        let longest = profiles
            .iter()
            .filter_map(|profile_id| since.get(profile_id).copied().flatten())
            .min()
            .unwrap_or_else(OffsetDateTime::now_utc);
        Ok(json!({ "count": profiles.len(), "since": longest.unix_timestamp() }))
    }

    async fn respond(&self, status: StatusCode, found: &Match, player: &Player) -> Response {
        match self.view(found, player).await {
            Ok(view) => (status, Json(view)).into_response(),
            Err(error) => database_error(error),
        }
    }

    /// `found` as `player` sees it (docs/profiles.md, "Matches"): a partner
    /// in a set of parties sees it from their leader's side
    /// (docs/profiles.md, "Sets of a party"); in a co-op set each of the two
    /// sees the other as the opponent (docs/profiles.md, "Co-op against the
    /// CPU").
    pub(super) async fn view(&self, found: &Match, player: &Player) -> Result<Value, sqlx::Error> {
        let side = found.member_side(player.id).unwrap_or(0);
        // Who plays for the player's side: they themselves, or their leader.
        let leader = found.leader(side);
        let opponent_id = found.leader(1 - side);
        let opponent = self.set_player(opponent_id).await?;
        let opponent_online = players::is_online(&self.pool, opponent_id).await?;
        let reported = matches::reported(&self.pool, found.id, leader).await?;
        let ended = matches!(found.state.as_str(), "finished" | "disputed");
        let mut games = if ended {
            matches::games(&self.pool, found.id, leader).await?
        } else {
            Vec::new()
        };
        // A co-op set's one report, from the players' side, is both's.
        if ended && found.coop && games.is_empty() {
            games = matches::games(&self.pool, found.id, opponent_id).await?;
        }
        // A co-op set's is the players' (`you`, for both) or the CPU's.
        let winner = match (found.state.as_str(), found.winner) {
            ("finished", _) if found.coop => match found.coop_result.as_deref() {
                Some("players") => json!("you"),
                Some("cpu") => json!("opponent"),
                _ => json!("draw"),
            },
            ("finished", Some(winner)) if winner == leader => json!("you"),
            ("finished", Some(_)) => json!("opponent"),
            ("finished", None) => json!("draw"),
            _ => Value::Null,
        };
        // In a co-op set each of the two plays at their own computer.
        let local_players = if found.coop {
            json!({"you": 1, "opponent": 1})
        } else {
            json!({
                "you": self.parties.local_players(player.id),
                "opponent": self.parties.local_players(opponent_id),
            })
        };
        let forfeited_by = found.forfeited_by.map(|forfeiter| {
            if forfeiter == leader {
                "you"
            } else {
                "opponent"
            }
        });
        let tournament = match found.tournament_set {
            Some(set) => super::tournaments::store::set_context(&self.pool, set, leader).await?,
            None => None,
        };
        let unix = |time: Option<OffsetDateTime>| time.map(OffsetDateTime::unix_timestamp);
        let stage = found.stage();
        let mut view = json!({
            "id": found.id,
            "state": found.state,
            "stage": stage,
            "reason": (stage == "dissolved").then_some(found.state.as_str()),
            "side": if side == 0 { "challenger" } else { "challenged" },
            "opponent": opponent,
            "you_mariostrikers": player.mariostrikers,
            "rule_set": found.rule_set,
            "rules": found.rules,
            "rules_hash": found.rules_hash,
            "paired": self.pairings.pairing(found.id) == Pairing::Paired,
            "reported": reported,
            "winner": winner,
            "games": games,
            "created_at": found.created_at.unix_timestamp(),
            "you_ready": found.ready_at[side].is_some(),
            "opponent_ready": found.ready_at[1 - side].is_some(),
            "opponent_online": opponent_online,
            "go_at": unix(found.go_at),
            "playing_at": unix(found.playing_at),
            "rematch_of": found.rematch_of,
            "first_pick": found.first_pick.map(|first| if first == leader { "you" } else { "opponent" }),
            "random": found.random,
            "forfeited_by": forfeited_by,
            "forfeited_at": unix(found.forfeited_at),
            "tournament": tournament,
            "local_players": local_players,
            "uneven": found.uneven,
            "viewable": found.viewable,
            "coop": found.coop,
            "coop_result": found.coop_result,
            "ready_check": found.ready_check.then(|| self.ready_check_view(found, side)),
        });
        player.flag.put(&mut view, "you_");
        if let Some(team) = self.team(found, player.id, side).await? {
            view["team"] = team;
        }
        Ok(view)
    }

    /// `found`'s ready check (docs/profiles.md, "Ready checks") as a player
    /// on `side` sees it: who started it, how long it still waits, and each
    /// computer's answer.
    fn ready_check_view(&self, found: &Match, side: usize) -> Value {
        let waiting = found.state == "challenged";
        let expires_at =
            found.created_at + time::Duration::seconds(i64::from(matches::READY_CHECK_SECS));
        let left = (expires_at - OffsetDateTime::now_utc())
            .as_seconds_f64()
            .ceil();
        // Left without NOT NOW: it went (accepted, then played), expired, or
        // ended another way.
        let went = !matches!(
            found.state.as_str(),
            "challenged" | "declined" | "cancelled" | "expired" | "dissolved"
        );
        let computers: Vec<Value> = found
            .computers()
            .into_iter()
            .map(|(player_id, computer_side, ready_at)| {
                let answer = if found.ended_by == Some(player_id)
                    && matches!(found.state.as_str(), "declined" | "cancelled")
                {
                    "not_now"
                } else if went || ready_at.is_some() {
                    "ready"
                } else {
                    "waiting"
                };
                // A partner plays alone at their computer; a leader may have
                // a local player 2 at theirs.
                let players = if found.coop || found.is_partner(player_id) {
                    1
                } else {
                    self.parties.local_players(player_id)
                };
                json!({
                    "player_id": player_id,
                    "team": if found.coop || computer_side == side { "yours" } else { "theirs" },
                    "players": players,
                    "answer": answer,
                })
            })
            .collect();
        json!({
            "started_by": found.home,
            "expires_at": expires_at.unix_timestamp(),
            "expires_in": if waiting { left.max(0.0) as i64 } else { 0 },
            "computers": computers,
            "ended_by": found.ended_by,
        })
    }

    /// The other players of a set with a party of two (docs/profiles.md,
    /// "Sets of a party"), as `player_id` on `side` sees them; none in a set
    /// without online partners.
    async fn team(
        &self,
        found: &Match,
        player_id: i64,
        side: usize,
    ) -> Result<Option<Value>, sqlx::Error> {
        if found.partners == [None, None] {
            return Ok(None);
        }
        let is_partner = found.is_partner(player_id);
        // A partner's partner is their leader.
        let partner = if is_partner {
            Some(found.leader(side))
        } else {
            found.partners[side]
        };
        let mut team = json!({
            "you": if is_partner { "partner" } else { "leader" },
            "games": found.set_games().iter().sum::<usize>(),
        });
        for (key, member) in [
            ("partner", partner),
            ("opponent_partner", found.partners[1 - side]),
        ] {
            let Some(member) = member else { continue };
            if let Some(mut view) = self.set_player(member).await? {
                view["online"] = json!(players::is_online(&self.pool, member).await?);
                team[key] = view;
            }
        }
        Ok(Some(team))
    }

    /// `player_id` as a set shows them to its other players: the opponent,
    /// and the partners in a set of parties.
    async fn set_player(&self, player_id: i64) -> Result<Option<Value>, sqlx::Error> {
        let Some(found) = players::player(&self.pool, player_id).await? else {
            return Ok(None);
        };
        let wfc = players::wfc_profiles(&self.pool, player_id).await?;
        let mut view = json!({
            "id": found.id,
            "name": found.name,
            "avatar_url": found.avatar_url,
            "mii_data": found.mii_data,
            "discord": found.discord,
            "account": found.account,
            "friend_code": found.friend_code,
            "wfc": wfc,
            "mariostrikers": found.mariostrikers,
        });
        found.flag.put(&mut view, "");
        Ok(Some(view))
    }
}

/// The refusal of a set of two against one to a game that didn't say it
/// plays one (docs/profiles.md, "Two against one").
fn needs_uneven() -> Response {
    coded_error(
        StatusCode::CONFLICT,
        "party_shape",
        "Two against one needs the newest Recharged on every computer.",
    )
}

/// The refusal of what only a party's leader does (docs/profiles.md, "Sets
/// of a party").
fn not_leader() -> Response {
    coded_error(
        StatusCode::FORBIDDEN,
        "not_leader",
        "Only the party leader can do that.",
    )
}

/// The refusal of a co-op set to a player without a party of two with an
/// online partner (a local player 2 plays no co-op set).
fn coop_party_shape() -> Response {
    coded_error(
        StatusCode::CONFLICT,
        "party_shape",
        "Co-op needs a party of two: invite a friend.",
    )
}

fn refused(refusal: Refusal) -> Response {
    match refusal {
        Refusal::NotFound => json_error(StatusCode::NOT_FOUND, "no such match of yours"),
        Refusal::State(state) => json_error(StatusCode::CONFLICT, &format!("the match is {state}")),
        Refusal::NotYours => json_error(
            StatusCode::FORBIDDEN,
            "only the challenged player answers a challenge",
        ),
        Refusal::Busy => json_error(
            StatusCode::CONFLICT,
            "you or your opponent already have a match to play",
        ),
        Refusal::BadReport(problem) => json_error(StatusCode::BAD_REQUEST, &problem),
        Refusal::Reported => json_error(StatusCode::CONFLICT, "your game has reported this match"),
        Refusal::NotYourPick => json_error(
            StatusCode::FORBIDDEN,
            "the stadium is the pick of the player whose turn the set is",
        ),
        Refusal::BadStadium(problem) => json_error(StatusCode::BAD_REQUEST, &problem),
        Refusal::Coop => json_error(
            StatusCode::CONFLICT,
            "a co-op set has no forfeit: cancel it instead",
        ),
        Refusal::NoReadyCheck => json_error(
            StatusCode::CONFLICT,
            "this set has no ready check: its challenged leader accepts or declines it",
        ),
        Refusal::Uneven => coded_error(
            StatusCode::CONFLICT,
            "party_shape",
            "The players changed since this challenge: start it again.",
        ),
    }
}
