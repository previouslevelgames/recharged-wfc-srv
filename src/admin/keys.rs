//! The API keys page, for owners only: the keys of the public API
//! ([`crate::public_api`], docs/public-api.md), what each may do, and every
//! address that used it. Owners make keys here and revoke them; the key
//! itself shows once, when it is made.

use serde::Serialize;
use sqlx::PgPool;

use crate::{
    api_keys::{self, ApiKey},
    public_api,
};

#[derive(Serialize)]
pub struct Keys {
    /// Those not revoked first, each newest first.
    keys: Vec<ApiKey>,
    /// The actions a key may take, for the form.
    actions: [Action; 1],
    /// Whether the server keeps replays: without, the `replays` action has
    /// nothing to give.
    replays: bool,
    /// The API's limits, for the page's text.
    max_age_days: i64,
    per_minute: u32,
    /// Where the API's OpenAPI description is.
    openapi: &'static str,
}

#[derive(Serialize)]
struct Action {
    id: &'static str,
    name: &'static str,
    about: &'static str,
}

pub async fn read(pool: &PgPool, replays: bool) -> Result<Keys, sqlx::Error> {
    Ok(Keys {
        keys: api_keys::list(pool).await?,
        actions: [Action {
            id: api_keys::Action::Replays.as_str(),
            name: "Replays",
            about: "List the replays of ranked games kept in the last 7 days, and download them. Never games between friends.",
        }],
        replays,
        max_age_days: public_api::MAX_AGE.whole_days(),
        per_minute: public_api::PER_MINUTE,
        openapi: "/api/public/v1/openapi.yaml",
    })
}
