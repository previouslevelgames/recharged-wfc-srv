//! A competitive set's live state, for diagnosing (docs/install.md,
//! "Diagnosing a set"): the set as the database has it, how the server keeps
//! its games for RANKED (and any game of a player that another replaced),
//! each player's heartbeat, Ready to play! and game calls, their WFC
//! profiles with their logins and master-server sessions, the reports, and
//! the matchmaking events of those profiles since the set began: searches
//! and what they found, match commands and whether they reached their game,
//! NAT negotiations.

use std::collections::HashMap;

use serde::Serialize;
use sqlx::PgPool;
use time::OffsetDateTime;

use crate::{
    activity::{Activity, Event, What},
    gpcm::Gpcm,
    master::Master,
    pairing::{Pairings, View},
};

#[derive(Serialize)]
pub struct Timeline {
    set: Set,
    /// How the server keeps the set's games for RANKED (in memory).
    pairing: View,
    /// The challenger, the challenged, then in a set of parties their online
    /// partners (docs/profiles.md, "Sets of a party"). In a co-op set, the
    /// party's leader and partner, together against the CPU.
    sides: Vec<Side>,
    reports: Vec<Report>,
    /// The matchmaking events of the players' WFC profiles since the set
    /// began, the latest first.
    events: Vec<Event>,
    #[serde(with = "time::serde::rfc3339")]
    now: OffsetDateTime,
}

#[derive(Serialize)]
struct Set {
    id: i64,
    state: String,
    rule_set: String,
    random: bool,
    rematch_of: Option<i64>,
    winner: Option<i64>,
    /// A co-op set (docs/profiles.md, "Co-op against the CPU"): `co-op vs CPU
    /// (<skill>)`, its two players on one side; none for a set between sides.
    #[serde(skip_serializing_if = "Option::is_none")]
    coop: Option<String>,
    /// A finished co-op set's result: `players`, `cpu` or `draw`.
    #[serde(skip_serializing_if = "Option::is_none")]
    coop_result: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
    /// Both players ready: the games went to RANKED.
    #[serde(with = "time::serde::rfc3339::option")]
    go_at: Option<OffsetDateTime>,
    /// The games found each other.
    #[serde(with = "time::serde::rfc3339::option")]
    playing_at: Option<OffsetDateTime>,
    /// The player who gave the set up, which the other won.
    forfeited_by: Option<i64>,
    #[serde(with = "time::serde::rfc3339::option")]
    forfeited_at: Option<OffsetDateTime>,
}

#[derive(Serialize)]
struct Side {
    player_id: i64,
    name: String,
    /// The leader whose online partner the player is; they press no Ready to
    /// play!.
    #[serde(skip_serializing_if = "Option::is_none")]
    partner_of: Option<i64>,
    /// The player's launcher's or game's last request.
    #[serde(with = "time::serde::rfc3339::option")]
    heartbeat_at: Option<OffsetDateTime>,
    /// Ready to play!
    #[serde(with = "time::serde::rfc3339::option")]
    ready_at: Option<OffsetDateTime>,
    /// The set's game's last call saying it is ready (also refused ones).
    #[serde(with = "time::serde::rfc3339::option")]
    game_called_at: Option<OffsetDateTime>,
    /// The latest bound first.
    profiles: Vec<Profile>,
}

#[derive(Serialize)]
struct Profile {
    profile_id: i32,
    /// The release, from the profile's `gsbrcd`.
    game: String,
    mii: Option<String>,
    /// Logged in to WFC (GPCM) now: from where.
    logged_in_from: Option<String>,
    /// Its game's master-server session, while it sends heartbeats.
    session: Option<Session>,
}

#[derive(Serialize)]
struct Session {
    address: String,
    /// `localip0` and `localport`.
    local_address: Option<String>,
    /// `dwc_mtype` (0: a ranked search); none before matchmaking.
    match_type: Option<u8>,
    /// `dwc_mresv`: the profile it reserved a place with.
    reserved_with: Option<i32>,
    /// Whether it answered the challenge.
    listed: bool,
    /// Seconds since its last heartbeat.
    quiet_secs: f64,
}

#[derive(Serialize)]
struct Report {
    player_id: i64,
    #[serde(with = "time::serde::rfc3339")]
    reported_at: OffsetDateTime,
    games: serde_json::Value,
}

/// Set `id`'s timeline; `None` for no such set.
pub async fn timeline(
    pool: &PgPool,
    gpcm: &Gpcm,
    master: &Master,
    activity: &Activity,
    pairings: &Pairings,
    id: i64,
) -> Result<Option<Timeline>, sqlx::Error> {
    let Some(set) = sqlx::query!(
        "SELECT match_id, state, home, away, rule_set, random, rematch_of, winner,
                created_at, updated_at, go_at, playing_at, forfeited_by, forfeited_at,
                home_ready_at, away_ready_at, home_game_ready_at, away_game_ready_at,
                home_partner, away_partner, home_partner_game_ready_at, away_partner_game_ready_at,
                CASE WHEN coop THEN rules::jsonb ->> 'skill' END AS coop_skill, coop_result
         FROM matches WHERE match_id = $1",
        id,
    )
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    // Each player: the leaders, then the partners.
    let seats = [
        (set.home, None, set.home_ready_at, set.home_game_ready_at),
        (set.away, None, set.away_ready_at, set.away_game_ready_at),
    ]
    .into_iter()
    .chain(set.home_partner.map(|partner| {
        (
            partner,
            Some(set.home),
            None,
            set.home_partner_game_ready_at,
        )
    }))
    .chain(set.away_partner.map(|partner| {
        (
            partner,
            Some(set.away),
            None,
            set.away_partner_game_ready_at,
        )
    }))
    .collect::<Vec<_>>();
    let player_ids: Vec<i64> = seats.iter().map(|seat| seat.0).collect();
    let players: HashMap<i64, (String, Option<OffsetDateTime>)> = sqlx::query!(
        "SELECT player_id, display_name, heartbeat_at FROM players WHERE player_id = ANY($1)",
        &player_ids,
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| (row.player_id, (row.display_name, row.heartbeat_at)))
    .collect();
    let bound = sqlx::query!(
        "SELECT player_wfc_profiles.player_id, profiles.profile_id, profiles.gsbrcd,
                profiles.ingamesn
         FROM player_wfc_profiles JOIN profiles USING (profile_id)
         WHERE player_wfc_profiles.player_id = ANY($1)
         ORDER BY player_wfc_profiles.bound_at DESC",
        &player_ids,
    )
    .fetch_all(pool)
    .await?;
    let reports = sqlx::query!(
        "SELECT player_id, games, reported_at FROM match_reports
         WHERE match_id = $1 ORDER BY reported_at",
        id,
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| Report {
        player_id: row.player_id,
        reported_at: row.reported_at,
        games: serde_json::from_str(&row.games).unwrap_or_default(),
    })
    .collect();

    // Each profile's freshest session.
    let sessions = master.sessions();
    let session_of = |profile_id: i32| {
        let pid = profile_id.to_string();
        sessions
            .iter()
            .filter(|(_, session)| session.field("dwc_pid") == Some(pid.as_str()))
            .min_by_key(|(_, session)| session.quiet_for())
    };
    let mut addresses: HashMap<String, i32> = HashMap::new();
    let mut sides = Vec::new();
    for (player_id, partner_of, ready_at, game_called_at) in seats {
        let (name, heartbeat_at) = players.get(&player_id).cloned().unwrap_or_default();
        let profiles = bound
            .iter()
            .filter(|row| row.player_id == player_id)
            .map(|row| {
                let session = session_of(row.profile_id).map(|(address, session)| {
                    addresses.insert(address.to_string(), row.profile_id);
                    Session {
                        address: address.to_string(),
                        local_address: session
                            .field("localip0")
                            .zip(session.field("localport"))
                            .map(|(ip, port)| format!("{ip}:{port}")),
                        match_type: session
                            .field("dwc_mtype")
                            .and_then(|value| value.parse().ok()),
                        reserved_with: session
                            .field("dwc_mresv")
                            .and_then(|value| value.parse().ok()),
                        listed: session.listed,
                        quiet_secs: session.quiet_for().as_secs_f64(),
                    }
                });
                Profile {
                    profile_id: row.profile_id,
                    game: row.gsbrcd.chars().take(4).collect(),
                    mii: row.ingamesn.clone(),
                    logged_in_from: gpcm
                        .logged_in_from(row.profile_id)
                        .map(|address| address.to_string()),
                    session,
                }
            })
            .collect();
        sides.push(Side {
            player_id,
            name,
            partner_of,
            heartbeat_at,
            ready_at,
            game_called_at,
            profiles,
        });
    }

    // The events of the players' profiles since the set began; a
    // negotiation's games by the profile of the session at their address.
    let profiles: Vec<i32> = bound.iter().map(|row| row.profile_id).collect();
    let ours = |profile: &Option<i32>| profile.is_some_and(|profile| profiles.contains(&profile));
    let events = activity
        .events()
        .into_iter()
        .filter(|event| event.last_at >= set.created_at)
        .filter_map(|mut event| {
            let involved = match &mut event.what {
                What::Search { profile_id, .. } => ours(profile_id),
                What::Command { from, to, .. } => ours(from) || ours(to),
                What::Negotiation { games, .. } => {
                    for party in games.iter_mut() {
                        party.profile_id = addresses.get(&party.address).copied();
                    }
                    games.iter().any(|party| ours(&party.profile_id))
                }
            };
            involved.then_some(event)
        })
        .collect();

    Ok(Some(Timeline {
        set: Set {
            id: set.match_id,
            state: set.state,
            rule_set: set.rule_set,
            random: set.random,
            rematch_of: set.rematch_of,
            winner: set.winner,
            coop: set
                .coop_skill
                .map(|skill| format!("co-op vs CPU ({skill})")),
            coop_result: set.coop_result,
            created_at: set.created_at,
            updated_at: set.updated_at,
            go_at: set.go_at,
            playing_at: set.playing_at,
            forfeited_by: set.forfeited_by,
            forfeited_at: set.forfeited_at,
        },
        pairing: pairings.view(id),
        sides,
        reports,
        events,
        now: OffsetDateTime::now_utc(),
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{nas::Tickets, pairing::Seat};

    #[sqlx::test]
    async fn a_set_of_parties_shows_its_partners(pool: PgPool) {
        // Mario (1) and Peach (2) against Bowser (3) and Wario (4); Wario's
        // game called first.
        sqlx::raw_sql(
            "INSERT INTO players (display_name) VALUES ('Mario'), ('Peach'), ('Bowser'), ('Wario');
             INSERT INTO matches (kind, state, home, away, rule_set, rules, rules_hash,
                                  home_partner, away_partner, away_partner_game_ready_at)
                 VALUES ('test', 'accepted', 1, 3, 'x', '{}', 'h', 2, 4, now())",
        )
        .execute(&pool)
        .await
        .unwrap();
        let gpcm = Gpcm::new(pool.clone(), Arc::new(Tickets::default()), Arc::default());
        let pairings = Pairings::default();
        pairings.ready(1, Seat::partner(1), [2, 2], 7, "R4QE");
        let timeline = timeline(
            &pool,
            &gpcm,
            &Master::default(),
            &Activity::default(),
            &pairings,
            1,
        )
        .await
        .unwrap()
        .unwrap();
        let sides: Vec<_> = timeline
            .sides
            .iter()
            .map(|side| {
                (
                    side.name.as_str(),
                    side.partner_of,
                    side.game_called_at.is_some(),
                )
            })
            .collect();
        assert_eq!(
            sides,
            [
                ("Mario", None, false),
                ("Bowser", None, false),
                ("Peach", Some(1), false),
                ("Wario", Some(3), true),
            ]
        );
        let pairing = serde_json::to_value(&timeline.pairing).unwrap();
        assert_eq!(pairing["sides"][1]["partner"]["ready"]["profile_id"], 7);
        assert_eq!(pairing["sides"][1]["ready"], serde_json::Value::Null);
        assert_eq!(
            serde_json::to_value(&timeline.set).unwrap().get("coop"),
            None
        );
    }

    #[sqlx::test]
    async fn a_co_op_set_is_marked_with_its_cpu(pool: PgPool) {
        // Mario leads, Peach is his partner; the CPU played at Legend and won.
        sqlx::raw_sql(
            r#"INSERT INTO players (display_name) VALUES ('Mario'), ('Peach');
               INSERT INTO matches (kind, state, home, away, rule_set, rules, rules_hash,
                                    coop, coop_result)
                   VALUES ('test', 'finished', 1, 2, 'x', '{"skill": "legend"}', 'h',
                           true, 'cpu')"#,
        )
        .execute(&pool)
        .await
        .unwrap();
        let gpcm = Gpcm::new(pool.clone(), Arc::new(Tickets::default()), Arc::default());
        let timeline = timeline(
            &pool,
            &gpcm,
            &Master::default(),
            &Activity::default(),
            &Pairings::default(),
            1,
        )
        .await
        .unwrap()
        .unwrap();
        let set = serde_json::to_value(&timeline.set).unwrap();
        assert_eq!(
            (&set["coop"], &set["coop_result"], &set["winner"]),
            (
                &serde_json::json!("co-op vs CPU (legend)"),
                &serde_json::json!("cpu"),
                &serde_json::Value::Null
            )
        );
        let names: Vec<_> = timeline
            .sides
            .iter()
            .map(|side| side.name.as_str())
            .collect();
        assert_eq!(names, ["Mario", "Peach"]);
    }
}
