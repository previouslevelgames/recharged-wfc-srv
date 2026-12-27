//! Players, the accounts they sign in with, and the launchers' sessions
//! (docs/profiles.md).

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

use sqlx::PgPool;
use time::{Duration, OffsetDateTime};

use super::{countries::Flag, name_search};

/// How long a launcher stays signed in.
pub const SESSION_TTL: Duration = Duration::days(90);
/// `last_used_at` is written at most this often.
const USE_RESOLUTION: Duration = Duration::hours(1);
/// Session tokens: 32 random bytes in Base64url.
const TOKEN_LEN: usize = 43;

/// An account to sign in with: Discord's, or a test name. (A player's WFC
/// profiles are some too, made by [`bind_identity`].)
pub struct Identity<'a> {
    /// `discord` or `test`.
    pub provider: &'static str,
    pub external_id: &'a str,
    pub username: &'a str,
    pub display_name: &'a str,
    pub avatar_url: Option<&'a str>,
}

/// A player as the launcher and other players see them.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Player {
    pub id: i64,
    pub name: String,
    pub avatar_url: Option<String>,
    /// Their Mii in Base64 (docs/profiles.md, "Miis"): the one of their WFC
    /// profile that logged in last, of those with one; none without.
    pub mii_data: Option<String>,
    /// The Discord username they sign in with.
    pub discord: Option<String>,
    /// A test player (PROFILES_TEST_SIGN_IN).
    pub test: bool,
    /// What they sign in with: `discord`, `test`, or `mii` for a player
    /// without either (docs/profiles.md, "Players").
    pub account: &'static str,
    /// The friend code of the WFC profile that identifies them, the latest
    /// bound of those that do: none before their first proven profile.
    pub friend_code: Option<String>,
    /// The flag beside their name (docs/profiles.md, "Countries"); none when
    /// unknown or hidden.
    #[serde(flatten)]
    pub flag: Flag,
    /// Their rank and title on mariostrikers.gg (docs/profiles.md,
    /// "mariostrikers.gg"): Discord players with a profile there only, once
    /// the site has answered.
    pub mariostrikers: Option<super::mariostrikers::Standing>,
}

/// The account of a player with or without a Discord and a test identity.
fn account(discord: bool, test: bool) -> &'static str {
    match (discord, test) {
        (true, _) => "discord",
        (false, true) => "test",
        (false, false) => "mii",
    }
}

/// Signs in with `identity`: its player, made at the first sign-in under the
/// first free of the account's display name and username (else with a number
/// after it, see [`create_named`]). The name is the player's own from then on:
/// later sign-ins change only the account's username and picture. The sign-in
/// is a heartbeat (the launcher is open). Whether the player is new.
pub async fn sign_in_or_create(
    pool: &PgPool,
    identity: &Identity<'_>,
) -> Result<(i64, bool), sqlx::Error> {
    loop {
        let mut transaction = pool.begin().await?;
        if let Some(player_id) = sqlx::query_scalar!(
            "UPDATE player_identities SET username = $3, avatar_url = $4
             WHERE provider = $1 AND external_id = $2
             RETURNING player_id",
            identity.provider,
            identity.external_id,
            identity.username,
            identity.avatar_url,
        )
        .fetch_optional(&mut *transaction)
        .await?
        {
            sqlx::query!(
                "UPDATE players SET last_seen_at = now(), heartbeat_at = now(), activity = NULL,
                     match_kind = NULL
                 WHERE player_id = $1",
                player_id,
            )
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            return Ok((player_id, false));
        }

        let player_id = create_named(
            &mut transaction,
            &[identity.display_name, identity.username],
        )
        .await?;
        sqlx::query!(
            "UPDATE players SET heartbeat_at = now() WHERE player_id = $1",
            player_id
        )
        .execute(&mut *transaction)
        .await?;
        // A first sign-in of the same account elsewhere may come first: then
        // start again and take its player.
        if sqlx::query_scalar!(
            "INSERT INTO player_identities (provider, external_id, player_id, username, avatar_url)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT DO NOTHING
             RETURNING player_id",
            identity.provider,
            identity.external_id,
            player_id,
            identity.username,
            identity.avatar_url,
        )
        .fetch_optional(&mut *transaction)
        .await?
        .is_some()
        {
            transaction.commit().await?;
            return Ok((player_id, true));
        }
    }
}

/// [`sign_in_or_create`]'s player, for tests that don't ask whether it is new.
#[cfg(test)]
pub async fn sign_in(pool: &PgPool, identity: &Identity<'_>) -> Result<i64, sqlx::Error> {
    Ok(sign_in_or_create(pool, identity).await?.0)
}

/// The names [`create_named`] tries for `names`, in order: each of them
/// (trimmed, the empty ones left out), then the first with a number after it,
/// as long as a profile name may be ("Mario 2", "Mario 3", ...).
fn name_candidates<'a>(names: &'a [&'a str]) -> impl Iterator<Item = String> + 'a {
    let names: Vec<&str> = names
        .iter()
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
        .collect();
    let first = names.first().copied().unwrap_or("Player").to_owned();
    let numbered = (2u32..).map(move |number| {
        let suffix = format!(" {number}");
        let room = super::mii_sign_in::MAX_NAME.saturating_sub(suffix.chars().count());
        let base: String = first.chars().take(room).collect();
        format!("{}{suffix}", base.trim_end())
    });
    names
        .into_iter()
        .map(|name| name.chars().take(64).collect::<String>())
        .chain(numbered)
}

/// A new player under the first of `names` no player has (docs/profiles.md,
/// "Names"), else the first of them with a number after it.
pub async fn create_named(
    connection: &mut sqlx::PgConnection,
    names: &[&str],
) -> Result<i64, sqlx::Error> {
    for name in name_candidates(names) {
        if let Some(player_id) = sqlx::query_scalar!(
            "INSERT INTO players (display_name) VALUES ($1)
             ON CONFLICT ((lower(display_name))) DO NOTHING
             RETURNING player_id",
            name,
        )
        .fetch_optional(&mut *connection)
        .await?
        {
            return Ok(player_id);
        }
    }
    unreachable!("the numbered names never end")
}

/// A new player without an account to sign in with, under the name it chose:
/// a Mii player (docs/profiles.md, "Signing in"). None when another player has
/// that name. Its making is a heartbeat.
pub async fn create_mii(pool: &PgPool, name: &str) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar!(
        "INSERT INTO players (display_name, heartbeat_at) VALUES ($1, now())
         ON CONFLICT ((lower(display_name))) DO NOTHING
         RETURNING player_id",
        name,
    )
    .fetch_optional(pool)
    .await
}

/// Whether a player has `name` (in any letter case).
pub async fn name_taken(pool: &PgPool, name: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM players WHERE lower(display_name) = lower($1)) AS "taken!""#,
        name,
    )
    .fetch_one(pool)
    .await
}

/// `player_id` is called `name` from now on, unless another player is: false
/// then. (Its own name in other letters is no other player's.)
pub async fn rename(pool: &PgPool, player_id: i64, name: &str) -> Result<bool, sqlx::Error> {
    match sqlx::query!(
        "UPDATE players SET display_name = $2 WHERE player_id = $1",
        player_id,
        name,
    )
    .execute(pool)
    .await
    {
        Ok(_) => Ok(true),
        Err(sqlx::Error::Database(error)) if error.constraint() == Some("players_by_name") => {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Makes the WFC profile `profile_id`, whose friend code is `friend_code`,
/// an identity of `player_id` unless it identifies a player already (the first
/// to prove it): its WFC login then signs that player in again
/// (docs/profiles.md, "Coming back"). Whether it did.
pub async fn bind_identity(
    pool: &PgPool,
    player_id: i64,
    profile_id: i32,
    friend_code: &str,
) -> Result<bool, sqlx::Error> {
    let bound = sqlx::query!(
        "INSERT INTO player_identities (provider, external_id, player_id, username)
         VALUES ('wfc', $1, $2, $3)
         ON CONFLICT DO NOTHING",
        profile_id.to_string(),
        player_id,
        friend_code,
    )
    .execute(pool)
    .await?
    .rows_affected();
    Ok(bound == 1)
}

/// The player the WFC profile `profile_id` identifies.
pub async fn by_wfc_identity(pool: &PgPool, profile_id: i32) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT player_id FROM player_identities WHERE provider = 'wfc' AND external_id = $1",
        profile_id.to_string(),
    )
    .fetch_optional(pool)
    .await
}

/// How each of the WFC profiles `profile_ids` that plays for a player brings
/// that player back: `game` when it identifies the player (its WFC login
/// signs in again, [`by_wfc_identity`]), otherwise the account of the
/// player it is bound to (`discord`, `test`). Profiles of no player are left
/// out.
pub async fn sign_in_kinds(
    pool: &PgPool,
    profile_ids: &[i32],
) -> Result<Vec<(i32, String)>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT asked.profile_id AS "profile_id!",
                  CASE WHEN identity.player_id IS NOT NULL THEN 'game' ELSE account.provider END AS "kind"
           FROM unnest($1::int4[]) AS asked(profile_id)
           LEFT JOIN player_identities identity
             ON identity.provider = 'wfc' AND identity.external_id = asked.profile_id::text
           LEFT JOIN player_wfc_profiles bound ON bound.profile_id = asked.profile_id
           LEFT JOIN LATERAL (SELECT provider FROM player_identities
                              WHERE player_identities.player_id = bound.player_id
                                AND provider IN ('discord', 'test')
                              ORDER BY provider LIMIT 1) account ON true"#,
        profile_ids,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| row.kind.map(|kind| (row.profile_id, kind)))
        .collect())
}

/// Why an account was not linked to a Mii player.
#[derive(Debug, PartialEq, Eq)]
pub enum LinkRefusal {
    /// The account signs in to another player.
    Taken,
    /// The player has an account of its own already, or is gone.
    NotMii,
}

/// Links the account `identity` (Discord's) to the Mii player `player_id`,
/// which signs in with it from now on and keeps its name, friends, sets and
/// WFC profiles; the picture is the account's. The link is a heartbeat.
pub async fn link(
    pool: &PgPool,
    player_id: i64,
    identity: &Identity<'_>,
) -> Result<Result<(), LinkRefusal>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    // One link at a time: the player's row stays locked until the end.
    let Some(has_account) = sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM player_identities
                          WHERE player_identities.player_id = players.player_id
                            AND provider IN ('discord', 'test')) AS "has_account!"
           FROM players WHERE player_id = $1
           FOR UPDATE"#,
        player_id,
    )
    .fetch_optional(&mut *transaction)
    .await?
    else {
        return Ok(Err(LinkRefusal::NotMii));
    };
    let owner = sqlx::query_scalar!(
        "SELECT player_id FROM player_identities WHERE provider = $1 AND external_id = $2",
        identity.provider,
        identity.external_id,
    )
    .fetch_optional(&mut *transaction)
    .await?;
    match owner {
        // Linked already, e.g. by the same link a moment ago.
        Some(owner) if owner == player_id => {}
        Some(_) => return Ok(Err(LinkRefusal::Taken)),
        None if has_account => return Ok(Err(LinkRefusal::NotMii)),
        None => {
            // A first sign-in of the same account elsewhere may come first.
            if sqlx::query_scalar!(
                "INSERT INTO player_identities (provider, external_id, player_id, username, avatar_url)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT DO NOTHING
                 RETURNING player_id",
                identity.provider,
                identity.external_id,
                player_id,
                identity.username,
                identity.avatar_url,
            )
            .fetch_optional(&mut *transaction)
            .await?
            .is_none()
            {
                return Ok(Err(LinkRefusal::Taken));
            }
        }
    }
    sqlx::query!(
        "UPDATE player_identities SET username = $3, avatar_url = $4
         WHERE provider = $1 AND external_id = $2",
        identity.provider,
        identity.external_id,
        identity.username,
        identity.avatar_url,
    )
    .execute(&mut *transaction)
    .await?;
    sqlx::query!(
        "UPDATE players SET last_seen_at = now(), heartbeat_at = now(), activity = NULL,
                     match_kind = NULL
         WHERE player_id = $1",
        player_id,
    )
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(Ok(()))
}

/// The player who signs in with the account `provider`/`external_id`.
pub async fn by_identity(
    pool: &PgPool,
    provider: &str,
    external_id: &str,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT player_id FROM player_identities WHERE provider = $1 AND external_id = $2",
        provider,
        external_id,
    )
    .fetch_optional(pool)
    .await
}

/// Whether `player_id` has played nothing yet: no sets, friends, chats or
/// tournaments, as a profile made a moment ago on a fresh install.
pub async fn played_nothing(pool: &PgPool, player_id: i64) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT NOT (EXISTS (SELECT 1 FROM matches
                            WHERE home = $1 OR away = $1 OR home_partner = $1 OR away_partner = $1)
                    OR EXISTS (SELECT 1 FROM friends WHERE player_id = $1 OR friend_id = $1)
                    OR EXISTS (SELECT 1 FROM friend_profiles WHERE player_id = $1)
                    OR EXISTS (SELECT 1 FROM chat_messages WHERE sender = $1 OR recipient = $1)
                    OR EXISTS (SELECT 1 FROM tournament_entrants WHERE player_id = $1)) AS "nothing!""#,
        player_id,
    )
    .fetch_one(pool)
    .await
}

/// Puts the profile `from` into `into`, with everything of it (see
/// [`crate::admin::merge::merge`]): its sets, friends, chats, WFC profiles and
/// sessions. With `from_wins` the result is `from`'s: its name, its face, and
/// its friend code first (its WFC profiles bound last). Err: why not (a set
/// still to play, ...).
pub async fn take_over(
    pool: &PgPool,
    from: i64,
    into: i64,
    from_wins: bool,
) -> Result<Result<(), &'static str>, sqlx::Error> {
    let Some(old) = sqlx::query!(
        "SELECT display_name, mii_data FROM players WHERE player_id = $1",
        from
    )
    .fetch_optional(pool)
    .await?
    else {
        return Ok(Err("no such player"));
    };
    let profiles = sqlx::query_scalar!(
        "SELECT profile_id FROM player_wfc_profiles WHERE player_id = $1",
        from
    )
    .fetch_all(pool)
    .await?;
    if let Err(refusal) = crate::admin::merge::merge(pool, from, into).await? {
        return Ok(Err(refusal));
    }
    if from_wins {
        let mut transaction = pool.begin().await?;
        sqlx::query!(
            "UPDATE players SET display_name = $2, mii_data = COALESCE($3, mii_data),
                 mii_stored_at = CASE WHEN $3::bytea IS NULL THEN mii_stored_at ELSE now() END
             WHERE player_id = $1",
            into,
            old.display_name,
            old.mii_data,
        )
        .execute(&mut *transaction)
        .await?;
        sqlx::query!(
            "UPDATE player_wfc_profiles SET bound_at = now() WHERE profile_id = ANY($1)",
            &profiles,
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
    }
    Ok(Ok(()))
}

/// Why Discord can't be disconnected from a player.
#[derive(Debug, PartialEq, Eq)]
pub enum UnlinkRefusal {
    /// It has no Discord account.
    NotLinked,
    /// Nothing else would sign it in again: no WFC profile identifies it yet.
    LastWay,
}

/// Takes the Discord account off `player_id`, which keeps everything else
/// and signs in again by its Miis (docs/profiles.md, "Connecting Discord").
pub async fn unlink_discord(
    pool: &PgPool,
    player_id: i64,
) -> Result<Result<(), UnlinkRefusal>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let row = sqlx::query!(
        r#"SELECT EXISTS (SELECT 1 FROM player_identities
                          WHERE player_id = $1 AND provider = 'discord') AS "linked!",
                  EXISTS (SELECT 1 FROM player_identities
                          WHERE player_id = $1 AND provider = 'wfc') AS "identified!"
           FROM players WHERE player_id = $1
           FOR UPDATE"#,
        player_id,
    )
    .fetch_optional(&mut *transaction)
    .await?;
    match row {
        Some(row) if !row.linked => return Ok(Err(UnlinkRefusal::NotLinked)),
        Some(row) if !row.identified => return Ok(Err(UnlinkRefusal::LastWay)),
        Some(_) => {}
        None => return Ok(Err(UnlinkRefusal::NotLinked)),
    }
    sqlx::query!(
        "DELETE FROM player_identities WHERE player_id = $1 AND provider = 'discord'",
        player_id,
    )
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(Ok(()))
}

pub async fn player(pool: &PgPool, player_id: i64) -> Result<Option<Player>, sqlx::Error> {
    Ok(players(pool, &[player_id]).await?.remove(&player_id))
}

/// The display name of each of `player_ids` there is, in one ask.
pub async fn names(
    executor: impl sqlx::PgExecutor<'_>,
    player_ids: &[i64],
) -> Result<HashMap<i64, String>, sqlx::Error> {
    Ok(sqlx::query!(
        "SELECT player_id, display_name FROM players WHERE player_id = ANY($1)",
        player_ids,
    )
    .fetch_all(executor)
    .await?
    .into_iter()
    .map(|row| (row.player_id, row.display_name))
    .collect())
}

/// The display name of the player each of `profile_ids` is bound to
/// (`player_wfc_profiles`), for those bound to one, in one ask: the
/// dashboard names a WFC profile by it before its Mii's.
pub async fn names_of_profiles(
    executor: impl sqlx::PgExecutor<'_>,
    profile_ids: &[i32],
) -> Result<HashMap<i32, String>, sqlx::Error> {
    Ok(sqlx::query!(
        "SELECT bound.profile_id, players.display_name
         FROM player_wfc_profiles bound JOIN players USING (player_id)
         WHERE bound.profile_id = ANY($1)",
        profile_ids,
    )
    .fetch_all(executor)
    .await?
    .into_iter()
    .map(|row| (row.profile_id, row.display_name))
    .collect())
}

/// The flag of the player each of `profile_ids` is bound to (their
/// address's country, or the one they chose), in one ask: a spectator sees
/// it beside the name.
pub async fn flags_of_profiles(
    executor: impl sqlx::PgExecutor<'_>,
    profile_ids: &[i32],
) -> Result<HashMap<i32, Flag>, sqlx::Error> {
    Ok(sqlx::query!(
        "SELECT bound.profile_id,
                player_flag(players.country_choice, players.country, players.home_nation) AS flag
         FROM player_wfc_profiles bound JOIN players USING (player_id)
         WHERE bound.profile_id = ANY($1)",
        profile_ids,
    )
    .fetch_all(executor)
    .await?
    .into_iter()
    .map(|row| (row.profile_id, row.flag.into()))
    .collect())
}

/// The name and flag of the player each of `profile_ids` is bound to.
pub async fn named_profiles(
    pool: &PgPool,
    profile_ids: &[i32],
) -> Result<HashMap<i32, (String, Flag)>, sqlx::Error> {
    Ok(sqlx::query!(
        "SELECT bound.profile_id, players.display_name,
                player_flag(players.country_choice, players.country, players.home_nation) AS flag
         FROM player_wfc_profiles bound JOIN players USING (player_id)
         WHERE bound.profile_id = ANY($1)",
        profile_ids,
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| (row.profile_id, (row.display_name, row.flag.into())))
    .collect())
}

/// [`player`] for each of `player_ids` there is, in one ask.
pub async fn players(
    pool: &PgPool,
    player_ids: &[i64],
) -> Result<HashMap<i64, Player>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT players.player_id AS "player_id!", players.display_name AS "display_name!",
                  discord.username AS "discord?", discord.avatar_url AS "avatar_url?",
                  discord.external_id AS "discord_id?",
                  test.username AS "test?", main.username AS "friend_code?",
                  player_flag(players.country_choice, players.country, players.home_nation) AS flag
           FROM players
           LEFT JOIN player_identities discord
                  ON discord.player_id = players.player_id AND discord.provider = 'discord'
           LEFT JOIN player_identities test
                  ON test.player_id = players.player_id AND test.provider = 'test'
           LEFT JOIN LATERAL (
               SELECT identity.username FROM player_identities identity
               LEFT JOIN player_wfc_profiles bound
                      ON bound.profile_id::text = identity.external_id
                     AND bound.player_id = identity.player_id
               WHERE identity.player_id = players.player_id AND identity.provider = 'wfc'
               ORDER BY bound.bound_at DESC NULLS LAST, identity.linked_at
               LIMIT 1) main ON true
           WHERE players.player_id = ANY($1)"#,
        player_ids,
    )
    .fetch_all(pool)
    .await?;
    let mut miis = super::mii_data::of_players(pool, player_ids).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let player = Player {
                id: row.player_id,
                name: row.display_name,
                avatar_url: row.avatar_url,
                mii_data: miis.remove(&row.player_id),
                account: account(row.discord.is_some(), row.test.is_some()),
                discord: row.discord,
                test: row.test.is_some(),
                friend_code: row.friend_code,
                flag: row.flag.into(),
                mariostrikers: row
                    .discord_id
                    .as_deref()
                    .and_then(super::mariostrikers::standing),
            };
            (player.id, player)
        })
        .collect())
}

/// The player's Discord account id (the long number), which never changes;
/// none for test players. The launcher makes the player's Mii from it.
pub async fn discord_id(pool: &PgPool, player_id: i64) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT external_id FROM player_identities WHERE player_id = $1 AND provider = 'discord'",
        player_id,
    )
    .fetch_optional(pool)
    .await
}

/// The Discord account of the player the WFC profile `profile_id` plays for,
/// if they have one.
#[derive(Debug, PartialEq)]
pub struct ProfileDiscord {
    pub discord_id: String,
    /// Their Discord picture as of their last sign-in.
    pub avatar_url: Option<String>,
    /// Their Discord username as of their last sign-in.
    pub name: String,
}

pub async fn discord_of_profile(
    pool: &PgPool,
    profile_id: i32,
) -> Result<Option<ProfileDiscord>, sqlx::Error> {
    sqlx::query_as!(
        ProfileDiscord,
        r#"SELECT account.external_id AS discord_id, account.avatar_url, account.username AS name
         FROM player_wfc_profiles bound
         JOIN player_identities account
           ON account.player_id = bound.player_id AND account.provider = 'discord'
         WHERE bound.profile_id = $1"#,
        profile_id,
    )
    .fetch_optional(pool)
    .await
}

/// What a player's Recharged is doing (docs/profiles.md, "Activity").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Launcher,
    /// The game, outside a match.
    Game,
    /// A match in the game: offline, classic online or a set's.
    Match,
}

impl Activity {
    /// The `Recharged-Activity` header's value; anything else (or none) is
    /// the launcher, which never sends one.
    pub fn from_header(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("game") => Self::Game,
            Some("match") => Self::Match,
            _ => Self::Launcher,
        }
    }

    /// As stored in `players.activity`.
    fn column(self) -> Option<&'static str> {
        match self {
            Self::Launcher => None,
            Self::Game => Some("game"),
            Self::Match => Some("match"),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Launcher => "launcher",
            Self::Game => "game",
            Self::Match => "match",
        }
    }
}

/// What a player's Recharged is doing, as a request's headers say
/// (docs/profiles.md, "Activity").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Doing {
    pub activity: Activity,
    /// In a match: its kind, when the game says.
    pub kind: Option<MatchKind>,
    /// In the game: the screens it shows, when it says.
    pub screen: Option<Screen>,
    /// In a set: the game of its series the player's game plays, or last
    /// played between two, when it says.
    pub set_game: Option<i16>,
}

impl Doing {
    /// The `Recharged-Activity`, `Recharged-Match`, `Recharged-Screen` and
    /// `Recharged-Set-Game` headers of a request.
    pub fn from_headers(headers: &axum::http::HeaderMap) -> Self {
        let header = |name| headers.get(name).and_then(|value| value.to_str().ok());
        let activity = Activity::from_header(header("recharged-activity"));
        let kind = (activity == Activity::Match)
            .then(|| MatchKind::from_header(header("recharged-match")))
            .flatten();
        // The launcher shows none of the game's screens.
        let in_game = activity != Activity::Launcher;
        let screen = in_game
            .then(|| Screen::from_header(header("recharged-screen")))
            .flatten();
        let set_game = in_game
            .then(|| header("recharged-set-game")?.trim().parse::<i16>().ok())
            .flatten()
            .filter(|game| (1..=7).contains(game));
        Self {
            activity,
            kind,
            screen,
            set_game,
        }
    }
}

/// Which of the game's screens a player's game shows (docs/profiles.md,
/// "Activity"), from its `Recharged-Screen` header; older games don't say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// The title screen and what comes before it.
    Starting,
    /// The main menu, the options, the Hall of Fame and the rest.
    Menus,
    /// Domination's captains, sidekicks, stadium and rules.
    Domination,
    /// Road to the Striker Cup's Cup Central.
    Cup,
    /// The Cup's captain and sidekicks.
    CupTeam,
    /// Choosing a Striker Challenge.
    Challenges,
    /// Choosing a Strikers 101 lesson.
    Lessons,
    /// A match's results.
    Results,
    /// The game's online menus.
    Online,
    /// The game's RANKED menu, which looks for a match.
    Ranked,
    /// A friend match's invitations and room.
    Room,
    /// An online match's captains and sidekicks (the draft).
    Draft,
}

impl Screen {
    const ALL: [Self; 12] = [
        Self::Starting,
        Self::Menus,
        Self::Domination,
        Self::Cup,
        Self::CupTeam,
        Self::Challenges,
        Self::Lessons,
        Self::Results,
        Self::Online,
        Self::Ranked,
        Self::Room,
        Self::Draft,
    ];

    /// None for no header and anything this server doesn't know.
    pub fn from_header(value: Option<&str>) -> Option<Self> {
        let value = value?.trim();
        Self::ALL.into_iter().find(|screen| screen.name() == value)
    }

    /// As the header, `players.screen` and the lists have it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Menus => "menus",
            Self::Domination => "domination",
            Self::Cup => "cup",
            Self::CupTeam => "cup_team",
            Self::Challenges => "challenges",
            Self::Lessons => "lessons",
            Self::Results => "results",
            Self::Online => "online",
            Self::Ranked => "ranked",
            Self::Room => "room",
            Self::Draft => "draft",
        }
    }
}

/// What kind of match a player's game is in (docs/profiles.md, "Activity"),
/// from its `Recharged-Match` header; older games don't say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchKind {
    /// Online, matched with anybody.
    Ranked,
    /// Online (or on a LAN) with friends.
    Friends,
    /// An online tournament.
    Tournament,
    /// Domination against the computer (or the computer against itself).
    Cpu,
    /// Domination with players on both teams at one computer.
    Local,
    /// Road to the Striker Cup.
    Cup,
    /// A Striker Challenge.
    Challenge,
    /// A Strikers 101 lesson.
    Training,
}

impl MatchKind {
    const ALL: [Self; 8] = [
        Self::Ranked,
        Self::Friends,
        Self::Tournament,
        Self::Cpu,
        Self::Local,
        Self::Cup,
        Self::Challenge,
        Self::Training,
    ];

    /// None for no header and anything this server doesn't know.
    pub fn from_header(value: Option<&str>) -> Option<Self> {
        let value = value?.trim();
        Self::ALL.into_iter().find(|kind| kind.name() == value)
    }

    /// As the header, `players.match_kind` and the lists have it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Ranked => "ranked",
            Self::Friends => "friends",
            Self::Tournament => "tournament",
            Self::Cpu => "cpu",
            Self::Local => "local",
            Self::Cup => "cup",
            Self::Challenge => "challenge",
            Self::Training => "training",
        }
    }
}

/// `player_id`'s launcher or game made a request: they have Recharged open,
/// doing what `doing` says, playing `game` when it says (written at most
/// every few seconds, and at once when any changes; a request that doesn't
/// say keeps the game known).
pub async fn heartbeat(
    pool: &PgPool,
    player_id: i64,
    doing: Doing,
    game: Option<&str>,
) -> Result<(), sqlx::Error> {
    let Doing {
        activity,
        kind,
        screen,
        set_game,
    } = doing;
    let kind = (activity == Activity::Match).then_some(kind).flatten();
    sqlx::query!(
        "UPDATE players SET heartbeat_at = now(), activity = $2, match_kind = $3,
                            game = coalesce($4, game), screen = $5, set_game = $6
         WHERE player_id = $1
           AND (heartbeat_at IS NULL OR heartbeat_at < now() - interval '5 seconds'
                OR activity IS DISTINCT FROM $2 OR match_kind IS DISTINCT FROM $3
                OR ($4::TEXT IS NOT NULL AND game IS DISTINCT FROM $4)
                OR screen IS DISTINCT FROM $5 OR set_game IS DISTINCT FROM $6)",
        player_id,
        activity.column(),
        kind.map(MatchKind::name),
        game,
        screen.map(Screen::name),
        set_game,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// `player_id`'s launcher or game connects from `country`: their flag
/// follows it unless they chose another (or none).
pub async fn observe_country(
    pool: &PgPool,
    player_id: i64,
    country: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE players SET country = $2
         WHERE player_id = $1 AND country IS DISTINCT FROM $2",
        player_id,
        country,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// The flag `auto` shows `player_id`, and their choice: `auto`, `none` or a
/// flag of their own.
pub async fn country_choice(pool: &PgPool, player_id: i64) -> Result<(Flag, String), sqlx::Error> {
    let row = sqlx::query!(
        "SELECT player_flag('auto', country, home_nation) AS detected, country_choice
         FROM players WHERE player_id = $1",
        player_id,
    )
    .fetch_one(pool)
    .await?;
    Ok((row.detected.into(), row.country_choice))
}

/// `player_id` chooses their flag: `auto` (their address's country), `none`
/// or a flag of their own ([`super::countries::is_flag`]). False for another
/// value.
pub async fn choose_country(
    pool: &PgPool,
    player_id: i64,
    choice: &str,
) -> Result<bool, sqlx::Error> {
    if !matches!(choice, "auto" | "none") && !super::countries::is_flag(choice) {
        return Ok(false);
    }
    sqlx::query!(
        "UPDATE players SET country_choice = $2 WHERE player_id = $1",
        player_id,
        choice,
    )
    .execute(pool)
    .await?;
    Ok(true)
}

/// The game a request's launcher or game plays (its `Recharged-Game`
/// header: the first four characters of the game's id, such as R4QE), if it
/// says; older ones don't.
pub fn game_from_headers(headers: &axum::http::HeaderMap) -> Option<String> {
    let value = headers.get("recharged-game")?.to_str().ok()?.trim();
    (value.len() == 4
        && value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit()))
    .then(|| value.to_owned())
}

/// Whether `player_id` has Recharged open.
pub async fn is_online(pool: &PgPool, player_id: i64) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query_scalar!(
        "SELECT 1 AS \"online!\" FROM players
         WHERE player_id = $1 AND heartbeat_at > now() - make_interval(secs => $2)",
        player_id,
        f64::from(super::matches::HEARTBEAT_TIMEOUT_SECS),
    )
    .fetch_optional(pool)
    .await?
    .is_some())
}

/// Those of `ids` who have Recharged open.
pub async fn online_among(pool: &PgPool, ids: &[i64]) -> Result<HashSet<i64>, sqlx::Error> {
    let online = sqlx::query_scalar!(
        "SELECT player_id FROM players
         WHERE player_id = ANY($1) AND heartbeat_at > now() - make_interval(secs => $2)",
        ids,
        f64::from(super::matches::HEARTBEAT_TIMEOUT_SECS),
    )
    .fetch_all(pool)
    .await?;
    Ok(online.into_iter().collect())
}

/// What `player_id`'s Recharged is doing; none while it is closed.
pub async fn activity(pool: &PgPool, player_id: i64) -> Result<Option<Activity>, sqlx::Error> {
    Ok(sqlx::query!(
        "SELECT activity FROM players
         WHERE player_id = $1 AND heartbeat_at > now() - make_interval(secs => $2)",
        player_id,
        f64::from(super::matches::HEARTBEAT_TIMEOUT_SECS),
    )
    .fetch_optional(pool)
    .await?
    .map(|row| Activity::from_header(row.activity.as_deref())))
}

/// A player in the launcher's lists: whether they have Recharged open and a
/// set to play, when they last had it open, and whether the player who asks
/// keeps them as a friend.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Listed {
    #[serde(flatten)]
    pub player: Player,
    pub online: bool,
    pub busy: bool,
    /// While online: "launcher", "game" or "match" (see [`Activity`]).
    pub activity: Option<&'static str>,
    /// In a match: its kind, when the game said (see [`MatchKind`]).
    #[serde(rename = "match")]
    pub match_kind: Option<&'static str>,
    /// Their last heartbeat in Unix seconds; none before the first.
    pub last_online: Option<i64>,
    /// The two are friends: each keeps the other (docs/profiles.md,
    /// "Friends").
    pub friend: bool,
    /// A friend request between the two, waiting for its answer: `sent` by
    /// the player who asks, or `received` (docs/profiles.md, "Friends").
    pub request: Option<&'static str>,
    /// The two are friends: they can write each other (docs/profiles.md,
    /// "Chat").
    pub chat: bool,
    /// Their messages the player has not read.
    pub unread: i64,
    /// Their Discord account id, for a friend the player can chat with.
    pub discord_id: Option<String>,
    /// While online: the game their Recharged plays (`R4QE`, `R4QP`, ...),
    /// when it says; sets pair only players of one.
    pub game: Option<String>,
    /// While online: the screens their game shows (see [`Screen`]), when it
    /// says.
    pub screen: Option<&'static str>,
    /// While online: they search for a random opponent.
    pub searching: bool,
    /// While online: their party is full, with a partner or a local player 2
    /// (docs/profiles.md, "Parties"). Nobody can invite them. [`listed`]
    /// leaves it false; the requests mark it from the parties in memory.
    pub party: bool,
    /// While online: their set to play, or playing.
    pub set: Option<ListedSet>,
    /// They take no challenge from the player who asks: the two aren't
    /// friends (see [`refuses_challenge`]). Named for Do not disturb, which
    /// refused the same up to 1.3.11.
    pub do_not_disturb: bool,
    /// The player who asks blocked them (docs/profiles.md, "Blocked
    /// players").
    pub blocked: bool,
}

/// A listed player's set still to be played, or playing (docs/profiles.md,
/// "Players").
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ListedSet {
    /// As a match's stage: `invited`, `open`, `go` or `playing`.
    pub stage: &'static str,
    /// They sent the challenge (else they got it).
    pub challenger: bool,
    /// Their opponent's name; in a co-op set, their partner's.
    pub opponent: String,
    /// The games of its series.
    pub games: i16,
    /// The game of the series their game plays, or last played between two,
    /// when it says.
    pub game: Option<i16>,
    /// A co-op set: the two play together against the game's CPU
    /// (docs/profiles.md, "Co-op against the CPU").
    pub coop: bool,
}

/// Whether `player_id` is available for random games.
pub async fn available(pool: &PgPool, player_id: i64) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT available FROM players WHERE player_id = $1",
        player_id
    )
    .fetch_one(pool)
    .await
}

pub async fn set_available(
    pool: &PgPool,
    player_id: i64,
    available: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE players SET available = $2 WHERE player_id = $1",
        player_id,
        available
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// How many others with Recharged open are available for random games or
/// search for an opponent: whom a search may ask. Only the number: no list
/// names them (docs/profiles.md, "Available for random games").
pub async fn available_count(pool: &PgPool, player_id: i64) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT count(*) AS "count!" FROM players
           WHERE player_id <> $1 AND heartbeat_at > now() - make_interval(secs => $2)
             AND (available
                  OR EXISTS (SELECT 1 FROM searches WHERE searches.player_id = players.player_id))"#,
        player_id,
        f64::from(super::matches::HEARTBEAT_TIMEOUT_SECS),
    )
    .fetch_one(pool)
    .await
}

/// Whether `player_id` takes no challenge from `challenger`: they are
/// neither friends nor does `player_id` keep a Mii profile of the
/// challenger's as a Mii friend (docs/profiles.md, "Challenges"), or one of
/// them blocked the other. [`listed`] says the same as `do_not_disturb`. A
/// Discord friendship the server doesn't know: the challenge says it.
pub async fn refuses_challenge(
    pool: &PgPool,
    player_id: i64,
    challenger: i64,
) -> Result<bool, sqlx::Error> {
    let refuses = sqlx::query_scalar!(
        r#"SELECT NOT (EXISTS (SELECT 1 FROM friends
                               WHERE friends.player_id = players.player_id
                                 AND friends.friend_id = $2)
                       AND EXISTS (SELECT 1 FROM friends
                                   WHERE friends.player_id = $2
                                     AND friends.friend_id = players.player_id))
                  AND NOT EXISTS (SELECT 1 FROM friend_profiles
                                  JOIN player_wfc_profiles USING (profile_id)
                                  WHERE friend_profiles.player_id = players.player_id
                                    AND player_wfc_profiles.player_id = $2)
                  OR EXISTS (SELECT 1 FROM blocks
                             WHERE (blocks.player_id = players.player_id AND blocks.blocked_id = $2)
                                OR (blocks.player_id = $2 AND blocks.blocked_id = players.player_id))
                  AS "refuses!"
           FROM players WHERE player_id = $1"#,
        player_id,
        challenger,
    )
    .fetch_optional(pool)
    .await?;
    Ok(refuses.unwrap_or(false))
}

/// The last 10 players `player_id` played a set against, the latest first:
/// in a set of parties, the other side's leader and partner. A co-op set
/// has nobody against them. Nobody they blocked.
pub async fn recent_opponents(pool: &PgPool, player_id: i64) -> Result<Vec<Listed>, sqlx::Error> {
    let ids = sqlx::query_scalar!(
        r#"SELECT opponent AS "opponent!" FROM (
               SELECT unnest(CASE WHEN $1 IN (home, home_partner) THEN ARRAY[away, away_partner]
                                  ELSE ARRAY[home, home_partner] END) AS opponent,
                      updated_at
               FROM matches
               WHERE $1 IN (home, away, home_partner, away_partner)
                 AND state IN ('finished', 'disputed') AND NOT coop
           ) AS played
           WHERE opponent IS NOT NULL
             AND NOT EXISTS (SELECT 1 FROM blocks WHERE player_id = $1 AND blocked_id = opponent)
           GROUP BY opponent
           ORDER BY max(updated_at) DESC
           LIMIT 10"#,
        player_id,
    )
    .fetch_all(pool)
    .await?;
    listed(pool, player_id, &ids).await
}

/// The fewest characters [`search`] looks for, and the most players it
/// answers.
pub const SEARCH_MIN_CHARS: usize = 1;
pub const SEARCH_LIMIT: usize = 20;

/// The players a search for `query` finds, but `viewer` (docs/profiles.md,
/// "Finding a player"): by their name or their Discord username, forgiving
/// as [`name_search`] is (letter case, accents, spaces and marks, a part of
/// the name, a typo or two in a longer search), or by a whole friend code.
/// The best matches first, then those online, then by name; at most
/// [`SEARCH_LIMIT`], as the lists show players (online or not, a friend, a
/// request): the player befriends them or challenges them from there.
///
/// It looks at every player's names: a part of a name or a typo has no index
/// to look it up by, and the players are few enough.
pub async fn search(pool: &PgPool, viewer: i64, query: &str) -> Result<Vec<Listed>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT players.player_id, players.display_name,
                  coalesce(players.heartbeat_at > now() - make_interval(secs => $2), false)
                      AS "online!",
                  coalesce(array_agg(identity.username)
                               FILTER (WHERE identity.provider IN ('discord', 'test')), '{}')
                      AS "handles!",
                  coalesce(array_agg(identity.username) FILTER (WHERE identity.provider = 'wfc'), '{}')
                      AS "friend_codes!"
           FROM players
           LEFT JOIN player_identities identity ON identity.player_id = players.player_id
           WHERE players.player_id <> $1
           GROUP BY players.player_id"#,
        viewer,
        f64::from(super::matches::HEARTBEAT_TIMEOUT_SECS),
    )
    .fetch_all(pool)
    .await?;
    let wanted = name_search::Search::new(query);
    let mut found: Vec<name_search::Found> = rows
        .into_iter()
        .filter_map(|row| {
            let by_name = std::iter::once(row.display_name.as_str())
                .chain(row.handles.iter().map(String::as_str))
                .filter_map(|name| wanted.rank(name))
                .min();
            let by_code = row
                .friend_codes
                .iter()
                .any(|code| wanted.is_code(code))
                .then_some(name_search::Match::Exact);
            Some(name_search::Found {
                matched: by_name.into_iter().chain(by_code).min()?,
                online: row.online,
                name: name_search::fold(&row.display_name)
                    .chars
                    .into_iter()
                    .collect(),
                id: row.player_id,
            })
        })
        .collect();
    found.sort_by(name_search::Found::order);
    let ids: Vec<i64> = found
        .iter()
        .take(SEARCH_LIMIT)
        .map(|found| found.id)
        .collect();
    listed(pool, viewer, &ids).await
}

/// The most Discord accounts one [`by_discord`] looks up.
pub const MAX_DISCORD_LOOKUP: usize = 200;

/// The players among the Discord accounts `discord_ids` (the launcher's
/// Discord friends), but `viewer`, by name, each with its Discord account id.
pub async fn by_discord(
    pool: &PgPool,
    viewer: i64,
    discord_ids: &[String],
) -> Result<Vec<Listed>, sqlx::Error> {
    let rows = sqlx::query!(
        "SELECT player_identities.player_id, player_identities.external_id
         FROM player_identities
         JOIN players ON players.player_id = player_identities.player_id
         WHERE player_identities.provider = 'discord'
           AND player_identities.external_id = ANY($1)
           AND player_identities.player_id <> $2
         ORDER BY lower(players.display_name), players.player_id",
        discord_ids,
        viewer,
    )
    .fetch_all(pool)
    .await?;
    let ids: Vec<i64> = rows.iter().map(|row| row.player_id).collect();
    let mut found = listed(pool, viewer, &ids).await?;
    for entry in &mut found {
        entry.discord_id = rows
            .iter()
            .find(|row| row.player_id == entry.player.id)
            .map(|row| row.external_id.clone());
    }
    Ok(found)
}

/// The players `ids`, in that order, as `viewer` sees them.
pub(super) async fn listed(
    pool: &PgPool,
    viewer: i64,
    ids: &[i64],
) -> Result<Vec<Listed>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT players.player_id, players.display_name,
                  discord.username AS "discord?", discord.avatar_url AS "avatar_url?",
                  test.username AS "test?",
                  coalesce(players.heartbeat_at > now() - make_interval(secs => $2), false)
                      AS "online!",
                  players.activity, players.match_kind,
                  EXISTS (SELECT 1 FROM matches
                          WHERE (state = 'challenged'
                                 OR state = 'accepted' AND (go_at IS NOT NULL OR playing_at IS NOT NULL))
                            AND players.player_id IN (home, away, home_partner, away_partner))
                      AS "busy!", players.game,
                  extract(epoch FROM players.heartbeat_at)::bigint AS last_online,
                  EXISTS (SELECT 1 FROM friends
                          WHERE friends.player_id = $3 AND friends.friend_id = players.player_id)
                      AS "friend!",
                  EXISTS (SELECT 1 FROM friends
                          WHERE friends.player_id = players.player_id AND friends.friend_id = $3)
                      AS "keeps_you!",
                  (SELECT count(*) FROM chat_messages
                   WHERE chat_messages.sender = players.player_id AND chat_messages.recipient = $3
                     AND chat_messages.read_at IS NULL) AS "unread!",
                  discord.external_id AS "discord_id?", main.username AS "friend_code?",
                  player_flag(players.country_choice, players.country, players.home_nation) AS flag,
                  players.screen, players.set_game,
                  EXISTS (SELECT 1 FROM searches WHERE searches.player_id = players.player_id)
                      AS "searching!",
                  -- As refuses_challenge(players.player_id, $3).
                  NOT (EXISTS (SELECT 1 FROM friends
                               WHERE friends.player_id = players.player_id
                                 AND friends.friend_id = $3)
                       AND EXISTS (SELECT 1 FROM friends
                                   WHERE friends.player_id = $3
                                     AND friends.friend_id = players.player_id))
                      AND NOT EXISTS (SELECT 1 FROM friend_profiles
                                      JOIN player_wfc_profiles USING (profile_id)
                                      WHERE friend_profiles.player_id = players.player_id
                                        AND player_wfc_profiles.player_id = $3)
                      OR EXISTS (SELECT 1 FROM blocks
                                 WHERE (blocks.player_id = players.player_id
                                        AND blocks.blocked_id = $3)
                                    OR (blocks.player_id = $3
                                        AND blocks.blocked_id = players.player_id))
                      AS "do_not_disturb!",
                  EXISTS (SELECT 1 FROM blocks
                          WHERE blocks.player_id = $3 AND blocks.blocked_id = players.player_id)
                      AS "blocked!",
                  player_set.state AS "set_state?", player_set.went AS "set_went?",
                  player_set.met AS "set_met?", player_set.challenger AS "set_challenger?",
                  player_set.opponent AS "set_opponent?", player_set.games AS "set_games?",
                  player_set.coop AS "set_coop?"
           FROM players
           LEFT JOIN player_identities discord
                  ON discord.player_id = players.player_id AND discord.provider = 'discord'
           LEFT JOIN player_identities test
                  ON test.player_id = players.player_id AND test.provider = 'test'
           LEFT JOIN LATERAL (
               SELECT identity.username FROM player_identities identity
               LEFT JOIN player_wfc_profiles bound
                      ON bound.profile_id::text = identity.external_id
                     AND bound.player_id = identity.player_id
               WHERE identity.player_id = players.player_id AND identity.provider = 'wfc'
               ORDER BY bound.bound_at DESC NULLS LAST, identity.linked_at
               LIMIT 1) main ON true
           -- Their set still to be played: one that keeps them busy first. A
           -- partner's is their leader's, against the other side's leader.
           LEFT JOIN LATERAL (
               SELECT m.state, m.go_at IS NOT NULL AS went, m.playing_at IS NOT NULL AS met,
                      coalesce(players.player_id IN (m.home, m.home_partner), false) AS challenger,
                      opponent.display_name AS opponent,
                      (m.rules::jsonb ->> 'games')::smallint AS games, m.coop
               FROM matches m
               JOIN players opponent
                 ON opponent.player_id = CASE WHEN players.player_id IN (m.home, m.home_partner)
                                              THEN m.away ELSE m.home END
               WHERE players.player_id IN (m.home, m.away, m.home_partner, m.away_partner)
                 AND m.state IN ('challenged', 'accepted')
               ORDER BY (m.state = 'challenged' OR m.go_at IS NOT NULL OR m.playing_at IS NOT NULL) DESC,
                        m.created_at DESC
               LIMIT 1
           ) player_set ON true
           WHERE players.player_id = ANY($1)"#,
        ids,
        f64::from(super::matches::HEARTBEAT_TIMEOUT_SECS),
        viewer,
    )
    .fetch_all(pool)
    .await?;
    let mut miis = super::mii_data::of_players(pool, ids).await?;
    let mut listed: Vec<Listed> = rows
        .into_iter()
        .map(|row| Listed {
            player: Player {
                id: row.player_id,
                name: row.display_name,
                avatar_url: row.avatar_url,
                mii_data: miis.remove(&row.player_id),
                account: account(row.discord.is_some(), row.test.is_some()),
                discord: row.discord,
                test: row.test.is_some(),
                friend_code: row.friend_code,
                flag: row.flag.into(),
                mariostrikers: row
                    .discord_id
                    .as_deref()
                    .and_then(super::mariostrikers::standing),
            },
            online: row.online,
            busy: row.busy,
            activity: row
                .online
                .then(|| Activity::from_header(row.activity.as_deref()).name()),
            match_kind: row
                .online
                .then(|| MatchKind::from_header(row.match_kind.as_deref()))
                .flatten()
                .map(MatchKind::name),
            last_online: row.last_online,
            friend: row.friend && row.keeps_you,
            request: match (row.friend, row.keeps_you) {
                (true, false) => Some("sent"),
                // A blocked player's request stays unseen.
                (false, true) if !row.blocked => Some("received"),
                _ => None,
            },
            chat: row.friend && row.keeps_you,
            unread: row.unread,
            discord_id: (row.friend && row.keeps_you)
                .then_some(row.discord_id)
                .flatten(),
            game: row.online.then_some(row.game).flatten(),
            screen: row
                .online
                .then(|| Screen::from_header(row.screen.as_deref()))
                .flatten()
                .map(Screen::name),
            searching: row.online && row.searching,
            party: false,
            do_not_disturb: row.do_not_disturb,
            blocked: row.blocked,
            set: row.set_state.filter(|_| row.online).map(|state| ListedSet {
                stage: match state.as_str() {
                    "challenged" => "invited",
                    _ if row.set_met == Some(true) => "playing",
                    _ if row.set_went == Some(true) => "go",
                    _ => "open",
                },
                challenger: row.set_challenger.unwrap_or(false),
                opponent: row.set_opponent.unwrap_or_default(),
                games: row.set_games.unwrap_or(1),
                game: row.set_game,
                coop: row.set_coop.unwrap_or(false),
            }),
        })
        .collect();
    listed.sort_by_key(|entry| ids.iter().position(|id| *id == entry.player.id));
    Ok(listed)
}

/// The player who signs in with `name`: a Discord username, or on a test
/// server a test name. Mii players have neither: they are found by id.
pub async fn find(pool: &PgPool, name: &str) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT player_id FROM player_identities
         WHERE lower(username) = lower($1) AND provider IN ('discord', 'test')
         ORDER BY provider = 'discord' DESC
         LIMIT 1",
        name.trim(),
    )
    .fetch_optional(pool)
    .await
}

/// A WFC profile of a player's (docs/profiles.md, "Friend codes").
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WfcProfile {
    pub profile_id: i32,
    /// The release: `R4QE` or `R4QP`, from the profile's `gsbrcd`.
    pub game: String,
    pub friend_code: String,
    /// The Mii name of its last login.
    pub mii: Option<String>,
}

/// Makes `profile_id` `player_id`'s, whoever's it was.
pub async fn bind_wfc(pool: &PgPool, player_id: i64, profile_id: i32) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "INSERT INTO player_wfc_profiles (profile_id, player_id) VALUES ($1, $2)
         ON CONFLICT (profile_id) DO UPDATE SET player_id = $2, bound_at = now()",
        profile_id,
        player_id,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// `player_id`'s WFC profiles, the latest bound first.
pub async fn wfc_profiles(pool: &PgPool, player_id: i64) -> Result<Vec<WfcProfile>, sqlx::Error> {
    let rows = sqlx::query!(
        "SELECT profiles.profile_id, profiles.gsbrcd, profiles.ingamesn
         FROM player_wfc_profiles
         JOIN profiles USING (profile_id)
         WHERE player_wfc_profiles.player_id = $1
         ORDER BY player_wfc_profiles.bound_at DESC",
        player_id,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let game: String = row.gsbrcd.chars().take(4).collect();
            WfcProfile {
                friend_code: crate::accounts::friend_code(row.profile_id, &game),
                profile_id: row.profile_id,
                game,
                mii: row.ingamesn,
            }
        })
        .collect())
}

/// Opens a launcher session for `player_id`. Returns its token, which only
/// the launcher keeps.
pub async fn open_session(pool: &PgPool, player_id: i64) -> Result<String, sqlx::Error> {
    let token = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
    let token_hash = hash(&token);
    sqlx::query!(
        "INSERT INTO player_sessions (token_hash, player_id, expires_at) VALUES ($1, $2, $3)",
        token_hash.as_slice(),
        player_id,
        OffsetDateTime::now_utc() + SESSION_TTL,
    )
    .execute(pool)
    .await?;
    Ok(token)
}

/// The player signed in with `token`, unless the session expired or was
/// closed.
pub async fn session(pool: &PgPool, token: &str) -> Result<Option<i64>, sqlx::Error> {
    if token.len() != TOKEN_LEN {
        return Ok(None);
    }
    let token_hash = hash(token);
    let Some(row) = sqlx::query!(
        "SELECT player_id, last_used_at FROM player_sessions
         WHERE token_hash = $1 AND expires_at > now()",
        token_hash.as_slice(),
    )
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    if OffsetDateTime::now_utc() - row.last_used_at > USE_RESOLUTION {
        sqlx::query!(
            "UPDATE player_sessions SET last_used_at = now() WHERE token_hash = $1",
            token_hash.as_slice(),
        )
        .execute(pool)
        .await?;
        sqlx::query!(
            "UPDATE players SET last_seen_at = now() WHERE player_id = $1",
            row.player_id,
        )
        .execute(pool)
        .await?;
    }
    Ok(Some(row.player_id))
}

/// The player whose session `token` is, without using it as [`session`]
/// does.
pub async fn session_owner(pool: &PgPool, token: &str) -> Result<Option<i64>, sqlx::Error> {
    let token_hash = hash(token);
    sqlx::query_scalar!(
        "SELECT player_id FROM player_sessions WHERE token_hash = $1",
        token_hash.as_slice(),
    )
    .fetch_optional(pool)
    .await
}

/// Closes the session of `token`. Whether there was one.
pub async fn close_session(pool: &PgPool, token: &str) -> Result<bool, sqlx::Error> {
    let token_hash = hash(token);
    let closed = sqlx::query!(
        "DELETE FROM player_sessions WHERE token_hash = $1",
        token_hash.as_slice(),
    )
    .execute(pool)
    .await?
    .rows_affected();
    Ok(closed == 1)
}

fn hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn discord<'a>(id: &'a str, username: &'a str, name: &'a str) -> Identity<'a> {
        Identity {
            provider: "discord",
            external_id: id,
            username,
            display_name: name,
            avatar_url: Some("https://cdn.discordapp.com/embed/avatars/0.png"),
        }
    }

    #[sqlx::test]
    async fn a_wfc_profile_tells_its_discord_account(pool: PgPool) {
        let nelly = sign_in(&pool, &discord("1", "nelly", "Nelly"))
            .await
            .unwrap();
        let profile = crate::relay_store::tests::profile(&pool, 7, "Nelly").await;
        assert_eq!(discord_of_profile(&pool, profile).await.unwrap(), None);
        bind_wfc(&pool, nelly, profile).await.unwrap();
        assert_eq!(
            discord_of_profile(&pool, profile).await.unwrap(),
            Some(ProfileDiscord {
                discord_id: "1".to_owned(),
                avatar_url: Some("https://cdn.discordapp.com/embed/avatars/0.png".to_owned()),
                name: "nelly".to_owned(),
            })
        );
    }

    #[sqlx::test]
    async fn an_account_keeps_its_player(pool: PgPool) {
        let first = sign_in(&pool, &discord("1", "nelly", "Nelly"))
            .await
            .unwrap();
        let again = sign_in(&pool, &discord("1", "nelly2", "Nelly 2"))
            .await
            .unwrap();
        let other = sign_in(&pool, &discord("2", "sam", "Sam")).await.unwrap();
        assert_eq!(first, again);
        assert_ne!(first, other);

        // The name is the player's own: a later Discord name doesn't change
        // it, the username follows Discord's.
        let player = player(&pool, first).await.unwrap().unwrap();
        assert_eq!(player.name, "Nelly");
        assert_eq!(player.discord.as_deref(), Some("nelly2"));
        assert!(!player.test);
    }

    #[sqlx::test]
    async fn a_new_player_gets_a_free_name(pool: PgPool) {
        let nelly = create_mii(&pool, "Nelly").await.unwrap().unwrap();
        // Discord's name taken: its username...
        let (discord_nelly, created) = sign_in_or_create(&pool, &discord("1", "nelly_d", "NELLY"))
            .await
            .unwrap();
        assert!(created);
        assert_eq!(
            player(&pool, discord_nelly).await.unwrap().unwrap().name,
            "nelly_d"
        );
        // ...and with both taken, the name with a number.
        let (third, _) = sign_in_or_create(&pool, &discord("2", "Nelly", "nelly"))
            .await
            .unwrap();
        assert_eq!(player(&pool, third).await.unwrap().unwrap().name, "nelly 2");
        assert_eq!(
            sign_in_or_create(&pool, &discord("2", "Nelly", "nelly"))
                .await
                .unwrap(),
            (third, false)
        );
        assert_ne!(nelly, discord_nelly);

        // A long name keeps room for its number.
        let long = "Abcdefghijklmnopqrstuvwxyz012345";
        create_mii(&pool, long).await.unwrap().unwrap();
        let (numbered, _) = sign_in_or_create(&pool, &discord("3", long, long))
            .await
            .unwrap();
        assert_eq!(
            player(&pool, numbered).await.unwrap().unwrap().name,
            "Abcdefghijklmnopqrstuvwxyz0123 2"
        );
    }

    #[sqlx::test]
    async fn discord_comes_off_once_a_mii_signs_the_player_in(pool: PgPool) {
        let nelly = sign_in(&pool, &discord("1", "nelly", "Nelly"))
            .await
            .unwrap();
        let kiki = create_mii(&pool, "Kiki").await.unwrap().unwrap();
        // Discord is all that signs Nelly in yet.
        assert_eq!(
            unlink_discord(&pool, nelly).await.unwrap(),
            Err(UnlinkRefusal::LastWay)
        );
        assert_eq!(
            unlink_discord(&pool, kiki).await.unwrap(),
            Err(UnlinkRefusal::NotLinked)
        );
        crate::accounts::log_in(&pool, 1).await.unwrap();
        let pid =
            crate::accounts::profile_login(&pool, 1, "R4QEaaaaaaa", Some("Nelly"), "10.0.0.1")
                .await
                .unwrap()
                .profile_id;
        assert!(bind_identity(&pool, nelly, pid, "fc").await.unwrap());
        assert_eq!(unlink_discord(&pool, nelly).await.unwrap(), Ok(()));
        let player = player(&pool, nelly).await.unwrap().unwrap();
        assert_eq!(
            (player.name.as_str(), player.account, player.discord),
            ("Nelly", "mii", None)
        );
        assert_eq!(by_wfc_identity(&pool, pid).await.unwrap(), Some(nelly));
        // Discord again is a new player, who can't take Nelly's name.
        let (again, created) = sign_in_or_create(&pool, &discord("1", "nelly", "Nelly"))
            .await
            .unwrap();
        assert!(created);
        assert_ne!(again, nelly);
    }

    #[sqlx::test]
    async fn a_player_renames_to_a_free_name(pool: PgPool) {
        let nelly = create_mii(&pool, "Nelly").await.unwrap().unwrap();
        let kiki = create_mii(&pool, "Kiki").await.unwrap().unwrap();
        assert!(name_taken(&pool, "KIKI").await.unwrap());
        assert!(!rename(&pool, nelly, "kiki").await.unwrap());
        // Its own name in other letters, then a free one: the old one is free at once.
        assert!(rename(&pool, nelly, "NELLY").await.unwrap());
        assert!(rename(&pool, nelly, "Nelly B.").await.unwrap());
        assert!(!name_taken(&pool, "nelly").await.unwrap());
        assert!(rename(&pool, kiki, "Nelly").await.unwrap());
        assert_eq!(
            player(&pool, nelly).await.unwrap().unwrap().name,
            "Nelly B."
        );
    }

    #[sqlx::test]
    async fn players_are_found_by_their_username(pool: PgPool) {
        let nelly = sign_in(&pool, &discord("1", "nelly", "Nelly"))
            .await
            .unwrap();
        assert_eq!(find(&pool, " Nelly ").await.unwrap(), Some(nelly));
        assert_eq!(find(&pool, "nobody").await.unwrap(), None);
    }

    #[sqlx::test]
    async fn players_are_found_by_part_of_their_name(pool: PgPool) {
        let peach = create_mii(&pool, "Peach").await.unwrap().unwrap();
        for name in ["Super Mario", "Marionette", "Mário", "Luigi", "X", "Xavier"] {
            create_mii(&pool, name).await.unwrap().unwrap();
        }
        sqlx::query!("UPDATE players SET heartbeat_at = NULL")
            .execute(&pool)
            .await
            .unwrap();
        let names = async |query: &str| -> Vec<String> {
            search(&pool, peach, query)
                .await
                .unwrap()
                .into_iter()
                .map(|listed| listed.player.name)
                .collect()
        };
        // The name itself first (letter case and accents aside), then those
        // that start with it, then a word that does, then the others.
        assert_eq!(
            names(" MARIO ").await,
            ["Mário", "Marionette", "Super Mario"]
        );
        assert_eq!(names("ari").await, ["Mário", "Marionette", "Super Mario"]);
        assert_eq!(names("supermario").await, ["Super Mario"]);
        // A typo in a longer search: near misses, by name.
        assert_eq!(names("mairo").await, ["Mário", "Marionette", "Super Mario"]);
        // Those online before the others that match as well.
        sqlx::query!("UPDATE players SET heartbeat_at = now() WHERE display_name = 'Super Mario'")
            .execute(&pool)
            .await
            .unwrap();
        let found = search(&pool, peach, "ari").await.unwrap();
        assert_eq!(
            (
                found[0].player.name.as_str(),
                found[0].online,
                found[1].online
            ),
            ("Super Mario", true, false)
        );
        // One character finds that name only.
        assert_eq!(names("x").await, ["X"]);
        // A Discord username, and a whole friend code (part of one, nobody).
        let nelly = sign_in(&pool, &discord("1", "nelly_d", "Princess"))
            .await
            .unwrap();
        assert_eq!(names("nelly").await, ["Princess"]);
        bind_identity(&pool, nelly, 7, "0868-9934-5920")
            .await
            .unwrap();
        assert_eq!(names("0868 9934 5920").await, ["Princess"]);
        assert!(names("0868-9934").await.is_empty());
        // Never the one who searches; nobody for a name nobody has.
        assert!(names("peach").await.is_empty());
        assert!(names("Bowser").await.is_empty());
        // At most SEARCH_LIMIT.
        for n in 0..25 {
            create_mii(&pool, &format!("Toad {n}"))
                .await
                .unwrap()
                .unwrap();
        }
        assert_eq!(
            search(&pool, peach, "toad").await.unwrap().len(),
            SEARCH_LIMIT
        );
    }

    #[sqlx::test]
    async fn a_wfc_profile_is_its_last_players(pool: PgPool) {
        crate::accounts::log_in(&pool, 42).await.unwrap();
        let profile =
            crate::accounts::profile_login(&pool, 42, "R4QEabcdefg", Some("Nelly"), "10.0.0.1")
                .await
                .unwrap();
        let nelly = sign_in(&pool, &discord("1", "nelly", "Nelly"))
            .await
            .unwrap();
        let sam = sign_in(&pool, &discord("2", "sam", "Sam")).await.unwrap();

        bind_wfc(&pool, nelly, profile.profile_id).await.unwrap();
        let bound = wfc_profiles(&pool, nelly).await.unwrap();
        assert_eq!(
            bound,
            [WfcProfile {
                profile_id: profile.profile_id,
                game: "R4QE".into(),
                friend_code: "0868-9934-5920".into(),
                mii: Some("Nelly".into()),
            }]
        );
        bind_wfc(&pool, sam, profile.profile_id).await.unwrap();
        assert!(wfc_profiles(&pool, nelly).await.unwrap().is_empty());
        assert_eq!(wfc_profiles(&pool, sam).await.unwrap().len(), 1);
    }

    #[sqlx::test]
    async fn a_mii_players_first_proven_profile_identifies_it(pool: PgPool) {
        let mut profiles = Vec::new();
        for (user_id, gsbrcd) in [
            (42, "R4QEabcdefg"),
            (43, "R4QPabcdefg"),
            (44, "R4QEhijklmn"),
        ] {
            crate::accounts::log_in(&pool, user_id).await.unwrap();
            let profile =
                crate::accounts::profile_login(&pool, user_id, gsbrcd, Some("Mii"), "10.0.0.1")
                    .await
                    .unwrap();
            let game = &gsbrcd[..4];
            profiles.push((
                profile.profile_id,
                crate::accounts::friend_code(profile.profile_id, game),
            ));
        }
        let [
            (first, first_code),
            (second, second_code),
            (third, third_code),
        ] = profiles.try_into().unwrap();

        let mii = create_mii(&pool, "Nelly").await.unwrap().unwrap();
        // One name, one player, in any letter case.
        assert_eq!(create_mii(&pool, "nelly").await.unwrap(), None);
        let other_mii = create_mii(&pool, "Nelly 2").await.unwrap().unwrap();
        assert_ne!(mii, other_mii);
        let nelly = player(&pool, mii).await.unwrap().unwrap();
        assert_eq!(
            (
                nelly.name.as_str(),
                nelly.account,
                nelly.discord,
                nelly.test
            ),
            ("Nelly", "mii", None, false)
        );
        assert_eq!(nelly.friend_code, None);

        // Every profile a player proves first, and a profile identifies one
        // player: the first to prove it.
        assert!(bind_identity(&pool, mii, first, &first_code).await.unwrap());
        assert!(
            bind_identity(&pool, mii, second, &second_code)
                .await
                .unwrap()
        );
        assert!(
            !bind_identity(&pool, other_mii, first, &first_code)
                .await
                .unwrap()
        );
        assert_eq!(by_wfc_identity(&pool, first).await.unwrap(), Some(mii));
        assert_eq!(by_wfc_identity(&pool, second).await.unwrap(), Some(mii));
        // Neither bound yet: the friend code is the first one's.
        let nelly = player(&pool, mii).await.unwrap().unwrap();
        assert_eq!(nelly.friend_code.as_deref(), Some(first_code.as_str()));
        // Bound, the one played with last.
        bind_wfc(&pool, mii, first).await.unwrap();
        bind_wfc(&pool, mii, second).await.unwrap();
        let nelly = player(&pool, mii).await.unwrap().unwrap();
        assert_eq!(nelly.friend_code.as_deref(), Some(second_code.as_str()));
        assert_eq!(
            listed(&pool, other_mii, &[mii]).await.unwrap()[0].player,
            nelly
        );

        // Players with an account of their own too.
        let sam = sign_in(&pool, &discord("2", "sam", "Sam")).await.unwrap();
        assert!(bind_identity(&pool, sam, third, &third_code).await.unwrap());
        assert_eq!(by_wfc_identity(&pool, third).await.unwrap(), Some(sam));
        assert_eq!(
            player(&pool, sam).await.unwrap().unwrap().account,
            "discord"
        );

        // Neither the Mii player's name nor its friend code finds it.
        assert_eq!(find(&pool, "Nelly").await.unwrap(), None);
        assert_eq!(find(&pool, &first_code).await.unwrap(), None);
        assert_eq!(find(&pool, "sam").await.unwrap(), Some(sam));
    }

    #[sqlx::test]
    async fn discord_links_to_a_mii_player_once(pool: PgPool) {
        let mii = create_mii(&pool, "Nelly").await.unwrap().unwrap();
        let other_mii = create_mii(&pool, "Kiki").await.unwrap().unwrap();
        let nelly = discord("1", "nelly", "Nelly D.");

        assert_eq!(link(&pool, mii, &nelly).await.unwrap(), Ok(()));
        let linked = player(&pool, mii).await.unwrap().unwrap();
        assert_eq!(
            (
                linked.name.as_str(),
                linked.account,
                linked.discord.as_deref()
            ),
            ("Nelly", "discord", Some("nelly"))
        );
        // Signing in with Discord is that player now; the same link again
        // changes nothing.
        assert_eq!(sign_in(&pool, &nelly).await.unwrap(), mii);
        assert_eq!(link(&pool, mii, &nelly).await.unwrap(), Ok(()));

        // Another player's Discord account, or a second account: refused.
        assert_eq!(
            link(&pool, other_mii, &nelly).await.unwrap(),
            Err(LinkRefusal::Taken)
        );
        assert_eq!(
            link(&pool, mii, &discord("2", "sam", "Sam")).await.unwrap(),
            Err(LinkRefusal::NotMii)
        );
        assert_eq!(
            link(&pool, 999_999, &discord("3", "bo", "Bo"))
                .await
                .unwrap(),
            Err(LinkRefusal::NotMii)
        );
        let kiki = player(&pool, other_mii).await.unwrap().unwrap();
        assert_eq!((kiki.name.as_str(), kiki.account), ("Kiki", "mii"));
        assert_eq!(find(&pool, "sam").await.unwrap(), None);
    }

    #[sqlx::test]
    async fn a_session_lasts_until_it_is_closed(pool: PgPool) {
        let player_id = sign_in(&pool, &discord("1", "nelly", "Nelly"))
            .await
            .unwrap();
        let token = open_session(&pool, player_id).await.unwrap();
        assert_eq!(token.len(), TOKEN_LEN);
        assert_eq!(session(&pool, &token).await.unwrap(), Some(player_id));
        assert_eq!(session(&pool, "another token").await.unwrap(), None);
        assert!(close_session(&pool, &token).await.unwrap());
        assert_eq!(session(&pool, &token).await.unwrap(), None);
        assert!(!close_session(&pool, &token).await.unwrap());
    }
}
