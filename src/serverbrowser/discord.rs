//! RANKED with Discord players only (docs/profiles.md, "RANKED needs
//! Discord"): a ranked search by a game in no match lists only the games of
//! players who signed in with Discord, and a game whose player has no
//! Discord finds nobody. A test player counts while test sign-in is on.
//! Games kept for a match meet as before, whoever their players are.

use std::collections::HashSet;

use sqlx::PgPool;
use tracing::warn;

use crate::switches;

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
    /// (or a test player, while test sign-in is on); none when the
    /// database fails, so that nobody is listed by mistake.
    pub async fn players(&self, profile_ids: &[i32]) -> HashSet<i32> {
        let test = switches::enabled(&self.pool, switches::TEST_SIGN_IN, self.test_sign_in)
            .await
            .unwrap_or(false);
        sqlx::query_scalar!(
            "SELECT bound.profile_id
             FROM player_wfc_profiles bound
             WHERE bound.profile_id = ANY($1)
               AND EXISTS (SELECT 1 FROM player_identities account
                           WHERE account.player_id = bound.player_id
                             AND (account.provider = 'discord' OR (account.provider = 'test' AND $2)))",
            profile_ids,
            test,
        )
        .fetch_all(&self.pool)
        .await
        .map(|found| found.into_iter().collect())
        .unwrap_or_else(|error| {
            warn!(target: "serverbrowser", %error, "database error: RANKED lists nobody");
            HashSet::new()
        })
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

        let gate = DiscordGate::new(pool.clone(), false);
        assert_eq!(gate.players(&all).await, HashSet::from([birnen]));
        // While test sign-in is on, test players count too.
        let gate = DiscordGate::new(pool, true);
        assert_eq!(gate.players(&all).await, HashSet::from([birnen, kiki]));
    }
}
