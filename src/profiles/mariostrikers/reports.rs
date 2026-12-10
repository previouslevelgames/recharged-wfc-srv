//! RANKED results sent to the site (docs/reports.md, "mariostrikers.gg"),
//! whose `POST /matches` takes them for its rating: a RANKED match outside a
//! set between two Discord players, finished with a winner, whose games both
//! said the same rules (`RR`: Recharged 1.2, not the RANKED of older games),
//! from the games' own reports. Every report the site keeps is real (its keys are all live),
//! so nothing goes until an owner switches it on (`MARIOSTRIKERS_REPORTS`),
//! and then only matches that ended since.
//!
//! When a RANKED match finishes ([`wake`]), and once a minute, the matches
//! due become rows of `mariostrikers_reports`, and the rows waiting are sent.
//! The site takes the same report again as the one it has, so a row sent
//! twice (a timeout) changes nothing there.

use std::time::{Duration, Instant};

use reqwest::{StatusCode, header::RETRY_AFTER};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::Notify;
use tracing::{info, warn};

use super::{MarioStrikers, SiteError};
use crate::switches;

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

/// The site's `POST /matches` body.
#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct Report {
    match_id: String,
    /// When the match ended: RFC 3339 in whole seconds, UTC.
    played_at: String,
    player1: Player,
    player2: Player,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct Player {
    discord_id: String,
    /// Games won in the series.
    score: i32,
}

/// The site's answer to a report.
#[derive(Debug, PartialEq)]
enum Answer {
    /// Kept: made now (`201`) or had already (`200`), with its status there.
    Taken {
        created: bool,
        status: Option<String>,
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
        let Some(since) = since else {
            continue;
        };
        if let Err(error) = tick(site, &pool, &mut sends, since).await {
            warn!(%error, "mariostrikers.gg reports: database error");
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

/// Makes the rows of the matches due since `since`: RANKED, finished with a
/// winner who won more games, both sides reported by games of two different
/// Discord players, no set of those two playing then (as leaders or
/// partners) and no game of a co-op set, both sides ended or ended a while
/// ago.
async fn queue(pool: &PgPool, since: OffsetDateTime) -> Result<usize, sqlx::Error> {
    let due = sqlx::query!(
        r#"SELECT DISTINCT ON (m.match_id)
                  m.match_id, m.started_at, m.ended_at AS "ended_at!", m.home_wins, m.away_wins,
                  home_account.external_id AS home_discord, away_account.external_id AS away_discord
           FROM online_matches m
           JOIN online_match_sides home_side ON home_side.match_id = m.match_id AND home_side.side = 'home'
           JOIN online_match_sides away_side ON away_side.match_id = m.match_id AND away_side.side = 'away'
           JOIN player_wfc_profiles home ON home.profile_id = home_side.profile_id
           JOIN player_wfc_profiles away ON away.profile_id = away_side.profile_id
           JOIN player_identities home_account
             ON home_account.player_id = home.player_id AND home_account.provider = 'discord'
           JOIN player_identities away_account
             ON away_account.player_id = away.player_id AND away_account.provider = 'discord'
           WHERE m.mode = 'ranked' AND m.state = 'finished'
             AND home_side.rules = away_side.rules
             AND ((m.winner = 'home' AND m.home_wins > m.away_wins)
                  OR (m.winner = 'away' AND m.away_wins > m.home_wins))
             AND home.player_id <> away.player_id
             AND m.ended_at >= $1
             AND (m.ended_at < now() - make_interval(secs => $2)
                  OR (home_side.reason IS NOT NULL AND away_side.reason IS NOT NULL))
             AND m.ended_at > now() - make_interval(days => $3)
             AND NOT EXISTS (SELECT 1 FROM mariostrikers_reports r WHERE r.online_match_id = m.match_id)
             AND NOT coop_online_match(m.match_id)
             AND NOT EXISTS (
                 SELECT 1 FROM matches s
                 WHERE s.playing_at IS NOT NULL
                   AND home.player_id IN (s.home, s.away, s.home_partner, s.away_partner)
                   AND away.player_id IN (s.home, s.away, s.home_partner, s.away_partner)
                   AND s.playing_at <= m.ended_at
                   AND (s.state = 'accepted' OR s.updated_at >= m.started_at))
           ORDER BY m.match_id"#,
        since,
        SETTLED_SECS,
        MAX_AGE_DAYS as i32,
    )
    .fetch_all(pool)
    .await?;
    let mut made = 0;
    for row in due {
        let Some(report) = report(
            row.match_id,
            row.started_at,
            row.ended_at,
            (&row.home_discord, row.home_wins),
            (&row.away_discord, row.away_wins),
        ) else {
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

/// The report of match `match_id`, none when the site would refuse it.
fn report(
    match_id: i64,
    started_at: OffsetDateTime,
    ended_at: OffsetDateTime,
    (home, home_wins): (&str, i32),
    (away, away_wins): (&str, i32),
) -> Option<Report> {
    let discord =
        |id: &str| (15..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit());
    if !discord(home) || !discord(away) || home == away {
        return None;
    }
    if !(0..=99).contains(&home_wins) || !(0..=99).contains(&away_wins) || home_wins == away_wins {
        return None;
    }
    let ended_at = ended_at
        .to_offset(time::UtcOffset::UTC)
        .replace_nanosecond(0)
        .ok()?;
    Some(Report {
        match_id: format!(
            "wfc-{}-{match_id:06}",
            started_at.to_offset(time::UtcOffset::UTC).date()
        ),
        played_at: ended_at.format(&Rfc3339).ok()?,
        player1: Player {
            discord_id: home.to_owned(),
            score: home_wins,
        },
        player2: Player {
            discord_id: away.to_owned(),
            score: away_wins,
        },
    })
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
            Answer::Taken { created, status } => {
                info!(
                    report = row.report_id,
                    created, "mariostrikers.gg: a RANKED match reported"
                );
                // Its two players' new ELO, as soon as the site has it.
                if let Ok(report) = serde_json::from_str::<Report>(&row.body) {
                    site.rated([report.player1.discord_id, report.player2.discord_id]);
                }
                sqlx::query!(
                    "UPDATE mariostrikers_reports
                     SET state = 'sent', created = $2, site_status = $3, tries = $4, error = NULL,
                         sent_at = now()
                     WHERE online_match_id = $1",
                    row.online_match_id,
                    created,
                    status,
                    tries,
                )
                .execute(pool)
                .await?;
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
        #[derive(Deserialize)]
        struct Stored {
            created: bool,
            report: StoredReport,
        }
        #[derive(Deserialize)]
        struct StoredReport {
            status: Option<String>,
        }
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
            StatusCode::OK | StatusCode::CREATED => match response.json::<Stored>().await {
                Ok(stored) => Answer::Taken {
                    created: stored.created,
                    status: stored.report.status,
                },
                // Kept all the same: a second send says how.
                Err(_) => Answer::Taken {
                    created: status == StatusCode::CREATED,
                    status: None,
                },
            },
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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{Json, Router, http::StatusCode as Status, routing::post};
    use serde_json::{Value, json};

    use super::*;
    use crate::profiles::mariostrikers::Settings;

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
                    score: 2
                },
                Player {
                    discord_id: KIKI.into(),
                    score: 1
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

    #[test]
    fn a_report_is_what_the_site_takes() {
        let started = time::macros::datetime!(2026-11-27 23:59:30.5 +01:00);
        let ended = time::macros::datetime!(2026-11-28 00:10:11.75 +01:00);
        let made = report(123, started, ended, (BIRNEN, 2), (KIKI, 1)).unwrap();
        assert_eq!(made.match_id, "wfc-2026-11-27-000123");
        assert_eq!(made.played_at, "2026-11-27T23:10:11Z");
        assert!(report(1, started, ended, (BIRNEN, 1), (KIKI, 1)).is_none());
        assert!(report(1, started, ended, (BIRNEN, 2), (BIRNEN, 1)).is_none());
        assert!(report(1, started, ended, ("12", 2), (KIKI, 1)).is_none());
    }
}
