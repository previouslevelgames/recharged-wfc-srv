//! The XP RANKED matches give their players on mariostrikers.gg
//! (docs/profiles.md, "XP"): the site works it out from the reports
//! ([`reports`](super::reports)) and keeps it, and this server passes on what
//! it answers. A player's XP is theirs alone: it goes to that player and to
//! nobody else. So it is no part of a [`Standing`](super::Standing), which
//! everyone sees, a match's is given out by side and never whole, and no log
//! says whose it is.

use std::{
    collections::{BTreeMap, HashMap},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;
use tracing::warn;

use super::{
    Budget, FRESH, Failure, MAX_KEPT, MarioStrikers, RETRY, SITE, is_discord_id,
    reports::{players_of, status_of},
    titles::Title,
};
use crate::{
    reports::report::{Side, Teams},
    switches,
};

/// A player without XP is asked again after this: the site has it switched
/// off for them, and their next login or match says when it no longer is.
const OFF_FRESH: Duration = Duration::from_secs(60 * 60);
/// How long after an answer without a match's XP the site is asked for it
/// again, each time in turn; then no more.
const AGAIN_MINUTES: [f64; 6] = [1.0, 2.0, 4.0, 8.0, 16.0, 32.0];
/// Matches asked for again at most each time.
const BATCH: i64 = 50;
/// A match that ended with no report made yet still gets one for so long.
const DUE_SECS: f64 = 300.0;

/// The XP a player has now, as the site gives it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Xp {
    level: i64,
    max_level: i64,
    xp_in_level: i64,
    /// None at the highest level.
    xp_for_level: Option<i64>,
    total_xp: i64,
    /// Whether their next match gives the day's bonus, and how many more give
    /// double: until the XP day ends.
    daily_bonus_available: bool,
    boosted_matches_left: i64,
    #[serde(with = "time::serde::rfc3339")]
    xp_day_ends_at: OffsetDateTime,
}

/// What a RANKED match gave one of its players.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct MatchXp {
    /// `awarded`, `none` (see `reason`), or [`PENDING`].
    status: String,
    gained: Option<i64>,
    /// What it is made of, by name.
    parts: Option<BTreeMap<String, i64>>,
    /// The rules that halved it.
    #[serde(default)]
    reduced_by: Vec<String>,
    /// Why it is none: `forfeit`, `too_short`, `not_counted`.
    reason: Option<String>,
    level_before: Option<i64>,
    level_after: Option<i64>,
    /// The title the match unlocked, which the site tells only in the
    /// player's titles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<Title>,
    /// Their XP after it.
    #[serde(flatten)]
    now: Xp,
}

/// The [`MatchXp::status`] of XP the site has yet to write.
const PENDING: &str = "pending";

/// What the site's answer about a match says of its players' XP.
#[derive(Debug, PartialEq)]
pub(super) enum OfReport {
    /// None, for good: the site refused the match, or knows no XP.
    Nothing,
    /// Not yet: the match is not rated yet, or its XP could not be read.
    Later,
    /// Each player's (`player1` is the home side), none while XP is off for
    /// that player.
    Sides(Box<Teams<Option<MatchXp>>>),
}

impl OfReport {
    pub(super) fn of(answer: &Value) -> Self {
        let Some(xp) = answer.get("xp") else {
            return Self::Nothing;
        };
        if status_of(answer).as_deref() == Some("rejected") {
            return Self::Nothing;
        }
        if xp.is_null() {
            return Self::Later;
        }
        Self::Sides(Box::new(Teams {
            home: read(&xp["player1"]).flatten(),
            away: read(&xp["player2"]).flatten(),
        }))
    }
}

/// The `xp` of the site's answer about a player: `Some(None)` while XP is off
/// for them, none when the answer has none the server can read.
pub(super) fn of_player(answer: &Value) -> Option<Option<Xp>> {
    read(answer.get("xp")?)
}

/// Reads XP that may be `null`; none when it is something else.
fn read<T: for<'de> Deserialize<'de>>(xp: &Value) -> Option<Option<T>> {
    Option::<T>::deserialize(xp)
        .inspect_err(|error| warn!("mariostrikers.gg: XP the server can't read: {error}"))
        .ok()
}

/// The players' XP as the site answered it last.
#[derive(Default)]
pub(super) struct Cache {
    players: HashMap<String, Kept>,
    asks: Budget,
}

struct Kept {
    /// None while XP is off for the player.
    xp: Option<Xp>,
    /// When the site last answered; none while it only failed.
    answered: Option<Instant>,
    /// The site is asked again from then on.
    until: Instant,
}

impl Kept {
    /// What is kept, while it still holds: the day's bonuses end with the
    /// day.
    fn held(&self) -> Result<Option<Xp>, Unavailable> {
        match &self.xp {
            _ if self.answered.is_none() => Err(Unavailable),
            Some(xp) if xp.xp_day_ends_at <= OffsetDateTime::now_utc() => Err(Unavailable),
            xp => Ok(xp.clone()),
        }
    }
}

/// How long an answer counts: not past the XP day's end.
fn fresh(xp: Option<&Xp>, now: OffsetDateTime) -> Duration {
    xp.map_or(OFF_FRESH, |xp| {
        Duration::try_from(xp.xp_day_ends_at - now)
            .unwrap_or_default()
            .min(FRESH)
    })
}

/// The site can't tell a player's XP now.
#[derive(Debug, PartialEq, Eq)]
pub struct Unavailable;

/// The XP the player of the Discord account `discord_id` has now, for that
/// player alone. None while XP is off for them, without a profile there and
/// without a key: nothing about XP is shown then.
pub async fn xp(discord_id: &str) -> Result<Option<Xp>, Unavailable> {
    match SITE.get() {
        Some(site) if is_discord_id(discord_id) => site.xp_of(discord_id).await,
        _ => Ok(None),
    }
}

/// What the RANKED match `match_id` gave the player `player_id`, who has the
/// Discord account `discord_id`, as JSON for that player alone:
/// `{"status": "pending"}` while it is to come, none when nothing is: it was
/// not theirs or no RANKED match, or the site gives them no XP for it.
pub async fn xp_of_match(
    pool: &PgPool,
    player_id: i64,
    discord_id: &str,
    match_id: i64,
) -> Result<Option<Value>, sqlx::Error> {
    let pending = || Some(json!({ "status": PENDING }));
    let Some(sent) = sqlx::query!(
        "SELECT state, body, home_xp, away_xp, xp_next_at FROM mariostrikers_reports
         WHERE online_match_id = $1",
        match_id,
    )
    .fetch_optional(pool)
    .await?
    else {
        return Ok(report_to_come(pool, player_id, match_id)
            .await?
            .then(pending)
            .flatten());
    };
    // The site gave it to the account the report named. The WFC profile that
    // played may be another player's by now.
    let xp = match players_of(&sent.body) {
        Some(players) if players.home == discord_id => sent.home_xp,
        Some(players) if players.away == discord_id => sent.away_xp,
        _ => return Ok(None),
    };
    Ok(match xp {
        Some(xp) => serde_json::from_str(&xp).ok(),
        None if sent.state == "waiting" || sent.xp_next_at.is_some() => pending(),
        None => None,
    })
}

/// Whether the match `match_id` of the player `player_id` may still be
/// reported to the site: it is being played, or just ended with a winner.
async fn report_to_come(pool: &PgPool, player_id: i64, match_id: i64) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (
               SELECT 1 FROM online_matches m
               JOIN online_match_sides side ON side.match_id = m.match_id
               JOIN player_wfc_profiles bound ON bound.profile_id = side.profile_id
               WHERE m.match_id = $1 AND bound.player_id = $2 AND m.mode = 'ranked'
                 AND (m.state = 'in_progress'
                      OR (m.ended_at > now() - make_interval(secs => $3)
                          AND EXISTS (SELECT 1 FROM ranked_decided r
                                      WHERE r.match_id = m.match_id)))
                 AND EXISTS (SELECT 1 FROM switches WHERE name = $4 AND enabled)
           ) AS "to_come!""#,
        match_id,
        player_id,
        DUE_SECS,
        switches::MARIOSTRIKERS_REPORTS,
    )
    .fetch_one(pool)
    .await
}

impl MarioStrikers {
    /// [`xp`]: as kept while that is fresh, else as the site answers.
    async fn xp_of(&self, discord_id: &str) -> Result<Option<Xp>, Unavailable> {
        let began = Instant::now();
        {
            let mut cache = self.xp.lock().unwrap();
            let kept = cache
                .players
                .get(discord_id)
                .map(|kept| (began < kept.until, kept.held()));
            match kept {
                Some((true, held)) => return held,
                kept if !cache.asks.take(began) => {
                    return kept.map_or(Err(Unavailable), |(_, held)| held);
                }
                _ => {}
            }
        }
        match self.ask_xp(discord_id).await {
            Ok(xp) => Ok(self.keep_xp(discord_id, xp, began)),
            Err(failure) => {
                let wait = match failure {
                    Failure::Wait(wait) => {
                        self.pause_xp(wait);
                        wait
                    }
                    Failure::Other(error) => {
                        warn!("mariostrikers.gg: no XP for a player: {error}");
                        RETRY
                    }
                };
                // What was kept until now stays.
                let now = Instant::now();
                let mut cache = self.xp.lock().unwrap();
                cache.make_room(now);
                let kept = cache.players.entry(discord_id.to_owned()).or_insert(Kept {
                    xp: None,
                    answered: None,
                    until: now,
                });
                kept.until = kept.until.max(now + wait);
                kept.held()
            }
        }
    }

    /// The site's `GET /players/{discord_id}/xp`.
    async fn ask_xp(&self, discord_id: &str) -> Result<Option<Xp>, Failure> {
        let path = format!("api/recharged/v1/players/{discord_id}/xp");
        let Some(answer) = self.get::<Value>(&path, true).await? else {
            // No profile there: no XP either.
            return Ok(None);
        };
        of_player(&answer).ok_or_else(|| Failure::Other(format!("{path}: no XP in the answer")))
    }

    /// Keeps `xp` as what the player of `discord_id` has now, from an answer
    /// asked for at `began`: what is kept then, which is a newer answer's when
    /// one came since.
    pub(super) fn keep_xp(&self, discord_id: &str, xp: Option<Xp>, began: Instant) -> Option<Xp> {
        let now = Instant::now();
        let mut cache = self.xp.lock().unwrap();
        if let Some(kept) = cache.players.get(discord_id)
            && kept.answered.is_some_and(|answered| answered > began)
        {
            return kept.xp.clone();
        }
        cache.make_room(now);
        cache.players.insert(
            discord_id.to_owned(),
            Kept {
                xp: xp.clone(),
                answered: Some(now),
                until: now + fresh(xp.as_ref(), OffsetDateTime::now_utc()),
            },
        );
        xp
    }

    /// The site asked to wait: nobody's XP is asked for until then.
    fn pause_xp(&self, wait: Duration) {
        self.xp.lock().unwrap().asks.paused_until = Some(Instant::now() + wait);
    }

    /// Keeps what an answer about the match `match_id`, asked for at `began`,
    /// said of its `players`' XP: what each has now, and with the match's
    /// report what it gave each, once the site has written it. Until then the
    /// site is asked again ([`Self::ask_match_xp`]); `asked` is how often it
    /// was.
    pub(super) async fn keep_match_xp(
        &self,
        pool: &PgPool,
        match_id: i64,
        players: &Teams<String>,
        said: OfReport,
        asked: usize,
        began: Instant,
    ) -> Result<(), sqlx::Error> {
        let mut to_come = said == OfReport::Later;
        let mut given = Teams::default();
        if let OfReport::Sides(mut sides) = said {
            for side in Side::BOTH {
                let discord_id = players.get(side);
                let xp = sides.get_mut(side).take();
                self.keep_xp(discord_id, xp.as_ref().map(|xp| xp.now.clone()), began);
                match xp {
                    Some(xp) if xp.status == PENDING => to_come = true,
                    Some(mut xp) => {
                        xp.title = self.unlocked(discord_id, &xp).await;
                        *given.get_mut(side) =
                            Some(serde_json::to_string(&xp).expect("XP is JSON"));
                    }
                    None => {}
                }
            }
        }
        let wait = AGAIN_MINUTES
            .get(asked)
            .filter(|_| to_come)
            .map(|minutes| minutes * 60.0);
        sqlx::query!(
            "UPDATE mariostrikers_reports
             SET home_xp = coalesce(home_xp, $2), away_xp = coalesce(away_xp, $3), xp_tries = $4,
                 xp_next_at = now() + make_interval(secs => $5::float8)
             WHERE online_match_id = $1",
            match_id,
            given.home,
            given.away,
            asked as i32,
            wait,
        )
        .execute(pool)
        .await?;
        Ok(())
    }

    /// The title a match unlocked for the player of `discord_id`: their first
    /// XP and some of the levels give one. None also when the site does not
    /// tell.
    async fn unlocked(&self, discord_id: &str, xp: &MatchXp) -> Option<Title> {
        if !xp.leveled_up() && !xp.first() {
            return None;
        }
        let titles = self.titles(discord_id).await.ok()?;
        titles.titles.into_iter().find(|title| xp.gave(title))
    }

    /// Asks the site again for the XP matches gave, of those whose last answer
    /// did not have it yet.
    pub(super) async fn ask_match_xp(&self, pool: &PgPool) -> Result<(), sqlx::Error> {
        let waiting = sqlx::query!(
            "SELECT online_match_id, report_id, body, xp_tries FROM mariostrikers_reports
             WHERE xp_next_at <= now() ORDER BY xp_next_at LIMIT $1",
            BATCH,
        )
        .fetch_all(pool)
        .await?;
        for row in waiting {
            let began = Instant::now();
            if !self.xp.lock().unwrap().asks.take(began) {
                return Ok(());
            }
            let path = format!("api/recharged/v1/matches/{}", row.report_id);
            let said = match self.get::<Value>(&path, true).await {
                Ok(Some(stored)) => {
                    sqlx::query!(
                        "UPDATE mariostrikers_reports SET site_status = coalesce($2, site_status)
                         WHERE online_match_id = $1",
                        row.online_match_id,
                        status_of(&stored),
                    )
                    .execute(pool)
                    .await?;
                    OfReport::of(&stored)
                }
                Ok(None) => OfReport::Nothing,
                Err(Failure::Wait(wait)) => {
                    self.pause_xp(wait);
                    return Ok(());
                }
                Err(Failure::Other(error)) => {
                    warn!("mariostrikers.gg: no XP for a match: {error}");
                    OfReport::Later
                }
            };
            let players = players_of(&row.body).unwrap_or_default();
            let asked = usize::try_from(row.xp_tries).unwrap_or_default() + 1;
            self.keep_match_xp(pool, row.online_match_id, &players, said, asked, began)
                .await?;
        }
        Ok(())
    }
}

impl MatchXp {
    fn leveled_up(&self) -> bool {
        self.level_after > self.level_before
    }

    /// Whether it is the player's first XP: all they have is this match's.
    fn first(&self) -> bool {
        self.gained
            .is_some_and(|gained| gained > 0 && gained == self.now.total_xp)
    }

    /// Whether `title` is one this match unlocked. A player has the title of
    /// the highest level that gave one, `xp-level-50`, the first of them with
    /// their first XP.
    fn gave(&self, title: &Title) -> bool {
        let level = title
            .code
            .strip_prefix("xp-level-")
            .and_then(|level| level.parse().ok());
        level.is_some_and(|level: i64| {
            Some(level) <= self.level_after && (self.first() || Some(level) > self.level_before)
        })
    }
}

impl Cache {
    /// Room for one more player.
    fn make_room(&mut self, now: Instant) {
        if self.players.len() < MAX_KEPT {
            return;
        }
        self.players.retain(|_, kept| kept.until > now);
        if self.players.len() >= MAX_KEPT {
            self.players.clear();
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{
        Json, Router,
        http::{Method, StatusCode, Uri},
    };

    use super::*;
    use crate::profiles::mariostrikers::Settings;

    const PLAYER: &str = "330705166703525888";

    /// A site of our own: it answers each ask, `GET /api/...`, as `answer`
    /// says, and keeps what it was asked.
    pub async fn site(
        answer: impl Fn(&str) -> (StatusCode, Value) + Clone + Send + Sync + 'static,
    ) -> (&'static MarioStrikers, Arc<Mutex<Vec<String>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let kept = asked.clone();
        let app = Router::new().fallback(move |method: Method, uri: Uri| {
            let ask = format!("{method} {}", uri.path());
            let (status, body) = answer(&ask);
            kept.lock().unwrap().push(ask);
            async move { (status, Json(body)) }
        });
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
        (Box::leak(Box::new(site)), asked)
    }

    /// The XP kept for `discord_id`.
    pub fn kept(site: &MarioStrikers, discord_id: &str) -> Option<Xp> {
        let cache = site.xp.lock().unwrap();
        let kept = cache.players.get(discord_id).expect("kept");
        assert!(kept.answered.is_some());
        kept.xp.clone()
    }

    /// The site's XP object, of a day that is not over yet.
    fn now(level: i64, total: i64) -> Value {
        let ends = OffsetDateTime::now_utc() + time::Duration::hours(6);
        json!({
            "level": level, "max_level": 999, "xp_in_level": 40, "xp_for_level": 350,
            "total_xp": total, "daily_bonus_available": false, "boosted_matches_left": 2,
            "xp_day_ends_at": ends.format(&time::format_description::well_known::Rfc3339).unwrap(),
        })
    }

    /// A side of a match that gave `gained`.
    pub fn given(gained: i64, (before, after): (i64, i64), total: i64) -> Value {
        let mut side = now(after, total);
        let more = json!({
            "status": "awarded", "gained": gained,
            "parts": {"match": 30, "goals": 100, "win": 50, "boost": 180, "reduction": 0,
                      "daily_bonus": 100},
            "reduced_by": [], "reason": null, "level_before": before, "level_after": after,
        });
        side.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        side
    }

    /// A side whose XP the site has yet to write.
    pub fn pending(total: i64) -> Value {
        let mut side = given(0, (0, 0), total);
        for unknown in ["gained", "parts", "level_before", "level_after"] {
            side[unknown] = Value::Null;
        }
        side["status"] = json!(PENDING);
        side
    }

    #[test]
    fn the_player_is_answered_what_the_site_answered() {
        let of_player_now = json!({"xp": {
            "level": 13, "max_level": 999, "xp_in_level": 40, "xp_for_level": 350,
            "total_xp": 4240, "daily_bonus_available": true, "boosted_matches_left": 3,
            "xp_day_ends_at": "2026-12-10T00:00:00.000Z",
        }});
        let mut expected = of_player_now["xp"].clone();
        expected["xp_day_ends_at"] = json!("2026-12-10T00:00:00Z");
        assert_eq!(json!(of_player(&of_player_now).unwrap()), expected);

        // The highest level has no next one.
        let mut highest = of_player_now.clone();
        highest["xp"]["xp_for_level"] = Value::Null;
        let highest = of_player(&highest).unwrap().unwrap();
        assert_eq!(json!(highest)["xp_for_level"], Value::Null);

        // A match's side, as the site's contract has it.
        let mut side = expected.clone();
        let more = json!({
            "status": "none", "gained": 0, "parts": null, "reduced_by": ["same_opponent"],
            "reason": "forfeit", "level_before": 13, "level_after": 13,
        });
        side.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let read: MatchXp = serde_json::from_value(side.clone()).unwrap();
        assert_eq!(json!(read), side);
        assert_eq!(read.now, of_player(&of_player_now).unwrap().unwrap());
        // As kept with the match's report.
        let kept: MatchXp = serde_json::from_str(&json!(read).to_string()).unwrap();
        assert_eq!(kept, read);
    }

    #[test]
    fn no_xp_is_told_from_xp_switched_off() {
        // A site without XP says nothing of it, and one that changed what it
        // says is not taken for XP switched off.
        assert_eq!(of_player(&json!({"player": {}})), None);
        assert_eq!(of_player(&json!({"xp": {"level": "13"}})), None);
        assert_eq!(of_player(&json!({"xp": null})), Some(None));
    }

    #[test]
    fn an_answer_says_a_match_s_xp_now_later_or_never() {
        let of = |status: &str, xp: Option<Value>| {
            let mut answer = json!({"report": {"status": status}});
            if let Some(xp) = xp {
                answer["xp"] = xp;
            }
            OfReport::of(&answer)
        };
        assert_eq!(of("rated", None), OfReport::Nothing);
        assert_eq!(of("rejected", Some(Value::Null)), OfReport::Nothing);
        assert_eq!(of("pending", Some(Value::Null)), OfReport::Later);
        assert_eq!(of("rated", Some(Value::Null)), OfReport::Later);
        let sides = of(
            "rated",
            Some(json!({"player1": null, "player2": given(300, (2, 2), 811)})),
        );
        let OfReport::Sides(sides) = sides else {
            panic!("{sides:?}");
        };
        assert_eq!(sides.home, None);
        assert_eq!(sides.away.unwrap().gained, Some(300));
        // An answer that could not be read at all, after a report was taken.
        assert_eq!(OfReport::of(&Value::Null), OfReport::Nothing);
    }

    #[test]
    fn a_match_unlocks_the_title_of_the_levels_it_gave() {
        let gave = |gained, levels, total, code: &str| {
            let xp: MatchXp = serde_json::from_value(given(gained, levels, total)).unwrap();
            let title = Title {
                code: code.into(),
                ..Title::default()
            };
            (xp.leveled_up() || xp.first()) && xp.gave(&title)
        };
        // The first XP gives the first, also when it is worth a level.
        assert!(gave(160, (1, 1), 160, "xp-level-1"));
        assert!(gave(460, (1, 2), 460, "xp-level-1"));
        assert!(!gave(160, (1, 1), 320, "xp-level-1"));
        assert!(!gave(460, (1, 2), 620, "xp-level-1"));
        // A level that has one, reached or passed.
        assert!(gave(460, (49, 50), 33560, "xp-level-50"));
        assert!(gave(460, (49, 51), 33560, "xp-level-50"));
        assert!(!gave(460, (50, 51), 33560, "xp-level-50"));
        assert!(!gave(460, (49, 49), 33560, "xp-level-50"));
        assert!(!gave(460, (49, 50), 33560, "xp-level-100"));
        assert!(!gave(460, (49, 50), 33560, "tournament-winner"));
        assert!(!gave(460, (49, 50), 33560, "xp-level-fifty"));
    }

    #[test]
    fn an_answer_counts_no_longer_than_its_day() {
        let xp = |ends: OffsetDateTime| {
            let mut xp = now(13, 4240);
            xp["xp_day_ends_at"] = json!(
                ends.format(&time::format_description::well_known::Rfc3339)
                    .unwrap()
            );
            serde_json::from_value::<Xp>(xp).unwrap()
        };
        let midnight = time::macros::datetime!(2026-12-10 00:00:00 UTC);
        let noon = midnight - time::Duration::hours(12);
        assert_eq!(fresh(Some(&xp(midnight)), noon), FRESH);
        let late = midnight - time::Duration::seconds(20);
        assert_eq!(fresh(Some(&xp(midnight)), late), Duration::from_secs(20));
        assert_eq!(fresh(Some(&xp(midnight)), midnight), Duration::ZERO);
        assert_eq!(fresh(None, noon), OFF_FRESH);
    }

    /// As if what is kept for the player had been for long.
    fn grown_old(site: &MarioStrikers) {
        let mut cache = site.xp.lock().unwrap();
        cache.players.get_mut(PLAYER).unwrap().until = Instant::now();
    }

    #[tokio::test]
    async fn a_player_s_xp_is_asked_for_when_it_is_old() {
        let answers = Arc::new(Mutex::new((StatusCode::OK, json!({"xp": now(13, 4240)}))));
        let next = answers.clone();
        let (site, asked) = site(move |_| next.lock().unwrap().clone()).await;
        let total = |xp: Result<Option<Xp>, Unavailable>| xp.map(|xp| xp.map(|xp| xp.total_xp));
        for _ in 0..3 {
            assert_eq!(total(site.xp_of(PLAYER).await), Ok(Some(4240)));
        }
        let ask = format!("GET /api/recharged/v1/players/{PLAYER}/xp");
        assert_eq!(*asked.lock().unwrap(), [ask]);

        // While the site fails, what it answered last stays, and it is not
        // asked again at once.
        *answers.lock().unwrap() = (StatusCode::INTERNAL_SERVER_ERROR, json!({}));
        grown_old(site);
        for _ in 0..2 {
            assert_eq!(total(site.xp_of(PLAYER).await), Ok(Some(4240)));
        }
        assert_eq!(asked.lock().unwrap().len(), 2);
        // But not past its day: the bonuses are another day's.
        site.xp.lock().unwrap().players.get_mut(PLAYER).unwrap().xp = Some(Xp {
            xp_day_ends_at: OffsetDateTime::now_utc(),
            ..kept(site, PLAYER).unwrap()
        });
        assert_eq!(total(site.xp_of(PLAYER).await), Err(Unavailable));

        *answers.lock().unwrap() = (StatusCode::OK, json!({"xp": now(14, 4700)}));
        grown_old(site);
        assert_eq!(total(site.xp_of(PLAYER).await), Ok(Some(4700)));
        // Switched off for them, or no profile there: nothing to show, which
        // is no failure.
        for off in [
            (StatusCode::OK, json!({"xp": null})),
            (StatusCode::NOT_FOUND, json!({"code": "PLAYER_NOT_FOUND"})),
        ] {
            *answers.lock().unwrap() = off;
            grown_old(site);
            assert_eq!(total(site.xp_of(PLAYER).await), Ok(None));
        }
    }

    #[tokio::test]
    async fn xp_the_site_never_told_is_unavailable() {
        let (site, asked) = site(|_| (StatusCode::BAD_GATEWAY, json!({}))).await;
        for _ in 0..2 {
            assert_eq!(site.xp_of(PLAYER).await, Err(Unavailable));
        }
        assert_eq!(asked.lock().unwrap().len(), 1, "once a minute");
        // Asked to wait, nobody's is asked for.
        site.pause_xp(Duration::from_secs(60));
        assert_eq!(site.xp_of("195905866527014912").await, Err(Unavailable));
        assert_eq!(asked.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_older_answer_never_replaces_a_newer() {
        let (site, _) = site(|_| (StatusCode::OK, json!({"xp": null}))).await;
        let any: Xp = serde_json::from_value(now(13, 0)).unwrap();
        let xp = |total_xp| Xp {
            total_xp,
            ..any.clone()
        };
        // The profile page asks, and a match's answer comes before its own.
        let asked = Instant::now();
        site.keep_xp(PLAYER, Some(xp(4700)), Instant::now());
        assert_eq!(site.keep_xp(PLAYER, Some(xp(4240)), asked), Some(xp(4700)));
        assert_eq!(kept(site, PLAYER), Some(xp(4700)));
        assert_eq!(site.keep_xp(PLAYER, None, Instant::now()), None);
        assert_eq!(kept(site, PLAYER), None);
    }
}
