//! RANKED by skill (docs/profiles.md, "RANKED by skill"): a ranked search by
//! a game in no match lists only the games whose player's ELO on
//! mariostrikers.gg is near its own player's, within a window that widens
//! the longer either of the two has searched, until anybody is listed. The
//! ELO is the one the server knows, also of a player who hides their
//! statistics there ([`mariostrikers::elo`]). A game whose player's ELO the
//! server doesn't know (no key, the site not answered yet) meets anybody.
//! Off until an owner switches it on on the dashboard's Settings page.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use sqlx::PgPool;
use tracing::warn;

use crate::{profiles::mariostrikers, switches};

/// The ELO apart two players meet at first.
pub const FIRST_WINDOW: i64 = 100;
/// The window widens by [`FIRST_WINDOW`] each time a search has gone on this
/// long more…
pub const WIDENS_EVERY: Duration = Duration::from_secs(15);
/// …and from this long on, it lists anybody.
pub const OPEN_AFTER: Duration = Duration::from_secs(60);
/// A search not heard from for this long is over: the next starts anew.
const SEARCH_GONE: Duration = Duration::from_secs(20);

/// How far apart in ELO a search that went on for `searched` lists games;
/// none: any.
pub fn window(searched: Duration) -> Option<i64> {
    if searched >= OPEN_AFTER {
        return None;
    }
    let steps = (searched.as_secs() / WIDENS_EVERY.as_secs()) as i64;
    Some(FIRST_WINDOW * (steps + 1))
}

/// What a ranked search by `searcher` knows of skill: each profile's
/// player's ELO (those without one aren't in it), and the window of each
/// profile's own search.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Skills {
    pub searcher: i32,
    pub elos: HashMap<i32, i64>,
    pub windows: HashMap<i32, Option<i64>>,
}

impl Skills {
    /// Why the search leaves out the game of `profile`, by skill: the two
    /// ELOs, and the wider of the two windows, which they are further apart
    /// than. None when they meet.
    pub fn apart(&self, profile: i32) -> Option<(i64, i64, i64)> {
        let (&mine, &theirs) = (self.elos.get(&self.searcher)?, self.elos.get(&profile)?);
        let window = |profile_id| {
            self.windows
                .get(&profile_id)
                .copied()
                .unwrap_or(Some(FIRST_WINDOW))
        };
        let wider = window(self.searcher)?.max(window(profile)?);
        ((mine - theirs).abs() > wider).then_some((mine, theirs, wider))
    }
}

/// The ELOs and the searches' times, for ranked searches.
pub struct SkillGate {
    pool: PgPool,
    searches: Searches,
}

impl SkillGate {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            searches: Searches::default(),
        }
    }

    /// For a ranked search by `searcher` among the games of `profiles`
    /// (searching too): their ELOs and windows. None unless an owner has it
    /// switched on, or when the database fails (the search then lists as
    /// without it).
    pub async fn skills(&self, searcher: i32, profiles: &[i32]) -> Option<Skills> {
        match switches::enabled(&self.pool, switches::RANKED_BY_SKILL, false).await {
            Ok(true) => {}
            Ok(false) => return None,
            Err(error) => {
                warn!(target: "serverbrowser", %error, "database error: RANKED lists by no skill");
                return None;
            }
        }
        let elos = match self.elos_by(searcher, profiles, mariostrikers::elo).await {
            Ok(elos) => elos,
            Err(error) => {
                warn!(target: "serverbrowser", %error, "database error: RANKED lists by no skill");
                return None;
            }
        };
        Some(Skills {
            searcher,
            elos,
            windows: self.searches.windows(searcher, profiles, Instant::now()),
        })
    }

    /// The ELO of the player of `searcher` and of each of `profiles` who has
    /// one, from the Discord account they signed in with and `elo`.
    async fn elos_by(
        &self,
        searcher: i32,
        profiles: &[i32],
        elo: impl Fn(&str) -> Option<i64>,
    ) -> Result<HashMap<i32, i64>, sqlx::Error> {
        let profile_ids: Vec<i32> = profiles.iter().copied().chain([searcher]).collect();
        let found = sqlx::query!(
            "SELECT bound.profile_id, account.external_id
             FROM player_wfc_profiles bound
             JOIN player_identities account
               ON account.player_id = bound.player_id AND account.provider = 'discord'
             WHERE bound.profile_id = ANY($1)",
            &profile_ids,
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(found
            .into_iter()
            .filter_map(|row| Some((row.profile_id, elo(&row.external_id)?)))
            .collect())
    }
}

/// When each profile's ranked search began, and when it was last heard
/// from.
#[derive(Default)]
struct Searches(Mutex<HashMap<i32, (Instant, Instant)>>);

impl Searches {
    /// `searcher` searches at `now`: the window of each of `profiles` by how
    /// long its own search has gone on (one not heard from yet has the
    /// first).
    fn windows(&self, searcher: i32, profiles: &[i32], now: Instant) -> HashMap<i32, Option<i64>> {
        let mut searches = self.0.lock().unwrap();
        searches.retain(|_, (_, seen)| now.duration_since(*seen) < SEARCH_GONE);
        searches
            .entry(searcher)
            .and_modify(|(_, seen)| *seen = now)
            .or_insert((now, now));
        profiles
            .iter()
            .chain([&searcher])
            .map(|&profile_id| {
                let searched = searches
                    .get(&profile_id)
                    .map_or(Duration::ZERO, |(since, _)| now.duration_since(*since));
                (profile_id, window(searched))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_widens_then_opens() {
        let at = |seconds| window(Duration::from_secs(seconds));
        assert_eq!(
            [at(0), at(14), at(15), at(30), at(45), at(59), at(60)],
            [
                Some(100),
                Some(100),
                Some(200),
                Some(300),
                Some(400),
                Some(400),
                None
            ]
        );
    }

    #[test]
    fn two_games_meet_within_the_wider_of_their_windows() {
        let skills = |searcher, windows: &[(i32, Option<i64>)]| Skills {
            searcher,
            elos: HashMap::from([(1, 1000), (2, 1150), (3, 1450), (4, 1080)]),
            windows: windows.iter().copied().collect(),
        };
        let one = skills(1, &[(1, Some(100)), (2, Some(200)), (3, None)]);
        // 150 apart: within 2's window.
        assert_eq!(one.apart(2), None);
        // 450 apart: 3 has searched long enough to meet anybody.
        assert_eq!(one.apart(3), None);
        // 4 hasn't searched yet: the first window, 80 apart.
        assert_eq!(one.apart(4), None);
        // 70 apart, within the first window: 2 is listed; 3 is 370 apart,
        // beyond 3's own wider window.
        let four = skills(4, &[(4, Some(100)), (3, Some(300))]);
        assert_eq!(four.apart(2), None);
        assert_eq!(four.apart(3), Some((1080, 1450, 300)));
        let closed = skills(1, &[(1, Some(100)), (2, Some(100))]);
        assert_eq!(closed.apart(2), Some((1000, 1150, 100)));
        // Without an ELO, a game meets anybody, and its search lists anybody.
        assert_eq!(closed.apart(5), None);
        assert_eq!(skills(5, &[]).apart(3), None);
    }

    #[test]
    fn a_search_widens_while_it_goes_on_and_starts_anew_after_a_pause() {
        let gate = Searches::default();
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        assert_eq!(
            gate.windows(1, &[2], at(0)),
            HashMap::from([(1, Some(100)), (2, Some(100))])
        );
        assert_eq!(gate.windows(2, &[1], at(10))[&1], Some(100));
        assert_eq!(
            gate.windows(1, &[2], at(16)),
            HashMap::from([(1, Some(200)), (2, Some(100))])
        );
        for seconds in [31, 46] {
            gate.windows(1, &[], at(seconds));
        }
        assert_eq!(gate.windows(1, &[], at(61))[&1], None);
        // Quiet for longer than a search's pause: a new search.
        assert_eq!(gate.windows(1, &[], at(90))[&1], Some(100));
    }

    async fn profile(pool: &PgPool, user_id: i64, gsbrcd: &str) -> i32 {
        crate::accounts::log_in(pool, user_id).await.unwrap();
        crate::accounts::profile_login(pool, user_id, gsbrcd, Some("Mii"), "10.0.0.1")
            .await
            .unwrap()
            .profile_id
    }

    #[sqlx::test]
    async fn only_discord_players_with_an_elo_have_one(pool: PgPool) {
        let birnen = profile(&pool, 11, "R4QEaaaaaaa").await;
        let kiki = profile(&pool, 12, "R4QEbbbbbbb").await;
        let sam = profile(&pool, 13, "R4QEccccccc").await;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "INSERT INTO players (display_name) VALUES ('Birnen'), ('Kiki'), ('Sam');
             INSERT INTO player_identities (provider, external_id, player_id, username) VALUES
                 ('discord', 'd1', 1, 'birnen'), ('discord', 'd2', 2, 'kiki'),
                 ('test', 'sam', 3, 'Sam');
             INSERT INTO player_wfc_profiles (profile_id, player_id) VALUES
                 ({birnen}, 1), ({kiki}, 2), ({sam}, 3);"
        )))
        .execute(&pool)
        .await
        .unwrap();
        let gate = SkillGate::new(pool);
        // The site gave no ELO for Kiki yet; Sam has no Discord. The
        // searcher's own is there too: its window is measured from it.
        let elos = gate
            .elos_by(birnen, &[kiki, sam], |discord_id| {
                (discord_id == "d1").then_some(1234)
            })
            .await
            .unwrap();
        assert_eq!(elos, HashMap::from([(birnen, 1234)]));
    }
}
