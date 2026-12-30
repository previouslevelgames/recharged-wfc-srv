//! RANKED results sent to the site (docs/reports.md, "mariostrikers.gg"),
//! whose `POST /matches` takes them for its rating and its XP ([`xp`]): a
//! RANKED match outside a set between two Discord players, finished with a
//! winner, whose games both said the same rules (`RR`: Recharged 1.2, not the
//! RANKED of older games), from the games' own reports. A forfeit goes as a
//! loss, whatever the score was. Every report the site keeps is real (its
//! keys are all live), so nothing goes until an owner switches it on
//! (`MARIOSTRIKERS_REPORTS`), and then only matches that ended since.
//!
//! When a RANKED match finishes ([`wake`]), and once a minute, the matches
//! due become rows of `mariostrikers_reports`, and the rows waiting are sent.
//! The site takes the same report again as the one it has, so a row sent
//! twice (a timeout) changes nothing there.

use std::time::{Duration, Instant};

use reqwest::{StatusCode, header::RETRY_AFTER};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::Notify;
use tracing::{info, warn};

use super::{MarioStrikers, SiteError, xp};
use crate::{
    reports::{
        self,
        outcome::{self, Compared},
        report::{Side, Teams},
    },
    switches,
};

/// How often the matches due are looked for and the waiting ones sent, also
/// without a [`wake`].
const TICK: Duration = Duration::from_secs(60);
/// A match one of whose games did not send its end is due this long after
/// its end: a late report may still change it. Once both ended, nothing
/// more comes, and it is due at once.
const SETTLED_SECS: f64 = 120.0;
/// The site takes matches of the last 30 days.
const MAX_AGE_DAYS: f64 = 29.0;
/// A report is tried this often at most, waiting longer each time.
const MAX_TRIES: i32 = 10;
/// Rows sent at most a minute (the site takes 120).
const BATCH: i64 = 50;

/// Wakes [`run`] before its next tick.
static WAKE: Notify = Notify::const_new();

/// A RANKED match just finished: what is due goes now, not at the next tick.
pub(super) fn wake() {
    WAKE.notify_one();
}

/// What the site lets us send: [`BATCH`] rows a minute, none while it asked
/// to wait (`429`).
#[derive(Default)]
struct Sends {
    minute: Option<Instant>,
    sent: i64,
    paused_until: Option<Instant>,
}

impl Sends {
    /// How many rows may go now.
    fn room(&mut self, now: Instant) -> i64 {
        if self.paused_until.is_some_and(|until| now < until) {
            return 0;
        }
        if self
            .minute
            .is_none_or(|began| now.duration_since(began) >= TICK)
        {
            self.minute = Some(now);
            self.sent = 0;
        }
        BATCH - self.sent
    }
}

/// The longest match the site takes.
const MAX_DURATION_SECS: i64 = 7200;

/// The site's `POST /matches` body: `player1` is the home side.
#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct Report {
    match_id: String,
    /// When the match ended: RFC 3339 in whole seconds, UTC.
    played_at: String,
    player1: Player,
    player2: Player,
    /// The player whose forfeit decided it (`player1` or `player2`): its
    /// loser, who may have had more goals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    forfeit: Option<String>,
    /// From its kick-off to its end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    duration_seconds: Option<i64>,
    /// The rules both games played by ([`ruleset`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ruleset: Option<String>,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct Player {
    discord_id: String,
    /// Games won in the series.
    score: i32,
    /// Goals in all its games: both players' or neither's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    goals: Option<i32>,
}

/// The site's answer to a report.
#[derive(Debug, PartialEq)]
enum Answer {
    /// Kept: made now (`201`) or had already (`200`), with its status there
    /// and what it says of the players' XP.
    Taken {
        created: bool,
        status: Option<String>,
        xp: xp::OfReport,
    },
    /// Refused for good (`400`, `409`, ...): the code and message.
    Refused(String),
    /// The key is not taken (`401`): nothing goes until it is fixed.
    Key,
    /// The site asks to wait this long (`429`).
    Wait(Duration),
    /// The site failed or could not be reached: tried again later.
    Failed(String),
}

/// Sends what is due as a RANKED match finishes, and once a minute, for the
/// life of the server.
pub(super) async fn run(site: &'static MarioStrikers, pool: PgPool) {
    let mut ticks = tokio::time::interval(TICK);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut was = None;
    let mut sends = Sends::default();
    loop {
        tokio::select! {
            _ = ticks.tick() => {}
            () = WAKE.notified() => {}
        }
        let since = match since(&pool).await {
            Ok(since) => since,
            Err(error) => {
                warn!(%error, "mariostrikers.gg reports: database error");
                continue;
            }
        };
        if was != Some(since) {
            match since {
                Some(since) => {
                    warn!(%since, "RANKED results go to mariostrikers.gg, of matches ended since")
                }
                None => info!(
                    "RANKED results don't go to mariostrikers.gg: an owner switches them on in /admin"
                ),
            }
            was = Some(since);
        }
        if let Some(since) = since
            && let Err(error) = tick(site, &pool, &mut sends, since).await
        {
            warn!(%error, "mariostrikers.gg reports: database error");
        }
        // What a match gave its players in XP, when its answer did not say
        // yet: also of matches sent before the reports were switched off.
        if let Err(error) = site.ask_match_xp(&pool).await {
            warn!(%error, "mariostrikers.gg XP: database error");
        }
    }
}

/// Whether reports go: since when, none while switched off.
async fn since(pool: &PgPool) -> Result<Option<OffsetDateTime>, sqlx::Error> {
    Ok(switches::get(pool, switches::MARIOSTRIKERS_REPORTS)
        .await?
        .filter(|switch| switch.enabled)
        .map(|switch| switch.changed_at))
}

async fn tick(
    site: &'static MarioStrikers,
    pool: &PgPool,
    sends: &mut Sends,
    since: OffsetDateTime,
) -> Result<(), sqlx::Error> {
    let made = queue(pool, since).await?;
    if made > 0 {
        info!(made, "mariostrikers.gg reports: matches due");
    }
    send_waiting(site, pool, sends).await
}

/// Makes the rows of the matches due since `since`: the RANKED matches with a
/// winner (the database's `ranked_decided`), both sides ended or ended a while
/// ago. A forfeit whose winner had not won more games is one only since the
/// update that brought them ([`switches::MARIOSTRIKERS_FORFEITS`]).
async fn queue(pool: &PgPool, since: OffsetDateTime) -> Result<usize, sqlx::Error> {
    let due = sqlx::query!(
        r#"SELECT r.match_id AS "match_id!", r.best_of AS "best_of!",
                  r.started_at AS "started_at!", r.ended_at AS "ended_at!",
                  r.home_wins AS "home_wins!", r.away_wins AS "away_wins!",
                  r.forfeited_by AS "forfeited_by?", r.home_discord AS "home_discord!",
                  r.away_discord AS "away_discord!", r.rules AS "rules!",
                  EXISTS (SELECT 1 FROM online_match_events begun
                          WHERE begun.match_id = r.match_id AND begun.event = 'start')
                      AS "kicked_off!",
                  live.home AS "live_home?", live.away AS "live_away?"
           FROM ranked_decided r
           -- The game a forfeit broke off, when neither game reported it: its
           -- goals as one of them told them last.
           LEFT JOIN LATERAL (
               SELECT told.live_home AS home, told.live_away AS away
               FROM online_match_sides told
               WHERE r.forfeited_by IS NOT NULL AND told.match_id = r.match_id
                 AND told.live_game > ALL (SELECT played.number FROM online_match_games played
                                           WHERE played.match_id = r.match_id)
               ORDER BY told.live_game DESC, told.live_at DESC
               LIMIT 1
           ) live ON true
           WHERE r.ended_at >= $1
             AND (r.by_games
                  OR (r.forfeited_by IS NOT NULL
                      AND r.ended_at >= (SELECT since.changed_at FROM switches since
                                         WHERE since.name = $4 AND since.enabled)))
             AND (r.ended_at < now() - make_interval(secs => $2) OR r.both_ended)
             AND r.ended_at > now() - make_interval(days => $3)
             AND NOT EXISTS (SELECT 1 FROM mariostrikers_reports sent
                             WHERE sent.online_match_id = r.match_id)
           ORDER BY r.match_id"#,
        since,
        SETTLED_SECS,
        MAX_AGE_DAYS as i32,
        switches::MARIOSTRIKERS_FORFEITS,
    )
    .fetch_all(pool)
    .await?;
    if due.is_empty() {
        return Ok(0);
    }
    let numbers: Vec<i64> = due.iter().map(|row| row.match_id).collect();
    let mut sides = reports::sides(&mut *pool.acquire().await?, &numbers).await?;
    let mut made = 0;
    for row in due {
        let played = sides.remove(&row.match_id).unwrap_or_default().map(|side| {
            side.as_ref()
                .map(|side| side.games.clone())
                .unwrap_or_default()
        });
        let due = Due {
            match_id: row.match_id,
            best_of: row.best_of,
            started_at: row.started_at,
            ended_at: row.ended_at,
            kicked_off: row.kicked_off,
            discord: Teams {
                home: row.home_discord,
                away: row.away_discord,
            },
            wins: Teams {
                home: row.home_wins,
                away: row.away_wins,
            },
            forfeited_by: row.forfeited_by.as_deref().and_then(Side::parse),
            rules: row.rules,
            games: outcome::compare(&played.home, &played.away),
            live: match (row.live_home, row.live_away) {
                (Some(home), Some(away)) => Some(Teams { home, away }),
                _ => None,
            },
        };
        let Some(report) = due.report() else {
            continue;
        };
        let body = serde_json::to_string(&report).expect("a report is JSON");
        made += sqlx::query!(
            "INSERT INTO mariostrikers_reports (online_match_id, report_id, body)
             VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
            row.match_id,
            report.match_id,
            body,
        )
        .execute(pool)
        .await?
        .rows_affected() as usize;
    }
    Ok(made)
}

/// A RANKED match to report, as its games told it.
struct Due {
    match_id: i64,
    best_of: i32,
    started_at: OffsetDateTime,
    ended_at: OffsetDateTime,
    /// Whether a game told when it began: `started_at` is its kick-off then,
    /// else the first report that came.
    kicked_off: bool,
    discord: Teams<String>,
    /// Games won, also those broken off.
    wins: Teams<i32>,
    /// The side whose forfeit decided it: the other won it.
    forfeited_by: Option<Side>,
    rules: i64,
    games: Vec<Compared>,
    /// The goals told last of a game no side reported.
    live: Option<Teams<i32>>,
}

impl Due {
    /// Its report, none when the site would refuse it.
    fn report(&self) -> Option<Report> {
        let discord =
            |id: &str| (15..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit());
        let Teams { home, away } = &self.discord;
        if !discord(home) || !discord(away) || home == away {
            return None;
        }
        let score = self.score();
        if !allowed(&score) || score.home == score.away {
            return None;
        }
        let goals = self.goals(&score);
        let ended_at = self
            .ended_at
            .to_offset(time::UtcOffset::UTC)
            .replace_nanosecond(0)
            .ok()?;
        let player = |side: Side| Player {
            discord_id: self.discord.get(side).clone(),
            score: *score.get(side),
            goals: goals.as_ref().map(|goals| *goals.get(side)),
        };
        Some(Report {
            match_id: format!(
                "wfc-{}-{:06}",
                self.started_at.to_offset(time::UtcOffset::UTC).date(),
                self.match_id
            ),
            played_at: ended_at.format(&Rfc3339).ok()?,
            player1: player(Side::Home),
            player2: player(Side::Away),
            forfeit: self.forfeited_by.map(|side| {
                match side {
                    Side::Home => "player1",
                    Side::Away => "player2",
                }
                .to_owned()
            }),
            duration_seconds: self.kicked_off.then(|| {
                (self.ended_at - self.started_at)
                    .whole_seconds()
                    .clamp(0, MAX_DURATION_SECS)
            }),
            ruleset: Some(ruleset(self.rules)),
        })
    }

    /// The games each side won. A forfeit is the whole series lost: the
    /// other side has the games that win it, whatever the score was, and the
    /// forfeiter those they won before, which were too few to win it.
    fn score(&self) -> Teams<i32> {
        let Some(forfeiter) = self.forfeited_by else {
            return self.wins;
        };
        let to_the_end: Vec<Compared> = self
            .games
            .iter()
            .filter(|game| game.played_out())
            .cloned()
            .collect();
        let too_few = self.best_of / 2;
        let mut score = outcome::wins(&to_the_end);
        let theirs = score.get_mut(forfeiter);
        *theirs = (*theirs).min(too_few);
        *score.get_mut(forfeiter.other()) = too_few + 1;
        score
    }

    /// The goals, when the games told them and the site takes them with
    /// `score`: it wants a single game played to its end won by its goals,
    /// and refuses the whole report otherwise.
    fn goals(&self, score: &Teams<i32>) -> Option<Teams<i32>> {
        let goals = outcome::goals(&self.games, self.live)?;
        let single = self.forfeited_by.is_none() && score.home + score.away == 1;
        let fits = !single || goals.home.cmp(&goals.away) == score.home.cmp(&score.away);
        (allowed(&goals) && fits).then_some(goals)
    }
}

/// Whether the site takes these games or goals.
fn allowed(count: &Teams<i32>) -> bool {
    [count.home, count.away]
        .iter()
        .all(|count| (0..=99).contains(count))
}

/// Our name for the rules a match's games both said (`RR` in matchmaking): 0
/// is the game's own, and other official rules have another number.
fn ruleset(rules: i64) -> String {
    format!("ranked-{rules}")
}

/// Sends the rows waiting whose time came, as many as `sends` lets, and
/// keeps the answers.
async fn send_waiting(
    site: &'static MarioStrikers,
    pool: &PgPool,
    sends: &mut Sends,
) -> Result<(), sqlx::Error> {
    let room = sends.room(Instant::now());
    if room <= 0 {
        return Ok(());
    }
    let waiting = sqlx::query!(
        "SELECT online_match_id, report_id, body, tries FROM mariostrikers_reports
         WHERE state = 'waiting' AND next_try_at <= now()
         ORDER BY next_try_at LIMIT $1",
        room,
    )
    .fetch_all(pool)
    .await?;
    for row in waiting {
        let answer = site.post_match(&row.body).await;
        sends.sent += 1;
        let tries = row.tries + 1;
        match answer {
            Answer::Taken {
                created,
                status,
                xp,
            } => {
                info!(
                    report = row.report_id,
                    created, "mariostrikers.gg: a RANKED match reported"
                );
                // Its XP is still to come until it is kept, below.
                sqlx::query!(
                    "UPDATE mariostrikers_reports
                     SET state = 'sent', created = $2, site_status = $3, tries = $4, error = NULL,
                         sent_at = now(), xp_next_at = CASE WHEN $5 THEN now() END
                     WHERE online_match_id = $1",
                    row.online_match_id,
                    created,
                    status,
                    tries,
                    xp != xp::OfReport::Nothing,
                )
                .execute(pool)
                .await?;
                if let Some(players) = players_of(&row.body) {
                    // Its two players' new ELO, as soon as the site has it.
                    site.rated([players.home.clone(), players.away.clone()]);
                    let now = Instant::now();
                    site.keep_match_xp(pool, row.online_match_id, &players, xp, 0, now)
                        .await?;
                }
            }
            Answer::Refused(error) => {
                warn!(
                    report = row.report_id,
                    error, "mariostrikers.gg refused a RANKED match"
                );
                sqlx::query!(
                    "UPDATE mariostrikers_reports SET state = 'refused', tries = $2, error = $3
                     WHERE online_match_id = $1",
                    row.online_match_id,
                    tries,
                    error,
                )
                .execute(pool)
                .await?;
            }
            Answer::Key => {
                warn!("mariostrikers.gg does not take our key: no reports until it does");
                return Ok(());
            }
            Answer::Wait(wait) => {
                warn!(seconds = wait.as_secs(), "mariostrikers.gg: reports wait");
                sends.paused_until = Some(Instant::now() + wait);
                return Ok(());
            }
            Answer::Failed(error) => {
                warn!(
                    report = row.report_id,
                    error, tries, "mariostrikers.gg: a report failed"
                );
                // 2, 4, 8 ... minutes, an hour at most.
                let wait = 60.0 * f64::from(2_i32.pow(tries.min(6) as u32)).min(60.0);
                sqlx::query!(
                    "UPDATE mariostrikers_reports
                     SET state = CASE WHEN $2::int >= $5::int THEN 'failed' ELSE 'waiting' END,
                         tries = $2::int, error = $3, next_try_at = now() + make_interval(secs => $4)
                     WHERE online_match_id = $1",
                    row.online_match_id,
                    tries,
                    error,
                    wait,
                    MAX_TRIES,
                )
                .execute(pool)
                .await?;
            }
        }
    }
    Ok(())
}

impl MarioStrikers {
    /// The site's `POST /matches` with `body`, a [`Report`].
    async fn post_match(&self, body: &str) -> Answer {
        let url = match self.settings.url.join("api/recharged/v1/matches") {
            Ok(url) => url,
            Err(error) => return Answer::Failed(error.to_string()),
        };
        let response = match self
            .http
            .post(url)
            .bearer_auth(&self.settings.key)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_owned())
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => return Answer::Failed(error.without_url().to_string()),
        };
        let status = response.status();
        match status {
            StatusCode::OK | StatusCode::CREATED => {
                // Kept whatever the answer's body has.
                let stored: Value = response.json().await.unwrap_or_default();
                Answer::Taken {
                    created: stored["created"]
                        .as_bool()
                        .unwrap_or(status == StatusCode::CREATED),
                    status: status_of(&stored),
                    xp: xp::OfReport::of(&stored),
                }
            }
            StatusCode::TOO_MANY_REQUESTS => {
                let wait = response
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|value| value.to_str().ok()?.trim().parse().ok())
                    .map_or(TICK, Duration::from_secs);
                Answer::Wait(wait)
            }
            StatusCode::UNAUTHORIZED => Answer::Key,
            status if status.is_client_error() => {
                let error = response
                    .json::<SiteError>()
                    .await
                    .map(|error| format!("{status} {}: {}", error.code, error.error))
                    .unwrap_or_else(|_| status.to_string());
                Answer::Refused(error)
            }
            status => Answer::Failed(status.to_string()),
        }
    }
}

/// The Discord accounts of the players of the report `body`.
pub(super) fn players_of(body: &str) -> Option<Teams<String>> {
    let report: Report = serde_json::from_str(body).ok()?;
    Some(Teams {
        home: report.player1.discord_id,
        away: report.player2.discord_id,
    })
}

/// What became of a report on the site, from its answer about it: `rated`,
/// `rejected`, or `pending` in rare cases.
pub(super) fn status_of(stored: &Value) -> Option<String> {
    stored["report"]["status"].as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{Json, Router, http::StatusCode as Status, routing::post};
    use serde_json::{Value, json};

    use super::*;
    use crate::{
        profiles::mariostrikers::{Settings, xp::tests as xp_tests, xp_of_match},
        reports::report::{self, tests::start},
    };

    const BIRNEN: &str = "330705166703525888";
    const KIKI: &str = "195905866527014912";

    /// A site of our own: it answers each report with the next of `answers`
    /// and keeps what it was sent.
    async fn site(
        answers: Vec<(Status, Value)>,
    ) -> (&'static MarioStrikers, Arc<Mutex<Vec<Value>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let answers = Arc::new(Mutex::new(answers.into_iter()));
        let kept = sent.clone();
        let app = Router::new().route(
            "/api/recharged/v1/matches",
            post(move |Json(body): Json<Value>| {
                kept.lock().unwrap().push(body);
                let (status, answer) = answers.lock().unwrap().next().expect("an answer");
                async move { (status, Json(answer)) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let site = MarioStrikers::new(
            Settings {
                url: reqwest::Url::parse(&url).unwrap(),
                key: "k".into(),
            },
            reqwest::Client::new(),
        );
        (Box::leak(Box::new(site)), sent)
    }

    fn taken(created: bool) -> (Status, Value) {
        let status = if created { Status::CREATED } else { Status::OK };
        (
            status,
            json!({"created": created, "report": {"status": "pending"}}),
        )
    }

    async fn profile(pool: &PgPool, user_id: i64, gsbrcd: &str) -> i32 {
        crate::accounts::log_in(pool, user_id).await.unwrap();
        crate::accounts::profile_login(pool, user_id, gsbrcd, Some("Mii"), "10.0.0.1")
            .await
            .unwrap()
            .profile_id
    }

    /// Birnen and Kiki signed in with Discord, Sam with a Mii alone: their
    /// WFC profiles.
    async fn players(pool: &PgPool) -> (i32, i32, i32) {
        let birnen = profile(pool, 11, "R4QEaaaaaaa").await;
        let kiki = profile(pool, 12, "R4QEbbbbbbb").await;
        let sam = profile(pool, 13, "R4QEccccccc").await;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "INSERT INTO players (display_name) VALUES ('Birnen'), ('Kiki'), ('Sam');
             INSERT INTO player_identities (provider, external_id, player_id, username) VALUES
                 ('discord', '{BIRNEN}', 1, 'birnen'), ('discord', '{KIKI}', 2, 'kiki');
             INSERT INTO player_wfc_profiles (profile_id, player_id) VALUES
                 ({birnen}, 1), ({kiki}, 2), ({sam}, 3);"
        )))
        .execute(pool)
        .await
        .unwrap();
        (birnen, kiki, sam)
    }

    /// A match of `home` and `away`'s games that ended `minutes` ago:
    /// its id.
    async fn played(
        pool: &PgPool,
        (home, away): (i32, i32),
        mode: &str,
        state: &str,
        (home_wins, away_wins): (i32, i32),
        minutes: f64,
    ) -> i64 {
        let winner = match (state, home_wins.cmp(&away_wins)) {
            ("finished", std::cmp::Ordering::Greater) => Some("home"),
            ("finished", std::cmp::Ordering::Less) => Some("away"),
            _ => None,
        };
        let id = sqlx::query_scalar!(
            "INSERT INTO online_matches (release, mode, best_of, state, home_mii, away_mii,
                                         home_captain, away_captain, home_wins, away_wins, winner,
                                         started_at, ended_at)
             VALUES ('R4QE', $1, 3, $2, 'A', 'B', 'mario', 'bowser', $3, $4, $5,
                     now() - make_interval(secs => $6::float8 + 600), now() - make_interval(secs => $6::float8))
             RETURNING match_id",
            mode,
            state,
            home_wins,
            away_wins,
            winner,
            minutes * 60.0,
        )
        .fetch_one(pool)
        .await
        .unwrap();
        // Both games said the game's own rules (Recharged 1.2).
        for (side, profile) in [("home", home), ("away", away)] {
            sqlx::query!(
                "INSERT INTO online_match_sides (match_id, side, profile_id, series, mii, opponent_mii,
                                                 home_captain, away_captain, release, rules)
                 VALUES ($1, $2, $3, $1, 'A', 'B', 'mario', 'bowser', 'R4QE', 0)",
                id,
                side,
                profile,
            )
            .execute(pool)
            .await
            .unwrap();
        }
        id
    }

    /// The rules the match's sides said.
    async fn said(pool: &PgPool, id: i64, (home, away): (Option<i64>, Option<i64>)) {
        for (side, rules) in [("home", home), ("away", away)] {
            sqlx::query!(
                "UPDATE online_match_sides SET rules = $3 WHERE match_id = $1 AND side = $2",
                id,
                side,
                rules,
            )
            .execute(pool)
            .await
            .unwrap();
        }
    }

    /// Reports switched on `minutes` ago.
    async fn switched_on(pool: &PgPool, minutes: f64) {
        switches::set(
            pool,
            switches::MARIOSTRIKERS_REPORTS,
            true,
            "owner@example.com",
        )
        .await
        .unwrap();
        sqlx::query!(
            "UPDATE switches SET changed_at = now() - make_interval(secs => $1) WHERE name = $2",
            minutes * 60.0,
            switches::MARIOSTRIKERS_REPORTS,
        )
        .execute(pool)
        .await
        .unwrap();
    }

    async fn rows(pool: &PgPool) -> Vec<(i64, String, Option<String>, i32)> {
        sqlx::query!(
            "SELECT online_match_id, state, error, tries FROM mariostrikers_reports ORDER BY online_match_id"
        )
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.online_match_id, row.state, row.error, row.tries))
        .collect()
    }

    #[sqlx::test]
    async fn only_finished_ranked_matches_of_two_discord_players_go(pool: PgPool) {
        let (birnen, kiki, sam) = players(&pool).await;
        let both = (birnen, kiki);
        let due = played(&pool, both, "ranked", "finished", (2, 1), 5.0).await;
        // Not these: friends, a Mii player, too fresh, before the switch,
        // disputed, a draw, a game that said no rules (older Recharged's
        // RANKED), games that said different ones.
        played(&pool, both, "friends", "finished", (2, 0), 5.0).await;
        played(&pool, (birnen, sam), "ranked", "finished", (2, 0), 5.0).await;
        played(&pool, both, "ranked", "finished", (0, 2), 1.0).await;
        played(&pool, both, "ranked", "finished", (2, 0), 90.0).await;
        played(&pool, both, "ranked", "disputed", (2, 1), 5.0).await;
        played(&pool, both, "ranked", "finished", (1, 1), 5.0).await;
        let older = played(&pool, both, "ranked", "finished", (2, 0), 5.0).await;
        said(&pool, older, (None, None)).await;
        let one_older = played(&pool, both, "ranked", "finished", (2, 0), 5.0).await;
        said(&pool, one_older, (Some(0), None)).await;
        let other_rules = played(&pool, both, "ranked", "finished", (2, 0), 5.0).await;
        said(&pool, other_rules, (Some(0), Some(12345))).await;

        // Switched off, nothing goes.
        let (site, sent) = site(vec![taken(true)]).await;
        assert_eq!(since(&pool).await.unwrap(), None);
        switched_on(&pool, 60.0).await;
        let since = since(&pool).await.unwrap().unwrap();
        tick(site, &pool, &mut Sends::default(), since)
            .await
            .unwrap();

        let sent = sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1);
        let report: Report = serde_json::from_value(sent[0].clone()).unwrap();
        assert!(
            report.match_id.starts_with("wfc-") && report.match_id.ends_with(&format!("-{due:06}"))
        );
        assert!(report.played_at.ends_with('Z') && !report.played_at.contains('.'));
        assert_eq!(
            (report.player1, report.player2),
            (
                Player {
                    discord_id: BIRNEN.into(),
                    score: 2,
                    goals: None
                },
                Player {
                    discord_id: KIKI.into(),
                    score: 1,
                    goals: None
                }
            )
        );
        assert_eq!(rows(&pool).await, vec![(due, "sent".into(), None, 1)]);
        // Sent once.
        tick(site, &pool, &mut Sends::default(), since)
            .await
            .unwrap();
    }

    /// The `sides` of match `id` sent their end.
    async fn ended(pool: &PgPool, id: i64, sides: &[&str]) {
        let sides: Vec<String> = sides.iter().map(|side| side.to_string()).collect();
        sqlx::query!(
            "UPDATE online_match_sides SET reason = 'decided', ended_at = now()
             WHERE match_id = $1 AND side = ANY($2)",
            id,
            &sides,
        )
        .execute(pool)
        .await
        .unwrap();
    }

    #[sqlx::test]
    async fn a_match_both_games_ended_goes_at_once(pool: PgPool) {
        let (birnen, kiki, _) = players(&pool).await;
        let both = (birnen, kiki);
        let at_once = played(&pool, both, "ranked", "finished", (2, 1), 0.1).await;
        ended(&pool, at_once, &["home", "away"]).await;
        // One game's end still to come: it waits.
        let one = played(&pool, both, "ranked", "finished", (2, 0), 0.1).await;
        ended(&pool, one, &["home"]).await;
        switched_on(&pool, 60.0).await;
        let (site, sent) = site(vec![taken(true)]).await;
        tick(
            site,
            &pool,
            &mut Sends::default(),
            since(&pool).await.unwrap().unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(sent.lock().unwrap().len(), 1);
        assert_eq!(rows(&pool).await, vec![(at_once, "sent".into(), None, 1)]);
    }

    #[test]
    fn sends_keep_to_a_batch_a_minute_and_to_the_site_s_wait() {
        let now = Instant::now();
        let mut sends = Sends::default();
        assert_eq!(sends.room(now), BATCH);
        sends.sent = BATCH;
        assert_eq!(sends.room(now + Duration::from_secs(59)), 0);
        assert_eq!(sends.room(now + TICK), BATCH);
        sends.paused_until = Some(now + Duration::from_secs(600));
        assert_eq!(sends.room(now + Duration::from_secs(300)), 0);
        assert_eq!(sends.room(now + Duration::from_secs(600)), BATCH);
    }

    #[sqlx::test]
    async fn a_set_s_match_does_not_go(pool: PgPool) {
        let (birnen, kiki, _) = players(&pool).await;
        played(&pool, (birnen, kiki), "ranked", "finished", (2, 1), 5.0).await;
        sqlx::query!(
            "INSERT INTO matches (kind, state, home, away, rule_set, rules, rules_hash, playing_at, updated_at)
             VALUES ('test', 'finished', 2, 1, 'Competitive', '{}', 'x', now() - interval '20 minutes',
                     now() - interval '4 minutes')"
        )
        .execute(&pool)
        .await
        .unwrap();
        switched_on(&pool, 60.0).await;
        let (site, sent) = site(vec![]).await;
        tick(
            site,
            &pool,
            &mut Sends::default(),
            since(&pool).await.unwrap().unwrap(),
        )
        .await
        .unwrap();
        assert!(sent.lock().unwrap().is_empty());
        assert!(rows(&pool).await.is_empty());
    }

    #[sqlx::test]
    async fn the_site_s_answers_are_kept(pool: PgPool) {
        let (birnen, kiki, _) = players(&pool).await;
        let both = (birnen, kiki);
        let refused = played(&pool, both, "ranked", "finished", (2, 1), 5.0).await;
        let failed = played(&pool, both, "ranked", "finished", (0, 2), 5.0).await;
        let again = played(&pool, both, "ranked", "finished", (2, 0), 5.0).await;
        switched_on(&pool, 60.0).await;
        let (site, sent) = site(vec![
            (
                Status::CONFLICT,
                json!({"error": "match_id was reported with other values", "code": "MATCH_ID_CONFLICT"}),
            ),
            (Status::INTERNAL_SERVER_ERROR, json!({"error": "x", "code": "INTERNAL"})),
            taken(false),
        ])
        .await;
        tick(
            site,
            &pool,
            &mut Sends::default(),
            since(&pool).await.unwrap().unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(sent.lock().unwrap().len(), 3);
        let rows = rows(&pool).await;
        assert_eq!(rows[0].0, refused);
        assert_eq!(rows[0].1, "refused");
        assert!(rows[0].2.as_deref().unwrap().contains("MATCH_ID_CONFLICT"));
        assert_eq!(
            (rows[1].0, rows[1].1.as_str(), rows[1].3),
            (failed, "waiting", 1)
        );
        assert_eq!((rows[2].0, rows[2].1.as_str()), (again, "sent"));
        // The failed one waits before it is tried again.
        tick(
            site,
            &pool,
            &mut Sends::default(),
            since(&pool).await.unwrap().unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(sent.lock().unwrap().len(), 3);
    }

    /// The loop itself for a few seconds (its first tick is at once): how
    /// many reports the site was sent, how many rows were made.
    async fn run_a_while(pool: &PgPool) -> (usize, usize) {
        let (site, sent) = site(vec![taken(true)]).await;
        let running = tokio::spawn(run(site, pool.clone()));
        tokio::time::sleep(Duration::from_secs(3)).await;
        running.abort();
        let sent = sent.lock().unwrap().len();
        (sent, rows(pool).await.len())
    }

    #[sqlx::test]
    async fn switched_off_nothing_goes(pool: PgPool) {
        let (birnen, kiki, _) = players(&pool).await;
        played(&pool, (birnen, kiki), "ranked", "finished", (2, 1), 5.0).await;

        // Never switched on.
        assert_eq!(run_a_while(&pool).await, (0, 0));
        // Switched on, then off again.
        switched_on(&pool, 60.0).await;
        switches::set(
            &pool,
            switches::MARIOSTRIKERS_REPORTS,
            false,
            "owner@example.com",
        )
        .await
        .unwrap();
        assert_eq!(run_a_while(&pool).await, (0, 0));
        // On, the same match goes: the loop had the time to send it.
        switched_on(&pool, 60.0).await;
        assert_eq!(run_a_while(&pool).await, (1, 1));
    }

    /// A match of up to three games that Birnen won 2-1, whose games told no
    /// goals.
    fn won() -> Due {
        Due {
            match_id: 123,
            best_of: 3,
            started_at: time::macros::datetime!(2026-11-27 23:59:30.5 +01:00),
            ended_at: time::macros::datetime!(2026-11-28 00:10:11.75 +01:00),
            kicked_off: true,
            discord: Teams {
                home: BIRNEN.into(),
                away: KIKI.into(),
            },
            wins: Teams { home: 2, away: 1 },
            forfeited_by: None,
            rules: 0,
            games: Vec::new(),
            live: None,
        }
    }

    /// Games as both sides saw them: their goals and how they ended.
    fn games(played: &[(i32, i32, &str)]) -> Vec<Compared> {
        let views = (1..)
            .zip(played)
            .map(|(number, &(home, away, ending))| {
                let view = outcome::View {
                    score: Teams { home, away },
                    captains: Teams::default(),
                    stadium: "the_palace".into(),
                    ending: ending.into(),
                    seconds: 0,
                    sync: None,
                };
                (number, view)
            })
            .collect();
        outcome::compare(&views, &views)
    }

    #[test]
    fn a_report_is_what_the_site_takes() {
        let made = won().report().unwrap();
        assert_eq!(made.match_id, "wfc-2026-11-27-000123");
        assert_eq!(made.played_at, "2026-11-27T23:10:11Z");
        assert_eq!(made.duration_seconds, Some(641));
        assert_eq!(made.ruleset.as_deref(), Some("ranked-0"));
        assert_eq!((made.player1.score, made.player2.score), (2, 1));
        assert_eq!((made.player1.goals, made.player2.goals), (None, None));

        // No winner, one account on both sides, no Discord account's id.
        let refused = |change: fn(&mut Due)| {
            let mut due = won();
            change(&mut due);
            due.report().is_none()
        };
        assert!(refused(|due| due.wins.home = 1));
        assert!(refused(|due| due.discord.home = KIKI.into()));
        assert!(refused(|due| due.discord.home = "12".into()));
    }

    #[test]
    fn a_match_s_length_is_from_its_kick_off() {
        // Its first report came late: no length rather than one too short.
        let mut late = won();
        late.kicked_off = false;
        assert_eq!(late.report().unwrap().duration_seconds, None);
        // As long as the site takes, and never less than nothing.
        let mut long = won();
        long.ended_at = long.started_at + time::Duration::hours(3);
        assert_eq!(long.report().unwrap().duration_seconds, Some(7200));
        long.ended_at = long.started_at - time::Duration::seconds(1);
        assert_eq!(long.report().unwrap().duration_seconds, Some(0));
    }

    #[test]
    fn a_forfeit_is_the_series_lost() {
        let forfeited = |best_of, played: &[(i32, i32, &str)], by| {
            let mut due = won();
            due.best_of = best_of;
            due.games = games(played);
            due.wins = outcome::wins(&due.games);
            due.forfeited_by = Some(by);
            let made = due.report().unwrap();
            (
                (made.player1.score, made.player2.score),
                (made.player1.goals, made.player2.goals),
                made.forfeit.unwrap(),
            )
        };
        let goals = |home, away| (Some(home), Some(away));
        // One game: whatever its goals were.
        for (home, away) in [(6, 1), (2, 2), (1, 6), (0, 0)] {
            assert_eq!(
                forfeited(1, &[(home, away, "disconnect")], Side::Away),
                ((1, 0), goals(home, away), "player2".into())
            );
            assert_eq!(
                forfeited(1, &[(home, away, "disconnect")], Side::Home),
                ((0, 1), goals(home, away), "player1".into())
            );
        }
        // Three: the games won before stay, the one broken off is nobody's.
        assert_eq!(
            forfeited(3, &[(0, 1, "normal"), (0, 4, "disconnect")], Side::Away),
            ((2, 1), goals(0, 5), "player2".into())
        );
        assert_eq!(
            forfeited(3, &[(3, 0, "normal"), (0, 4, "disconnect")], Side::Away),
            ((2, 0), goals(3, 4), "player2".into())
        );
        // Nor may the forfeiter have as many as win it.
        assert_eq!(
            forfeited(3, &[(0, 1, "normal"), (0, 1, "normal")], Side::Away).0,
            (2, 1)
        );
    }

    #[test]
    fn goals_the_site_would_refuse_stay_out() {
        let goals = |wins: (i32, i32), played: &[(i32, i32, &str)]| {
            let mut due = won();
            due.wins = Teams {
                home: wins.0,
                away: wins.1,
            };
            due.games = games(played);
            let made = due.report().unwrap();
            (made.player1.goals, made.player2.goals)
        };
        assert_eq!(goals((1, 0), &[(10, 7, "normal")]), (Some(10), Some(7)));
        // A single game its winner did not win by goals.
        assert_eq!(goals((1, 0), &[(7, 10, "normal")]), (None, None));
        assert_eq!(goals((0, 1), &[(2, 2, "normal")]), (None, None));
        // In a series the goals may well be the loser's.
        let series = [(1, 0, "normal"), (0, 9, "normal"), (1, 0, "normal")];
        assert_eq!(goals((2, 1), &series), (Some(2), Some(9)));
        // Too many.
        assert_eq!(goals((1, 0), &[(100, 7, "normal")]), (None, None));
    }

    fn scores(home: i32, away: i32) -> Value {
        json!({"event": "score", "game": {"number": 1, "score": {"home": home, "away": away}}})
    }

    fn plays(home: i32, away: i32, ending: &str) -> Value {
        json!({"event": "game", "game": {
            "number": 1, "score": {"home": home, "away": away},
            "captains": {"home": "mario", "away": "bowser"},
            "stadium": "the_palace", "ending": ending, "seconds": 0,
        }})
    }

    fn ends(cause: &str) -> Value {
        let reason = if cause == "decided" {
            cause
        } else {
            "abandoned"
        };
        json!({"event": "end", "reason": reason, "cause": cause})
    }

    /// A RANKED match of a single game that both games began, and what each
    /// then told of it, in order: its number.
    async fn told(pool: &PgPool, profiles: (i32, i32), reports: &[(Side, Value)]) -> i64 {
        // No two series of a profile begin at once.
        static SERIES: std::sync::atomic::AtomicI64 =
            std::sync::atomic::AtomicI64::new(1_792_000_000);
        let series = SERIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let says = |side: Side, more: &Value| {
            let mut body = start();
            body["best_of"] = json!(1);
            body["rules"] = json!(12345);
            body["series"] = json!(series);
            body["profile_id"] = json!(profiles.0);
            if side == Side::Away {
                body["side"] = json!("away");
                body["profile_id"] = json!(profiles.1);
                body["mii"] = json!("Sam");
                body["opponent_mii"] = json!("Anosch");
            }
            for (key, value) in more.as_object().unwrap() {
                body[key] = value.clone();
            }
            body.to_string()
        };
        let begun = [(Side::Home, json!({})), (Side::Away, json!({}))];
        let mut id = 0;
        for (side, more) in begun.iter().chain(reports) {
            let text = says(*side, more);
            let report = report::Report::parse(text.as_bytes()).unwrap();
            let recorded = reports::record_report(pool, &report, &text, None)
                .await
                .unwrap();
            assert!(id == 0 || recorded.match_id == id, "one match");
            id = recorded.match_id;
        }
        id
    }

    /// A match the away player gave up with these goals: its number.
    async fn given_up(pool: &PgPool, profiles: (i32, i32), (home, away): (i32, i32)) -> i64 {
        told(
            pool,
            profiles,
            &[
                (Side::Away, ends("forfeit")),
                (Side::Home, plays(home, away, "disconnect")),
                (Side::Home, ends("disconnect")),
            ],
        )
        .await
    }

    /// A match the home player won with these goals: its number.
    async fn played_out(pool: &PgPool, profiles: (i32, i32), (home, away): (i32, i32)) -> i64 {
        told(
            pool,
            profiles,
            &[
                (Side::Home, plays(home, away, "normal")),
                (Side::Away, plays(home, away, "normal")),
                (Side::Home, ends("decided")),
                (Side::Away, ends("decided")),
            ],
        )
        .await
    }

    /// Sends what is due to `site`, as each tick does.
    async fn send(site: &'static MarioStrikers, pool: &PgPool) {
        let since = since(pool).await.unwrap().unwrap();
        tick(site, pool, &mut Sends::default(), since)
            .await
            .unwrap();
    }

    #[sqlx::test]
    async fn a_match_goes_with_its_goals_length_and_rules(pool: PgPool) {
        let (birnen, kiki, _) = players(&pool).await;
        let id = played_out(&pool, (birnen, kiki), (10, 7)).await;
        sqlx::query!(
            "UPDATE online_matches SET started_at = ended_at - interval '312.9 seconds'
             WHERE match_id = $1",
            id
        )
        .execute(&pool)
        .await
        .unwrap();
        switched_on(&pool, 60.0).await;
        let (site, sent) = site(vec![taken(true)]).await;
        send(site, &pool).await;
        let sent = sent.lock().unwrap();
        assert_eq!(
            sent[0],
            json!({
                "match_id": sent[0]["match_id"],
                "played_at": sent[0]["played_at"],
                "player1": {"discord_id": BIRNEN, "score": 1, "goals": 10},
                "player2": {"discord_id": KIKI, "score": 0, "goals": 7},
                "duration_seconds": 312,
                "ruleset": "ranked-12345",
            })
        );
    }

    #[sqlx::test]
    async fn every_forfeit_goes_as_a_loss(pool: PgPool) {
        let (birnen, kiki, _) = players(&pool).await;
        // Kiki gives up behind, level, ahead, and before a goal.
        let goals = [(6, 1), (2, 2), (1, 6), (0, 0)];
        for goals in goals {
            given_up(&pool, (birnen, kiki), goals).await;
        }
        switched_on(&pool, 60.0).await;
        let (site, sent) = site(vec![taken(true); goals.len()]).await;
        send(site, &pool).await;
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), goals.len());
        for (report, (home, away)) in sent.iter().zip(goals) {
            assert_eq!(report["forfeit"], "player2");
            assert_eq!(
                (&report["player1"], &report["player2"]),
                (
                    &json!({"discord_id": BIRNEN, "score": 1, "goals": home}),
                    &json!({"discord_id": KIKI, "score": 0, "goals": away}),
                )
            );
        }
    }

    #[sqlx::test]
    async fn forfeits_from_before_the_update_stay_as_they_were(pool: PgPool) {
        let (birnen, kiki, _) = players(&pool).await;
        let behind = given_up(&pool, (birnen, kiki), (6, 1)).await;
        given_up(&pool, (birnen, kiki), (2, 2)).await;
        given_up(&pool, (birnen, kiki), (1, 6)).await;
        sqlx::query!(
            "UPDATE switches SET changed_at = now() WHERE name = $1",
            switches::MARIOSTRIKERS_FORFEITS
        )
        .execute(&pool)
        .await
        .unwrap();
        let since = given_up(&pool, (birnen, kiki), (3, 4)).await;
        switched_on(&pool, 60.0).await;
        let (site, _) = site(vec![taken(true); 2]).await;
        send(site, &pool).await;
        let sent: Vec<i64> = rows(&pool).await.iter().map(|row| row.0).collect();
        assert_eq!(sent, [behind, since]);
    }

    #[sqlx::test]
    async fn a_forfeit_s_goals_are_those_told_last(pool: PgPool) {
        let (birnen, kiki, _) = players(&pool).await;
        let both = (birnen, kiki);
        // The winner's game never says how the game it lost its opponent in
        // stood.
        told(
            &pool,
            both,
            &[
                (Side::Home, scores(1, 0)),
                (Side::Away, scores(1, 0)),
                (Side::Away, scores(1, 1)),
                (Side::Away, ends("forfeit")),
                (Side::Home, ends("disconnect")),
            ],
        )
        .await;
        // Nor was a goal told.
        let quiet = [
            (Side::Away, ends("forfeit")),
            (Side::Home, ends("disconnect")),
        ];
        told(&pool, both, &quiet).await;
        switched_on(&pool, 60.0).await;
        let (site, sent) = site(vec![taken(true); 2]).await;
        send(site, &pool).await;
        let sent = sent.lock().unwrap();
        let goals = |report: usize| {
            ["player1", "player2"].map(|player| sent[report][player].get("goals").cloned())
        };
        assert_eq!(goals(0), [Some(json!(1)), Some(json!(1))]);
        assert_eq!(goals(1), [None, None]);
        assert_eq!(sent[1]["player1"]["score"], 1);
    }

    #[sqlx::test]
    async fn a_report_waiting_since_before_the_update_goes_as_it_was(pool: PgPool) {
        let (birnen, kiki, _) = players(&pool).await;
        let id = played(&pool, (birnen, kiki), "ranked", "finished", (2, 1), 5.0).await;
        let old = json!({
            "match_id": "wfc-2026-11-27-000123", "played_at": "2026-11-27T18:04:11Z",
            "player1": {"discord_id": BIRNEN, "score": 2},
            "player2": {"discord_id": KIKI, "score": 1},
        });
        sqlx::query!(
            "INSERT INTO mariostrikers_reports (online_match_id, report_id, body)
             VALUES ($1, 'wfc-2026-11-27-000123', $2)",
            id,
            old.to_string(),
        )
        .execute(&pool)
        .await
        .unwrap();
        switched_on(&pool, 60.0).await;
        let (site, sent) = site(vec![taken(true)]).await;
        send(site, &pool).await;
        assert_eq!(*sent.lock().unwrap(), [old]);
        assert_eq!(rows(&pool).await, [(id, "sent".into(), None, 1)]);
    }

    /// What the match `id` gave the player with this Discord account.
    async fn gave(pool: &PgPool, player_id: i64, discord_id: &str, id: i64) -> Option<Value> {
        xp_of_match(pool, player_id, discord_id, id).await.unwrap()
    }

    /// The site's answer about a report, with this of its XP.
    fn answered(status: &str, xp: Value) -> (Status, Value) {
        (
            Status::OK,
            json!({"created": true, "report": {"status": status}, "xp": xp}),
        )
    }

    /// When the match's XP is asked for again, in minutes, and how often it
    /// was.
    async fn asked_again(pool: &PgPool) -> (Option<f64>, i32) {
        let row = sqlx::query!(
            r#"SELECT (extract(epoch FROM xp_next_at - now()) / 60)::float8 AS "minutes?", xp_tries
               FROM mariostrikers_reports"#
        )
        .fetch_one(pool)
        .await
        .unwrap();
        (row.minutes.map(f64::round), row.xp_tries)
    }

    /// The match's XP is asked for again now.
    async fn now_due(pool: &PgPool) {
        sqlx::query!(
            "UPDATE mariostrikers_reports SET xp_next_at = now() WHERE xp_next_at IS NOT NULL"
        )
        .execute(pool)
        .await
        .unwrap();
    }

    #[sqlx::test]
    async fn a_player_gets_their_own_side_s_xp_alone(pool: PgPool) {
        let (birnen, kiki, _) = players(&pool).await;
        let id = played_out(&pool, (birnen, kiki), (10, 7)).await;
        switched_on(&pool, 60.0).await;
        let birnens = xp_tests::given(460, (13, 14), 4700);
        let kikis = xp_tests::given(300, (2, 2), 811);
        let answer = json!({"player1": birnens, "player2": kikis});
        let (site, _) = xp_tests::site(move |_| answered("rated", answer.clone())).await;
        send(site, &pool).await;

        let given = gave(&pool, 1, BIRNEN, id).await.unwrap();
        assert_eq!(
            (&given["gained"], &given["level"]),
            (&json!(460), &json!(14))
        );
        let given = gave(&pool, 2, KIKI, id).await.unwrap();
        assert_eq!(
            (&given["gained"], &given["total_xp"]),
            (&json!(300), &json!(811))
        );
        // Nobody else gets any, nor a player who has the profile that played
        // by now.
        assert_eq!(gave(&pool, 3, "329703291980087296", id).await, None);
        sqlx::query!(
            "UPDATE player_wfc_profiles SET player_id = 3 WHERE profile_id = $1",
            birnen
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(gave(&pool, 3, "329703291980087296", id).await, None);
        assert!(gave(&pool, 1, BIRNEN, id).await.is_some());
        assert_eq!(asked_again(&pool).await, (None, 0));
        // Both players' XP now is kept with it: nothing is asked for it.
        for (discord_id, total) in [(BIRNEN, 4700), (KIKI, 811)] {
            let xp = json!(xp_tests::kept(site, discord_id));
            assert_eq!(xp["total_xp"], total);
        }
    }

    #[sqlx::test]
    async fn a_player_without_xp_gets_nothing(pool: PgPool) {
        let (birnen, kiki, _) = players(&pool).await;
        let id = played_out(&pool, (birnen, kiki), (10, 7)).await;
        switched_on(&pool, 60.0).await;
        // XP is on for Birnen alone, the site's tester.
        let answer = json!({"player1": xp_tests::given(460, (1, 2), 460), "player2": null});
        let (site, _) = xp_tests::site(move |_| answered("rated", answer.clone())).await;
        send(site, &pool).await;
        assert!(gave(&pool, 1, BIRNEN, id).await.is_some());
        assert_eq!(gave(&pool, 2, KIKI, id).await, None);
        assert_eq!(xp_tests::kept(site, KIKI), None);
        assert_eq!(asked_again(&pool).await, (None, 0));
    }

    #[sqlx::test]
    async fn xp_still_to_come_is_asked_for_again(pool: PgPool) {
        let (birnen, kiki, _) = players(&pool).await;
        let id = played_out(&pool, (birnen, kiki), (10, 7)).await;
        switched_on(&pool, 60.0).await;
        // The site knows Birnen's at once and still writes Kiki's.
        let said = Arc::new(Mutex::new(json!({
            "player1": xp_tests::given(460, (13, 14), 4700),
            "player2": xp_tests::pending(511),
        })));
        let answers = said.clone();
        let (site, asked) =
            xp_tests::site(move |_| answered("rated", answers.lock().unwrap().clone())).await;
        send(site, &pool).await;
        assert_eq!(gave(&pool, 1, BIRNEN, id).await.unwrap()["gained"], 460);
        let pending = Some(json!({"status": "pending"}));
        assert_eq!(gave(&pool, 2, KIKI, id).await, pending);
        assert_eq!(asked_again(&pool).await, (Some(1.0), 0));
        // Not before its time.
        site.ask_match_xp(&pool).await.unwrap();
        let of_matches = || {
            let asked = asked.lock().unwrap();
            asked
                .iter()
                .filter(|ask| ask.starts_with("GET /api/recharged/v1/matches/wfc-"))
                .count()
        };
        assert_eq!(of_matches(), 0);

        now_due(&pool).await;
        site.ask_match_xp(&pool).await.unwrap();
        assert_eq!(
            (of_matches(), asked_again(&pool).await),
            (1, (Some(2.0), 1))
        );
        // Birnen has played on: what the match gave stays as first told.
        *said.lock().unwrap() = json!({
            "player1": xp_tests::given(460, (13, 14), 5000),
            "player2": xp_tests::given(300, (2, 2), 811),
        });
        now_due(&pool).await;
        site.ask_match_xp(&pool).await.unwrap();
        assert_eq!(asked_again(&pool).await, (None, 2));
        assert_eq!(gave(&pool, 1, BIRNEN, id).await.unwrap()["total_xp"], 4700);
        assert_eq!(gave(&pool, 2, KIKI, id).await.unwrap()["gained"], 300);
        site.ask_match_xp(&pool).await.unwrap();
        assert_eq!(of_matches(), 2);
    }

    #[sqlx::test]
    async fn xp_that_never_comes_is_given_up(pool: PgPool) {
        let (birnen, kiki, _) = players(&pool).await;
        let id = played_out(&pool, (birnen, kiki), (10, 7)).await;
        switched_on(&pool, 60.0).await;
        let (site, _) = xp_tests::site(|_| answered("pending", Value::Null)).await;
        send(site, &pool).await;
        for (asks, minutes) in (0..).zip([1.0, 2.0, 4.0, 8.0, 16.0, 32.0]) {
            assert_eq!(asked_again(&pool).await, (Some(minutes), asks));
            assert_eq!(
                gave(&pool, 1, BIRNEN, id).await.unwrap()["status"],
                "pending"
            );
            now_due(&pool).await;
            site.ask_match_xp(&pool).await.unwrap();
        }
        assert_eq!(asked_again(&pool).await, (None, 6));
        assert_eq!(gave(&pool, 1, BIRNEN, id).await, None);
    }

    #[sqlx::test]
    async fn a_match_the_site_rejects_late_gives_no_xp(pool: PgPool) {
        let (birnen, kiki, _) = players(&pool).await;
        let id = played_out(&pool, (birnen, kiki), (10, 7)).await;
        switched_on(&pool, 60.0).await;
        let status = Arc::new(Mutex::new("pending"));
        let answers = status.clone();
        let (site, _) =
            xp_tests::site(move |_| answered(*answers.lock().unwrap(), Value::Null)).await;
        send(site, &pool).await;
        *status.lock().unwrap() = "rejected";
        now_due(&pool).await;
        site.ask_match_xp(&pool).await.unwrap();
        assert_eq!(asked_again(&pool).await, (None, 1));
        assert_eq!(gave(&pool, 1, BIRNEN, id).await, None);
        let kept = sqlx::query_scalar!("SELECT site_status FROM mariostrikers_reports")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(kept.as_deref(), Some("rejected"));
    }

    #[sqlx::test]
    async fn a_new_level_comes_with_the_title_it_unlocked(pool: PgPool) {
        let (birnen, kiki, _) = players(&pool).await;
        let id = played_out(&pool, (birnen, kiki), (10, 7)).await;
        switched_on(&pool, 60.0).await;
        let answer = json!({
            "player1": xp_tests::given(460, (49, 50), 33560),
            "player2": xp_tests::given(300, (51, 51), 35000),
        });
        let (site, asked) = xp_tests::site(move |ask| {
            if ask.ends_with("/titles") {
                let title = |code: &str, title: &str| {
                    json!({"code": code, "title": title, "title_style": "plain"})
                };
                let titles = [title("beginner", "BEGINNER"), title("xp-level-50", "WARMED UP")];
                return (Status::OK, json!({"selected": "", "titles": titles}));
            }
            answered("rated", answer.clone())
        })
        .await;
        send(site, &pool).await;
        let given = gave(&pool, 1, BIRNEN, id).await.unwrap();
        assert_eq!(given["title"]["title"], "WARMED UP");
        // Kiki reached no level: her titles are not asked for.
        let given = gave(&pool, 2, KIKI, id).await.unwrap();
        assert_eq!(given.get("title"), None);
        let asked = asked.lock().unwrap();
        let titles: Vec<&String> = asked
            .iter()
            .filter(|ask| ask.ends_with("/titles"))
            .collect();
        assert_eq!(
            titles,
            [&format!("GET /api/recharged/v1/players/{BIRNEN}/titles")]
        );
    }

    #[sqlx::test]
    async fn a_match_s_xp_is_pending_until_its_report_is_answered(pool: PgPool) {
        let (birnen, kiki, sam) = players(&pool).await;
        let both = (birnen, kiki);
        let pending = Some(json!({"status": "pending"}));
        switched_on(&pool, 60.0).await;
        // Being played, just over, and its report waiting.
        let playing = told(&pool, both, &[(Side::Home, plays(10, 7, "normal"))]).await;
        assert_eq!(gave(&pool, 1, BIRNEN, playing).await, pending);
        assert_eq!(gave(&pool, 3, "329703291980087296", playing).await, None);
        let id = played_out(&pool, both, (10, 7)).await;
        assert_eq!(gave(&pool, 2, KIKI, id).await, pending);
        queue(&pool, since(&pool).await.unwrap().unwrap())
            .await
            .unwrap();
        assert_eq!(gave(&pool, 2, KIKI, id).await, pending);
        // The site takes none of it.
        for state in ["refused", "failed"] {
            sqlx::query!("UPDATE mariostrikers_reports SET state = $1", state)
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(gave(&pool, 2, KIKI, id).await, None, "{state}");
        }

        // Matches that never go: long over, no winner, against a player
        // without Discord, no RANKED, no match at all.
        for (profiles, mode, state, minutes) in [
            (both, "ranked", "finished", 6.0),
            (both, "ranked", "abandoned", 1.0),
            ((birnen, sam), "ranked", "finished", 1.0),
            (both, "friends", "finished", 1.0),
        ] {
            let id = played(&pool, profiles, mode, state, (2, 0), minutes).await;
            assert_eq!(gave(&pool, 1, BIRNEN, id).await, None, "{mode} {state}");
        }
        assert_eq!(gave(&pool, 1, BIRNEN, 999_999).await, None);
        // Nor any while the reports are switched off.
        let id = played(&pool, both, "ranked", "finished", (2, 0), 1.0).await;
        assert_eq!(gave(&pool, 1, BIRNEN, id).await, pending);
        switches::set(&pool, switches::MARIOSTRIKERS_REPORTS, false, "owner")
            .await
            .unwrap();
        assert_eq!(gave(&pool, 1, BIRNEN, id).await, None);
    }
}
