//! The game's requests about its player's party (docs/profiles.md,
//! "Parties"). Each answers the party as [`view`] shows it; a refusal has a
//! `code` besides its sentence.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use tracing::info;

use super::{Invited, Refusal, Role};
use crate::profiles::{
    ProfilesState, blocks, chat, coded_error, database_error, friends, matches,
    players::{self, Activity, Listed, Player},
    search,
};

/// The player's party as they see it, and whether their game should follow
/// it closely (a party, a local player 2 or invites either way):
///
/// ```json
/// {"id": 7, "leader": 12, "members": [Listed, Listed], "guest": false,
///  "invites": [{"from": Listed, "expires_in": 41}],
///  "invites_sent": [{"to": Listed, "expires_in": 41}],
///  "ended": {"by": Listed, "why": "left", "at": 1765300000}}
/// ```
pub(in crate::profiles) async fn view(
    state: &ProfilesState,
    player_id: i64,
) -> Result<(Value, bool), sqlx::Error> {
    let seen = state.parties.seen(player_id);
    let mut ids: Vec<i64> = seen
        .party
        .iter()
        .flat_map(|party| party.members.iter().copied())
        .chain(seen.invites.iter().map(|&(from, _)| from))
        .chain(seen.invites_sent.iter().map(|&(to, _)| to))
        .chain(seen.ended.map(|ended| ended.by))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    // Most players have no party: their view costs no query.
    let mut listed = if ids.is_empty() {
        Vec::new()
    } else {
        players::listed(&state.pool, player_id, &ids).await?
    };
    state.mark_parties(&mut listed);
    let find = |id: i64| listed.iter().find(|entry| entry.player.id == id);
    let members: Vec<&Listed> = seen
        .party
        .iter()
        .flat_map(|party| party.members.iter())
        .filter_map(|&id| find(id))
        .filter(|member| member.online)
        .collect();
    let invites: Vec<Value> = seen
        .invites
        .iter()
        .filter_map(|&(from, left)| Some(json!({ "from": find(from)?, "expires_in": left })))
        .collect();
    let invites_sent: Vec<Value> = seen
        .invites_sent
        .iter()
        .filter_map(|&(to, left)| Some(json!({ "to": find(to)?, "expires_in": left })))
        .collect();
    let ended = seen.ended.and_then(|ended| {
        Some(json!({
            "by": find(ended.by)?,
            "why": ended.why.name(),
            "at": ended.at.unix_timestamp(),
        }))
    });
    let view = json!({
        "id": seen.party.as_ref().map_or(0, |party| party.id),
        "leader": seen.party.as_ref().map_or(player_id, |party| party.leader),
        "members": members,
        "guest": seen.guest,
        "invites": invites,
        "invites_sent": invites_sent,
        "ended": ended,
    });
    Ok((view, seen.lively()))
}

/// The answer of every party request: the player's party.
async fn answer(state: &ProfilesState, player_id: i64) -> Response {
    match view(state, player_id).await {
        Ok((view, _)) => Json(view).into_response(),
        Err(error) => database_error(error),
    }
}

/// The player of the request, once the sets, searches and parties moved on.
async fn player(state: &ProfilesState, headers: &HeaderMap) -> Result<Player, Response> {
    let player = state.signed_in(headers).await?;
    state.sweep().await?;
    Ok(player)
}

/// Whether `player_id` has a set that is open, goes or plays, as a leader
/// or a partner.
async fn in_set(pool: &PgPool, player_id: i64) -> Result<bool, sqlx::Error> {
    Ok(matches::current(pool, player_id)
        .await?
        .is_some_and(|found| found.state == "accepted"))
}

/// Whether `player_id`'s party is in a set that is open, goes or plays: one
/// with an online partner on their side, with their local player 2, or a
/// co-op set. It keeps its players until the set is over (docs/profiles.md,
/// "Sets of a party", "Co-op against the CPU").
async fn party_in_set(state: &ProfilesState, player_id: i64) -> Result<bool, sqlx::Error> {
    let guest = state.parties.has_guest(player_id);
    if !guest && state.parties.role(player_id) == Role::Alone {
        return Ok(false);
    }
    Ok(matches::current(&state.pool, player_id)
        .await?
        .is_some_and(|found| {
            found.state == "accepted"
                && (guest
                    || found.coop
                    || found
                        .member_side(player_id)
                        .is_some_and(|side| found.partners[side].is_some()))
        }))
}

/// The refusal of a change to a party in a set ([`party_in_set`]).
fn in_set_refusal() -> Response {
    coded_error(
        StatusCode::CONFLICT,
        "in_set",
        "Your set goes on: change your party after it.",
    )
}

/// The refusal of a leader's change to their party in a set, if it is.
async fn leader_in_set(state: &ProfilesState, player_id: i64) -> Option<Response> {
    if state.parties.role(player_id) != Role::Leader {
        return None;
    }
    match party_in_set(state, player_id).await {
        Ok(true) => Some(in_set_refusal()),
        Ok(false) => None,
        Err(error) => Some(database_error(error)),
    }
}

/// The searches of the two players of a party that formed stop: a party of
/// two plays no one-on-one set.
async fn stop_searches(state: &ProfilesState, members: [i64; 2]) -> Result<(), sqlx::Error> {
    for player_id in members {
        if let Some(match_id) = search::stop(&state.pool, player_id).await? {
            state.pairings.end(match_id);
        }
    }
    Ok(())
}

fn leader_refusal(refusal: Refusal) -> Response {
    match refusal {
        Refusal::NotLeader => coded_error(
            StatusCode::FORBIDDEN,
            "not_leader",
            "Only the party leader can do that.",
        ),
        _ => coded_error(
            StatusCode::NOT_FOUND,
            "not_member",
            "That player isn't in your party.",
        ),
    }
}

/// `GET /api/v1/party`.
pub(in crate::profiles) async fn get(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
) -> Response {
    let player = match player(&state, &headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    answer(&state, player.id).await
}

#[derive(Deserialize)]
pub(in crate::profiles) struct Whom {
    player_id: i64,
}

#[derive(Deserialize)]
pub(in crate::profiles) struct InviteRequest {
    player_id: i64,
    /// The inviting player's Discord says the two are friends there, as a
    /// challenge says it: the server keeps no Discord friends, so it takes
    /// their word (docs/profiles.md, "Parties").
    #[serde(default)]
    discord_friend: bool,
}

/// Whether `player_id` may invite `to`: friends, or Discord friends by the
/// player's word unless one of them blocked the other.
async fn may_invite(
    pool: &PgPool,
    player_id: i64,
    to: i64,
    discord_friend: bool,
) -> Result<bool, sqlx::Error> {
    if chat::may_chat(pool, player_id, to).await? {
        return Ok(true);
    }
    Ok(discord_friend
        && !blocks::blocks(pool, player_id, to).await?
        && !blocks::blocks(pool, to, player_id).await?)
}

/// `POST /api/v1/party/invites`: the player invites a friend who is in the
/// game's menus, or sends the invite again; when the friend had invited the
/// player, the player accepts that invite.
pub(in crate::profiles) async fn invite(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(request): Json<InviteRequest>,
) -> Response {
    let player = match player(&state, &headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let to = request.player_id;
    if to == player.id {
        return coded_error(
            StatusCode::BAD_REQUEST,
            "yourself",
            "You can't invite yourself.",
        );
    }
    match players::player(&state.pool, to).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return coded_error(
                StatusCode::NOT_FOUND,
                "no_player",
                "There is no such player.",
            );
        }
        Err(error) => return database_error(error),
    }
    match may_invite(&state.pool, player.id, to, request.discord_friend).await {
        Ok(true) => {}
        Ok(false) => {
            return coded_error(
                StatusCode::FORBIDDEN,
                "not_friends",
                "Only friends can be invited to a party.",
            );
        }
        Err(error) => return database_error(error),
    }
    let busy = || {
        coded_error(
            StatusCode::CONFLICT,
            "busy",
            "That player isn't in the game's menus right now.",
        )
    };
    match players::activity(&state.pool, to).await {
        Ok(Some(Activity::Game)) => {}
        Ok(Some(_)) => return busy(),
        Ok(None) => {
            return coded_error(StatusCode::CONFLICT, "offline", "That player isn't online.");
        }
        Err(error) => return database_error(error),
    }
    match in_set(&state.pool, to).await {
        Ok(false) => {}
        Ok(true) => return busy(),
        Err(error) => return database_error(error),
    }
    match state.parties.invite(player.id, to) {
        Ok(Invited::Sent | Invited::Again) => {
            info!(target: "profiles", player_id = player.id, to, "party invite");
        }
        Ok(Invited::Joined) => {
            if let Err(error) = stop_searches(&state, [player.id, to]).await {
                return database_error(error);
            }
        }
        Err(Refusal::TheirsFull) => {
            return coded_error(
                StatusCode::CONFLICT,
                "in_party",
                "That player is in a party already.",
            );
        }
        Err(Refusal::OwnFull) => {
            return coded_error(StatusCode::CONFLICT, "party_full", "Your party is full.");
        }
        Err(_) => {
            return coded_error(
                StatusCode::CONFLICT,
                "too_many_invites",
                &format!(
                    "{} of your invites wait for an answer: take one back first.",
                    super::MAX_INVITES
                ),
            );
        }
    }
    answer(&state, player.id).await
}

/// `POST /api/v1/party/invites/{player_id}/accept`: the player accepts the
/// invite of `from`, who leads the party.
pub(in crate::profiles) async fn accept(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(from): Path<i64>,
) -> Response {
    let player = match player(&state, &headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let gone = || coded_error(StatusCode::NOT_FOUND, "invite_gone", "That invite is gone.");
    if !state.parties.invited(from, player.id) {
        return gone();
    }
    match players::is_online(&state.pool, from).await {
        Ok(true) => {}
        Ok(false) => {
            return coded_error(
                StatusCode::CONFLICT,
                "offline",
                "That player isn't online anymore.",
            );
        }
        Err(error) => return database_error(error),
    }
    match state.parties.accept(player.id, from) {
        Ok(()) => {}
        Err(Refusal::TheirsFull) => {
            return coded_error(StatusCode::CONFLICT, "party_full", "Their party is full.");
        }
        Err(Refusal::OwnFull) => {
            return coded_error(
                StatusCode::CONFLICT,
                "in_party",
                "You are in a party already.",
            );
        }
        Err(_) => return gone(),
    }
    if let Err(error) = stop_searches(&state, [from, player.id]).await {
        return database_error(error);
    }
    answer(&state, player.id).await
}

/// `DELETE /api/v1/party/invites/{player_id}`: ends the invite between the
/// player and `other`, either way.
pub(in crate::profiles) async fn decline(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(other): Path<i64>,
) -> Response {
    let player = match player(&state, &headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    state.parties.decline(player.id, other);
    answer(&state, player.id).await
}

/// `PUT /api/v1/party/leader`: the leader makes the other member the leader.
/// Not during the party's set: its leader stays.
pub(in crate::profiles) async fn hand_over(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(request): Json<Whom>,
) -> Response {
    let player = match player(&state, &headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    if let Some(refusal) = leader_in_set(&state, player.id).await {
        return refusal;
    }
    if let Err(refusal) = state.parties.hand_over(player.id, request.player_id) {
        return leader_refusal(refusal);
    }
    answer(&state, player.id).await
}

/// `DELETE /api/v1/party/members/{player_id}`: the leader takes the other
/// member out, which ends the party. Not during the party's set.
pub(in crate::profiles) async fn kick(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Path(member): Path<i64>,
) -> Response {
    let player = match player(&state, &headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    if let Some(refusal) = leader_in_set(&state, player.id).await {
        return refusal;
    }
    if let Err(refusal) = state.parties.kick(player.id, member) {
        return leader_refusal(refusal);
    }
    answer(&state, player.id).await
}

/// `DELETE /api/v1/party`: the player leaves their party, which ends, and
/// their local player 2 goes. Not while either plays a set with them.
pub(in crate::profiles) async fn leave(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
) -> Response {
    let player = match player(&state, &headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    match party_in_set(&state, player.id).await {
        Ok(false) => {}
        Ok(true) => return in_set_refusal(),
        Err(error) => return database_error(error),
    }
    state.parties.leave(player.id);
    answer(&state, player.id).await
}

#[derive(Deserialize)]
pub(in crate::profiles) struct Guest {
    guest: bool,
}

/// `PUT /api/v1/party/guest`: a local player 2 plays with the player, or no
/// longer. Not during a set: its players stay as many as they were.
pub(in crate::profiles) async fn guest(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(request): Json<Guest>,
) -> Response {
    let player = match player(&state, &headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let full = || {
        coded_error(
            StatusCode::CONFLICT,
            "party_full",
            "Your party is full: leave it to play with a local player 2.",
        )
    };
    if request.guest && state.parties.role(player.id) != Role::Alone {
        return full();
    }
    if state.parties.has_guest(player.id) != request.guest {
        match in_set(&state.pool, player.id).await {
            Ok(false) => {}
            Ok(true) => {
                return coded_error(
                    StatusCode::CONFLICT,
                    "busy",
                    "Your set goes on: change your players after it.",
                );
            }
            Err(error) => return database_error(error),
        }
    }
    if state.parties.set_guest(player.id, request.guest).is_err() {
        return full();
    }
    info!(target: "profiles", player_id = player.id, guest = request.guest, "local player 2");
    answer(&state, player.id).await
}

impl ProfilesState {
    /// Ends the parties of players who closed Recharged, and their local
    /// players 2 (docs/profiles.md, "Parties").
    pub(in crate::profiles) async fn sweep_parties(&self) -> Result<(), Response> {
        let watched = self.parties.watched();
        if watched.players.is_empty() {
            return Ok(());
        }
        let online = players::online_among(&self.pool, &watched.players)
            .await
            .map_err(database_error)?;
        self.parties.settle(&watched, &online);
        Ok(())
    }

    /// The refusal of a block between the two members of a party in a set:
    /// the party keeps its players until the set is over.
    pub(in crate::profiles) async fn may_part(
        &self,
        player_id: i64,
        other: i64,
    ) -> Result<(), Response> {
        if self.parties.partner(player_id) != Some(other) {
            return Ok(());
        }
        match party_in_set(self, player_id).await {
            Ok(false) => Ok(()),
            Ok(true) => Err(in_set_refusal()),
            Err(error) => Err(database_error(error)),
        }
    }

    /// `player_id` blocked `other`: the invite between them goes, and so does
    /// the party of the two.
    pub(in crate::profiles) fn part(&self, player_id: i64, other: i64) {
        self.parties.decline(player_id, other);
        if self.parties.partner(player_id) == Some(other)
            && self.parties.kick(player_id, other).is_err()
        {
            self.parties.leave(player_id);
        }
    }

    /// Says of each of `listed` whether their party is full
    /// ([`Listed::party`]), which [`players::listed`] leaves to this.
    pub(in crate::profiles) fn mark_parties(&self, listed: &mut [Listed]) {
        let full = self.parties.full();
        for entry in listed {
            entry.party = entry.online && full.contains(&entry.player.id);
        }
    }

    /// [`Self::mark_parties`] for a player's friends and friend requests.
    pub(in crate::profiles) fn mark_lists(&self, lists: &mut friends::Lists) {
        self.mark_parties(&mut lists.friends);
        self.mark_parties(&mut lists.requests);
        self.mark_parties(&mut lists.requests_sent);
        self.mark_parties(&mut lists.blocked);
    }
}
