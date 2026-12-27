//! The Matches page: the series Recharged builds report (docs/reports.md),
//! in progress first, then the newest; and a match's detail: both sides,
//! the games as each side saw them, the reports as they came, and whether
//! the NAT relay carried its games (src/relay_store.rs).

use serde::Serialize;
use sqlx::{PgConnection, PgPool};
use time::OffsetDateTime;

use super::page::snapshot;
use crate::{
    accounts,
    profiles::countries::Flag,
    relay_store::{self, Relayed},
    reports::{
        self,
        outcome::{self, Compared, Reporter},
        report::{Side, Teams},
    },
};

/// Matches listed, in progress first, then the newest.
const SHOWN: i64 = 100;

#[derive(Serialize)]
pub struct Matches {
    totals: Totals,
    matches: Vec<Listed>,
    /// The days the server keeps the NAT relay's matches: an older match
    /// shows none.
    relay_kept_days: i32,
}

#[derive(Serialize)]
pub struct Totals {
    matches: i64,
    in_progress: i64,
    finished: i64,
    disputed: i64,
    abandoned: i64,
    ranked: i64,
    /// Matches only one game reported: the other is a retail game, or its
    /// reports never came.
    one_sided: i64,
    #[serde(with = "time::serde::rfc3339::option")]
    last_report: Option<OffsetDateTime>,
}

/// A match as the list shows it.
#[derive(Serialize)]
pub struct Listed {
    id: i64,
    mode: String,
    release: String,
    best_of: i32,
    state: String,
    /// Once finished: `home` or `away`; none for a draw.
    winner: Option<String>,
    /// The side whose forfeit decided the match (the other won), and when.
    forfeited_by: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    forfeited_at: Option<OffsetDateTime>,
    home: Team,
    away: Team,
    /// Games won, of those that count.
    score: Teams<i32>,
    #[serde(with = "time::serde::rfc3339")]
    started_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    last_report_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    ended_at: Option<OffsetDateTime>,
    /// Whether the NAT relay carried a reporting side's game while the match
    /// ran.
    relayed: bool,
    /// Whether a game of it streams now or did lately (src/streams.rs).
    live: bool,
    /// Whether the Watch button is offered: the match is in progress and a
    /// game of it streams now, or one did lately and no side's game said the
    /// series ended, so the next one will. A series one side ended, waiting
    /// for the other side's reports, shows Replay instead.
    watch: bool,
    /// A side's game reported the series' end.
    #[serde(skip)]
    over: bool,
    /// The first game whose replay the server keeps: the list's Replay button
    /// plays the match from it. None before a game's file came.
    replay_game: Option<i32>,
    /// The games that count, with their goals, the first first.
    games: Vec<Goals>,
    /// While the match is played: the game under way and its goals so far,
    /// as a side's game last told them (Recharged 1.2's `score` reports).
    playing: Option<Goals>,
}

/// A game's number and its goals.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
struct Goals {
    number: i32,
    score: Teams<i32>,
}

#[derive(Serialize)]
struct Team {
    mii: String,
    /// The Recharged player the reporting profile is bound to.
    player: Option<String>,
    captain: String,
    /// As its own game saw them, else as the other did; empty when neither
    /// knew them.
    sidekicks: Vec<String>,
    /// The profile whose game reported this side; none when no game did.
    profile_id: Option<i32>,
    /// The release of the game that reported this side: a match may be
    /// played across two (Recharged 1.2).
    release: Option<String>,
}

/// A match with all the server knows of it.
#[derive(Serialize)]
pub struct Detail {
    #[serde(rename = "match")]
    summary: Listed,
    /// Home, then away.
    sides: Vec<SideDetail>,
    /// Each game with each side's view of it.
    games: Vec<Compared>,
    /// The reports, as they came.
    events: Vec<Event>,
    /// The NAT relay's matches of the reporting sides' profiles that ran
    /// while this one did, the first first: none when their games reached
    /// each other directly.
    relayed: Vec<Relayed>,
    /// The days the server keeps them: an older match shows none.
    relay_kept_days: i32,
    /// The games' desync dossiers, and where each game's two diverge
    /// (docs/reports.md, "Desync dossiers").
    desyncs: Vec<super::monitoring::Desync>,
    /// The days the server keeps them.
    dossiers_kept_days: i32,
    /// The games whose replay the server keeps, the first first.
    replays: Vec<KeptReplay>,
}

/// A game whose replay the server keeps: the side that sent it, its size and
/// steps, and when it came.
#[derive(Serialize)]
struct KeptReplay {
    game: i32,
    side: String,
    bytes: i32,
    steps: i32,
    #[serde(with = "time::serde::rfc3339")]
    received_at: OffsetDateTime,
}

#[derive(Serialize)]
struct SideDetail {
    side: Side,
    mii: String,
    /// The Recharged player the reporting profile is bound to.
    player: Option<String>,
    captain: String,
    /// The team's sidekicks: as its own game saw them, else as the other
    /// game did; empty when neither knew them.
    sidekicks: Vec<String>,
    /// The game that reported this side; none for a retail game.
    reporter: Option<ReporterView>,
}

#[derive(Serialize)]
struct ReporterView {
    profile_id: i32,
    /// The code a player of the match's release enters.
    friend_code: String,
    /// The series' start time in Unix seconds, by this game's clock.
    series: i64,
    /// The end's: `decided` or `abandoned`; none before it came.
    reason: Option<String>,
    /// Why the series ended, as the end said: `decided`, `desync`,
    /// `disconnect` or `offline`; none when it did not say.
    cause: Option<String>,
    /// The end said `cause: forfeit`: its player gave the match up.
    forfeit: bool,
    /// The build that reported, when it said.
    build: Option<String>,
    /// The operating system it ran on, when it said.
    os: Option<String>,
    /// When its game left WFC before its end, and how.
    #[serde(with = "time::serde::rfc3339::option")]
    left_at: Option<OffsetDateTime>,
    left_how: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    opened_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    last_report_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    ended_at: Option<OffsetDateTime>,
}

#[derive(Serialize)]
struct Event {
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
    side: String,
    event: String,
    /// A game's number.
    game: Option<i32>,
    /// The report's JSON as the game sent it.
    body: String,
}

/// What the streams tell of a match (src/streams.rs).
#[derive(Clone, Copy, Debug, Default)]
pub struct Streamed {
    /// A game of it streams now or did lately.
    pub lately: bool,
    /// A game of it streams now: its recording is not over.
    pub now: bool,
}

impl Listed {
    fn streamed(&mut self, streamed: Streamed) {
        self.live = streamed.lately;
        self.watch =
            self.state == "in_progress" && (streamed.now || (streamed.lately && !self.over));
    }
}

/// The list; `streamed` tells how each match's games stream.
pub async fn read(
    pool: &PgPool,
    streamed: impl Fn(i64) -> Streamed,
) -> Result<Matches, sqlx::Error> {
    reports::settle_idle(pool).await?;
    let mut tx = snapshot(pool).await?;
    let mut matches = Matches {
        totals: totals(&mut tx).await?,
        matches: listed(&mut tx, None, false, SHOWN).await?,
        relay_kept_days: relay_store::KEPT_DAYS,
    };
    tx.commit().await?;
    for listed in &mut matches.matches {
        listed.streamed(streamed(listed.id));
    }
    Ok(matches)
}

/// What a spectator's Recharged shows over a match it watches
/// (docs/reports.md, "Watching"): the players by name and flag, how many
/// games the match has and the goals of those played.
#[derive(Debug, PartialEq, Serialize)]
pub struct Spectated {
    #[serde(rename = "match")]
    id: i64,
    mode: String,
    best_of: i32,
    state: String,
    home: SpectatedSide,
    away: SpectatedSide,
    /// The games that count, with their goals, the first first.
    games: Vec<Goals>,
}

#[derive(Debug, PartialEq, Serialize)]
struct SpectatedSide {
    /// The Recharged player the side's profile is bound to, else its Mii.
    name: String,
    mii: String,
    /// The player's flag, as the menus show it; none for a profile bound to
    /// no player, or one who shows no flag.
    #[serde(flatten)]
    flag: Flag,
    /// In a set between parties, the side's online partner; left out for a
    /// side of one player, or of one with a local player 2.
    #[serde(skip_serializing_if = "Option::is_none")]
    partner: Option<SpectatedPartner>,
}

#[derive(Debug, PartialEq, Serialize)]
struct SpectatedPartner {
    /// The Recharged player.
    name: String,
    /// Their flag, as the side's.
    #[serde(flatten)]
    flag: Flag,
}

/// The match `match_id` as a spectator sees it, if there is one.
pub async fn spectated(pool: &PgPool, match_id: i64) -> Result<Option<Spectated>, sqlx::Error> {
    let mut tx = snapshot(pool).await?;
    let Some(summary) = listed(&mut tx, Some(match_id), false, 1).await?.pop() else {
        tx.commit().await?;
        return Ok(None);
    };
    let profiles: Vec<i32> = [summary.home.profile_id, summary.away.profile_id]
        .into_iter()
        .flatten()
        .collect();
    let flags = crate::profiles::players::flags_of_profiles(&mut *tx, &profiles).await?;
    // A set between parties: each side's partner, from the set the sides'
    // players led when the match was played (found as coop_online_match
    // finds a co-op set).
    let mut partners: std::collections::HashMap<String, SpectatedPartner> = sqlx::query!(
        r#"SELECT side.side, partner.display_name,
                  player_flag(partner.country_choice, partner.country, partner.home_nation) AS flag
           FROM online_matches m
           JOIN online_match_sides side ON side.match_id = m.match_id
           JOIN online_match_sides other ON other.match_id = m.match_id AND other.side <> side.side
           JOIN player_wfc_profiles bound ON bound.profile_id = side.profile_id
           JOIN player_wfc_profiles other_bound ON other_bound.profile_id = other.profile_id
           JOIN LATERAL (
               SELECT CASE WHEN s.home = bound.player_id THEN s.home_partner ELSE s.away_partner END AS partner
               FROM matches s
               WHERE ((s.home = bound.player_id AND s.away = other_bound.player_id)
                      OR (s.away = bound.player_id AND s.home = other_bound.player_id))
                 AND NOT s.coop
                 AND s.playing_at IS NOT NULL
                 AND s.playing_at <= coalesce(m.ended_at, now())
                 AND (s.state = 'accepted' OR s.updated_at >= m.started_at)
               ORDER BY s.playing_at DESC
               LIMIT 1) played ON true
           JOIN players partner ON partner.player_id = played.partner
           WHERE m.match_id = $1"#,
        match_id,
    )
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|row| {
        let partner = SpectatedPartner {
            name: row.display_name,
            flag: row.flag.into(),
        };
        (row.side, partner)
    })
    .collect();
    tx.commit().await?;
    let mut side = |team: Team, which: &str| SpectatedSide {
        name: team.player.unwrap_or_else(|| team.mii.clone()),
        flag: team
            .profile_id
            .and_then(|profile| flags.get(&profile).cloned())
            .unwrap_or_default(),
        mii: team.mii,
        partner: partners.remove(which),
    };
    Ok(Some(Spectated {
        id: summary.id,
        mode: summary.mode,
        best_of: summary.best_of,
        state: summary.state,
        home: side(summary.home, "home"),
        away: side(summary.away, "away"),
        games: summary.games,
    }))
}

impl Spectated {
    /// A match about to be played ([`reports::coming`]) as a spectator sees
    /// it, from what the Live page shows of it and its Miis.
    pub fn coming(playing: Playing, miis: Teams<String>) -> Self {
        let side = |side: PlayingSide, mii: String| SpectatedSide {
            name: side.name,
            mii,
            flag: side.flag,
            partner: None,
        };
        Self {
            id: playing.id,
            mode: playing.mode,
            best_of: playing.best_of,
            state: "coming".to_owned(),
            home: side(playing.sides.home, miis.home),
            away: side(playing.sides.away, miis.away),
            games: Vec::new(),
        }
    }
}

/// A match in progress as the launcher's Live page lists it
/// (docs/reports.md, "Live games").
#[derive(Clone, Debug, PartialEq)]
pub struct Playing {
    pub id: i64,
    pub mode: String,
    pub release: String,
    pub best_of: i32,
    pub started_at: OffsetDateTime,
    /// The WFC profiles of the sides whose games told of it.
    pub profiles: Teams<Option<i32>>,
    pub sides: Teams<PlayingSide>,
    /// Games won, of those that count.
    pub score: Teams<i32>,
    /// The game under way, and its goals so far.
    pub playing: Option<(i32, Teams<i32>)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlayingSide {
    /// The Recharged player the side's profile is bound to, else its Mii.
    pub name: String,
    /// The player's flag, as [`spectated`]'s.
    pub flag: Flag,
    pub captain: String,
    pub sidekicks: Vec<String>,
}

/// The matches in progress, the newest first, at most `limit`; with `only`,
/// those matches, in progress or not.
pub async fn playing(
    pool: &PgPool,
    only: Option<&[i64]>,
    limit: i64,
) -> Result<Vec<Playing>, sqlx::Error> {
    reports::settle_idle(pool).await?;
    let mut tx = snapshot(pool).await?;
    let mut listed_matches = Vec::new();
    match only {
        None => listed_matches = listed(&mut tx, None, true, limit).await?,
        Some(ids) => {
            for &id in ids.iter().take(limit as usize) {
                listed_matches.extend(listed(&mut tx, Some(id), false, 1).await?);
            }
        }
    }
    let profiles: Vec<i32> = listed_matches
        .iter()
        .flat_map(|listed| [listed.home.profile_id, listed.away.profile_id])
        .flatten()
        .collect();
    let flags = crate::profiles::players::flags_of_profiles(&mut *tx, &profiles).await?;
    tx.commit().await?;
    let side = |team: Team| PlayingSide {
        name: team.player.unwrap_or(team.mii),
        flag: team
            .profile_id
            .and_then(|profile| flags.get(&profile).cloned())
            .unwrap_or_default(),
        captain: team.captain,
        sidekicks: team.sidekicks,
    };
    Ok(listed_matches
        .into_iter()
        .map(|listed| Playing {
            id: listed.id,
            mode: listed.mode,
            release: listed.release,
            best_of: listed.best_of,
            started_at: listed.started_at,
            score: listed.score,
            playing: listed.playing.map(|goals| (goals.number, goals.score)),
            profiles: Teams {
                home: listed.home.profile_id,
                away: listed.away.profile_id,
            },
            sides: Teams {
                home: side(listed.home),
                away: side(listed.away),
            },
        })
        .collect())
}

pub async fn totals(conn: &mut PgConnection) -> Result<Totals, sqlx::Error> {
    sqlx::query_as!(
        Totals,
        r#"SELECT count(*) AS "matches!",
                  count(*) FILTER (WHERE state = 'in_progress') AS "in_progress!",
                  count(*) FILTER (WHERE state = 'finished') AS "finished!",
                  count(*) FILTER (WHERE state = 'disputed') AS "disputed!",
                  count(*) FILTER (WHERE state = 'abandoned') AS "abandoned!",
                  count(*) FILTER (WHERE mode = 'ranked') AS "ranked!",
                  count(*) FILTER (WHERE sides.reported = 1) AS "one_sided!",
                  max(last_report_at) AS last_report
           FROM online_matches
           JOIN (SELECT match_id, count(*) AS reported FROM online_match_sides GROUP BY match_id)
                sides USING (match_id)"#
    )
    .fetch_one(conn)
    .await
}

/// The match `match_id`, or the first `limit` matches (`in_progress`: of
/// those in progress).
async fn listed(
    conn: &mut PgConnection,
    match_id: Option<i64>,
    in_progress: bool,
    limit: i64,
) -> Result<Vec<Listed>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT m.match_id, m.mode, m.release, m.best_of, m.state, m.winner, m.home_mii,
                  m.away_mii, m.home_captain, m.away_captain, m.home_wins, m.away_wins,
                  m.started_at, m.last_report_at, m.ended_at, m.forfeited_at,
                  CASE m.forfeited_by WHEN home.profile_id THEN 'home'
                                      WHEN away.profile_id THEN 'away' END AS forfeited_by,
                  home.profile_id AS "home_profile?", away.profile_id AS "away_profile?",
                  home.release AS "home_release?", away.release AS "away_release?",
                  home.live_game AS home_live_game, home.live_home AS home_live_home,
                  home.live_away AS home_live_away, home.live_at AS home_live_at,
                  away.live_game AS away_live_game, away.live_home AS away_live_home,
                  away.live_away AS away_live_away, away.live_at AS away_live_at,
                  EXISTS (SELECT 1 FROM relay_sessions r
                          WHERE (r.first_profile IN (home.profile_id, away.profile_id)
                                 OR r.second_profile IN (home.profile_id, away.profile_id))
                            AND r.started_at <= m.last_report_at
                            AND (r.ended_at IS NULL OR r.ended_at >= m.started_at)) AS "relayed!",
                  (SELECT min(kept.game) FROM replays kept
                   WHERE kept.match_id = m.match_id AND kept.file IS NOT NULL) AS replay_game
           FROM online_matches m
           LEFT JOIN online_match_sides home ON home.match_id = m.match_id AND home.side = 'home'
           LEFT JOIN online_match_sides away ON away.match_id = m.match_id AND away.side = 'away'
           WHERE ($1::bigint IS NULL OR m.match_id = $1) AND (NOT $3 OR m.state = 'in_progress')
           ORDER BY (m.state <> 'in_progress'), m.started_at DESC
           LIMIT $2"#,
        match_id,
        limit,
        in_progress,
    )
    .fetch_all(&mut *conn)
    .await?;
    let profiles: Vec<i32> = rows
        .iter()
        .flat_map(|row| [row.home_profile, row.away_profile])
        .flatten()
        .collect();
    let players = crate::profiles::players::names_of_profiles(&mut *conn, &profiles).await?;
    let player = |profile: Option<i32>| profile.and_then(|profile| players.get(&profile).cloned());
    let ids: Vec<i64> = rows.iter().map(|row| row.match_id).collect();
    let reporters = reports::sides(conn, &ids).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let empty = Default::default();
            let views = |side: Side| {
                reporters
                    .get(&row.match_id)
                    .and_then(|sides| sides.get(side).as_ref())
                    .map_or(&empty, |reporter| &reporter.games)
            };
            let compared = outcome::compare(views(Side::Home), views(Side::Away));
            let side_sidekicks = |side: Side| {
                reporters
                    .get(&row.match_id)
                    .map(|reporters| sidekicks(reporters, side))
                    .unwrap_or_default()
            };
            let games: Vec<Goals> = compared
                .iter()
                .filter_map(|game| {
                    let view = game.counted()?;
                    Some(Goals {
                        number: game.number,
                        score: view.score,
                    })
                })
                .collect();
            // The game a side's game told last, while no side reported its
            // end yet.
            let reported = compared.iter().map(|game| game.number).max().unwrap_or(0);
            let told = |game: Option<i32>, home: Option<i32>, away: Option<i32>, at| {
                let goals = Goals {
                    number: game?,
                    score: Teams {
                        home: home?,
                        away: away?,
                    },
                };
                Some((at?, goals))
            };
            let playing = [
                told(
                    row.home_live_game,
                    row.home_live_home,
                    row.home_live_away,
                    row.home_live_at,
                ),
                told(
                    row.away_live_game,
                    row.away_live_home,
                    row.away_live_away,
                    row.away_live_at,
                ),
            ]
            .into_iter()
            .flatten()
            .filter(|(_, goals)| goals.number > reported)
            .max_by_key(|(at, _)| *at)
            .map(|(_, goals)| goals)
            .filter(|_| row.state == "in_progress");
            Listed {
                id: row.match_id,
                mode: row.mode,
                release: row.release,
                best_of: row.best_of,
                state: row.state,
                winner: row.winner,
                forfeited_by: row.forfeited_by,
                forfeited_at: row.forfeited_at,
                home: Team {
                    sidekicks: side_sidekicks(Side::Home),
                    mii: row.home_mii,
                    player: player(row.home_profile),
                    captain: row.home_captain,
                    profile_id: row.home_profile,
                    release: row.home_release,
                },
                away: Team {
                    sidekicks: side_sidekicks(Side::Away),
                    mii: row.away_mii,
                    player: player(row.away_profile),
                    captain: row.away_captain,
                    profile_id: row.away_profile,
                    release: row.away_release,
                },
                score: Teams {
                    home: row.home_wins,
                    away: row.away_wins,
                },
                started_at: row.started_at,
                last_report_at: row.last_report_at,
                ended_at: row.ended_at,
                relayed: row.relayed,
                live: false,
                watch: false,
                over: reporters.get(&row.match_id).is_some_and(|sides| {
                    Side::BOTH.iter().any(|&side| {
                        sides
                            .get(side)
                            .as_ref()
                            .is_some_and(|reporter| reporter.reason.is_some())
                    })
                }),
                replay_game: row.replay_game,
                games,
                playing,
            }
        })
        .collect())
}

/// The match `match_id`, if there is one.
/// The match `match_id`; `streamed` tells how its games stream.
pub async fn detail(
    pool: &PgPool,
    match_id: i64,
    streamed: impl Fn(i64) -> Streamed,
) -> Result<Option<Detail>, sqlx::Error> {
    reports::settle_idle(pool).await?;
    let mut tx = snapshot(pool).await?;
    let Some(mut summary) = listed(&mut tx, Some(match_id), false, 1).await?.pop() else {
        tx.commit().await?;
        return Ok(None);
    };
    summary.streamed(streamed(match_id));
    let reporters = reports::sides(&mut tx, &[match_id])
        .await?
        .remove(&match_id)
        .unwrap_or_default();
    let events = sqlx::query_as!(
        Event,
        r#"SELECT received_at AS at, side, event, game, body FROM online_match_events
           WHERE match_id = $1
           ORDER BY event_id"#,
        match_id,
    )
    .fetch_all(&mut *tx)
    .await?;
    let profiles: Vec<i32> = [summary.home.profile_id, summary.away.profile_id]
        .into_iter()
        .flatten()
        .collect();
    let relayed = relay_store::during(
        &mut tx,
        &profiles,
        summary.started_at,
        summary.last_report_at,
    )
    .await?;
    let desyncs = super::monitoring::desyncs(&mut tx, Some(match_id)).await?;
    let replays = sqlx::query_as!(
        KeptReplay,
        r#"SELECT game, side AS "side!", bytes AS "bytes!", steps AS "steps!",
                  received_at AS "received_at!"
           FROM replays WHERE match_id = $1 AND file IS NOT NULL
           ORDER BY game"#,
        match_id,
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    let empty = Default::default();
    let games = outcome::compare(
        reporters.home.as_ref().map_or(&empty, |home| &home.games),
        reporters.away.as_ref().map_or(&empty, |away| &away.games),
    );
    let sides = Side::BOTH
        .into_iter()
        .map(|side| {
            let team = match side {
                Side::Home => &summary.home,
                Side::Away => &summary.away,
            };
            SideDetail {
                side,
                mii: team.mii.clone(),
                player: team.player.clone(),
                captain: team.captain.clone(),
                sidekicks: sidekicks(&reporters, side),
                reporter: reporters.get(side).as_ref().map(|reporter| ReporterView {
                    profile_id: reporter.profile_id,
                    friend_code: accounts::friend_code(
                        reporter.profile_id,
                        team.release.as_deref().unwrap_or(&summary.release),
                    ),
                    series: reporter.series,
                    reason: reporter.reason.clone(),
                    cause: reporter.cause.clone(),
                    forfeit: reporter.forfeited_at.is_some(),
                    build: reporter.build.clone(),
                    os: reporter.os.clone(),
                    left_at: reporter.left_at,
                    left_how: reporter.left_how.clone(),
                    opened_at: reporter.opened_at,
                    last_report_at: reporter.last_report_at,
                    ended_at: reporter.ended_at,
                }),
            }
        })
        .collect();
    Ok(Some(Detail {
        summary,
        sides,
        games,
        events,
        relayed,
        relay_kept_days: relay_store::KEPT_DAYS,
        desyncs,
        dossiers_kept_days: reports::dossiers::KEPT_DAYS,
        replays,
    }))
}

/// `side`'s sidekicks: as its own game saw them, else as the other did.
fn sidekicks(reporters: &Teams<Option<Reporter>>, side: Side) -> Vec<String> {
    [reporters.get(side), reporters.get(side.other())]
        .into_iter()
        .flatten()
        .map(|reporter| reporter.sidekicks.get(side))
        .find(|sidekicks| !sidekicks.is_empty())
        .cloned()
        .unwrap_or_default()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use axum::{
        body::Body,
        extract::connect_info::MockConnectInfo,
        http::{Request, header},
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::{gpcm::Gpcm, reports::outcome::Status};

    /// Two games logged in from one address: Anosch's profile and Sam's.
    pub struct Games {
        pub pool: PgPool,
        pub gpcm: Arc<Gpcm>,
        pub anosch: i32,
        pub sam: i32,
    }

    impl Games {
        pub async fn new(pool: PgPool) -> Self {
            let gpcm = Arc::new(Gpcm::new(pool.clone(), Arc::default(), Arc::default()));
            let mut profiles = Vec::new();
            for (user_id, mii) in [(1, "Anosch"), (2, "Sam")] {
                accounts::log_in(&pool, user_id).await.unwrap();
                let profile =
                    accounts::profile_login(&pool, user_id, "R4QEaaaaaaa", Some(mii), "10.0.0.1")
                        .await
                        .unwrap();
                gpcm.fake_login(profile.profile_id, [10, 0, 0, 1].into());
                profiles.push(profile.profile_id);
            }
            Self {
                pool,
                gpcm,
                anosch: profiles[0],
                sam: profiles[1],
            }
        }

        /// A report of `profile_id`'s series `series`, its team at `side`.
        pub fn report(&self, profile_id: i32, series: i64, side: &str, event: &str) -> Value {
            let (mii, opponent) = if profile_id == self.anosch {
                ("Anosch", "Sam")
            } else {
                ("Sam", "Anosch")
            };
            json!({
                "profile_id": profile_id, "release": "R4QE", "event": event, "series": series,
                "mode": "ranked", "best_of": 3, "side": side, "mii": mii, "opponent_mii": opponent,
                "captains": {"home": "mario", "away": "bowser"},
                "sidekicks": {"home": ["toad", "toad", "boo"], "away": []},
            })
        }

        pub fn game(mut report: Value, number: i32, home: i32, away: i32) -> Value {
            report["event"] = json!("game");
            report["game"] = json!({
                "number": number, "score": {"home": home, "away": away},
                "captains": {"home": "mario", "away": "bowser"},
                "stadium": "the_palace", "ending": "normal", "seconds": 180,
            });
            report
        }

        /// Sends `report` as its game does. The match it went to.
        pub async fn send(&self, report: &Value) -> i64 {
            let app = reports::router(self.pool.clone(), self.gpcm.clone(), None, None).layer(
                MockConnectInfo(std::net::SocketAddr::from(([10, 0, 0, 1], 5000))),
            );
            let request = Request::post("/api/v1/wfc/reports")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(report.to_string()))
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            assert_eq!(response.status(), 200);
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let answer: Value = serde_json::from_slice(&body).unwrap();
            answer["match_id"].as_i64().unwrap()
        }
    }

    #[sqlx::test]
    async fn watch_is_offered_while_a_game_streams_or_between_games(pool: PgPool) {
        let games = Games::new(pool).await;
        // One series both sides still play, one that a side reported over
        // while the other's report is missing, and one finished.
        let mut pairs = Vec::new();
        for series in [100, 200] {
            let home = games
                .send(&games.report(games.anosch, series, "home", "start"))
                .await;
            let away = games
                .send(&games.report(games.sam, series + 1, "away", "start"))
                .await;
            assert_eq!(home, away);
            pairs.push(home);
        }
        let (playing, over) = (pairs[0], pairs[1]);
        let mut ended = games.report(games.anosch, 200, "home", "start");
        ended["event"] = json!("end");
        ended["reason"] = json!("decided");
        games.send(&ended).await;
        let (home, away) = (
            games.report(games.anosch, 300, "home", "start"),
            games.report(games.sam, 400, "away", "start"),
        );
        let finished = games.send(&home).await;
        games.send(&away).await;
        for number in [1, 2] {
            games.send(&Games::game(home.clone(), number, 2, 1)).await;
            games.send(&Games::game(away.clone(), number, 2, 1)).await;
        }

        let pool = &games.pool;
        let watched = |streamed: Streamed| async move {
            let page = read(pool, |_| streamed).await.unwrap();
            let mut watched: Vec<_> = page
                .matches
                .iter()
                .map(|listed| (listed.id, listed.live, listed.watch))
                .collect();
            watched.sort();
            watched
        };
        // Streamed a while ago: only the series nobody ended may go on.
        let lately = Streamed {
            lately: true,
            now: false,
        };
        assert_eq!(
            watched(lately).await,
            [
                (playing, true, true),
                (over, true, false),
                (finished, true, false)
            ]
        );
        // A game streams now: Watch, whatever a side reported.
        let now = Streamed {
            lately: true,
            now: true,
        };
        assert_eq!(
            watched(now).await,
            [
                (playing, true, true),
                (over, true, true),
                (finished, true, false)
            ]
        );
        assert!(
            watched(Streamed::default())
                .await
                .iter()
                .all(|&(_, live, watch)| !live && !watch)
        );
    }

    #[sqlx::test]
    async fn matches_in_progress_come_first_then_the_newest(pool: PgPool) {
        let games = Games::new(pool).await;
        // A finished match of both games, then one Anosch plays alone.
        let (home, away) = (
            games.report(games.anosch, 100, "home", "start"),
            games.report(games.sam, 200, "away", "start"),
        );
        let first = games.send(&home).await;
        assert_eq!(games.send(&away).await, first);
        for number in [1, 2] {
            games.send(&Games::game(home.clone(), number, 2, 1)).await;
            games.send(&Games::game(away.clone(), number, 2, 1)).await;
        }
        let alone = games
            .send(&games.report(games.anosch, 300, "away", "start"))
            .await;
        // Started earlier, but still in progress.
        sqlx::query!(
            "UPDATE online_matches SET started_at = started_at - interval '1 hour' WHERE match_id = $1",
            alone
        )
        .execute(&games.pool)
        .await
        .unwrap();

        let page = read(&games.pool, |_| Streamed::default()).await.unwrap();
        let listed: Vec<_> = page
            .matches
            .iter()
            .map(|listed| (listed.id, listed.state.as_str()))
            .collect();
        assert_eq!(listed, [(alone, "in_progress"), (first, "finished")]);
        let finished = &page.matches[1];
        assert_eq!(finished.winner.as_deref(), Some("home"));
        assert_eq!(finished.score, Teams { home: 2, away: 0 });
        assert_eq!(
            (finished.home.profile_id, finished.away.profile_id),
            (Some(games.anosch), Some(games.sam))
        );
        // Anosch's second match: Sam is known by name only.
        let alone = &page.matches[0];
        assert_eq!(
            (alone.home.mii.as_str(), alone.home.profile_id),
            ("Sam", None)
        );
        assert_eq!(
            (
                page.totals.matches,
                page.totals.in_progress,
                page.totals.finished
            ),
            (2, 1, 1)
        );
        assert_eq!((page.totals.ranked, page.totals.one_sided), (2, 1));
    }

    #[sqlx::test]
    async fn the_list_shows_each_games_goals_and_the_one_being_played(pool: PgPool) {
        let games = Games::new(pool).await;
        let home = games.report(games.anosch, 100, "home", "start");
        // Sam plays the European game.
        let mut away = games.report(games.sam, 200, "away", "start");
        away["release"] = json!("R4QP");
        let match_id = games.send(&home).await;
        assert_eq!(games.send(&away).await, match_id);
        games.send(&Games::game(home.clone(), 1, 3, 1)).await;
        games.send(&Games::game(away.clone(), 1, 3, 1)).await;
        let score = |mut report: Value, number: i32, home: i32, away: i32| {
            report["event"] = json!("score");
            report["game"] = json!({"number": number, "score": {"home": home, "away": away}});
            report
        };
        games.send(&score(home.clone(), 2, 0, 1)).await;
        games.send(&score(away.clone(), 2, 1, 1)).await;

        let listed = |page: &Matches| {
            let listed = &page.matches[0];
            (
                listed.games.clone(),
                listed.playing,
                listed.home.release.clone(),
                listed.away.release.clone(),
            )
        };
        let goals = |number, home, away| Goals {
            number,
            score: Teams { home, away },
        };
        let page = read(&games.pool, |_| Streamed::default()).await.unwrap();
        assert_eq!(
            listed(&page),
            (
                vec![goals(1, 3, 1)],
                // The last a game told.
                Some(goals(2, 1, 1)),
                Some("R4QE".into()),
                Some("R4QP".into())
            )
        );
        // Once a side reported the game's end, its goals are a game's.
        games.send(&Games::game(home.clone(), 2, 1, 2)).await;
        let page = read(&games.pool, |_| Streamed::default()).await.unwrap();
        assert_eq!(listed(&page).0, [goals(1, 3, 1), goals(2, 1, 2)]);
        assert_eq!(listed(&page).1, None);
        // The next game's first goal.
        games.send(&score(away.clone(), 3, 0, 1)).await;
        let page = read(&games.pool, |_| Streamed::default()).await.unwrap();
        assert_eq!(listed(&page).1, Some(goals(3, 0, 1)));

        // Each side's friend code is of its own release.
        let detail = detail(&games.pool, match_id, |_| Streamed::default())
            .await
            .unwrap()
            .unwrap();
        let codes: Vec<_> = detail
            .sides
            .iter()
            .map(|side| side.reporter.as_ref().unwrap().friend_code.clone())
            .collect();
        assert_eq!(
            codes,
            [
                accounts::friend_code(games.anosch, "R4QE"),
                accounts::friend_code(games.sam, "R4QP")
            ]
        );
    }

    #[sqlx::test]
    async fn a_match_shows_both_views_and_its_reports(pool: PgPool) {
        let games = Games::new(pool).await;
        let home = games.report(games.anosch, 100, "home", "start");
        let away = games.report(games.sam, 200, "away", "start");
        let match_id = games.send(&home).await;
        games.send(&away).await;
        games.send(&Games::game(home.clone(), 1, 3, 1)).await;
        games.send(&Games::game(away.clone(), 1, 1, 3)).await;
        games.send(&Games::game(home.clone(), 2, 1, 0)).await;

        let detail = detail(&games.pool, match_id, |_| Streamed::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.summary.state, "in_progress");
        let statuses: Vec<_> = detail
            .games
            .iter()
            .map(|game| (game.number, game.status))
            .collect();
        assert_eq!(statuses, [(1, Status::Disputed), (2, Status::OnlyHome)]);
        assert_eq!(detail.games[0].away.as_ref().unwrap().score.away, 3);

        let [home_side, away_side] = &detail.sides[..] else {
            panic!("two sides");
        };
        let reporter = home_side.reporter.as_ref().unwrap();
        assert_eq!((reporter.profile_id, reporter.series), (games.anosch, 100));
        assert_eq!(
            reporter.friend_code,
            accounts::friend_code(games.anosch, "R4QE")
        );
        assert_eq!(home_side.sidekicks, ["toad", "toad", "boo"]);
        // Sam's game did not know them; Anosch's knew none of Sam's team.
        assert!(away_side.sidekicks.is_empty());
        assert_eq!(
            (away_side.mii.as_str(), away_side.captain.as_str()),
            ("Sam", "bowser")
        );

        let events: Vec<_> = detail
            .events
            .iter()
            .map(|event| (event.side.as_str(), event.event.as_str(), event.game))
            .collect();
        assert_eq!(
            events,
            [
                ("home", "start", None),
                ("away", "start", None),
                ("home", "game", Some(1)),
                ("away", "game", Some(1)),
                ("home", "game", Some(2)),
            ]
        );
        let body: Value = serde_json::from_str(&detail.events[4].body).unwrap();
        assert_eq!(body["game"]["number"], 2);

        // The games whose replay the server keeps: not one only asked for.
        assert!(detail.replays.is_empty());
        assert_eq!(detail.summary.replay_game, None);
        sqlx::query(
            "INSERT INTO replays (match_id, game, side, file, bytes, steps, received_at)
             VALUES ($1, 1, 'away', '2026/11/x-1.msc', 300, 9150, now())",
        )
        .bind(match_id)
        .execute(&games.pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO replays (match_id, game) VALUES ($1, 2)")
            .bind(match_id)
            .execute(&games.pool)
            .await
            .unwrap();
        let detail = super::detail(&games.pool, match_id, |_| Streamed::default())
            .await
            .unwrap()
            .unwrap();
        let kept: Vec<_> = detail
            .replays
            .iter()
            .map(|kept| (kept.game, kept.side.as_str(), kept.bytes, kept.steps))
            .collect();
        assert_eq!(kept, [(1, "away", 300, 9150)]);
        assert_eq!(detail.summary.replay_game, Some(1));

        assert!(
            super::detail(&games.pool, match_id + 1, |_| Streamed::default())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[sqlx::test]
    async fn a_forfeit_shows_who_gave_the_match_up(pool: PgPool) {
        let games = Games::new(pool).await;
        let home = games.report(games.anosch, 100, "home", "start");
        let away = games.report(games.sam, 200, "away", "start");
        let match_id = games.send(&home).await;
        games.send(&away).await;
        let mut gave_up = home.clone();
        gave_up["event"] = json!("end");
        gave_up["reason"] = json!("abandoned");
        gave_up["cause"] = json!("forfeit");
        games.send(&gave_up).await;

        let detail = detail(&games.pool, match_id, |_| Streamed::default())
            .await
            .unwrap()
            .unwrap();
        let summary = &detail.summary;
        assert_eq!(
            (
                summary.state.as_str(),
                summary.winner.as_deref(),
                summary.forfeited_by.as_deref()
            ),
            ("finished", Some("away"), Some("home"))
        );
        assert!(summary.forfeited_at.is_some());
        let forfeits: Vec<_> = detail
            .sides
            .iter()
            .map(|side| side.reporter.as_ref().unwrap().forfeit)
            .collect();
        assert_eq!(forfeits, [true, false]);
        let reporter = detail.sides[0].reporter.as_ref().unwrap();
        assert_eq!(
            (reporter.reason.as_deref(), reporter.cause.as_deref()),
            (Some("abandoned"), None)
        );
    }

    #[sqlx::test]
    async fn a_match_shows_whether_the_relay_carried_it(pool: PgPool) {
        use crate::relay_store::tests::{opened, write};

        let games = Games::new(pool).await;
        let relayed = games
            .send(&games.report(games.anosch, 100, "home", "start"))
            .await;
        games
            .send(&games.report(games.sam, 200, "away", "start"))
            .await;
        // An earlier series of Anosch's, two hours ago.
        let direct = games
            .send(&games.report(games.anosch, 50, "home", "start"))
            .await;
        sqlx::query!(
            "UPDATE online_matches SET started_at = now() - interval '2 hours',
                                       last_report_at = now() - interval '110 minutes'
             WHERE match_id = $1",
            direct
        )
        .execute(&games.pool)
        .await
        .unwrap();
        // The relay has carried Sam's game for five minutes; the other
        // game's profile is unknown.
        let start = OffsetDateTime::now_utc() - time::Duration::minutes(5);
        write(&games.pool, vec![opened(9, [None, Some(games.sam)], start)]).await;

        let page = read(&games.pool, |_| Streamed::default()).await.unwrap();
        let listed: Vec<_> = page
            .matches
            .iter()
            .map(|listed| (listed.id, listed.relayed))
            .collect();
        assert_eq!(listed, [(relayed, true), (direct, false)]);
        let detail = detail(&games.pool, relayed, |_| Streamed::default())
            .await
            .unwrap()
            .unwrap();
        let [relaying] = &detail.relayed[..] else {
            panic!("one: {:?}", detail.relayed);
        };
        assert_eq!(
            (
                relaying.cookie.as_str(),
                relaying.games[1].mii_name.as_deref()
            ),
            ("00000009", Some("Sam"))
        );
        assert!(
            super::detail(&games.pool, direct, |_| Streamed::default())
                .await
                .unwrap()
                .unwrap()
                .relayed
                .is_empty()
        );
        // Sam's page links it to the match.
        let mut conn = games.pool.acquire().await.unwrap();
        let sams = relay_store::of_profile(&mut conn, games.sam, 10)
            .await
            .unwrap();
        assert_eq!(sams[0].match_id, Some(relayed));
    }

    #[sqlx::test]
    async fn a_match_shows_its_desync_dossiers(pool: PgPool) {
        use crate::reports::{
            dossiers::{self, tests::dossier},
            report::Side,
        };
        let games = Games::new(pool.clone()).await;
        let match_id = games
            .send(&games.report(games.anosch, 1, "home", "start"))
            .await;
        games
            .send(&games.report(games.sam, 2, "away", "start"))
            .await;
        let other = games
            .send(&games.report(games.anosch, 3, "home", "start"))
            .await;
        assert!(
            detail(&pool, match_id, |_| Streamed::default())
                .await
                .unwrap()
                .unwrap()
                .desyncs
                .is_empty()
        );

        let mut home = dossier(Side::Home);
        (home.profile_id, home.series) = (games.anosch, 1);
        dossiers::store(&pool, &home, &home.encode(), "203.0.113.4")
            .await
            .unwrap();
        let mut elsewhere = dossier(Side::Home);
        (elsewhere.profile_id, elsewhere.series) = (games.anosch, 3);
        dossiers::store(&pool, &elsewhere, &elsewhere.encode(), "203.0.113.4")
            .await
            .unwrap();

        let shown = detail(&pool, match_id, |_| Streamed::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(shown.desyncs.len(), 1, "its own, not the other match's");
        assert_eq!(shown.dossiers_kept_days, dossiers::KEPT_DAYS);
        assert_eq!(
            detail(&pool, other, |_| Streamed::default())
                .await
                .unwrap()
                .unwrap()
                .desyncs
                .len(),
            1
        );
    }

    #[sqlx::test]
    async fn the_page_settles_matches_that_went_quiet(pool: PgPool) {
        let games = Games::new(pool).await;
        let match_id = games
            .send(&games.report(games.anosch, 100, "home", "start"))
            .await;
        sqlx::query!(
            "UPDATE online_matches SET last_report_at = now() - interval '40 minutes'
             WHERE match_id = $1",
            match_id
        )
        .execute(&games.pool)
        .await
        .unwrap();
        let page = read(&games.pool, |_| Streamed::default()).await.unwrap();
        assert_eq!(page.matches[0].state, "abandoned");
        assert!(page.matches[0].ended_at.is_some());
    }
}
