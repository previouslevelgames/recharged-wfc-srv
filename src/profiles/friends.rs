//! Friends (docs/profiles.md, "Friends"), kept on the server so they follow
//! the player to every computer. A friendship is two rows of `friends`, one
//! each way. A row alone is a friend request from its `player_id` to its
//! `friend_id`, waiting for an answer: the other accepts it by adding the
//! one who asked, or declines it by removing them; the one who asked takes it
//! back the same way. A request nobody answers ends after [`REQUEST_DAYS`].

use serde::Serialize;
use sqlx::PgPool;

use super::{
    blocks,
    players::{self, Listed},
};

/// Friends and requests sent a player keeps at most together; adding one
/// more is refused.
pub const MAX_FRIENDS: i64 = 200;

/// Requests a player has sent and waiting for an answer at most.
pub const MAX_REQUESTS: i64 = 30;

/// The days a request waits for its answer.
pub const REQUEST_DAYS: i32 = 30;

/// What [`befriend`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Befriended {
    /// Sent a request.
    Requested,
    /// Accepted theirs: the two are friends.
    Accepted,
    /// Nothing: friends already, or the request is sent already.
    Already,
    /// Nothing: [`MAX_FRIENDS`] already.
    ListFull,
    /// Nothing: [`MAX_REQUESTS`] already.
    TooManyRequests,
}

/// `player_id` befriends `friend_id`: accepts their request, or sends one.
pub async fn befriend(
    pool: &PgPool,
    player_id: i64,
    friend_id: i64,
) -> Result<Befriended, sqlx::Error> {
    let now = sqlx::query!(
        r#"SELECT EXISTS (SELECT 1 FROM friends WHERE player_id = $1 AND friend_id = $2) AS "keeps!",
                  EXISTS (SELECT 1 FROM friends WHERE player_id = $2 AND friend_id = $1) AS "asked!",
                  (SELECT count(*) FROM friends WHERE player_id = $1) AS "kept!",
                  (SELECT count(*) FROM friends mine
                   WHERE mine.player_id = $1
                     AND NOT EXISTS (SELECT 1 FROM friends back
                                     WHERE back.player_id = mine.friend_id AND back.friend_id = $1))
                      AS "sent!""#,
        player_id,
        friend_id,
    )
    .fetch_one(pool)
    .await?;
    if now.keeps {
        return Ok(Befriended::Already);
    }
    if now.kept >= MAX_FRIENDS {
        return Ok(Befriended::ListFull);
    }
    if !now.asked && now.sent >= MAX_REQUESTS {
        return Ok(Befriended::TooManyRequests);
    }
    let added = sqlx::query!(
        "INSERT INTO friends (player_id, friend_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        player_id,
        friend_id,
    )
    .execute(pool)
    .await?
    .rows_affected();
    Ok(match (added, now.asked) {
        (0, _) => Befriended::Already,
        (_, true) => Befriended::Accepted,
        (_, false) => Befriended::Requested,
    })
}

/// What [`unfriend`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// A friendship, for both.
    Friends,
    /// The request the player had sent.
    Withdrawn,
    /// The request the player had received.
    Declined,
    /// Nothing between the two.
    Nothing,
}

/// Ends whatever is between `player_id` and `friend_id`: their friendship,
/// or a request either way.
pub async fn unfriend(pool: &PgPool, player_id: i64, friend_id: i64) -> Result<Ended, sqlx::Error> {
    let removed = sqlx::query_scalar!(
        "DELETE FROM friends
         WHERE (player_id = $1 AND friend_id = $2) OR (player_id = $2 AND friend_id = $1)
         RETURNING player_id",
        player_id,
        friend_id,
    )
    .fetch_all(pool)
    .await?;
    Ok(match removed.as_slice() {
        [_, _] => Ended::Friends,
        [from] if *from == player_id => Ended::Withdrawn,
        [_] => Ended::Declined,
        _ => Ended::Nothing,
    })
}

/// Ends the requests that waited [`REQUEST_DAYS`]; how many.
pub async fn expire(pool: &PgPool) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query!(
        "DELETE FROM friends request
         WHERE request.added_at < now() - make_interval(days => $1)
           AND NOT EXISTS (SELECT 1 FROM friends back
                           WHERE back.player_id = request.friend_id
                             AND back.friend_id = request.player_id)",
        REQUEST_DAYS,
    )
    .execute(pool)
    .await?
    .rows_affected())
}

/// A player's friends and requests, as `GET /api/v1/players` has them.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Lists {
    /// Their friends: those with Recharged open by name, then the others, the
    /// last online first.
    pub friends: Vec<Listed>,
    /// The requests sent to them, the latest first.
    pub requests: Vec<Listed>,
    /// The requests they sent, the latest first.
    pub requests_sent: Vec<Listed>,
    /// The players they blocked, by name (docs/profiles.md, "Blocked
    /// players").
    pub blocked: Vec<Listed>,
}

/// `player_id`'s friends and requests, and the players they blocked, whose
/// requests stay unseen.
pub async fn lists(pool: &PgPool, player_id: i64) -> Result<Lists, sqlx::Error> {
    let friends = sqlx::query_scalar!(
        r#"SELECT friends.friend_id AS "friend_id!"
           FROM friends
           JOIN friends back
             ON back.player_id = friends.friend_id AND back.friend_id = friends.player_id
           JOIN players ON players.player_id = friends.friend_id
           WHERE friends.player_id = $1
           ORDER BY coalesce(players.heartbeat_at > now() - make_interval(secs => $2), false) DESC,
                    CASE WHEN players.heartbeat_at > now() - make_interval(secs => $2)
                         THEN lower(players.display_name) END,
                    players.heartbeat_at DESC NULLS LAST, friends.added_at DESC"#,
        player_id,
        f64::from(super::matches::HEARTBEAT_TIMEOUT_SECS),
    )
    .fetch_all(pool)
    .await?;
    let requests = sqlx::query_scalar!(
        r#"SELECT request.player_id AS "player_id!"
           FROM friends request
           WHERE request.friend_id = $1
             AND NOT EXISTS (SELECT 1 FROM friends back
                             WHERE back.player_id = $1 AND back.friend_id = request.player_id)
             AND NOT EXISTS (SELECT 1 FROM blocks
                             WHERE blocks.player_id = $1 AND blocks.blocked_id = request.player_id)
           ORDER BY request.added_at DESC"#,
        player_id,
    )
    .fetch_all(pool)
    .await?;
    let requests_sent = sqlx::query_scalar!(
        r#"SELECT request.friend_id AS "friend_id!"
           FROM friends request
           WHERE request.player_id = $1
             AND NOT EXISTS (SELECT 1 FROM friends back
                             WHERE back.player_id = request.friend_id AND back.friend_id = $1)
           ORDER BY request.added_at DESC"#,
        player_id,
    )
    .fetch_all(pool)
    .await?;
    Ok(Lists {
        friends: players::listed(pool, player_id, &friends).await?,
        requests: players::listed(pool, player_id, &requests).await?,
        requests_sent: players::listed(pool, player_id, &requests_sent).await?,
        blocked: blocks::list(pool, player_id).await?,
    })
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::{Befriended, Ended, befriend, expire, lists, unfriend};

    async fn players(pool: &PgPool) {
        sqlx::query("INSERT INTO players (display_name) VALUES ('A'), ('B'), ('C'), ('D')")
            .execute(pool)
            .await
            .unwrap();
    }

    fn ids(listed: &[super::Listed]) -> Vec<i64> {
        listed.iter().map(|entry| entry.player.id).collect()
    }

    /// The migration that made the table keeps the players of the sets so
    /// far: the challenger keeps the challenged, who keeps the challenger
    /// only after accepting.
    #[sqlx::test(migrations = false)]
    async fn earlier_sets_make_friends(pool: PgPool) {
        let migrator = sqlx::migrate!();
        migrator.run_to(20261029100000, &pool).await.unwrap();
        players(&pool).await;
        sqlx::query(
            "INSERT INTO matches (kind, state, home, away, rule_set, rules, rules_hash) VALUES
                 ('test', 'finished', 1, 2, 'x', '{}', 'h'),
                 ('test', 'declined', 1, 3, 'x', '{}', 'h'),
                 ('test', 'challenged', 4, 1, 'x', '{}', 'h'),
                 ('test', 'finished', 2, 1, 'x', '{}', 'h')",
        )
        .execute(&pool)
        .await
        .unwrap();
        migrator.run(&pool).await.unwrap();
        let pairs: Vec<(i64, i64)> =
            sqlx::query_as("SELECT player_id, friend_id FROM friends ORDER BY 1, 2")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(pairs, [(1, 2), (1, 3), (2, 1), (4, 1)]);
    }

    /// The friends kept one way when requests came in became requests that
    /// wait their 30 days from then; friends both ways stay friends.
    #[sqlx::test(migrations = false)]
    async fn one_way_friends_became_requests(pool: PgPool) {
        let migrator = sqlx::migrate!();
        migrator.run_to(20261201130000, &pool).await.unwrap();
        players(&pool).await;
        sqlx::query(
            "INSERT INTO friends (player_id, friend_id, added_at) VALUES
                 (1, 2, now() - interval '90 days'), (2, 1, now() - interval '90 days'),
                 (3, 1, now() - interval '90 days')",
        )
        .execute(&pool)
        .await
        .unwrap();
        migrator.run(&pool).await.unwrap();
        assert_eq!(expire(&pool).await.unwrap(), 0);
        let a = lists(&pool, 1).await.unwrap();
        assert_eq!(ids(&a.friends), [2]);
        assert_eq!(ids(&a.requests), [3]);
    }

    /// A request waits for its answer: accepting makes friends of both,
    /// removing ends it for both.
    #[sqlx::test]
    async fn requests_are_answered(pool: PgPool) {
        players(&pool).await;
        assert_eq!(befriend(&pool, 1, 2).await.unwrap(), Befriended::Requested);
        assert_eq!(befriend(&pool, 1, 2).await.unwrap(), Befriended::Already);
        let (a, b) = (
            lists(&pool, 1).await.unwrap(),
            lists(&pool, 2).await.unwrap(),
        );
        assert!(a.friends.is_empty() && a.requests.is_empty());
        assert_eq!(ids(&a.requests_sent), [2]);
        assert_eq!(a.requests_sent[0].request, Some("sent"));
        assert_eq!(ids(&b.requests), [1]);
        assert_eq!(b.requests[0].request, Some("received"));
        assert!(
            b.requests[0].do_not_disturb,
            "no challenges before the answer"
        );

        // B accepts: friends both ways.
        assert_eq!(befriend(&pool, 2, 1).await.unwrap(), Befriended::Accepted);
        let (a, b) = (
            lists(&pool, 1).await.unwrap(),
            lists(&pool, 2).await.unwrap(),
        );
        assert_eq!(ids(&a.friends), [2]);
        assert_eq!(ids(&b.friends), [1]);
        assert!(a.requests_sent.is_empty() && b.requests.is_empty());
        assert!(a.friends[0].friend && a.friends[0].chat && !a.friends[0].do_not_disturb);
        assert_eq!(a.friends[0].request, None);

        // Removing a friend ends it for both.
        assert_eq!(unfriend(&pool, 2, 1).await.unwrap(), Ended::Friends);
        assert!(lists(&pool, 1).await.unwrap().friends.is_empty());
        assert_eq!(unfriend(&pool, 2, 1).await.unwrap(), Ended::Nothing);

        // Declined, withdrawn.
        befriend(&pool, 3, 4).await.unwrap();
        assert_eq!(unfriend(&pool, 4, 3).await.unwrap(), Ended::Declined);
        befriend(&pool, 3, 4).await.unwrap();
        assert_eq!(unfriend(&pool, 3, 4).await.unwrap(), Ended::Withdrawn);
        assert!(lists(&pool, 4).await.unwrap().requests.is_empty());
    }

    /// A request ends after 30 days without an answer; a friendship stays.
    #[sqlx::test]
    async fn requests_expire(pool: PgPool) {
        players(&pool).await;
        befriend(&pool, 1, 2).await.unwrap();
        befriend(&pool, 2, 1).await.unwrap();
        befriend(&pool, 3, 1).await.unwrap();
        befriend(&pool, 4, 1).await.unwrap();
        sqlx::query(
            "UPDATE friends SET added_at = now() - interval '31 days' WHERE player_id <> 4",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(expire(&pool).await.unwrap(), 1);
        let a = lists(&pool, 1).await.unwrap();
        assert_eq!(ids(&a.friends), [2]);
        assert_eq!(ids(&a.requests), [4]);
    }

    /// At most 30 requests wait at once; accepting one isn't one.
    #[sqlx::test]
    async fn requests_are_limited(pool: PgPool) {
        sqlx::query(
            "INSERT INTO players (display_name) SELECT 'P' || n FROM generate_series(1, 33) n",
        )
        .execute(&pool)
        .await
        .unwrap();
        befriend(&pool, 33, 1).await.unwrap();
        for friend in 2..=31 {
            assert_eq!(
                befriend(&pool, 1, friend).await.unwrap(),
                Befriended::Requested
            );
        }
        assert_eq!(
            befriend(&pool, 1, 32).await.unwrap(),
            Befriended::TooManyRequests
        );
        assert_eq!(befriend(&pool, 1, 33).await.unwrap(), Befriended::Accepted);
    }
}
