//! Games kept for a match (docs/profiles.md, "Meeting in RANKED"): once a
//! match between two players is accepted, each player's game says it is
//! ready, logged in to WFC as one of the player's profiles. A ranked search
//! by a ready game then lists only the other one, as soon as it is ready
//! too, and nobody else's search lists either of them, whichever releases
//! the two games are: Recharged plays a match between two by the European
//! one's rules.
//!
//! Readiness lives in memory and lasts [`READY_TTL`]: the port says it again
//! while the game is online, so a game that went away stops being kept.
//!
//! A player has one game in a match: when another of their games (another
//! WFC profile) says it is ready while the first still is, the newer one
//! takes the side. The one it replaced stays kept, seeing nobody and seen by
//! nobody, and is told so each time it says it is ready, until it stops.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use serde::Serialize;

/// How long a game stays ready without saying it again.
pub const READY_TTL: Duration = Duration::from_secs(30);

/// The ready games of each match, by match.
#[derive(Default)]
pub struct Pairings {
    matches: Mutex<HashMap<i64, Sides>>,
}

/// A match's ready game of each side, and the games of each side's player
/// that another of their games replaced.
#[derive(Default)]
struct Sides {
    ready: [Option<Ready>; 2],
    replaced: [Vec<Ready>; 2],
}

impl Sides {
    fn live(&self, now: Instant) -> bool {
        self.ready
            .iter()
            .flatten()
            .chain(self.replaced.iter().flatten())
            .any(|ready| ready.live(now))
    }
}

#[derive(Clone)]
struct Ready {
    profile_id: i32,
    /// The release, `R4QE` or `R4QP`.
    game: String,
    at: Instant,
}

impl Ready {
    fn live(&self, now: Instant) -> bool {
        now.duration_since(self.at) < READY_TTL
    }
}

/// How a match's games stand.
#[derive(Debug, PartialEq)]
pub enum Pairing {
    /// The opponent's game is not ready.
    Waiting,
    /// Both are: they find each other in RANKED.
    Paired,
    /// Another game of this player took its side: this one plays no part.
    Replaced,
}

/// A match's games as they stand, for diagnosing (`/admin`).
#[derive(Debug, Serialize)]
pub struct View {
    /// `paired` or `waiting`.
    pub pairing: &'static str,
    /// The challenger's side, then the challenged's.
    pub sides: [SideView; 2],
}

#[derive(Debug, Default, Serialize)]
pub struct SideView {
    pub ready: Option<GameView>,
    /// Games another game of the same player replaced.
    pub replaced: Vec<GameView>,
}

#[derive(Debug, Serialize)]
pub struct GameView {
    pub profile_id: i32,
    pub game: String,
    /// Seconds since it last said it is ready.
    pub said_ready_secs_ago: f64,
    /// Whether that was within [`READY_TTL`].
    pub live: bool,
}

/// Whom a ranked search may find.
#[derive(Debug, PartialEq)]
pub enum Visible {
    /// The searcher is in no match: every game but those kept for one.
    Everyone,
    /// The searcher's opponent, who is ready too.
    Only(i32),
    /// Nobody yet: the opponent is not ready, or can't be played.
    Nobody,
}

impl Pairings {
    /// `profile_id`, a game of `game`, side `side` (0 the challenger, 1 the
    /// challenged) of `match_id`, is ready.
    pub fn ready(&self, match_id: i64, side: usize, profile_id: i32, game: &str) -> Pairing {
        let now = Instant::now();
        let mut matches = self.matches.lock().unwrap();
        matches.retain(|_, sides| sides.live(now));
        // A profile is kept for one match at a time.
        for (other, sides) in matches.iter_mut() {
            if *other != match_id {
                for slot in sides.ready.iter_mut() {
                    if slot
                        .as_ref()
                        .is_some_and(|ready| ready.profile_id == profile_id)
                    {
                        *slot = None;
                    }
                }
                for replaced in sides.replaced.iter_mut() {
                    replaced.retain(|ready| ready.profile_id != profile_id);
                }
            }
        }
        let sides = matches.entry(match_id).or_default();
        let ready = Ready {
            profile_id,
            game: game.to_owned(),
            at: now,
        };
        sides.replaced[side].retain(|ready| ready.live(now));
        if let Some(replaced) = sides.replaced[side]
            .iter_mut()
            .find(|replaced| replaced.profile_id == profile_id)
        {
            *replaced = ready;
            return Pairing::Replaced;
        }
        if let Some(current) = sides.ready[side]
            .take()
            .filter(|current| current.profile_id != profile_id && current.live(now))
        {
            sides.replaced[side].push(current);
        }
        sides.ready[side] = Some(ready);
        pairing(&sides.ready, now)
    }

    /// The player of side `side` took back Ready to play! for `match_id`:
    /// their game is not ready until it says so again.
    pub fn unready(&self, match_id: i64, side: usize) {
        let mut matches = self.matches.lock().unwrap();
        if let Some(sides) = matches.get_mut(&match_id) {
            sides.ready[side] = None;
            if sides.ready.iter().all(Option::is_none) && sides.replaced.iter().all(Vec::is_empty) {
                matches.remove(&match_id);
            }
        }
    }

    /// The match `match_id` ended: its games are no longer kept.
    pub fn end(&self, match_id: i64) {
        self.matches.lock().unwrap().remove(&match_id);
    }

    /// [`Self::end`] for each of `match_ids`.
    pub fn end_all(&self, match_ids: impl IntoIterator<Item = i64>) {
        let mut matches = self.matches.lock().unwrap();
        for match_id in match_ids {
            matches.remove(&match_id);
        }
    }

    /// How the games of `match_id` stand.
    pub fn pairing(&self, match_id: i64) -> Pairing {
        let now = Instant::now();
        let matches = self.matches.lock().unwrap();
        matches
            .get(&match_id)
            .map_or(Pairing::Waiting, |sides| pairing(&sides.ready, now))
    }

    /// Whom a ranked search by `profile_id` may find.
    pub fn visible_to(&self, profile_id: i32) -> Visible {
        let now = Instant::now();
        let matches = self.matches.lock().unwrap();
        for sides in matches.values() {
            for side in 0..2 {
                if sides.ready[side]
                    .as_ref()
                    .is_some_and(|ready| ready.profile_id == profile_id && ready.live(now))
                {
                    return match (&sides.ready[1 - side], pairing(&sides.ready, now)) {
                        (Some(other), Pairing::Paired) => Visible::Only(other.profile_id),
                        _ => Visible::Nobody,
                    };
                }
                if sides.replaced[side]
                    .iter()
                    .any(|ready| ready.profile_id == profile_id && ready.live(now))
                {
                    return Visible::Nobody;
                }
            }
        }
        Visible::Everyone
    }

    /// How the games of `match_id` stand, for diagnosing.
    pub fn view(&self, match_id: i64) -> View {
        let now = Instant::now();
        let matches = self.matches.lock().unwrap();
        let game = |ready: &Ready| GameView {
            profile_id: ready.profile_id,
            game: ready.game.clone(),
            said_ready_secs_ago: now.duration_since(ready.at).as_secs_f64(),
            live: ready.live(now),
        };
        let Some(sides) = matches.get(&match_id) else {
            return View {
                pairing: "waiting",
                sides: Default::default(),
            };
        };
        View {
            pairing: match pairing(&sides.ready, now) {
                Pairing::Paired => "paired",
                Pairing::Waiting | Pairing::Replaced => "waiting",
            },
            sides: [0, 1].map(|side| SideView {
                ready: sides.ready[side].as_ref().map(game),
                replaced: sides.replaced[side].iter().map(game).collect(),
            }),
        }
    }

    /// Whether `profile_id`'s game is kept for a match.
    pub fn kept(&self, profile_id: i32) -> bool {
        self.visible_to(profile_id) != Visible::Everyone
    }

    /// The match `profile_id`'s game is kept for, if it is: its ranked
    /// search and the match it finds are that set's, not RANKED.
    pub fn set_of(&self, profile_id: i32) -> Option<i64> {
        let now = Instant::now();
        let matches = self.matches.lock().unwrap();
        matches
            .iter()
            .find(|(_, sides)| {
                sides
                    .ready
                    .iter()
                    .flatten()
                    .chain(sides.replaced.iter().flatten())
                    .any(|ready| ready.profile_id == profile_id && ready.live(now))
            })
            .map(|(&match_id, _)| match_id)
    }
}

fn pairing(sides: &[Option<Ready>; 2], now: Instant) -> Pairing {
    match sides {
        [Some(home), Some(away)] if home.live(now) && away.live(now) => Pairing::Paired,
        _ => Pairing::Waiting,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_ready_games_see_only_each_other() {
        let pairings = Pairings::default();
        assert_eq!(pairings.visible_to(1), Visible::Everyone);

        assert_eq!(pairings.ready(7, 0, 1, "R4QE"), Pairing::Waiting);
        assert_eq!(pairings.visible_to(1), Visible::Nobody);
        assert!(pairings.kept(1));
        assert_eq!(pairings.pairing(7), Pairing::Waiting);

        assert_eq!(pairings.ready(7, 1, 2, "R4QE"), Pairing::Paired);
        assert_eq!(pairings.pairing(7), Pairing::Paired);
        assert_eq!(pairings.visible_to(1), Visible::Only(2));
        assert_eq!(pairings.visible_to(2), Visible::Only(1));
        assert_eq!(pairings.visible_to(3), Visible::Everyone);

        pairings.end(7);
        assert_eq!(pairings.visible_to(1), Visible::Everyone);
        assert!(!pairings.kept(2));
    }

    #[test]
    fn a_game_taken_back_is_not_ready() {
        let pairings = Pairings::default();
        pairings.ready(7, 0, 1, "R4QE");
        pairings.unready(7, 0);
        assert_eq!(pairings.visible_to(1), Visible::Everyone);
        assert_eq!(pairings.ready(7, 1, 2, "R4QE"), Pairing::Waiting);
        assert_eq!(pairings.ready(7, 0, 1, "R4QE"), Pairing::Paired);
        pairings.unready(7, 1);
        assert_eq!(pairings.pairing(7), Pairing::Waiting);
        assert_eq!(pairings.visible_to(1), Visible::Nobody);
    }

    #[test]
    fn two_releases_are_paired() {
        let pairings = Pairings::default();
        pairings.ready(7, 0, 1, "R4QE");
        assert_eq!(pairings.ready(7, 1, 2, "R4QP"), Pairing::Paired);
        assert_eq!(pairings.visible_to(1), Visible::Only(2));
        assert_eq!(pairings.visible_to(2), Visible::Only(1));
    }

    #[test]
    fn a_players_newer_game_takes_the_side() {
        let pairings = Pairings::default();
        // Mario's first game (profile 1) is ready, then his second (3).
        assert_eq!(pairings.ready(7, 0, 1, "R4QE"), Pairing::Waiting);
        assert_eq!(pairings.ready(7, 1, 2, "R4QE"), Pairing::Paired);
        assert_eq!(pairings.ready(7, 0, 3, "R4QE"), Pairing::Paired);
        assert_eq!(pairings.visible_to(2), Visible::Only(3));
        assert_eq!(pairings.visible_to(3), Visible::Only(2));
        // The first sees nobody, nobody else's search finds it, and it can't
        // take the side back.
        assert_eq!(pairings.visible_to(1), Visible::Nobody);
        assert!(pairings.kept(1));
        assert_eq!(pairings.ready(7, 0, 1, "R4QE"), Pairing::Replaced);
        assert_eq!(pairings.visible_to(2), Visible::Only(3));
        assert_eq!(pairings.ready(7, 0, 3, "R4QE"), Pairing::Paired);
        let view = pairings.view(7);
        assert_eq!(view.pairing, "paired");
        assert_eq!(view.sides[0].ready.as_ref().unwrap().profile_id, 3);
        assert_eq!(view.sides[0].replaced[0].profile_id, 1);
        assert_eq!(view.sides[1].ready.as_ref().unwrap().profile_id, 2);
        // The replaced game is still the set's: it finds nobody else.
        assert_eq!(pairings.set_of(1), Some(7));
        assert_eq!(pairings.set_of(3), Some(7));
        pairings.end(7);
        assert_eq!(pairings.visible_to(1), Visible::Everyone);
        assert_eq!(pairings.set_of(1), None);
        assert_eq!(pairings.view(7).pairing, "waiting");
    }

    #[test]
    fn a_profile_is_kept_for_its_latest_match() {
        let pairings = Pairings::default();
        pairings.ready(7, 0, 1, "R4QE");
        pairings.ready(7, 1, 2, "R4QE");
        pairings.ready(8, 0, 1, "R4QE");
        assert_eq!(pairings.visible_to(1), Visible::Nobody);
        assert_eq!(pairings.visible_to(2), Visible::Nobody);
        assert_eq!(pairings.pairing(7), Pairing::Waiting);
        assert_eq!(pairings.set_of(1), Some(8));
        assert_eq!(pairings.set_of(2), Some(7));
        assert_eq!(pairings.set_of(3), None);
    }
}
