//! The home nations of the United Kingdom's players (docs/profiles.md,
//! "Countries"). An address only says `GB`; on the site players fly England's,
//! Scotland's, Wales's or Northern Ireland's own flag. The site's public
//! player list has everybody's flag by the site's number for them, and its
//! ladder ([`super::ladder`]) says whose Discord account that is, so the
//! players of this season's ladder get theirs here too (`players.home_nation`).

use std::{collections::HashMap, time::Duration};

use serde::Deserialize;
use sqlx::PgPool;
use tracing::{debug, warn};

use super::{Failure, MarioStrikers, ladder::Ladder};
use crate::profiles::countries;

/// How often the flags are read.
const EVERY: Duration = Duration::from_secs(60 * 60);

#[derive(Deserialize)]
struct ListAnswer {
    rows: Vec<Listed>,
}

#[derive(Deserialize)]
struct Listed {
    player_id: i64,
    /// `gb-eng`, `ch`, or empty.
    #[serde(default)]
    country: Option<String>,
}

/// Keeps the ladder's players' home nations as the site has them, every
/// [`EVERY`], for good.
pub(super) async fn run(site: &'static MarioStrikers, pool: PgPool) {
    loop {
        match site.home_nations().await {
            Ok(Some(nations)) => match keep(&pool, &nations).await {
                Ok(changed) => debug!(changed, "mariostrikers.gg: home nations read"),
                Err(error) => warn!(%error, "mariostrikers.gg: home nations not kept"),
            },
            Ok(None) => {}
            Err(Failure::Wait(_)) => debug!("mariostrikers.gg: no home nations, asked too often"),
            Err(Failure::Other(error)) => warn!("mariostrikers.gg: no home nations: {error}"),
        }
        tokio::time::sleep(EVERY).await;
    }
}

impl MarioStrikers {
    /// The home nation of each Discord account on the ladder, none for those
    /// with another flag or none; nothing while the site doesn't answer.
    async fn home_nations(&self) -> Result<Option<Nations>, Failure> {
        let Some(ladder) = self.ladder().await else {
            return Ok(None);
        };
        let list = self.get::<ListAnswer>("api/players", false).await?;
        Ok(list.map(|list| nations(&ladder, &list)))
    }
}

/// By Discord account.
type Nations = HashMap<String, Option<&'static str>>;

fn nations(ladder: &Ladder, list: &ListAnswer) -> Nations {
    let flags: HashMap<i64, Option<&'static str>> = list
        .rows
        .iter()
        .map(|listed| {
            let country = listed.country.as_deref().unwrap_or_default();
            (listed.player_id, countries::home_nation(country))
        })
        .collect();
    ladder
        .rows
        .iter()
        .filter_map(|row| Some((row.discord_id.clone()?, *flags.get(&row.site_id?)?)))
        .collect()
}

/// Stores them; how many players' changed. A player not among them keeps
/// theirs: a new season's ladder is empty at first.
async fn keep(pool: &PgPool, nations: &Nations) -> Result<u64, sqlx::Error> {
    let (accounts, nations): (Vec<String>, Vec<Option<String>>) = nations
        .iter()
        .map(|(account, nation)| (account.clone(), nation.map(str::to_owned)))
        .unzip();
    Ok(sqlx::query!(
        "UPDATE players SET home_nation = given.nation
         FROM unnest($1::text[], $2::text[]) AS given(account, nation)
         JOIN player_identities identity
           ON identity.provider = 'discord' AND identity.external_id = given.account
         WHERE players.player_id = identity.player_id
           AND players.home_nation IS DISTINCT FROM given.nation",
        &accounts,
        &nations as &[Option<String>],
    )
    .execute(pool)
    .await?
    .rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::{
        countries::Flag,
        mariostrikers::{DEFAULT_URL, Settings, ladder::Row},
        players::{self, Identity},
    };

    fn ladder(rows: &[(i64, Option<&str>)]) -> Ladder {
        let row = |&(site_id, account): &(i64, Option<&str>)| Row {
            position: 1,
            name: "BKXO".into(),
            discord_id: account.map(str::to_owned),
            site_id: Some(site_id),
            rank: None,
            tier: None,
            elo: 700,
            wins: 1,
            losses: 1,
        };
        Ladder::new(None, rows.iter().map(row).collect())
    }

    fn list(body: &str) -> ListAnswer {
        serde_json::from_str(body).unwrap()
    }

    #[test]
    fn the_ladder_says_whose_flag_it_is() {
        let ladder = ladder(&[(3, Some("30")), (4, Some("40")), (5, None), (6, Some("60"))]);
        let list = list(
            r#"{"count": 4, "rows": [{"player_id": 3, "name": "BKXO", "country": "gb-eng"},
                {"player_id": 4, "country": ""}, {"player_id": 5, "country": "gb-sct"},
                {"player_id": 7, "country": "gb-wls"}]}"#,
        );
        let expected: Nations = [("30".to_owned(), Some("ENG")), ("40".to_owned(), None)].into();
        assert_eq!(nations(&ladder, &list), expected);
    }

    /// Against the site itself, whose ladder and player list are public:
    /// `cargo test home_nations -- --ignored`.
    #[tokio::test]
    #[ignore = "asks mariostrikers.gg"]
    async fn the_site_s_home_nations_are_read() {
        let site = MarioStrikers::new(
            Settings {
                url: reqwest::Url::parse(DEFAULT_URL).unwrap(),
                key: String::new(),
            },
            reqwest::Client::new(),
        );
        let Ok(Some(nations)) = site.home_nations().await else {
            panic!("no home nations");
        };
        let known = nations.values().flatten().count();
        println!("{known} of {} on the ladder", nations.len());
        assert!(!nations.is_empty());
    }

    #[sqlx::test]
    async fn a_player_flies_their_home_nation_s_flag(pool: PgPool) {
        let identity = Identity {
            provider: "discord",
            external_id: "30",
            username: "bkxo",
            display_name: "BKXO",
            avatar_url: None,
        };
        let player = players::sign_in(&pool, &identity).await.unwrap();
        let shown = async || {
            let player = players::player(&pool, player).await.unwrap().unwrap();
            let Flag { country, region } = player.flag;
            (country.unwrap_or_default(), region.unwrap_or_default())
        };
        let flag = |country: &str, region: &str| (country.to_owned(), region.to_owned());

        players::observe_country(&pool, player, "GB").await.unwrap();
        assert_eq!(shown().await, flag("GB", ""));
        let english: Nations = [("30".to_owned(), Some("ENG"))].into();
        assert_eq!(keep(&pool, &english).await.unwrap(), 1);
        assert_eq!(keep(&pool, &english).await.unwrap(), 0);
        assert_eq!(shown().await, flag("GB", "ENG"));

        // Another flag of their own choice, a country they travel to.
        for (choice, expected) in [
            ("GB", flag("GB", "")),
            ("GB-SCT", flag("GB", "SCT")),
            ("CH", flag("CH", "")),
            ("none", flag("", "")),
        ] {
            assert!(
                players::choose_country(&pool, player, choice)
                    .await
                    .unwrap()
            );
            assert_eq!(shown().await, expected, "{choice}");
        }
        assert!(
            !players::choose_country(&pool, player, "GB-XYZ")
                .await
                .unwrap()
        );
        players::choose_country(&pool, player, "auto")
            .await
            .unwrap();
        players::observe_country(&pool, player, "ES").await.unwrap();
        assert_eq!(shown().await, flag("ES", ""));

        // They fly the Union Jack on the site again.
        players::observe_country(&pool, player, "GB").await.unwrap();
        let british: Nations = [("30".to_owned(), None)].into();
        assert_eq!(keep(&pool, &british).await.unwrap(), 1);
        assert_eq!(shown().await, flag("GB", ""));
        // Nobody on a new season's ladder yet: nothing changes.
        assert_eq!(keep(&pool, &Nations::new()).await.unwrap(), 0);
    }
}
