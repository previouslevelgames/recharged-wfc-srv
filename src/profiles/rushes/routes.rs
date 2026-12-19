//! The launcher's and the game's requests about Ranked Rushes
//! (docs/events.md, "Routes"): the Rush to show now, with the top of its
//! standings, and one Rush with all of them, once an admin published them.
//! No session is needed; with one, the player's own row comes too, and until
//! then without its place.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use time::OffsetDateTime;

use super::store::{self, Place, Rush};
use crate::profiles::{
    ProfilesState, database_error, json_error, players::Player,
    tournaments::routes::maybe_signed_in,
};

/// The places `GET /api/v1/rushes/current` lists.
const TOP: usize = 10;

fn rush_view(rush: &Rush) -> Value {
    json!({
        "id": rush.id,
        "name": rush.name,
        "stage": rush.stage,
        "starts_at": rush.starts_at.unix_timestamp(),
        "ends_at": rush.ends_at.unix_timestamp(),
        "settled_at": rush.settled_at.map(OffsetDateTime::unix_timestamp),
        "published_at": rush.published_at.map(OffsetDateTime::unix_timestamp),
        "rule_set": rush.rule_set_id.map(|id| json!({ "id": id, "name": rush.rule_set })),
    })
}

/// A place as anybody may see it, without the average ELO of the opponents
/// met: over one match, that is the opponent's own, which they may hide on
/// mariostrikers.gg. The dashboard shows it.
fn place_view(place: &Place) -> Value {
    json!({
        "place": place.place,
        "player_id": place.player_id,
        "name": place.name,
        "wins": place.wins,
        "losses": place.losses,
        "last_win_at": place.last_win_at.map(OffsetDateTime::unix_timestamp),
    })
}

/// `rush` with the first `top` places of its standings (all of them
/// without), how many players it has, and `player`'s own row. Until they are
/// published, only that row, and no place in it: it would tell how the
/// others stand.
async fn respond(
    state: &ProfilesState,
    rush: Option<Rush>,
    top: Option<usize>,
    player: Option<&Player>,
) -> Response {
    let mut answer = json!({
        "rush": null,
        "standings": [],
        "players": null,
        "me": null,
        "now": OffsetDateTime::now_utc().unix_timestamp(),
    });
    if let Some(rush) = rush {
        let standings = match store::standings(&state.pool, &rush).await {
            Ok(standings) => standings,
            Err(error) => return database_error(error),
        };
        let me = player.and_then(|player| {
            standings
                .iter()
                .find(|place| place.player_id == Some(player.id))
        });
        answer["rush"] = rush_view(&rush);
        answer["me"] = json!(me.map(place_view));
        if rush.published_at.is_some() {
            answer["players"] = json!(standings.len());
            answer["standings"] = standings
                .iter()
                .take(top.unwrap_or(usize::MAX))
                .map(place_view)
                .collect();
        } else if me.is_some() {
            answer["me"]["place"] = Value::Null;
        }
    }
    ([(header::CACHE_CONTROL, "no-store")], Json(answer)).into_response()
}

/// `GET /api/v1/rushes/current`: the Rush to show now (running or settling,
/// else the next, else the last that finished in the past week), with its
/// top places.
pub(in crate::profiles) async fn current(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
) -> Response {
    let player = match maybe_signed_in(&state, &headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    match store::current(&state.pool).await {
        Ok(rush) => respond(&state, rush, Some(TOP), player.as_ref()).await,
        Err(error) => database_error(error),
    }
}

/// `GET /api/v1/rushes`: the Rushes the game's leaderboards show beside
/// RANKED's own, from each one's start until a day past its end, or past the
/// time its standings were published.
pub(in crate::profiles) async fn on_boards(State(state): State<Arc<ProfilesState>>) -> Response {
    match store::on_boards(&state.pool).await {
        Ok(rushes) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "rushes": rushes.iter().map(rush_view).collect::<Vec<_>>(),
                "now": OffsetDateTime::now_utc().unix_timestamp(),
            })),
        )
            .into_response(),
        Err(error) => database_error(error),
    }
}

/// `GET /api/v1/rushes/<id>`: a Rush with its whole standings.
pub(in crate::profiles) async fn get(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let player = match maybe_signed_in(&state, &headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    match store::get(&state.pool, id).await {
        Ok(Some(rush)) => respond(&state, Some(rush), None, player.as_ref()).await,
        Ok(None) => json_error(StatusCode::NOT_FOUND, "no such Ranked Rush"),
        Err(error) => database_error(error),
    }
}
