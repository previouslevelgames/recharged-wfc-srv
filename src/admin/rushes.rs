//! The Ranked Rushes on the Events page (docs/events.md, "The admin page"):
//! made, changed, called off and deleted here. Their standings come with
//! them, as they stand or as they were made final; who won a tiebreaker is
//! said here, and they are published here.

use std::{collections::BTreeMap, sync::Arc};

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use axum_extra::extract::cookie::CookieJar;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use time::OffsetDateTime;
use tracing::info;

use super::{
    AdminState, error,
    tournaments::{Tab, database, denied, editor},
};
use crate::profiles::rushes::store::{self, Changes, Place, Refusal, Rush, Stage};

/// The Rushes of a tab of the Events page, and how many each tab has.
#[derive(Serialize)]
pub struct Rushes {
    rushes: Vec<Shown>,
    /// By tab, as the tournaments' `counts`.
    rush_counts: BTreeMap<&'static str, usize>,
}

#[derive(Serialize)]
struct Shown {
    #[serde(flatten)]
    rush: Rush,
    standings: Vec<Place>,
}

/// The tab a Rush is on: `live` until its standings are published, then
/// `ended`. Rushes have no drafts and no archive.
fn tab_of(rush: &Rush) -> Tab {
    match rush.stage {
        Stage::Cancelled => Tab::Ended,
        Stage::Finished if rush.published_at.is_some() => Tab::Ended,
        _ => Tab::Live,
    }
}

/// The Rushes of `tab` with their standings: on `live` those that began
/// first, then the next to start; on `ended` the last to end
/// first.
pub async fn read(pool: &PgPool, tab: Tab) -> Result<Rushes, sqlx::Error> {
    let all = store::all(pool).await?;
    let mut counts = BTreeMap::new();
    for rush in &all {
        *counts.entry(tab_of(rush).name()).or_insert(0) += 1;
    }
    let mut shown: Vec<Rush> = all.into_iter().filter(|rush| tab_of(rush) == tab).collect();
    shown.sort_by(|a, b| {
        let later = |rush: &Rush| rush.stage == Stage::Scheduled;
        match tab {
            Tab::Live => later(a).cmp(&later(b)).then(a.starts_at.cmp(&b.starts_at)),
            _ => b.ends_at.cmp(&a.ends_at),
        }
        .then(b.id.cmp(&a.id))
    });
    let mut rushes = Vec::new();
    for rush in shown {
        let standings = store::standings(pool, &rush).await?;
        rushes.push(Shown { rush, standings });
    }
    Ok(Rushes {
        rushes,
        rush_counts: counts,
    })
}

fn refused(refusal: Refusal) -> Response {
    match refusal {
        Refusal::NotFound => error(StatusCode::NOT_FOUND, "no such Ranked Rush"),
        Refusal::Stage(stage) => error(StatusCode::CONFLICT, &format!("it is {}", stage.name())),
        Refusal::Overlaps(name) => error(StatusCode::CONFLICT, &format!("it would overlap {name}")),
        Refusal::Times(why) | Refusal::Rules(why) => error(StatusCode::BAD_REQUEST, why),
        Refusal::NotShared => error(StatusCode::CONFLICT, "nobody shares that player's place"),
    }
}

/// A Rush's name, times and rules; times in Unix seconds.
#[derive(Deserialize)]
pub struct Form {
    name: String,
    /// None: at once.
    #[serde(default)]
    starts_at: Option<i64>,
    ends_at: i64,
    /// The rule set RANKED plays by while it runs; none: the official one.
    #[serde(default)]
    rule_set_id: Option<i64>,
}

/// The changes `form` gives, checked; or why they are refused.
fn changes(form: Form) -> Result<Changes, &'static str> {
    let name = form.name.trim();
    if !(1..=64).contains(&name.chars().count()) {
        return Err("name: 1 to 64 characters");
    }
    let (Ok(starts_at), Ok(ends_at)) = (
        form.starts_at
            .map(OffsetDateTime::from_unix_timestamp)
            .transpose(),
        OffsetDateTime::from_unix_timestamp(form.ends_at),
    ) else {
        return Err("a time out of range");
    };
    Ok(Changes {
        name: name.to_owned(),
        starts_at,
        ends_at,
        rule_set_id: form.rule_set_id,
    })
}

/// `POST /admin/api/rushes`: a new Ranked Rush.
pub async fn create(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(form): Json<Form>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    let changes = match changes(form) {
        Ok(changes) => changes,
        Err(why) => return error(StatusCode::BAD_REQUEST, why),
    };
    match store::create(&state.pool, &changes).await {
        Ok(Ok(rush)) => {
            info!(target: "admin", %email, id = rush.id, name = %rush.name, "Ranked Rush made");
            (
                StatusCode::CREATED,
                Json(serde_json::json!({ "id": rush.id })),
            )
                .into_response()
        }
        Ok(Err(refusal)) => refused(refusal),
        Err(failure) => database(failure),
    }
}

/// `POST /admin/api/rushes/<id>/settings`: its name and times, as far as its
/// stage lets them change.
pub async fn update(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(form): Json<Form>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    let changes = match changes(form) {
        Ok(changes) => changes,
        Err(why) => return error(StatusCode::BAD_REQUEST, why),
    };
    match store::update(&state.pool, id, &changes).await {
        Ok(Ok(rush)) => {
            info!(target: "admin", %email, id, name = %rush.name, "Ranked Rush changed");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(Err(refusal)) => refused(refusal),
        Err(failure) => database(failure),
    }
}

/// `POST /admin/api/rushes/<id>/cancel`: called off, before its start or
/// while it runs.
pub async fn cancel(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    match store::cancel(&state.pool, id).await {
        Ok(Ok(())) => {
            info!(target: "admin", %email, id, "Ranked Rush called off");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(Err(refusal)) => refused(refusal),
        Err(failure) => database(failure),
    }
}

#[derive(Deserialize)]
pub struct TiebreakForm {
    /// A player's id; none takes every tiebreaker back.
    winner: Option<i64>,
}

/// `POST /admin/api/rushes/<id>/tiebreak`: `{"winner": 12}` gives that player
/// the place they share in its final standings alone.
pub async fn tiebreak(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(form): Json<TiebreakForm>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    match store::tiebreak(&state.pool, id, form.winner).await {
        Ok(Ok(())) => {
            info!(target: "admin", %email, id, winner = ?form.winner, "Ranked Rush's tiebreaker decided or taken back");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(Err(refusal)) => refused(refusal),
        Err(failure) => database(failure),
    }
}

#[derive(Deserialize)]
pub struct PublishForm {
    published: bool,
}

/// `POST /admin/api/rushes/<id>/publish`: `{"published": true}` makes its
/// final standings public, `false` takes them back.
pub async fn publish(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(form): Json<PublishForm>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    match store::publish(&state.pool, id, form.published).await {
        Ok(Ok(())) => {
            info!(target: "admin", %email, id, published = form.published, "Ranked Rush's standings published or taken back");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(Err(refusal)) => refused(refusal),
        Err(failure) => database(failure),
    }
}

/// `POST /admin/api/rushes/<id>/delete`: gone with its standings; not while
/// it runs.
pub async fn delete(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    match store::delete(&state.pool, id).await {
        Ok(Ok(rush)) => {
            info!(target: "admin", %email, id, name = %rush.name, "Ranked Rush deleted");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(Err(refusal)) => refused(refusal),
        Err(failure) => database(failure),
    }
}
