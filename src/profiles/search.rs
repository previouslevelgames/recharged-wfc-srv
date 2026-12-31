//! Searches for a random opponent (docs/profiles.md, "Random opponents"). The
//! searcher chooses the rules; the server sends them as a random challenge to
//! a player who is open to challenges or searching too (the one who searched
//! first decides), has Recharged open and has no set to play, whichever
//! version of the game they play. A decline, or [`RANDOM_ANSWER_SECS`]
//! without an answer, and it asks another player, until the search stops or
//! a challenge is accepted. It pairs only players of one shape
//! (docs/profiles.md, "Parties"): nobody in a party of two, and a player
//! with a local player 2 only with another one. Nor does it pair players
//! whose games can't meet (docs/profiles.md, "Versions").

use serde::Serialize;
use sqlx::PgPool;

use super::{
    matches::{self, HEARTBEAT_TIMEOUT_SECS},
    rules::{RuleSet, Rules},
    versions::Versions,
};

/// Who plays in a party (docs/profiles.md, "Parties"), as the parties have it
/// when the searches pair players.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shapes {
    /// The players in a party of two, who play no one-on-one sets.
    pub paired: Vec<i64>,
    /// The players with a local player 2, who play only another one.
    pub guests: Vec<i64>,
}

/// A search as its player sees it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Search {
    /// The rules' name (the preset the searcher started from).
    pub rule_set: String,
    pub rules: Rules,
    /// When it started (unix seconds).
    pub since: i64,
    /// How many players it asked so far.
    pub asked: i64,
}

/// `player_id`, playing `game` (the first four characters of its id, R4QE),
/// searches by `rule_set` for an opponent, starting over if they searched
/// already. The search asks its first player at once when it can.
/// `busy`: the WFC profiles in the game's own online matchmaking or match
/// now (GPCM's DWC status), whose players are not asked; `shapes`: who plays
/// in a party; `versions`: whose games can meet.
pub async fn start(
    pool: &PgPool,
    player_id: i64,
    rule_set: &RuleSet,
    game: &str,
    busy: &[i32],
    shapes: &Shapes,
    versions: &Versions,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "INSERT INTO searches (player_id, rule_set, rules, rules_hash, game)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (player_id) DO UPDATE
         SET rule_set = EXCLUDED.rule_set, rules = EXCLUDED.rules, rules_hash = EXCLUDED.rules_hash,
             game = EXCLUDED.game, asked = '{}', match_id = NULL, started_at = now()",
        player_id,
        rule_set.name,
        rule_set.rules.to_json(),
        rule_set.hash,
        game,
    )
    .execute(pool)
    .await?;
    advance(pool, busy, shapes, versions).await?;
    Ok(())
}

/// The search ends; its challenge still waiting for an answer is withdrawn
/// (`cancelled`). Returns that challenge.
pub async fn stop(pool: &PgPool, player_id: i64) -> Result<Option<i64>, sqlx::Error> {
    let waiting = sqlx::query_scalar!(
        "DELETE FROM searches WHERE player_id = $1 RETURNING match_id",
        player_id,
    )
    .fetch_optional(pool)
    .await?
    .flatten();
    let Some(match_id) = waiting else {
        return Ok(None);
    };
    let cancelled = sqlx::query!(
        "UPDATE matches SET state = 'cancelled', updated_at = now()
         WHERE match_id = $1 AND state = 'challenged' AND random",
        match_id,
    )
    .execute(pool)
    .await?
    .rows_affected();
    Ok((cancelled == 1).then_some(match_id))
}

/// `player_id`'s search, if they search.
pub async fn get(pool: &PgPool, player_id: i64) -> Result<Option<Search>, sqlx::Error> {
    let row = sqlx::query!(
        r#"SELECT rule_set, rules, extract(epoch FROM started_at)::BIGINT AS "since!",
                  cardinality(asked)::BIGINT AS "asked!"
           FROM searches WHERE player_id = $1"#,
        player_id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|row| {
        Some(Search {
            rule_set: row.rule_set,
            rules: Rules::from_json(&row.rules).ok()?,
            since: row.since,
            asked: row.asked,
        })
    }))
}

/// Moves the searches on: one whose challenge was accepted found its
/// opponent and ends; a player who closed Recharged stops searching; the
/// others without a challenge waiting ask another player (oldest search
/// first). Returns the challenges sent.
/// Nobody the searcher blocked is asked, nor anybody who blocked them.
/// Nobody busy is asked: in a match or a set, or with a WFC profile in
/// `busy` (the game's own online matchmaking or match). Of `shapes`, nobody
/// in a party of two searches or is asked, and a player with a local player
/// 2 asks only another one, as one without asks only one without. By
/// `versions`, nobody is asked whose game the searcher's can't meet.
pub async fn advance(
    pool: &PgPool,
    busy: &[i32],
    shapes: &Shapes,
    versions: &Versions,
) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query!(
        "DELETE FROM searches USING matches
         WHERE searches.match_id = matches.match_id AND matches.state NOT IN ('challenged', 'declined',
               'cancelled', 'expired')",
    )
    .execute(pool)
    .await?;
    sqlx::query!(
        "DELETE FROM searches USING players
         WHERE searches.player_id = players.player_id
           AND coalesce(players.heartbeat_at, searches.started_at) < now() - make_interval(secs => $1)",
        f64::from(HEARTBEAT_TIMEOUT_SECS),
    )
    .execute(pool)
    .await?;
    let waiting = sqlx::query!(
        "SELECT player_id, rule_set, rules, rules_hash, asked FROM searches
         WHERE match_id IS NULL
            OR NOT EXISTS (SELECT 1 FROM matches
                           WHERE matches.match_id = searches.match_id AND matches.state = 'challenged')
         ORDER BY started_at",
    )
    .fetch_all(pool)
    .await?;
    let mut sent = Vec::new();
    for search in waiting {
        // A party of two plays no one-on-one set: its search waits (it
        // stopped when the party formed).
        if shapes.paired.contains(&search.player_id) {
            continue;
        }
        let Ok(rules) = Rules::from_json(&search.rules) else {
            continue;
        };
        let guest = shapes.guests.contains(&search.player_id);
        let mut others = versions.apart_from(search.player_id);
        others.extend_from_slice(&search.asked);
        // Someone free, open to challenges or searching, of any version of
        // the game: Recharged plays a match between two by the European one's
        // rules.
        let opponent = sqlx::query_scalar!(
            "SELECT players.player_id FROM players
             WHERE players.player_id <> $1 AND NOT (players.player_id = ANY($2))
               AND players.heartbeat_at > now() - make_interval(secs => $3)
               AND coalesce(players.activity, '') <> 'match'
               AND (players.available
                    OR EXISTS (SELECT 1 FROM searches WHERE searches.player_id = players.player_id))
               AND NOT EXISTS (SELECT 1 FROM matches
                               WHERE matches.state IN ('challenged', 'accepted')
                                 AND players.player_id IN (matches.home, matches.away,
                                                           matches.home_partner, matches.away_partner))
               AND NOT EXISTS (SELECT 1 FROM player_wfc_profiles
                               WHERE player_wfc_profiles.player_id = players.player_id
                                 AND player_wfc_profiles.profile_id = ANY($4))
               -- Neither blocked the other.
               AND NOT EXISTS (SELECT 1 FROM blocks
                               WHERE (blocks.player_id = $1 AND blocks.blocked_id = players.player_id)
                                  OR (blocks.player_id = players.player_id AND blocks.blocked_id = $1))
               -- Of the searcher's shape.
               AND NOT (players.player_id = ANY($5))
               AND (players.player_id = ANY($6)) = $7
             ORDER BY random() LIMIT 1",
            search.player_id,
            &others,
            f64::from(HEARTBEAT_TIMEOUT_SECS),
            busy,
            &shapes.paired,
            &shapes.guests,
            guest,
        )
        .fetch_optional(pool)
        .await?;
        let Some(opponent) = opponent else {
            continue;
        };
        let rule_set = RuleSet {
            id: 0,
            name: search.rule_set,
            rules,
            hash: search.rules_hash,
            official: false,
        };
        // The searcher has a set to play now (they accepted another
        // challenge, or a search that started earlier asked them): busy.
        if let Ok(found) =
            matches::challenge(pool, search.player_id, opponent, &rule_set, None, true).await?
        {
            sqlx::query!(
                "UPDATE searches SET match_id = $2, asked = array_append(asked, $3)
                 WHERE player_id = $1",
                search.player_id,
                found.id,
                opponent,
            )
            .execute(pool)
            .await?;
            tracing::info!(target: "profiles", match_id = found.id, home = search.player_id, away = opponent, "random challenge");
            sent.push(found.id);
        }
    }
    Ok(sent)
}
