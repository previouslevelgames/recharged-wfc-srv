//! Games kept for a set (docs/profiles.md, "Meeting in RANKED"): once a set
//! is accepted, each of its games says it is ready, logged in to WFC as one
//! of its player's profiles. A set has a game per computer: two in a set
//! between two players (with a local player 2 each, or none), three when
//! one side is a party of two online partners and the other a player with a
//! local player 2, four between two such parties (docs/profiles.md, "Sets of
//! a party"). Once all of them are ready, a ranked search by any of them
//! lists only the others, and nobody else's search lists any of them,
//! whichever releases the games are: Recharged plays a set between
//! releases by the European one's rules.
//!
//! Readiness lives in memory and lasts [`READY_TTL`]: the port says it again
//! while the game is online, so a game that went away stops being kept.
//!
//! A player has one game in a set: when another of their games (another
//! WFC profile) says it is ready while the first still is, the newer one
//! takes their seat. The one it replaced stays kept, seeing nobody and seen
//! by nobody, and is told so each time it says it is ready, until it stops.
//!
//! The RANKED queue's offers (docs/profiles.md, "RANKED queue") keep their two
//! games the same way, apart from the sets: their match is RANKED, rated like
//! any other, so only the server browser sees them ([`Pairings::search_visible_to`]),
//! never what treats a set's match as a set's ([`Pairings::kept`],
//! [`Pairings::set_of`]).

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use serde::Serialize;

/// How long a game stays ready without saying it again.
pub const READY_TTL: Duration = Duration::from_secs(30);

/// The ready games of each set, by match, and of each RANKED queue offer.
#[derive(Default)]
pub struct Pairings {
    matches: Mutex<HashMap<i64, Set>>,
    /// The RANKED queue's offers whose two players both accepted, by offer.
    offers: Mutex<HashMap<i64, Set>>,
}

/// A player's place in a set: their side (0 the challenger's, 1 the
/// challenged's), as its leader or as the leader's online partner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seat {
    pub side: usize,
    pub partner: bool,
}

impl Seat {
    /// The leader of `side`: in a set between two players, that player.
    pub fn leader(side: usize) -> Self {
        Self {
            side,
            partner: false,
        }
    }

    /// The online partner of `side`'s leader.
    pub fn partner(side: usize) -> Self {
        Self {
            side,
            partner: true,
        }
    }
}

/// A set's games: how many each side plays with, and each seat's.
#[derive(Default)]
struct Set {
    /// The games of each side: 1, or 2 with an online partner.
    games: [usize; 2],
    /// Each side's leader's games, then its partner's.
    seats: [[Games; 2]; 2],
}

impl Set {
    /// The games of the set's seats: each side's leader's, then its
    /// partner's when it has one.
    fn seats(&self) -> impl Iterator<Item = &Games> {
        (0..2).flat_map(move |side| self.seats[side].iter().take(self.games[side]))
    }

    fn pairing(&self, now: Instant) -> Pairing {
        if self
            .seats()
            .all(|games| games.ready.as_ref().is_some_and(|ready| ready.live(now)))
        {
            Pairing::Paired
        } else {
            Pairing::Waiting
        }
    }

    fn live(&self, now: Instant) -> bool {
        self.seats
            .iter()
            .flatten()
            .flat_map(|games| games.ready.iter().chain(&games.replaced))
            .any(|ready| ready.live(now))
    }
}

/// A player's games in a set: the one ready for it, and those a newer one of
/// theirs replaced.
#[derive(Default)]
struct Games {
    ready: Option<Ready>,
    replaced: Vec<Ready>,
}

#[derive(Clone)]
struct Ready {
    profile_id: i32,
    /// The release, `R4QE` or `R4QP`.
    game: String,
    at: Instant,
    /// An offer's: the game is connected to the opponent's.
    met: bool,
}

impl Ready {
    fn live(&self, now: Instant) -> bool {
        now.duration_since(self.at) < READY_TTL
    }
}

/// How a set's games stand.
#[derive(Debug, PartialEq)]
pub enum Pairing {
    /// Another of the set's games is not ready.
    Waiting,
    /// All are: they find each other in RANKED.
    Paired,
    /// Another game of this player took their seat: this one plays no part.
    Replaced,
}

/// A set's games as they stand, for diagnosing (`/admin`).
#[derive(Debug, Serialize)]
pub struct View {
    /// `paired` or `waiting`.
    pub pairing: &'static str,
    /// The challenger's side, then the challenged's.
    pub sides: [SideView; 2],
}

#[derive(Debug, Default, Serialize)]
pub struct SideView {
    /// The leader's games: in a set between two players, the player's.
    #[serde(flatten)]
    pub leader: SeatView,
    /// The leader's online partner's, for a party of two.
    pub partner: Option<SeatView>,
}

#[derive(Debug, Default, Serialize)]
pub struct SeatView {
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
    /// The searcher is in no set: every game but those kept for one.
    Everyone,
    /// The set's other games, all ready too, by profile.
    Only(Vec<i32>),
    /// Nobody yet: another game of the set is not ready, or the searcher
    /// can't play it.
    Nobody,
}

impl Pairings {
    /// `profile_id`, a game of `game`, is ready for `seat` of `match_id`, a
    /// set whose sides play with `games` games each (1, or 2 with an online
    /// partner).
    pub fn ready(
        &self,
        match_id: i64,
        seat: Seat,
        games: [usize; 2],
        profile_id: i32,
        game: &str,
    ) -> Pairing {
        let now = Instant::now();
        let mut matches = self.matches.lock().unwrap();
        matches.retain(|_, set| set.live(now));
        // A game kept for a set takes part in no offer.
        forget(&mut self.offers.lock().unwrap(), profile_id);
        ready_in(&mut matches, match_id, seat, games, profile_id, game, now)
    }

    /// `profile_id`, a game of `game`, is ready for `side` (0 the player who
    /// waited longer, 1 the other) of the RANKED queue's offer `offer_id`;
    /// `met`: it is connected to the opponent's.
    pub fn ranked_ready(
        &self,
        offer_id: i64,
        side: usize,
        profile_id: i32,
        game: &str,
        met: bool,
    ) -> Pairing {
        let now = Instant::now();
        let mut offers = self.offers.lock().unwrap();
        offers.retain(|_, set| set.live(now));
        let pairing = ready_in(
            &mut offers,
            offer_id,
            Seat::leader(side),
            [1, 1],
            profile_id,
            game,
            now,
        );
        if let Some(ready) = offers
            .get_mut(&offer_id)
            .and_then(|set| set.seats[side][0].ready.as_mut())
            .filter(|ready| ready.profile_id == profile_id)
        {
            ready.met = met;
        }
        pairing
    }

    /// The opponent's game in the offer `offer_id`, for `side`: the only one
    /// their search finds once both are ready.
    pub fn ranked_opponent(&self, offer_id: i64, side: usize) -> Option<i32> {
        let now = Instant::now();
        let offers = self.offers.lock().unwrap();
        let ready = offers.get(&offer_id)?.seats[1 - side][0].ready.as_ref()?;
        ready.live(now).then_some(ready.profile_id)
    }

    /// Whether the games of the offer `offer_id` met: one of them says it is
    /// connected to the other. They then choose their teams, up to the match.
    pub fn ranked_met(&self, offer_id: i64) -> bool {
        let now = Instant::now();
        let offers = self.offers.lock().unwrap();
        offers.get(&offer_id).is_some_and(|set| {
            set.seats()
                .filter_map(|games| games.ready.as_ref())
                .any(|ready| ready.met && ready.live(now))
        })
    }

    /// Which sides of the offer `offer_id` have a game ready now.
    pub fn ranked_arrived(&self, offer_id: i64) -> [bool; 2] {
        let now = Instant::now();
        let offers = self.offers.lock().unwrap();
        offers.get(&offer_id).map_or([false; 2], |set| {
            [0, 1].map(|side| {
                set.seats[side][0]
                    .ready
                    .as_ref()
                    .is_some_and(|ready| ready.live(now))
            })
        })
    }

    /// How the games of the offer `offer_id` stand.
    #[cfg(test)]
    pub fn ranked_pairing(&self, offer_id: i64) -> Pairing {
        let now = Instant::now();
        let offers = self.offers.lock().unwrap();
        offers
            .get(&offer_id)
            .map_or(Pairing::Waiting, |set| set.pairing(now))
    }

    /// The offers `offer_ids` ended: their games are no longer kept.
    pub fn end_offers(&self, offer_ids: impl IntoIterator<Item = i64>) {
        let mut offers = self.offers.lock().unwrap();
        for offer_id in offer_ids {
            offers.remove(&offer_id);
        }
    }

    /// Whom a ranked search by `profile_id` may find: a set's game the set's
    /// other games, an offer's game the other player's, anybody else every
    /// game kept for neither.
    pub fn search_visible_to(&self, profile_id: i32) -> Visible {
        let now = Instant::now();
        match visible_in(&self.matches.lock().unwrap(), profile_id, now) {
            Visible::Everyone => visible_in(&self.offers.lock().unwrap(), profile_id, now),
            visible => visible,
        }
    }

    /// Whether `profile_id`'s game is kept for a set or an offer: nobody
    /// else's search lists it.
    pub fn search_kept(&self, profile_id: i32) -> bool {
        self.search_visible_to(profile_id) != Visible::Everyone
    }

    /// The RANKED queue's offer `profile_id`'s game is kept for, if it is:
    /// its ranked search lists only the other player's game.
    pub fn offer_of(&self, profile_id: i32) -> Option<i64> {
        let now = Instant::now();
        let offers = self.offers.lock().unwrap();
        offers
            .iter()
            .find(|(_, set)| {
                set.seats
                    .iter()
                    .flatten()
                    .flat_map(|games| games.ready.iter().chain(&games.replaced))
                    .any(|ready| ready.profile_id == profile_id && ready.live(now))
            })
            .map(|(&offer_id, _)| offer_id)
    }
}

/// `profile_id` leaves every seat of `sets`.
fn forget(sets: &mut HashMap<i64, Set>, profile_id: i32) {
    for set in sets.values_mut() {
        for games in set.seats.iter_mut().flatten() {
            if games
                .ready
                .as_ref()
                .is_some_and(|ready| ready.profile_id == profile_id)
            {
                games.ready = None;
            }
            games
                .replaced
                .retain(|ready| ready.profile_id != profile_id);
        }
    }
}

/// [`Pairings::ready`] in `matches`.
fn ready_in(
    matches: &mut HashMap<i64, Set>,
    match_id: i64,
    seat: Seat,
    games: [usize; 2],
    profile_id: i32,
    game: &str,
    now: Instant,
) -> Pairing {
    // A profile is kept for one seat at a time.
    for (&other, set) in matches.iter_mut() {
        for (side, seats) in set.seats.iter_mut().enumerate() {
            for (index, games) in seats.iter_mut().enumerate() {
                if other == match_id && side == seat.side && index == usize::from(seat.partner) {
                    continue;
                }
                if games
                    .ready
                    .as_ref()
                    .is_some_and(|ready| ready.profile_id == profile_id)
                {
                    games.ready = None;
                }
                games
                    .replaced
                    .retain(|ready| ready.profile_id != profile_id);
            }
        }
    }
    let set = matches.entry(match_id).or_default();
    set.games = games.map(|count| count.clamp(1, 2));
    let ready = Ready {
        profile_id,
        game: game.to_owned(),
        at: now,
        met: false,
    };
    let games = &mut set.seats[seat.side][usize::from(seat.partner)];
    games.replaced.retain(|ready| ready.live(now));
    if let Some(replaced) = games
        .replaced
        .iter_mut()
        .find(|replaced| replaced.profile_id == profile_id)
    {
        *replaced = ready;
        return Pairing::Replaced;
    }
    if let Some(current) = games
        .ready
        .take()
        .filter(|current| current.profile_id != profile_id && current.live(now))
    {
        games.replaced.push(current);
    }
    games.ready = Some(ready);
    set.pairing(now)
}

/// Whom a ranked search by `profile_id` may find, by `sets` alone.
fn visible_in(sets: &HashMap<i64, Set>, profile_id: i32, now: Instant) -> Visible {
    for set in sets.values() {
        for (side, seats) in set.seats.iter().enumerate() {
            for (index, games) in seats.iter().enumerate() {
                if games
                    .ready
                    .as_ref()
                    .is_some_and(|ready| ready.profile_id == profile_id && ready.live(now))
                {
                    // A seat the set no longer counts plays no part.
                    if index >= set.games[side] || set.pairing(now) != Pairing::Paired {
                        return Visible::Nobody;
                    }
                    let mut others: Vec<i32> = set
                        .seats()
                        .filter_map(|games| games.ready.as_ref())
                        .map(|ready| ready.profile_id)
                        .filter(|&other| other != profile_id)
                        .collect();
                    others.sort_unstable();
                    return Visible::Only(others);
                }
                if games
                    .replaced
                    .iter()
                    .any(|ready| ready.profile_id == profile_id && ready.live(now))
                {
                    return Visible::Nobody;
                }
            }
        }
    }
    Visible::Everyone
}

impl Pairings {
    /// [`Self::ready`] in a set between two players.
    #[cfg(test)]
    pub fn ready_one_on_one(
        &self,
        match_id: i64,
        side: usize,
        profile_id: i32,
        game: &str,
    ) -> Pairing {
        self.ready(match_id, Seat::leader(side), [1, 1], profile_id, game)
    }

    /// The player of `seat` took back Ready to play! for `match_id`: their
    /// game is not ready until it says so again.
    pub fn unready(&self, match_id: i64, seat: Seat) {
        let mut matches = self.matches.lock().unwrap();
        if let Some(set) = matches.get_mut(&match_id) {
            set.seats[seat.side][usize::from(seat.partner)].ready = None;
            if set
                .seats
                .iter()
                .flatten()
                .all(|games| games.ready.is_none() && games.replaced.is_empty())
            {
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
            .map_or(Pairing::Waiting, |set| set.pairing(now))
    }

    /// Whom a ranked search by `profile_id` may find, by the sets alone.
    pub fn visible_to(&self, profile_id: i32) -> Visible {
        visible_in(&self.matches.lock().unwrap(), profile_id, Instant::now())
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
        let seat = |games: &Games| SeatView {
            ready: games.ready.as_ref().map(game),
            replaced: games.replaced.iter().map(game).collect(),
        };
        let Some(set) = matches.get(&match_id) else {
            return View {
                pairing: "waiting",
                sides: Default::default(),
            };
        };
        View {
            pairing: match set.pairing(now) {
                Pairing::Paired => "paired",
                Pairing::Waiting | Pairing::Replaced => "waiting",
            },
            sides: [0, 1].map(|side| SideView {
                leader: seat(&set.seats[side][0]),
                partner: (set.games[side] == 2).then(|| seat(&set.seats[side][1])),
            }),
        }
    }

    /// How many games play the set both `profiles` are ready for, one per
    /// computer; none: they play no set together.
    pub fn games_with(&self, profiles: [i32; 2]) -> Option<usize> {
        let now = Instant::now();
        let matches = self.matches.lock().unwrap();
        matches
            .values()
            .find(|set| {
                profiles.iter().all(|&profile_id| {
                    set.seats()
                        .filter_map(|games| games.ready.as_ref())
                        .any(|ready| ready.profile_id == profile_id && ready.live(now))
                })
            })
            .map(|set| set.games.iter().sum())
    }

    /// Whether `profile_id`'s game is kept for a set.
    pub fn kept(&self, profile_id: i32) -> bool {
        self.visible_to(profile_id) != Visible::Everyone
    }

    /// The set `profile_id`'s game is kept for, if it is: its ranked search
    /// and the match it finds are that set's, not RANKED.
    pub fn set_of(&self, profile_id: i32) -> Option<i64> {
        let now = Instant::now();
        let matches = self.matches.lock().unwrap();
        matches
            .iter()
            .find(|(_, set)| {
                set.seats
                    .iter()
                    .flatten()
                    .flat_map(|games| games.ready.iter().chain(&games.replaced))
                    .any(|ready| ready.profile_id == profile_id && ready.live(now))
            })
            .map(|(&match_id, _)| match_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_ready_games_see_only_each_other() {
        let pairings = Pairings::default();
        assert_eq!(pairings.visible_to(1), Visible::Everyone);

        assert_eq!(pairings.ready_one_on_one(7, 0, 1, "R4QE"), Pairing::Waiting);
        assert_eq!(pairings.visible_to(1), Visible::Nobody);
        assert!(pairings.kept(1));
        assert_eq!(pairings.pairing(7), Pairing::Waiting);

        assert_eq!(pairings.ready_one_on_one(7, 1, 2, "R4QE"), Pairing::Paired);
        assert_eq!(pairings.pairing(7), Pairing::Paired);
        assert_eq!(pairings.visible_to(1), Visible::Only(vec![2]));
        assert_eq!(pairings.visible_to(2), Visible::Only(vec![1]));
        assert_eq!(pairings.visible_to(3), Visible::Everyone);

        pairings.end(7);
        assert_eq!(pairings.visible_to(1), Visible::Everyone);
        assert!(!pairings.kept(2));
    }

    /// The RANKED queue's offers steer the server browser like a set, but
    /// stay apart from the sets: their match is RANKED.
    #[test]
    fn an_offers_games_see_each_other_and_are_no_set() {
        let pairings = Pairings::default();
        assert_eq!(
            pairings.ranked_ready(9, 0, 1, "R4QE", false),
            Pairing::Waiting
        );
        assert_eq!(pairings.search_visible_to(1), Visible::Nobody);
        assert_eq!(pairings.ranked_arrived(9), [true, false]);
        assert_eq!(pairings.ranked_opponent(9, 0), None);
        assert_eq!(pairings.ranked_opponent(9, 1), Some(1));
        assert_eq!(
            pairings.ranked_ready(9, 1, 2, "R4QP", false),
            Pairing::Paired
        );
        assert_eq!(pairings.ranked_opponent(9, 0), Some(2));
        assert_eq!(pairings.ranked_pairing(9), Pairing::Paired);
        assert_eq!(pairings.search_visible_to(1), Visible::Only(vec![2]));
        assert_eq!(pairings.search_visible_to(2), Visible::Only(vec![1]));
        assert!(pairings.search_kept(1));
        assert_eq!(pairings.search_visible_to(3), Visible::Everyone);
        // No set's: its match is rated.
        assert_eq!(pairings.visible_to(1), Visible::Everyone);
        assert!(!pairings.kept(1));
        assert_eq!(pairings.set_of(1), None);
        // The offer that keeps each, for the dashboard.
        assert_eq!(pairings.offer_of(1), Some(9));
        assert_eq!(pairings.offer_of(2), Some(9));
        assert_eq!(pairings.offer_of(3), None);
        // Met as long as one of them says so.
        assert!(!pairings.ranked_met(9));
        pairings.ranked_ready(9, 0, 1, "R4QE", true);
        assert!(pairings.ranked_met(9));
        pairings.ranked_ready(9, 0, 1, "R4QE", false);
        assert!(!pairings.ranked_met(9));
        pairings.end_offers([9]);
        assert_eq!(pairings.ranked_opponent(9, 0), None);
        assert_eq!(pairings.search_visible_to(1), Visible::Everyone);
        assert_eq!(pairings.offer_of(1), None);
        assert_eq!(pairings.ranked_arrived(9), [false, false]);
    }

    /// A game kept for a set leaves its offer.
    #[test]
    fn a_set_takes_a_game_from_its_offer() {
        let pairings = Pairings::default();
        pairings.ranked_ready(9, 0, 1, "R4QE", false);
        pairings.ranked_ready(9, 1, 2, "R4QE", false);
        pairings.ready_one_on_one(7, 0, 1, "R4QE");
        assert_eq!(pairings.ranked_pairing(9), Pairing::Waiting);
        assert_eq!(pairings.ranked_arrived(9), [false, true]);
        assert_eq!(pairings.search_visible_to(1), Visible::Nobody);
        assert_eq!(pairings.search_visible_to(2), Visible::Nobody);
    }

    #[test]
    fn a_game_taken_back_is_not_ready() {
        let pairings = Pairings::default();
        pairings.ready_one_on_one(7, 0, 1, "R4QE");
        pairings.unready(7, Seat::leader(0));
        assert_eq!(pairings.visible_to(1), Visible::Everyone);
        assert_eq!(pairings.ready_one_on_one(7, 1, 2, "R4QE"), Pairing::Waiting);
        assert_eq!(pairings.ready_one_on_one(7, 0, 1, "R4QE"), Pairing::Paired);
        pairings.unready(7, Seat::leader(1));
        assert_eq!(pairings.pairing(7), Pairing::Waiting);
        assert_eq!(pairings.visible_to(1), Visible::Nobody);
    }

    #[test]
    fn two_releases_are_paired() {
        let pairings = Pairings::default();
        pairings.ready_one_on_one(7, 0, 1, "R4QE");
        assert_eq!(pairings.ready_one_on_one(7, 1, 2, "R4QP"), Pairing::Paired);
        assert_eq!(pairings.visible_to(1), Visible::Only(vec![2]));
        assert_eq!(pairings.visible_to(2), Visible::Only(vec![1]));
    }

    #[test]
    fn a_players_newer_game_takes_the_side() {
        let pairings = Pairings::default();
        // Mario's first game (profile 1) is ready, then his second (3).
        assert_eq!(pairings.ready_one_on_one(7, 0, 1, "R4QE"), Pairing::Waiting);
        assert_eq!(pairings.ready_one_on_one(7, 1, 2, "R4QE"), Pairing::Paired);
        assert_eq!(pairings.ready_one_on_one(7, 0, 3, "R4QE"), Pairing::Paired);
        assert_eq!(pairings.visible_to(2), Visible::Only(vec![3]));
        assert_eq!(pairings.visible_to(3), Visible::Only(vec![2]));
        // The first sees nobody, nobody else's search finds it, and it can't
        // take the side back.
        assert_eq!(pairings.visible_to(1), Visible::Nobody);
        assert!(pairings.kept(1));
        assert_eq!(
            pairings.ready_one_on_one(7, 0, 1, "R4QE"),
            Pairing::Replaced
        );
        assert_eq!(pairings.visible_to(2), Visible::Only(vec![3]));
        assert_eq!(pairings.ready_one_on_one(7, 0, 3, "R4QE"), Pairing::Paired);
        let view = pairings.view(7);
        assert_eq!(view.pairing, "paired");
        assert_eq!(view.sides[0].leader.ready.as_ref().unwrap().profile_id, 3);
        assert_eq!(view.sides[0].leader.replaced[0].profile_id, 1);
        assert_eq!(view.sides[1].leader.ready.as_ref().unwrap().profile_id, 2);
        assert!(view.sides[0].partner.is_none());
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
        pairings.ready_one_on_one(7, 0, 1, "R4QE");
        pairings.ready_one_on_one(7, 1, 2, "R4QE");
        pairings.ready_one_on_one(8, 0, 1, "R4QE");
        assert_eq!(pairings.visible_to(1), Visible::Nobody);
        assert_eq!(pairings.visible_to(2), Visible::Nobody);
        assert_eq!(pairings.pairing(7), Pairing::Waiting);
        assert_eq!(pairings.set_of(1), Some(8));
        assert_eq!(pairings.set_of(2), Some(7));
        assert_eq!(pairings.set_of(3), None);
    }

    /// Mario (1) and Peach (3) against Bowser (2) and Wario (4): four games,
    /// paired once the last is ready, each listing the three others.
    #[test]
    fn four_games_see_each_other_once_all_are_ready() {
        let pairings = Pairings::default();
        let games = [2, 2];
        for (seat, profile_id) in [
            (Seat::leader(0), 1),
            (Seat::partner(0), 3),
            (Seat::leader(1), 2),
        ] {
            assert_eq!(
                pairings.ready(7, seat, games, profile_id, "R4QE"),
                Pairing::Waiting
            );
            assert_eq!(pairings.visible_to(profile_id), Visible::Nobody);
        }
        assert_eq!(pairings.pairing(7), Pairing::Waiting);
        assert_eq!(
            pairings.ready(7, Seat::partner(1), games, 4, "R4QP"),
            Pairing::Paired
        );
        assert_eq!(pairings.pairing(7), Pairing::Paired);
        for (profile_id, others) in [
            (1, vec![2, 3, 4]),
            (2, vec![1, 3, 4]),
            (3, vec![1, 2, 4]),
            (4, vec![1, 2, 3]),
        ] {
            assert_eq!(pairings.visible_to(profile_id), Visible::Only(others));
            assert_eq!(pairings.set_of(profile_id), Some(7));
        }
        assert_eq!(pairings.visible_to(5), Visible::Everyone);
        let view = pairings.view(7);
        assert_eq!(view.pairing, "paired");
        let partner = view.sides[1].partner.as_ref().unwrap();
        assert_eq!(partner.ready.as_ref().unwrap().profile_id, 4);

        // Bowser takes back Ready to play!: nobody sees anybody, and his
        // partner's game is still the set's.
        pairings.unready(7, Seat::leader(1));
        assert_eq!(pairings.pairing(7), Pairing::Waiting);
        assert_eq!(pairings.visible_to(4), Visible::Nobody);
        assert_eq!(
            pairings.ready(7, Seat::leader(1), games, 2, "R4QE"),
            Pairing::Paired
        );
        pairings.end(7);
        assert_eq!(pairings.visible_to(3), Visible::Everyone);
    }

    /// A party of two (1 and 3) against a player with a local player 2 (2):
    /// three games.
    #[test]
    fn three_games_pair_a_party_with_a_local_pair() {
        let pairings = Pairings::default();
        let games = [2, 1];
        assert_eq!(
            pairings.ready(7, Seat::leader(0), games, 1, "R4QE"),
            Pairing::Waiting
        );
        assert_eq!(
            pairings.ready(7, Seat::leader(1), games, 2, "R4QE"),
            Pairing::Waiting
        );
        assert_eq!(
            pairings.ready(7, Seat::partner(0), games, 3, "R4QE"),
            Pairing::Paired
        );
        assert_eq!(pairings.visible_to(1), Visible::Only(vec![2, 3]));
        assert_eq!(pairings.visible_to(2), Visible::Only(vec![1, 3]));
        assert_eq!(pairings.visible_to(3), Visible::Only(vec![1, 2]));
        let view = pairings.view(7);
        assert!(view.sides[0].partner.is_some() && view.sides[1].partner.is_none());
    }

    /// Each player of a party has one game in the set: a partner's newer one
    /// takes the partner's seat, not the leader's.
    #[test]
    fn a_partners_newer_game_takes_their_seat() {
        let pairings = Pairings::default();
        let games = [2, 2];
        pairings.ready(7, Seat::leader(0), games, 1, "R4QE");
        pairings.ready(7, Seat::partner(0), games, 3, "R4QE");
        pairings.ready(7, Seat::leader(1), games, 2, "R4QE");
        pairings.ready(7, Seat::partner(1), games, 4, "R4QE");
        // Peach's second game (5) takes her seat.
        assert_eq!(
            pairings.ready(7, Seat::partner(0), games, 5, "R4QE"),
            Pairing::Paired
        );
        assert_eq!(pairings.visible_to(1), Visible::Only(vec![2, 4, 5]));
        assert_eq!(pairings.visible_to(3), Visible::Nobody);
        assert!(pairings.kept(3));
        assert_eq!(
            pairings.ready(7, Seat::partner(0), games, 3, "R4QE"),
            Pairing::Replaced
        );
        let view = pairings.view(7);
        let peach = view.sides[0].partner.as_ref().unwrap();
        assert_eq!(peach.ready.as_ref().unwrap().profile_id, 5);
        assert_eq!(peach.replaced[0].profile_id, 3);
        assert_eq!(view.sides[0].leader.ready.as_ref().unwrap().profile_id, 1);
        assert!(view.sides[0].leader.replaced.is_empty());
        // A profile in another seat moves there: it is kept for one seat.
        assert_eq!(
            pairings.ready(7, Seat::leader(0), games, 5, "R4QE"),
            Pairing::Waiting
        );
        assert_eq!(pairings.visible_to(5), Visible::Nobody);
        assert!(
            pairings.view(7).sides[0]
                .partner
                .as_ref()
                .unwrap()
                .ready
                .is_none()
        );
    }

    #[test]
    fn a_partner_taken_back_is_not_ready() {
        let pairings = Pairings::default();
        let games = [2, 2];
        for (seat, profile_id) in [
            (Seat::leader(0), 1),
            (Seat::partner(0), 3),
            (Seat::leader(1), 2),
            (Seat::partner(1), 4),
        ] {
            pairings.ready(7, seat, games, profile_id, "R4QE");
        }
        pairings.unready(7, Seat::partner(0));
        assert_eq!(pairings.pairing(7), Pairing::Waiting);
        assert_eq!(pairings.visible_to(3), Visible::Everyone);
        // His leader's game is still the set's.
        assert_eq!(pairings.visible_to(1), Visible::Nobody);
        assert_eq!(
            pairings.ready(7, Seat::partner(0), games, 3, "R4QE"),
            Pairing::Paired
        );
    }

    #[test]
    fn two_profiles_games_are_those_of_their_set() {
        let pairings = Pairings::default();
        pairings.ready_one_on_one(7, 0, 1, "R4QE");
        assert_eq!(pairings.games_with([1, 2]), None, "Bowser is not ready");
        pairings.ready_one_on_one(7, 1, 2, "R4QE");
        assert_eq!(pairings.games_with([1, 2]), Some(2));
        for (seat, profile_id) in [
            (Seat::leader(0), 3),
            (Seat::partner(0), 4),
            (Seat::leader(1), 5),
        ] {
            pairings.ready(8, seat, [2, 1], profile_id, "R4QE");
        }
        assert_eq!(pairings.games_with([5, 4]), Some(3));
        assert_eq!(pairings.games_with([1, 4]), None, "two sets");
        assert_eq!(pairings.games_with([1, 9]), None);
    }
}
