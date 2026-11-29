//! How a search finds players by name (docs/profiles.md, "Finding a
//! player"). Players write names in many ways, so it forgives: letter case,
//! accents, full-width letters, spaces and punctuation don't count, a part of
//! the name finds it, and a longer search a typo or two away still does.

use std::cmp::Ordering;

use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// How well a name matches a search, best first: the name itself, a name
/// that starts with it, a word of the name that does ("bros" in "Mario
/// Bros"), a name that has it anywhere, and one a few typos away (`typos`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Match {
    Exact,
    Start,
    WordStart,
    Inside,
    Typos(u8),
}

/// A name as searches compare it: the characters that count (letters and
/// digits of any script, in lower case, without accents, full-width letters
/// as plain ones) and where its words start among them: after a space or a
/// mark, at a capital after a small letter ("MarioBros"), and where letters
/// and digits meet ("Mario64").
pub struct Folded {
    pub chars: Vec<char>,
    pub words: Vec<usize>,
}

/// Letters that keep no accent to take off in Unicode's decomposition.
fn plain(c: char) -> Option<&'static str> {
    Some(match c {
        'ø' | 'Ø' => "o",
        'ł' | 'Ł' => "l",
        'đ' | 'Đ' | 'ð' | 'Ð' => "d",
        'ı' => "i",
        'æ' | 'Æ' => "ae",
        'œ' | 'Œ' => "oe",
        'ß' | 'ẞ' => "ss",
        'þ' | 'Þ' => "th",
        _ => return None,
    })
}

pub fn fold(name: &str) -> Folded {
    let mut folded = Folded {
        chars: Vec::new(),
        words: Vec::new(),
    };
    // What came before: nothing or a mark (a word starts), a small letter, a
    // capital, a digit.
    #[derive(PartialEq)]
    enum Last {
        Gap,
        Small,
        Capital,
        Digit,
    }
    let mut last = Last::Gap;
    let decomposed = name.nfkd().filter(|c| !is_combining_mark(*c));
    for c in decomposed {
        let replaced = plain(c);
        if replaced.is_none() && !c.is_alphanumeric() {
            last = Last::Gap;
            continue;
        }
        let now = if c.is_numeric() {
            Last::Digit
        } else if c.is_uppercase() {
            Last::Capital
        } else {
            Last::Small
        };
        let starts = match last {
            Last::Gap => true,
            Last::Small => now == Last::Capital || now == Last::Digit,
            Last::Capital => now == Last::Digit,
            Last::Digit => now != Last::Digit,
        };
        if starts {
            folded.words.push(folded.chars.len());
        }
        match replaced {
            Some(text) => folded.chars.extend(text.chars()),
            None => folded.chars.extend(c.to_lowercase()),
        }
        last = now;
    }
    folded
}

/// A search: what was typed, folded; a search of only marks ("★★") looks
/// for them as typed, in lower case.
pub struct Search {
    folded: Vec<char>,
    raw: String,
}

impl Search {
    pub fn new(text: &str) -> Self {
        Self {
            folded: fold(text).chars,
            raw: text.trim().to_lowercase(),
        }
    }

    /// How `name` matches, if it does. A one-character search finds only
    /// that name; typos count from four characters on (one, two from
    /// eight).
    pub fn rank(&self, name: &str) -> Option<Match> {
        let query = &self.folded;
        if query.is_empty() {
            let name = name.to_lowercase();
            return if name == self.raw {
                Some(Match::Exact)
            } else if !self.raw.is_empty() && name.contains(&self.raw) {
                Some(Match::Inside)
            } else {
                None
            };
        }
        let folded = fold(name);
        let chars = &folded.chars;
        if chars == query {
            return Some(Match::Exact);
        }
        if query.len() < 2 {
            return None;
        }
        if chars.starts_with(query) {
            return Some(Match::Start);
        }
        if folded
            .words
            .iter()
            .any(|&word| chars[word..].starts_with(query))
        {
            return Some(Match::WordStart);
        }
        if chars
            .windows(query.len())
            .any(|part| part == query.as_slice())
        {
            return Some(Match::Inside);
        }
        let allowed = match query.len() {
            0..4 => return None,
            4..8 => 1,
            _ => 2,
        };
        let typos = typos_inside(query, chars);
        (typos <= allowed).then_some(Match::Typos(typos as u8))
    }

    /// Whether `code` (a friend code) is the search, the whole of it: part of
    /// one finds nobody.
    pub fn is_code(&self, code: &str) -> bool {
        self.folded.len() >= 12 && fold(code).chars == self.folded
    }
}

/// The fewest edits (a character added, taken off, changed, or two beside
/// each other swapped) that make `query` a part of `name`.
fn typos_inside(query: &[char], name: &[char]) -> usize {
    let columns = name.len() + 1;
    // Rows for the query's characters so far: a part may start anywhere in
    // the name (row 0 is all zeros).
    let mut rows = vec![vec![0usize; columns]];
    for (i, &wanted) in query.iter().enumerate() {
        let mut row = vec![i + 1; columns];
        for j in 1..columns {
            let changed = usize::from(name[j - 1] != wanted);
            row[j] = (rows[i][j - 1] + changed)
                .min(rows[i][j] + 1)
                .min(row[j - 1] + 1);
            if i > 0 && j > 1 && name[j - 1] == query[i - 1] && name[j - 2] == wanted {
                row[j] = row[j].min(rows[i - 1][j - 2] + 1);
            }
        }
        rows.push(row);
    }
    rows[query.len()]
        .iter()
        .copied()
        .min()
        .unwrap_or(query.len())
}

/// A player a search found, as the answer orders them: by how well they
/// match, then those online, then by name.
pub struct Found {
    pub matched: Match,
    pub online: bool,
    /// Their name as searches compare it ([`fold`]).
    pub name: String,
    pub id: i64,
}

impl Found {
    pub fn order(&self, other: &Self) -> Ordering {
        self.matched
            .cmp(&other.matched)
            .then(other.online.cmp(&self.online))
            .then_with(|| self.name.cmp(&other.name))
            .then(self.id.cmp(&other.id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rank(search: &str, name: &str) -> Option<Match> {
        Search::new(search).rank(name)
    }

    #[test]
    fn names_fold_to_what_counts() {
        let text = |name: &str| fold(name).chars.into_iter().collect::<String>();
        assert_eq!(text("Mário_Bros!"), "mariobros");
        assert_eq!(text("ＭＡＲＩＯ"), "mario");
        assert_eq!(text("Ø-Straße"), "ostrasse");
        assert_eq!(text("x X_N1nja_X x"), "xxn1njaxx");
        assert_eq!(text("ルイージ"), "ルイーシ");
        assert_eq!(text("★彡"), "彡");
        assert_eq!(fold("MarioBros 64").words, [0, 5, 9]);
        assert_eq!(fold("mario.bros").words, [0, 5]);
    }

    #[test]
    fn a_search_forgives_case_accents_and_marks() {
        assert_eq!(rank("mario", "MARIO"), Some(Match::Exact));
        assert_eq!(rank("mario bros", "Mario_Bros"), Some(Match::Exact));
        assert_eq!(rank("mariobros", "Mario-Bros"), Some(Match::Exact));
        assert_eq!(rank("Zoe", "Zoë"), Some(Match::Exact));
        assert_eq!(rank("BJORN", "Bjørn"), Some(Match::Exact));
        assert_eq!(rank("ｍａｒ", "Mario"), Some(Match::Start));
    }

    #[test]
    fn a_part_of_the_name_finds_it() {
        assert_eq!(rank("mar", "Mario"), Some(Match::Start));
        assert_eq!(rank("bros", "Mario Bros"), Some(Match::WordStart));
        assert_eq!(rank("bros", "MarioBros"), Some(Match::WordStart));
        assert_eq!(rank("64", "Mario64"), Some(Match::WordStart));
        assert_eq!(rank("ario", "Mario"), Some(Match::Inside));
        assert_eq!(rank("luigi", "Mario"), None);
    }

    #[test]
    fn a_longer_search_forgives_a_typo_or_two() {
        assert_eq!(rank("mairo", "Mario"), Some(Match::Typos(1)));
        assert_eq!(rank("mrio", "Super Mario"), Some(Match::Typos(1)));
        assert_eq!(rank("marioo", "Mario"), Some(Match::Typos(1)));
        assert_eq!(rank("m4rio", "Mario"), Some(Match::Typos(1)));
        assert_eq!(rank("waluigii", "Wahluigi"), Some(Match::Typos(2)));
        // Short searches don't: three characters would find nearly anyone.
        assert_eq!(rank("mra", "Mario"), None);
        assert_eq!(rank("mxrxo", "Mario"), None);
    }

    #[test]
    fn one_character_finds_only_that_name() {
        assert_eq!(rank("x", "X"), Some(Match::Exact));
        assert_eq!(rank("x", "Xavier"), None);
        // Marks only: as typed.
        assert_eq!(rank("★★", "★★ Star ★★"), Some(Match::Inside));
        assert_eq!(rank("!!", "Mario"), None);
    }

    #[test]
    fn a_friend_code_is_found_whole() {
        let search = Search::new("0868 9934 5920");
        assert!(search.is_code("0868-9934-5920"));
        assert!(!Search::new("0868-9934").is_code("0868-9934-5920"));
    }

    #[test]
    fn the_best_matches_come_first() {
        let found = |matched, online, name: &str, id| Found {
            matched,
            online,
            name: name.to_owned(),
            id,
        };
        let mut found = [
            found(Match::Inside, true, "super mario", 3),
            found(Match::Exact, false, "mario", 1),
            found(Match::Start, false, "marionette", 2),
            found(Match::Start, true, "mario kart", 4),
        ];
        found.sort_by(Found::order);
        let ids: Vec<i64> = found.iter().map(|entry| entry.id).collect();
        assert_eq!(ids, [1, 4, 2, 3]);
    }
}
