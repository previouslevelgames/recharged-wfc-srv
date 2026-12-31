//! Which online version each player's Recharged plays (docs/profiles.md,
//! "Versions"): the word (`AP`) by which the game's online search tells
//! apart games that can't play each other. Two games of different words
//! never find each other, however long they search, so players of different
//! ones can't start a set. In memory: Recharged says it with every request.

use std::{
    cmp::Ordering,
    collections::HashMap,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use axum::http::HeaderMap;

/// The word of the last release that doesn't say its own (1.2.11; `RC` and
/// protocol 2): one that says nothing has this one or an older one.
const LAST_UNSAID: u32 = 0x5243_0002;

/// How long a Recharged may say nothing before it counts as one that never
/// does: the first test builds of 1.2.12 ask for the rule sets first.
const UNSAID_AFTER: Duration = Duration::from_secs(15);

/// What the players' Recharged say.
#[derive(Default)]
pub struct Versions {
    said: Mutex<HashMap<i64, Said>>,
    /// How far the tests moved the clock.
    #[cfg(test)]
    passed: Mutex<Duration>,
}

struct Said {
    /// The word last said, if any.
    word: Option<u32>,
    /// Since when the requests say none; none: the last one did.
    silent_since: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Version {
    /// It says nothing: [`LAST_UNSAID`] or older.
    Unsaid,
    Word(u32),
}

impl Version {
    /// Whether this version is older or newer than `other`; none when nobody
    /// can tell.
    fn compare(self, other: Self) -> Option<Ordering> {
        match (self, other) {
            (Self::Word(word), Self::Word(other)) => Some(word.cmp(&other)),
            (Self::Unsaid, Self::Word(word)) if word > LAST_UNSAID => Some(Ordering::Less),
            (Self::Word(word), Self::Unsaid) if word > LAST_UNSAID => Some(Ordering::Greater),
            _ => None,
        }
    }
}

/// Two players whose games can't meet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Apart {
    pub older: i64,
    pub newer: i64,
}

impl Versions {
    /// `player_id`'s launcher or game made a request with `headers`.
    pub fn heard(&self, player_id: i64, headers: &HeaderMap) {
        let word = word(headers);
        // Something else than Recharged asks with the player's session.
        if word.is_none()
            && !headers.contains_key("recharged-activity")
            && !headers.contains_key("recharged-game")
        {
            return;
        }
        let now = self.now();
        let mut said = self.said();
        let said = said.entry(player_id).or_insert(Said {
            word: None,
            silent_since: None,
        });
        if word.is_some() {
            said.word = word;
            said.silent_since = None;
        } else {
            said.silent_since.get_or_insert(now);
        }
    }

    /// Two of `players` whose games can't meet, one of them the first of
    /// `players` if possible; none when they can, or nobody can tell.
    pub fn apart(&self, players: &[i64]) -> Option<Apart> {
        let now = self.now();
        let said = self.said();
        let versions: Vec<(i64, Version)> = players
            .iter()
            .filter_map(|&player| Some((player, said.get(&player)?.version(now)?)))
            .collect();
        versions.iter().enumerate().find_map(|(index, first)| {
            versions[index + 1..].iter().find_map(|second| {
                let (older, newer) = match first.1.compare(second.1)? {
                    Ordering::Less => (first.0, second.0),
                    Ordering::Greater => (second.0, first.0),
                    Ordering::Equal => return None,
                };
                Some(Apart { older, newer })
            })
        })
    }

    /// The players whose games can't meet `player_id`'s.
    pub fn apart_from(&self, player_id: i64) -> Vec<i64> {
        let now = self.now();
        let said = self.said();
        let Some(own) = said.get(&player_id).and_then(|said| said.version(now)) else {
            return Vec::new();
        };
        said.iter()
            .filter(|(_, other)| {
                other
                    .version(now)
                    .and_then(|other| own.compare(other))
                    .is_some_and(Ordering::is_ne)
            })
            .map(|(&player, _)| player)
            .collect()
    }

    /// The tests' clock goes on by `time`.
    #[cfg(test)]
    pub fn pass(&self, time: Duration) {
        *self.passed.lock().unwrap() += time;
    }

    fn now(&self) -> Instant {
        #[cfg(test)]
        return Instant::now() + *self.passed.lock().unwrap();
        #[cfg(not(test))]
        Instant::now()
    }

    fn said(&self) -> MutexGuard<'_, HashMap<i64, Said>> {
        self.said.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Said {
    /// The version at `now`; none: not known (yet).
    fn version(&self, now: Instant) -> Option<Version> {
        let silent = self
            .silent_since
            .is_some_and(|since| now.saturating_duration_since(since) >= UNSAID_AFTER);
        if silent {
            return Some(Version::Unsaid);
        }
        self.word.map(Version::Word)
    }
}

/// The word a request says: `Recharged-Online-Version: <AP>` (from 1.2.12
/// on), or the first of `Recharged-Ranked-Search: <AP> <RR>` (its test builds
/// say only this one).
fn word(headers: &HeaderMap) -> Option<u32> {
    ["recharged-online-version", "recharged-ranked-search"]
        .iter()
        .find_map(|name| {
            let value = headers.get(*name)?.to_str().ok()?;
            value.split_ascii_whitespace().next()?.parse().ok()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARIO: i64 = 1;
    const LUIGI: i64 = 2;
    const PEACH: i64 = 3;

    /// A request with `headers`.
    fn hear(versions: &Versions, player_id: i64, headers: &[(&'static str, &str)]) {
        let headers = headers
            .iter()
            .map(|&(name, value)| {
                (
                    axum::http::HeaderName::from_static(name),
                    value.parse().unwrap(),
                )
            })
            .collect();
        versions.heard(player_id, &headers);
    }

    fn says(versions: &Versions, player_id: i64, word: u32) {
        let word = word.to_string();
        hear(
            versions,
            player_id,
            &[("recharged-online-version", word.as_str())],
        );
    }

    /// A Recharged that says nothing, for as long as it takes to tell.
    fn silent(versions: &Versions, player_id: i64) {
        hear(versions, player_id, &[("recharged-game", "R4QE")]);
        versions.pass(UNSAID_AFTER);
        hear(versions, player_id, &[("recharged-game", "R4QE")]);
    }

    #[test]
    fn different_words_are_apart() {
        let versions = Versions::default();
        says(&versions, MARIO, LAST_UNSAID + 1);
        assert_eq!(versions.apart(&[MARIO, LUIGI]), None, "Luigi: unknown");
        says(&versions, LUIGI, LAST_UNSAID + 1);
        assert_eq!(versions.apart(&[MARIO, LUIGI]), None);
        assert!(versions.apart_from(MARIO).is_empty());
        says(&versions, LUIGI, LAST_UNSAID + 2);
        let apart = Some(Apart {
            older: MARIO,
            newer: LUIGI,
        });
        assert_eq!(versions.apart(&[MARIO, LUIGI]), apart);
        assert_eq!(versions.apart(&[LUIGI, MARIO]), apart);
        assert_eq!(versions.apart_from(MARIO), [LUIGI]);
        assert_eq!(versions.apart_from(LUIGI), [MARIO]);
        assert!(versions.apart_from(PEACH).is_empty());
    }

    /// The releases before 1.2.12 say nothing: older than any that says a
    /// newer word, and nobody can tell them from each other.
    #[test]
    fn a_silent_recharged_is_an_older_one() {
        let versions = Versions::default();
        says(&versions, MARIO, LAST_UNSAID + 1);
        hear(&versions, LUIGI, &[("recharged-game", "R4QE")]);
        assert_eq!(versions.apart(&[MARIO, LUIGI]), None, "it may say it yet");
        versions.pass(UNSAID_AFTER);
        assert_eq!(
            versions.apart(&[MARIO, LUIGI]),
            Some(Apart {
                older: LUIGI,
                newer: MARIO
            })
        );
        silent(&versions, PEACH);
        assert_eq!(versions.apart(&[LUIGI, PEACH]), None);
        // The asker's own difference first.
        assert_eq!(
            versions.apart(&[PEACH, LUIGI, MARIO]),
            Some(Apart {
                older: PEACH,
                newer: MARIO
            })
        );
        // A test build that said the last silent release's word.
        says(&versions, MARIO, LAST_UNSAID);
        assert_eq!(versions.apart(&[MARIO, LUIGI]), None);
    }

    /// A player who changes their Recharged for another one.
    #[test]
    fn the_version_follows_the_installed_one() {
        let versions = Versions::default();
        says(&versions, MARIO, LAST_UNSAID + 1);
        silent(&versions, LUIGI);
        assert!(versions.apart(&[MARIO, LUIGI]).is_some());
        // Mario goes back to the older one.
        silent(&versions, MARIO);
        assert_eq!(versions.apart(&[MARIO, LUIGI]), None);
        // Both update.
        says(&versions, MARIO, LAST_UNSAID + 1);
        says(&versions, LUIGI, LAST_UNSAID + 1);
        assert_eq!(versions.apart(&[MARIO, LUIGI]), None);
        // A request without the word between others changes nothing.
        hear(&versions, LUIGI, &[("recharged-activity", "game")]);
        versions.pass(UNSAID_AFTER / 2);
        says(&versions, LUIGI, LAST_UNSAID + 1);
        versions.pass(UNSAID_AFTER);
        assert_eq!(versions.apart(&[MARIO, LUIGI]), None);
    }

    #[test]
    fn requests_say_the_word_two_ways() {
        let versions = Versions::default();
        let newer = (LAST_UNSAID + 1).to_string();
        let search = format!("{newer} 12345");
        hear(
            &versions,
            MARIO,
            &[("recharged-ranked-search", search.as_str())],
        );
        silent(&versions, LUIGI);
        assert!(versions.apart(&[MARIO, LUIGI]).is_some());
        hear(
            &versions,
            LUIGI,
            &[("recharged-online-version", newer.as_str())],
        );
        assert_eq!(versions.apart(&[MARIO, LUIGI]), None);
        // Not Recharged's request, or a word nobody can read: nothing known.
        hear(&versions, PEACH, &[("accept", "*/*")]);
        versions.pass(UNSAID_AFTER);
        assert_eq!(versions.apart(&[MARIO, PEACH]), None);
        hear(&versions, PEACH, &[("recharged-online-version", "AP")]);
        assert_eq!(versions.apart(&[MARIO, PEACH]), None);
    }
}
