//! The matches about to be played (docs/reports.md, "Coming matches"). A
//! series is a match from its first kickoff on, a minute or two after its
//! players chose their captains; Recharged says before that that it comes,
//! so that spectators are there when it begins. Such a match has its number
//! already: its players' `start` reports open it under that number, and what
//! the games stream before them belongs to it. Only matches whose games
//! stream are kept, in memory: one that does not come after all leaves
//! nothing.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use sqlx::PgPool;
use time::OffsetDateTime;

use super::report::{Report, Side, Teams};
use crate::{
    admin::{Playing, PlayingSide},
    profiles::players,
};

/// A match whose games say nothing more is forgotten after this: they left.
/// Loading a match takes a slow computer half a minute.
const KEPT_FOR: Duration = Duration::from_secs(180);

/// How far a coming match is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Both players have their captains; they draft on.
    Captains,
    /// The draft is done: the match loads, and its stream begins.
    Loading,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Captains => "captains",
            Self::Loading => "loading",
        }
    }
}

/// A match about to be played, as its games told of it last.
#[derive(Clone, Debug)]
pub struct ComingMatch {
    pub id: i64,
    /// The phase of the side that is further.
    pub phase: Phase,
    /// When the first side told of it.
    pub since: OffsetDateTime,
    /// The WFC profile and series of each side that told of it.
    pub sides: Teams<Option<(i32, i64)>>,
    pub miis: Teams<String>,
    release: &'static str,
    mode: &'static str,
    best_of: i32,
    captains: Teams<&'static str>,
    sidekicks: Teams<Vec<&'static str>>,
    heard: Instant,
    /// A `start` report opened it: the database has it from then on.
    started: bool,
}

impl ComingMatch {
    fn side_of(&self, profile_id: i32, series: i64) -> Option<Side> {
        Side::BOTH
            .into_iter()
            .find(|&side| *self.sides.get(side) == Some((profile_id, series)))
    }

    /// Whether `report` is its other side's: the same draft names the same
    /// two Miis the other way round.
    fn misses(&self, report: &Report) -> bool {
        let other = self.sides.get(report.side.other());
        self.sides.get(report.side).is_none()
            && other.is_some_and(|(profile_id, _)| profile_id != report.profile_id)
            && self.mode == report.mode
            && *self.miis.get(report.side) == report.mii
            && *self.miis.get(report.side.other()) == report.opponent_mii
    }

    fn take(&mut self, report: &Report, phase: Phase) {
        *self.sides.get_mut(report.side) = Some((report.profile_id, report.series));
        *self.miis.get_mut(report.side) = report.mii.clone();
        *self.miis.get_mut(report.side.other()) = report.opponent_mii.clone();
        self.best_of = report.best_of;
        self.captains = report.captains;
        self.sidekicks = report.sidekicks.clone();
        if phase == Phase::Loading {
            self.phase = phase;
        }
        self.heard = Instant::now();
    }

    fn fresh(&self) -> bool {
        self.heard.elapsed() < KEPT_FOR
    }

    /// It as a match in progress is shown, no goal scored: its players by
    /// name and flag, their captains and the sidekicks they have so far.
    pub async fn playing(&self, pool: &PgPool) -> Result<Playing, sqlx::Error> {
        let profiles: Vec<i32> = [self.sides.home, self.sides.away]
            .into_iter()
            .flatten()
            .map(|(profile_id, _)| profile_id)
            .collect();
        let named = players::named_profiles(pool, &profiles).await?;
        let side = |side: Side| {
            let known = self
                .sides
                .get(side)
                .and_then(|(profile_id, _)| named.get(&profile_id));
            PlayingSide {
                name: known.map_or_else(|| self.miis.get(side).clone(), |(name, _)| name.clone()),
                flag: known.map(|(_, flag)| flag.clone()).unwrap_or_default(),
                captain: (*self.captains.get(side)).to_owned(),
                sidekicks: self
                    .sidekicks
                    .get(side)
                    .iter()
                    .map(|&name| name.to_owned())
                    .collect(),
            }
        };
        Ok(Playing {
            id: self.id,
            mode: self.mode.to_owned(),
            release: self.release.to_owned(),
            best_of: self.best_of,
            started_at: self.since,
            profiles: Teams {
                home: self.sides.home.map(|(profile_id, _)| profile_id),
                away: self.sides.away.map(|(profile_id, _)| profile_id),
            },
            sides: Teams {
                home: side(Side::Home),
                away: side(Side::Away),
            },
            score: Teams { home: 0, away: 0 },
            playing: None,
        })
    }
}

/// The coming matches.
#[derive(Default)]
pub struct Coming {
    matches: Mutex<Vec<ComingMatch>>,
}

impl Coming {
    /// A side says its series comes: `report` as its `start` will be. The
    /// match's number.
    pub async fn say(
        &self,
        pool: &PgPool,
        report: &Report,
        phase: Phase,
    ) -> Result<i64, sqlx::Error> {
        if let Some(id) = self.join(report, phase) {
            return Ok(id);
        }
        // As the database would number it: no other match gets it.
        let id = sqlx::query_scalar!(
            r#"SELECT nextval(pg_get_serial_sequence('online_matches', 'match_id')) AS "id!""#
        )
        .fetch_one(pool)
        .await?;
        // The other side's word may have come meanwhile.
        if let Some(id) = self.join(report, phase) {
            return Ok(id);
        }
        let mut coming = ComingMatch {
            id,
            phase,
            since: OffsetDateTime::now_utc(),
            sides: Teams::default(),
            miis: Teams::default(),
            release: report.release,
            mode: report.mode,
            best_of: report.best_of,
            captains: report.captains,
            sidekicks: Teams::default(),
            heard: Instant::now(),
            started: false,
        };
        coming.take(report, phase);
        self.matches.lock().unwrap().push(coming);
        Ok(id)
    }

    /// `report`'s match, if either side told of it: this side's word on it.
    fn join(&self, report: &Report, phase: Phase) -> Option<i64> {
        let mut matches = self.matches.lock().unwrap();
        matches.retain(ComingMatch::fresh);
        let own = matches
            .iter_mut()
            .find(|coming| coming.side_of(report.profile_id, report.series).is_some());
        if let Some(coming) = own {
            // Its side is known for sure only once the match loads.
            let was = coming.side_of(report.profile_id, report.series)?;
            *coming.sides.get_mut(was) = None;
            coming.take(report, phase);
            return Some(coming.id);
        }
        let other = matches
            .iter_mut()
            .rev()
            .find(|coming| !coming.started && coming.misses(report))?;
        other.take(report, phase);
        Some(other.id)
    }

    /// The series of `profile_id` does not come after all: its match, which
    /// is gone for both.
    pub fn gone(&self, profile_id: i32, series: i64) -> Option<i64> {
        let mut matches = self.matches.lock().unwrap();
        let at = matches
            .iter()
            .position(|coming| !coming.started && coming.side_of(profile_id, series).is_some())?;
        Some(matches.swap_remove(at).id)
    }

    /// The number of the match `report` is of, if a side told that it comes:
    /// its start opens it under this number.
    pub fn number(&self, report: &Report) -> Option<i64> {
        let matches = self.matches.lock().unwrap();
        matches
            .iter()
            .filter(|coming| coming.fresh())
            .find(|coming| {
                coming.side_of(report.profile_id, report.series).is_some() || coming.misses(report)
            })
            .map(|coming| coming.id)
    }

    /// A `start` report opened match `id`: it comes no longer.
    pub fn started(&self, id: i64) {
        let mut matches = self.matches.lock().unwrap();
        if let Some(coming) = matches.iter_mut().find(|coming| coming.id == id) {
            coming.started = true;
        }
    }

    /// The match of `profile_id`'s `series`, which it told of.
    pub fn of(&self, profile_id: i32, series: i64) -> Option<i64> {
        let matches = self.matches.lock().unwrap();
        matches
            .iter()
            .find(|coming| coming.fresh() && coming.side_of(profile_id, series).is_some())
            .map(|coming| coming.id)
    }

    /// The matches that come and did not begin, the first told of first.
    pub fn list(&self) -> Vec<ComingMatch> {
        let matches = self.matches.lock().unwrap();
        matches
            .iter()
            .filter(|coming| coming.fresh() && !coming.started)
            .cloned()
            .collect()
    }

    /// Match `id`, while it comes and did not begin.
    pub fn get(&self, id: i64) -> Option<ComingMatch> {
        self.list().into_iter().find(|coming| coming.id == id)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::reports::report::tests::start;

    /// Anosch (profile 1, home) and Sam (profile 2, away) as they report.
    fn side(profile_id: i32, series: i64) -> Report {
        let mut body = start();
        body["profile_id"] = json!(profile_id);
        body["series"] = json!(series);
        if profile_id == 2 {
            body["side"] = json!("away");
            (body["mii"], body["opponent_mii"]) = (json!("Sam"), json!("Anosch"));
        }
        Report::parse(body.to_string().as_bytes()).unwrap()
    }

    #[sqlx::test]
    async fn two_sides_make_one_match(pool: PgPool) {
        let coming = Coming::default();
        let first = coming
            .say(&pool, &side(1, 100), Phase::Captains)
            .await
            .unwrap();
        // The other side's start finds it before it told of it.
        assert_eq!(coming.number(&side(2, 200)), Some(first));
        assert_eq!(coming.of(2, 200), None);
        let second = coming
            .say(&pool, &side(2, 200), Phase::Captains)
            .await
            .unwrap();
        assert_eq!(first, second);
        assert_eq!(coming.list().len(), 1);
        assert_eq!(coming.list()[0].phase, Phase::Captains);

        // On: the match loads. What the slower side says changes nothing.
        coming
            .say(&pool, &side(2, 200), Phase::Loading)
            .await
            .unwrap();
        coming
            .say(&pool, &side(1, 100), Phase::Captains)
            .await
            .unwrap();
        assert_eq!(coming.get(first).unwrap().phase, Phase::Loading);
        assert_eq!(coming.of(2, 200), Some(first));

        // Their next match is another one.
        coming.started(first);
        assert!(coming.list().is_empty() && coming.get(first).is_none());
        assert_eq!(coming.of(1, 100), Some(first));
        assert_eq!(coming.gone(1, 100), None);
        let next = coming
            .say(&pool, &side(1, 101), Phase::Captains)
            .await
            .unwrap();
        assert!(next > first);
        assert_eq!(coming.gone(1, 101), Some(next));
        assert!(coming.list().is_empty());
    }

    #[sqlx::test]
    async fn others_are_not_its_players(pool: PgPool) {
        let coming = Coming::default();
        let first = coming
            .say(&pool, &side(1, 100), Phase::Captains)
            .await
            .unwrap();
        let mut other = side(2, 200);
        other.opponent_mii = "Kiki".into();
        assert_eq!(coming.number(&other), None);
        let mut own = side(2, 200);
        own.profile_id = 1;
        assert_eq!(coming.number(&own), None);
        let mut friends = side(2, 200);
        friends.mode = if friends.mode == "ranked" {
            "friends"
        } else {
            "ranked"
        };
        assert_ne!(
            coming.say(&pool, &friends, Phase::Captains).await.unwrap(),
            first
        );
        assert_eq!(coming.list().len(), 2);
    }

    /// The draft's sides are the match's only once it loads.
    #[sqlx::test]
    async fn a_side_may_change(pool: PgPool) {
        let coming = Coming::default();
        let id = coming
            .say(&pool, &side(1, 100), Phase::Captains)
            .await
            .unwrap();
        let mut moved = side(1, 100);
        moved.side = Side::Away;
        assert_eq!(coming.say(&pool, &moved, Phase::Loading).await.unwrap(), id);
        let known = coming.get(id).unwrap();
        assert_eq!(known.sides.home, None);
        assert_eq!(known.sides.away, Some((1, 100)));
        assert_eq!(
            (known.miis.home.as_str(), known.miis.away.as_str()),
            ("Sam", "Anosch")
        );
    }
}
