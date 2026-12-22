//! The RANKED queue (docs/profiles.md, "RANKED queue"). A player who wants a
//! RANKED match joins it and goes on doing something else: a match against
//! the computer, a Strikers 101 lesson, the menus, or only the launcher. The
//! server puts the two who waited longest together in an offer, and both
//! have [`OFFER_SECS`] to accept. Whoever took a notice that someone waits has
//! said yes with that: only the one who waited is asked. Then their games go
//! to RANKED by themselves, and the server browser lists each only the other
//! ([`Pairings::ranked_ready`]). Their match is rated like any RANKED match.
//!
//! When the opponent of an offer declines, doesn't answer, closes Recharged
//! or never reaches the search, the other player goes back to the queue,
//! keeping their place, and is told (`notice`) until they say whether they
//! stay: their game or launcher asks them, and joins again if they do. Whoever
//! didn't answer leaves the queue, as whoever declined does. The games that
//! met say when their match falls through before it starts ([`failed`]): the
//! connection turned down, or lost.
//!
//! Each stay in the queue is kept with how it ended, and each offer with how
//! it ended, for the reports on how players find matches.

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::info;

/// For the dashboard's view of the queue (src/admin/queue.rs).
pub(crate) use super::matches::HEARTBEAT_TIMEOUT_SECS;
use crate::pairing::Pairings;

/// How long both players have to accept an offer.
pub const OFFER_SECS: i64 = 30;
/// How long two games that accepted have to meet in RANKED: one may have to
/// start from the launcher, then log in to WFC. Once they met, choosing their
/// teams takes as long as it takes ([`Pairings::ranked_met`]).
pub const GOING_SECS: i64 = 150;
/// After an offer that failed, its two players are not put together again
/// for this long.
pub const AVOID_SECS: i64 = 300;
/// How long the end of a stay in the queue is still told.
pub const ENDED_TOLD_SECS: i64 = 60;

/// The advisory lock that keeps two sweeps from pairing the same players.
const ADVANCE_LOCK: i64 = 0x5241_4e4b_4544_5155; // "RANKEDQU"

/// The Discord account of `player_id`, if they signed in with one.
pub async fn discord_id(pool: &PgPool, player_id: i64) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT external_id FROM player_identities WHERE player_id = $1 AND provider = 'discord'",
        player_id,
    )
    .fetch_optional(pool)
    .await
}

/// Where a player joins from.
pub fn via_known(via: &str) -> bool {
    matches!(via, "game" | "launcher" | "notice")
}

/// A player's place in the queue, as they see it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Entry {
    /// When they joined (unix seconds).
    pub since: i64,
    pub via: String,
    /// `waiting`, `offered` (an opponent found: accept?) or `going` (both
    /// accepted: the games are on their way to RANKED).
    pub state: &'static str,
    /// The offer, while there is one.
    pub offer: Option<Offer>,
    /// What the player is asked about, whether they stay in the queue, until
    /// they join again, leave or have the next offer: `already_gone` (they took
    /// a notice that someone waits, who had left or found another match by
    /// then), `opponent_gone` (the opponent of the last offer declined, didn't
    /// answer, left, never reached the search or turned the connection down),
    /// `turned_down` (this player did) or `no_connection` (both games reached
    /// the search but found no connection, or lost it before their match).
    pub notice: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Offer {
    /// Seconds left: to answer (`offered`), or for the games to meet
    /// (`going`).
    pub expires_in: i64,
    /// Whether the player accepted it.
    pub accepted: bool,
    /// Whether the opponent did.
    pub opponent_accepted: bool,
}

/// How the player's last stay in the queue ended, told for
/// [`ENDED_TOLD_SECS`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Ended {
    /// `played`, `left`, `declined`, `unanswered`, `gone` or `not_arrived`.
    pub outcome: String,
    /// What they left for, when they left.
    pub left_for: Option<String>,
    pub secs_ago: i64,
}

/// The player's place in the queue and the end of their last stay, if any.
pub async fn get(
    pool: &PgPool,
    player_id: i64,
) -> Result<(Option<Entry>, Option<Ended>), sqlx::Error> {
    let row = sqlx::query!(
        r#"SELECT extract(epoch FROM q.joined_at)::BIGINT AS "since!", q.via, q.notice,
                  o.offer_id AS "offer_id?",
                  (o.first_entry = q.entry_id) AS "first?",
                  extract(epoch FROM now() - o.offered_at)::BIGINT AS "offered_secs?",
                  extract(epoch FROM now() - o.going_at)::BIGINT AS "going_secs?",
                  (o.first_accepted_at IS NOT NULL) AS "first_accepted?",
                  (o.second_accepted_at IS NOT NULL) AS "second_accepted?"
           FROM ranked_queue q
           LEFT JOIN ranked_offers o ON o.offer_id = q.offer_id AND o.ended_at IS NULL
           WHERE q.player_id = $1 AND q.ended_at IS NULL"#,
        player_id,
    )
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        let ended = sqlx::query!(
            r#"SELECT outcome AS "outcome!", left_for,
                      extract(epoch FROM now() - ended_at)::BIGINT AS "secs_ago!"
               FROM ranked_queue
               WHERE player_id = $1 AND ended_at > now() - make_interval(secs => $2)
               ORDER BY ended_at DESC LIMIT 1"#,
            player_id,
            ENDED_TOLD_SECS as f64,
        )
        .fetch_optional(pool)
        .await?;
        return Ok((
            None,
            ended.map(|row| Ended {
                outcome: row.outcome,
                left_for: row.left_for,
                secs_ago: row.secs_ago,
            }),
        ));
    };
    let offer = row.offer_id.map(|_| {
        let first = row.first.unwrap_or(false);
        let (mine, theirs) = if first {
            (row.first_accepted, row.second_accepted)
        } else {
            (row.second_accepted, row.first_accepted)
        };
        let expires_in = match row.going_secs {
            Some(secs) => GOING_SECS - secs,
            None => OFFER_SECS - row.offered_secs.unwrap_or(0),
        };
        Offer {
            expires_in: expires_in.max(0),
            accepted: mine.unwrap_or(false),
            opponent_accepted: theirs.unwrap_or(false),
        }
    });
    let state = match (&offer, row.going_secs) {
        (None, _) => "waiting",
        (Some(_), None) => "offered",
        (Some(_), Some(_)) => "going",
    };
    Ok((
        Some(Entry {
            since: row.since,
            via: row.via,
            state,
            offer,
            notice: row.notice,
        }),
        None,
    ))
}

/// `player_id`, playing `game`, joins the queue from `via`. Already in it:
/// they stay with their place, which answers a notice. Returns whether they
/// joined now.
pub async fn join(
    pool: &PgPool,
    player_id: i64,
    via: &str,
    game: &str,
) -> Result<bool, sqlx::Error> {
    let joined = sqlx::query!(
        "INSERT INTO ranked_queue (player_id, via, game) VALUES ($1, $2, $3)
         ON CONFLICT (player_id) WHERE ended_at IS NULL DO NOTHING",
        player_id,
        via,
        game,
    )
    .execute(pool)
    .await?
    .rows_affected()
        == 1;
    if joined {
        info!(target: "ranked_queue", player = player_id, via, game, "joined");
        return Ok(true);
    }
    let stays = sqlx::query!(
        "UPDATE ranked_queue SET notice = NULL
         WHERE player_id = $1 AND ended_at IS NULL AND notice IS NOT NULL",
        player_id,
    )
    .execute(pool)
    .await?
    .rows_affected()
        == 1;
    if stays {
        info!(target: "ranked_queue", player = player_id, "stays");
    }
    Ok(false)
}

/// `player_id` took a notice that someone waits, but nobody does any more:
/// they are told, unless they have an offer by now. Returns whether they are.
pub async fn too_late(pool: &PgPool, player_id: i64) -> Result<bool, sqlx::Error> {
    let told = sqlx::query!(
        "UPDATE ranked_queue SET notice = 'already_gone'
         WHERE player_id = $1 AND ended_at IS NULL AND offer_id IS NULL",
        player_id,
    )
    .execute(pool)
    .await?
    .rows_affected()
        == 1;
    if told {
        info!(target: "ranked_queue", player = player_id, "too late: nobody waits any more");
    }
    Ok(told)
}

/// `player_id` leaves the queue (`outcome` `left`, `declined` or
/// `unanswered`), for `left_for` when their game says. An offer they had ends,
/// and its other player goes back to waiting. Returns that offer, for the
/// pairings.
pub async fn leave(
    pool: &PgPool,
    player_id: i64,
    outcome: &str,
    left_for: Option<&str>,
) -> Result<Option<i64>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let left = sqlx::query!(
        r#"UPDATE ranked_queue SET ended_at = now(), outcome = $2, left_for = $3
           WHERE player_id = $1 AND ended_at IS NULL
           RETURNING entry_id, offer_id, extract(epoch FROM now() - joined_at)::BIGINT AS "waited!""#,
        player_id,
        outcome,
        left_for,
    )
    .fetch_optional(&mut *tx)
    .await?;
    let Some(left) = left else {
        return Ok(None);
    };
    info!(target: "ranked_queue", player = player_id, outcome, left_for, waited = left.waited, "left");
    let mut ended = None;
    if let Some(offer_id) = left.offer_id {
        let offer_outcome = match outcome {
            "declined" | "unanswered" => outcome,
            _ => "left",
        };
        if end_offer_in(&mut tx, offer_id, offer_outcome, Some(left.entry_id)).await? {
            ended = Some(offer_id);
        }
    }
    tx.commit().await?;
    Ok(ended)
}

/// What answering an offer did.
#[derive(Debug, PartialEq)]
pub enum Answered {
    /// The player has no offer to answer.
    NoOffer,
    /// Accepted; `going`: the opponent had too, so the games go now.
    Accepted { going: bool },
    /// Declined: the player left the queue; the offer ended.
    Declined { offer_id: Option<i64> },
}

/// `player_id` answers their offer.
pub async fn answer(pool: &PgPool, player_id: i64, accept: bool) -> Result<Answered, sqlx::Error> {
    let found = sqlx::query!(
        "SELECT q.entry_id, o.offer_id
         FROM ranked_queue q JOIN ranked_offers o ON o.offer_id = q.offer_id
         WHERE q.player_id = $1 AND q.ended_at IS NULL AND o.ended_at IS NULL AND o.going_at IS NULL",
        player_id,
    )
    .fetch_optional(pool)
    .await?;
    let Some(found) = found else {
        return Ok(Answered::NoOffer);
    };
    if !accept {
        let offer_id = leave(pool, player_id, "declined", None).await?;
        return Ok(Answered::Declined { offer_id });
    }
    let updated = sqlx::query!(
        "UPDATE ranked_offers
         SET first_accepted_at = CASE WHEN first_entry = $2 THEN coalesce(first_accepted_at, now())
                                      ELSE first_accepted_at END,
             second_accepted_at = CASE WHEN second_entry = $2 THEN coalesce(second_accepted_at, now())
                                       ELSE second_accepted_at END
         WHERE offer_id = $1 AND ended_at IS NULL AND going_at IS NULL",
        found.offer_id,
        found.entry_id,
    )
    .execute(pool)
    .await?
    .rows_affected();
    if updated == 0 {
        return Ok(Answered::NoOffer);
    }
    info!(target: "ranked_queue", player = player_id, offer = found.offer_id, "accepted");
    let going = sqlx::query!(
        "UPDATE ranked_offers SET going_at = now()
         WHERE offer_id = $1 AND ended_at IS NULL AND going_at IS NULL
           AND first_accepted_at IS NOT NULL AND second_accepted_at IS NOT NULL",
        found.offer_id,
    )
    .execute(pool)
    .await?
    .rows_affected()
        == 1;
    if going {
        info!(target: "ranked_queue", offer = found.offer_id, "both accepted: going");
    }
    Ok(Answered::Accepted { going })
}

/// The offer `player_id`'s game goes to RANKED for, and their side of it (0
/// the one who waited longer).
pub async fn going(pool: &PgPool, player_id: i64) -> Result<Option<(i64, usize)>, sqlx::Error> {
    let found = sqlx::query!(
        r#"SELECT o.offer_id, (o.first_entry = q.entry_id) AS "first!"
           FROM ranked_queue q JOIN ranked_offers o ON o.offer_id = q.offer_id
           WHERE q.player_id = $1 AND q.ended_at IS NULL AND o.ended_at IS NULL
             AND o.going_at IS NOT NULL"#,
        player_id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(found.map(|found| (found.offer_id, if found.first { 0 } else { 1 })))
}

/// Why the match of an offer both accepted fell through after their games met
/// in RANKED, as one of the games says it.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    /// This player turned the connection down on the game's own screen.
    Declined,
    /// The opponent did.
    OpponentDeclined,
    /// This player didn't answer there in time.
    Unanswered,
    /// The opponent didn't.
    OpponentUnanswered,
    /// The connection was lost before the match started.
    Lost,
}

/// `player_id`'s game says that the match of their offer fell through
/// (`why`): the offer ends, and both wait again with their places, asked
/// whether they stay, not to be put together again soon. Whoever didn't answer
/// leaves the queue.
/// Both games may say it; the first one counts. Returns the offer, for the
/// pairings; none when it had ended.
pub async fn failed(
    pool: &PgPool,
    player_id: i64,
    why: Failure,
) -> Result<Option<i64>, sqlx::Error> {
    if why == Failure::Unanswered {
        return leave(pool, player_id, "unanswered", None).await;
    }
    let mut tx = pool.begin().await?;
    let ended = sqlx::query!(
        r#"UPDATE ranked_offers o SET ended_at = now(), outcome = $2
           FROM ranked_queue mine, ranked_queue theirs
           WHERE mine.player_id = $1 AND mine.ended_at IS NULL AND mine.offer_id = o.offer_id
             AND o.ended_at IS NULL AND o.going_at IS NOT NULL
             AND theirs.entry_id = CASE WHEN o.first_entry = mine.entry_id THEN o.second_entry
                                        ELSE o.first_entry END
           RETURNING o.offer_id, mine.entry_id AS my_entry, theirs.entry_id AS their_entry,
                     theirs.player_id AS their_player"#,
        player_id,
        match why {
            Failure::Lost => "lost",
            Failure::OpponentUnanswered => "unanswered",
            _ => "refused",
        },
    )
    .fetch_optional(&mut *tx)
    .await?;
    let Some(ended) = ended else {
        return Ok(None);
    };
    let (mine, theirs) = match why {
        Failure::Declined => (Some("turned_down"), Some("opponent_gone")),
        Failure::OpponentDeclined => (Some("opponent_gone"), Some("turned_down")),
        // Their own game says that they didn't answer, and they leave.
        Failure::OpponentUnanswered | Failure::Unanswered => (Some("opponent_gone"), None),
        Failure::Lost => (Some("no_connection"), Some("no_connection")),
    };
    for (entry, notice, opponent) in [
        (ended.my_entry, mine, ended.their_player),
        (ended.their_entry, theirs, player_id),
    ] {
        back_to_waiting_in(&mut tx, entry, ended.offer_id, notice, Some(opponent)).await?;
    }
    tx.commit().await?;
    info!(target: "ranked_queue", offer = ended.offer_id, player = player_id, ?why, "the match fell through");
    Ok(Some(ended.offer_id))
}

/// How many players other than `player_id` wait in the queue now whom they
/// would be put together with if they joined, and since when the longest of
/// them waits (unix seconds): what the notices that someone waits say,
/// without saying who. The conditions are those of [`advance`]'s pairing;
/// only a player asked whether they stay isn't counted until they say.
pub async fn waiting(
    pool: &PgPool,
    player_id: i64,
    busy: &[i32],
) -> Result<(i64, Option<i64>), sqlx::Error> {
    let row = sqlx::query!(
        r#"SELECT count(*) AS "count!", min(extract(epoch FROM q.joined_at))::BIGINT AS since
           FROM ranked_queue q JOIN players p ON p.player_id = q.player_id
           WHERE q.ended_at IS NULL AND q.offer_id IS NULL AND q.notice IS NULL
             AND q.player_id <> $2
             AND p.heartbeat_at > now() - make_interval(secs => $1)
             AND (coalesce(p.activity, '') <> 'match' OR p.match_kind IN ('cpu', 'training'))
             AND NOT EXISTS (SELECT 1 FROM player_wfc_profiles w
                             WHERE w.player_id = q.player_id AND w.profile_id = ANY($3))
             AND NOT EXISTS (SELECT 1 FROM matches m
                             WHERE m.state = 'challenged'
                               AND q.player_id IN (m.home, m.away, m.home_partner, m.away_partner))
             AND NOT EXISTS (SELECT 1 FROM blocks b
                             WHERE (b.player_id = q.player_id AND b.blocked_id = $2)
                                OR (b.player_id = $2 AND b.blocked_id = q.player_id))
             AND NOT coalesce(q.avoid_id = $2 AND q.avoid_until > now(), false)
             AND NOT EXISTS (SELECT 1 FROM ranked_queue mine
                             WHERE mine.player_id = $2 AND mine.ended_at IS NULL
                               AND mine.avoid_id = q.player_id AND mine.avoid_until > now())"#,
        f64::from(HEARTBEAT_TIMEOUT_SECS),
        player_id,
        busy,
    )
    .fetch_one(pool)
    .await?;
    Ok((row.count, row.since))
}

/// Of the WFC profiles `profiles` (in the game's own RANKED search), those
/// that play for neither the player nor somebody they blocked or who
/// blocked them: whom the player could meet there.
pub async fn others_to_meet(
    pool: &PgPool,
    player_id: i64,
    profiles: &[i32],
) -> Result<Vec<i32>, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT searcher.profile_id AS "profile_id!"
           FROM unnest($2::INT[]) AS searcher(profile_id)
           WHERE NOT EXISTS (
               SELECT 1 FROM player_wfc_profiles w
               WHERE w.profile_id = searcher.profile_id
                 AND (w.player_id = $1
                      OR EXISTS (SELECT 1 FROM blocks b
                                 WHERE (b.player_id = w.player_id AND b.blocked_id = $1)
                                    OR (b.player_id = $1 AND b.blocked_id = w.player_id))))
           ORDER BY searcher.profile_id"#,
        player_id,
        profiles,
    )
    .fetch_all(pool)
    .await
}

/// Moves the queue on, one sweep at a time: ends the stays of players who
/// closed Recharged (`gone`), started a set (`left`, for `set`) or are in a
/// party of two in `paired` (for `party`); ends the offers nobody answered in
/// time, those whose games went to a match (`played`) and those whose games
/// didn't meet in time; then puts waiting players together, the longest
/// waiting first. Nobody is offered whose game is in a match other than
/// against the computer or a Strikers 101 lesson, nor whose WFC profile is
/// in `busy` (the game's own online matchmaking or match), nor somebody they
/// blocked or who blocked them. Ended offers leave `pairings`. While another
/// sweep runs this one waits for it (`wait`: a player just joined, whose
/// answer says whether somebody was there), or leaves the queue to it.
pub async fn advance(
    pool: &PgPool,
    pairings: &Pairings,
    busy: &[i32],
    paired: &[i64],
    wait: bool,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    if wait {
        sqlx::query!("SELECT pg_advisory_xact_lock($1)", ADVANCE_LOCK)
            .execute(&mut *tx)
            .await?;
    } else {
        let locked = sqlx::query_scalar!(
            r#"SELECT pg_try_advisory_xact_lock($1) AS "locked!""#,
            ADVANCE_LOCK
        )
        .fetch_one(&mut *tx)
        .await?;
        if !locked {
            // Another sweep moves it on now.
            return Ok(());
        }
    }
    let mut ended_offers = Vec::new();

    // Gone, in a set, in a party.
    let leaving = sqlx::query!(
        r#"UPDATE ranked_queue q
           SET ended_at = now(),
               outcome = CASE WHEN p.heartbeat_at IS NULL
                                   OR p.heartbeat_at < now() - make_interval(secs => $1) THEN 'gone'
                              ELSE 'left' END,
               left_for = CASE WHEN p.heartbeat_at IS NULL
                                    OR p.heartbeat_at < now() - make_interval(secs => $1) THEN NULL
                               WHEN q.player_id = ANY($2) THEN 'party'
                               ELSE 'set' END
           FROM players p
           WHERE q.player_id = p.player_id AND q.ended_at IS NULL
             AND (p.heartbeat_at IS NULL OR p.heartbeat_at < now() - make_interval(secs => $1)
                  OR q.player_id = ANY($2)
                  OR EXISTS (SELECT 1 FROM matches m
                             WHERE m.state = 'accepted'
                               AND q.player_id IN (m.home, m.away, m.home_partner, m.away_partner)))
           RETURNING q.entry_id, q.player_id, q.offer_id, q.outcome AS "outcome!", q.left_for"#,
        f64::from(HEARTBEAT_TIMEOUT_SECS),
        paired,
    )
    .fetch_all(&mut *tx)
    .await?;
    for left in leaving {
        info!(target: "ranked_queue", player = left.player_id, outcome = left.outcome, left_for = left.left_for, "left");
        if let Some(offer_id) = left.offer_id {
            let outcome = if left.outcome == "gone" {
                "gone"
            } else {
                "left"
            };
            if end_offer_in(&mut tx, offer_id, outcome, Some(left.entry_id)).await? {
                ended_offers.push(offer_id);
            }
        }
    }

    // Offers nobody answered in time: who didn't answer leaves the queue.
    let unanswered = sqlx::query!(
        "SELECT offer_id, first_entry, second_entry,
                first_accepted_at IS NOT NULL AS first_accepted,
                second_accepted_at IS NOT NULL AS second_accepted
         FROM ranked_offers
         WHERE ended_at IS NULL AND going_at IS NULL
           AND offered_at < now() - make_interval(secs => $1)",
        OFFER_SECS as f64,
    )
    .fetch_all(&mut *tx)
    .await?;
    for offer in unanswered {
        sqlx::query!(
            "UPDATE ranked_offers SET ended_at = now(), outcome = 'unanswered'
             WHERE offer_id = $1 AND ended_at IS NULL",
            offer.offer_id,
        )
        .execute(&mut *tx)
        .await?;
        for (entry, accepted) in [
            (offer.first_entry, offer.first_accepted),
            (offer.second_entry, offer.second_accepted),
        ] {
            if accepted == Some(true) {
                back_to_waiting_in(&mut tx, entry, offer.offer_id, Some("opponent_gone"), None)
                    .await?;
            } else {
                let ended = sqlx::query!(
                    "UPDATE ranked_queue SET ended_at = now(), outcome = 'unanswered'
                     WHERE entry_id = $1 AND ended_at IS NULL RETURNING player_id",
                    entry,
                )
                .fetch_optional(&mut *tx)
                .await?;
                if let Some(ended) = ended {
                    info!(target: "ranked_queue", player = ended.player_id, outcome = "unanswered", "left");
                }
            }
        }
        info!(target: "ranked_queue", offer = offer.offer_id, outcome = "unanswered", "offer ended");
        ended_offers.push(offer.offer_id);
    }

    // Offers whose games went: to a match, or not in time.
    let going = sqlx::query!(
        r#"SELECT o.offer_id, o.first_entry, o.second_entry, f.player_id AS first_player,
                  s.player_id AS second_player,
                  (o.going_at < now() - make_interval(secs => $1)) AS "late!",
                  EXISTS (SELECT 1 FROM players p
                          WHERE p.player_id = f.player_id
                            AND p.activity = 'match' AND p.match_kind = 'ranked'
                            AND p.heartbeat_at > o.going_at) AS "first_plays!",
                  EXISTS (SELECT 1 FROM players p
                          WHERE p.player_id = s.player_id
                            AND p.activity = 'match' AND p.match_kind = 'ranked'
                            AND p.heartbeat_at > o.going_at) AS "second_plays!",
                  extract(epoch FROM o.going_at - least(f.joined_at, s.joined_at))::BIGINT
                      AS "waited!"
           FROM ranked_offers o
           JOIN ranked_queue f ON f.entry_id = o.first_entry
           JOIN ranked_queue s ON s.entry_id = o.second_entry
           WHERE o.ended_at IS NULL AND o.going_at IS NOT NULL"#,
        GOING_SECS as f64,
    )
    .fetch_all(&mut *tx)
    .await?;
    for offer in going {
        let met = pairings.ranked_met(offer.offer_id);
        let plays = [offer.first_plays, offer.second_plays];
        // Their games met, or both play: their match.
        if plays[0] && plays[1] || met && (plays[0] || plays[1]) {
            sqlx::query!(
                "UPDATE ranked_offers SET ended_at = now(), outcome = 'played'
                 WHERE offer_id = $1 AND ended_at IS NULL",
                offer.offer_id,
            )
            .execute(&mut *tx)
            .await?;
            sqlx::query!(
                "UPDATE ranked_queue SET ended_at = now(), outcome = 'played'
                 WHERE entry_id IN ($1, $2) AND ended_at IS NULL",
                offer.first_entry,
                offer.second_entry,
            )
            .execute(&mut *tx)
            .await?;
            info!(target: "ranked_queue", offer = offer.offer_id, first = offer.first_player, second = offer.second_player, waited = offer.waited, "played");
            ended_offers.push(offer.offer_id);
            continue;
        }
        // One of them met somebody else in RANKED on the way.
        if plays[0] || plays[1] {
            let (playing, player) = if plays[0] {
                (offer.first_entry, offer.first_player)
            } else {
                (offer.second_entry, offer.second_player)
            };
            sqlx::query!(
                "UPDATE ranked_queue SET ended_at = now(), outcome = 'played'
                 WHERE entry_id = $1 AND ended_at IS NULL",
                playing,
            )
            .execute(&mut *tx)
            .await?;
            info!(target: "ranked_queue", player, outcome = "played", "left for a RANKED match with somebody else");
            if end_offer_in(&mut tx, offer.offer_id, "not_met", Some(playing)).await? {
                ended_offers.push(offer.offer_id);
            }
            continue;
        }
        // The games that met choose their teams: no time limit but the game's.
        if !offer.late || met {
            continue;
        }
        sqlx::query!(
            "UPDATE ranked_offers SET ended_at = now(), outcome = 'not_met'
             WHERE offer_id = $1 AND ended_at IS NULL",
            offer.offer_id,
        )
        .execute(&mut *tx)
        .await?;
        let arrived = pairings.ranked_arrived(offer.offer_id);
        let entries = [
            (offer.first_entry, offer.second_player),
            (offer.second_entry, offer.first_player),
        ];
        for (side, (entry, opponent)) in entries.into_iter().enumerate() {
            if arrived[side] && arrived[1 - side] || !arrived[0] && !arrived[1] {
                // Both reached the search, or neither: no fault to tell apart.
                back_to_waiting_in(
                    &mut tx,
                    entry,
                    offer.offer_id,
                    Some("no_connection"),
                    Some(opponent),
                )
                .await?;
            } else if arrived[side] {
                back_to_waiting_in(
                    &mut tx,
                    entry,
                    offer.offer_id,
                    Some("opponent_gone"),
                    Some(opponent),
                )
                .await?;
            } else {
                let ended = sqlx::query!(
                    "UPDATE ranked_queue SET ended_at = now(), outcome = 'not_arrived'
                     WHERE entry_id = $1 AND ended_at IS NULL RETURNING player_id",
                    entry,
                )
                .fetch_optional(&mut *tx)
                .await?;
                if let Some(ended) = ended {
                    info!(target: "ranked_queue", player = ended.player_id, outcome = "not_arrived", "left");
                }
            }
        }
        info!(target: "ranked_queue", offer = offer.offer_id, outcome = "not_met", arrived = ?arrived, "offer ended");
        ended_offers.push(offer.offer_id);
    }

    // Put the waiting players together, the longest waiting first.
    let waiting = sqlx::query!(
        r#"SELECT q.entry_id, q.player_id,
                  CASE WHEN q.avoid_until > now() THEN q.avoid_id END AS avoid_id,
                  extract(epoch FROM now() - q.joined_at)::BIGINT AS "waited!"
           FROM ranked_queue q JOIN players p ON p.player_id = q.player_id
           WHERE q.ended_at IS NULL AND q.offer_id IS NULL
             AND p.heartbeat_at > now() - make_interval(secs => $1)
             AND (coalesce(p.activity, '') <> 'match' OR p.match_kind IN ('cpu', 'training'))
             AND NOT EXISTS (SELECT 1 FROM player_wfc_profiles w
                             WHERE w.player_id = q.player_id AND w.profile_id = ANY($2))
             AND NOT EXISTS (SELECT 1 FROM matches m
                             WHERE m.state = 'challenged'
                               AND q.player_id IN (m.home, m.away, m.home_partner, m.away_partner))
           ORDER BY q.joined_at"#,
        f64::from(HEARTBEAT_TIMEOUT_SECS),
        busy,
    )
    .fetch_all(&mut *tx)
    .await?;
    if waiting.len() >= 2 {
        let players: Vec<i64> = waiting.iter().map(|entry| entry.player_id).collect();
        let blocks = sqlx::query!(
            "SELECT player_id, blocked_id FROM blocks
             WHERE player_id = ANY($1) AND blocked_id = ANY($1)",
            &players,
        )
        .fetch_all(&mut *tx)
        .await?;
        let apart = |a: usize, b: usize| {
            let (first, second) = (&waiting[a], &waiting[b]);
            first.avoid_id == Some(second.player_id)
                || second.avoid_id == Some(first.player_id)
                || blocks.iter().any(|block| {
                    (block.player_id, block.blocked_id) == (first.player_id, second.player_id)
                        || (block.player_id, block.blocked_id)
                            == (second.player_id, first.player_id)
                })
        };
        let mut taken = vec![false; waiting.len()];
        for first in 0..waiting.len() {
            if taken[first] {
                continue;
            }
            let Some(second) =
                (first + 1..waiting.len()).find(|&second| !taken[second] && !apart(first, second))
            else {
                continue;
            };
            let offer_id = sqlx::query_scalar!(
                "INSERT INTO ranked_offers (first_entry, second_entry) VALUES ($1, $2)
                 RETURNING offer_id",
                waiting[first].entry_id,
                waiting[second].entry_id,
            )
            .fetch_one(&mut *tx)
            .await?;
            sqlx::query!(
                "UPDATE ranked_queue SET offer_id = $1, notice = NULL
                 WHERE entry_id IN ($2, $3) AND ended_at IS NULL AND offer_id IS NULL",
                offer_id,
                waiting[first].entry_id,
                waiting[second].entry_id,
            )
            .execute(&mut *tx)
            .await?;
            taken[first] = true;
            taken[second] = true;
            info!(target: "ranked_queue", offer = offer_id, first = waiting[first].player_id,
                  second = waiting[second].player_id, first_waited = waiting[first].waited,
                  second_waited = waiting[second].waited, "offered");
        }
    }
    tx.commit().await?;
    pairings.end_offers(ended_offers);
    Ok(())
}

/// Ends the offer `offer_id` with `outcome`; its entries other than
/// `leaving` that are still in the queue go back to waiting, told their
/// opponent is gone. Returns whether it was still on.
async fn end_offer_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    offer_id: i64,
    outcome: &str,
    leaving: Option<i64>,
) -> Result<bool, sqlx::Error> {
    let ended = sqlx::query!(
        "UPDATE ranked_offers SET ended_at = now(), outcome = $2
         WHERE offer_id = $1 AND ended_at IS NULL
         RETURNING first_entry, second_entry",
        offer_id,
        outcome,
    )
    .fetch_optional(&mut **tx)
    .await?;
    let Some(ended) = ended else {
        return Ok(false);
    };
    for entry in [ended.first_entry, ended.second_entry] {
        if Some(entry) != leaving {
            back_to_waiting_in(tx, entry, offer_id, Some("opponent_gone"), None).await?;
        }
    }
    info!(target: "ranked_queue", offer = offer_id, outcome, "offer ended");
    Ok(true)
}

/// The entry `entry_id`, if still in the queue with the offer `offer_id`,
/// waits again with `notice`, not to be put together with `avoid` soon.
async fn back_to_waiting_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    entry_id: i64,
    offer_id: i64,
    notice: Option<&str>,
    avoid: Option<i64>,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE ranked_queue
         SET offer_id = NULL, notice = $3,
             avoid_id = coalesce($4, avoid_id),
             avoid_until = CASE WHEN $4::BIGINT IS NULL THEN avoid_until
                                ELSE now() + make_interval(secs => $5) END
         WHERE entry_id = $1 AND offer_id = $2 AND ended_at IS NULL",
        entry_id,
        offer_id,
        notice,
        avoid,
        AVOID_SECS as f64,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}
