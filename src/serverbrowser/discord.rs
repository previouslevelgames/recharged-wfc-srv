//! RANKED with Discord players only (docs/profiles.md, "RANKED needs
//! Discord"): a ranked search by a game in no match lists only the games of
//! players who signed in with Discord and have their mariostrikers.gg
//! profile (with the site's key), and a game whose player has neither finds
//! nobody. A test player counts while test sign-in is on. Games kept for a
//! match meet as before, whoever their players are.

use std::collections::HashSet;

use sqlx::PgPool;
use tracing::warn;

use crate::{
    profiles::mariostrikers::{self, RankedProfile},
    switches,
};

/// Which WFC profiles a ranked search may list where RANKED needs Discord.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RankedPlayers {
    /// Those of Discord players with their mariostrikers.gg profile, and of
    /// test players.
    pub ready: HashSet<i32>,
    /// Those of Discord players the site has no profile for, or has not
    /// answered for yet (it is asked).
    pub without_site_profile: HashSet<i32>,
}

pub struct DiscordGate {
    pool: PgPool,
    /// `PROFILES_TEST_SIGN_IN`: whether test players count, until an owner
    /// switches test sign-in.
    test_sign_in: bool,
}

impl DiscordGate {
    pub fn new(pool: PgPool, test_sign_in: bool) -> Self {
        Self { pool, test_sign_in }
    }

    /// Which of the WFC profiles `profile_ids` play for a Discord player
    /// (or a test player, while test sign-in is on), by whether the site has
    /// their profile; none when the database fails, so that nobody is listed
    /// by mistake.
    pub async fn players(&self, profile_ids: &[i32]) -> RankedPlayers {
        self.players_by(profile_ids, mariostrikers::ranked_profile)
            .await
    }

    /// [`DiscordGate::players`] with `site` saying of a Discord account.
    async fn players_by(
        &self,
        profile_ids: &[i32],
        site: impl Fn(&str) -> RankedProfile,
    ) -> RankedPlayers {
        let test = switches::enabled(&self.pool, switches::TEST_SIGN_IN, self.test_sign_in)
            .await
            .unwrap_or(false);
        let found = sqlx::query!(
            "SELECT bound.profile_id, account.provider, account.external_id
             FROM player_wfc_profiles bound
             JOIN player_identities account ON account.player_id = bound.player_id
             WHERE bound.profile_id = ANY($1)
               AND (account.provider = 'discord' OR (account.provider = 'test' AND $2))",
            profile_ids,
            test,
        )
        .fetch_all(&self.pool)
        .await;
        let found = match found {
            Ok(found) => found,
            Err(error) => {
                warn!(target: "serverbrowser", %error, "database error: RANKED lists nobody");
                return RankedPlayers::default();
            }
        };
        let mut players = RankedPlayers::default();
        for row in found {
            if row.provider != "discord" || site(&row.external_id) == RankedProfile::Ready {
                players.ready.insert(row.profile_id);
            } else {
                players.without_site_profile.insert(row.profile_id);
            }
        }
        // A player with a test name besides Discord counts as one.
        players
            .without_site_profile
            .retain(|profile_id| !players.ready.contains(profile_id));
        players
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn profile(pool: &PgPool, user_id: i64, gsbrcd: &str) -> i32 {
        crate::accounts::log_in(pool, user_id).await.unwrap();
        crate::accounts::profile_login(pool, user_id, gsbrcd, Some("Mii"), "10.0.0.1")
            .await
            .unwrap()
            .profile_id
    }

    #[sqlx::test]
    async fn only_discord_players_profiles_count(pool: PgPool) {
        // Birnen signed in with Discord, Kiki with a test name, Sam with a
        // Mii alone; a retail Mii plays for nobody.
        let birnen = profile(&pool, 11, "R4QEaaaaaaa").await;
        let kiki = profile(&pool, 12, "R4QEbbbbbbb").await;
        let sam = profile(&pool, 13, "R4QEccccccc").await;
        let retail = profile(&pool, 14, "R4QEddddddd").await;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "INSERT INTO players (display_name) VALUES ('Birnen'), ('Kiki'), ('Sam');
             INSERT INTO player_identities (provider, external_id, player_id, username) VALUES
                 ('discord', 'd1', 1, 'birnen'), ('test', 'kiki', 2, 'Kiki'), ('wfc', '{sam}', 3, 'fc');
             INSERT INTO player_wfc_profiles (profile_id, player_id) VALUES
                 ({birnen}, 1), ({kiki}, 2), ({sam}, 3);"
        )))
        .execute(&pool)
        .await
        .unwrap();
        let all = [birnen, kiki, sam, retail];

        let ready = |profiles: &[i32]| RankedPlayers {
            ready: profiles.iter().copied().collect(),
            without_site_profile: HashSet::new(),
        };

        let gate = DiscordGate::new(pool.clone(), false);
        assert_eq!(gate.players(&all).await, ready(&[birnen]));
        // While test sign-in is on, test players count too.
        let gate = DiscordGate::new(pool, true);
        assert_eq!(gate.players(&all).await, ready(&[birnen, kiki]));
        // Birnen without a mariostrikers.gg profile, or before the site
        // answered: not listed, and the log says why.
        for site in [RankedProfile::Missing, RankedProfile::Unknown] {
            assert_eq!(
                gate.players_by(&all, |_| site).await,
                RankedPlayers {
                    ready: HashSet::from([kiki]),
                    without_site_profile: HashSet::from([birnen]),
                }
            );
        }
    }
}
