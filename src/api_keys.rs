//! Keys of the public API (docs/public-api.md). An owner makes one on the API
//! keys page of `/admin` for someone outside the server, with the actions it
//! may take ([`Action`]), and may revoke it there. The key is shown once:
//! the server keeps its SHA-256 and its first characters, to tell keys
//! apart. Each request with a key notes the address it came from, with the
//! address's country, for the same page.

use std::{collections::HashMap, net::IpAddr};

use rand::distr::{Alphanumeric, SampleString};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use time::OffsetDateTime;

/// Every key begins with it, so that a key found in a log or a file says
/// what it is.
pub const KEY_PREFIX: &str = "rwfc_";
/// The random letters and digits after [`KEY_PREFIX`]: ~238 bits.
const SECRET_LEN: usize = 40;
/// The key's first characters the server keeps: [`KEY_PREFIX`] and 7 more.
const SHOWN_LEN: usize = KEY_PREFIX.len() + 7;
/// A key's name (who it is for) and note, in characters at most.
pub const MAX_NAME: usize = 80;
pub const MAX_NOTE: usize = 500;

/// What a key may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// List the replays of ranked games and download them.
    Replays,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Replays => "replays",
        }
    }
}

/// A new key's settings, as an owner gives them.
#[derive(Debug, Deserialize)]
pub struct NewKey {
    pub name: String,
    #[serde(default)]
    pub note: String,
    pub actions: Vec<Action>,
    /// RFC 3339; none: until it is revoked.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
}

impl NewKey {
    /// What is wrong with it, if anything.
    pub fn problem(&self, now: OffsetDateTime) -> Option<String> {
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > MAX_NAME {
            return Some(format!(
                "name: who the key is for, 1 to {MAX_NAME} characters"
            ));
        }
        if self.note.trim().chars().count() > MAX_NOTE {
            return Some(format!("note: {MAX_NOTE} characters at most"));
        }
        if self.actions.is_empty() {
            return Some("actions: choose at least one".into());
        }
        if self.expires_at.is_some_and(|at| at <= now) {
            return Some("expires_at: a time to come, or none".into());
        }
        None
    }
}

/// A key as the API keys page shows it, with the addresses it came from.
#[derive(Debug, Serialize)]
pub struct ApiKey {
    pub id: i64,
    pub name: String,
    pub note: String,
    /// Its first characters.
    pub prefix: String,
    pub actions: Vec<String>,
    pub state: State,
    pub created_by: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
    pub revoked_by: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub revoked_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_used_at: Option<OffsetDateTime>,
    pub requests: i64,
    pub downloads: i64,
    /// The newest first.
    pub addresses: Vec<Address>,
}

/// An address a key came from.
#[derive(Debug, Serialize)]
pub struct Address {
    pub address: String,
    /// Two capital letters, none when unknown.
    pub country: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub first_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub last_at: OffsetDateTime,
    pub requests: i64,
    pub downloads: i64,
}

/// Whether a key works.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Active,
    Expired,
    Revoked,
}

impl State {
    fn from_sql(state: &str) -> Self {
        match state {
            "revoked" => Self::Revoked,
            "expired" => Self::Expired,
            _ => Self::Active,
        }
    }
}

/// A new key: [`KEY_PREFIX`] and random letters and digits.
fn new_key() -> String {
    format!(
        "{KEY_PREFIX}{}",
        Alphanumeric.sample_string(&mut rand::rng(), SECRET_LEN)
    )
}

fn digest(key: &str) -> Vec<u8> {
    Sha256::digest(key.as_bytes()).to_vec()
}

/// Whether `key` looks like one of ours, before the database is asked.
fn well_formed(key: &str) -> bool {
    key.strip_prefix(KEY_PREFIX).is_some_and(|secret| {
        secret.len() == SECRET_LEN && secret.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

/// Makes a key with `settings` (checked with [`NewKey::problem`]) for
/// `created_by`. The key itself, which nothing shows again, and its row.
pub async fn create(
    pool: &PgPool,
    settings: &NewKey,
    created_by: &str,
) -> Result<(String, i64), sqlx::Error> {
    let key = new_key();
    let mut actions: Vec<String> = settings
        .actions
        .iter()
        .map(|action| action.as_str().to_owned())
        .collect();
    actions.sort();
    actions.dedup();
    let id = sqlx::query_scalar!(
        "INSERT INTO api_keys (name, note, prefix, sha256, actions, created_by, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING api_key_id",
        settings.name.trim(),
        settings.note.trim(),
        &key[..SHOWN_LEN],
        digest(&key),
        &actions,
        created_by,
        settings.expires_at,
    )
    .fetch_one(pool)
    .await?;
    Ok((key, id))
}

/// Every key, those not revoked first, each newest first, with the addresses
/// each came from.
pub async fn list(pool: &PgPool) -> Result<Vec<ApiKey>, sqlx::Error> {
    let keys = sqlx::query!(
        r#"SELECT k.api_key_id, k.name, k.note, k.prefix, k.actions, k.created_by, k.created_at,
                  k.expires_at, k.revoked_by, k.revoked_at,
                  CASE WHEN k.revoked_at IS NOT NULL THEN 'revoked'
                       WHEN k.expires_at <= now() THEN 'expired'
                       ELSE 'active' END AS "state!",
                  max(a.last_at) AS last_used_at,
                  coalesce(sum(a.requests), 0)::BIGINT AS "requests!",
                  coalesce(sum(a.downloads), 0)::BIGINT AS "downloads!"
           FROM api_keys k LEFT JOIN api_key_addresses a USING (api_key_id)
           GROUP BY k.api_key_id
           ORDER BY k.revoked_at IS NOT NULL, k.api_key_id DESC"#
    )
    .fetch_all(pool)
    .await?;
    let mut addresses: HashMap<i64, Vec<Address>> = HashMap::new();
    for row in sqlx::query!(
        "SELECT api_key_id, address, country, first_at, last_at, requests, downloads
         FROM api_key_addresses ORDER BY last_at DESC"
    )
    .fetch_all(pool)
    .await?
    {
        addresses.entry(row.api_key_id).or_default().push(Address {
            address: row.address,
            country: row.country,
            first_at: row.first_at,
            last_at: row.last_at,
            requests: row.requests,
            downloads: row.downloads,
        });
    }
    Ok(keys
        .into_iter()
        .map(|key| ApiKey {
            id: key.api_key_id,
            name: key.name,
            note: key.note,
            prefix: key.prefix,
            actions: key.actions,
            state: State::from_sql(&key.state),
            created_by: key.created_by,
            created_at: key.created_at,
            expires_at: key.expires_at,
            revoked_by: key.revoked_by,
            revoked_at: key.revoked_at,
            last_used_at: key.last_used_at,
            requests: key.requests,
            downloads: key.downloads,
            addresses: addresses.remove(&key.api_key_id).unwrap_or_default(),
        })
        .collect())
}

/// What revoking a key did.
#[derive(Debug, PartialEq, Eq)]
pub enum Revoked {
    /// Revoked now: its next request is refused.
    Now,
    /// It was revoked before.
    Before,
    Unknown,
}

/// Revokes key `id` for good, as `revoked_by`.
pub async fn revoke(pool: &PgPool, id: i64, revoked_by: &str) -> Result<Revoked, sqlx::Error> {
    let revoked = sqlx::query!(
        "UPDATE api_keys SET revoked_by = $2, revoked_at = now()
         WHERE api_key_id = $1 AND revoked_at IS NULL",
        id,
        revoked_by,
    )
    .execute(pool)
    .await?
    .rows_affected();
    if revoked == 1 {
        return Ok(Revoked::Now);
    }
    let known = sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM api_keys WHERE api_key_id = $1) AS "known!""#,
        id
    )
    .fetch_one(pool)
    .await?;
    Ok(if known {
        Revoked::Before
    } else {
        Revoked::Unknown
    })
}

/// A key a request came with.
#[derive(Debug)]
pub struct Found {
    pub id: i64,
    pub name: String,
    pub actions: Vec<String>,
    pub state: State,
}

impl Found {
    pub fn may(&self, action: Action) -> bool {
        self.actions
            .iter()
            .any(|allowed| allowed == action.as_str())
    }
}

/// The key whose text is `key`, revoked and expired ones too; none for a
/// key the server never made.
pub async fn find(pool: &PgPool, key: &str) -> Result<Option<Found>, sqlx::Error> {
    if !well_formed(key) {
        return Ok(None);
    }
    let found = sqlx::query!(
        r#"SELECT api_key_id, name, actions,
                  CASE WHEN revoked_at IS NOT NULL THEN 'revoked'
                       WHEN expires_at <= now() THEN 'expired'
                       ELSE 'active' END AS "state!"
           FROM api_keys WHERE sha256 = $1"#,
        digest(key),
    )
    .fetch_optional(pool)
    .await?;
    Ok(found.map(|row| Found {
        id: row.api_key_id,
        name: row.name,
        actions: row.actions,
        state: State::from_sql(&row.state),
    }))
}

/// Notes a request with key `id` from `address` (in `country`), which got
/// a replay file if `download`.
pub async fn note_use(
    pool: &PgPool,
    id: i64,
    address: IpAddr,
    country: Option<String>,
    download: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "INSERT INTO api_key_addresses (api_key_id, address, country, downloads)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (api_key_id, address) DO UPDATE SET
             last_at = now(),
             requests = api_key_addresses.requests + 1,
             downloads = api_key_addresses.downloads + EXCLUDED.downloads,
             country = coalesce(EXCLUDED.country, api_key_addresses.country)",
        id,
        address.to_canonical().to_string(),
        country,
        i64::from(download),
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_key_is_well_formed_and_differs_each_time() {
        let (first, second) = (new_key(), new_key());
        assert!(well_formed(&first), "{first}");
        assert_ne!(first, second);
        assert_eq!(first.len(), KEY_PREFIX.len() + SECRET_LEN);
        for wrong in [
            "",
            "rwfc_",
            &first[1..],
            &first[..first.len() - 1],
            &format!("{}!", &first[..first.len() - 1]),
            &format!("RWFC_{}", &first[KEY_PREFIX.len()..]),
        ] {
            assert!(!well_formed(wrong), "{wrong}");
        }
    }

    #[test]
    fn a_new_key_needs_a_name_an_action_and_a_time_to_come() {
        let now = OffsetDateTime::now_utc();
        let key = |name: &str, actions: Vec<Action>, expires_at| NewKey {
            name: name.into(),
            note: String::new(),
            actions,
            expires_at,
        };
        assert_eq!(key("Ash", vec![Action::Replays], None).problem(now), None);
        let later = Some(now + time::Duration::days(1));
        assert_eq!(key("Ash", vec![Action::Replays], later).problem(now), None);
        assert!(
            key("  ", vec![Action::Replays], None)
                .problem(now)
                .is_some()
        );
        assert!(
            key(&"a".repeat(MAX_NAME + 1), vec![Action::Replays], None)
                .problem(now)
                .is_some()
        );
        assert!(key("Ash", vec![], None).problem(now).is_some());
        assert!(
            key("Ash", vec![Action::Replays], Some(now))
                .problem(now)
                .is_some()
        );
    }
}
