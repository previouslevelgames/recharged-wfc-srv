//! The site's MSC 1v1 ladder of the season, whole (docs/profiles.md,
//! "Leaderboard"): the public `/api/leaderboards/msc/elo1v1`, page by page,
//! with the season from `/api/competitive-season/current`. Players without a
//! rank yet (`Unranked`) are not on it. Read at most once a minute, when a
//! launcher asks for it or a player's standing is looked at (its ELO and rank
//! are a minute old at most, the standing's five); while the site fails, the
//! last one read stays.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use tracing::warn;

use super::{Failure, MarioStrikers, RETRY, SITE};

/// The ladder is read again after this.
pub(super) const FRESH: Duration = Duration::from_secs(60);
/// Rows a page asks for: the most the site gives.
const PAGE: usize = 500;
/// Pages read at most (10,000 players).
const MAX_PAGES: usize = 20;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Ladder {
    pub season: Option<Season>,
    pub rows: Vec<Row>,
    /// The row of each Discord account on it.
    #[serde(skip)]
    by_discord: HashMap<String, usize>,
}

impl Ladder {
    pub(super) fn new(season: Option<Season>, rows: Vec<Row>) -> Self {
        let by_discord = rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| Some((row.discord_id.clone()?, index)))
            .collect();
        Self {
            season,
            rows,
            by_discord,
        }
    }

    /// The row of the Discord account `discord_id`, none when it is not on
    /// the ladder.
    pub(super) fn row(&self, discord_id: &str) -> Option<&Row> {
        self.by_discord
            .get(discord_id)
            .map(|&index| &self.rows[index])
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Season {
    pub name: String,
    /// When it ends, as the site gives it (RFC 3339, UTC).
    pub ends_at: String,
}

/// A player on the ladder.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Row {
    /// Their place: 1 is the first.
    pub position: i64,
    /// Their name on the site.
    pub name: String,
    #[serde(skip)]
    pub discord_id: Option<String>,
    /// The site's number for them.
    #[serde(skip)]
    pub site_id: Option<i64>,
    /// Their rank, e.g. `Silver II`, and its tier, for its colour.
    pub rank: Option<String>,
    pub tier: Option<String>,
    pub elo: i64,
    pub wins: i64,
    pub losses: i64,
}

/// The ladder as the site last gave it, read now when it is older than a
/// minute; none without a key, or while the site never answered.
pub async fn ladder() -> Option<Arc<Ladder>> {
    SITE.get()?.ladder().await
}

/// The site's answers, as far as they are read.
#[derive(Deserialize)]
struct PageAnswer {
    rows: Vec<PageRow>,
}

#[derive(Deserialize)]
struct PageRow {
    rank: i64,
    #[serde(default)]
    display_name: String,
    discord_user_id: Option<String>,
    player_id: Option<i64>,
    rating: f64,
    competitive_rank: Option<String>,
    #[serde(default)]
    total_wins: i64,
    #[serde(default)]
    total_losses: i64,
}

#[derive(Deserialize)]
struct SeasonAnswer {
    season: Option<SeasonFields>,
}

#[derive(Deserialize)]
struct SeasonFields {
    display_name: String,
    end_date_utc: String,
    #[serde(default)]
    is_active: bool,
}

/// The ladder kept, and when it is read again.
#[derive(Default)]
pub(super) struct Kept {
    ladder: Option<Arc<Ladder>>,
    until: Option<Instant>,
}

impl MarioStrikers {
    pub(super) async fn ladder(&self) -> Option<Arc<Ladder>> {
        // One read at a time: whoever asks meanwhile waits for it.
        let mut kept = self.ladder.lock().await;
        let now = Instant::now();
        if kept.until.is_some_and(|until| now < until) {
            self.cache.lock().unwrap().ladder_asking = false;
            return kept.ladder.clone();
        }
        match self.read_ladder().await {
            Ok(ladder) => {
                let ladder = Arc::new(ladder);
                kept.ladder = Some(ladder.clone());
                kept.until = Some(now + FRESH);
                self.cache.lock().unwrap().ladder = Some((ladder, Instant::now()));
            }
            Err(Failure::Wait(wait)) => kept.until = Some(now + wait),
            Err(Failure::Other(error)) => {
                warn!("mariostrikers.gg: no ladder: {error}");
                kept.until = Some(now + RETRY);
            }
        }
        self.cache.lock().unwrap().ladder_asking = false;
        kept.ladder.clone()
    }

    /// The season and every page of the ladder.
    async fn read_ladder(&self) -> Result<Ladder, Failure> {
        let season = self
            .get::<SeasonAnswer>("api/competitive-season/current", false)
            .await?
            .and_then(|answer| answer.season)
            .filter(|season| season.is_active)
            .map(|season| Season {
                name: season.display_name,
                ends_at: season.end_date_utc,
            });
        let ranks = self.ranks().await;
        let tier = |name: &str| {
            ranks
                .iter()
                .find(|rank| rank.name == name)
                .map(|rank| rank.tier.clone())
        };
        let mut rows = Vec::new();
        for page in 0..MAX_PAGES {
            let path = format!(
                "api/leaderboards/msc/elo1v1?limit={PAGE}&offset={}",
                page * PAGE
            );
            let Some(answer) = self.get::<PageAnswer>(&path, false).await? else {
                break;
            };
            let last = answer.rows.len() < PAGE;
            rows.extend(answer.rows.into_iter().map(|row| {
                let rank = row.competitive_rank.filter(|rank| !rank.is_empty());
                Row {
                    position: row.rank,
                    name: row.display_name,
                    discord_id: row.discord_user_id.filter(|id| !id.is_empty()),
                    site_id: row.player_id,
                    tier: rank.as_deref().and_then(tier),
                    rank,
                    elo: row.rating.round() as i64,
                    wins: row.total_wins,
                    losses: row.total_losses,
                }
            }));
            if last {
                break;
            }
        }
        Ok(Ladder::new(season, rows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::mariostrikers::{DEFAULT_URL, Settings};

    /// Against the site itself, whose ladder is public (the tiers come with
    /// `MARIOSTRIKERS_API_KEY`): `cargo test ladder -- --ignored`.
    #[tokio::test]
    #[ignore = "asks mariostrikers.gg"]
    async fn the_site_s_ladder_is_read() {
        let site = MarioStrikers::new(
            Settings {
                url: reqwest::Url::parse(DEFAULT_URL).unwrap(),
                key: std::env::var("MARIOSTRIKERS_API_KEY").unwrap_or_default(),
            },
            reqwest::Client::new(),
        );
        let ladder = site.ladder().await.expect("a ladder");
        println!("{:?}", ladder.season);
        for row in &ladder.rows {
            println!(
                "{} {} {:?} {:?} {} {}-{}",
                row.position, row.name, row.rank, row.tier, row.elo, row.wins, row.losses
            );
        }
        assert!(
            ladder
                .rows
                .windows(2)
                .all(|pair| pair[0].position <= pair[1].position)
        );
    }

    #[test]
    fn the_site_s_pages_are_read() {
        let page: PageAnswer = serde_json::from_str(
            r#"{"game": "msc", "mode": "elo1v1", "count": 2, "rows": [
                {"rank": 1, "player_id": 9, "discord_user_id": "1", "display_name": "einBirnenbaum",
                 "total_matches": 6, "total_wins": 6, "total_losses": 0, "total_draws": 0,
                 "rating": 940, "competitive_rank": "Silver III", "updated_at": "2026-11-17T17:16:32.994Z"},
                {"rank": 2, "player_id": 3, "discord_user_id": null, "display_name": "BKXO",
                 "total_wins": 1, "total_losses": 1, "rating": 661.6, "competitive_rank": null}]}"#,
        )
        .unwrap();
        assert_eq!(page.rows.len(), 2);
        assert_eq!(page.rows[0].display_name, "einBirnenbaum");
        assert_eq!(page.rows[1].rating.round() as i64, 662);
        assert!(page.rows[1].discord_user_id.is_none());

        let season: SeasonAnswer = serde_json::from_str(
            r#"{"server_now_utc": "2026-11-29T11:47:06.475Z", "season": {"id": 3,
                "display_name": "Dusk Season 2026", "end_date_utc": "2026-12-02T08:00:00.000Z",
                "is_active": true}}"#,
        )
        .unwrap();
        let season = season.season.unwrap();
        assert_eq!(season.display_name, "Dusk Season 2026");
        assert!(season.is_active);
        let between: SeasonAnswer = serde_json::from_str(r#"{"season": null}"#).unwrap();
        assert!(between.season.is_none());
    }
}
