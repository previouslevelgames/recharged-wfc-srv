//! Matches between two players (docs/profiles.md, "Matches" and "Sets"): a
//! challenge, its answer, both players' Ready to play!, the games meeting,
//! and what both games report. Readiness for meeting in RANKED is in
//! [`crate::pairing`]. A side may be a party of two (docs/profiles.md, "Sets
//! of a party"): its leader plays the set as above, and its online partner
//! only plays its games, with a game of their own. A party of two may also
//! play a set together against the game's CPU (docs/profiles.md, "Co-op
//! against the CPU"): its leader and partner are the set's two players.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use time::OffsetDateTime;

use super::rules::{RuleSet, Rules};
use crate::pairing::Seat;

/// A random challenge (a search's) waits this long for its answer; then the
/// search asks another player.
pub const RANDOM_ANSWER_SECS: i32 = 30;
/// A ready check waits this long for every computer's READY
/// (docs/profiles.md, "Ready checks"); then its set expires.
pub const READY_CHECK_SECS: i32 = 60;
/// The states of a match still to be played.
const OPEN: [&str; 2] = ["challenged", "accepted"];
/// The most games a report can hold: a series of 7.
const MAX_GAMES: usize = 7;
/// A player whose launcher or game made no request for this long has closed
/// Recharged: their sets without a report of theirs end (`dissolved`).
pub const HEARTBEAT_TIMEOUT_SECS: i32 = 60;
/// Both players were ready this long ago, and their games never met: the set
/// goes back to waiting for Ready to play!.
const GO_TIMEOUT_SECS: i32 = 300;
/// A game of a playing set last called this long ago, and neither player
/// reported: the set was broken off and ends (`dissolved`). A game says it
/// is ready every 10 seconds; this outlasts a call that failed while its
/// match goes on.
const GAME_GONE_SECS: i32 = 60;
/// After one report whose last game broke off, the other's game this quiet
/// won't report either: the set is settled from the one report, as below.
/// That match is over, so this needn't outlast a failed call.
const BROKEN_OFF_GONE_SECS: i32 = 25;
/// One player reported this long ago and the other never did (their games
/// disagreed on the series, or a report got lost): the set is settled from
/// the one report, or ends (`dissolved`) when nothing in it counts.
const ONE_REPORT_SECS: i32 = 300;
/// A game that broke off (a player left or lost the connection) counts, at
/// its score then, once this much of it was played and a goal was scored:
/// of its clock, or for a goal limit, of its goals by the leader.
const PLAYED_TO_COUNT: f64 = 1.0 / 3.0;

/// A match as it is stored.
#[derive(Clone, Debug, PartialEq)]
pub struct Match {
    pub id: i64,
    /// `challenged`, `accepted`, `declined`, `cancelled`, `expired`,
    /// `dissolved`, `finished` or `disputed`.
    pub state: String,
    /// The challenger.
    pub home: i64,
    /// The challenged.
    pub away: i64,
    pub rule_set: String,
    pub rules: Rules,
    pub rules_hash: String,
    /// Who won the series; none for a draw or before the result.
    pub winner: Option<i64>,
    pub created_at: OffsetDateTime,
    /// When the challenger and the challenged pressed Ready to play!.
    pub ready_at: [Option<OffsetDateTime>; 2],
    /// Both were ready: the launchers start the games.
    pub go_at: Option<OffsetDateTime>,
    /// The two games found each other in RANKED.
    pub playing_at: Option<OffsetDateTime>,
    /// The set this one plays again.
    pub rematch_of: Option<i64>,
    /// The server sent the challenge for the challenger's search for a
    /// random opponent ([`super::search`]).
    pub random: bool,
    /// The player who gave the set up while it was playing ([`forfeit`]):
    /// it is `finished`, won by the other.
    pub forfeited_by: Option<i64>,
    pub forfeited_at: Option<OffsetDateTime>,
    /// The tournament set it plays ([`super::tournaments`]).
    pub tournament_set: Option<i64>,
    /// The set's turn: the player who drafts first in its games (and whose
    /// side follows from it). A challenge's challenger; a rematch's the other
    /// player than in the set it plays again, who picks its stadium too.
    /// None for tournament sets and sets from before turns.
    pub first_pick: Option<i64>,
    /// The online partners of the challenger and the challenged, when their
    /// side is a party of two: each plays the set's games from their own
    /// computer, while their leader (`home`, `away`) answers, gets ready,
    /// reports and forfeits for the side.
    pub partners: [Option<i64>; 2],
    /// A co-op set: `home`, a party's leader, and `away`, its partner, play
    /// on one side against the game's CPU, at the rules' skill. It has no
    /// winner: [`Match::coop_result`] says how it went.
    pub coop: bool,
    /// A finished co-op set's result: `players` (the two won more of the
    /// games that count), `cpu` or `draw`.
    pub coop_result: Option<String>,
    /// A set started with a ready check (docs/profiles.md, "Ready checks"):
    /// it stays `challenged` until every computer of it answered READY.
    pub ready_check: bool,
    /// When the partners answered READY in the set's ready check, as
    /// `ready_at` the leaders.
    pub partner_ready_at: [Option<OffsetDateTime>; 2],
    /// Who ended the set before it went: declined it, or called it off.
    pub ended_by: Option<i64>,
    /// Two players against one (docs/profiles.md, "Two against one").
    pub uneven: bool,
    /// Anyone may watch its games and their replays (docs/profiles.md,
    /// "Viewable sets"): the challenger asked for it and everybody who
    /// answered agreed; while `challenged`, nobody has said no so far.
    pub viewable: bool,
}

/// A player's side of a set as the parties stand
/// ([`super::parties::Parties::side`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Side {
    /// Their online partner in their party of two, if any.
    pub partner: Option<i64>,
    /// 2 with the partner or a local player 2, else 1.
    pub players: u8,
}

/// A player's [`Side`].
pub type SideOf<'a> = &'a (dyn Fn(i64) -> Side + Sync);

/// The online partners of `home`'s and `away`'s sides, and whether the sides
/// have different numbers of players.
fn sides(side_of: SideOf<'_>, [home, away]: [i64; 2]) -> ([Option<i64>; 2], bool) {
    let [home, away] = [side_of(home), side_of(away)];
    ([home.partner, away.partner], home.players != away.players)
}

impl Match {
    /// The side of `player_id`: 0 the challenger, 1 the challenged. Only the
    /// two leaders have one: a partner has no say in the set.
    pub fn side(&self, player_id: i64) -> Option<usize> {
        if player_id == self.home {
            Some(0)
        } else if player_id == self.away {
            Some(1)
        } else {
            None
        }
    }

    /// The side `player_id` plays on: their own as a leader, their leader's
    /// as a partner.
    pub fn member_side(&self, player_id: i64) -> Option<usize> {
        self.side(player_id).or_else(|| {
            self.partners
                .iter()
                .position(|&partner| partner == Some(player_id))
        })
    }

    /// Whether `player_id` is one of the set's partners.
    pub fn is_partner(&self, player_id: i64) -> bool {
        self.side(player_id).is_none() && self.member_side(player_id).is_some()
    }

    /// The leader of `side`: the challenger (0) or the challenged (1).
    pub fn leader(&self, side: usize) -> i64 {
        if side == 0 { self.home } else { self.away }
    }

    /// The games each side plays the set with: 2 with an online partner,
    /// else 1 (a local player 2 plays at its player's computer).
    pub fn set_games(&self) -> [usize; 2] {
        self.partners
            .map(|partner| 1 + usize::from(partner.is_some()))
    }

    pub fn opponent(&self, player_id: i64) -> i64 {
        if player_id == self.home {
            self.away
        } else {
            self.home
        }
    }

    pub fn is_open(&self) -> bool {
        OPEN.contains(&self.state.as_str())
    }

    /// The computers a ready check asks, each with its player, its side (0
    /// the challenger's, 1 the challenged; a co-op set's both 0) and when it
    /// answered READY: the leaders first, then the partners. A local player
    /// 2 plays at their player's computer, which answers for both.
    pub fn computers(&self) -> Vec<(i64, usize, Option<OffsetDateTime>)> {
        let away_side = usize::from(!self.coop);
        let mut computers = vec![
            (self.home, 0, self.ready_at[0]),
            (self.away, away_side, self.ready_at[1]),
        ];
        for side in 0..2 {
            if let Some(partner) = self.partners[side] {
                computers.push((partner, side, self.partner_ready_at[side]));
            }
        }
        computers
    }

    /// Whether every computer of the set's ready check answered READY.
    pub fn all_ready(&self) -> bool {
        self.computers()
            .iter()
            .all(|&(_, _, ready)| ready.is_some())
    }

    /// Every player of the set: the leaders (a co-op set's leader and
    /// partner) and the partners.
    fn players(&self) -> Vec<i64> {
        self.computers()
            .iter()
            .map(|&(player, _, _)| player)
            .collect()
    }

    /// Where the set is (docs/profiles.md, "Sets"): `invited`, `open`, `go`,
    /// `playing`, `finished`, `disputed` or `dissolved` (then the state says
    /// why).
    pub fn stage(&self) -> &'static str {
        match self.state.as_str() {
            "challenged" => "invited",
            "accepted" if self.playing_at.is_some() => "playing",
            "accepted" if self.go_at.is_some() => "go",
            "accepted" => "open",
            "finished" => "finished",
            "disputed" => "disputed",
            _ => "dissolved",
        }
    }
}

/// One game as a player's game saw it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Game {
    pub my_score: u32,
    pub opponent_score: u32,
    pub my_captain: String,
    pub opponent_captain: String,
    pub stadium: String,
    /// The game broke off at this score (a player left or lost the
    /// connection): the series' last game. Older games don't say.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
    /// How much of a broken-off game was played, 0 to 1 (of its clock).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub played: Option<f32>,
    /// What the game's results screen shows of each team besides the goals
    /// (Recharged 1.2 from 2026-12-03 on): both or neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub my_stats: Option<TeamStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opponent_stats: Option<TeamStats>,
}

/// A team's numbers on the game's results screen, as the game counted them:
/// shots on goal, Skillshots tried, hits, steals, Mega Strikes tried and
/// scored, and how long it had the ball (hundredths of a second, the game's
/// unit: the screen shows each team's share).
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TeamStats {
    pub shots_on_goal: u32,
    pub skillshots: u32,
    pub hits: u32,
    pub steals: u32,
    pub mega_strikes: u32,
    pub mega_strike_goals: u32,
    pub possession: u32,
}

impl TeamStats {
    /// Whether the numbers could be a game's: no more Mega Strike goals than
    /// tries, counts below 1000 and the ball held for less than an hour.
    fn plausible(&self) -> bool {
        let counts = [
            self.shots_on_goal,
            self.skillshots,
            self.hits,
            self.steals,
            self.mega_strikes,
            self.mega_strike_goals,
        ];
        counts.iter().all(|&count| count < 1000)
            && self.mega_strike_goals <= self.mega_strikes
            && self.possession < 360_000
    }
}

impl Game {
    /// The same game as the opponent saw it.
    fn mirrored(&self) -> Self {
        Self {
            my_score: self.opponent_score,
            opponent_score: self.my_score,
            my_captain: self.opponent_captain.clone(),
            opponent_captain: self.my_captain.clone(),
            stadium: self.stadium.clone(),
            interrupted: self.interrupted,
            played: self.played,
            my_stats: self.opponent_stats,
            opponent_stats: self.my_stats,
        }
    }

    /// Whether two reports saw the same game: the same score, captains and
    /// stadium, and both a broken-off game or not (how much of it was played
    /// differs a little between the machines' clocks; the stats, which older
    /// games don't send, don't count).
    fn same(&self, other: &Self) -> bool {
        (
            &self.my_score,
            &self.opponent_score,
            &self.my_captain,
            &self.opponent_captain,
            &self.stadium,
            self.interrupted,
        ) == (
            &other.my_score,
            &other.opponent_score,
            &other.my_captain,
            &other.opponent_captain,
            &other.stadium,
            other.interrupted,
        )
    }

    /// Whether the game counts for the set's result: a played game, or a
    /// broken-off one once [`PLAYED_TO_COUNT`] of it was played and a goal
    /// was scored (a 0-0 that broke off never counts).
    pub fn counts(&self, rules: &Rules) -> bool {
        if !self.interrupted {
            return true;
        }
        if self.my_score + self.opponent_score == 0 {
            return false;
        }
        let played = if rules.limit == "goals" {
            f64::from(self.my_score.max(self.opponent_score)) / f64::from(rules.goals.max(1))
        } else {
            f64::from(self.played.unwrap_or(0.0))
        };
        played >= PLAYED_TO_COUNT - 1e-6
    }
}

/// The counting games of a report, from the reporter's side: more won than
/// lost, fewer, or as many; `None` when no game counts.
fn tally(rules: &Rules, games: &[Game]) -> Option<Ordering> {
    let counted: Vec<&Game> = games.iter().filter(|game| game.counts(rules)).collect();
    if counted.is_empty() {
        return None;
    }
    let won = counted
        .iter()
        .filter(|game| game.my_score > game.opponent_score)
        .count();
    let lost = counted
        .iter()
        .filter(|game| game.my_score < game.opponent_score)
        .count();
    Some(won.cmp(&lost))
}

/// The result of the counting games of a report (`player_id`'s view): its
/// winner, or none for as many won as lost; `None` when no game counts.
fn result_of(rules: &Rules, games: &[Game], player_id: i64, opponent: i64) -> Option<Option<i64>> {
    tally(rules, games).map(|won| match won {
        Ordering::Greater => Some(player_id),
        Ordering::Less => Some(opponent),
        Ordering::Equal => None,
    })
}

/// A co-op set's result ([`Match::coop_result`]) from a report of the
/// players' side; `None` when no game counts.
fn coop_result_of(rules: &Rules, games: &[Game]) -> Option<&'static str> {
    tally(rules, games).map(|won| match won {
        Ordering::Greater => "players",
        Ordering::Less => "cpu",
        Ordering::Equal => "draw",
    })
}

/// Why a request about a match is refused.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    /// No such match of this player's.
    NotFound,
    /// The match is in another state or stage, named.
    State(String),
    /// The challenged player is not the one to answer, or the like.
    NotYours,
    /// The player or the opponent has a match already.
    Busy,
    /// The report is not one of this match's.
    BadReport(String),
    /// This player has reported already.
    Reported,
    /// A stadium picked by a player whose turn it is not (a rematch's is the
    /// turn's player's, a challenge's the challenger's).
    NotYourPick,
    /// A stadium that is not one of the rules'.
    BadStadium(String),
    /// What a co-op set has no part of: a forfeit (nobody wins it).
    Coop,
    /// An answer to a ready check of a set without one.
    NoReadyCheck,
    /// The accept of a challenge between as many players, which are two
    /// against one now.
    Uneven,
}

/// A match's row.
struct Row {
    match_id: i64,
    state: String,
    home: i64,
    away: i64,
    rule_set: String,
    rules: String,
    rules_hash: String,
    winner: Option<i64>,
    created_at: OffsetDateTime,
    home_ready_at: Option<OffsetDateTime>,
    away_ready_at: Option<OffsetDateTime>,
    go_at: Option<OffsetDateTime>,
    playing_at: Option<OffsetDateTime>,
    rematch_of: Option<i64>,
    random: bool,
    forfeited_by: Option<i64>,
    forfeited_at: Option<OffsetDateTime>,
    tournament_set_id: Option<i64>,
    first_pick: Option<i64>,
    home_partner: Option<i64>,
    away_partner: Option<i64>,
    coop: bool,
    coop_result: Option<String>,
    ready_check: bool,
    home_partner_ready_at: Option<OffsetDateTime>,
    away_partner_ready_at: Option<OffsetDateTime>,
    ended_by: Option<i64>,
    uneven: bool,
    viewable: bool,
}

/// Ends the sets that waited too long or lost a player, and sends back the
/// ones whose games never met. Returns the ended ones:
/// - challenges after 10 minutes (random ones after [`RANDOM_ANSWER_SECS`],
///   ready checks after [`READY_CHECK_SECS`]),
///   stopped sets nobody is ready for after 10 minutes, accepted sets after
///   2 hours without a change (`expired`);
/// - sets with a player who closed Recharged (no request for
///   [`HEARTBEAT_TIMEOUT_SECS`]) and has not reported (`dissolved`), or with
///   a partner who closed it and no report at all (`dissolved`);
/// - playing sets without a report with a game that stopped saying it is
///   ready [`GAME_GONE_SECS`] ago, a partner's too (`dissolved`);
/// - sets with one report and the other player gone (Recharged closed, its
///   game quiet for [`BROKEN_OFF_GONE_SECS`] after a report of a game that
///   broke off, or [`ONE_REPORT_SECS`] without their report): settled from
///   the one report when a game in it counts ([`Game::counts`]), else
///   `dissolved`;
/// - a go older than [`GO_TIMEOUT_SECS`] without the games meeting: both
///   players are not ready again.
pub async fn sweep(pool: &PgPool) -> Result<Vec<i64>, sqlx::Error> {
    let mut ended = settle_one_report(pool).await?;
    ended.extend(sweep_unanswered(pool).await?);
    ended.extend(sweep_unheard(pool).await?);
    Ok(ended)
}

/// The part of [`sweep`] that goes by when sets began and changed alone
/// (`expired`), not by who was heard from: nobody was while the server was
/// gone, so just after it came back this is all of it.
pub async fn sweep_unanswered(pool: &PgPool) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar!(
        "UPDATE matches SET state = 'expired', updated_at = now()
         WHERE state = 'challenged' AND created_at < now() - interval '10 minutes'
            OR state = 'challenged' AND random
               AND created_at < now() - make_interval(secs => $1)
            OR state = 'challenged' AND ready_check
               AND created_at < now() - make_interval(secs => $2)
            OR state = 'accepted' AND updated_at < now() - interval '2 hours'
            OR state = 'accepted' AND playing_at IS NULL AND go_at IS NULL
               AND home_ready_at IS NULL AND away_ready_at IS NULL
               AND updated_at < now() - interval '10 minutes'
         RETURNING match_id",
        f64::from(RANDOM_ANSWER_SECS),
        f64::from(READY_CHECK_SECS),
    )
    .fetch_all(pool)
    .await
}

/// The rest of [`sweep`], by who was not heard from lately.
async fn sweep_unheard(pool: &PgPool) -> Result<Vec<i64>, sqlx::Error> {
    let mut ended = Vec::new();
    ended.extend(
        sqlx::query_scalar!(
            "UPDATE matches SET state = 'dissolved', updated_at = now()
             WHERE state IN ('challenged', 'accepted')
               AND EXISTS (
                   SELECT 1 FROM players
                   WHERE players.player_id IN (matches.home, matches.away)
                     AND coalesce(players.heartbeat_at, matches.created_at)
                         < now() - make_interval(secs => $1)
                     AND NOT EXISTS (
                         SELECT 1 FROM match_reports
                         WHERE match_reports.match_id = matches.match_id
                           AND match_reports.player_id = players.player_id))
             RETURNING match_id",
            f64::from(HEARTBEAT_TIMEOUT_SECS),
        )
        .fetch_all(pool)
        .await?,
    );
    // A partner closed Recharged, which ended their party: so does its set,
    // unless a leader reported it (the reports settle it, as below).
    ended.extend(
        sqlx::query_scalar!(
            "UPDATE matches SET state = 'dissolved', updated_at = now()
             WHERE state IN ('challenged', 'accepted')
               AND EXISTS (
                   SELECT 1 FROM players
                   WHERE players.player_id IN (matches.home_partner, matches.away_partner)
                     AND coalesce(players.heartbeat_at, matches.created_at)
                         < now() - make_interval(secs => $1))
               AND NOT EXISTS (
                   SELECT 1 FROM match_reports WHERE match_reports.match_id = matches.match_id)
             RETURNING match_id",
            f64::from(HEARTBEAT_TIMEOUT_SECS),
        )
        .fetch_all(pool)
        .await?,
    );
    // A game went quiet with nothing to report: the players stay in
    // Recharged (their heartbeats go on), but the set was broken off.
    ended.extend(
        sqlx::query_scalar!(
            "UPDATE matches SET state = 'dissolved', updated_at = now()
             WHERE state = 'accepted' AND playing_at IS NOT NULL
               AND (coalesce(home_game_ready_at, playing_at) < now() - make_interval(secs => $1)
                    OR coalesce(away_game_ready_at, playing_at) < now() - make_interval(secs => $1)
                    OR home_partner IS NOT NULL
                       AND coalesce(home_partner_game_ready_at, playing_at)
                           < now() - make_interval(secs => $1)
                    OR away_partner IS NOT NULL
                       AND coalesce(away_partner_game_ready_at, playing_at)
                           < now() - make_interval(secs => $1))
               AND NOT EXISTS (
                   SELECT 1 FROM match_reports WHERE match_reports.match_id = matches.match_id)
             RETURNING match_id",
            f64::from(GAME_GONE_SECS),
        )
        .fetch_all(pool)
        .await?,
    );
    // One report and the other never came: without both nothing is settled.
    ended.extend(
        sqlx::query_scalar!(
            "UPDATE matches SET state = 'dissolved', updated_at = now()
             WHERE state = 'accepted'
               AND (SELECT count(*) FROM match_reports
                    WHERE match_reports.match_id = matches.match_id) = 1
               AND EXISTS (
                   SELECT 1 FROM match_reports r
                   WHERE r.match_id = matches.match_id
                     AND (r.reported_at < now() - make_interval(secs => $1)
                          OR matches.playing_at IS NOT NULL
                             AND r.games::jsonb -> -1 ->> 'interrupted' = 'true'
                             AND coalesce(CASE WHEN r.player_id = matches.home
                                               THEN matches.away_game_ready_at
                                               ELSE matches.home_game_ready_at END,
                                          matches.playing_at)
                                 < now() - make_interval(secs => $2)))
             RETURNING match_id",
            f64::from(ONE_REPORT_SECS),
            f64::from(BROKEN_OFF_GONE_SECS),
        )
        .fetch_all(pool)
        .await?,
    );
    sqlx::query!(
        "UPDATE matches SET home_ready_at = NULL, away_ready_at = NULL, go_at = NULL,
                            updated_at = now()
         WHERE state = 'accepted' AND playing_at IS NULL
           AND go_at < now() - make_interval(secs => $1)",
        f64::from(GO_TIMEOUT_SECS),
    )
    .execute(pool)
    .await?;
    Ok(ended)
}

/// `player_id`'s match still to be played, or else the last one that ended
/// within the hour, for the launcher to show its outcome: as a leader or as
/// a partner.
pub async fn current(pool: &PgPool, player_id: i64) -> Result<Option<Match>, sqlx::Error> {
    let row = sqlx::query_as!(
        Row,
        "SELECT match_id, state, home, away, rule_set, rules, rules_hash, winner, created_at,
                home_ready_at, away_ready_at, go_at, playing_at, rematch_of, random,
                forfeited_by, forfeited_at, tournament_set_id, first_pick, home_partner,
                away_partner, coop, coop_result, ready_check, home_partner_ready_at,
                away_partner_ready_at, ended_by, uneven, viewable
         FROM matches
         WHERE (home = $1 OR away = $1 OR home_partner = $1 OR away_partner = $1)
           AND (state IN ('challenged', 'accepted') OR updated_at > now() - interval '1 hour')
         ORDER BY state IN ('challenged', 'accepted') DESC, created_at DESC
         LIMIT 1",
        player_id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(stored))
}

/// `player_id`'s match `match_id`, as one of its leaders: what they answer,
/// get ready for, report or forfeit.
pub async fn get(
    pool: &PgPool,
    match_id: i64,
    player_id: i64,
) -> Result<Option<Match>, sqlx::Error> {
    Ok(find(pool, match_id)
        .await?
        .filter(|found| found.side(player_id).is_some()))
}

/// `player_id`'s match `match_id`, as a leader or a partner: what they see,
/// and their game gets ready for.
pub async fn get_member(
    pool: &PgPool,
    match_id: i64,
    player_id: i64,
) -> Result<Option<Match>, sqlx::Error> {
    Ok(find(pool, match_id)
        .await?
        .filter(|found| found.member_side(player_id).is_some()))
}

/// Match `match_id`, whoever's it is.
pub async fn find(
    executor: impl sqlx::PgExecutor<'_>,
    match_id: i64,
) -> Result<Option<Match>, sqlx::Error> {
    let row = sqlx::query_as!(
        Row,
        "SELECT match_id, state, home, away, rule_set, rules, rules_hash, winner, created_at,
                home_ready_at, away_ready_at, go_at, playing_at, rematch_of, random,
                forfeited_by, forfeited_at, tournament_set_id, first_pick, home_partner,
                away_partner, coop, coop_result, ready_check, home_partner_ready_at,
                away_partner_ready_at, ended_by, uneven, viewable
         FROM matches WHERE match_id = $1",
        match_id,
    )
    .fetch_optional(executor)
    .await?;
    Ok(row.and_then(stored))
}

/// `home` challenges `away` to a match by `rule_set`, perhaps again
/// (`rematch_of`), or for `home`'s search (`random`). Each may have one match
/// still to be played at a time; a stopped set of `home`'s that nobody plays
/// (see [`busy`]) is called off by it. The challenger has the set's turn
/// ([`Match::first_pick`]): they picked its stadium.
pub async fn challenge(
    pool: &PgPool,
    home: i64,
    away: i64,
    rule_set: &RuleSet,
    rematch_of: Option<i64>,
    random: bool,
) -> Result<Result<Match, Refusal>, sqlx::Error> {
    challenge_with_turn(
        pool,
        [home, away],
        ([None, None], false),
        rule_set,
        rematch_of,
        random,
        home,
        false,
        false,
    )
    .await
}

/// [`challenge`] by `home`, who leads their side, to `away`, who leads
/// theirs: each side's online partner, as the parties stand, is the set's
/// (docs/profiles.md, "Sets of a party"), and the sides may have different
/// numbers of players ("Two against one"). The accept takes them again; with
/// a `ready_check` the parties must stay as they are instead, and every
/// computer answers (docs/profiles.md, "Ready checks"). Anyone may watch a
/// `viewable` one ("Viewable sets").
pub async fn challenge_sides(
    pool: &PgPool,
    home: i64,
    away: i64,
    rule_set: &RuleSet,
    side_of: SideOf<'_>,
    ready_check: bool,
    viewable: bool,
) -> Result<Result<Match, Refusal>, sqlx::Error> {
    challenge_with_turn(
        pool,
        [home, away],
        sides(side_of, [home, away]),
        rule_set,
        None,
        false,
        home,
        ready_check,
        viewable,
    )
    .await
}

/// [`challenge`] between the leaders `home` and `away` with their side's
/// `partners`, perhaps two against one (`uneven`; both as [`sides`]), with
/// the set's turn given to `first_pick`, perhaps with a `ready_check`,
/// perhaps `viewable`.
#[allow(clippy::too_many_arguments)]
async fn challenge_with_turn(
    pool: &PgPool,
    [home, away]: [i64; 2],
    (partners, uneven): ([Option<i64>; 2], bool),
    rule_set: &RuleSet,
    rematch_of: Option<i64>,
    random: bool,
    first_pick: i64,
    ready_check: bool,
    viewable: bool,
) -> Result<Result<Match, Refusal>, sqlx::Error> {
    let players: Vec<i64> = [home, away]
        .into_iter()
        .chain(partners.into_iter().flatten())
        .collect();
    let mut transaction = pool.begin().await?;
    lock_players(&mut transaction, &players).await?;
    if busy(&mut transaction, &players, None).await? {
        return Ok(Err(Refusal::Busy));
    }
    // The challenger's side starts another set.
    for player_id in [Some(home), partners[0]].into_iter().flatten() {
        release_stopped(&mut transaction, player_id, None).await?;
    }
    // A challenge is the challenger's Ready to play!: the accept starts the
    // set.
    let row = sqlx::query!(
        "INSERT INTO matches (kind, state, home, away, rule_set, rules, rules_hash, rematch_of,
                              home_ready_at, random, first_pick, home_partner, away_partner,
                              ready_check, uneven, viewable)
         VALUES ('test', 'challenged', $1, $2, $3, $4, $5, $6, now(), $7, $8, $9, $10, $11, $12,
                 $13)
         RETURNING match_id, created_at, home_ready_at",
        home,
        away,
        rule_set.name,
        rule_set.rules.to_json(),
        rule_set.hash,
        rematch_of,
        random,
        first_pick,
        partners[0],
        partners[1],
        ready_check,
        uneven,
        viewable,
    )
    .fetch_one(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(Ok(Match {
        id: row.match_id,
        state: "challenged".into(),
        home,
        away,
        rule_set: rule_set.name.clone(),
        rules: rule_set.rules.clone(),
        rules_hash: rule_set.hash.clone(),
        winner: None,
        created_at: row.created_at,
        ready_at: [row.home_ready_at, None],
        go_at: None,
        playing_at: None,
        rematch_of,
        random,
        forfeited_by: None,
        forfeited_at: None,
        tournament_set: None,
        first_pick: Some(first_pick),
        partners,
        coop: false,
        coop_result: None,
        ready_check,
        partner_ready_at: [None, None],
        ended_by: None,
        uneven,
        viewable,
    }))
}

/// A co-op set (docs/profiles.md, "Co-op against the CPU"): `leader` and
/// `partner`, a party of two, play `rule_set` together against the game's
/// CPU, perhaps again (`rematch_of`). It needs no answer and no Ready to
/// play!: both are ready, and it goes at once. With a `ready_check` it waits
/// for the partner's READY instead (docs/profiles.md, "Ready checks"). Like
/// a challenge, it waits while either has a set to be played, and calls off
/// their stopped ones.
pub async fn coop(
    pool: &PgPool,
    leader: i64,
    partner: i64,
    rule_set: &RuleSet,
    rematch_of: Option<i64>,
    ready_check: bool,
) -> Result<Result<Match, Refusal>, sqlx::Error> {
    let players = [leader, partner];
    let mut transaction = pool.begin().await?;
    lock_players(&mut transaction, &players).await?;
    if busy(&mut transaction, &players, None).await? {
        return Ok(Err(Refusal::Busy));
    }
    for player_id in players {
        release_stopped(&mut transaction, player_id, None).await?;
    }
    let match_id = sqlx::query_scalar!(
        "INSERT INTO matches (kind, state, home, away, rule_set, rules, rules_hash, rematch_of,
                              home_ready_at, away_ready_at, go_at, coop, ready_check)
         VALUES ('test', CASE WHEN $7 THEN 'challenged' ELSE 'accepted' END,
                 $1, $2, $3, $4, $5, $6, now(), CASE WHEN NOT $7 THEN now() END,
                 CASE WHEN NOT $7 THEN now() END, true, $7)
         RETURNING match_id",
        leader,
        partner,
        rule_set.name,
        rule_set.rules.to_json(),
        rule_set.hash,
        rematch_of,
        ready_check,
    )
    .fetch_one(&mut *transaction)
    .await?;
    let made = find(&mut *transaction, match_id).await?;
    transaction.commit().await?;
    Ok(made.ok_or(Refusal::NotFound))
}

/// The match of tournament set `tournament_set` between `home` and `away`,
/// by `rule_set`: accepted at once (the players are in by the bracket), with
/// `ready`'s Ready to play!. Like a challenge, it waits while either player
/// has a match to be played, and calls off their stopped ones. The other
/// player's READY made it in between: that one, with this Ready to play!.
pub async fn tournament_set(
    pool: &PgPool,
    home: i64,
    away: i64,
    rule_set: &RuleSet,
    tournament_set: i64,
    ready: i64,
) -> Result<Result<Match, Refusal>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    lock_players(&mut transaction, &[home, away]).await?;
    let open = sqlx::query_scalar!(
        "SELECT match_id FROM matches WHERE tournament_set_id = $1 AND state = 'accepted'
         ORDER BY match_id DESC LIMIT 1",
        tournament_set,
    )
    .fetch_optional(&mut *transaction)
    .await?;
    if let Some(open) = open {
        transaction.commit().await?;
        return ready_to_play(pool, open, ready, true).await;
    }
    if busy(&mut transaction, &[home, away], None).await? {
        return Ok(Err(Refusal::Busy));
    }
    release_stopped(&mut transaction, home, None).await?;
    release_stopped(&mut transaction, away, None).await?;
    let match_id = sqlx::query_scalar!(
        "INSERT INTO matches (kind, state, home, away, rule_set, rules, rules_hash,
                              home_ready_at, away_ready_at, tournament_set_id)
         VALUES ('test', 'accepted', $1, $2, $3, $4, $5,
                 CASE WHEN $6 THEN now() END, CASE WHEN $7 THEN now() END, $8)
         RETURNING match_id",
        home,
        away,
        rule_set.name,
        rule_set.rules.to_json(),
        rule_set.hash,
        ready == home,
        ready == away,
        tournament_set,
    )
    .fetch_one(&mut *transaction)
    .await?;
    transaction.commit().await?;
    match get(pool, match_id, home).await? {
        Some(found) => Ok(Ok(found)),
        None => Ok(Err(Refusal::NotFound)),
    }
}

/// Sets one player reported while the other's report won't come any more:
/// they closed Recharged, the report's last game broke off and the other's
/// game has been quiet for [`BROKEN_OFF_GONE_SECS`], or [`ONE_REPORT_SECS`]
/// passed. A set with a game that counts ([`Game::counts`]) is settled from
/// the one report, as it stood when the other player's game went; the others
/// end below. Returns the settled ones.
async fn settle_one_report(pool: &PgPool) -> Result<Vec<i64>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT m.match_id, r.player_id AS reporter, r.games
           FROM matches m JOIN match_reports r USING (match_id)
           JOIN players other
             ON other.player_id = CASE WHEN r.player_id = m.home THEN m.away ELSE m.home END
           WHERE m.state = 'accepted'
             AND (SELECT count(*) FROM match_reports x WHERE x.match_id = m.match_id) = 1
             AND (r.reported_at < now() - make_interval(secs => $1)
                  OR coalesce(other.heartbeat_at, m.created_at) < now() - make_interval(secs => $2)
                  OR m.playing_at IS NOT NULL
                     AND r.games::jsonb -> -1 ->> 'interrupted' = 'true'
                     AND coalesce(CASE WHEN r.player_id = m.home THEN m.away_game_ready_at
                                       ELSE m.home_game_ready_at END,
                                  m.playing_at)
                         < now() - make_interval(secs => $3))"#,
        f64::from(ONE_REPORT_SECS),
        f64::from(HEARTBEAT_TIMEOUT_SECS),
        f64::from(BROKEN_OFF_GONE_SECS),
    )
    .fetch_all(pool)
    .await?;
    let mut settled = Vec::new();
    for row in rows {
        let Some(found) = get(pool, row.match_id, row.reporter).await? else {
            continue;
        };
        let games: Vec<Game> = serde_json::from_str(&row.games).unwrap_or_default();
        let Some(winner) = result_of(
            &found.rules,
            &games,
            row.reporter,
            found.opponent(row.reporter),
        ) else {
            continue;
        };
        let updated = sqlx::query!(
            "UPDATE matches SET state = 'finished', winner = $2, updated_at = now()
             WHERE match_id = $1 AND state = 'accepted'",
            row.match_id,
            winner,
        )
        .execute(pool)
        .await?
        .rows_affected();
        if updated == 1 {
            tracing::info!(target: "profiles", match_id = row.match_id, reporter = row.reporter, ?winner, "set settled from one report");
            settled.push(row.match_id);
        }
    }
    Ok(settled)
}

/// Two challenges at once must not both pass the busy check.
async fn lock_players(
    transaction: &mut Transaction<'_, Postgres>,
    players: &[i64],
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "SELECT player_id FROM players WHERE player_id = ANY($1) ORDER BY player_id FOR UPDATE",
        players,
    )
    .fetch_all(&mut **transaction)
    .await?;
    Ok(())
}

/// Whether one of `players` has a match still to be played, but `except`: a
/// challenge waiting for its answer, or a set whose games are on their way
/// (go) or playing, as a leader or a partner. A stopped set (accepted, but a
/// player took their Ready to play! back, left its search or the games never
/// met) doesn't keep its players from another one: starting one calls it off
/// ([`release_stopped`]). Nor does a challenge a partner of a leader's: they
/// may have left the party since, and its accept takes the partners again.
async fn busy(
    transaction: &mut Transaction<'_, Postgres>,
    players: &[i64],
    except: Option<i64>,
) -> Result<bool, sqlx::Error> {
    let busy = sqlx::query_scalar!(
        "SELECT count(*) AS \"busy!\" FROM matches
         WHERE (state = 'challenged' AND (home = ANY($1) OR away = ANY($1))
                OR state = 'accepted' AND (go_at IS NOT NULL OR playing_at IS NOT NULL)
                   AND (home = ANY($1) OR away = ANY($1)
                        OR home_partner = ANY($1) OR away_partner = ANY($1)))
           AND match_id IS DISTINCT FROM $2",
        players,
        except,
    )
    .fetch_one(&mut **transaction)
    .await?;
    Ok(busy > 0)
}

/// `player_id` starts another set: their stopped sets (accepted, neither
/// going nor playing), but `keep`, are called off (`cancelled`), so each
/// player has one set at a time and the other players of such a set are
/// free too.
async fn release_stopped(
    transaction: &mut Transaction<'_, Postgres>,
    player_id: i64,
    keep: Option<i64>,
) -> Result<(), sqlx::Error> {
    let released = sqlx::query_scalar!(
        "UPDATE matches SET state = 'cancelled', updated_at = now()
         WHERE state = 'accepted' AND go_at IS NULL AND playing_at IS NULL
           AND (home = $1 OR away = $1 OR home_partner = $1 OR away_partner = $1)
           AND match_id IS DISTINCT FROM $2
         RETURNING match_id",
        player_id,
        keep,
    )
    .fetch_all(&mut **transaction)
    .await?;
    for match_id in released {
        tracing::info!(target: "profiles", match_id, player_id, "stopped set called off by another");
    }
    Ok(())
}

/// `player_id` goes for a match that is no set's (the RANKED queue, a random
/// opponent): whether a set keeps them from it. A challenge waiting for its
/// answer does, a set whose games are on their way or playing, and a
/// tournament's with somebody ready for it, but none this player's side has
/// reported: they are done with it, only the other side's report is missing.
/// If none does, their stopped sets are called off, as by another set
/// ([`release_stopped`]).
pub async fn keeps(pool: &PgPool, player_id: i64) -> Result<bool, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    lock_players(&mut transaction, &[player_id]).await?;
    let kept = sqlx::query_scalar!(
        "SELECT EXISTS (
             SELECT 1 FROM matches m
             WHERE m.state = 'challenged' AND $1 IN (m.home, m.away)
                OR m.state = 'accepted'
                   AND $1 IN (m.home, m.away, m.home_partner, m.away_partner)
                   AND (m.go_at IS NOT NULL OR m.playing_at IS NOT NULL
                        OR m.tournament_set_id IS NOT NULL
                           AND (m.home_ready_at IS NOT NULL OR m.away_ready_at IS NOT NULL))
                   AND NOT EXISTS (
                       SELECT 1 FROM match_reports r
                       WHERE r.match_id = m.match_id
                         AND r.player_id = CASE WHEN $1 IN (m.home, m.home_partner)
                                                THEN m.home ELSE m.away END))
         AS \"kept!\"",
        player_id,
    )
    .fetch_one(&mut *transaction)
    .await?;
    if !kept {
        release_stopped(&mut transaction, player_id, None).await?;
    }
    transaction.commit().await?;
    Ok(kept)
}

/// The challenged player accepts (their Ready to play!: with the
/// challenger's, the set goes) or declines. The accept takes each side's
/// online partner and players as the parties stand then (`side_of`): the
/// set's from then on. A challenge between as many players isn't accepted as
/// two against one, which its challenger's game may not know.
pub async fn answer(
    pool: &PgPool,
    match_id: i64,
    player_id: i64,
    accept: bool,
    stadium: Option<&str>,
    viewable: bool,
    side_of: SideOf<'_>,
) -> Result<Result<Match, Refusal>, sqlx::Error> {
    let Some(mut found) = get(pool, match_id, player_id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if found.away != player_id {
        return Ok(Err(Refusal::NotYours));
    }
    // In a ready check the accept is the challenged leader's READY, and the
    // decline their NOT NOW.
    if found.ready_check {
        return answer_ready_check(
            pool, match_id, player_id, accept, stadium, viewable, side_of,
        )
        .await;
    }
    // A rematch whose turn is the challenged player's: their accept picks
    // the stadium (none: the ended set's stays).
    let picked = match stadium {
        Some(_) if !accept || found.rematch_of.is_none() || found.first_pick != Some(player_id) => {
            return Ok(Err(Refusal::NotYourPick));
        }
        Some(stadium) => match with_stadium(&found.rules, stadium) {
            Ok(rules) => Some(rules),
            Err(refusal) => return Ok(Err(refusal)),
        },
        None => None,
    };
    let state = if accept { "accepted" } else { "declined" };
    if accept {
        let (partners, uneven) = sides(side_of, [found.home, found.away]);
        if uneven && !found.uneven {
            return Ok(Err(Refusal::Uneven));
        }
        let players: Vec<i64> = [found.home, found.away]
            .into_iter()
            .chain(partners.into_iter().flatten())
            .collect();
        let mut transaction = pool.begin().await?;
        lock_players(&mut transaction, &players).await?;
        // A partner may have joined a side since the challenge, or left and
        // come back: none may have another set.
        let partnered: Vec<i64> = partners.into_iter().flatten().collect();
        if !partnered.is_empty() && busy(&mut transaction, &partnered, Some(match_id)).await? {
            return Ok(Err(Refusal::Busy));
        }
        // The players' stopped sets give way to this one.
        for player_id in &players {
            release_stopped(&mut transaction, *player_id, Some(match_id)).await?;
        }
        if partners != found.partners || uneven != found.uneven {
            sqlx::query!(
                "UPDATE matches SET home_partner = $2, away_partner = $3, uneven = $4,
                                    updated_at = now()
                 WHERE match_id = $1 AND state = 'challenged'",
                match_id,
                partners[0],
                partners[1],
                uneven,
            )
            .execute(&mut *transaction)
            .await?;
            found.partners = partners;
            found.uneven = uneven;
        }
        if found.viewable && !viewable {
            sqlx::query!(
                "UPDATE matches SET viewable = false, updated_at = now()
                 WHERE match_id = $1 AND state = 'challenged'",
                match_id,
            )
            .execute(&mut *transaction)
            .await?;
            found.viewable = false;
        }
        if let Some(rules) = picked.filter(|rules| *rules != found.rules) {
            let hash = rules.hash();
            sqlx::query!(
                "UPDATE matches SET rules = $2, rules_hash = $3, updated_at = now()
                 WHERE match_id = $1 AND state = 'challenged'",
                match_id,
                rules.to_json(),
                hash,
            )
            .execute(&mut *transaction)
            .await?;
            found.rules = rules;
            found.rules_hash = hash;
        }
        transaction.commit().await?;
    }
    if !accept {
        return end_by(pool, found, &["challenged"], state, player_id).await;
    }
    if let Err(refusal) = move_state(pool, found, &["challenged"], state).await? {
        return Ok(Err(refusal));
    }
    ready_to_play(pool, match_id, player_id, true).await
}

/// Either player calls the match off before it has a result.
pub async fn cancel(
    pool: &PgPool,
    match_id: i64,
    player_id: i64,
) -> Result<Result<Match, Refusal>, sqlx::Error> {
    let Some(found) = get(pool, match_id, player_id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    end_by(pool, found, &OPEN, "cancelled", player_id).await
}

/// A computer of set `match_id` answers its ready check (docs/profiles.md,
/// "Ready checks"): `player_id`, a leader or a partner of it (in a co-op set
/// its partner), says READY, or NOT NOW, which ends it for everybody
/// (`declined`; the one who started it calls it off, `cancelled`). The
/// challenged leader's READY is their accept: a rematch whose turn is theirs
/// may pick its `stadium` with it. The last READY makes the set go at once,
/// as long as the parties are still as they were (`side_of`); else it is
/// called off.
pub async fn answer_ready_check(
    pool: &PgPool,
    match_id: i64,
    player_id: i64,
    ready: bool,
    stadium: Option<&str>,
    viewable: bool,
    side_of: SideOf<'_>,
) -> Result<Result<Match, Refusal>, sqlx::Error> {
    let Some(found) = get_member(pool, match_id, player_id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if !found.ready_check {
        return Ok(Err(Refusal::NoReadyCheck));
    }
    if found.state != "challenged" {
        return Ok(Err(Refusal::State(found.stage().into())));
    }
    let picked = match stadium {
        Some(_)
            if !ready
                || found.coop
                || found.away != player_id
                || found.rematch_of.is_none()
                || found.first_pick != Some(player_id) =>
        {
            return Ok(Err(Refusal::NotYourPick));
        }
        Some(stadium) => match with_stadium(&found.rules, stadium) {
            Ok(rules) => Some(rules).filter(|rules| *rules != found.rules),
            Err(refusal) => return Ok(Err(refusal)),
        },
        None => None,
    };
    if !ready {
        let ended = if player_id == found.home {
            "cancelled"
        } else {
            "declined"
        };
        return end_by(pool, found, &["challenged"], ended, player_id).await;
    }
    let players = found.players();
    let hash = picked.as_ref().map(Rules::hash);
    let mut transaction = pool.begin().await?;
    lock_players(&mut transaction, &players).await?;
    let answered = sqlx::query!(
        "UPDATE matches SET
             away_ready_at = CASE WHEN away = $2 THEN coalesce(away_ready_at, now())
                                  ELSE away_ready_at END,
             home_partner_ready_at = CASE WHEN home_partner = $2
                                          THEN coalesce(home_partner_ready_at, now())
                                          ELSE home_partner_ready_at END,
             away_partner_ready_at = CASE WHEN away_partner = $2
                                          THEN coalesce(away_partner_ready_at, now())
                                          ELSE away_partner_ready_at END,
             rules = coalesce($3, rules),
             rules_hash = coalesce($4, rules_hash),
             viewable = viewable AND ($5 OR home = $2),
             updated_at = now()
         WHERE match_id = $1 AND state = 'challenged'",
        match_id,
        player_id,
        picked.as_ref().map(Rules::to_json),
        hash,
        viewable,
    )
    .execute(&mut *transaction)
    .await?
    .rows_affected();
    let Some(found) = find(&mut *transaction, match_id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if answered == 0 {
        return Ok(Err(Refusal::State(found.stage().into())));
    }
    if !found.all_ready() {
        transaction.commit().await?;
        return Ok(Ok(found));
    }
    // Everybody is ready: the set goes with the parties it asked.
    let fits = if found.coop {
        side_of(found.home).partner == Some(found.away)
    } else {
        sides(side_of, [found.home, found.away]) == (found.partners, found.uneven)
    };
    if !fits {
        sqlx::query!(
            "UPDATE matches SET state = 'cancelled', updated_at = now()
             WHERE match_id = $1 AND state = 'challenged'",
            match_id,
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        tracing::info!(target: "profiles", match_id, "ready check called off: the parties changed");
        return Ok(Ok(Match {
            state: "cancelled".into(),
            ..found
        }));
    }
    if busy(&mut transaction, &players, Some(match_id)).await? {
        // The READY stays; the set expires unless the other set ends first.
        transaction.commit().await?;
        return Ok(Err(Refusal::Busy));
    }
    for player_id in &players {
        release_stopped(&mut transaction, *player_id, Some(match_id)).await?;
    }
    sqlx::query!(
        "UPDATE matches SET state = 'accepted', go_at = now(), updated_at = now()
         WHERE match_id = $1 AND state = 'challenged'",
        match_id,
    )
    .execute(&mut *transaction)
    .await?;
    let went = find(&mut *transaction, match_id).await?;
    transaction.commit().await?;
    Ok(went.ok_or(Refusal::NotFound))
}

/// The ready checks still waiting for their computers' answers
/// (docs/profiles.md, "Ready checks").
pub async fn waiting_ready_checks(pool: &PgPool) -> Result<Vec<Match>, sqlx::Error> {
    let rows = sqlx::query_as!(
        Row,
        "SELECT match_id, state, home, away, rule_set, rules, rules_hash, winner, created_at,
                home_ready_at, away_ready_at, go_at, playing_at, rematch_of, random,
                forfeited_by, forfeited_at, tournament_set_id, first_pick, home_partner,
                away_partner, coop, coop_result, ready_check, home_partner_ready_at,
                away_partner_ready_at, ended_by, uneven, viewable
         FROM matches WHERE ready_check AND state = 'challenged'",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().filter_map(stored).collect())
}

/// The ready check of set `match_id`, still waiting, is called off by
/// nobody (`cancelled`): its parties changed. Whether it was.
pub async fn call_off_ready_check(pool: &PgPool, match_id: i64) -> Result<bool, sqlx::Error> {
    let moved = sqlx::query!(
        "UPDATE matches SET state = 'cancelled', updated_at = now()
         WHERE match_id = $1 AND ready_check AND state = 'challenged'",
        match_id,
    )
    .execute(pool)
    .await?
    .rows_affected();
    Ok(moved == 1)
}

/// `player_id` presses (or takes back) Ready to play! in the launcher. Once
/// both are ready the set goes (`go_at`); taking it back before the games
/// met sets it back. So does taking it back after the games met, as long as
/// no game of the set began (no game of its players reported a match since
/// they met, and no series was reported): a game that stopped on its way to
/// the match (a popup during the search or the draft) lets the other games
/// leave their search at once. Only the two leaders have a Ready to play!:
/// a partner's set goes with their leader's. But a set needs every game, so a
/// partner whose game stopped takes their side's back, once the set went: the
/// games that leave a set called off all say so, and one that is late must
/// not undo the leader's next Ready to play!.
pub async fn ready_to_play(
    pool: &PgPool,
    match_id: i64,
    player_id: i64,
    ready: bool,
) -> Result<Result<Match, Refusal>, sqlx::Error> {
    // In SET, the columns are the row before the change: both sides' new
    // readiness is written out for go_at.
    let moved = sqlx::query!(
        "UPDATE matches SET
             home_ready_at = CASE WHEN home = $2 OR home_partner = $2
                                  THEN CASE WHEN $3 THEN coalesce(home_ready_at, now()) END
                                  ELSE home_ready_at END,
             away_ready_at = CASE WHEN away = $2 OR away_partner = $2
                                  THEN CASE WHEN $3 THEN coalesce(away_ready_at, now()) END
                                  ELSE away_ready_at END,
             go_at = CASE WHEN (CASE WHEN home = $2 OR home_partner = $2
                                     THEN $3 ELSE home_ready_at IS NOT NULL END)
                           AND (CASE WHEN away = $2 OR away_partner = $2
                                     THEN $3 ELSE away_ready_at IS NOT NULL END)
                          THEN coalesce(go_at, now()) END,
             playing_at = NULL,
             updated_at = now()
         WHERE match_id = $1
           AND (home = $2 OR away = $2
                OR NOT $3 AND go_at IS NOT NULL AND (home_partner = $2 OR away_partner = $2))
           AND state = 'accepted'
           AND (playing_at IS NULL
                OR NOT $3
                   AND NOT EXISTS (
                       SELECT 1 FROM match_reports WHERE match_reports.match_id = matches.match_id)
                   AND NOT EXISTS (
                       SELECT 1 FROM online_match_sides s
                       JOIN player_wfc_profiles bound ON bound.profile_id = s.profile_id
                       WHERE bound.player_id IN (matches.home, matches.away,
                                                 matches.home_partner, matches.away_partner)
                         AND s.opened_at >= matches.playing_at))",
        match_id,
        player_id,
        ready,
    )
    .execute(pool)
    .await?
    .rows_affected();
    let Some(found) = get_member(pool, match_id, player_id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    let partner = found.is_partner(player_id);
    if partner && ready {
        return Ok(Err(Refusal::NotFound));
    }
    // A partner's set that waits for its leaders already stays as it is.
    if moved == 0 && !(partner && found.stage() == "open") {
        return Ok(Err(Refusal::State(found.stage().into())));
    }
    Ok(Ok(found))
}

/// A seat as the queries below name it: 0 and 1 the leaders' (home, away),
/// 2 and 3 their partners'.
fn slot(seat: Seat) -> i32 {
    i32::try_from(seat.side + 2 * usize::from(seat.partner)).unwrap_or(-1)
}

/// The game of `seat` said it is ready for the set, whether or not the
/// server takes it: it still plays the set ([`sweep`]).
pub async fn game_called(pool: &PgPool, match_id: i64, seat: Seat) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE matches SET
             home_game_ready_at = CASE WHEN $2 = 0 THEN now() ELSE home_game_ready_at END,
             away_game_ready_at = CASE WHEN $2 = 1 THEN now() ELSE away_game_ready_at END,
             home_partner_game_ready_at = CASE WHEN $2 = 2 THEN now()
                                               ELSE home_partner_game_ready_at END,
             away_partner_game_ready_at = CASE WHEN $2 = 3 THEN now()
                                               ELSE away_partner_game_ready_at END
         WHERE match_id = $1 AND state = 'accepted'",
        match_id,
        slot(seat),
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// The game of `seat` is online for the set and plays by its rules: a
/// leader's side is ready (an older launcher has no Ready to play!), and
/// once all the set's games found each other (`paired`) the set is playing.
/// A partner's game readies nothing: their leader's does.
pub async fn game_ready(
    pool: &PgPool,
    match_id: i64,
    seat: Seat,
    paired: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE matches SET
             home_ready_at = CASE WHEN $2 = 0 THEN coalesce(home_ready_at, now()) ELSE home_ready_at END,
             away_ready_at = CASE WHEN $2 = 1 THEN coalesce(away_ready_at, now()) ELSE away_ready_at END,
             go_at = CASE WHEN $3 THEN coalesce(go_at, now()) ELSE go_at END,
             playing_at = CASE WHEN $3 THEN coalesce(playing_at, now()) ELSE playing_at END
         WHERE match_id = $1 AND state = 'accepted'",
        match_id,
        slot(seat),
        paired,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// `player_id` plays the ended set `match_id` again, by the same rules: the
/// opponent's rematch of it, if they offered one already, is accepted;
/// otherwise this is a new challenge. Only a set that was played (finished,
/// a forfeit too, or disputed) is played again. The new set's turn
/// ([`Match::first_pick`]) is the other player's than the ended one's, and
/// that player picks its stadium: `stadium` when it is this one, else the
/// ended set's stays until their accept picks one ([`answer`]). Each side's
/// online partner and players are taken as the parties stand (`side_of`), as
/// in [`challenge_sides`]. A co-op set's rematch is a [`coop`] set at once,
/// whose leader is `player_id` (the route checks the party is still the
/// two of them, led by `player_id`). The new set is asked for `viewable` or
/// not as any challenge is, whatever the ended one was.
pub async fn rematch(
    pool: &PgPool,
    match_id: i64,
    player_id: i64,
    stadium: Option<&str>,
    side_of: SideOf<'_>,
    ready_check: bool,
    viewable: bool,
) -> Result<Result<Match, Refusal>, sqlx::Error> {
    let Some(found) = get(pool, match_id, player_id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if !matches!(found.state.as_str(), "finished" | "disputed") {
        return Ok(Err(Refusal::State(found.stage().into())));
    }
    let opponent = found.opponent(player_id);
    // A co-op set's goes at once, led by the player asking: the party's
    // leader, who picks its stadium too.
    if found.coop {
        let rule_set = match again(&found, stadium) {
            Ok(rule_set) => rule_set,
            Err(refusal) => return Ok(Err(refusal)),
        };
        return coop(
            pool,
            player_id,
            opponent,
            &rule_set,
            Some(match_id),
            ready_check,
        )
        .await;
    }
    let offered = sqlx::query_scalar!(
        "SELECT match_id FROM matches
         WHERE rematch_of = $1 AND state = 'challenged' AND home = $2 AND away = $3",
        match_id,
        opponent,
        player_id,
    )
    .fetch_optional(pool)
    .await?;
    if let Some(offered) = offered {
        return answer(pool, offered, player_id, true, stadium, viewable, side_of).await;
    }
    // A set from before turns had the challenger's.
    let first_pick = if found.first_pick.unwrap_or(found.home) == found.home {
        found.away
    } else {
        found.home
    };
    if stadium.is_some() && first_pick != player_id {
        return Ok(Err(Refusal::NotYourPick));
    }
    let rule_set = match again(&found, stadium) {
        Ok(rule_set) => rule_set,
        Err(refusal) => return Ok(Err(refusal)),
    };
    challenge_with_turn(
        pool,
        [player_id, opponent],
        sides(side_of, [player_id, opponent]),
        &rule_set,
        Some(match_id),
        false,
        first_pick,
        ready_check,
        viewable,
    )
    .await
}

/// An online match (docs/reports.md) being played or about to be, for
/// [`viewable`]: the WFC profiles of the sides that told of it, and when the
/// first did.
#[derive(Clone, Copy, Debug)]
pub struct Told {
    pub profiles: [Option<i32>; 2],
    pub since: OffsetDateTime,
}

/// Which of the online matches `told` anyone may watch: the games of a
/// [`Match::viewable`] set that is playing. A match is the set's when every
/// side known plays in it and it was told of since the set's games found each
/// other, so that no match its players had before counts.
pub async fn viewable(pool: &PgPool, told: &[Told]) -> Result<Vec<bool>, sqlx::Error> {
    let mut viewable = vec![false; told.len()];
    if told.is_empty() {
        return Ok(viewable);
    }
    let [home, away] = [0, 1].map(|side| {
        told.iter()
            .map(|told| told.profiles[side])
            .collect::<Vec<_>>()
    });
    let since: Vec<OffsetDateTime> = told.iter().map(|told| told.since).collect();
    let found = sqlx::query_scalar!(
        r#"SELECT told.place AS "place!"
           FROM unnest($1::INT[], $2::INT[], $3::TIMESTAMPTZ[])
                WITH ORDINALITY AS told (home, away, since, place)
           WHERE coalesce(told.home, told.away) IS NOT NULL
             AND EXISTS (
                 SELECT 1 FROM matches s
                 WHERE s.viewable AND s.state = 'accepted' AND s.playing_at <= told.since
                   AND NOT EXISTS (
                       SELECT 1 FROM unnest(ARRAY[told.home, told.away]) AS side (profile_id)
                       WHERE side.profile_id IS NOT NULL
                         AND NOT EXISTS (
                             SELECT 1 FROM player_wfc_profiles bound
                             WHERE bound.profile_id = side.profile_id
                               AND bound.player_id
                                   IN (s.home, s.away, s.home_partner, s.away_partner))))"#,
        &home as &[Option<i32>],
        &away as &[Option<i32>],
        &since,
    )
    .fetch_all(pool)
    .await?;
    for place in found {
        if let Some(viewable) = usize::try_from(place - 1)
            .ok()
            .and_then(|at| viewable.get_mut(at))
        {
            *viewable = true;
        }
    }
    Ok(viewable)
}

/// Whether the online match `match_id` is a game of a [`Match::viewable`]
/// set, played or being played: its replays are kept whatever the server
/// keeps, and public.
pub async fn viewable_match(pool: &PgPool, match_id: i64) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT viewable_online_match($1) AS "viewable!""#,
        match_id,
    )
    .fetch_one(pool)
    .await
}

/// Whether the player of WFC profile `profile_id` plays a
/// [`Match::viewable`] set now: its games stream whatever the server keeps.
pub async fn plays_viewable(pool: &PgPool, profile_id: i32) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (
               SELECT 1 FROM player_wfc_profiles bound
               JOIN matches s
                 ON bound.player_id IN (s.home, s.away, s.home_partner, s.away_partner)
               WHERE bound.profile_id = $1 AND s.viewable AND s.state = 'accepted'
                 AND s.playing_at IS NOT NULL
           ) AS "plays!""#,
        profile_id,
    )
    .fetch_one(pool)
    .await
}

/// The rules of `found` played again, with `stadium` if one was picked.
fn again(found: &Match, stadium: Option<&str>) -> Result<RuleSet, Refusal> {
    let rules = match stadium {
        Some(stadium) => with_stadium(&found.rules, stadium)?,
        None => found.rules.clone(),
    };
    Ok(RuleSet {
        id: 0,
        name: found.rule_set.clone(),
        hash: if rules == found.rules {
            found.rules_hash.clone()
        } else {
            rules.hash()
        },
        rules,
        official: false,
    })
}

/// `rules` with the stadium `stadium` (`random` or one of the stadiums).
fn with_stadium(rules: &Rules, stadium: &str) -> Result<Rules, Refusal> {
    Rules {
        stadium: stadium.into(),
        ..rules.clone()
    }
    .check()
    .map_err(Refusal::BadStadium)
}

/// `player_id`'s game reports the series. The second report settles it: the
/// match is `finished` if both saw the same games, else `disputed`. After
/// the opponent's forfeit ([`forfeit`]) the report is kept, and changes
/// nothing. In a co-op set either player's report, from the players' side,
/// settles it at once ([`settle_coop`]); the other's is kept, and changes
/// nothing.
pub async fn report(
    pool: &PgPool,
    match_id: i64,
    player_id: i64,
    games: &[Game],
) -> Result<Result<Match, Refusal>, sqlx::Error> {
    let Some(found) = get(pool, match_id, player_id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if let Err(problem) = check_games(&found.rules, games, 1) {
        return Ok(Err(Refusal::BadReport(problem)));
    }
    let mut transaction = pool.begin().await?;
    // Both games report right after the final whistle: the second one must
    // see the first's report, and a cancel can't slip in between.
    let locked = sqlx::query!(
        "SELECT state, forfeited_by FROM matches WHERE match_id = $1 FOR UPDATE",
        match_id,
    )
    .fetch_one(&mut *transaction)
    .await?;
    let forfeited = locked
        .forfeited_by
        .is_some_and(|forfeiter| forfeiter != player_id);
    // A co-op set the other player's report settled.
    let settled_coop = found.coop
        && locked.state != "accepted"
        && sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM match_reports WHERE match_id = $1) AS "reported!""#,
            match_id,
        )
        .fetch_one(&mut *transaction)
        .await?;
    if locked.state != "accepted" && !forfeited && !settled_coop {
        return Ok(Err(Refusal::State(locked.state)));
    }
    let inserted = sqlx::query!(
        "INSERT INTO match_reports (match_id, player_id, games) VALUES ($1, $2, $3)
         ON CONFLICT DO NOTHING",
        match_id,
        player_id,
        serde_json::to_string(games).expect("games serialize"),
    )
    .execute(&mut *transaction)
    .await?
    .rows_affected();
    if inserted == 0 {
        return Ok(Err(Refusal::Reported));
    }
    if forfeited || settled_coop {
        let kept = find(&mut *transaction, match_id).await?;
        transaction.commit().await?;
        return Ok(Ok(kept.unwrap_or(found)));
    }
    if found.coop {
        let settled = settle_coop(&mut transaction, &found, games).await?;
        transaction.commit().await?;
        return Ok(Ok(settled));
    }
    let opponent = found.opponent(player_id);
    let other = sqlx::query_scalar!(
        "SELECT games FROM match_reports WHERE match_id = $1 AND player_id = $2",
        match_id,
        opponent,
    )
    .fetch_optional(&mut *transaction)
    .await?;
    let Some(other) = other else {
        transaction.commit().await?;
        return Ok(Ok(found));
    };
    let other: Vec<Game> = serde_json::from_str(&other).unwrap_or_default();
    let settled = settle(&mut transaction, &found, player_id, games, &other).await?;
    transaction.commit().await?;
    Ok(Ok(settled))
}

/// `player_id` gives the playing set up (docs/profiles.md, "Forfeit"): it is
/// `finished`, won by the opponent whatever the score, and `games`, the ones
/// played to the end before (perhaps none), are the player's report. Only
/// while the set plays (stage `playing`: accepted, the games met) and the
/// player has not reported it; never in a co-op set.
pub async fn forfeit(
    pool: &PgPool,
    match_id: i64,
    player_id: i64,
    games: &[Game],
) -> Result<Result<Match, Refusal>, sqlx::Error> {
    let Some(found) = get(pool, match_id, player_id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if found.coop {
        return Ok(Err(Refusal::Coop));
    }
    if let Err(problem) = check_games(&found.rules, games, 0) {
        return Ok(Err(Refusal::BadReport(problem)));
    }
    let mut transaction = pool.begin().await?;
    // The opponent's report or a sweep can't settle it in between.
    let row = sqlx::query_as!(
        Row,
        "SELECT match_id, state, home, away, rule_set, rules, rules_hash, winner, created_at,
                home_ready_at, away_ready_at, go_at, playing_at, rematch_of, random,
                forfeited_by, forfeited_at, tournament_set_id, first_pick, home_partner,
                away_partner, coop, coop_result, ready_check, home_partner_ready_at,
                away_partner_ready_at, ended_by, uneven, viewable
         FROM matches WHERE match_id = $1 FOR UPDATE",
        match_id,
    )
    .fetch_one(&mut *transaction)
    .await?;
    let Some(locked) = stored(row) else {
        return Ok(Err(Refusal::NotFound));
    };
    if locked.stage() != "playing" {
        return Ok(Err(Refusal::State(locked.stage().into())));
    }
    let inserted = sqlx::query!(
        "INSERT INTO match_reports (match_id, player_id, games) VALUES ($1, $2, $3)
         ON CONFLICT DO NOTHING",
        match_id,
        player_id,
        serde_json::to_string(games).expect("games serialize"),
    )
    .execute(&mut *transaction)
    .await?
    .rows_affected();
    if inserted == 0 {
        return Ok(Err(Refusal::Reported));
    }
    let winner = locked.opponent(player_id);
    let forfeited_at = sqlx::query_scalar!(
        "UPDATE matches SET state = 'finished', winner = $2, forfeited_by = $3,
                            forfeited_at = now(), updated_at = now()
         WHERE match_id = $1
         RETURNING forfeited_at AS \"forfeited_at!\"",
        match_id,
        winner,
        player_id,
    )
    .fetch_one(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(Ok(Match {
        state: "finished".into(),
        winner: Some(winner),
        forfeited_by: Some(player_id),
        forfeited_at: Some(forfeited_at),
        ..locked
    }))
}

/// Whether a report of `match_id` ends with a game that broke off (a player
/// left or lost the connection).
pub async fn broke_off(
    executor: impl sqlx::PgExecutor<'_>,
    match_id: i64,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT EXISTS (SELECT 1 FROM match_reports
                        WHERE match_id = $1 AND games::jsonb -> -1 ->> 'interrupted' = 'true')
         AS \"broke!\"",
        match_id,
    )
    .fetch_one(executor)
    .await
}

/// Whether `player_id` has reported `match_id`.
pub async fn reported(pool: &PgPool, match_id: i64, player_id: i64) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query_scalar!(
        "SELECT 1 AS \"reported!\" FROM match_reports WHERE match_id = $1 AND player_id = $2",
        match_id,
        player_id,
    )
    .fetch_optional(pool)
    .await?
    .is_some())
}

/// The games `player_id` reported of `match_id`, as they saw them.
pub async fn games(pool: &PgPool, match_id: i64, player_id: i64) -> Result<Vec<Game>, sqlx::Error> {
    let games = sqlx::query_scalar!(
        "SELECT games FROM match_reports WHERE match_id = $1 AND player_id = $2",
        match_id,
        player_id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(games
        .and_then(|games| serde_json::from_str(&games).ok())
        .unwrap_or_default())
}

/// Both reports are in: the result if they agree.
async fn settle(
    transaction: &mut Transaction<'_, Postgres>,
    found: &Match,
    player_id: i64,
    games: &[Game],
    other: &[Game],
) -> Result<Match, sqlx::Error> {
    let agree = games.len() == other.len()
        && games
            .iter()
            .zip(other)
            .all(|(mine, theirs)| mine.same(&theirs.mirrored()));
    // The counting games decide; a set that broke off before anything counts
    // ends without a result.
    let (state, winner) = if agree {
        match result_of(&found.rules, games, player_id, found.opponent(player_id)) {
            Some(winner) => ("finished", winner),
            None => ("dissolved", None),
        }
    } else {
        ("disputed", None)
    };
    sqlx::query!(
        "UPDATE matches SET state = $2, winner = $3, updated_at = now() WHERE match_id = $1",
        found.id,
        state,
        winner,
    )
    .execute(&mut **transaction)
    .await?;
    Ok(Match {
        state: state.into(),
        winner,
        ..found.clone()
    })
}

/// A co-op set's first report, from the players' side, settles it: it is
/// `finished` with its [`Match::coop_result`] when a game counts
/// ([`Game::counts`]), else `dissolved`. Never `disputed`: nobody reports the
/// CPU's side.
async fn settle_coop(
    transaction: &mut Transaction<'_, Postgres>,
    found: &Match,
    games: &[Game],
) -> Result<Match, sqlx::Error> {
    let result = coop_result_of(&found.rules, games);
    let state = if result.is_some() {
        "finished"
    } else {
        "dissolved"
    };
    sqlx::query!(
        "UPDATE matches SET state = $2, coop_result = $3, updated_at = now() WHERE match_id = $1",
        found.id,
        state,
        result,
    )
    .execute(&mut **transaction)
    .await?;
    Ok(Match {
        state: state.into(),
        coop_result: result.map(str::to_owned),
        ..found.clone()
    })
}

/// A report fits a series by `rules`: at least `fewest` games and no more
/// than it has, plausible scores and names.
fn check_games(rules: &Rules, games: &[Game], fewest: usize) -> Result<(), String> {
    if games.len() < fewest || games.len() > usize::from(rules.games).min(MAX_GAMES) {
        return Err(format!("a report has {fewest} to {} games", rules.games));
    }
    for (index, game) in games.iter().enumerate() {
        if game.my_score > 99 || game.opponent_score > 99 {
            return Err("scores are 0 to 99".into());
        }
        if game.interrupted && index + 1 != games.len() {
            return Err("only the last game can have broken off".into());
        }
        if game
            .played
            .is_some_and(|played| !(0.0..=1.0).contains(&played))
        {
            return Err("played is 0 to 1".into());
        }
        match (&game.my_stats, &game.opponent_stats) {
            (None, None) => {}
            (Some(mine), Some(theirs)) if mine.plausible() && theirs.plausible() => {}
            _ => return Err("stats are both teams' plausible numbers, or none".into()),
        }
        for name in [&game.my_captain, &game.opponent_captain, &game.stadium] {
            let valid = (1..=32).contains(&name.len())
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
            if !valid {
                return Err("captains and stadiums are lowercase names".into());
            }
        }
    }
    Ok(())
}

/// Moves `found` from one of `from` to `to`.
async fn move_state(
    pool: &PgPool,
    found: Match,
    from: &[&str],
    to: &str,
) -> Result<Result<Match, Refusal>, sqlx::Error> {
    let from: Vec<String> = from.iter().map(|state| state.to_string()).collect();
    let moved = sqlx::query!(
        "UPDATE matches SET state = $2, updated_at = now()
         WHERE match_id = $1 AND state = ANY($3)",
        found.id,
        to,
        &from,
    )
    .execute(pool)
    .await?
    .rows_affected();
    if moved == 0 {
        return Ok(Err(Refusal::State(found.state)));
    }
    Ok(Ok(Match {
        state: to.into(),
        ..found
    }))
}

/// [`move_state`], with `by` the player who ended the set.
async fn end_by(
    pool: &PgPool,
    found: Match,
    from: &[&str],
    to: &str,
    by: i64,
) -> Result<Result<Match, Refusal>, sqlx::Error> {
    let from: Vec<String> = from.iter().map(|state| state.to_string()).collect();
    let moved = sqlx::query!(
        "UPDATE matches SET state = $2, ended_by = $4, updated_at = now()
         WHERE match_id = $1 AND state = ANY($3)",
        found.id,
        to,
        &from,
        by,
    )
    .execute(pool)
    .await?
    .rows_affected();
    if moved == 0 {
        return Ok(Err(Refusal::State(found.state)));
    }
    Ok(Ok(Match {
        state: to.into(),
        ended_by: Some(by),
        ..found
    }))
}

fn stored(row: Row) -> Option<Match> {
    let rules = match Rules::from_json(&row.rules) {
        Ok(rules) => rules,
        Err(error) => {
            tracing::warn!(target: "profiles", match_id = row.match_id, %error, "match rules not understood");
            return None;
        }
    };
    Some(Match {
        id: row.match_id,
        state: row.state,
        home: row.home,
        away: row.away,
        rule_set: row.rule_set,
        rules,
        rules_hash: row.rules_hash,
        winner: row.winner,
        created_at: row.created_at,
        ready_at: [row.home_ready_at, row.away_ready_at],
        go_at: row.go_at,
        playing_at: row.playing_at,
        rematch_of: row.rematch_of,
        random: row.random,
        forfeited_by: row.forfeited_by,
        forfeited_at: row.forfeited_at,
        tournament_set: row.tournament_set_id,
        first_pick: row.first_pick,
        partners: [row.home_partner, row.away_partner],
        coop: row.coop,
        coop_result: row.coop_result,
        ready_check: row.ready_check,
        partner_ready_at: [row.home_partner_ready_at, row.away_partner_ready_at],
        ended_by: row.ended_by,
        uneven: row.uneven,
        viewable: row.viewable,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::{
        players::{self, Identity},
        rules,
    };

    /// The [`Side`] of a player with that online partner, if any.
    fn with(partner: Option<i64>) -> Side {
        Side {
            partner,
            players: 1 + u8::from(partner.is_some()),
        }
    }

    /// [`SideOf`] for players without parties.
    fn alone(_: i64) -> Side {
        with(None)
    }

    async fn player(pool: &PgPool, name: &str) -> i64 {
        let id = name.to_lowercase();
        players::sign_in(
            pool,
            &Identity {
                provider: "test",
                external_id: &id,
                username: name,
                display_name: name,
                avatar_url: None,
            },
        )
        .await
        .unwrap()
    }

    async fn competitive(pool: &PgPool) -> RuleSet {
        rules::list(pool)
            .await
            .unwrap()
            .into_iter()
            .find(|set| set.name == "Competitive")
            .unwrap()
    }

    fn game(mine: u32, theirs: u32) -> Game {
        Game {
            my_score: mine,
            opponent_score: theirs,
            my_captain: "mario".into(),
            opponent_captain: "bowser".into(),
            stadium: "the_palace".into(),
            interrupted: false,
            played: None,
            my_stats: None,
            opponent_stats: None,
        }
    }

    fn broke_off(mine: u32, theirs: u32, played: f32) -> Game {
        Game {
            interrupted: true,
            played: Some(played),
            ..game(mine, theirs)
        }
    }

    async fn rule_set(pool: &PgPool, name: &str) -> RuleSet {
        rules::list(pool)
            .await
            .unwrap()
            .into_iter()
            .find(|set| set.name == name)
            .unwrap()
    }

    /// An accepted set of `home` against `away` by `rules`.
    async fn accepted(pool: &PgPool, home: i64, away: i64, rules: &RuleSet) -> Match {
        let made = challenge(pool, home, away, rules, None, false)
            .await
            .unwrap()
            .unwrap();
        answer(pool, made.id, away, true, None, false, &alone)
            .await
            .unwrap()
            .unwrap()
    }

    #[sqlx::test]
    async fn a_game_that_broke_off_counts_once_a_third_was_played(pool: PgPool) {
        let (mario, bowser) = (player(&pool, "Mario").await, player(&pool, "Bowser").await);
        let by_time = rule_set(&pool, "Retail ranked").await;
        let by_goals = competitive(&pool).await;
        assert_eq!(
            (by_time.rules.limit.as_str(), by_goals.rules.goals),
            ("time", 10)
        );

        // By time, a third of its clock; by goals, a third of them by the
        // leader. A 0-0 that broke off never counts; played games always do.
        assert!(!broke_off(1, 0, 0.3).counts(&by_time.rules));
        assert!(broke_off(1, 0, 0.34).counts(&by_time.rules));
        assert!(!broke_off(0, 0, 0.9).counts(&by_time.rules));
        assert!(broke_off(4, 1, 0.0).counts(&by_goals.rules));
        assert!(!broke_off(3, 2, 0.9).counts(&by_goals.rules));
        assert!(game(0, 0).counts(&by_time.rules));

        // Both games report it: it counts at its score, though their clocks
        // saw a little more or less of it.
        let set = accepted(&pool, mario, bowser, &by_time).await;
        let mario_saw = [game(3, 1), broke_off(2, 0, 0.4)];
        let mut bowser_saw: Vec<Game> = mario_saw.iter().map(Game::mirrored).collect();
        bowser_saw[1].played = Some(0.41);
        report(&pool, set.id, mario, &mario_saw)
            .await
            .unwrap()
            .unwrap();
        let settled = report(&pool, set.id, bowser, &bowser_saw)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (settled.state.as_str(), settled.winner),
            ("finished", Some(mario))
        );

        // Too early: only the played game counts.
        let set = accepted(&pool, bowser, mario, &by_time).await;
        let bowser_saw = [game(0, 2), broke_off(3, 0, 0.2)];
        let mario_saw: Vec<Game> = bowser_saw.iter().map(Game::mirrored).collect();
        report(&pool, set.id, bowser, &bowser_saw)
            .await
            .unwrap()
            .unwrap();
        let settled = report(&pool, set.id, mario, &mario_saw)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (settled.state.as_str(), settled.winner),
            ("finished", Some(mario))
        );

        // Nothing counts: no result.
        let set = accepted(&pool, mario, bowser, &by_time).await;
        report(&pool, set.id, mario, &[broke_off(0, 0, 0.8)])
            .await
            .unwrap()
            .unwrap();
        let settled = report(&pool, set.id, bowser, &[broke_off(0, 0, 0.8).mirrored()])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (settled.state.as_str(), settled.winner),
            ("dissolved", None)
        );
        // Only the last game can have broken off.
        let set = accepted(&pool, mario, bowser, &by_time).await;
        assert!(matches!(
            report(&pool, set.id, mario, &[broke_off(1, 0, 0.5), game(1, 0)])
                .await
                .unwrap(),
            Err(Refusal::BadReport(_))
        ));
        cancel(&pool, set.id, mario).await.unwrap().unwrap();
    }

    #[sqlx::test]
    async fn a_set_whose_other_player_went_is_settled_from_one_report(pool: PgPool) {
        let (mario, bowser) = (player(&pool, "Mario").await, player(&pool, "Bowser").await);
        let by_time = rule_set(&pool, "Retail ranked").await;
        let gone = |player_id: i64| {
            let pool = pool.clone();
            async move {
                sqlx::query!(
                    "UPDATE players SET heartbeat_at = now() - interval '2 minutes' WHERE player_id = $1",
                    player_id
                )
                .execute(&pool)
                .await
                .unwrap();
            }
        };

        // Bowser's Recharged closed in game 2, after Mario's goal half-way
        // through: Mario's report settles the set.
        let set = accepted(&pool, mario, bowser, &by_time).await;
        report(&pool, set.id, mario, &[game(3, 1), broke_off(1, 0, 0.5)])
            .await
            .unwrap()
            .unwrap();
        assert!(
            sweep(&pool).await.unwrap().is_empty(),
            "Bowser is still there"
        );
        gone(bowser).await;
        assert_eq!(sweep(&pool).await.unwrap(), [set.id]);
        let settled = get(&pool, set.id, mario).await.unwrap().unwrap();
        assert_eq!(
            (settled.state.as_str(), settled.winner),
            ("finished", Some(mario))
        );

        // Gone before anything counted: no result.
        sqlx::query!("UPDATE players SET heartbeat_at = now()")
            .execute(&pool)
            .await
            .unwrap();
        let set = accepted(&pool, mario, bowser, &by_time).await;
        report(&pool, set.id, mario, &[broke_off(1, 0, 0.1)])
            .await
            .unwrap()
            .unwrap();
        gone(bowser).await;
        assert_eq!(sweep(&pool).await.unwrap(), [set.id]);
        let ended = get(&pool, set.id, mario).await.unwrap().unwrap();
        assert_eq!((ended.state.as_str(), ended.winner), ("dissolved", None));
    }

    #[sqlx::test]
    async fn a_challenge_is_accepted_played_and_settled(pool: PgPool) {
        let (mario, bowser) = (player(&pool, "Mario").await, player(&pool, "Bowser").await);
        let rules = competitive(&pool).await;
        let made = challenge(&pool, mario, bowser, &rules, None, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(made.state, "challenged");
        assert_eq!(made.rules_hash, rules.hash);
        assert_eq!(current(&pool, bowser).await.unwrap(), Some(made.clone()));

        // Only the challenged answers; nobody else sees the match.
        let third = player(&pool, "Luigi").await;
        assert_eq!(
            answer(&pool, made.id, mario, true, None, false, &alone)
                .await
                .unwrap(),
            Err(Refusal::NotYours)
        );
        assert_eq!(
            answer(&pool, made.id, third, true, None, false, &alone)
                .await
                .unwrap(),
            Err(Refusal::NotFound)
        );
        let accepted = answer(&pool, made.id, bowser, true, None, false, &alone)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(accepted.state, "accepted");

        let mario_saw = [game(3, 1), game(0, 2), game(2, 1)];
        let bowser_saw: Vec<Game> = mario_saw.iter().map(Game::mirrored).collect();
        let first = report(&pool, made.id, mario, &mario_saw)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.state, "accepted");
        assert!(reported(&pool, made.id, mario).await.unwrap());
        assert_eq!(
            report(&pool, made.id, mario, &mario_saw).await.unwrap(),
            Err(Refusal::Reported)
        );
        let settled = report(&pool, made.id, bowser, &bowser_saw)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(settled.state, "finished");
        assert_eq!(settled.winner, Some(mario));
        assert_eq!(games(&pool, made.id, bowser).await.unwrap(), bowser_saw);

        // Both are free for the next one, which the finished one stays
        // behind.
        let next = challenge(&pool, bowser, mario, &rules, None, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current(&pool, mario).await.unwrap().unwrap().id, next.id);
    }

    #[sqlx::test]
    async fn reports_that_disagree_dispute_the_match(pool: PgPool) {
        let (mario, bowser) = (player(&pool, "Mario").await, player(&pool, "Bowser").await);
        let rules = competitive(&pool).await;
        let found = challenge(&pool, mario, bowser, &rules, None, false)
            .await
            .unwrap()
            .unwrap();
        answer(&pool, found.id, bowser, true, None, false, &alone)
            .await
            .unwrap()
            .unwrap();
        report(&pool, found.id, mario, &[game(3, 1)])
            .await
            .unwrap()
            .unwrap();
        // Bowser claims the win.
        let disputed = report(&pool, found.id, bowser, &[game(3, 1)])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(disputed.state, "disputed");
        assert_eq!(disputed.winner, None);
    }

    #[sqlx::test]
    async fn one_match_at_a_time(pool: PgPool) {
        let (mario, bowser, luigi) = (
            player(&pool, "Mario").await,
            player(&pool, "Bowser").await,
            player(&pool, "Luigi").await,
        );
        let rules = competitive(&pool).await;
        let found = challenge(&pool, mario, bowser, &rules, None, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            challenge(&pool, luigi, bowser, &rules, None, false)
                .await
                .unwrap(),
            Err(Refusal::Busy)
        );
        assert_eq!(
            challenge(&pool, mario, luigi, &rules, None, false)
                .await
                .unwrap(),
            Err(Refusal::Busy)
        );
        let declined = answer(&pool, found.id, bowser, false, None, false, &alone)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(declined.state, "declined");
        assert_eq!(
            cancel(&pool, found.id, mario).await.unwrap(),
            Err(Refusal::State("declined".into()))
        );
        let again = challenge(&pool, luigi, bowser, &rules, None, false)
            .await
            .unwrap()
            .unwrap();
        let cancelled = cancel(&pool, again.id, luigi).await.unwrap().unwrap();
        assert_eq!(cancelled.state, "cancelled");
    }

    #[sqlx::test]
    async fn reports_must_fit_the_series(pool: PgPool) {
        let (mario, bowser) = (player(&pool, "Mario").await, player(&pool, "Bowser").await);
        let rules = competitive(&pool).await;
        let found = challenge(&pool, mario, bowser, &rules, None, false)
            .await
            .unwrap()
            .unwrap();
        // Not accepted yet.
        assert_eq!(
            report(&pool, found.id, mario, &[game(1, 0)]).await.unwrap(),
            Err(Refusal::State("challenged".into()))
        );
        answer(&pool, found.id, bowser, true, None, false, &alone)
            .await
            .unwrap()
            .unwrap();
        for games in [vec![], vec![game(1, 0); 4]] {
            assert!(matches!(
                report(&pool, found.id, mario, &games).await.unwrap(),
                Err(Refusal::BadReport(_))
            ));
        }
        let mut odd = game(1, 0);
        odd.stadium = "<the palace>".into();
        assert!(matches!(
            report(&pool, found.id, mario, &[odd]).await.unwrap(),
            Err(Refusal::BadReport(_))
        ));
        // Stats are both teams' or none, and could be a game's.
        let stats = TeamStats {
            shots_on_goal: 5,
            mega_strikes: 1,
            possession: 4200,
            ..Default::default()
        };
        let one_team = Game {
            my_stats: Some(stats),
            ..game(1, 0)
        };
        let impossible = Game {
            my_stats: Some(stats),
            opponent_stats: Some(TeamStats {
                mega_strike_goals: 2,
                ..stats
            }),
            ..game(1, 0)
        };
        for games in [[one_team], [impossible]] {
            assert!(matches!(
                report(&pool, found.id, mario, &games).await.unwrap(),
                Err(Refusal::BadReport(_))
            ));
        }
        // The other team's stats as the opponent saw them; the server keeps
        // what each report says.
        let seen = Game {
            my_stats: Some(stats),
            opponent_stats: Some(TeamStats::default()),
            ..game(1, 0)
        };
        report(&pool, found.id, mario, std::slice::from_ref(&seen))
            .await
            .unwrap()
            .unwrap();
        let settled = report(&pool, found.id, bowser, &[seen.mirrored()])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(settled.state, "finished");
        let kept: String = sqlx::query_scalar!(
            "SELECT games FROM match_reports WHERE match_id = $1 AND player_id = $2",
            found.id,
            bowser,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let kept: Vec<Game> = serde_json::from_str(&kept).unwrap();
        assert_eq!(kept, [seen.mirrored()]);
        assert_eq!(kept[0].opponent_stats, Some(stats));
    }

    #[sqlx::test]
    async fn waiting_too_long_expires_a_challenge(pool: PgPool) {
        let (mario, bowser) = (player(&pool, "Mario").await, player(&pool, "Bowser").await);
        let rules = competitive(&pool).await;
        let found = challenge(&pool, mario, bowser, &rules, None, false)
            .await
            .unwrap()
            .unwrap();
        assert!(sweep(&pool).await.unwrap().is_empty());
        sqlx::query!(
            "UPDATE matches SET created_at = now() - interval '11 minutes' WHERE match_id = $1",
            found.id,
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(sweep(&pool).await.unwrap(), [found.id]);
        assert_eq!(
            current(&pool, mario).await.unwrap().unwrap().state,
            "expired"
        );
    }

    /// The players' launchers or games made a request `seconds` ago.
    async fn seen(pool: &PgPool, seconds: i32, players: &[i64]) {
        sqlx::query!(
            "UPDATE players SET heartbeat_at = now() - make_interval(secs => $1)
             WHERE player_id = ANY($2)",
            f64::from(seconds),
            players,
        )
        .execute(pool)
        .await
        .unwrap();
    }

    #[sqlx::test]
    async fn both_ready_go_and_their_games_play(pool: PgPool) {
        let (mario, bowser) = (player(&pool, "Mario").await, player(&pool, "Bowser").await);
        let rules = competitive(&pool).await;
        let found = challenge(&pool, mario, bowser, &rules, None, false)
            .await
            .unwrap()
            .unwrap();
        // The challenge is the challenger's Ready to play!; the button does
        // nothing before the challenge is accepted.
        assert_eq!(found.stage(), "invited");
        assert!(found.ready_at[0].is_some() && found.ready_at[1].is_none());
        assert_eq!(
            ready_to_play(&pool, found.id, mario, true).await.unwrap(),
            Err(Refusal::State("invited".into()))
        );
        // The accept is the other's: the set goes.
        let both = answer(&pool, found.id, bowser, true, None, false, &alone)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(both.stage(), "go");
        assert!(both.ready_at[0].is_some() && both.ready_at[1].is_some());
        // Taken back before the games met: open again, until both are ready.
        let back = ready_to_play(&pool, found.id, mario, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(back.stage(), "open");
        assert_eq!(back.go_at, None);
        ready_to_play(&pool, found.id, bowser, false)
            .await
            .unwrap()
            .unwrap();
        let one = ready_to_play(&pool, found.id, mario, true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(one.stage(), "open");
        assert!(one.ready_at[0].is_some() && one.ready_at[1].is_none());
        ready_to_play(&pool, found.id, bowser, true)
            .await
            .unwrap()
            .unwrap();
        // The games: one waits, then both meet.
        game_ready(&pool, found.id, Seat::leader(0), false)
            .await
            .unwrap();
        assert_eq!(
            get(&pool, found.id, mario).await.unwrap().unwrap().stage(),
            "go"
        );
        game_ready(&pool, found.id, Seat::leader(1), true)
            .await
            .unwrap();
        assert_eq!(
            get(&pool, found.id, mario).await.unwrap().unwrap().stage(),
            "playing"
        );
        // Playing: pressing Ready to play! again changes nothing (taking it
        // back: a_game_that_stops_on_its_way_to_the_match_sets_the_set_back).
        assert_eq!(
            ready_to_play(&pool, found.id, bowser, true).await.unwrap(),
            Err(Refusal::State("playing".into()))
        );
    }

    /// The WFC profile `player_id`'s game logs in as (user `user_id`'s).
    async fn game_profile(pool: &PgPool, player_id: i64, user_id: i64) -> i32 {
        crate::accounts::log_in(pool, user_id).await.unwrap();
        let profile =
            crate::accounts::profile_login(pool, user_id, "R4QEaaaaaaa", Some("Mii"), "10.0.0.1")
                .await
                .unwrap()
                .profile_id;
        players::bind_wfc(pool, player_id, profile).await.unwrap();
        profile
    }

    /// `profile`'s game reported the start of a match `seconds` ago.
    async fn match_started(pool: &PgPool, profile: i32, seconds: f64) {
        let id = sqlx::query_scalar!(
            "INSERT INTO online_matches (release, mode, best_of, home_mii, away_mii, home_captain,
                                         away_captain, started_at)
             VALUES ('R4QE', 'ranked', 1, 'A', 'B', 'mario', 'bowser', now() - make_interval(secs => $1))
             RETURNING match_id",
            seconds,
        )
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query!(
            "INSERT INTO online_match_sides (match_id, side, profile_id, series, mii, opponent_mii,
                                             home_captain, away_captain, release, opened_at)
             VALUES ($1, 'home', $2, $1, 'A', 'B', 'mario', 'bowser', 'R4QE',
                     now() - make_interval(secs => $3))",
            id,
            profile,
            seconds,
        )
        .execute(pool)
        .await
        .unwrap();
    }

    #[sqlx::test]
    async fn a_game_that_stops_on_its_way_to_the_match_sets_the_set_back(pool: PgPool) {
        let (found, mario, bowser) = playing_set(&pool).await;
        // Mario's game played a match an hour ago, long before this set's
        // games met: no game of the set began.
        let profile = game_profile(&pool, mario, 1).await;
        match_started(&pool, profile, 3600.0).await;
        // Bowser's game stopped on its way to the match (a popup in the
        // search or the draft): its Ready to play! is taken back and the set
        // is open again, so Mario's game leaves its search.
        let back = ready_to_play(&pool, found.id, bowser, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(back.stage(), "open");
        assert_eq!((back.go_at, back.playing_at), (None, None));
        assert!(back.ready_at[0].is_some() && back.ready_at[1].is_none());
        // Ready again: the games meet again.
        let again = ready_to_play(&pool, found.id, bowser, true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(again.stage(), "go");
        game_ready(&pool, found.id, Seat::leader(1), true)
            .await
            .unwrap();
        assert_eq!(
            get(&pool, found.id, mario).await.unwrap().unwrap().stage(),
            "playing"
        );
        // A game of the set began (Mario's game reported its match): the
        // reports and the sweep end the set, not Ready to play!.
        match_started(&pool, profile, 0.0).await;
        assert_eq!(
            ready_to_play(&pool, found.id, bowser, false).await.unwrap(),
            Err(Refusal::State("playing".into()))
        );
    }

    #[sqlx::test]
    async fn a_partners_game_that_stops_sets_the_set_back_until_a_game_began(pool: PgPool) {
        let (found, mario, bowser) = playing_set(&pool).await;
        let (peach, toad) = (player(&pool, "Peach").await, player(&pool, "Toad").await);
        let partner = async |player_id: Option<i64>| {
            sqlx::query!(
                "UPDATE matches SET home_partner = $2 WHERE match_id = $1",
                found.id,
                player_id,
            )
            .execute(&pool)
            .await
            .unwrap();
        };
        // In a set of two nobody else has a say.
        assert_eq!(
            ready_to_play(&pool, found.id, peach, false).await.unwrap(),
            Err(Refusal::NotFound)
        );
        partner(Some(peach)).await;
        for (player_id, ready) in [(peach, true), (toad, false), (toad, true)] {
            assert_eq!(
                ready_to_play(&pool, found.id, player_id, ready)
                    .await
                    .unwrap(),
                Err(Refusal::NotFound)
            );
        }
        let stage = async || {
            let found = get(&pool, found.id, bowser).await.unwrap().unwrap();
            (
                found.stage(),
                found.ready_at.map(|ready_at| ready_at.is_some()),
            )
        };
        assert_eq!(stage().await, ("playing", [true, true]));

        // Peach's game stopped before a game of the set began: her side's
        // Ready to play!, Mario's, is taken back.
        ready_to_play(&pool, found.id, peach, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stage().await, ("open", [false, true]));
        // Again, after Mario is ready anew but Bowser isn't: it stays.
        ready_to_play(&pool, found.id, bowser, false)
            .await
            .unwrap()
            .unwrap();
        ready_to_play(&pool, found.id, mario, true)
            .await
            .unwrap()
            .unwrap();
        ready_to_play(&pool, found.id, peach, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stage().await, ("open", [true, false]));

        // The set plays, and a game of it began: the sweep and the reports
        // end it, as with a leader's game.
        ready_to_play(&pool, found.id, bowser, true)
            .await
            .unwrap()
            .unwrap();
        game_ready(&pool, found.id, Seat::leader(0), true)
            .await
            .unwrap();
        let profile = game_profile(&pool, bowser, 1).await;
        match_started(&pool, profile, 0.0).await;
        assert_eq!(
            ready_to_play(&pool, found.id, peach, false).await.unwrap(),
            Err(Refusal::State("playing".into()))
        );
        assert_eq!(stage().await, ("playing", [true, true]));
    }

    #[sqlx::test]
    async fn a_reported_set_keeps_playing(pool: PgPool) {
        let (found, mario, bowser) = playing_set(&pool).await;
        report(&pool, found.id, mario, &[game(1, 0)])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            ready_to_play(&pool, found.id, bowser, false).await.unwrap(),
            Err(Refusal::State("playing".into()))
        );
    }

    #[sqlx::test]
    async fn an_older_launchers_game_counts_as_ready(pool: PgPool) {
        let (mario, bowser) = (player(&pool, "Mario").await, player(&pool, "Bowser").await);
        let rules = competitive(&pool).await;
        let found = challenge(&pool, mario, bowser, &rules, None, false)
            .await
            .unwrap()
            .unwrap();
        answer(&pool, found.id, bowser, true, None, false, &alone)
            .await
            .unwrap()
            .unwrap();
        game_ready(&pool, found.id, Seat::leader(1), false)
            .await
            .unwrap();
        let open = ready_to_play(&pool, found.id, mario, true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(open.stage(), "go");
    }

    #[sqlx::test]
    async fn closing_recharged_settles_or_dissolves_the_set(pool: PgPool) {
        let (mario, bowser) = (player(&pool, "Mario").await, player(&pool, "Bowser").await);
        let rules = competitive(&pool).await;
        let found = challenge(&pool, mario, bowser, &rules, None, false)
            .await
            .unwrap()
            .unwrap();
        answer(&pool, found.id, bowser, true, None, false, &alone)
            .await
            .unwrap()
            .unwrap();
        seen(&pool, 5, &[mario, bowser]).await;
        assert!(sweep(&pool).await.unwrap().is_empty());
        // Mario reported and closed everything: the set waits for Bowser's.
        report(&pool, found.id, mario, &[game(1, 0)])
            .await
            .unwrap()
            .unwrap();
        seen(&pool, 61, &[mario]).await;
        assert!(sweep(&pool).await.unwrap().is_empty());
        // Bowser's Recharged went away without a report: Mario's settles it.
        seen(&pool, 61, &[bowser]).await;
        assert_eq!(sweep(&pool).await.unwrap(), [found.id]);
        let ended = get(&pool, found.id, mario).await.unwrap().unwrap();
        assert_eq!(
            (ended.state.as_str(), ended.winner),
            ("finished", Some(mario))
        );
    }

    /// The games of `match_id`, the challenger's and the challenged's, last
    /// said they are ready `seconds` ago.
    async fn games_said_ready(pool: &PgPool, match_id: i64, seconds: [i32; 2]) {
        sqlx::query!(
            "UPDATE matches SET home_game_ready_at = now() - make_interval(secs => $2),
                                away_game_ready_at = now() - make_interval(secs => $3)
             WHERE match_id = $1",
            match_id,
            f64::from(seconds[0]),
            f64::from(seconds[1]),
        )
        .execute(pool)
        .await
        .unwrap();
    }

    /// Mario and Bowser's set, whose games said they are ready and met in
    /// RANKED; both have Recharged open.
    async fn playing_set(pool: &PgPool) -> (Match, i64, i64) {
        let (mario, bowser) = (player(pool, "Mario").await, player(pool, "Bowser").await);
        let rules = competitive(pool).await;
        let found = challenge(pool, mario, bowser, &rules, None, false)
            .await
            .unwrap()
            .unwrap();
        answer(pool, found.id, bowser, true, None, false, &alone)
            .await
            .unwrap()
            .unwrap();
        for (side, paired) in [(0, false), (1, true)] {
            game_called(pool, found.id, Seat::leader(side))
                .await
                .unwrap();
            game_ready(pool, found.id, Seat::leader(side), paired)
                .await
                .unwrap();
        }
        seen(pool, 5, &[mario, bowser]).await;
        let found = get(pool, found.id, mario).await.unwrap().unwrap();
        assert_eq!(found.stage(), "playing");
        (found, mario, bowser)
    }

    #[sqlx::test]
    async fn a_set_broken_off_without_a_result_is_dissolved(pool: PgPool) {
        // Either game stops, the other may still say it is ready.
        for quiet in [[61, 5], [5, 61]] {
            let (found, mario, bowser) = playing_set(&pool).await;
            assert!(sweep(&pool).await.unwrap().is_empty());
            games_said_ready(&pool, found.id, [50, 5]).await;
            assert!(sweep(&pool).await.unwrap().is_empty());
            assert_eq!(
                get(&pool, found.id, mario).await.unwrap().unwrap().stage(),
                "playing"
            );
            // Nothing to report, while both players still have Recharged
            // open.
            games_said_ready(&pool, found.id, quiet).await;
            assert!(
                sweep_unanswered(&pool).await.unwrap().is_empty(),
                "nobody was heard from while the server restarted"
            );
            assert_eq!(sweep(&pool).await.unwrap(), [found.id]);
            let ended = get(&pool, found.id, mario).await.unwrap().unwrap();
            assert_eq!(
                (ended.state.as_str(), ended.stage(), ended.winner),
                ("dissolved", "dissolved", None)
            );
            // Neither is in a set any more.
            assert!(!busy_now(&pool, mario, bowser).await);
        }
    }

    /// Whether `first` or `second` has a set to play.
    async fn busy_now(pool: &PgPool, first: i64, second: i64) -> bool {
        let mut transaction = pool.begin().await.unwrap();
        busy(&mut transaction, &[first, second], None)
            .await
            .unwrap()
    }

    #[sqlx::test]
    async fn a_set_with_one_report_waits_for_the_other(pool: PgPool) {
        let (found, mario, bowser) = playing_set(&pool).await;
        report(&pool, found.id, mario, &[game(1, 0)])
            .await
            .unwrap()
            .unwrap();
        games_said_ready(&pool, found.id, [61, 61]).await;
        assert!(sweep(&pool).await.unwrap().is_empty());
        let settled = report(&pool, found.id, bowser, &[game(1, 0).mirrored()])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(settled.state, "finished");
    }

    #[sqlx::test]
    async fn a_set_broken_off_is_settled_once_the_other_game_went_quiet(pool: PgPool) {
        // Bowser's game closed during the match, his launcher stays open:
        // Mario's report of the game that broke off settles the set once
        // Bowser's game has been quiet for 25 seconds.
        let (found, mario, bowser) = playing_set(&pool).await;
        report(&pool, found.id, mario, &[broke_off(4, 1, 0.5)])
            .await
            .unwrap()
            .unwrap();
        games_said_ready(&pool, found.id, [5, 20]).await;
        assert!(
            sweep(&pool).await.unwrap().is_empty(),
            "Bowser's game may still report"
        );
        games_said_ready(&pool, found.id, [5, 26]).await;
        assert_eq!(sweep(&pool).await.unwrap(), [found.id]);
        let ended = get(&pool, found.id, mario).await.unwrap().unwrap();
        assert_eq!(
            (ended.state.as_str(), ended.winner),
            ("finished", Some(mario))
        );
        assert!(!busy_now(&pool, mario, bowser).await);

        // At 0-0 nothing counts: the set ends without a result, as soon.
        let (found, mario, bowser) = playing_set(&pool).await;
        report(&pool, found.id, mario, &[broke_off(0, 0, 0.5)])
            .await
            .unwrap()
            .unwrap();
        games_said_ready(&pool, found.id, [5, 26]).await;
        assert_eq!(sweep(&pool).await.unwrap(), [found.id]);
        let ended = get(&pool, found.id, mario).await.unwrap().unwrap();
        assert_eq!((ended.state.as_str(), ended.winner), ("dissolved", None));
        assert!(!busy_now(&pool, mario, bowser).await);
    }

    #[sqlx::test]
    async fn a_forfeit_settles_the_set_for_the_opponent(pool: PgPool) {
        let (found, mario, bowser) = playing_set(&pool).await;
        // Too many games for the series; nobody else's set.
        assert!(matches!(
            forfeit(&pool, found.id, mario, &vec![game(1, 0); 4])
                .await
                .unwrap(),
            Err(Refusal::BadReport(_))
        ));
        let luigi = player(&pool, "Luigi").await;
        assert_eq!(
            forfeit(&pool, found.id, luigi, &[]).await.unwrap(),
            Err(Refusal::NotFound)
        );
        // Bowser's game saw the match break off and reported first; then
        // Mario's forfeit comes, ahead in the games.
        report(&pool, found.id, bowser, &[game(0, 1), broke_off(0, 2, 0.5)])
            .await
            .unwrap()
            .unwrap();
        let ended = forfeit(&pool, found.id, mario, &[game(1, 0)])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (ended.state.as_str(), ended.winner, ended.forfeited_by),
            ("finished", Some(bowser), Some(mario))
        );
        assert_eq!(get(&pool, found.id, bowser).await.unwrap().unwrap(), ended);
        assert_eq!(games(&pool, found.id, mario).await.unwrap(), [game(1, 0)]);
        // Neither the sweep nor a report changes it.
        seen(&pool, 61, &[mario, bowser]).await;
        games_said_ready(&pool, found.id, [61, 61]).await;
        assert!(sweep(&pool).await.unwrap().is_empty());
        assert_eq!(
            report(&pool, found.id, bowser, &[game(0, 1)])
                .await
                .unwrap(),
            Err(Refusal::Reported)
        );
        assert_eq!(get(&pool, found.id, mario).await.unwrap().unwrap(), ended);
        assert!(!busy_now(&pool, mario, bowser).await);
    }

    #[sqlx::test]
    async fn a_set_whose_second_report_never_comes_is_settled_from_the_first(pool: PgPool) {
        let (found, mario, bowser) = playing_set(&pool).await;
        report(&pool, found.id, mario, &[game(1, 0)])
            .await
            .unwrap()
            .unwrap();
        let reported_ago = async |seconds: i32| {
            sqlx::query!(
                "UPDATE match_reports SET reported_at = now() - make_interval(secs => $2)
                 WHERE match_id = $1",
                found.id,
                f64::from(seconds),
            )
            .execute(&pool)
            .await
            .unwrap();
        };
        // Bowser's report may still come: the set waits.
        reported_ago(290).await;
        assert!(sweep(&pool).await.unwrap().is_empty());
        // It never came: Mario's settles it, and neither is in a set any more.
        reported_ago(301).await;
        assert_eq!(sweep(&pool).await.unwrap(), [found.id]);
        let ended = get(&pool, found.id, mario).await.unwrap().unwrap();
        assert_eq!(
            (ended.state.as_str(), ended.winner),
            ("finished", Some(mario))
        );
        assert!(!busy_now(&pool, mario, bowser).await);
    }

    #[sqlx::test]
    async fn a_go_whose_games_went_quiet_is_not_broken_off(pool: PgPool) {
        let (mario, bowser) = (player(&pool, "Mario").await, player(&pool, "Bowser").await);
        let rules = competitive(&pool).await;
        let found = challenge(&pool, mario, bowser, &rules, None, false)
            .await
            .unwrap()
            .unwrap();
        answer(&pool, found.id, bowser, true, None, false, &alone)
            .await
            .unwrap()
            .unwrap();
        game_ready(&pool, found.id, Seat::leader(0), false)
            .await
            .unwrap();
        seen(&pool, 5, &[mario, bowser]).await;
        games_said_ready(&pool, found.id, [61, 61]).await;
        // The games never met: the go timeout handles it, not this rule.
        assert!(sweep(&pool).await.unwrap().is_empty());
        assert_eq!(
            get(&pool, found.id, mario).await.unwrap().unwrap().stage(),
            "go"
        );
    }

    #[sqlx::test]
    async fn a_go_without_the_games_meeting_waits_again(pool: PgPool) {
        let (mario, bowser) = (player(&pool, "Mario").await, player(&pool, "Bowser").await);
        let rules = competitive(&pool).await;
        let found = challenge(&pool, mario, bowser, &rules, None, false)
            .await
            .unwrap()
            .unwrap();
        answer(&pool, found.id, bowser, true, None, false, &alone)
            .await
            .unwrap()
            .unwrap();
        ready_to_play(&pool, found.id, mario, true)
            .await
            .unwrap()
            .unwrap();
        ready_to_play(&pool, found.id, bowser, true)
            .await
            .unwrap()
            .unwrap();
        seen(&pool, 1, &[mario, bowser]).await;
        sqlx::query!(
            "UPDATE matches SET go_at = now() - interval '6 minutes' WHERE match_id = $1",
            found.id,
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(sweep(&pool).await.unwrap().is_empty());
        let waiting = get(&pool, found.id, mario).await.unwrap().unwrap();
        assert_eq!(waiting.stage(), "open");
        assert_eq!(waiting.ready_at, [None, None]);
    }

    #[sqlx::test]
    async fn a_rematch_by_both_starts_the_next_set(pool: PgPool) {
        let (mario, bowser) = (player(&pool, "Mario").await, player(&pool, "Bowser").await);
        let rules = competitive(&pool).await;
        let found = challenge(&pool, mario, bowser, &rules, None, false)
            .await
            .unwrap()
            .unwrap();
        // Not before the set ended.
        assert_eq!(
            rematch(&pool, found.id, bowser, None, &alone, false, false)
                .await
                .unwrap(),
            Err(Refusal::State("invited".into()))
        );
        answer(&pool, found.id, bowser, true, None, false, &alone)
            .await
            .unwrap()
            .unwrap();
        report(&pool, found.id, mario, &[game(1, 0)])
            .await
            .unwrap()
            .unwrap();
        report(&pool, found.id, bowser, &[game(0, 1)])
            .await
            .unwrap()
            .unwrap();
        // Bowser asks first: a challenge to Mario by the same rules.
        let offered = rematch(&pool, found.id, bowser, None, &alone, false, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (offered.stage(), offered.home, offered.rematch_of),
            ("invited", bowser, Some(found.id))
        );
        assert_eq!(offered.rules_hash, found.rules_hash);
        // Mario's Rematch takes it, and the set goes (both asked).
        let next = rematch(&pool, found.id, mario, None, &alone, false, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((next.id, next.stage()), (offered.id, "go"));
    }

    /// `found` played out: `winner` won its one game.
    async fn played(pool: &PgPool, found: &Match, winner: i64) {
        let loser = found.opponent(winner);
        report(pool, found.id, winner, &[game(1, 0)])
            .await
            .unwrap()
            .unwrap();
        report(pool, found.id, loser, &[game(0, 1)])
            .await
            .unwrap()
            .unwrap();
    }

    #[sqlx::test]
    async fn the_turn_goes_back_and_forth_with_the_stadium(pool: PgPool) {
        let (mario, bowser) = (player(&pool, "Mario").await, player(&pool, "Bowser").await);
        let rules = competitive(&pool).await;
        // The challenger's set: they picked the stadium and draft first.
        let first = accepted(&pool, mario, bowser, &rules).await;
        assert_eq!(first.first_pick, Some(mario));
        played(&pool, &first, mario).await;
        // Bowser's turn: his rematch picks the stadium.
        let second = rematch(
            &pool,
            first.id,
            bowser,
            Some("the_palace"),
            &alone,
            false,
            false,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            (
                second.home,
                second.first_pick,
                second.rules.stadium.as_str()
            ),
            (bowser, Some(bowser), "the_palace")
        );
        assert_eq!(second.rules_hash, second.rules.hash());
        assert_ne!(second.rules_hash, first.rules_hash);
        answer(&pool, second.id, mario, true, None, false, &alone)
            .await
            .unwrap()
            .unwrap();
        played(&pool, &second, bowser).await;
        // Mario's turn again, whoever asks: Bowser can't pick it...
        assert_eq!(
            rematch(
                &pool,
                second.id,
                bowser,
                Some("crater_field"),
                &alone,
                false,
                false
            )
            .await
            .unwrap(),
            Err(Refusal::NotYourPick)
        );
        let third = rematch(&pool, second.id, bowser, None, &alone, false, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (third.home, third.first_pick, third.rules.stadium.as_str()),
            (bowser, Some(mario), "the_palace")
        );
        // ...Mario's accept does (his Rematch, as the launcher's Accept).
        assert_eq!(
            rematch(
                &pool,
                second.id,
                mario,
                Some("nowhere"),
                &alone,
                false,
                false
            )
            .await
            .unwrap(),
            Err(Refusal::BadStadium(format!(
                "stadium: random or one of {}",
                rules::STADIUMS.join(", ")
            )))
        );
        let going = rematch(
            &pool,
            second.id,
            mario,
            Some("random"),
            &alone,
            false,
            false,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            (
                going.id,
                going.stage(),
                going.first_pick,
                going.rules.stadium.as_str()
            ),
            (third.id, "go", Some(mario), "random")
        );
        assert_eq!(going.rules_hash, going.rules.hash());
        assert_eq!(going.rules_hash, first.rules_hash);
    }

    #[sqlx::test]
    async fn only_the_turn_picks_the_stadium_on_accept(pool: PgPool) {
        let (mario, bowser) = (player(&pool, "Mario").await, player(&pool, "Bowser").await);
        let rules = competitive(&pool).await;
        // A challenge's stadium is the challenger's.
        let made = challenge(&pool, mario, bowser, &rules, None, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            answer(
                &pool,
                made.id,
                bowser,
                true,
                Some("the_palace"),
                false,
                &alone
            )
            .await
            .unwrap(),
            Err(Refusal::NotYourPick)
        );
        answer(&pool, made.id, bowser, true, None, false, &alone)
            .await
            .unwrap()
            .unwrap();
        played(&pool, &made, bowser).await;
        // Mario asks, Bowser has the turn: his accept picks it, his decline
        // can't. Without a pick (older games) the stadium stays.
        let offered = rematch(&pool, made.id, mario, None, &alone, false, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(offered.first_pick, Some(bowser));
        assert_eq!(
            answer(
                &pool,
                offered.id,
                bowser,
                false,
                Some("the_palace"),
                false,
                &alone
            )
            .await
            .unwrap(),
            Err(Refusal::NotYourPick)
        );
        let accepted = answer(
            &pool,
            offered.id,
            bowser,
            true,
            Some("the_palace"),
            false,
            &alone,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            (accepted.stage(), accepted.rules.stadium.as_str()),
            ("go", "the_palace")
        );
        let stored = get(&pool, offered.id, mario).await.unwrap().unwrap();
        assert_eq!(
            (stored.rules.stadium.as_str(), stored.rules_hash.as_str()),
            ("the_palace", stored.rules.hash().as_str())
        );
    }

    #[sqlx::test]
    async fn only_a_played_set_has_a_rematch(pool: PgPool) {
        let (mario, bowser) = (player(&pool, "Mario").await, player(&pool, "Bowser").await);
        let rules = competitive(&pool).await;
        let called_off = accepted(&pool, mario, bowser, &rules).await;
        cancel(&pool, called_off.id, bowser).await.unwrap().unwrap();
        assert_eq!(
            rematch(&pool, called_off.id, mario, None, &alone, false, false)
                .await
                .unwrap(),
            Err(Refusal::State("dissolved".into()))
        );
        // A forfeit is a result: the one who gave up may want another.
        let given_up = accepted(&pool, mario, bowser, &rules).await;
        sqlx::query!(
            "UPDATE matches SET playing_at = now() WHERE match_id = $1",
            given_up.id
        )
        .execute(&pool)
        .await
        .unwrap();
        forfeit(&pool, given_up.id, bowser, &[])
            .await
            .unwrap()
            .unwrap();
        let again = rematch(
            &pool,
            given_up.id,
            bowser,
            Some("the_palace"),
            &alone,
            false,
            false,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            (again.first_pick, again.rules.stadium.as_str()),
            (Some(bowser), "the_palace")
        );
    }

    /// Mario and Peach's party against Bowser and Wario's, playing: the four
    /// games said they are ready and met in RANKED; all four have Recharged
    /// open.
    async fn playing_party_set(pool: &PgPool) -> (Match, [i64; 4]) {
        let mut players = [0; 4];
        for (player_id, name) in players
            .iter_mut()
            .zip(["Mario", "Peach", "Bowser", "Wario"])
        {
            *player_id = player(pool, name).await;
        }
        let [mario, peach, bowser, wario] = players;
        let side_of = |player_id: i64| {
            if player_id == mario {
                with(Some(peach))
            } else if player_id == bowser {
                with(Some(wario))
            } else {
                alone(player_id)
            }
        };
        let rules = competitive(pool).await;
        let found = challenge_sides(pool, mario, bowser, &rules, &side_of, false, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.partners, [Some(peach), Some(wario)]);
        answer(pool, found.id, bowser, true, None, false, &side_of)
            .await
            .unwrap()
            .unwrap();
        let seats = [
            Seat::leader(0),
            Seat::partner(0),
            Seat::leader(1),
            Seat::partner(1),
        ];
        for (index, seat) in seats.into_iter().enumerate() {
            game_called(pool, found.id, seat).await.unwrap();
            game_ready(pool, found.id, seat, index == 3).await.unwrap();
        }
        seen(pool, 5, &players).await;
        let found = get(pool, found.id, mario).await.unwrap().unwrap();
        assert_eq!((found.stage(), found.set_games()), ("playing", [2, 2]));
        (found, players)
    }

    #[sqlx::test]
    async fn a_set_of_parties_ends_once_a_partner_is_gone(pool: PgPool) {
        let (found, [mario, peach, _, wario]) = playing_party_set(&pool).await;
        // The partners are in the set too.
        assert!(busy_now(&pool, peach, wario).await);
        assert_eq!(found.member_side(peach), Some(0));
        assert_eq!((found.side(peach), found.is_partner(peach)), (None, true));
        assert!(sweep(&pool).await.unwrap().is_empty());
        // Peach closed Recharged: nothing was reported, the set ends.
        seen(&pool, 61, &[peach]).await;
        assert_eq!(sweep(&pool).await.unwrap(), [found.id]);
        let ended = get(&pool, found.id, mario).await.unwrap().unwrap();
        assert_eq!((ended.state.as_str(), ended.winner), ("dissolved", None));
        assert!(!busy_now(&pool, peach, wario).await);
    }

    #[sqlx::test]
    async fn the_leaders_reports_settle_a_set_of_parties(pool: PgPool) {
        // Mario reported; then Peach closed Recharged: Bowser's report still
        // settles the set.
        let (found, [mario, peach, bowser, _]) = playing_party_set(&pool).await;
        report(&pool, found.id, mario, &[game(1, 0)])
            .await
            .unwrap()
            .unwrap();
        seen(&pool, 61, &[peach]).await;
        assert!(sweep(&pool).await.unwrap().is_empty());
        let settled = report(&pool, found.id, bowser, &[game(1, 0).mirrored()])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (settled.state.as_str(), settled.winner),
            ("finished", Some(mario))
        );
    }

    #[sqlx::test]
    async fn a_partner_s_quiet_game_breaks_off_a_set_of_parties(pool: PgPool) {
        let (found, _) = playing_party_set(&pool).await;
        // Wario's game went quiet, the others' still call.
        sqlx::query!(
            "UPDATE matches SET away_partner_game_ready_at = now() - interval '50 seconds'
             WHERE match_id = $1",
            found.id,
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(sweep(&pool).await.unwrap().is_empty());
        sqlx::query!(
            "UPDATE matches SET away_partner_game_ready_at = now() - interval '61 seconds'
             WHERE match_id = $1",
            found.id,
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(sweep(&pool).await.unwrap(), [found.id]);
    }

    #[sqlx::test]
    async fn the_accept_takes_the_partners_as_the_parties_stand(pool: PgPool) {
        let mut players = [0; 6];
        for (player_id, name) in players
            .iter_mut()
            .zip(["Mario", "Peach", "Bowser", "Wario", "Luigi", "Daisy"])
        {
            *player_id = player(&pool, name).await;
        }
        let [mario, peach, bowser, wario, luigi, daisy] = players;
        let rules = competitive(&pool).await;
        let at_the_challenge = |player_id: i64| {
            if player_id == mario {
                with(Some(peach))
            } else if player_id == bowser {
                with(Some(wario))
            } else {
                alone(player_id)
            }
        };
        let found = challenge_sides(
            &pool,
            mario,
            bowser,
            &rules,
            &at_the_challenge,
            false,
            false,
        )
        .await
        .unwrap()
        .unwrap();
        // Wario left Bowser's party since: the challenge keeps him from
        // nothing.
        assert!(!busy_now(&pool, wario, daisy).await);
        // Luigi took his place, with a challenge of his own: refused.
        let luigis = challenge(&pool, luigi, daisy, &rules, None, false)
            .await
            .unwrap()
            .unwrap();
        let at_the_accept = |player_id: i64| {
            if player_id == mario {
                with(Some(peach))
            } else if player_id == bowser {
                with(Some(luigi))
            } else {
                alone(player_id)
            }
        };
        assert_eq!(
            answer(&pool, found.id, bowser, true, None, false, &at_the_accept)
                .await
                .unwrap(),
            Err(Refusal::Busy)
        );
        // His is called off: the set is the two parties' as they stand.
        cancel(&pool, luigis.id, luigi).await.unwrap().unwrap();
        let accepted = answer(&pool, found.id, bowser, true, None, false, &at_the_accept)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (accepted.partners, accepted.set_games()),
            ([Some(peach), Some(luigi)], [2, 2])
        );
        let stored = get_member(&pool, found.id, luigi).await.unwrap().unwrap();
        assert_eq!(stored.partners, [Some(peach), Some(luigi)]);
        assert_eq!(get_member(&pool, found.id, wario).await.unwrap(), None);
    }
}
