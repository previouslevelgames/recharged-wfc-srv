//! Blocked players (docs/profiles.md, "Blocked players"): a player takes no
//! friend requests, party invites or challenges from those they blocked.
//! Each keeps their own list; nobody is told that they are on one.

use sqlx::PgPool;

use super::players::{self, Listed};

/// Players a player blocks at most; one more is refused.
pub const MAX_BLOCKED: i64 = 200;

/// What [`block`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocked {
    Added,
    /// Nothing: blocked already.
    Already,
    /// Nothing: [`MAX_BLOCKED`] already.
    ListFull,
}

/// `player_id` blocks `other`, which ends what is between the two: their
/// friendship or friend requests, and the Mii friends of `player_id` that are
/// `other`'s.
pub async fn block(pool: &PgPool, player_id: i64, other: i64) -> Result<Blocked, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let now = sqlx::query!(
        r#"SELECT EXISTS (SELECT 1 FROM blocks WHERE player_id = $1 AND blocked_id = $2) AS "blocked!",
                  (SELECT count(*) FROM blocks WHERE player_id = $1) AS "kept!""#,
        player_id,
        other,
    )
    .fetch_one(&mut *transaction)
    .await?;
    if now.blocked {
        return Ok(Blocked::Already);
    }
    if now.kept >= MAX_BLOCKED {
        return Ok(Blocked::ListFull);
    }
    sqlx::query!(
        "INSERT INTO blocks (player_id, blocked_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        player_id,
        other,
    )
    .execute(&mut *transaction)
    .await?;
    sqlx::query!(
        "DELETE FROM friends
         WHERE (player_id = $1 AND friend_id = $2) OR (player_id = $2 AND friend_id = $1)",
        player_id,
        other,
    )
    .execute(&mut *transaction)
    .await?;
    sqlx::query!(
        "DELETE FROM friend_profiles USING player_wfc_profiles
         WHERE friend_profiles.player_id = $1
           AND player_wfc_profiles.profile_id = friend_profiles.profile_id
           AND player_wfc_profiles.player_id = $2",
        player_id,
        other,
    )
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(Blocked::Added)
}

/// `player_id` no longer blocks `other`; whether they did. What the block
/// ended stays ended.
pub async fn unblock(pool: &PgPool, player_id: i64, other: i64) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query!(
        "DELETE FROM blocks WHERE player_id = $1 AND blocked_id = $2",
        player_id,
        other,
    )
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

/// Whether `player_id` blocked `other`.
pub async fn blocks(pool: &PgPool, player_id: i64, other: i64) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM blocks WHERE player_id = $1 AND blocked_id = $2) AS "blocks!""#,
        player_id,
        other,
    )
    .fetch_one(pool)
    .await
}

/// The players `player_id` blocked, by name.
pub async fn list(pool: &PgPool, player_id: i64) -> Result<Vec<Listed>, sqlx::Error> {
    let ids = sqlx::query_scalar!(
        "SELECT blocks.blocked_id FROM blocks
         JOIN players ON players.player_id = blocks.blocked_id
         WHERE blocks.player_id = $1
         ORDER BY lower(players.display_name), players.player_id",
        player_id,
    )
    .fetch_all(pool)
    .await?;
    players::listed(pool, player_id, &ids).await
}

/// The challenges between the two that wait for their answer, and whether
/// `player_id` is the one challenged.
pub async fn challenges(
    pool: &PgPool,
    player_id: i64,
    other: i64,
) -> Result<Vec<(i64, bool)>, sqlx::Error> {
    Ok(sqlx::query!(
        "SELECT match_id, away FROM matches
         WHERE state = 'challenged' AND NOT coop
           AND (home = $1 AND away = $2 OR home = $2 AND away = $1)",
        player_id,
        other,
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| (row.match_id, row.away == player_id))
    .collect())
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::super::friends::{self, Befriended};
    use super::{Blocked, MAX_BLOCKED, block, blocks, list, unblock};

    async fn players(pool: &PgPool, names: &[&str]) {
        for name in names {
            sqlx::query("INSERT INTO players (display_name) VALUES ($1)")
                .bind(name)
                .execute(pool)
                .await
                .unwrap();
        }
    }

    /// A block ends what is between the two and lists the player; undone, they
    /// are strangers.
    #[sqlx::test]
    async fn a_block_ends_the_friendship(pool: PgPool) {
        players(&pool, &["Mario", "Wario", "Bowser"]).await;
        for (from, to) in [(1, 2), (2, 1), (3, 1)] {
            friends::befriend(&pool, from, to).await.unwrap();
        }
        assert_eq!(block(&pool, 1, 2).await.unwrap(), Blocked::Added);
        assert_eq!(block(&pool, 1, 2).await.unwrap(), Blocked::Already);
        assert_eq!(block(&pool, 1, 3).await.unwrap(), Blocked::Added);
        assert!(blocks(&pool, 1, 2).await.unwrap());
        assert!(!blocks(&pool, 2, 1).await.unwrap());
        let mario = friends::lists(&pool, 1).await.unwrap();
        assert!(mario.friends.is_empty() && mario.requests.is_empty());
        let blocked: Vec<_> = list(&pool, 1)
            .await
            .unwrap()
            .into_iter()
            .map(|entry| (entry.player.name, entry.blocked, entry.do_not_disturb))
            .collect();
        assert_eq!(
            blocked,
            [("Bowser".into(), true, true), ("Wario".into(), true, true)]
        );
        // Wario isn't told, and has no list.
        let wario = friends::lists(&pool, 2).await.unwrap();
        assert!(wario.friends.is_empty() && wario.blocked.is_empty());

        assert!(unblock(&pool, 1, 2).await.unwrap());
        assert!(!unblock(&pool, 1, 2).await.unwrap());
        assert_eq!(friends::lists(&pool, 1).await.unwrap().blocked.len(), 1);
        assert!(friends::lists(&pool, 1).await.unwrap().friends.is_empty());
    }

    /// A blocked player's friend request waits unseen: it shows once they are
    /// blocked no longer.
    #[sqlx::test]
    async fn a_blocked_players_request_stays_unseen(pool: PgPool) {
        players(&pool, &["Mario", "Wario"]).await;
        block(&pool, 1, 2).await.unwrap();
        assert_eq!(
            friends::befriend(&pool, 2, 1).await.unwrap(),
            Befriended::Requested
        );
        let mario = friends::lists(&pool, 1).await.unwrap();
        assert!(mario.requests.is_empty());
        assert_eq!(mario.blocked[0].request, None);
        let wario = friends::lists(&pool, 2).await.unwrap();
        assert_eq!(wario.requests_sent[0].request, Some("sent"));
        assert!(wario.requests_sent[0].do_not_disturb && !wario.requests_sent[0].blocked);

        unblock(&pool, 1, 2).await.unwrap();
        let mario = friends::lists(&pool, 1).await.unwrap();
        assert_eq!(mario.requests[0].request, Some("received"));
    }

    /// The list ends at [`MAX_BLOCKED`].
    #[sqlx::test]
    async fn the_list_has_an_end(pool: PgPool) {
        sqlx::query(
            "INSERT INTO players (display_name) SELECT 'P' || n FROM generate_series(1, 203) n",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO blocks (player_id, blocked_id) SELECT 1, n FROM generate_series(2, $1) n",
        )
        .bind(MAX_BLOCKED)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(block(&pool, 1, 202).await.unwrap(), Blocked::Added);
        assert_eq!(block(&pool, 1, 203).await.unwrap(), Blocked::ListFull);
        assert_eq!(block(&pool, 1, 202).await.unwrap(), Blocked::Already);
        assert!(!blocks(&pool, 1, 203).await.unwrap());
    }
}
