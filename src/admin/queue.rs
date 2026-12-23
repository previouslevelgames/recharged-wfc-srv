//! The RANKED queue on the Matchmaking page (docs/profiles.md, "RANKED
//! queue"): who is in it now and what keeps each from an offer, and what
//! happened in it over the last day. The queue lives in the database, not
//! in the games' WFC sessions: its players show up in the sessions and
//! searches only once their games go to RANKED for an offer.

use std::collections::HashMap;

use serde::Serialize;
use sqlx::PgConnection;
use time::OffsetDateTime;

use crate::{
    pairing::Pairings,
    profiles::{
        mariostrikers,
        ranked_queue::{GOING_SECS, HEARTBEAT_TIMEOUT_SECS, OFFER_SECS, Skill},
    },
    switches,
};

/// How far back the queue's events go, in seconds: a day.
const EVENTS_SECS: f64 = 24.0 * 60.0 * 60.0;
/// The queue's events the page shows at most, the latest.
const SHOWN_EVENTS: usize = 100;

#[derive(Serialize)]
pub struct Queue {
    /// Who is in it now, the longest waiting first.
    entries: Vec<Entry>,
    /// The latest first.
    events: Vec<Event>,
}

/// A Recharged player, and their WFC profile bound last, for its page.
#[derive(Clone, Debug, PartialEq, Serialize)]
struct Who {
    player_id: i64,
    name: String,
    profile_id: Option<i32>,
}

#[derive(Serialize)]
struct Entry {
    player: Who,
    /// Where they joined: `game`, `launcher` or `notice`.
    via: String,
    /// The game's first four characters (R4QE).
    game: String,
    #[serde(with = "time::serde::rfc3339")]
    joined_at: OffsetDateTime,
    /// `waiting`, `offered` or `going` (both accepted: the games are on
    /// their way to RANKED).
    state: &'static str,
    /// What the player is asked about, whether they stay (`already_gone`,
    /// `opponent_gone`, `turned_down`, `no_connection`).
    notice: Option<String>,
    /// Where their Recharged is: `game`, `match` or none for the launcher;
    /// with `match` what kind (`cpu`, `training`, ...).
    activity: Option<String>,
    match_kind: Option<String>,
    /// Seconds since their Recharged was last heard from; none: never.
    heard_secs: Option<i64>,
    /// Their ELO on mariostrikers.gg, which RANKED by skill puts them
    /// together by; none: unknown, or RANKED by skill off.
    elo: Option<i64>,
    /// While waiting, why nobody is put together with them now: `quiet`
    /// (Recharged not heard from: they leave at the next sweep), `match` (in
    /// a match other than against the computer or a Strikers 101 lesson),
    /// `online` (their game is in its own online matchmaking or match) or
    /// `challenged` (a challenge waits for an answer). None: only `apart`
    /// keeps them from somebody.
    held: Option<&'static str>,
    /// The other waiting players they are not put together with.
    apart: Vec<Apart>,
    offer: Option<Offer>,
}

#[derive(Serialize)]
struct Apart {
    player: Who,
    /// `blocked` (one blocked the other), `failed` (their last offer fell
    /// through: not again for a while) or `skill` (RANKED by skill: their
    /// ELOs are further apart than the wider of their windows, for now).
    why: &'static str,
    /// For `failed` and `skill`: seconds until they may be put together.
    secs: Option<i64>,
    /// For `skill`: how far apart their ELOs are.
    gap: Option<i64>,
}

#[derive(Serialize)]
struct Offer {
    offer_id: i64,
    opponent: Option<Who>,
    #[serde(with = "time::serde::rfc3339")]
    offered_at: OffsetDateTime,
    accepted: bool,
    opponent_accepted: bool,
    /// Seconds left: to answer (`offered`), or for the games to meet
    /// (`going`).
    expires_in: i64,
    /// While going: whether this player's game and the opponent's are in
    /// the RANKED search for it, and whether they met.
    arrived: bool,
    opponent_arrived: bool,
    met: bool,
}

#[derive(Serialize)]
struct Event {
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
    #[serde(flatten)]
    what: What,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum What {
    /// From their game, the launcher or a notice that someone waits.
    Joined {
        player: Who,
        via: String,
        game: String,
    },
    /// The server put two together; the first waited longer.
    Offered {
        offer_id: i64,
        players: [Who; 2],
    },
    Accepted {
        offer_id: i64,
        player: Who,
    },
    /// Both accepted: their games go to RANKED.
    Going {
        offer_id: i64,
        players: [Who; 2],
    },
    OfferEnded {
        offer_id: i64,
        players: [Who; 2],
        /// `played`, `declined`, `unanswered`, `left`, `gone`, `not_met`,
        /// `refused` or `lost`.
        outcome: String,
    },
    /// A stay ended: `played` (here only a RANKED match with somebody
    /// else: the offer's own match is its `offer_ended`), `left`,
    /// `declined`, `unanswered`, `gone` or `not_arrived`.
    Left {
        player: Who,
        outcome: String,
        left_for: Option<String>,
        waited_secs: i64,
    },
}

/// How many are in the queue now.
pub async fn queued(conn: &mut PgConnection) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar!(r#"SELECT count(*) AS "count!" FROM ranked_queue WHERE ended_at IS NULL"#)
        .fetch_one(conn)
        .await
}

/// The queue now and over the last day. `busy`: the WFC profiles in the
/// game's own online matchmaking or match.
pub async fn read(
    conn: &mut PgConnection,
    pairings: &Pairings,
    busy: &[i32],
) -> Result<Queue, sqlx::Error> {
    read_by(conn, pairings, busy, mariostrikers::elo).await
}

/// [`read`], with the ELOs from `elo`.
async fn read_by(
    conn: &mut PgConnection,
    pairings: &Pairings,
    busy: &[i32],
    elo: impl Fn(&str) -> Option<i64>,
) -> Result<Queue, sqlx::Error> {
    let live = sqlx::query!(
        r#"SELECT q.entry_id AS "entry_id!", q.player_id AS "player_id!", q.via AS "via!",
                  q.game AS "game!", q.joined_at AS "joined_at!", q.notice AS "notice?",
                  extract(epoch FROM now() - q.joined_at)::BIGINT AS "waited!",
                  (SELECT i.external_id FROM player_identities i
                   WHERE i.player_id = q.player_id AND i.provider = 'discord') AS "discord?",
                  p.activity AS "activity?", p.match_kind AS "match_kind?",
                  extract(epoch FROM now() - p.heartbeat_at)::BIGINT AS "heard_secs?",
                  CASE WHEN q.avoid_until > now() THEN q.avoid_id END AS "avoid_id?",
                  extract(epoch FROM q.avoid_until - now())::BIGINT AS "avoid_secs?",
                  EXISTS (SELECT 1 FROM player_wfc_profiles w
                          WHERE w.player_id = q.player_id AND w.profile_id = ANY($1)) AS "online!",
                  EXISTS (SELECT 1 FROM matches m
                          WHERE m.state = 'challenged'
                            AND q.player_id IN (m.home, m.away, m.home_partner, m.away_partner))
                      AS "challenged!",
                  o.offer_id AS "offer_id?", o.offered_at AS "offered_at?",
                  (o.first_entry = q.entry_id) AS "first?",
                  CASE WHEN o.first_entry = q.entry_id THEN o.second_entry ELSE o.first_entry END
                      AS "opponent_entry?",
                  (o.first_accepted_at IS NOT NULL) AS "first_accepted?",
                  (o.second_accepted_at IS NOT NULL) AS "second_accepted?",
                  extract(epoch FROM now() - o.offered_at)::BIGINT AS "offered_secs?",
                  extract(epoch FROM now() - o.going_at)::BIGINT AS "going_secs?"
           FROM ranked_queue q
           JOIN players p ON p.player_id = q.player_id
           LEFT JOIN ranked_offers o ON o.offer_id = q.offer_id AND o.ended_at IS NULL
           WHERE q.ended_at IS NULL
           ORDER BY q.joined_at, q.entry_id"#,
        busy,
    )
    .fetch_all(&mut *conn)
    .await?;
    let stays = sqlx::query!(
        r#"SELECT q.player_id AS "player_id!", q.via AS "via!", q.game AS "game!",
                  q.joined_at AS "joined_at!", q.ended_at AS "ended_at?", q.outcome AS "outcome?",
                  q.left_for AS "left_for?",
                  extract(epoch FROM q.ended_at - q.joined_at)::BIGINT AS "waited_secs?",
                  coalesce(q.outcome = 'played' AND o.outcome = 'played', false) AS "offer_played!"
           FROM ranked_queue q
           LEFT JOIN ranked_offers o ON o.offer_id = q.offer_id
           WHERE greatest(q.joined_at, q.ended_at) > now() - make_interval(secs => $1)
           ORDER BY greatest(q.joined_at, q.ended_at) DESC
           LIMIT $2"#,
        EVENTS_SECS,
        SHOWN_EVENTS as i64,
    )
    .fetch_all(&mut *conn)
    .await?;
    let offers = sqlx::query!(
        r#"SELECT o.offer_id AS "offer_id!", o.offered_at AS "offered_at!",
                  o.first_accepted_at AS "first_accepted_at?",
                  o.second_accepted_at AS "second_accepted_at?", o.going_at AS "going_at?",
                  o.ended_at AS "ended_at?", o.outcome AS "outcome?",
                  f.player_id AS "first_player!", s.player_id AS "second_player!"
           FROM ranked_offers o
           JOIN ranked_queue f ON f.entry_id = o.first_entry
           JOIN ranked_queue s ON s.entry_id = o.second_entry
           WHERE greatest(o.offered_at, o.first_accepted_at, o.second_accepted_at, o.going_at,
                          o.ended_at) > now() - make_interval(secs => $1)
           ORDER BY greatest(o.offered_at, o.first_accepted_at, o.second_accepted_at, o.going_at,
                             o.ended_at) DESC
           LIMIT $2"#,
        EVENTS_SECS,
        SHOWN_EVENTS as i64,
    )
    .fetch_all(&mut *conn)
    .await?;

    let mut ids: Vec<i64> = live.iter().map(|entry| entry.player_id).collect();
    ids.extend(stays.iter().map(|stay| stay.player_id));
    ids.extend(
        offers
            .iter()
            .flat_map(|offer| [offer.first_player, offer.second_player]),
    );
    ids.sort_unstable();
    ids.dedup();
    let names = names(&mut *conn, &ids).await?;
    let who = |player_id: i64| {
        names.get(&player_id).cloned().unwrap_or(Who {
            player_id,
            name: String::new(),
            profile_id: None,
        })
    };

    let queued: Vec<i64> = live.iter().map(|entry| entry.player_id).collect();
    let blocks = sqlx::query!(
        r#"SELECT player_id AS "player_id!", blocked_id AS "blocked_id!" FROM blocks
           WHERE player_id = ANY($1) AND blocked_id = ANY($1)"#,
        &queued,
    )
    .fetch_all(&mut *conn)
    .await?;
    let by_entry: HashMap<i64, i64> = live
        .iter()
        .map(|entry| (entry.entry_id, entry.player_id))
        .collect();
    let by_skill = switches::enabled(&mut *conn, switches::RANKED_BY_SKILL, false).await?;
    let skills: HashMap<i64, Skill> = live
        .iter()
        .map(|entry| {
            let elo = if by_skill {
                entry.discord.as_deref().and_then(&elo)
            } else {
                None
            };
            (
                entry.entry_id,
                Skill {
                    elo,
                    waited: entry.waited,
                },
            )
        })
        .collect();
    let entries = live
        .iter()
        .map(|entry| {
            let offer = entry.offer_id.map(|offer_id| {
                let first = entry.first.unwrap_or(false);
                let (mine, theirs) = if first {
                    (entry.first_accepted, entry.second_accepted)
                } else {
                    (entry.second_accepted, entry.first_accepted)
                };
                let expires_in = match entry.going_secs {
                    Some(secs) => GOING_SECS - secs,
                    None => OFFER_SECS - entry.offered_secs.unwrap_or(0),
                };
                let arrived = pairings.ranked_arrived(offer_id);
                let side = if first { 0 } else { 1 };
                Offer {
                    offer_id,
                    opponent: entry
                        .opponent_entry
                        .and_then(|opponent| by_entry.get(&opponent))
                        .map(|&player_id| who(player_id)),
                    offered_at: entry.offered_at.unwrap_or(entry.joined_at),
                    accepted: mine.unwrap_or(false),
                    opponent_accepted: theirs.unwrap_or(false),
                    expires_in: expires_in.max(0),
                    arrived: arrived[side],
                    opponent_arrived: arrived[1 - side],
                    met: pairings.ranked_met(offer_id),
                }
            });
            let state = match (&offer, entry.going_secs) {
                (None, _) => "waiting",
                (Some(_), None) => "offered",
                (Some(_), Some(_)) => "going",
            };
            let in_match = entry.activity.as_deref() == Some("match")
                && !matches!(entry.match_kind.as_deref(), Some("cpu" | "training"));
            let held = if offer.is_some() {
                None
            } else if entry
                .heard_secs
                .is_none_or(|secs| secs > i64::from(HEARTBEAT_TIMEOUT_SECS))
            {
                Some("quiet")
            } else if in_match {
                Some("match")
            } else if entry.online {
                Some("online")
            } else if entry.challenged {
                Some("challenged")
            } else {
                None
            };
            let apart = live
                .iter()
                .filter(|other| other.entry_id != entry.entry_id && other.offer_id.is_none())
                .filter_map(|other| {
                    let blocked = blocks.iter().any(|block| {
                        (block.player_id, block.blocked_id) == (entry.player_id, other.player_id)
                            || (block.player_id, block.blocked_id)
                                == (other.player_id, entry.player_id)
                    });
                    let failed = [(entry, other), (other, entry)]
                        .into_iter()
                        .filter(|(one, two)| one.avoid_id == Some(two.player_id))
                        .filter_map(|(one, _)| one.avoid_secs)
                        .max();
                    let (mine, theirs) = (skills[&entry.entry_id], skills[&other.entry_id]);
                    let (why, secs, gap) = if blocked {
                        ("blocked", None, None)
                    } else if let Some(secs) = failed {
                        ("failed", Some(secs), None)
                    } else {
                        let secs = mine.meets_in(theirs);
                        if secs == 0 {
                            return None;
                        }
                        ("skill", Some(secs), mine.gap(theirs))
                    };
                    Some(Apart {
                        player: who(other.player_id),
                        why,
                        secs,
                        gap,
                    })
                })
                .collect();
            Entry {
                player: who(entry.player_id),
                via: entry.via.clone(),
                game: entry.game.clone(),
                joined_at: entry.joined_at,
                state,
                notice: entry.notice.clone(),
                activity: entry.activity.clone(),
                match_kind: entry.match_kind.clone(),
                heard_secs: entry.heard_secs,
                elo: skills[&entry.entry_id].elo,
                held,
                apart,
                offer,
            }
        })
        .collect();

    let since = OffsetDateTime::now_utc() - time::Duration::seconds_f64(EVENTS_SECS);
    let mut events = Vec::new();
    for stay in stays {
        events.push(Event {
            at: stay.joined_at,
            what: What::Joined {
                player: who(stay.player_id),
                via: stay.via,
                game: stay.game,
            },
        });
        if let (Some(ended_at), Some(outcome)) = (stay.ended_at, stay.outcome)
            && !stay.offer_played
        {
            events.push(Event {
                at: ended_at,
                what: What::Left {
                    player: who(stay.player_id),
                    outcome,
                    left_for: stay.left_for,
                    waited_secs: stay.waited_secs.unwrap_or(0),
                },
            });
        }
    }
    for offer in offers {
        let players = || [who(offer.first_player), who(offer.second_player)];
        events.push(Event {
            at: offer.offered_at,
            what: What::Offered {
                offer_id: offer.offer_id,
                players: players(),
            },
        });
        for (accepted_at, player) in [
            (offer.first_accepted_at, offer.first_player),
            (offer.second_accepted_at, offer.second_player),
        ] {
            if let Some(at) = accepted_at {
                events.push(Event {
                    at,
                    what: What::Accepted {
                        offer_id: offer.offer_id,
                        player: who(player),
                    },
                });
            }
        }
        if let Some(at) = offer.going_at {
            events.push(Event {
                at,
                what: What::Going {
                    offer_id: offer.offer_id,
                    players: players(),
                },
            });
        }
        if let (Some(at), Some(outcome)) = (offer.ended_at, offer.outcome) {
            events.push(Event {
                at,
                what: What::OfferEnded {
                    offer_id: offer.offer_id,
                    players: players(),
                    outcome,
                },
            });
        }
    }
    events.retain(|event| event.at > since);
    // The latest first; at the same moment, what came of it before what led
    // to it.
    events.sort_by(|a, b| b.at.cmp(&a.at).then(order(&b.what).cmp(&order(&a.what))));
    events.truncate(SHOWN_EVENTS);

    Ok(Queue { entries, events })
}

/// Where an event goes among those of the same moment.
fn order(what: &What) -> u8 {
    match what {
        What::Joined { .. } => 0,
        What::Offered { .. } => 1,
        What::Accepted { .. } => 2,
        What::Going { .. } => 3,
        What::OfferEnded { .. } => 4,
        What::Left { .. } => 5,
    }
}

/// The names of `ids` and their WFC profiles bound last.
async fn names(conn: &mut PgConnection, ids: &[i64]) -> Result<HashMap<i64, Who>, sqlx::Error> {
    Ok(sqlx::query!(
        r#"SELECT DISTINCT ON (p.player_id) p.player_id AS "player_id!",
                  p.display_name AS "display_name!", w.profile_id AS "profile_id?"
           FROM players p LEFT JOIN player_wfc_profiles w ON w.player_id = p.player_id
           WHERE p.player_id = ANY($1)
           ORDER BY p.player_id, w.bound_at DESC NULLS LAST"#,
        ids,
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .map(|row| {
        let who = Who {
            player_id: row.player_id,
            name: row.display_name,
            profile_id: row.profile_id,
        };
        (row.player_id, who)
    })
    .collect())
}

#[cfg(test)]
impl Queue {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.events.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;
    use crate::profiles::ranked_queue;

    /// Players with a WFC profile each, heard from now; returns their ids
    /// and profiles.
    async fn players(pool: &PgPool, names: &[&str]) -> Vec<(i64, i32)> {
        let mut made = Vec::new();
        for (n, name) in (1_i64..).zip(names) {
            crate::accounts::log_in(pool, 8_000_000 + n).await.unwrap();
            let profile = crate::accounts::profile_login(
                pool,
                8_000_000 + n,
                &format!("R4QE{n:07}"),
                Some(name),
                "10.0.0.9",
            )
            .await
            .unwrap()
            .profile_id;
            let player_id: i64 = sqlx::query_scalar(
                "WITH player AS (INSERT INTO players (display_name, heartbeat_at)
                                 VALUES ($1, now()) RETURNING player_id)
                 INSERT INTO player_wfc_profiles (profile_id, player_id)
                 SELECT $2, player_id FROM player RETURNING player_id",
            )
            .bind(name)
            .bind(profile)
            .fetch_one(pool)
            .await
            .unwrap();
            made.push((player_id, profile));
        }
        made
    }

    async fn queue(pool: &PgPool, pairings: &Pairings, busy: &[i32]) -> Queue {
        let mut conn = pool.acquire().await.unwrap();
        read(&mut conn, pairings, busy).await.unwrap()
    }

    fn entry<'a>(queue: &'a Queue, name: &str) -> &'a Entry {
        queue
            .entries
            .iter()
            .find(|entry| entry.player.name == name)
            .unwrap_or_else(|| panic!("{name} in the queue"))
    }

    #[sqlx::test]
    async fn ranked_by_skill_puts_the_closest_together_and_shows_who_is_too_far(pool: PgPool) {
        let made = players(&pool, &["Kiki", "Rex", "Mona", "Lumi", "Sam"]).await;
        let [(kiki, _), (rex, _), (mona, _), (lumi, _), (sam, _)] = made[..] else {
            panic!("five players");
        };
        // All but Sam signed in with Discord: Sam's ELO is unknown.
        for (player, discord) in [(kiki, "1"), (rex, "2"), (mona, "3"), (lumi, "4")] {
            sqlx::query(
                "INSERT INTO player_identities (provider, external_id, player_id, username)
                 VALUES ('discord', $1, $2, $1)",
            )
            .bind(discord)
            .bind(player)
            .execute(&pool)
            .await
            .unwrap();
        }
        let elo = |discord: &str| match discord {
            "1" => Some(1500),
            "2" => Some(1900),
            "3" => Some(1590),
            "4" => Some(1580),
            _ => None,
        };
        switches::set(&pool, switches::RANKED_BY_SKILL, true, "test")
            .await
            .unwrap();
        let pairings = Pairings::default();
        for player in [kiki, rex] {
            assert!(
                ranked_queue::join(&pool, player, "game", "R4QE")
                    .await
                    .unwrap()
            );
        }
        ranked_queue::advance_by(&pool, &pairings, &[], &[], true, elo)
            .await
            .unwrap();
        // 400 apart: not before a window that wide, six minutes on.
        let mut conn = pool.acquire().await.unwrap();
        let now = read_by(&mut conn, &pairings, &[], elo).await.unwrap();
        let kiki_entry = entry(&now, "Kiki");
        assert_eq!((kiki_entry.state, kiki_entry.elo), ("waiting", Some(1500)));
        let [apart] = &kiki_entry.apart[..] else {
            panic!("Kiki kept apart from Rex");
        };
        assert_eq!(
            (apart.player.player_id, apart.why, apart.gap),
            (rex, "skill", Some(400))
        );
        assert!(apart.secs.is_some_and(|secs| (350..=360).contains(&secs)));
        // Somebody not in the queue is told of those they would meet.
        let told = |player| ranked_queue::waiting_by(&pool, player, &[], elo);
        assert_eq!(told(lumi).await.unwrap().0, 1);
        assert_eq!(told(sam).await.unwrap().0, 2);
        // Mona and Lumi join: the two closest are put together, though Kiki
        // waited longer and is within reach of both.
        for player in [mona, lumi] {
            assert!(
                ranked_queue::join(&pool, player, "game", "R4QE")
                    .await
                    .unwrap()
            );
        }
        ranked_queue::advance_by(&pool, &pairings, &[], &[], true, elo)
            .await
            .unwrap();
        let now = read_by(&mut conn, &pairings, &[], elo).await.unwrap();
        let offer = entry(&now, "Mona").offer.as_ref().expect("Mona's offer");
        assert_eq!(offer.opponent.as_ref().map(|who| who.player_id), Some(lumi));
        assert_eq!(entry(&now, "Kiki").state, "waiting");
        // Switched off: no ELOs, the longest waiting first.
        switches::set(&pool, switches::RANKED_BY_SKILL, false, "test")
            .await
            .unwrap();
        ranked_queue::advance_by(&pool, &pairings, &[], &[], true, elo)
            .await
            .unwrap();
        let now = read_by(&mut conn, &pairings, &[], elo).await.unwrap();
        let kiki_entry = entry(&now, "Kiki");
        assert_eq!(kiki_entry.elo, None);
        let offer = kiki_entry.offer.as_ref().expect("Kiki's offer");
        assert_eq!(offer.opponent.as_ref().map(|who| who.player_id), Some(rex));
    }

    fn kinds(queue: &Queue) -> Vec<String> {
        queue
            .events
            .iter()
            .map(|event| {
                let json = serde_json::to_value(event).unwrap();
                let kind = json["kind"].as_str().unwrap().to_owned();
                match json.get("outcome").and_then(|outcome| outcome.as_str()) {
                    Some(outcome) => format!("{kind} {outcome}"),
                    None => kind,
                }
            })
            .collect()
    }

    #[sqlx::test]
    async fn the_queue_shows_who_waits_what_holds_them_and_what_happened(pool: PgPool) {
        let made = players(&pool, &["Kiki", "Rex", "Mona", "Lumi"]).await;
        let [(kiki, _), (rex, _), (mona, _), (lumi, lumi_profile)] = made[..] else {
            panic!("four players");
        };
        let pairings = Pairings::default();
        for (player, via) in [(kiki, "launcher"), (rex, "game"), (mona, "game")] {
            assert!(
                ranked_queue::join(&pool, player, via, "R4QE")
                    .await
                    .unwrap()
            );
        }
        // Mona plays a friend: not offered.
        sqlx::query(
            "UPDATE players SET activity = 'match', match_kind = 'friends' WHERE player_id = $1",
        )
        .bind(mona)
        .execute(&pool)
        .await
        .unwrap();
        ranked_queue::advance(&pool, &pairings, &[], &[], true)
            .await
            .unwrap();
        assert_eq!(
            ranked_queue::answer(&pool, kiki, true).await.unwrap(),
            ranked_queue::Answered::Accepted { going: false }
        );
        // Lumi blocked Mona, and is in the game's own matchmaking.
        assert!(
            ranked_queue::join(&pool, lumi, "notice", "R4QP")
                .await
                .unwrap()
        );
        sqlx::query("INSERT INTO blocks (player_id, blocked_id) VALUES ($1, $2)")
            .bind(lumi)
            .bind(mona)
            .execute(&pool)
            .await
            .unwrap();

        let now = queue(&pool, &pairings, &[lumi_profile]).await;
        let names: Vec<&str> = now
            .entries
            .iter()
            .map(|entry| entry.player.name.as_str())
            .collect();
        assert_eq!(names, ["Kiki", "Rex", "Mona", "Lumi"]); // The longest waiting first.
        let kiki_entry = entry(&now, "Kiki");
        assert_eq!(
            (kiki_entry.state, kiki_entry.via.as_str()),
            ("offered", "launcher")
        );
        assert_eq!(kiki_entry.held, None);
        let offer = kiki_entry.offer.as_ref().unwrap();
        assert_eq!(offer.opponent.as_ref().map(|who| who.player_id), Some(rex));
        assert!(offer.accepted && !offer.opponent_accepted);
        assert!((1..=OFFER_SECS).contains(&offer.expires_in));
        assert!(!offer.arrived && !offer.met);
        let rex_entry = entry(&now, "Rex");
        let offer = rex_entry.offer.as_ref().unwrap();
        assert_eq!(offer.opponent.as_ref().map(|who| who.player_id), Some(kiki));
        assert!(!offer.accepted && offer.opponent_accepted);
        let mona_entry = entry(&now, "Mona");
        assert_eq!(
            (mona_entry.state, mona_entry.held),
            ("waiting", Some("match"))
        );
        assert_eq!(mona_entry.match_kind.as_deref(), Some("friends"));
        let lumi_entry = entry(&now, "Lumi");
        assert_eq!(
            (lumi_entry.held, lumi_entry.game.as_str()),
            (Some("online"), "R4QP")
        );
        assert_eq!(lumi_entry.player.profile_id, Some(lumi_profile));
        // Kept apart both ways, whoever blocked.
        for (one, other) in [(mona_entry, lumi), (lumi_entry, mona)] {
            let [apart] = &one.apart[..] else {
                panic!("{:?} kept apart from one", one.player);
            };
            assert_eq!(
                (apart.player.player_id, apart.why, apart.secs),
                (other, "blocked", None)
            );
        }
        assert_eq!(
            kinds(&now),
            [
                "joined", "accepted", "offered", "joined", "joined", "joined"
            ]
        );

        // Rex declines: he leaves; Kiki waits again, told, and is kept apart
        // from Lumi after an offer that failed between them before.
        ranked_queue::answer(&pool, rex, false).await.unwrap();
        sqlx::query(
            "UPDATE ranked_queue SET avoid_id = $2, avoid_until = now() + interval '200 seconds'
             WHERE player_id = $1 AND ended_at IS NULL",
        )
        .bind(kiki)
        .bind(lumi)
        .execute(&pool)
        .await
        .unwrap();
        let now = queue(&pool, &pairings, &[]).await;
        assert_eq!(now.entries.len(), 3);
        let kiki_entry = entry(&now, "Kiki");
        assert_eq!(kiki_entry.state, "waiting");
        assert_eq!(kiki_entry.notice.as_deref(), Some("opponent_gone"));
        let [apart] = &kiki_entry.apart[..] else {
            panic!("Kiki kept apart from Lumi");
        };
        assert_eq!((apart.player.player_id, apart.why), (lumi, "failed"));
        assert!(apart.secs.is_some_and(|secs| (190..=200).contains(&secs)));
        assert_eq!(entry(&now, "Lumi").held, None);
        let events = kinds(&now);
        assert_eq!(events.len(), 8);
        assert!(events[..2].contains(&"left declined".to_owned()));
        assert!(events[..2].contains(&"offer_ended declined".to_owned()));
    }

    #[sqlx::test]
    async fn a_played_offer_is_one_event_and_old_stays_are_gone(pool: PgPool) {
        let made = players(&pool, &["Toad", "Pyro"]).await;
        let [(toad, _), (pyro, _)] = made[..] else {
            panic!("two players");
        };
        // Their offer's match an hour ago, and a stay two days ago. (A
        // statement doesn't see the rows its WITH inserts: one each.)
        let stay = |player: i64,
                    via: &'static str,
                    joined: &'static str,
                    ended: &'static str,
                    outcome: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "INSERT INTO ranked_queue (player_id, via, game, joined_at, ended_at, outcome)
                     VALUES ($1, $2, 'R4QE', now() - $3::INTERVAL, now() - $4::INTERVAL, $5)
                     RETURNING entry_id",
                )
                .bind(player)
                .bind(via)
                .bind(joined)
                .bind(ended)
                .bind(outcome)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        let first = stay(toad, "game", "70 minutes", "60 minutes", "played").await;
        let second = stay(pyro, "launcher", "65 minutes", "60 minutes", "played").await;
        stay(toad, "game", "50 hours", "49 hours", "left").await;
        let offer: i64 = sqlx::query_scalar(
            "INSERT INTO ranked_offers (first_entry, second_entry, offered_at, first_accepted_at,
                                        second_accepted_at, going_at, ended_at, outcome)
             VALUES ($1, $2, now() - interval '64 minutes', now() - interval '64 minutes',
                     now() - interval '63 minutes', now() - interval '63 minutes',
                     now() - interval '60 minutes', 'played')
             RETURNING offer_id",
        )
        .bind(first)
        .bind(second)
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE ranked_queue SET offer_id = $1 WHERE entry_id IN ($2, $3)")
            .bind(offer)
            .bind(first)
            .bind(second)
            .execute(&pool)
            .await
            .unwrap();
        let now = queue(&pool, &Pairings::default(), &[]).await;
        assert!(now.entries.is_empty());
        assert_eq!(
            kinds(&now),
            [
                "offer_ended played",
                "going",
                "accepted",
                "accepted",
                "offered",
                "joined",
                "joined"
            ]
        );
        let mut conn = pool.acquire().await.unwrap();
        assert_eq!(queued(&mut conn).await.unwrap(), 0);
    }
}
