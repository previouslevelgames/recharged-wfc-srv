//! The titles a player can pick in Recharged (the site's MSC titles: the Free
//! Titles and those they won), and their pick, which becomes their title in
//! Recharged, on mariostrikers.gg and on Discord. The pick acts for the
//! Discord account whose access token the player's launcher or game sends:
//! the key alone never changes a title. The token goes with that one request
//! and is then dropped.

use std::time::Instant;

use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::{
    AccessToken, Failure, Kept, MarioStrikers, PlayerAnswer, SITE, Standing, is_discord_id,
};

/// The titles a player can pick, as the site lists them.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Titles {
    /// The `code` of the title they show; `""` for none, and the code of a
    /// title of shame (in no list) while one shows.
    #[serde(default)]
    pub selected: String,
    /// While a moderator's title of shame keeps them from picking (ISO 8601).
    #[serde(default)]
    pub locked_until: Option<String>,
    #[serde(default)]
    pub titles: Vec<Title>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Title {
    pub code: String,
    /// In capitals, as shown.
    pub title: String,
    /// Its look on the site (`free`, `tournament`, ...).
    #[serde(default)]
    pub title_style: String,
}

/// Why the titles or a pick did not come.
#[derive(Debug, PartialEq, Eq)]
pub enum PickError {
    /// The server has no key for the site.
    NoSite,
    /// The site has no profile for the Discord account.
    NoProfile,
    /// Discord does not accept the access token, or it lacks `identify`.
    Token,
    /// The access token is another Discord application's.
    WrongApplication,
    /// A title of shame keeps the player's title until then (ISO 8601).
    Locked(Option<String>),
    /// The player cannot pick this title in Recharged.
    NotAvailable,
    /// The site or Discord can't answer now: try again later.
    Unavailable,
}

/// The titles the Discord account `discord_id` can pick; none without a
/// profile there.
pub async fn titles(discord_id: &str) -> Result<Titles, PickError> {
    let Some(site) = SITE.get() else {
        return Err(PickError::NoSite);
    };
    if !is_discord_id(discord_id) {
        return Err(PickError::NoProfile);
    }
    site.titles(discord_id).await
}

/// Picks the title `code` (`""` for none) for the Discord account of
/// `token`: that account's id and its standing with the new title, which is
/// kept as its standing from now on.
pub async fn pick_title(
    token: AccessToken,
    code: &str,
) -> Result<(String, Option<Standing>), PickError> {
    let Some(site) = SITE.get() else {
        return Err(PickError::NoSite);
    };
    let player = site.put_title(&token, code).await?;
    drop(token);
    let discord_id = player.discord_id.clone();
    let standing = site.standing_of(player).await;
    if !discord_id.is_empty() {
        site.keep_picked(&discord_id, standing.clone());
    }
    info!("mariostrikers.gg: a player picked a title");
    Ok((discord_id, standing))
}

impl MarioStrikers {
    /// The site's `GET /players/{discord_id}/titles`.
    pub(super) async fn titles(&self, discord_id: &str) -> Result<Titles, PickError> {
        let path = format!("api/recharged/v1/players/{discord_id}/titles");
        match self.get::<Titles>(&path, true).await {
            Ok(Some(titles)) => Ok(titles),
            Ok(None) => Err(PickError::NoProfile),
            Err(Failure::Wait(_)) => Err(PickError::Unavailable),
            Err(Failure::Other(error)) => {
                warn!("mariostrikers.gg: no titles for a player: {error}");
                Err(PickError::Unavailable)
            }
        }
    }

    /// The site's `PUT /players/title`: the player as it is now.
    async fn put_title(
        &self,
        token: &AccessToken,
        code: &str,
    ) -> Result<super::RatedPlayer, PickError> {
        #[derive(Serialize)]
        struct Pick<'a> {
            discord_access_token: &'a str,
            title: &'a str,
        }
        let url = self
            .settings
            .url
            .join("api/recharged/v1/players/title")
            .map_err(|_| PickError::Unavailable)?;
        let response = self
            .http
            .put(url)
            .bearer_auth(&self.settings.key)
            .json(&Pick {
                discord_access_token: token.secret(),
                title: code,
            })
            .send()
            .await
            .map_err(|error| {
                warn!(
                    "mariostrikers.gg: a title pick failed: {}",
                    error.without_url()
                );
                PickError::Unavailable
            })?;
        let status = response.status();
        if status.is_success() {
            return response
                .json::<PlayerAnswer>()
                .await
                .map(|answer| answer.player)
                .map_err(|error| {
                    warn!(
                        "mariostrikers.gg: a title pick's answer is unreadable: {}",
                        error.without_url()
                    );
                    PickError::Unavailable
                });
        }
        let error = response.json::<LockedError>().await.unwrap_or_default();
        Err(pick_error(status, error))
    }

    /// Keeps `standing` as the Discord account `discord_id`'s, as the site
    /// answered it now.
    fn keep_picked(&self, discord_id: &str, standing: Option<Standing>) {
        let now = Instant::now();
        let mut cache = self.cache.lock().unwrap();
        cache.make_room(now);
        let kept = cache
            .players
            .entry(discord_id.to_owned())
            .or_insert_with(|| Kept::new(now));
        kept.standing = standing;
        kept.profile = true;
        kept.answered = Some(now);
        kept.failed = false;
        if !kept.asking {
            kept.until = now + super::FRESH;
        }
    }
}

/// An error answer, with a title of shame's deadline when it has one.
#[derive(Default, Deserialize)]
struct LockedError {
    #[serde(default)]
    code: String,
    #[serde(default)]
    title_locked_until: Option<String>,
    #[serde(default)]
    locked_until: Option<String>,
}

fn pick_error(status: StatusCode, error: LockedError) -> PickError {
    match status {
        StatusCode::UNAUTHORIZED => PickError::Token,
        StatusCode::FORBIDDEN => PickError::WrongApplication,
        StatusCode::NOT_FOUND => PickError::NoProfile,
        StatusCode::CONFLICT => PickError::Locked(error.title_locked_until.or(error.locked_until)),
        StatusCode::UNPROCESSABLE_ENTITY => PickError::NotAvailable,
        status => {
            warn!(
                "mariostrikers.gg: a title pick failed: {status} {}",
                error.code
            );
            PickError::Unavailable
        }
    }
}

#[cfg(test)]
mod tests {
    use reqwest::Url;

    use super::super::Settings;
    use super::*;

    /// A site of our own whose title pick takes the token `good` and the
    /// code `three-ghosts` only, for the account `7`.
    async fn site() -> &'static MarioStrikers {
        use axum::{Json, Router, http::StatusCode, routing::put};
        use serde_json::{Value, json};

        let app = Router::new().route(
            "/api/recharged/v1/players/title",
            put(|Json(pick): Json<Value>| async move {
                if pick["discord_access_token"] != "good" {
                    return (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"code": "INVALID_DISCORD_TOKEN"})),
                    );
                }
                if pick["title"] != "three-ghosts" {
                    return (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        Json(json!({"code": "TITLE_NOT_AVAILABLE"})),
                    );
                }
                (
                    StatusCode::OK,
                    Json(json!({"player": {"discord_id": "7", "title": "3 GHOSTS",
                        "title_style": "free", "msc_1v1": null}})),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Box::leak(Box::new(MarioStrikers::new(
            Settings {
                url: Url::parse(&url).unwrap(),
                key: "k".into(),
            },
            reqwest::Client::new(),
        )))
    }

    #[tokio::test]
    async fn a_pick_is_kept_as_the_standing() {
        let site = site().await;
        let player = site
            .put_title(&AccessToken::for_tests("good"), "three-ghosts")
            .await
            .unwrap();
        assert_eq!(player.discord_id, "7");
        let standing = site.standing_of(player).await;
        site.keep_picked("7", standing);
        let kept = site.look("7").standing.unwrap();
        assert_eq!(kept.title.as_deref(), Some("3 GHOSTS"));
        assert_eq!(kept.title_style.as_deref(), Some("free"));

        assert_eq!(
            site.put_title(&AccessToken::for_tests("bad"), "three-ghosts")
                .await
                .err(),
            Some(PickError::Token)
        );
        assert_eq!(
            site.put_title(&AccessToken::for_tests("good"), "recharged-dev")
                .await
                .err(),
            Some(PickError::NotAvailable)
        );
    }

    #[test]
    fn the_site_s_titles_are_read() {
        let titles: Titles = serde_json::from_str(
            r#"{"selected": "recharged-dev", "locked_until": null, "titles": [
                {"code": "recharged-dev", "title": "RECHARGED DEV", "title_style": "developer"},
                {"code": "three-ghosts", "title": "3 GHOSTS", "title_style": "free"}]}"#,
        )
        .unwrap();
        assert_eq!(titles.selected, "recharged-dev");
        assert_eq!(titles.locked_until, None);
        assert_eq!(titles.titles.len(), 2);
        assert_eq!(titles.titles[1].title, "3 GHOSTS");
        assert_eq!(titles.titles[1].title_style, "free");
    }

    #[test]
    fn the_site_s_refusals_say_why() {
        let none = LockedError::default;
        assert_eq!(
            pick_error(StatusCode::UNAUTHORIZED, none()),
            PickError::Token
        );
        assert_eq!(
            pick_error(StatusCode::FORBIDDEN, none()),
            PickError::WrongApplication
        );
        assert_eq!(
            pick_error(StatusCode::NOT_FOUND, none()),
            PickError::NoProfile
        );
        assert_eq!(
            pick_error(StatusCode::UNPROCESSABLE_ENTITY, none()),
            PickError::NotAvailable
        );
        let locked: LockedError = serde_json::from_str(
            r#"{"code": "TITLE_LOCKED", "title_locked_until": "2026-12-20T00:00:00.000Z"}"#,
        )
        .unwrap();
        assert_eq!(
            pick_error(StatusCode::CONFLICT, locked),
            PickError::Locked(Some("2026-12-20T00:00:00.000Z".into()))
        );
        assert_eq!(
            pick_error(StatusCode::SERVICE_UNAVAILABLE, none()),
            PickError::Unavailable
        );
        assert_eq!(
            pick_error(StatusCode::TOO_MANY_REQUESTS, none()),
            PickError::Unavailable
        );
    }
}
