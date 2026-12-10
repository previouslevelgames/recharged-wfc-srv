//! Tournaments in the database (docs/tournaments.md): made, joined, started,
//! and moved on by their matches' results. The bracket itself is worked out
//! by [`super::bracket`] from the results and who left; this keeps its sets'
//! players and states up to date with it.

use std::collections::HashMap;

use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use time::OffsetDateTime;

use super::bracket::{self, Format, Outcome, Slot};
use crate::profiles::{
    matches::{self, Match, TeamStats},
    rules::{RuleSet, Rules},
};

/// How many finished tournaments the list shows.
const FINISHED_LISTED: i64 = 10;

/// A tournament to make.
pub struct NewTournament {
    pub name: String,
    /// The player who runs it; none: the server's admins.
    pub organizer: Option<i64>,
    pub format: Format,
    /// The rules and the name of the rule set they come from.
    pub rule_set: RuleSet,
    pub best_of: u8,
    pub semifinals_best_of: u8,
    pub finals_best_of: u8,
    pub max_entrants: Option<i32>,
    /// Entries close then; none: when it starts.
    pub registration_ends_at: Option<OffsetDateTime>,
    /// Its sets are played from then; none: as soon as it starts.
    pub starts_at: Option<OffsetDateTime>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Tournament {
    pub id: i64,
    pub name: String,
    pub organizer: Option<i64>,
    pub format: Format,
    /// `registration`, `running`, `finished` or `cancelled`.
    pub state: String,
    pub rule_set: String,
    pub rules: Rules,
    pub best_of: u8,
    pub semifinals_best_of: u8,
    pub finals_best_of: u8,
    pub max_entrants: Option<i32>,
    #[serde(with = "time::serde::timestamp::option")]
    pub registration_ends_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::timestamp::option")]
    pub starts_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::timestamp")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::timestamp::option")]
    pub started_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::timestamp::option")]
    pub ended_at: Option<OffsetDateTime>,
    /// Since when the game doesn't show it (a draft, or hidden by an admin);
    /// none: listed.
    #[serde(with = "time::serde::timestamp::option")]
    pub hidden_at: Option<OffsetDateTime>,
    /// When an admin archived it (hidden too); none: not archived.
    #[serde(with = "time::serde::timestamp::option")]
    pub archived_at: Option<OffsetDateTime>,
    /// Entrants in it now (who left a running one included).
    pub entrants: i64,
}

impl Tournament {
    /// The rules of one of its sets: its own number of games.
    pub fn rules_for(&self, games: u8) -> RuleSet {
        let rules = Rules {
            games,
            ..self.rules.clone()
        };
        RuleSet {
            id: 0,
            name: self.rule_set.clone(),
            hash: rules.hash(),
            rules,
            official: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Entrant {
    /// None: their player was deleted since (the entrant stays, for the
    /// seeds and the bracket).
    pub player_id: Option<i64>,
    /// From 0, once the tournament started.
    pub seed: Option<i32>,
    #[serde(with = "time::serde::timestamp")]
    pub joined_at: OffsetDateTime,
    /// They left, or were disqualified.
    pub dropped: bool,
    /// From 1, once it is over.
    pub place: Option<i32>,
}

/// A Discord account an admin entered in a tournament open for entries
/// whose player hasn't come yet: they take their place among the entrants
/// the first time a player with it is seen ([`seat_invited`]).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Invite {
    pub discord_id: String,
    /// What the admin knew them by.
    pub name: String,
    #[serde(with = "time::serde::timestamp")]
    pub invited_at: OffsetDateTime,
}

/// What became of a Discord account an admin entered ([`enter`]).
#[derive(Debug, PartialEq)]
pub enum Entered {
    /// Its player is an entrant now.
    Joined(i64),
    /// Nobody signed in with it yet: they will be one when they do.
    Invited,
    /// It was in already, or waits already.
    Already,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Set {
    pub id: i64,
    /// Its place in the bracket's order.
    pub index: i32,
    /// `winners`, `losers`, `grand_final` or `grand_final_reset`.
    pub side: String,
    pub round: i32,
    pub position: i32,
    pub games: u8,
    /// `pending`, `ready`, `playing`, `finished`, `disputed` or `void`.
    pub state: String,
    pub home: Option<i64>,
    pub away: Option<i64>,
    pub winner: Option<i64>,
    /// `match`, `organizer` or `walkover`.
    pub decided_by: Option<String>,
    pub home_wins: Option<i16>,
    pub away_wins: Option<i16>,
    #[serde(rename = "match")]
    pub match_id: Option<i64>,
    /// Where its next game goes on from: its last game broke off.
    pub resume: Option<Resume>,
}

/// A team of a set's game that broke off, as it was then.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResumeTeam {
    pub player: i64,
    pub captain: String,
    /// Three sidekicks, the game's names.
    pub sidekicks: Vec<String>,
    pub score: i32,
}

/// A set's game that broke off (a disconnect, not a forfeit): the next game
/// goes on from it, on the same sides with the same teams in the same
/// stadium, from its score and its clock.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Resume {
    pub stadium: String,
    /// Seconds on its clock when it broke off.
    pub seconds: i32,
    /// The game's home and away teams.
    pub home: ResumeTeam,
    pub away: ResumeTeam,
}

impl Resume {
    /// The team of `player_id`, and the other.
    pub fn teams_of(&self, player_id: i64) -> (&ResumeTeam, &ResumeTeam) {
        if self.home.player == player_id {
            (&self.home, &self.away)
        } else {
            (&self.away, &self.home)
        }
    }

    /// `player_id`'s view: the stadium and clock, who is at home, and both
    /// teams as `you` and `opponent`.
    pub fn view(&self, player_id: i64) -> serde_json::Value {
        let (you, opponent) = self.teams_of(player_id);
        let team = |team: &ResumeTeam| serde_json::json!({ "captain": team.captain, "sidekicks": team.sidekicks, "score": team.score });
        serde_json::json!({
            "stadium": self.stadium,
            "seconds": self.seconds,
            "home": if self.home.player == player_id { "you" } else { "opponent" },
            "you": team(you),
            "opponent": team(opponent),
        })
    }
}

impl Set {
    pub fn has(&self, player_id: i64) -> bool {
        self.home == Some(player_id) || self.away == Some(player_id)
    }

    /// Who plays at home (the game's home side) in the set's next game, by
    /// the players' seeds (`seed_of`, from 0 the best): the lower seed in the
    /// first, then each in turn. None until both are known.
    pub fn game_home(&self, seed_of: impl Fn(i64) -> Option<i32>) -> Option<i64> {
        next_home(
            self.resume.as_ref(),
            self.home.zip(self.away),
            seed_of,
            self.home_wins.unwrap_or(0) + self.away_wins.unwrap_or(0),
        )
    }
}

/// Who plays at home in a set's next game: a game that goes on (`resume`)
/// keeps its sides, else [`game_home`] of its `players`. None until both
/// are known.
fn next_home(
    resume: Option<&Resume>,
    players: Option<(i64, i64)>,
    seed_of: impl Fn(i64) -> Option<i32>,
    played: i16,
) -> Option<i64> {
    match resume {
        Some(resume) => Some(resume.home.player),
        None => players.map(|players| game_home(players, seed_of, played)),
    }
}

/// Of `players` (a set's home and away places), who plays at home in the
/// game after `played` games won: the one with the worse seed (the higher
/// number; the away place without seeds) in the first, then each in turn.
pub fn game_home(players: (i64, i64), seed_of: impl Fn(i64) -> Option<i32>, played: i16) -> i64 {
    let (home, away) = players;
    let worse_is_home = match (seed_of(home), seed_of(away)) {
        (Some(home), Some(away)) => home > away,
        _ => false,
    };
    let (worse, better) = if worse_is_home {
        (home, away)
    } else {
        (away, home)
    };
    if played % 2 == 0 { worse } else { better }
}

/// How the entrants get their seeds when the tournament starts.
pub enum Seeding {
    /// In the order they joined.
    Joined,
    /// At random.
    Shuffled,
    /// In this order of players: all the entrants, each once.
    Given(Vec<i64>),
}

/// Why a request about a tournament is refused.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    NotFound,
    /// The tournament, or the set, is in another state, named.
    State(String),
    /// It has as many entrants as it takes.
    Full,
    /// Its entries closed (`registration_ends_at`).
    Closed,
    /// Its sets aren't played before `starts_at`.
    NotYet,
    /// The player is in it already.
    Joined,
    /// The player isn't in it, or not in that set.
    NotIn,
    /// It needs at least two entrants.
    TooFew,
    /// A seeding that doesn't name each entrant once.
    BadSeeding,
    /// A set whose result the sets after it already build on.
    Settled,
    /// The player or the opponent has a match to play already.
    Busy,
    /// A draft: published first (docs/tournaments.md, "Drafts, hiding and
    /// the archive").
    Draft,
    /// Fewer places than it has entrants (and invites) already: that many.
    Entered(i64),
    /// The game shows it while it takes entries: unpublished first.
    Published,
    /// Archived: unarchived first.
    Archived,
}

/// A tournament open for entries, which the game lists at once: for tests
/// and samples (admins make drafts).
#[cfg(test)]
pub async fn create(pool: &PgPool, new: &NewTournament) -> Result<i64, sqlx::Error> {
    insert(pool, new, false).await
}

/// A draft: open for entries but hidden from the game until it is published
/// ([`hide`] with `false`).
pub async fn create_draft(pool: &PgPool, new: &NewTournament) -> Result<i64, sqlx::Error> {
    insert(pool, new, true).await
}

async fn insert(pool: &PgPool, new: &NewTournament, draft: bool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar!(
        "INSERT INTO tournaments (name, organizer, format, rule_set, rules, best_of,
                                  semifinals_best_of, finals_best_of, max_entrants,
                                  registration_ends_at, starts_at, hidden_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, CASE WHEN $12 THEN now() END)
         RETURNING tournament_id",
        new.name,
        new.organizer,
        new.format.name(),
        new.rule_set.name,
        new.rule_set.rules.to_json(),
        i16::from(new.best_of),
        i16::from(new.semifinals_best_of),
        i16::from(new.finals_best_of),
        new.max_entrants,
        new.registration_ends_at,
        new.starts_at,
        draft,
    )
    .fetch_one(pool)
    .await
}

/// A tournament's settings as an admin changes them before it starts; no
/// rule set keeps the rules it has.
pub struct Settings {
    pub name: String,
    pub format: Format,
    pub rule_set: Option<RuleSet>,
    pub best_of: u8,
    pub semifinals_best_of: u8,
    pub finals_best_of: u8,
    pub max_entrants: Option<i32>,
    pub registration_ends_at: Option<OffsetDateTime>,
    pub starts_at: Option<OffsetDateTime>,
}

/// Changes the settings of a tournament still taking entries (a draft or
/// published). Its entrants stay; fewer places than it has are refused.
pub async fn update(
    pool: &PgPool,
    id: i64,
    settings: &Settings,
) -> Result<Result<(), Refusal>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let Some((state, ..)) = lock(&mut transaction, id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if state != "registration" {
        return Ok(Err(Refusal::State(state)));
    }
    if visibility(&mut transaction, id).await?.archived {
        return Ok(Err(Refusal::Archived));
    }
    let taken = sqlx::query_scalar!(
        r#"SELECT (SELECT count(*) FROM tournament_entrants WHERE tournament_id = $1)
                + (SELECT count(*) FROM tournament_invites WHERE tournament_id = $1) AS "taken!""#,
        id,
    )
    .fetch_one(&mut *transaction)
    .await?;
    if settings
        .max_entrants
        .is_some_and(|max| i64::from(max) < taken)
    {
        return Ok(Err(Refusal::Entered(taken)));
    }
    sqlx::query!(
        "UPDATE tournaments
         SET name = $2, format = $3, rule_set = coalesce($4, rule_set),
             rules = coalesce($5, rules), best_of = $6, semifinals_best_of = $7,
             finals_best_of = $8, max_entrants = $9, registration_ends_at = $10,
             starts_at = $11
         WHERE tournament_id = $1",
        id,
        settings.name,
        settings.format.name(),
        settings.rule_set.as_ref().map(|set| set.name.as_str()),
        settings.rule_set.as_ref().map(|set| set.rules.to_json()),
        i16::from(settings.best_of),
        i16::from(settings.semifinals_best_of),
        i16::from(settings.finals_best_of),
        settings.max_entrants,
        settings.registration_ends_at,
        settings.starts_at,
    )
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(Ok(()))
}

struct TournamentRow {
    tournament_id: i64,
    name: String,
    organizer: Option<i64>,
    format: String,
    state: String,
    rule_set: String,
    rules: String,
    best_of: i16,
    semifinals_best_of: i16,
    finals_best_of: i16,
    max_entrants: Option<i32>,
    registration_ends_at: Option<OffsetDateTime>,
    starts_at: Option<OffsetDateTime>,
    created_at: OffsetDateTime,
    started_at: Option<OffsetDateTime>,
    ended_at: Option<OffsetDateTime>,
    hidden_at: Option<OffsetDateTime>,
    archived_at: Option<OffsetDateTime>,
    entrants: i64,
}

fn tournament(row: TournamentRow) -> Option<Tournament> {
    let format = Format::parse(&row.format)?;
    let rules = match Rules::from_json(&row.rules) {
        Ok(rules) => rules,
        Err(error) => {
            tracing::warn!(target: "profiles", tournament_id = row.tournament_id, %error, "tournament rules not understood");
            return None;
        }
    };
    Some(Tournament {
        id: row.tournament_id,
        name: row.name,
        organizer: row.organizer,
        format,
        state: row.state,
        rule_set: row.rule_set,
        rules,
        best_of: row.best_of as u8,
        semifinals_best_of: row.semifinals_best_of as u8,
        finals_best_of: row.finals_best_of as u8,
        max_entrants: row.max_entrants,
        registration_ends_at: row.registration_ends_at,
        starts_at: row.starts_at,
        created_at: row.created_at,
        started_at: row.started_at,
        ended_at: row.ended_at,
        hidden_at: row.hidden_at,
        archived_at: row.archived_at,
        entrants: row.entrants,
    })
}

pub async fn get(pool: &PgPool, id: i64) -> Result<Option<Tournament>, sqlx::Error> {
    let row = sqlx::query_as!(
        TournamentRow,
        r#"SELECT tournament_id, name, organizer, format, state, rule_set, rules, best_of,
                  semifinals_best_of, finals_best_of, max_entrants, registration_ends_at, starts_at,
                  created_at, started_at, ended_at, hidden_at, archived_at,
                  (SELECT count(*) FROM tournament_entrants e
                   WHERE e.tournament_id = t.tournament_id) AS "entrants!"
           FROM tournaments t WHERE tournament_id = $1"#,
        id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(tournament))
}

/// The tournaments open for entries or running, the newest first, then the
/// last few that ended; none an admin hid.
pub async fn list(pool: &PgPool) -> Result<Vec<Tournament>, sqlx::Error> {
    let rows = sqlx::query_as!(
        TournamentRow,
        r#"SELECT tournament_id, name, organizer, format, state, rule_set, rules, best_of,
                  semifinals_best_of, finals_best_of, max_entrants, registration_ends_at, starts_at,
                  created_at, started_at, ended_at, hidden_at, archived_at,
                  (SELECT count(*) FROM tournament_entrants e
                   WHERE e.tournament_id = t.tournament_id) AS "entrants!"
           FROM tournaments t
           WHERE hidden_at IS NULL
             AND (state IN ('registration', 'running')
                  OR tournament_id IN (
                      SELECT tournament_id FROM tournaments
                      WHERE state IN ('finished', 'cancelled') AND hidden_at IS NULL
                      ORDER BY coalesce(ended_at, created_at) DESC LIMIT $1))
           ORDER BY state IN ('registration', 'running') DESC,
                    coalesce(ended_at, created_at) DESC"#,
        FINISHED_LISTED,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().filter_map(tournament).collect())
}

/// Every tournament, drafts and hidden ones too, the newest first.
pub async fn all(pool: &PgPool) -> Result<Vec<Tournament>, sqlx::Error> {
    let rows = sqlx::query_as!(
        TournamentRow,
        r#"SELECT tournament_id, name, organizer, format, state, rule_set, rules, best_of,
                  semifinals_best_of, finals_best_of, max_entrants, registration_ends_at, starts_at,
                  created_at, started_at, ended_at, hidden_at, archived_at,
                  (SELECT count(*) FROM tournament_entrants e
                   WHERE e.tournament_id = t.tournament_id) AS "entrants!"
           FROM tournaments t
           ORDER BY tournament_id DESC"#,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().filter_map(tournament).collect())
}

/// Hides a tournament from the game (its list and its page), or shows it
/// (publishes a draft). One still taking entries becomes a draft again, one
/// that is over is put away; a running one stays, as its players play it.
pub async fn hide(
    pool: &PgPool,
    id: i64,
    hidden: bool,
) -> Result<Result<(), Refusal>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let Some((state, _, _)) = lock(&mut transaction, id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if hidden && state == "running" {
        return Ok(Err(Refusal::State(state)));
    }
    if !hidden && visibility(&mut transaction, id).await?.archived {
        return Ok(Err(Refusal::Archived));
    }
    sqlx::query!(
        "UPDATE tournaments
         SET hidden_at = CASE WHEN $2 THEN coalesce(hidden_at, now()) END
         WHERE tournament_id = $1",
        id,
        hidden,
    )
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(Ok(()))
}

/// The player in first place of each of `ids` that has one (finished).
pub async fn winners(pool: &PgPool, ids: &[i64]) -> Result<HashMap<i64, i64>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT tournament_id, player_id AS "player_id!" FROM tournament_entrants
           WHERE tournament_id = ANY($1) AND place = 1 AND player_id IS NOT NULL"#,
        ids,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.tournament_id, row.player_id))
        .collect())
}

/// Its entrants: by seed once it started, else in the order they joined.
pub async fn entrants(pool: &PgPool, id: i64) -> Result<Vec<Entrant>, sqlx::Error> {
    let rows = sqlx::query!(
        "SELECT player_id, seed, joined_at, dropped_at, place FROM tournament_entrants
         WHERE tournament_id = $1 ORDER BY seed NULLS LAST, joined_at, player_id",
        id,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| Entrant {
            player_id: row.player_id,
            seed: row.seed,
            joined_at: row.joined_at,
            dropped: row.dropped_at.is_some(),
            place: row.place,
        })
        .collect())
}

/// Its sets in the bracket's order; none before it started.
pub async fn sets(pool: &PgPool, id: i64) -> Result<Vec<Set>, sqlx::Error> {
    let rows = sqlx::query!(
        "SELECT tournament_set_id, index, side, round, position, games, state, home, away,
                winner, decided_by, home_wins, away_wins, match_id, resume
         FROM tournament_sets WHERE tournament_id = $1 ORDER BY index",
        id,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| Set {
            id: row.tournament_set_id,
            index: row.index,
            side: row.side,
            round: row.round,
            position: row.position,
            games: row.games as u8,
            state: row.state,
            home: row.home,
            away: row.away,
            winner: row.winner,
            decided_by: row.decided_by,
            home_wins: row.home_wins,
            away_wins: row.away_wins,
            match_id: row.match_id,
            resume: row
                .resume
                .and_then(|resume| serde_json::from_value(resume).ok()),
        })
        .collect())
}

/// Where each set's two players come from, by the bracket, in the sets'
/// order: `{"seed": n}` (from 0; a bye past the entrants), or `{"winner":
/// <set id>}` / `{"loser": …}`. Empty when the sets don't follow the plan
/// for `entrants` (the seeded ones).
pub fn sources(tournament: &Tournament, entrants: usize, sets: &[Set]) -> Vec<serde_json::Value> {
    use serde_json::json;
    if sets.is_empty() || !(2..=bracket::MAX_ENTRANTS).contains(&entrants) {
        return Vec::new();
    }
    let plan = bracket::plan(tournament.format, entrants);
    if plan.len() != sets.len() {
        return Vec::new();
    }
    let id = |index: usize| sets[index].id;
    plan.iter()
        .map(|set| {
            serde_json::Value::Array(
                set.from
                    .iter()
                    .map(|from| match *from {
                        bracket::From::Seed(seed) => json!({ "seed": seed }),
                        bracket::From::Winner(at) => json!({ "winner": id(at) }),
                        bracket::From::Loser(at) => json!({ "loser": id(at) }),
                    })
                    .collect(),
            )
        })
        .collect()
}

/// A game a set played, as its players reported it: each team's captain
/// and goals, home and away as the set has them, and what the game's results
/// screen showed of each team besides the goals.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PlayedGame {
    pub home_captain: String,
    pub away_captain: String,
    pub home_score: i32,
    pub away_score: i32,
    pub stadium: Option<String>,
    /// It broke off (or was forfeited) at this score.
    pub interrupted: bool,
    /// Each team's stats; none when no report of it had them (games before
    /// Recharged sent them).
    pub home_stats: Option<TeamStats>,
    pub away_stats: Option<TeamStats>,
}

/// The games each set of the tournament played, by set, in their order:
/// one from each finished match of the set between its players now, as its
/// home player reported it (else its away player); a game's stats from the
/// other report when that one has none for it.
pub async fn played_games(
    pool: &PgPool,
    id: i64,
) -> Result<HashMap<i64, Vec<PlayedGame>>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT s.tournament_set_id, m.match_id, s.home, r.player_id, r.games
           FROM tournament_sets s
           JOIN matches m ON m.tournament_set_id = s.tournament_set_id AND m.state = 'finished'
           JOIN match_reports r ON r.match_id = m.match_id
           WHERE s.tournament_id = $1
             AND m.home IN (s.home, s.away) AND m.away IN (s.home, s.away)
           ORDER BY s.tournament_set_id, m.match_id, (r.player_id = s.home) DESC"#,
        id,
    )
    .fetch_all(pool)
    .await?;
    let mut played: HashMap<i64, Vec<PlayedGame>> = Default::default();
    let mut rows = rows.into_iter().peekable();
    while let Some(first) = rows.next() {
        let set_id = first.tournament_set_id;
        let mut reports = vec![first];
        while let Some(next) = rows.next_if(|next| next.match_id == reports[0].match_id) {
            reports.push(next);
        }
        // Each report's games, home and away as the set has them.
        let reports: Vec<Vec<PlayedGame>> = reports
            .iter()
            .filter_map(|report| match serde_json::from_str(&report.games) {
                Ok(serde_json::Value::Array(games)) if !games.is_empty() => Some(
                    games
                        .iter()
                        .map(|game| as_played(game, report.home == Some(report.player_id)))
                        .collect(),
                ),
                _ => None,
            })
            .collect();
        let Some((games, others)) = reports.split_first() else {
            continue;
        };
        for (index, game) in games.iter().enumerate() {
            let mut game = game.clone();
            if game.home_stats.is_none() {
                // The other report of the same game.
                let same = |other: &&PlayedGame| {
                    (
                        &other.home_captain,
                        &other.away_captain,
                        other.home_score,
                        other.away_score,
                    ) == (
                        &game.home_captain,
                        &game.away_captain,
                        game.home_score,
                        game.away_score,
                    )
                };
                if let Some(other) = others
                    .iter()
                    .filter_map(|other| other.get(index))
                    .find(|other| same(other) && other.home_stats.is_some())
                {
                    (game.home_stats, game.away_stats) = (other.home_stats, other.away_stats);
                }
            }
            played.entry(set_id).or_default().push(game);
        }
    }
    Ok(played)
}

/// A reported game (a [`matches::Game`] as stored) as the set has it: its
/// player's side home or not.
fn as_played(game: &serde_json::Value, home: bool) -> PlayedGame {
    let text = |key: &str| game[key].as_str().unwrap_or_default().to_owned();
    let score = |key: &str| game[key].as_i64().unwrap_or(0) as i32;
    let stats = |key: &str| serde_json::from_value::<TeamStats>(game[key].clone()).ok();
    // Home first: the player's side, or the opponent's.
    fn sides<T>(home: bool, mine: T, theirs: T) -> (T, T) {
        if home { (mine, theirs) } else { (theirs, mine) }
    }
    let (home_captain, away_captain) = sides(home, text("my_captain"), text("opponent_captain"));
    let (home_score, away_score) = sides(home, score("my_score"), score("opponent_score"));
    // Both teams' or none.
    let (home_stats, away_stats) = match sides(home, stats("my_stats"), stats("opponent_stats")) {
        (Some(home), Some(away)) => (Some(home), Some(away)),
        _ => (None, None),
    };
    PlayedGame {
        home_captain,
        away_captain,
        home_score,
        away_score,
        stadium: game["stadium"].as_str().map(str::to_owned),
        interrupted: game["interrupted"].as_bool().unwrap_or(false),
        home_stats,
        away_stats,
    }
}

/// What a match's view says of the tournament set it plays
/// (docs/profiles.md, "Matches"): `{id, name, set, side, round, games,
/// home_wins, away_wins}`: the set's best of and its games won so far.
pub async fn set_context(
    pool: &PgPool,
    set_id: i64,
    player_id: i64,
) -> Result<Option<serde_json::Value>, sqlx::Error> {
    let row = sqlx::query!(
        "SELECT t.tournament_id, t.name, s.side, s.round, s.games, s.state, s.home, s.away,
                s.winner, s.home_wins, s.away_wins,
                (SELECT seed FROM tournament_entrants e
                 WHERE e.tournament_id = s.tournament_id AND e.player_id = s.home) AS home_seed,
                (SELECT seed FROM tournament_entrants e
                 WHERE e.tournament_id = s.tournament_id AND e.player_id = s.away) AS away_seed,
                s.resume
         FROM tournament_sets s
         JOIN tournaments t USING (tournament_id) WHERE s.tournament_set_id = $1",
        set_id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| {
        let (home_wins, away_wins) = (row.home_wins.unwrap_or(0), row.away_wins.unwrap_or(0));
        let away = row.away == Some(player_id);
        let winner = match (row.state.as_str(), row.winner) {
            ("finished", Some(winner)) if winner == player_id => Some("you"),
            ("finished", Some(_)) => Some("opponent"),
            _ => None,
        };
        let seeds = (row.home_seed, row.away_seed);
        let resume: Option<Resume> = row
            .resume
            .and_then(|resume| serde_json::from_value(resume).ok());
        let game_home = next_home(
            resume.as_ref(),
            row.home.zip(row.away),
            |player| {
                if Some(player) == row.home {
                    seeds.0
                } else {
                    seeds.1
                }
            },
            home_wins + away_wins,
        );
        serde_json::json!({
            "id": row.tournament_id,
            "name": row.name,
            "set": set_id,
            "side": row.side,
            "round": row.round,
            "games": row.games,
            "home_wins": home_wins,
            "away_wins": away_wins,
            "won": if away { away_wins } else { home_wins },
            "lost": if away { home_wins } else { away_wins },
            "state": row.state,
            "winner": winner,
            "home": game_home.map(|home| if home == player_id { "you" } else { "opponent" }),
            "resume": resume.map(|resume| resume.view(player_id)),
        })
    }))
}

/// The tournament's row, locked for the rest of the transaction: its
/// changes happen one at a time.
async fn lock(
    transaction: &mut Transaction<'_, Postgres>,
    id: i64,
) -> Result<Option<(String, Format, Option<i32>)>, sqlx::Error> {
    let row = sqlx::query!(
        "SELECT state, format, max_entrants FROM tournaments WHERE tournament_id = $1 FOR UPDATE",
        id,
    )
    .fetch_optional(&mut **transaction)
    .await?;
    Ok(row.and_then(|row| Some((row.state, Format::parse(&row.format)?, row.max_entrants))))
}

/// Whether a (locked) tournament is hidden from the game (a draft, hidden,
/// or archived) and whether it is archived.
struct Visibility {
    hidden: bool,
    archived: bool,
}

async fn visibility(
    transaction: &mut Transaction<'_, Postgres>,
    id: i64,
) -> Result<Visibility, sqlx::Error> {
    let row = sqlx::query!(
        r#"SELECT hidden_at IS NOT NULL AS "hidden!", archived_at IS NOT NULL AS "archived!"
           FROM tournaments WHERE tournament_id = $1"#,
        id,
    )
    .fetch_one(&mut **transaction)
    .await?;
    Ok(Visibility {
        hidden: row.hidden,
        archived: row.archived,
    })
}

async fn is_hidden(
    transaction: &mut Transaction<'_, Postgres>,
    id: i64,
) -> Result<bool, sqlx::Error> {
    Ok(visibility(transaction, id).await?.hidden)
}

/// Archives a tournament (docs/tournaments.md, "Drafts, hiding and the
/// archive"): a draft or one that is over, kept as a record and hidden from
/// the game; or unarchives it, still hidden, back among the drafts or the
/// ended ones. One the game shows while it takes entries is unpublished
/// first; a running one is not archived.
pub async fn archive(
    pool: &PgPool,
    id: i64,
    archived: bool,
) -> Result<Result<(), Refusal>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let Some((state, ..)) = lock(&mut transaction, id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if archived {
        if state == "running" {
            return Ok(Err(Refusal::State(state)));
        }
        if state == "registration" && !is_hidden(&mut transaction, id).await? {
            return Ok(Err(Refusal::Published));
        }
    }
    sqlx::query!(
        "UPDATE tournaments
         SET archived_at = CASE WHEN $2 THEN coalesce(archived_at, now()) END,
             hidden_at = CASE WHEN $2 THEN coalesce(hidden_at, now()) ELSE hidden_at END
         WHERE tournament_id = $1",
        id,
        archived,
    )
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(Ok(()))
}

/// `player_id` joins a tournament open for entries.
pub async fn join(
    pool: &PgPool,
    id: i64,
    player_id: i64,
) -> Result<Result<(), Refusal>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let Some((state, _, max)) = lock(&mut transaction, id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    // A draft isn't there for players yet.
    if is_hidden(&mut transaction, id).await? {
        return Ok(Err(Refusal::NotFound));
    }
    if state != "registration" {
        return Ok(Err(Refusal::State(state)));
    }
    seat(&mut transaction, id).await?;
    let closed = sqlx::query_scalar!(
        r#"SELECT coalesce(registration_ends_at <= now(), false) AS "closed!"
           FROM tournaments WHERE tournament_id = $1"#,
        id,
    )
    .fetch_one(&mut *transaction)
    .await?;
    if closed {
        return Ok(Err(Refusal::Closed));
    }
    if full(&mut transaction, id, max).await? {
        return Ok(Err(Refusal::Full));
    }
    let joined = sqlx::query!(
        "INSERT INTO tournament_entrants (tournament_id, player_id) VALUES ($1, $2)
         ON CONFLICT DO NOTHING",
        id,
        player_id,
    )
    .execute(&mut *transaction)
    .await?
    .rows_affected();
    if joined == 0 {
        return Ok(Err(Refusal::Joined));
    }
    transaction.commit().await?;
    Ok(Ok(()))
}

/// Whether a tournament takes no more entrants: its entrants and the
/// Discord accounts waiting for their place fill it.
async fn full(
    transaction: &mut Transaction<'_, Postgres>,
    id: i64,
    max: Option<i32>,
) -> Result<bool, sqlx::Error> {
    let taken = sqlx::query_scalar!(
        r#"SELECT (SELECT count(*) FROM tournament_entrants WHERE tournament_id = $1)
                + (SELECT count(*) FROM tournament_invites WHERE tournament_id = $1) AS "taken!""#,
        id,
    )
    .fetch_one(&mut **transaction)
    .await?;
    Ok(taken >= max.map_or(bracket::MAX_ENTRANTS as i64, i64::from))
}

/// An admin enters the Discord account `discord_id` (known to them as
/// `name`) in a tournament open for entries, even after its entries closed:
/// its player joins, or takes their place the first time they are seen.
pub async fn enter(
    pool: &PgPool,
    id: i64,
    discord_id: &str,
    name: &str,
) -> Result<Result<Entered, Refusal>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let Some((state, _, max)) = lock(&mut transaction, id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if state != "registration" {
        return Ok(Err(Refusal::State(state)));
    }
    if visibility(&mut transaction, id).await?.archived {
        return Ok(Err(Refusal::Archived));
    }
    let player_id = sqlx::query_scalar!(
        "SELECT player_id FROM player_identities WHERE provider = 'discord' AND external_id = $1",
        discord_id,
    )
    .fetch_optional(&mut *transaction)
    .await?;
    let already = match player_id {
        Some(player_id) => {
            sqlx::query_scalar!(
                r#"SELECT EXISTS (SELECT 1 FROM tournament_entrants
                                  WHERE tournament_id = $1 AND player_id = $2) AS "in!""#,
                id,
                player_id,
            )
            .fetch_one(&mut *transaction)
            .await?
        }
        None => {
            sqlx::query_scalar!(
                r#"SELECT EXISTS (SELECT 1 FROM tournament_invites
                                  WHERE tournament_id = $1 AND discord_id = $2) AS "in!""#,
                id,
                discord_id,
            )
            .fetch_one(&mut *transaction)
            .await?
        }
    };
    if already {
        return Ok(Ok(Entered::Already));
    }
    if full(&mut transaction, id, max).await? {
        return Ok(Err(Refusal::Full));
    }
    let entered = match player_id {
        Some(player_id) => {
            sqlx::query!(
                "INSERT INTO tournament_entrants (tournament_id, player_id) VALUES ($1, $2)",
                id,
                player_id,
            )
            .execute(&mut *transaction)
            .await?;
            Entered::Joined(player_id)
        }
        None => {
            sqlx::query!(
                "INSERT INTO tournament_invites (tournament_id, discord_id, name) VALUES ($1, $2, $3)",
                id,
                discord_id,
                name,
            )
            .execute(&mut *transaction)
            .await?;
            Entered::Invited
        }
    };
    transaction.commit().await?;
    Ok(Ok(entered))
}

/// The Discord accounts waiting for their place in a tournament, in the
/// order they were entered.
pub async fn invites(pool: &PgPool, id: i64) -> Result<Vec<Invite>, sqlx::Error> {
    sqlx::query_as!(
        Invite,
        "SELECT discord_id, name, invited_at FROM tournament_invites
         WHERE tournament_id = $1 ORDER BY invited_at, discord_id",
        id,
    )
    .fetch_all(pool)
    .await
}

/// An admin takes back a Discord account still waiting for its place.
pub async fn uninvite(
    pool: &PgPool,
    id: i64,
    discord_id: &str,
) -> Result<Result<(), Refusal>, sqlx::Error> {
    let gone = sqlx::query!(
        "DELETE FROM tournament_invites WHERE tournament_id = $1 AND discord_id = $2",
        id,
        discord_id,
    )
    .execute(pool)
    .await?
    .rows_affected();
    Ok(if gone == 0 {
        Err(Refusal::NotIn)
    } else {
        Ok(())
    })
}

/// The Discord accounts entered by an admin whose player is here now take
/// their places, in the tournaments still open for entries.
pub async fn seat_invited(pool: &PgPool) -> Result<(), sqlx::Error> {
    let waiting = sqlx::query_scalar!(
        "SELECT DISTINCT i.tournament_id FROM tournament_invites i
         JOIN player_identities p ON p.provider = 'discord' AND p.external_id = i.discord_id",
    )
    .fetch_all(pool)
    .await?;
    for id in waiting {
        let mut transaction = pool.begin().await?;
        if let Some((state, _, _)) = lock(&mut transaction, id).await?
            && state == "registration"
        {
            seat(&mut transaction, id).await?;
        }
        transaction.commit().await?;
    }
    Ok(())
}

/// [`seat_invited`] for one tournament, locked and open for entries: each
/// joins when they were entered.
async fn seat(transaction: &mut Transaction<'_, Postgres>, id: i64) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "WITH seated AS (
             DELETE FROM tournament_invites i USING player_identities p
             WHERE i.tournament_id = $1 AND p.provider = 'discord' AND p.external_id = i.discord_id
             RETURNING p.player_id, i.invited_at)
         INSERT INTO tournament_entrants (tournament_id, player_id, joined_at)
         SELECT $1, player_id, invited_at FROM seated
         ON CONFLICT DO NOTHING",
        id,
    )
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

/// Whether `player_id` is in a tournament open for entries or running (and
/// hasn't left it): the admin deletes no such player, the seeds and sets of
/// it count on them.
pub async fn still_in_one(
    executor: impl sqlx::PgExecutor<'_>,
    player_id: i64,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM tournament_entrants e JOIN tournaments t USING (tournament_id)
                          WHERE e.player_id = $1 AND e.dropped_at IS NULL
                            AND t.state IN ('registration', 'running')) AS "in!""#,
        player_id,
    )
    .fetch_one(executor)
    .await
}

/// `player_id` leaves: before the start they are no longer in it; once it
/// runs they lose their open sets and go no further (as when the organizer
/// disqualifies them). The matches called off by it.
pub async fn leave(
    pool: &PgPool,
    id: i64,
    player_id: i64,
) -> Result<Result<Vec<i64>, Refusal>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let Some((state, format, _)) = lock(&mut transaction, id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    let gone = match state.as_str() {
        "registration" => sqlx::query!(
            "DELETE FROM tournament_entrants WHERE tournament_id = $1 AND player_id = $2",
            id,
            player_id,
        )
        .execute(&mut *transaction)
        .await?
        .rows_affected(),
        "running" => sqlx::query!(
            "UPDATE tournament_entrants SET dropped_at = now()
             WHERE tournament_id = $1 AND player_id = $2 AND dropped_at IS NULL",
            id,
            player_id,
        )
        .execute(&mut *transaction)
        .await?
        .rows_affected(),
        _ => return Ok(Err(Refusal::State(state))),
    };
    if gone == 0 {
        return Ok(Err(Refusal::NotIn));
    }
    let called_off = if state == "running" {
        refresh(&mut transaction, id, format).await?
    } else {
        Vec::new()
    };
    transaction.commit().await?;
    Ok(Ok(called_off))
}

/// Starts a tournament open for entries: the entrants get their seeds and
/// the bracket its sets.
pub async fn start(
    pool: &PgPool,
    id: i64,
    seeding: Seeding,
) -> Result<Result<(), Refusal>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let Some((state, format, _)) = lock(&mut transaction, id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if state != "registration" {
        return Ok(Err(Refusal::State(state)));
    }
    if is_hidden(&mut transaction, id).await? {
        return Ok(Err(Refusal::Draft));
    }
    // Whoever is here by now plays; who never came doesn't.
    seat(&mut transaction, id).await?;
    sqlx::query!(
        "DELETE FROM tournament_invites WHERE tournament_id = $1",
        id
    )
    .execute(&mut *transaction)
    .await?;
    let mut players = sqlx::query_scalar!(
        r#"SELECT player_id AS "player_id!" FROM tournament_entrants
           WHERE tournament_id = $1 AND player_id IS NOT NULL
           ORDER BY joined_at, player_id"#,
        id,
    )
    .fetch_all(&mut *transaction)
    .await?;
    if players.len() < 2 {
        return Ok(Err(Refusal::TooFew));
    }
    match seeding {
        Seeding::Joined => {}
        Seeding::Shuffled => players.shuffle(&mut rand::rng()),
        Seeding::Given(order) => {
            // The entrants' players are each in it once: the same sorted
            // lists name each of them once.
            let mut sorted = order.clone();
            sorted.sort_unstable();
            let mut entrants = players.clone();
            entrants.sort_unstable();
            if sorted != entrants {
                return Ok(Err(Refusal::BadSeeding));
            }
            players = order;
        }
    }
    for (seed, player_id) in players.iter().enumerate() {
        sqlx::query!(
            "UPDATE tournament_entrants SET seed = $3 WHERE tournament_id = $1 AND player_id = $2",
            id,
            player_id,
            seed as i32,
        )
        .execute(&mut *transaction)
        .await?;
    }
    let row = sqlx::query!(
        "UPDATE tournaments SET state = 'running', started_at = now() WHERE tournament_id = $1
         RETURNING best_of, semifinals_best_of, finals_best_of",
        id,
    )
    .fetch_one(&mut *transaction)
    .await?;
    for (index, set) in bracket::plan(format, players.len()).iter().enumerate() {
        let games = if set.finals {
            row.finals_best_of
        } else if set.semifinals {
            row.semifinals_best_of
        } else {
            row.best_of
        };
        sqlx::query!(
            "INSERT INTO tournament_sets (tournament_id, index, side, round, position, games)
             VALUES ($1, $2, $3, $4, $5, $6)",
            id,
            index as i32,
            set.side.name(),
            set.round as i32,
            set.position as i32,
            games,
        )
        .execute(&mut *transaction)
        .await?;
    }
    refresh(&mut transaction, id, format).await?;
    transaction.commit().await?;
    Ok(Ok(()))
}

/// Calls a tournament off, before or while it runs: its sets not played yet
/// are played by nobody. The matches called off by it.
pub async fn cancel(pool: &PgPool, id: i64) -> Result<Result<Vec<i64>, Refusal>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let Some((state, ..)) = lock(&mut transaction, id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if !matches!(state.as_str(), "registration" | "running") {
        return Ok(Err(Refusal::State(state)));
    }
    sqlx::query!(
        "UPDATE tournaments SET state = 'cancelled', ended_at = now() WHERE tournament_id = $1",
        id,
    )
    .execute(&mut *transaction)
    .await?;
    let called_off = sqlx::query_scalar!(
        "UPDATE matches SET state = 'cancelled', updated_at = now()
         WHERE state IN ('challenged', 'accepted') AND tournament_set_id IN (
             SELECT tournament_set_id FROM tournament_sets WHERE tournament_id = $1)
         RETURNING match_id",
        id,
    )
    .fetch_all(&mut *transaction)
    .await?;
    sqlx::query!(
        "UPDATE tournament_sets SET state = 'void', updated_at = now()
         WHERE tournament_id = $1 AND state IN ('pending', 'ready', 'playing', 'disputed')",
        id,
    )
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(Ok(called_off))
}

/// The organizer decides set `set_id`: `winner` wins it, or with none it is
/// played again (a disputed set, say). Only a set whose result nothing
/// builds on yet. The matches called off by it.
pub async fn decide(
    pool: &PgPool,
    id: i64,
    set_id: i64,
    winner: Option<i64>,
) -> Result<Result<Vec<i64>, Refusal>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let Some((state, format, _)) = lock(&mut transaction, id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if state != "running" {
        return Ok(Err(Refusal::State(state)));
    }
    let Some(set) = sqlx::query!(
        "SELECT state, home, away, decided_by, match_id FROM tournament_sets
         WHERE tournament_id = $1 AND tournament_set_id = $2",
        id,
        set_id,
    )
    .fetch_optional(&mut *transaction)
    .await?
    else {
        return Ok(Err(Refusal::NotFound));
    };
    let decidable = matches!(set.state.as_str(), "ready" | "playing" | "disputed")
        || set.state == "finished" && set.decided_by.as_deref() != Some("walkover");
    if !decidable {
        return Ok(Err(Refusal::State(set.state)));
    }
    if set.state == "finished" && settled_after(&mut transaction, id, set_id).await? {
        return Ok(Err(Refusal::Settled));
    }
    let result = match winner {
        None => None,
        Some(player) if Some(player) == set.home => Some(0i16),
        Some(player) if Some(player) == set.away => Some(1),
        Some(_) => return Ok(Err(Refusal::NotIn)),
    };
    let mut called_off = Vec::new();
    if let Some(match_id) = set.match_id {
        called_off.extend(call_off(&mut transaction, match_id).await?);
    }
    sqlx::query!(
        "UPDATE tournament_sets SET result = $2, state = 'ready',
                decided_by = CASE WHEN $2::smallint IS NULL THEN NULL ELSE 'organizer' END,
                home_wins = NULL, away_wins = NULL, resume = NULL, updated_at = now(),
                recorded_at = NULL
         WHERE tournament_set_id = $1",
        set_id,
        result,
    )
    .execute(&mut *transaction)
    .await?;
    forget_unrecorded(&mut transaction, set_id).await?;
    called_off.extend(refresh(&mut transaction, id, format).await?);
    transaction.commit().await?;
    Ok(Ok(called_off))
}

/// Whether a set after `set_id` that takes a player from it has a result
/// already (played, or decided by the organizer).
async fn settled_after(
    transaction: &mut Transaction<'_, Postgres>,
    id: i64,
    set_id: i64,
) -> Result<bool, sqlx::Error> {
    let (format, count) = sqlx::query!(
        "SELECT format, (SELECT count(*) FROM tournament_entrants e
                         WHERE e.tournament_id = t.tournament_id AND seed IS NOT NULL) AS \"count!\"
         FROM tournaments t WHERE tournament_id = $1",
        id,
    )
    .fetch_one(&mut **transaction)
    .await
    .map(|row| (Format::parse(&row.format), row.count as usize))?;
    let Some(format) = format else {
        return Ok(true);
    };
    let index = sqlx::query_scalar!(
        "SELECT index FROM tournament_sets WHERE tournament_set_id = $1",
        set_id,
    )
    .fetch_one(&mut **transaction)
    .await? as usize;
    let results = sqlx::query!(
        "SELECT index, result FROM tournament_sets WHERE tournament_id = $1 ORDER BY index",
        id,
    )
    .fetch_all(&mut **transaction)
    .await?;
    let plan = bracket::plan(format, count);
    Ok(plan.iter().enumerate().any(|(at, set)| {
        set.from.iter().any(|from| {
            matches!(from, bracket::From::Winner(i) | bracket::From::Loser(i) if *i == index)
        }) && results.get(at).is_some_and(|row| row.result.is_some())
    }))
}

/// `player_id` presses (or takes back) READY for their set `set_id`: the
/// first READY makes the set's match, the second makes it go; from there it
/// is played like any other set. The match, or none for a READY taken back
/// before there was one.
pub async fn ready(
    pool: &PgPool,
    id: i64,
    set_id: i64,
    player_id: i64,
    ready: bool,
) -> Result<Result<Option<Match>, Refusal>, sqlx::Error> {
    let Some(tournament) = get(pool, id).await? else {
        return Ok(Err(Refusal::NotFound));
    };
    if tournament.state != "running" {
        return Ok(Err(Refusal::State(tournament.state)));
    }
    if ready
        && tournament
            .starts_at
            .is_some_and(|at| at > OffsetDateTime::now_utc())
    {
        return Ok(Err(Refusal::NotYet));
    }
    let Some(set) = sets(pool, id)
        .await?
        .into_iter()
        .find(|set| set.id == set_id)
    else {
        return Ok(Err(Refusal::NotFound));
    };
    if !set.has(player_id) {
        return Ok(Err(Refusal::NotIn));
    }
    let (Some(home), Some(away)) = (set.home, set.away) else {
        return Ok(Err(Refusal::State(set.state)));
    };
    match set.state.as_str() {
        "playing" => {
            let Some(match_id) = set.match_id else {
                // Its match was deleted (an admin's merge): played again.
                replay_without_match(pool).await?;
                return Box::pin(self::ready(pool, id, set_id, player_id, ready)).await;
            };
            match matches::ready_to_play(pool, match_id, player_id, ready).await? {
                Ok(found) => Ok(Ok(Some(found))),
                Err(matches::Refusal::State(stage)) => Ok(Err(Refusal::State(stage))),
                Err(_) => Ok(Err(Refusal::NotFound)),
            }
        }
        "ready" if !ready => Ok(Ok(None)),
        "ready" => {
            // One game at a time: each is drafted again, but for one that
            // goes on from a game that broke off: its stadium (the game
            // takes its teams, sides, score and clock from the set).
            let mut rules = tournament.rules_for(1);
            if let Some(resume) = &set.resume {
                rules.rules.stadium = resume.stadium.clone();
                rules.hash = rules.rules.hash();
            }
            let made =
                match matches::tournament_set(pool, home, away, &rules, set.id, player_id).await? {
                    Ok(made) => made,
                    Err(matches::Refusal::Busy) => return Ok(Err(Refusal::Busy)),
                    Err(_) => return Ok(Err(Refusal::NotFound)),
                };
            // The other READY may have given the set this match already (it
            // made it, this one went to it); one made otherwise meanwhile
            // stays, this one goes.
            let taken = sqlx::query!(
                "UPDATE tournament_sets SET state = 'playing', match_id = $2, updated_at = now()
                 WHERE tournament_set_id = $1
                   AND (state = 'ready' OR state = 'playing' AND match_id = $2)",
                set.id,
                made.id,
            )
            .execute(pool)
            .await?
            .rows_affected();
            if taken == 0 {
                sqlx::query!(
                    "UPDATE matches SET state = 'cancelled', updated_at = now() WHERE match_id = $1",
                    made.id,
                )
                .execute(pool)
                .await?;
                return Box::pin(self::ready(pool, id, set_id, player_id, ready)).await;
            }
            tracing::info!(target: "profiles", tournament_id = id, set_id, match_id = made.id, player_id, "tournament set's match");
            Ok(Ok(Some(made)))
        }
        _ => Ok(Err(Refusal::State(set.state))),
    }
}

/// Moves on the sets whose match ended: a result counts for the set, a set
/// without one is to be played again, and disagreeing reports (or a draw)
/// wait for the organizer. Called with every sweep of the matches. The
/// matches called off by it (a set that no longer plays).
pub async fn advance(pool: &PgPool) -> Result<Vec<i64>, sqlx::Error> {
    replay_without_match(pool).await?;
    let mut called_off = Vec::new();
    let ended = sqlx::query!(
        "SELECT s.tournament_id, s.tournament_set_id, m.match_id
         FROM tournament_sets s JOIN matches m ON m.match_id = s.match_id
         JOIN tournaments t ON t.tournament_id = s.tournament_id
         WHERE s.state = 'playing' AND t.state = 'running'
           AND m.state NOT IN ('challenged', 'accepted')",
    )
    .fetch_all(pool)
    .await?;
    for row in ended {
        let mut transaction = pool.begin().await?;
        let Some((state, format, _)) = lock(&mut transaction, row.tournament_id).await? else {
            continue;
        };
        let Some(found) = matches::find(&mut *transaction, row.match_id).await? else {
            continue;
        };
        if state != "running" {
            continue;
        }
        // Still playing that match: another sweep may have moved the set on
        // meanwhile, and a READY given it its next match.
        let home = sqlx::query_scalar!(
            "SELECT home FROM tournament_sets
             WHERE tournament_set_id = $1 AND state = 'playing' AND match_id = $2",
            row.tournament_set_id,
            row.match_id,
        )
        .fetch_optional(&mut *transaction)
        .await?;
        let Some(home) = home else {
            continue;
        };
        // A game that broke off (not one given up) is not counted: the set's
        // next game goes on from it, from its own game's report (else it is
        // played again from the start).
        if found.forfeited_by.is_none() && matches::broke_off(&mut *transaction, found.id).await? {
            let resume = resume_of(&mut transaction, &found).await?;
            sqlx::query!(
                "UPDATE tournament_sets SET state = 'ready', resume = $2, updated_at = now()
                 WHERE tournament_set_id = $1",
                row.tournament_set_id,
                resume.as_ref().map(|resume| serde_json::json!(resume)),
            )
            .execute(&mut *transaction)
            .await?;
            tracing::info!(target: "profiles", tournament_id = row.tournament_id, set_id = row.tournament_set_id, match_id = row.match_id, goes_on = resume.is_some(), "tournament set's game broke off");
            called_off.extend(refresh(&mut transaction, row.tournament_id, format).await?);
            transaction.commit().await?;
            continue;
        }
        match (found.state.as_str(), found.winner) {
            ("finished", Some(winner)) => {
                // A match is one game of the set: its winner has one more
                // (a forfeit gives that game up, as a game broken off), and
                // the set is theirs once they have enough. Until then it is
                // to be played again: the next game, drafted again.
                let side = if Some(winner) == home { 0 } else { 1 };
                let set = sqlx::query!(
                    "SELECT games, coalesce(home_wins, 0::smallint) AS \"home_wins!\",
                            coalesce(away_wins, 0::smallint) AS \"away_wins!\"
                     FROM tournament_sets WHERE tournament_set_id = $1",
                    row.tournament_set_id,
                )
                .fetch_one(&mut *transaction)
                .await?;
                let mut wins = [set.home_wins, set.away_wins];
                wins[side] += 1;
                let needed = set.games / 2 + 1;
                let result = (wins[side] >= needed).then_some(side as i16);
                sqlx::query!(
                    "UPDATE tournament_sets SET result = $2,
                            decided_by = CASE WHEN $2::smallint IS NULL THEN NULL ELSE 'match' END,
                            state = CASE WHEN $2::smallint IS NULL THEN 'ready' ELSE state END,
                            home_wins = $3, away_wins = $4, resume = NULL, updated_at = now()
                     WHERE tournament_set_id = $1",
                    row.tournament_set_id,
                    result,
                    wins[0],
                    wins[1],
                )
                .execute(&mut *transaction)
                .await?;
            }
            // A game without a winner (a draw) is played again.
            ("finished", None) => {
                sqlx::query!(
                    "UPDATE tournament_sets SET state = 'ready', resume = NULL, updated_at = now()
                     WHERE tournament_set_id = $1",
                    row.tournament_set_id,
                )
                .execute(&mut *transaction)
                .await?;
            }
            ("disputed", _) => {
                sqlx::query!(
                    "UPDATE tournament_sets SET state = 'disputed', resume = NULL, updated_at = now()
                     WHERE tournament_set_id = $1",
                    row.tournament_set_id,
                )
                .execute(&mut *transaction)
                .await?;
            }
            _ => {
                sqlx::query!(
                    "UPDATE tournament_sets SET state = 'ready', updated_at = now()
                     WHERE tournament_set_id = $1",
                    row.tournament_set_id,
                )
                .execute(&mut *transaction)
                .await?;
            }
        }
        tracing::info!(target: "profiles", tournament_id = row.tournament_id, set_id = row.tournament_set_id, match_id = row.match_id, state = found.state, "tournament set's match ended");
        called_off.extend(refresh(&mut transaction, row.tournament_id, format).await?);
        transaction.commit().await?;
    }
    Ok(called_off)
}

/// The sets playing a match that was deleted (an admin's merge deletes the
/// two players' matches) are played again.
async fn replay_without_match(pool: &PgPool) -> Result<(), sqlx::Error> {
    let replayed = sqlx::query_scalar!(
        "UPDATE tournament_sets SET state = 'ready', updated_at = now()
         WHERE state = 'playing' AND match_id IS NULL
         RETURNING tournament_set_id",
    )
    .fetch_all(pool)
    .await?;
    for set_id in replayed {
        tracing::warn!(target: "profiles", set_id, "tournament set's match is gone: played again");
    }
    Ok(())
}

/// Where the set's next game goes on from, after `found`'s game broke off:
/// the game's own report of it (online_match_games, the last that broke off
/// by a disconnect since the match was played, from either player's game),
/// with both teams' captains and sidekicks known; None without one.
async fn resume_of(
    transaction: &mut Transaction<'_, Postgres>,
    found: &Match,
) -> Result<Option<Resume>, sqlx::Error> {
    let since = found.playing_at.unwrap_or(found.created_at);
    let Some(row) = sqlx::query!(
        "SELECT g.home_score, g.away_score, g.home_captain, g.away_captain, g.stadium, g.seconds,
                s.side, s.home_sidekicks, s.away_sidekicks, bound.player_id
         FROM online_match_games g
         JOIN online_match_sides s ON s.match_id = g.match_id AND s.side = g.side
         JOIN player_wfc_profiles bound ON bound.profile_id = s.profile_id
         WHERE bound.player_id = ANY($1) AND g.ending = 'disconnect' AND g.reported_at >= $2
         ORDER BY g.reported_at DESC LIMIT 1",
        &[found.home, found.away][..],
        since,
    )
    .fetch_optional(&mut **transaction)
    .await?
    else {
        return Ok(None);
    };
    let known = |captain: &str, sidekicks: &[String]| captain != "unknown" && sidekicks.len() == 3;
    if !known(&row.home_captain, &row.home_sidekicks)
        || !known(&row.away_captain, &row.away_sidekicks)
        || !crate::profiles::rules::STADIUMS.contains(&row.stadium.as_str())
    {
        return Ok(None);
    }
    // The reporter's team is its side; the other player has the other.
    let other = if row.player_id == found.home {
        found.away
    } else {
        found.home
    };
    let (home, away) = if row.side == "home" {
        (row.player_id, other)
    } else {
        (other, row.player_id)
    };
    Ok(Some(Resume {
        stadium: row.stadium,
        seconds: row.seconds,
        home: ResumeTeam {
            player: home,
            captain: row.home_captain,
            sidekicks: row.home_sidekicks,
            score: row.home_score,
        },
        away: ResumeTeam {
            player: away,
            captain: row.away_captain,
            sidekicks: row.away_sidekicks,
            score: row.away_score,
        },
    }))
}

/// Calls off match `match_id` if it is still to be played: the match called
/// off by it, or none.
async fn call_off(
    transaction: &mut Transaction<'_, Postgres>,
    match_id: i64,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar!(
        "UPDATE matches SET state = 'cancelled', updated_at = now()
                 WHERE match_id = $1 AND state IN ('challenged', 'accepted')
                 RETURNING match_id",
        match_id,
    )
    .fetch_optional(&mut **transaction)
    .await
}

/// Works the bracket out again from the results and who left, and writes
/// each set's players and state; a finished bracket ends the tournament with
/// its standings. Open matches of sets that no longer play (a player left)
/// are called off; returns them.
async fn refresh(
    transaction: &mut Transaction<'_, Postgres>,
    id: i64,
    format: Format,
) -> Result<Vec<i64>, sqlx::Error> {
    let entrants = sqlx::query!(
        "SELECT player_id, dropped_at IS NOT NULL AS \"dropped!\" FROM tournament_entrants
         WHERE tournament_id = $1 AND seed IS NOT NULL ORDER BY seed",
        id,
    )
    .fetch_all(&mut **transaction)
    .await?;
    // (None: a player deleted since, who had left: the admin deletes no
    // player still in it.)
    let players: Vec<Option<i64>> = entrants.iter().map(|row| row.player_id).collect();
    let dropped: Vec<bool> = entrants.iter().map(|row| row.dropped).collect();
    let stored = sqlx::query!(
        "SELECT tournament_set_id, state, home, away, result, decided_by, winner, match_id
         FROM tournament_sets WHERE tournament_id = $1 ORDER BY index",
        id,
    )
    .fetch_all(&mut **transaction)
    .await?;
    let plan = bracket::plan(format, players.len());
    if plan.len() != stored.len() {
        tracing::error!(target: "profiles", tournament_id = id, "tournament sets don't match its bracket");
        return Ok(Vec::new());
    }
    let results: Vec<Option<usize>> = stored
        .iter()
        .map(|row| row.result.map(|result| result as usize))
        .collect();
    let resolved = bracket::resolve(&plan, players.len(), &results, &dropped);
    let player = |slot: Slot| match slot {
        Slot::Player(seed) => players[seed],
        _ => None,
    };
    let mut called_off = Vec::new();
    for (row, set) in stored.iter().zip(&resolved) {
        let (home, away) = (player(set.slots[0]), player(set.slots[1]));
        let (state, decided_by) = match set.outcome {
            Outcome::Open if set.playable() => match row.state.as_str() {
                "playing" | "disputed" if (row.home, row.away) == (home, away) => {
                    (row.state.as_str(), row.decided_by.clone())
                }
                _ => ("ready", None),
            },
            Outcome::Open => ("pending", None),
            Outcome::Won { walkover: true, .. } => ("finished", Some("walkover".to_owned())),
            Outcome::Won { .. } => ("finished", row.decided_by.clone()),
            Outcome::Void => ("void", None),
        };
        let winner = set.winner().and_then(|seed| players[seed]);
        if state != "playing"
            && row.state == "playing"
            && let Some(match_id) = row.match_id
        {
            called_off.extend(call_off(transaction, match_id).await?);
        }
        let changed = (
            row.state.as_str(),
            row.home,
            row.away,
            &row.decided_by,
            row.winner,
        ) != (state, home, away, &decided_by, winner);
        if changed {
            // Other players (the organizer decided an earlier set again):
            // the games won and a game to go on from were the others'. The
            // set's games are those its players play from when it has them.
            sqlx::query!(
                "UPDATE tournament_sets SET state = $2, home = $3, away = $4, decided_by = $5,
                        winner = $6, updated_at = now(),
                        home_wins = CASE WHEN (home, away) IS DISTINCT FROM ($3, $4)
                                         THEN NULL ELSE home_wins END,
                        away_wins = CASE WHEN (home, away) IS DISTINCT FROM ($3, $4)
                                         THEN NULL ELSE away_wins END,
                        resume = CASE WHEN (home, away) IS DISTINCT FROM ($3, $4)
                                      THEN NULL ELSE resume END,
                        players_at = CASE
                            WHEN $3::bigint IS NULL OR $4::bigint IS NULL THEN NULL
                            WHEN (home, away) IS DISTINCT FROM ($3, $4) THEN now()
                            ELSE players_at END,
                        recorded_at = CASE
                            WHEN $2 IN ('finished', 'void') AND (home, away) IS NOT DISTINCT FROM ($3, $4)
                            THEN recorded_at END
                 WHERE tournament_set_id = $1",
                row.tournament_set_id,
                state,
                home,
                away,
                decided_by,
                winner,
            )
            .execute(&mut **transaction)
            .await?;
            forget_unrecorded(transaction, row.tournament_set_id).await?;
        }
    }
    if bracket::finished(&resolved) {
        let places = bracket::standings(&plan, players.len(), &resolved);
        for (seed, place) in places.iter().enumerate() {
            sqlx::query!(
                "UPDATE tournament_entrants SET place = $3 WHERE tournament_id = $1 AND seed = $2",
                id,
                seed as i32,
                place.map(|place| place as i32),
            )
            .execute(&mut **transaction)
            .await?;
        }
        sqlx::query!(
            "UPDATE tournaments SET state = 'finished', ended_at = now()
             WHERE tournament_id = $1 AND state = 'running'",
            id,
        )
        .execute(&mut **transaction)
        .await?;
        tracing::info!(target: "profiles", tournament_id = id, "tournament finished");
    }
    Ok(called_off)
}

/// Drops the recording of set `set_id` once it is no longer recorded (it was
/// opened again, or has other players): the server records it again when it
/// is over (docs/tournaments.md, "Watching a set").
async fn forget_unrecorded(
    transaction: &mut Transaction<'_, Postgres>,
    set_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "DELETE FROM tournament_set_games g USING tournament_sets s
         WHERE g.tournament_set_id = s.tournament_set_id AND s.tournament_set_id = $1
           AND s.recorded_at IS NULL",
        set_id,
    )
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        pairing::Seat,
        profiles::{
            matches::Game,
            players::{self, Identity},
            rules,
        },
    };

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

    async fn tournament(pool: &PgPool, format: Format, names: &[&str]) -> (i64, Vec<i64>) {
        let rule_set = rules::list(pool)
            .await
            .unwrap()
            .into_iter()
            .find(|set| set.name == "Competitive")
            .unwrap();
        let id = create(
            pool,
            &NewTournament {
                name: "Cup".into(),
                organizer: None,
                format,
                rule_set,
                best_of: 3,
                semifinals_best_of: 3,
                finals_best_of: 5,
                max_entrants: None,
                registration_ends_at: None,
                starts_at: None,
            },
        )
        .await
        .unwrap();
        let mut players = Vec::new();
        for name in names {
            let player_id = player(pool, name).await;
            join(pool, id, player_id).await.unwrap().unwrap();
            players.push(player_id);
        }
        (id, players)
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

    /// The set of `id` that `player_id` has to play.
    async fn set_of(pool: &PgPool, id: i64, player_id: i64) -> Set {
        sets(pool, id)
            .await
            .unwrap()
            .into_iter()
            .find(|set| set.has(player_id) && matches!(set.state.as_str(), "ready" | "playing"))
            .unwrap()
    }

    /// `set` is played to its end, `winner` winning every game: one match a
    /// game, both players pressing READY for each, their games meeting, both
    /// reporting it.
    async fn play(pool: &PgPool, id: i64, set: &Set, winner: i64) {
        let home = set.home.unwrap();
        for game in 0..set.games / 2 + 1 {
            let now = play_game(pool, id, set, winner).await;
            let won = i16::from(game + 1);
            let wins = if winner == home { (won, 0) } else { (0, won) };
            assert_eq!((now.home_wins, now.away_wins), (Some(wins.0), Some(wins.1)));
            let last = game + 1 == set.games / 2 + 1;
            assert_eq!(now.state, if last { "finished" } else { "ready" });
        }
    }

    /// One game of `set`, `winner` winning it, as [`play`] plays them; the
    /// set after it.
    async fn play_game(pool: &PgPool, id: i64, set: &Set, winner: i64) -> Set {
        play_game_seen(pool, id, set, winner, |_, seen| seen).await
    }

    /// [`play_game`] with each player's report as `seen` makes it from the
    /// game they saw.
    async fn play_game_seen(
        pool: &PgPool,
        id: i64,
        set: &Set,
        winner: i64,
        seen_by: impl Fn(i64, Game) -> Game,
    ) -> Set {
        let (home, away) = (set.home.unwrap(), set.away.unwrap());
        let made = ready(pool, id, set.id, home, true)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(made.stage(), "open");
        assert_eq!(made.rules.games, 1);
        assert_eq!(made.tournament_set, Some(set.id));
        let going = ready(pool, id, set.id, away, true)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!((going.id, going.stage()), (made.id, "go"));
        matches::game_ready(pool, made.id, Seat::leader(0), true)
            .await
            .unwrap();
        for player_id in [home, away] {
            let won = player_id == winner;
            // The same game from both sides: the home player has Mario.
            let mut seen = if won { game_of(2, 1) } else { game_of(1, 2) };
            if player_id == away {
                std::mem::swap(&mut seen.my_captain, &mut seen.opponent_captain);
            }
            let seen = seen_by(player_id, seen);
            matches::report(pool, made.id, player_id, &[seen])
                .await
                .unwrap()
                .unwrap();
        }
        advance(pool).await.unwrap();
        sets(pool, id)
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.id == set.id)
            .unwrap()
    }

    fn game_of(mine: u32, theirs: u32) -> Game {
        game(mine, theirs)
    }

    fn ids(tournaments: Vec<Tournament>) -> Vec<i64> {
        tournaments
            .into_iter()
            .map(|tournament| tournament.id)
            .collect()
    }

    /// The tournaments hidden from the game, drafts too.
    async fn hidden(pool: &PgPool) -> Vec<Tournament> {
        all(pool)
            .await
            .unwrap()
            .into_iter()
            .filter(|tournament| tournament.hidden_at.is_some())
            .collect()
    }

    /// A draft, as an admin makes one.
    async fn draft(pool: &PgPool) -> i64 {
        let new = NewTournament {
            name: "Draft Cup".into(),
            organizer: None,
            format: Format::Single,
            rule_set: rules::list(pool).await.unwrap().remove(0),
            best_of: 3,
            semifinals_best_of: 3,
            finals_best_of: 5,
            max_entrants: None,
            registration_ends_at: None,
            starts_at: None,
        };
        create_draft(pool, &new).await.unwrap()
    }

    #[sqlx::test]
    async fn a_draft_is_published_before_it_is_joined_or_started(pool: PgPool) {
        // `tournament` makes a published one; this one is made as a draft.
        let (open, _) = tournament(&pool, Format::Single, &[]).await;
        let id = draft(&pool).await;
        assert_eq!(ids(list(&pool).await.unwrap()), [open]);
        assert_eq!(ids(hidden(&pool).await), [id]);
        let mario = player(&pool, "Mario").await;
        assert_eq!(
            join(&pool, id, mario).await.unwrap(),
            Err(Refusal::NotFound)
        );
        // The admin enters players all the same, and can't start it yet.
        let entered = enter(&pool, id, "123456789012345678", "kirbo_fan")
            .await
            .unwrap();
        assert!(entered.is_ok());
        assert_eq!(
            start(&pool, id, Seeding::Joined).await.unwrap(),
            Err(Refusal::Draft)
        );

        // Published, it is listed and joined; a draft again, it is gone again.
        assert_eq!(hide(&pool, id, false).await.unwrap(), Ok(()));
        assert_eq!(ids(list(&pool).await.unwrap()), [id, open]);
        assert_eq!(join(&pool, id, mario).await.unwrap(), Ok(()));
        assert_eq!(hide(&pool, id, true).await.unwrap(), Ok(()));
        assert_eq!(ids(list(&pool).await.unwrap()), [open]);
        assert_eq!(entrants(&pool, id).await.unwrap().len(), 1);
    }

    #[sqlx::test]
    async fn a_running_tournament_is_not_hidden(pool: PgPool) {
        let (id, _) = tournament(&pool, Format::Single, &["Mario", "Luigi"]).await;
        assert_eq!(
            hide(&pool, id + 1, true).await.unwrap(),
            Err(Refusal::NotFound)
        );
        assert_eq!(start(&pool, id, Seeding::Joined).await.unwrap(), Ok(()));
        assert_eq!(
            hide(&pool, id, true).await.unwrap(),
            Err(Refusal::State("running".into()))
        );
        assert_eq!(ids(list(&pool).await.unwrap()), [id]);

        // Called off, it is hidden: out of the list, among the hidden.
        cancel(&pool, id).await.unwrap().unwrap();
        assert_eq!(hide(&pool, id, true).await.unwrap(), Ok(()));
        assert!(list(&pool).await.unwrap().is_empty());
        let hidden_at = hidden(&pool).await[0].hidden_at;
        assert!(hidden_at.is_some());
        // Hidden again, it keeps when it was first hidden.
        assert_eq!(hide(&pool, id, true).await.unwrap(), Ok(()));
        assert_eq!(hidden(&pool).await[0].hidden_at, hidden_at);

        // Shown again, it is listed again.
        assert_eq!(hide(&pool, id, false).await.unwrap(), Ok(()));
        assert!(hidden(&pool).await.is_empty());
        let listed = list(&pool).await.unwrap();
        assert_eq!((listed[0].id, listed[0].hidden_at), (id, None));
    }

    #[sqlx::test]
    async fn a_draft_or_an_ended_one_is_archived_and_comes_back_hidden(pool: PgPool) {
        let (id, _) = tournament(&pool, Format::Single, &["Mario", "Luigi"]).await;
        // The game shows it while it takes entries, then its players play it.
        assert_eq!(
            archive(&pool, id, true).await.unwrap(),
            Err(Refusal::Published)
        );
        assert_eq!(start(&pool, id, Seeding::Joined).await.unwrap(), Ok(()));
        assert_eq!(
            archive(&pool, id, true).await.unwrap(),
            Err(Refusal::State("running".into()))
        );
        cancel(&pool, id).await.unwrap().unwrap();
        assert_eq!(archive(&pool, id, true).await.unwrap(), Ok(()));
        let archived = get(&pool, id).await.unwrap().unwrap();
        assert!(archived.archived_at.is_some() && archived.hidden_at.is_some());
        assert!(list(&pool).await.unwrap().is_empty());
        assert_eq!(
            hide(&pool, id, false).await.unwrap(),
            Err(Refusal::Archived)
        );

        // Unarchived, it is back, still hidden; shown, the game lists it.
        assert_eq!(archive(&pool, id, false).await.unwrap(), Ok(()));
        let back = get(&pool, id).await.unwrap().unwrap();
        assert_eq!(back.archived_at, None);
        assert_eq!(back.hidden_at, archived.hidden_at);
        assert!(list(&pool).await.unwrap().is_empty());
        assert_eq!(hide(&pool, id, false).await.unwrap(), Ok(()));
        assert_eq!(ids(list(&pool).await.unwrap()), [id]);

        // An archived draft is left as it is until it comes back a draft.
        let draft = draft(&pool).await;
        assert_eq!(archive(&pool, draft, true).await.unwrap(), Ok(()));
        let settings = Settings {
            name: "Later Cup".into(),
            format: Format::Single,
            rule_set: None,
            best_of: 3,
            semifinals_best_of: 3,
            finals_best_of: 5,
            max_entrants: None,
            registration_ends_at: None,
            starts_at: None,
        };
        assert_eq!(
            update(&pool, draft, &settings).await.unwrap(),
            Err(Refusal::Archived)
        );
        let entered = enter(&pool, draft, "123456789012345678", "kirbo_fan")
            .await
            .unwrap();
        assert!(matches!(entered, Err(Refusal::Archived)));
        assert_eq!(archive(&pool, draft, false).await.unwrap(), Ok(()));
        assert_eq!(update(&pool, draft, &settings).await.unwrap(), Ok(()));
        // A draft again; the other one is in the game.
        assert_eq!(ids(hidden(&pool).await), [draft]);
    }

    #[sqlx::test]
    async fn settings_change_until_it_starts(pool: PgPool) {
        let (id, _) = tournament(&pool, Format::Single, &["Mario", "Luigi", "Peach"]).await;
        let settings = |max_entrants| Settings {
            name: "Renamed Cup".into(),
            format: Format::Double,
            rule_set: None,
            best_of: 5,
            semifinals_best_of: 5,
            finals_best_of: 7,
            max_entrants,
            registration_ends_at: None,
            starts_at: None,
        };
        let rules = get(&pool, id).await.unwrap().unwrap().rules;
        assert_eq!(
            update(&pool, id, &settings(Some(2))).await.unwrap(),
            Err(Refusal::Entered(3))
        );
        assert_eq!(update(&pool, id, &settings(Some(3))).await.unwrap(), Ok(()));
        let changed = get(&pool, id).await.unwrap().unwrap();
        assert_eq!(
            (
                changed.name.as_str(),
                changed.format,
                changed.best_of,
                changed.finals_best_of,
                changed.max_entrants
            ),
            ("Renamed Cup", Format::Double, 5, 7, Some(3))
        );
        // No rule set: the rules it had.
        assert_eq!(changed.rules, rules);
        assert_eq!(entrants(&pool, id).await.unwrap().len(), 3);
        assert_eq!(start(&pool, id, Seeding::Joined).await.unwrap(), Ok(()));
        assert_eq!(
            update(&pool, id, &settings(None)).await.unwrap(),
            Err(Refusal::State("running".into()))
        );
    }

    #[sqlx::test]
    async fn a_hidden_tournament_gives_its_place_among_the_last_ended(pool: PgPool) {
        // One more ended than the list shows, the newest first.
        let mut ended = Vec::new();
        for minutes in 0..=FINISHED_LISTED {
            let (id, _) = tournament(&pool, Format::Single, &[]).await;
            cancel(&pool, id).await.unwrap().unwrap();
            sqlx::query(
                "UPDATE tournaments SET ended_at = now() - make_interval(mins => $2)
                 WHERE tournament_id = $1",
            )
            .bind(id)
            .bind(minutes as i32)
            .execute(&pool)
            .await
            .unwrap();
            ended.push(id);
        }
        let shown = FINISHED_LISTED as usize;
        assert_eq!(ids(list(&pool).await.unwrap()), ended[..shown]);
        hide(&pool, ended[0], true).await.unwrap().unwrap();
        assert_eq!(ids(list(&pool).await.unwrap()), ended[1..=shown]);
        assert_eq!(ids(hidden(&pool).await), [ended[0]]);
    }

    #[sqlx::test]
    async fn sets_semifinals_and_finals_play_their_own_games(pool: PgPool) {
        let (id, _) = tournament(
            &pool,
            Format::Double,
            &["A", "B", "C", "D", "E", "F", "G", "H"],
        )
        .await;
        sqlx::query!(
            "UPDATE tournaments SET best_of = 1, semifinals_best_of = 3, finals_best_of = 5
             WHERE tournament_id = $1",
            id,
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(start(&pool, id, Seeding::Joined).await.unwrap(), Ok(()));
        let games: Vec<(String, i32, u8)> = sets(&pool, id)
            .await
            .unwrap()
            .into_iter()
            .map(|set| (set.side, set.round, set.games))
            .collect();
        let of = |side: &str, round: i32| {
            games
                .iter()
                .filter(|(s, r, _)| s == side && *r == round)
                .map(|&(_, _, games)| games)
                .collect::<Vec<_>>()
        };
        // 8 players: winners' rounds 1-3, losers' rounds 1-4.
        assert_eq!(of("winners", 1), [1; 4]);
        assert_eq!(of("winners", 2), [3; 2]);
        assert_eq!(of("winners", 3), [5]);
        assert_eq!(of("losers", 2), [1; 2]);
        assert_eq!(of("losers", 3), [3]);
        assert_eq!(of("losers", 4), [5]);
        assert_eq!(of("grand_final", 1), [5]);
    }

    #[sqlx::test]
    async fn a_single_bracket_is_played_to_its_standings(pool: PgPool) {
        let (id, p) =
            tournament(&pool, Format::Single, &["Mario", "Luigi", "Peach", "Daisy"]).await;
        assert_eq!(start(&pool, id, Seeding::Joined).await.unwrap(), Ok(()));
        assert_eq!(get(&pool, id).await.unwrap().unwrap().state, "running");
        // Seeds 1-4 and 2-3, then the final.
        let first = set_of(&pool, id, p[0]).await;
        assert_eq!(
            (first.home, first.away, first.games),
            (Some(p[0]), Some(p[3]), 3)
        );
        play(&pool, id, &first, p[3]).await;
        let second = set_of(&pool, id, p[1]).await;
        assert_eq!((second.home, second.away), (Some(p[1]), Some(p[2])));
        play(&pool, id, &second, p[1]).await;
        let done = sets(&pool, id).await.unwrap();
        assert_eq!(done[0].winner, Some(p[3]));
        assert_eq!((done[0].home_wins, done[0].away_wins), (Some(0), Some(2)));
        assert_eq!(done[0].decided_by.as_deref(), Some("match"));
        let final_set = set_of(&pool, id, p[3]).await;
        assert_eq!(
            (final_set.home, final_set.away, final_set.games),
            (Some(p[3]), Some(p[1]), 5)
        );
        play(&pool, id, &final_set, p[1]).await;
        let tournament = get(&pool, id).await.unwrap().unwrap();
        assert_eq!(tournament.state, "finished");
        let places: Vec<(Option<i64>, Option<i32>)> = entrants(&pool, id)
            .await
            .unwrap()
            .into_iter()
            .map(|entrant| (entrant.player_id, entrant.place))
            .collect();
        assert_eq!(
            places,
            [
                (Some(p[0]), Some(3)),
                (Some(p[1]), Some(1)),
                (Some(p[2]), Some(3)),
                (Some(p[3]), Some(2))
            ]
        );
    }

    #[sqlx::test]
    async fn an_ash_bracket_is_played_by_the_first_rounds_losers(pool: PgPool) {
        let (id, p) = tournament(
            &pool,
            Format::SingleAsh,
            &["Mario", "Luigi", "Peach", "Daisy"],
        )
        .await;
        assert_eq!(start(&pool, id, Seeding::Joined).await.unwrap(), Ok(()));
        assert_eq!(sets(&pool, id).await.unwrap().len(), 4);
        let first = set_of(&pool, id, p[0]).await;
        play(&pool, id, &first, p[0]).await;
        // The first loser waits in the ash bracket for the other.
        let ash = |sets: Vec<Set>| sets.into_iter().find(|set| set.side == "ash").unwrap();
        let waiting = ash(sets(&pool, id).await.unwrap());
        assert_eq!(waiting.state, "pending");
        assert_eq!(waiting.away, Some(p[3]));
        let second = set_of(&pool, id, p[1]).await;
        play(&pool, id, &second, p[1]).await;
        // Seeded by the seed expected to lose: 3 before 4. It is a final.
        let ash_final = set_of(&pool, id, p[3]).await;
        assert_eq!(ash_final.side, "ash");
        assert_eq!(
            (ash_final.home, ash_final.away, ash_final.games),
            (Some(p[2]), Some(p[3]), 5)
        );
        // The final and the ash final go on side by side; the tournament
        // ends with both.
        let final_set = set_of(&pool, id, p[0]).await;
        play(&pool, id, &final_set, p[0]).await;
        assert_eq!(get(&pool, id).await.unwrap().unwrap().state, "running");
        play(&pool, id, &ash_final, p[3]).await;
        assert_eq!(get(&pool, id).await.unwrap().unwrap().state, "finished");
        // The places are the main bracket's.
        let places: Vec<Option<i32>> = entrants(&pool, id)
            .await
            .unwrap()
            .into_iter()
            .map(|entrant| entrant.place)
            .collect();
        assert_eq!(places, [Some(1), Some(2), Some(3), Some(3)]);
    }

    #[sqlx::test]
    async fn a_set_lists_the_games_it_played(pool: PgPool) {
        let (id, p) =
            tournament(&pool, Format::Single, &["Mario", "Luigi", "Peach", "Daisy"]).await;
        assert_eq!(start(&pool, id, Seeding::Joined).await.unwrap(), Ok(()));
        let first = set_of(&pool, id, p[0]).await;
        assert!(played_games(&pool, id).await.unwrap().is_empty());
        // The away player wins both: home and away as the set has them.
        play(&pool, id, &first, p[3]).await;
        let lost = PlayedGame {
            home_captain: "mario".into(),
            away_captain: "bowser".into(),
            home_score: 1,
            away_score: 2,
            stadium: Some("the_palace".into()),
            interrupted: false,
            home_stats: None,
            away_stats: None,
        };
        let played = played_games(&pool, id).await.unwrap();
        assert_eq!(played.len(), 1);
        assert_eq!(played[&first.id], [lost.clone(), lost]);
    }

    #[sqlx::test]
    async fn a_set_lists_its_games_stats_from_either_report(pool: PgPool) {
        let (id, p) =
            tournament(&pool, Format::Single, &["Mario", "Luigi", "Peach", "Daisy"]).await;
        assert_eq!(start(&pool, id, Seeding::Joined).await.unwrap(), Ok(()));
        let first = set_of(&pool, id, p[0]).await;
        let (home, away) = (first.home.unwrap(), first.away.unwrap());
        let team = |shots| TeamStats {
            shots_on_goal: shots,
            skillshots: 1,
            hits: 4,
            steals: 2,
            mega_strikes: 1,
            mega_strike_goals: 1,
            possession: 100 * shots,
        };
        // The first game: only the away player's report has stats (its
        // home player's game is older); the second: only the home player's.
        let with_stats = |sent_by: i64| {
            move |player_id: i64, seen: Game| {
                if player_id != sent_by {
                    return seen;
                }
                let (mine, theirs) = if player_id == home {
                    (team(7), team(3))
                } else {
                    (team(3), team(7))
                };
                Game {
                    my_stats: Some(mine),
                    opponent_stats: Some(theirs),
                    ..seen
                }
            }
        };
        play_game_seen(&pool, id, &first, home, with_stats(away)).await;
        play_game_seen(&pool, id, &first, home, with_stats(home)).await;
        let played = played_games(&pool, id).await.unwrap();
        let games = &played[&first.id];
        assert_eq!(games.len(), 2);
        for game in games {
            assert_eq!((game.home_score, game.away_score), (2, 1));
            assert_eq!(
                (game.home_stats, game.away_stats),
                (Some(team(7)), Some(team(3)))
            );
        }
    }

    #[sqlx::test]
    async fn entries_close_when_it_starts_or_is_full(pool: PgPool) {
        let (id, p) = tournament(&pool, Format::Double, &["Mario"]).await;
        assert_eq!(join(&pool, id, p[0]).await.unwrap(), Err(Refusal::Joined));
        assert_eq!(
            start(&pool, id, Seeding::Joined).await.unwrap(),
            Err(Refusal::TooFew)
        );
        let luigi = player(&pool, "Luigi").await;
        join(&pool, id, luigi).await.unwrap().unwrap();
        assert_eq!(
            start(&pool, id, Seeding::Given(vec![luigi, luigi]))
                .await
                .unwrap(),
            Err(Refusal::BadSeeding)
        );
        start(&pool, id, Seeding::Given(vec![luigi, p[0]]))
            .await
            .unwrap()
            .unwrap();
        let peach = player(&pool, "Peach").await;
        assert_eq!(
            join(&pool, id, peach).await.unwrap(),
            Err(Refusal::State("running".into()))
        );
        // Two players in double elimination: the first set, the grand final
        // and its reset.
        let all = sets(&pool, id).await.unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!((all[0].home, all[0].away), (Some(luigi), Some(p[0])));
        sqlx::query!(
            "UPDATE tournaments SET max_entrants = 2 WHERE tournament_id = $1",
            id
        )
        .execute(&pool)
        .await
        .unwrap();
        let (other, _) = tournament(&pool, Format::Single, &["Yoshi", "Wario"]).await;
        sqlx::query!(
            "UPDATE tournaments SET max_entrants = 2 WHERE tournament_id = $1",
            other
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(join(&pool, other, peach).await.unwrap(), Err(Refusal::Full));
    }

    async fn discord_player(pool: &PgPool, name: &str, discord_id: &str) -> i64 {
        players::sign_in(
            pool,
            &Identity {
                provider: "discord",
                external_id: discord_id,
                username: &name.to_lowercase(),
                display_name: name,
                avatar_url: None,
            },
        )
        .await
        .unwrap()
    }

    #[sqlx::test]
    async fn an_admin_enters_discord_accounts(pool: PgPool) {
        let (id, p) = tournament(&pool, Format::Single, &["Mario"]).await;
        let luigi = discord_player(&pool, "Luigi", "111").await;
        let entered = |discord_id: &'static str| enter(&pool, id, discord_id, discord_id);
        assert_eq!(entered("111").await.unwrap(), Ok(Entered::Joined(luigi)));
        assert_eq!(entered("111").await.unwrap(), Ok(Entered::Already));
        // Nobody signed in with it yet: it waits for them.
        assert_eq!(entered("222").await.unwrap(), Ok(Entered::Invited));
        assert_eq!(entered("222").await.unwrap(), Ok(Entered::Already));
        assert_eq!(entrants(&pool, id).await.unwrap().len(), 2);
        // A place waiting is taken.
        sqlx::query!(
            "UPDATE tournaments SET max_entrants = 3 WHERE tournament_id = $1",
            id
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(entered("333").await.unwrap(), Err(Refusal::Full));
        let yoshi = player(&pool, "Yoshi").await;
        assert_eq!(join(&pool, id, yoshi).await.unwrap(), Err(Refusal::Full));
        assert_eq!(uninvite(&pool, id, "222").await.unwrap(), Ok(()));
        assert_eq!(
            uninvite(&pool, id, "222").await.unwrap(),
            Err(Refusal::NotIn)
        );
        assert_eq!(entered("222").await.unwrap(), Ok(Entered::Invited));
        let waiting = invites(&pool, id).await.unwrap();
        assert_eq!(waiting.len(), 1);
        // Once seen, they join in the order they were entered.
        let peach = discord_player(&pool, "Peach", "222").await;
        seat_invited(&pool).await.unwrap();
        assert!(invites(&pool, id).await.unwrap().is_empty());
        let joined = entrants(&pool, id).await.unwrap();
        assert_eq!(
            joined.iter().map(|e| e.player_id).collect::<Vec<_>>(),
            [Some(p[0]), Some(luigi), Some(peach)]
        );
        assert_eq!(joined[2].joined_at, waiting[0].invited_at);
        // Who never came doesn't play.
        sqlx::query!(
            "UPDATE tournaments SET max_entrants = NULL WHERE tournament_id = $1",
            id
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(entered("444").await.unwrap(), Ok(Entered::Invited));
        start(&pool, id, Seeding::Joined).await.unwrap().unwrap();
        assert!(invites(&pool, id).await.unwrap().is_empty());
        assert_eq!(entrants(&pool, id).await.unwrap().len(), 3);
        assert_eq!(
            entered("555").await.unwrap(),
            Err(Refusal::State("running".into()))
        );
    }

    #[sqlx::test]
    async fn entries_close_at_their_time(pool: PgPool) {
        let (id, _) = tournament(&pool, Format::Single, &["Mario"]).await;
        let closes = |when: &'static str| {
            sqlx::query(
                "UPDATE tournaments SET registration_ends_at = now() + $2::text::interval
                 WHERE tournament_id = $1",
            )
            .bind(id)
            .bind(when)
            .execute(&pool)
        };
        closes("1 hour").await.unwrap();
        let luigi = player(&pool, "Luigi").await;
        join(&pool, id, luigi).await.unwrap().unwrap();
        closes("-1 second").await.unwrap();
        let peach = player(&pool, "Peach").await;
        assert_eq!(join(&pool, id, peach).await.unwrap(), Err(Refusal::Closed));
        // The ones in it still start it.
        start(&pool, id, Seeding::Joined).await.unwrap().unwrap();
    }

    #[sqlx::test]
    async fn sets_are_played_from_its_start_time(pool: PgPool) {
        let (id, p) = tournament(&pool, Format::Single, &["Mario", "Luigi"]).await;
        start(&pool, id, Seeding::Joined).await.unwrap().unwrap();
        let starts = |when: &'static str| {
            sqlx::query(
                "UPDATE tournaments SET starts_at = now() + $2::text::interval
                 WHERE tournament_id = $1",
            )
            .bind(id)
            .bind(when)
            .execute(&pool)
        };
        starts("1 hour").await.unwrap();
        let set = set_of(&pool, id, p[0]).await;
        assert_eq!(
            ready(&pool, id, set.id, p[0], true).await.unwrap(),
            Err(Refusal::NotYet)
        );
        // Taking a READY back is never refused.
        assert_eq!(
            ready(&pool, id, set.id, p[0], false).await.unwrap(),
            Ok(None)
        );
        assert_eq!(set_of(&pool, id, p[0]).await.state, "ready");
        starts("-1 second").await.unwrap();
        assert!(
            ready(&pool, id, set.id, p[0], true)
                .await
                .unwrap()
                .unwrap()
                .is_some()
        );
        assert_eq!(set_of(&pool, id, p[0]).await.state, "playing");
    }

    #[sqlx::test]
    async fn a_set_without_a_result_is_played_again(pool: PgPool) {
        let (id, p) = tournament(&pool, Format::Single, &["Mario", "Luigi"]).await;
        start(&pool, id, Seeding::Joined).await.unwrap().unwrap();
        let set = set_of(&pool, id, p[0]).await;
        let made = ready(&pool, id, set.id, p[0], true)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(set_of(&pool, id, p[0]).await.state, "playing");
        // A READY taken back is only the match's.
        let back = ready(&pool, id, set.id, p[0], false)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(back.id, made.id);
        matches::cancel(&pool, made.id, p[1])
            .await
            .unwrap()
            .unwrap();
        advance(&pool).await.unwrap();
        let again = set_of(&pool, id, p[0]).await;
        assert_eq!(
            (again.state.as_str(), again.match_id),
            ("ready", Some(made.id))
        );
        // A READY taken back before there is a match changes nothing.
        assert_eq!(
            ready(&pool, id, set.id, p[1], false).await.unwrap(),
            Ok(None)
        );
        play(&pool, id, &again, p[0]).await;
        assert_eq!(get(&pool, id).await.unwrap().unwrap().state, "finished");
    }

    #[sqlx::test]
    async fn a_player_who_leaves_loses_their_sets(pool: PgPool) {
        let (id, p) =
            tournament(&pool, Format::Double, &["Mario", "Luigi", "Peach", "Daisy"]).await;
        start(&pool, id, Seeding::Joined).await.unwrap().unwrap();
        let set = set_of(&pool, id, p[3]).await;
        let made = ready(&pool, id, set.id, p[3], true)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        // Daisy leaves in the middle of it: Mario goes on, the match is
        // called off, and nobody drops into the losers' bracket from it.
        let called_off = leave(&pool, id, p[3]).await.unwrap().unwrap();
        assert_eq!(called_off, [made.id]);
        let all = sets(&pool, id).await.unwrap();
        assert_eq!(all[0].state, "finished");
        assert_eq!(
            (all[0].winner, all[0].decided_by.as_deref()),
            (Some(p[0]), Some("walkover"))
        );
        assert_eq!(
            matches::find(&pool, made.id).await.unwrap().unwrap().state,
            "cancelled"
        );
        assert_eq!(leave(&pool, id, p[3]).await.unwrap(), Err(Refusal::NotIn));
        // The other loser of the first round goes on without playing.
        let second = set_of(&pool, id, p[1]).await;
        play(&pool, id, &second, p[1]).await;
        let losers_first = sets(&pool, id)
            .await
            .unwrap()
            .into_iter()
            .find(|set| set.side == "losers" && set.round == 1)
            .unwrap();
        assert_eq!(
            (losers_first.state.as_str(), losers_first.winner),
            ("finished", Some(p[2]))
        );
    }

    #[sqlx::test]
    async fn the_organizer_decides_a_disputed_set(pool: PgPool) {
        let (id, p) = tournament(&pool, Format::Single, &["Mario", "Luigi", "Peach"]).await;
        start(&pool, id, Seeding::Joined).await.unwrap().unwrap();
        // Seed 1 has a bye; 2 plays 3, and their reports disagree.
        let set = set_of(&pool, id, p[1]).await;
        ready(&pool, id, set.id, p[1], true).await.unwrap().unwrap();
        let made = ready(&pool, id, set.id, p[2], true)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        matches::game_ready(&pool, made.id, Seat::leader(0), true)
            .await
            .unwrap();
        for player_id in [p[1], p[2]] {
            matches::report(&pool, made.id, player_id, &[game(3, 0)])
                .await
                .unwrap()
                .unwrap();
        }
        advance(&pool).await.unwrap();
        assert_eq!(set_of_state(&pool, id, set.id).await, "disputed");
        assert_eq!(
            decide(&pool, id, set.id, Some(p[0])).await.unwrap(),
            Err(Refusal::NotIn)
        );
        assert_eq!(
            decide(&pool, id, set.id, Some(p[2])).await.unwrap(),
            Ok(vec![])
        );
        let decided = sets(&pool, id).await.unwrap();
        let decided = decided.iter().find(|s| s.id == set.id).unwrap();
        assert_eq!(
            (decided.winner, decided.decided_by.as_deref()),
            (Some(p[2]), Some("organizer"))
        );
        // The final now has its players; changing the semifinal is still
        // possible until the final has a result.
        let final_set = set_of(&pool, id, p[0]).await;
        assert_eq!(final_set.away, Some(p[2]));
        assert_eq!(
            decide(&pool, id, set.id, Some(p[1])).await.unwrap(),
            Ok(vec![])
        );
        assert_eq!(set_of(&pool, id, p[0]).await.away, Some(p[1]));
        decide(&pool, id, final_set.id, Some(p[0]))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            decide(&pool, id, set.id, Some(p[2])).await.unwrap(),
            Err(Refusal::State("finished".into()))
        );
    }

    #[sqlx::test]
    async fn two_readys_at_once_make_one_match(pool: PgPool) {
        let (id, p) = tournament(&pool, Format::Single, &["Mario", "Luigi"]).await;
        start(&pool, id, Seeding::Joined).await.unwrap().unwrap();
        let set = set_of(&pool, id, p[0]).await;
        // Mario's READY has made the match, not yet given it to the set,
        // when Luigi's comes: his goes to that match, which goes.
        let rules = get(&pool, id).await.unwrap().unwrap().rules_for(1);
        let made = matches::tournament_set(&pool, p[0], p[1], &rules, set.id, p[0])
            .await
            .unwrap()
            .unwrap();
        let going = ready(&pool, id, set.id, p[1], true)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!((going.id, going.stage()), (made.id, "go"));
        let now = set_of(&pool, id, p[0]).await;
        assert_eq!(
            (now.state.as_str(), now.match_id),
            ("playing", Some(made.id))
        );
    }

    #[sqlx::test]
    async fn a_set_whose_match_was_deleted_is_played_again(pool: PgPool) {
        let (id, p) = tournament(&pool, Format::Single, &["Mario", "Luigi"]).await;
        start(&pool, id, Seeding::Joined).await.unwrap().unwrap();
        let set = set_of(&pool, id, p[0]).await;
        let made = ready(&pool, id, set.id, p[0], true)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        sqlx::query!("DELETE FROM matches WHERE match_id = $1", made.id)
            .execute(&pool)
            .await
            .unwrap();
        let again = ready(&pool, id, set.id, p[1], true)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_ne!(again.id, made.id);
        let now = set_of(&pool, id, p[0]).await;
        assert_eq!(
            (now.state.as_str(), now.match_id),
            ("playing", Some(again.id))
        );
    }

    #[sqlx::test]
    async fn a_set_played_again_starts_from_its_draft(pool: PgPool) {
        let (id, p) = tournament(&pool, Format::Single, &["Mario", "Luigi"]).await;
        start(&pool, id, Seeding::Joined).await.unwrap().unwrap();
        let set = set_of(&pool, id, p[0]).await;
        let team = |player: i64| ResumeTeam {
            player,
            captain: "mario".into(),
            sidekicks: vec!["toad".into(), "boo".into(), "koopa".into()],
            score: 1,
        };
        let resume = Resume {
            stadium: "the_palace".into(),
            seconds: 70,
            home: team(p[0]),
            away: team(p[1]),
        };
        sqlx::query!(
            "UPDATE tournament_sets SET resume = $2 WHERE tournament_set_id = $1",
            set.id,
            serde_json::json!(resume),
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(set_of(&pool, id, p[0]).await.resume.is_some());
        // The organizer has it played again: from the start, not from the
        // game that broke off.
        decide(&pool, id, set.id, None).await.unwrap().unwrap();
        assert_eq!(set_of(&pool, id, p[0]).await.resume, None);
    }

    #[sqlx::test]
    async fn a_tournament_called_off_has_no_set_to_play(pool: PgPool) {
        let (id, p) = tournament(&pool, Format::Single, &["Mario", "Luigi", "Peach"]).await;
        start(&pool, id, Seeding::Joined).await.unwrap().unwrap();
        let set = set_of(&pool, id, p[1]).await;
        let made = ready(&pool, id, set.id, p[1], true)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(cancel(&pool, id).await.unwrap(), Ok(vec![made.id]));
        let states: Vec<String> = sets(&pool, id)
            .await
            .unwrap()
            .into_iter()
            .map(|set| set.state)
            .collect();
        // Mario's bye stays as it was.
        assert_eq!(states, ["finished", "void", "void"]);
    }

    #[sqlx::test]
    async fn a_deleted_player_keeps_their_place(pool: PgPool) {
        let (id, p) = tournament(&pool, Format::Single, &["Mario", "Luigi", "Peach"]).await;
        start(&pool, id, Seeding::Joined).await.unwrap().unwrap();
        // The admin deletes nobody still in it; once Peach left, her player
        // may go, and the bracket goes on with her seed.
        assert!(still_in_one(&pool, p[2]).await.unwrap());
        leave(&pool, id, p[2]).await.unwrap().unwrap();
        assert!(!still_in_one(&pool, p[2]).await.unwrap());
        sqlx::query!("DELETE FROM players WHERE player_id = $1", p[2])
            .execute(&pool)
            .await
            .unwrap();
        let final_set = set_of(&pool, id, p[0]).await;
        assert_eq!(final_set.away, Some(p[1]));
        play(&pool, id, &final_set, p[0]).await;
        assert_eq!(get(&pool, id).await.unwrap().unwrap().state, "finished");
        let seeds: Vec<(Option<i64>, Option<i32>)> = entrants(&pool, id)
            .await
            .unwrap()
            .into_iter()
            .map(|entrant| (entrant.player_id, entrant.seed))
            .collect();
        assert_eq!(
            seeds,
            [
                (Some(p[0]), Some(0)),
                (Some(p[1]), Some(1)),
                (None, Some(2))
            ]
        );
    }

    #[sqlx::test]
    async fn a_set_whose_players_change_starts_again(pool: PgPool) {
        let (id, p) = tournament(&pool, Format::Single, &["Mario", "Luigi", "Peach"]).await;
        start(&pool, id, Seeding::Joined).await.unwrap().unwrap();
        // The organizer gives Peach the semifinal, and she wins the final's
        // first game against Mario; then the semifinal goes to Luigi.
        let semifinal = set_of(&pool, id, p[1]).await;
        decide(&pool, id, semifinal.id, Some(p[2]))
            .await
            .unwrap()
            .unwrap();
        let final_set = set_of(&pool, id, p[0]).await;
        let played = play_game(&pool, id, &final_set, p[2]).await;
        assert_eq!((played.home_wins, played.away_wins), (Some(0), Some(1)));
        assert_eq!(
            played_games(&pool, id).await.unwrap()[&final_set.id].len(),
            1
        );
        decide(&pool, id, semifinal.id, Some(p[1]))
            .await
            .unwrap()
            .unwrap();
        let again = set_of(&pool, id, p[0]).await;
        assert_eq!(
            (again.away, again.home_wins, again.away_wins, again.resume),
            (Some(p[1]), None, None, None)
        );
        assert!(
            !played_games(&pool, id)
                .await
                .unwrap()
                .contains_key(&final_set.id)
        );
    }

    #[sqlx::test]
    async fn a_forfeit_gives_the_game_up(pool: PgPool) {
        let (id, p) = tournament(&pool, Format::Single, &["Mario", "Luigi"]).await;
        start(&pool, id, Seeding::Joined).await.unwrap().unwrap();
        // The final is a best of 5; Luigi leaves the first game on purpose:
        // Mario has that game, and the set goes on.
        let set = set_of(&pool, id, p[0]).await;
        assert_eq!(set.games, 5);
        let made = ready(&pool, id, set.id, p[0], true)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        ready(&pool, id, set.id, p[1], true).await.unwrap().unwrap();
        matches::game_ready(&pool, made.id, Seat::leader(0), true)
            .await
            .unwrap();
        matches::forfeit(&pool, made.id, p[1], &[])
            .await
            .unwrap()
            .unwrap();
        advance(&pool).await.unwrap();
        let done = sets(&pool, id).await.unwrap();
        assert_eq!((done[0].state.as_str(), done[0].winner), ("ready", None));
        assert_eq!((done[0].home_wins, done[0].away_wins), (Some(1), Some(0)));
        assert_eq!(get(&pool, id).await.unwrap().unwrap().state, "running");
    }

    #[sqlx::test]
    async fn the_lower_seed_plays_at_home_first_then_each_in_turn(pool: PgPool) {
        let (id, p) = tournament(&pool, Format::Single, &["Mario", "Luigi"]).await;
        start(&pool, id, Seeding::Joined).await.unwrap().unwrap();
        // Mario is seed 1 in the set's home place; Luigi, seed 2, plays the
        // first game at home.
        let set = set_of(&pool, id, p[0]).await;
        assert_eq!((set.home, set.away), (Some(p[0]), Some(p[1])));
        let home_of = |context: serde_json::Value| context["home"].as_str().map(str::to_owned);
        let mario = set_context(&pool, set.id, p[0]).await.unwrap().unwrap();
        assert_eq!(home_of(mario.clone()).as_deref(), Some("opponent"));
        let luigi = set_context(&pool, set.id, p[1]).await.unwrap().unwrap();
        assert_eq!(home_of(luigi).as_deref(), Some("you"));
        assert_eq!(
            (mario["won"].as_i64(), mario["lost"].as_i64()),
            (Some(0), Some(0))
        );
        // Luigi wins the first game: Mario is at home in the second.
        let made = ready(&pool, id, set.id, p[0], true)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        ready(&pool, id, set.id, p[1], true).await.unwrap().unwrap();
        matches::game_ready(&pool, made.id, Seat::leader(0), true)
            .await
            .unwrap();
        for (player_id, seen) in [(p[0], game(1, 2)), (p[1], game(2, 1))] {
            let mut seen = seen;
            if player_id == p[1] {
                std::mem::swap(&mut seen.my_captain, &mut seen.opponent_captain);
            }
            matches::report(&pool, made.id, player_id, &[seen])
                .await
                .unwrap()
                .unwrap();
        }
        advance(&pool).await.unwrap();
        let mario = set_context(&pool, set.id, p[0]).await.unwrap().unwrap();
        assert_eq!(home_of(mario.clone()).as_deref(), Some("you"));
        assert_eq!(
            (mario["won"].as_i64(), mario["lost"].as_i64()),
            (Some(0), Some(1))
        );
        assert_eq!(mario["state"].as_str(), Some("ready"));
        let luigi = set_context(&pool, set.id, p[1]).await.unwrap().unwrap();
        assert_eq!(
            (luigi["won"].as_i64(), luigi["lost"].as_i64()),
            (Some(1), Some(0))
        );
        let page = sets(&pool, id).await.unwrap();
        let seed_of = |player: i64| (player == p[1]).then_some(1).or(Some(0));
        assert_eq!(page[0].game_home(seed_of), Some(p[0]));
    }

    #[test]
    fn the_away_place_is_at_home_first_without_seeds() {
        assert_eq!(game_home((1, 2), |_| None, 0), 2);
        assert_eq!(game_home((1, 2), |_| None, 1), 1);
        // Seed 0 is the best: the other starts at home, wherever they are.
        let seeds = |player: i64| Some(if player == 1 { 3 } else { 0 });
        assert_eq!(game_home((1, 2), seeds, 0), 1);
        assert_eq!(game_home((1, 2), seeds, 3), 2);
    }

    #[sqlx::test]
    async fn a_game_that_broke_off_goes_on_from_where_it_was(pool: PgPool) {
        // Mario's and Luigi's games are Anosch's and Sam's WFC profiles.
        let games = crate::admin::Games::new(pool).await;
        let pool = games.pool.clone();
        let (id, p) = tournament(&pool, Format::Single, &["Mario", "Luigi"]).await;
        players::bind_wfc(&pool, p[0], games.anosch).await.unwrap();
        players::bind_wfc(&pool, p[1], games.sam).await.unwrap();
        start(&pool, id, Seeding::Joined).await.unwrap().unwrap();
        let set = set_of(&pool, id, p[0]).await;
        let made = ready(&pool, id, set.id, p[0], true)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        ready(&pool, id, set.id, p[1], true).await.unwrap().unwrap();
        matches::game_ready(&pool, made.id, Seat::leader(0), true)
            .await
            .unwrap();
        // Sam's game (Luigi, at home in it) saw it break off at 2-1 after 70
        // seconds, at the Palace.
        let mut luigi = games.report(games.sam, 300, "home", "start");
        luigi["sidekicks"] = serde_json::json!({"home": ["toad", "boo", "koopa"], "away": ["birdo", "boo", "shy_guy"]});
        games.send(&luigi).await;
        let mut broke = crate::admin::Games::game(luigi, 1, 2, 1);
        broke["game"]["ending"] = serde_json::json!("disconnect");
        broke["game"]["seconds"] = serde_json::json!(70);
        games.send(&broke).await;
        for (player_id, mine, theirs) in [(p[0], 1, 2), (p[1], 2, 1)] {
            let mut seen = game(mine, theirs);
            seen.interrupted = true;
            seen.played = Some(0.4);
            if player_id == p[1] {
                std::mem::swap(&mut seen.my_captain, &mut seen.opponent_captain);
            }
            matches::report(&pool, made.id, player_id, &[seen])
                .await
                .unwrap()
                .unwrap();
        }
        advance(&pool).await.unwrap();
        // Not counted: the set's next game goes on from it.
        let now = sets(&pool, id).await.unwrap().remove(0);
        assert_eq!(now.state, "ready");
        assert_eq!((now.home_wins, now.away_wins), (None, None));
        let resume = now.resume.clone().expect("the game goes on");
        assert_eq!(
            (resume.stadium.as_str(), resume.seconds),
            ("the_palace", 70)
        );
        assert_eq!((resume.home.player, resume.home.score), (p[1], 2));
        assert_eq!(resume.home.sidekicks, ["toad", "boo", "koopa"]);
        assert_eq!(
            (
                resume.away.player,
                resume.away.captain.as_str(),
                resume.away.score
            ),
            (p[0], "bowser", 1)
        );
        assert_eq!(now.game_home(|_| None), Some(p[1]));
        let mario = set_context(&pool, set.id, p[0]).await.unwrap().unwrap();
        assert_eq!(mario["home"], "opponent");
        assert_eq!(mario["resume"]["you"]["score"], 1);
        assert_eq!(mario["resume"]["opponent"]["captain"], "mario");
        assert_eq!(mario["resume"]["home"], "opponent");
        // Its match is played in the same stadium; a result clears it.
        let next = ready(&pool, id, set.id, p[0], true)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(next.rules.stadium, "the_palace");
        ready(&pool, id, set.id, p[1], true).await.unwrap().unwrap();
        matches::game_ready(&pool, next.id, Seat::leader(0), true)
            .await
            .unwrap();
        for (player_id, mine, theirs) in [(p[0], 1, 3), (p[1], 3, 1)] {
            let mut seen = game(mine, theirs);
            if player_id == p[1] {
                std::mem::swap(&mut seen.my_captain, &mut seen.opponent_captain);
            }
            matches::report(&pool, next.id, player_id, &[seen])
                .await
                .unwrap()
                .unwrap();
        }
        advance(&pool).await.unwrap();
        let after = sets(&pool, id).await.unwrap().remove(0);
        assert_eq!(
            (after.home_wins, after.away_wins, after.resume),
            (Some(0), Some(1), None)
        );
    }

    async fn set_of_state(pool: &PgPool, id: i64, set_id: i64) -> String {
        sets(pool, id)
            .await
            .unwrap()
            .into_iter()
            .find(|set| set.id == set_id)
            .unwrap()
            .state
    }
}
