//! Stadium preferences (docs/profiles.md, "Stadium preferences"): each
//! player likes up to three stadiums and dislikes up to three, and a RANKED
//! match's stadium is drawn by both players' choices. Nothing is banned by
//! one player alone.

use std::sync::Arc;

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;

use super::{ProfilesState, database_error, json_error, rules::STADIUMS};

/// Stadiums a player likes at most, and dislikes at most.
pub const MOST: usize = 3;

/// A player's choices, by [`STADIUMS`]' names; the rest is neutral.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preferences {
    pub liked: Vec<String>,
    pub disliked: Vec<String>,
}

impl Preferences {
    /// What is wrong with them, if anything.
    fn check(&self) -> Result<(), String> {
        if self.liked.len() > MOST || self.disliked.len() > MOST {
            return Err(format!("at most {MOST} stadiums liked and {MOST} disliked"));
        }
        let chosen: Vec<&String> = self.liked.iter().chain(&self.disliked).collect();
        for (at, stadium) in chosen.iter().enumerate() {
            if !STADIUMS.contains(&stadium.as_str()) {
                return Err(format!("a stadium is one of {}", STADIUMS.join(", ")));
            }
            if chosen[..at].contains(stadium) {
                return Err(format!("{stadium} is there twice"));
            }
        }
        Ok(())
    }

    /// 1 for a stadium they like, -1 for one they dislike, 0 for the rest.
    fn of(&self, stadium: &str) -> i32 {
        let has = |list: &[String]| i32::from(list.iter().any(|chosen| chosen == stadium));
        has(&self.liked) - has(&self.disliked)
    }
}

/// How often `stadium` comes up between two players, against the others: 4
/// when both like it, 3 when one does, 2 when neither says anything (or they
/// disagree), 1 when one dislikes it, 0 when both do.
fn weight(stadium: &str, one: &Preferences, other: &Preferences) -> u32 {
    u32::try_from(2 + one.of(stadium) + other.of(stadium)).unwrap_or(0)
}

/// The stadium `at` of all the weights together ([`weight`]) falls on.
fn drawn(one: &Preferences, other: &Preferences, mut at: u32) -> &'static str {
    for stadium in STADIUMS {
        let weight = weight(stadium, one, other);
        if at < weight {
            return stadium;
        }
        at -= weight;
    }
    unreachable!("a draw beyond the weights")
}

/// A stadium for a match between two players. (Three dislikes each leave at
/// least eleven stadiums.)
fn draw(one: &Preferences, other: &Preferences) -> &'static str {
    let all = STADIUMS
        .iter()
        .map(|stadium| weight(stadium, one, other))
        .sum();
    drawn(one, other, rand::random_range(0..all))
}

/// `player_id`'s preferences.
async fn preferences(pool: &PgPool, player_id: i64) -> Result<Preferences, sqlx::Error> {
    sqlx::query_as!(
        Preferences,
        "SELECT stadiums_liked AS liked, stadiums_disliked AS disliked
         FROM players WHERE player_id = $1",
        player_id,
    )
    .fetch_one(pool)
    .await
}

/// The preferences of the player whose WFC profile `profile_id` is; none for
/// a profile without a Recharged player.
async fn preferences_of_profile(
    pool: &PgPool,
    profile_id: i32,
) -> Result<Preferences, sqlx::Error> {
    Ok(sqlx::query_as!(
        Preferences,
        "SELECT players.stadiums_liked AS liked, players.stadiums_disliked AS disliked
         FROM player_wfc_profiles bound
         JOIN players ON players.player_id = bound.player_id
         WHERE bound.profile_id = $1",
        profile_id,
    )
    .fetch_optional(pool)
    .await?
    .unwrap_or_default())
}

/// The player's own preferences.
pub(super) async fn get(State(state): State<Arc<ProfilesState>>, headers: HeaderMap) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    match preferences(&state.pool, player.id).await {
        Ok(preferences) => Json(preferences).into_response(),
        Err(error) => database_error(error),
    }
}

/// The player chooses them anew, all at once; the answer is what they are.
pub(super) async fn choose(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(chosen): Json<Preferences>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    if let Err(wrong) = chosen.check() {
        return json_error(StatusCode::UNPROCESSABLE_ENTITY, &wrong);
    }
    let saved = sqlx::query!(
        "UPDATE players SET stadiums_liked = $2, stadiums_disliked = $3 WHERE player_id = $1",
        player.id,
        &chosen.liked,
        &chosen.disliked,
    )
    .execute(&state.pool)
    .await;
    match saved {
        Ok(_) => Json(chosen).into_response(),
        Err(error) => database_error(error),
    }
}

/// The WFC profile the player meets in RANKED.
#[derive(Deserialize)]
pub(super) struct Opponent {
    opponent: i32,
}

/// The stadium of a RANKED match between the player and WFC profile
/// `opponent`, drawn anew at every ask: the game that hosts the draft asks
/// once for its match.
pub(super) async fn pick(
    State(state): State<Arc<ProfilesState>>,
    headers: HeaderMap,
    Json(Opponent { opponent }): Json<Opponent>,
) -> Response {
    let player = match state.signed_in(&headers).await {
        Ok(player) => player,
        Err(response) => return response,
    };
    let both = async {
        Ok((
            preferences(&state.pool, player.id).await?,
            preferences_of_profile(&state.pool, opponent).await?,
        ))
    };
    match both.await {
        Ok((own, theirs)) => Json(json!({ "stadium": draw(&own, &theirs) })).into_response(),
        Err(error) => database_error(error),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn chosen(liked: &[&str], disliked: &[&str]) -> Preferences {
        let list = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        Preferences {
            liked: list(liked),
            disliked: list(disliked),
        }
    }

    #[test]
    fn both_players_choices_make_a_stadium_s_weight() {
        let one = chosen(
            &["the_vice", "the_dump", "lava_pit"],
            &["storm_ship", "sand_tomb"],
        );
        let other = chosen(&["the_vice"], &["the_dump", "storm_ship", "crater_field"]);
        for (stadium, expected) in [
            ("the_vice", 4),
            ("lava_pit", 3),
            ("the_dump", 2),
            ("the_palace", 2),
            ("sand_tomb", 1),
            ("crater_field", 1),
            ("storm_ship", 0),
        ] {
            assert_eq!(weight(stadium, &one, &other), expected, "{stadium}");
            assert_eq!(weight(stadium, &other, &one), expected, "{stadium}");
        }

        // Every draw once: each stadium comes up as often as its weight.
        let all = STADIUMS.iter().map(|name| weight(name, &one, &other)).sum();
        let mut times = BTreeMap::<&str, u32>::new();
        for at in 0..all {
            *times.entry(drawn(&one, &other, at)).or_default() += 1;
        }
        assert!(!times.contains_key("storm_ship"));
        for (stadium, times) in times {
            assert_eq!(times, weight(stadium, &one, &other), "{stadium}");
        }
    }

    #[test]
    fn three_of_each_at_most_and_none_twice() {
        assert!(chosen(&[], &[]).check().is_ok());
        let three = ["the_vice", "the_dump", "lava_pit"];
        let others = ["storm_ship", "sand_tomb", "crater_field"];
        assert!(chosen(&three, &others).check().is_ok());
        assert!(chosen(&["the_classroom"], &[]).check().is_ok());
        let four = ["the_vice", "the_dump", "lava_pit", "the_palace"];
        for bad in [
            chosen(&four, &[]),
            chosen(&[], &four),
            chosen(&["the_vice", "the_vice"], &[]),
            chosen(&["the_vice"], &["the_vice"]),
            // Not in RANKED.
            chosen(&["low_poly_stadium"], &[]),
            chosen(&["random"], &[]),
        ] {
            assert!(bad.check().is_err(), "{bad:?}");
        }
    }
}
