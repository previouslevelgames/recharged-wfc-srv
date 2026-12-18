//! RANKED suspects, for the Competitive page (docs/reports.md, "RANKED
//! suspects"). A player losing a RANKED match can make it count for nothing
//! three ways, as nothing the server is told proves who did it:
//!
//! - cut the connection: a game a disconnect broke off decides nothing
//!   ("Games and states");
//! - break the game's sync (a game changed to touch its own state): a game
//!   a desync broke off decides nothing either;
//! - report another score: a game the two reports see otherwise is disputed,
//!   and a disputed match counts nowhere.
//!
//! Each player's last [`WINDOW`] RANKED matches show how often each came,
//! and for a break how the player stood then, where the two games' reports
//! agree on the score (each game sends its own, and a game changed to lie
//! could say anything: two that agree are what was played; one alone is the
//! usual case of a game closed, the other's report). Bad luck (a bad
//! connection, a bug that desyncs) breaks off matches won and lost alike,
//! against few opponents; a player escaping losses breaks off nearly only
//! lost ones, and disputes matches against many. Whether the player's own
//! login left WFC first comes too, as a hint only: a game blocked from its
//! opponent stays logged in. Nothing is penalised here.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::Serialize;
use sqlx::PgConnection;
use time::OffsetDateTime;

/// The latest RANKED matches of each player that are looked at.
pub const WINDOW: i64 = 20;
/// Players shown, the most marks first.
const SHOWN: usize = 50;

/// A player's last [`WINDOW`] RANKED matches, those that count for nothing
/// by a break or a dispute.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Suspect {
    pub player_id: i64,
    pub name: String,
    /// The RANKED matches looked at (at most [`WINDOW`], 90 days back).
    pub ranked: i64,
    /// Broken off by a disconnect (not a forfeit).
    pub broken: i64,
    /// Of those, by how the player stood at the break: behind in the broken
    /// game's score, or level there and behind in the series; level; ahead.
    /// A break whose reports disagree is in none: it is in `disputed`.
    pub behind: i64,
    pub level: i64,
    pub ahead: i64,
    /// Of the disconnects, the player's login left WFC before the
    /// opponent's (a hint: the game closed or its connection lost).
    pub left_first: i64,
    /// The opponents of the matches broken off while behind, each once.
    pub opponents: i64,
    /// Broken off by a desync, and of those, behind or ahead at the break
    /// as for a disconnect.
    pub desyncs: i64,
    pub desyncs_behind: i64,
    pub desyncs_ahead: i64,
    /// Matches with a game the two reports give other scores (a game a
    /// desync broke off aside: its two games had parted).
    pub disputed: i64,
    /// The opponents of those, each once.
    pub disputed_opponents: i64,
    /// When the latest of those matches began.
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_at: Option<OffsetDateTime>,
}

impl Suspect {
    /// How much there is to look at: the breaks while behind, and the
    /// opponents disputed with (a liar disputes with many, the players they
    /// lied to with one each).
    fn marks(&self) -> i64 {
        self.behind + self.desyncs_behind + self.disputed_opponents
    }
}

/// What broke a match off.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Break {
    Disconnect,
    Desync,
}

/// How a side stood when its match broke off.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stood {
    Behind,
    Level,
    Ahead,
    /// The two games' reports of a game up to the break give other scores.
    Disputed,
}

/// A game of a match as one side reported it (each side reports each game
/// once).
#[derive(Clone, Debug)]
pub struct Game {
    pub number: i32,
    pub home: i32,
    pub away: i32,
    pub ending: String,
}

/// What broke the match off and how `side` (`home` or `away`) stood then,
/// from the match's games as both sides reported them; none when it was
/// played to the end. The break is the first game a side saw end otherwise
/// than normally, a desync when either side saw one. The standing goes by
/// the broken game's score, and with it level by the series (the games
/// played to the end before the break); disputed when the two reports of one
/// of those games give other scores (a game alone is taken as it is).
pub fn broke_off(side: &str, games: &[Game]) -> Option<(Break, Stood)> {
    use std::cmp::Ordering::{Equal, Greater, Less};
    let broken = games
        .iter()
        .filter(|game| game.ending != "normal")
        .map(|game| game.number)
        .min()?;
    let kind = if games
        .iter()
        .any(|game| game.number == broken && game.ending == "desync")
    {
        Break::Desync
    } else {
        Break::Disconnect
    };
    // Each game up to the break once, both reports agreeing.
    let mut numbers: BTreeMap<i32, &Game> = BTreeMap::new();
    for game in games.iter().filter(|game| game.number <= broken) {
        if let Some(seen) = numbers.get(&game.number) {
            if (seen.home, seen.away) != (game.home, game.away) {
                return Some((kind, Stood::Disputed));
            }
        } else {
            numbers.insert(game.number, game);
        }
    }
    let goals = |game: &Game| {
        if side == "home" {
            (game.home, game.away)
        } else {
            (game.away, game.home)
        }
    };
    // The games before the break were all played to the end.
    let (mut mine, mut theirs) = (0, 0);
    for game in numbers.range(..broken).map(|(_, game)| game) {
        let (for_, against) = goals(game);
        if for_ > against {
            mine += 1;
        } else if against > for_ {
            theirs += 1;
        }
    }
    let (for_, against) = numbers.get(&broken).map_or((0, 0), |game| goals(game));
    // The broken game's score first: whoever trails it gains by the break,
    // even ahead in the series (the games before it decide it); the series
    // when it is level.
    let stood = match (for_.cmp(&against), mine.cmp(&theirs)) {
        (Less, _) | (Equal, Less) => Stood::Behind,
        (Greater, _) | (Equal, Greater) => Stood::Ahead,
        (Equal, Equal) => Stood::Level,
    };
    Some((kind, stood))
}

/// Whether the two reports of one of the match's games give other scores.
/// A game a desync broke off is left out: its two games had parted, and may
/// each have seen its own score.
pub fn disputed(games: &[Game]) -> bool {
    let mut seen: HashMap<i32, &Game> = HashMap::new();
    games.iter().any(|game| {
        let Some(other) = seen.insert(game.number, game) else {
            return false;
        };
        game.ending != "desync"
            && other.ending != "desync"
            && (other.home, other.away) != (game.home, game.away)
    })
}

/// The players with a RANKED match among their last [`WINDOW`] (within 90
/// days) a disconnect or a desync broke off, or disputed, the most marks
/// first ([`Suspect::marks`]).
pub async fn read(conn: &mut PgConnection) -> Result<Vec<Suspect>, sqlx::Error> {
    // Each player's RANKED matches, the latest first: no co-op set's, no
    // game of a set those two played then (as ranked_results leaves out).
    let sides = sqlx::query!(
        r#"WITH sides AS (
             SELECT p.player_id, pl.display_name AS name, m.match_id, s.side, m.started_at,
                    m.forfeited_by IS NOT NULL AS "forfeited!", s.left_at,
                    o.left_at AS opponent_left_at, op.player_id AS "opponent?",
                    row_number() OVER (PARTITION BY p.player_id
                                       ORDER BY m.started_at DESC, m.match_id DESC) AS recent
             FROM online_matches m
             JOIN online_match_sides s ON s.match_id = m.match_id
             JOIN online_match_sides o ON o.match_id = m.match_id AND o.side <> s.side
             JOIN player_wfc_profiles p ON p.profile_id = s.profile_id
             JOIN players pl ON pl.player_id = p.player_id
             LEFT JOIN player_wfc_profiles op ON op.profile_id = o.profile_id
             WHERE m.mode = 'ranked' AND m.started_at > now() - interval '90 days'
               AND NOT coop_online_match(m.match_id)
               AND NOT EXISTS (
                   SELECT 1 FROM matches played
                   WHERE played.playing_at IS NOT NULL
                     AND p.player_id IN (played.home, played.away, played.home_partner, played.away_partner)
                     AND op.player_id IN (played.home, played.away, played.home_partner, played.away_partner)
                     AND played.playing_at <= coalesce(m.ended_at, now())
                     AND (played.state = 'accepted' OR played.updated_at >= m.started_at)))
           SELECT player_id AS "player_id!", name AS "name!", match_id AS "match_id!",
                  side AS "side!", started_at AS "started_at!", "forfeited!", left_at,
                  opponent_left_at, "opponent?"
           FROM sides WHERE recent <= $1
           ORDER BY player_id, started_at DESC"#,
        WINDOW,
    )
    .fetch_all(&mut *conn)
    .await?;
    let matches: Vec<i64> = sides
        .iter()
        .map(|side| side.match_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let mut games: HashMap<i64, Vec<Game>> = HashMap::new();
    for game in sqlx::query!(
        "SELECT match_id, number, home_score, away_score, ending
         FROM online_match_games WHERE match_id = ANY($1)",
        &matches,
    )
    .fetch_all(&mut *conn)
    .await?
    {
        games.entry(game.match_id).or_default().push(Game {
            number: game.number,
            home: game.home_score,
            away: game.away_score,
            ending: game.ending,
        });
    }

    // Per player: the opponents broken off with while behind, and disputed
    // with.
    let mut players: BTreeMap<i64, (Suspect, HashSet<i64>, HashSet<i64>)> = BTreeMap::new();
    for side in &sides {
        let (suspect, behind_against, disputed_with) =
            players.entry(side.player_id).or_insert_with(|| {
                (
                    Suspect {
                        player_id: side.player_id,
                        name: side.name.clone(),
                        ..Suspect::default()
                    },
                    HashSet::new(),
                    HashSet::new(),
                )
            });
        suspect.ranked += 1;
        // A forfeit decides its match: it is a loss, nothing escaped.
        if side.forfeited {
            continue;
        }
        let games = games.get(&side.match_id).map_or(&[][..], Vec::as_slice);
        let mut marked = false;
        if disputed(games) {
            suspect.disputed += 1;
            disputed_with.extend(side.opponent);
            marked = true;
        }
        match broke_off(&side.side, games) {
            Some((Break::Disconnect, stood)) => {
                suspect.broken += 1;
                match stood {
                    Stood::Behind => {
                        suspect.behind += 1;
                        behind_against.extend(side.opponent);
                    }
                    Stood::Level => suspect.level += 1,
                    Stood::Ahead => suspect.ahead += 1,
                    Stood::Disputed => {}
                }
                if let Some(left) = side.left_at
                    && side.opponent_left_at.is_none_or(|theirs| left < theirs)
                {
                    suspect.left_first += 1;
                }
                marked = true;
            }
            Some((Break::Desync, stood)) => {
                suspect.desyncs += 1;
                match stood {
                    Stood::Behind => suspect.desyncs_behind += 1,
                    Stood::Ahead => suspect.desyncs_ahead += 1,
                    Stood::Level | Stood::Disputed => {}
                }
                marked = true;
            }
            None => {}
        }
        if marked {
            suspect.last_at = suspect.last_at.max(Some(side.started_at));
        }
    }
    let mut shown: Vec<Suspect> = players
        .into_values()
        .filter(|(suspect, _, _)| suspect.broken + suspect.desyncs + suspect.disputed > 0)
        .map(|(mut suspect, behind_against, disputed_with)| {
            suspect.opponents = behind_against.len() as i64;
            suspect.disputed_opponents = disputed_with.len() as i64;
            suspect
        })
        .collect();
    shown.sort_by(|a, b| {
        let lost = |s: &Suspect| s.broken + s.desyncs + s.disputed;
        (b.marks(), lost(b), &a.name).cmp(&(a.marks(), lost(a), &b.name))
    });
    shown.truncate(SHOWN);
    Ok(shown)
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;
    use crate::admin::matches::tests::Games;

    #[sqlx::test]
    async fn a_player_who_escapes_losses_shows_first_with_who_left_wfc(pool: PgPool) {
        let games = Games::new(pool.clone()).await;
        for (name, profile) in [("Anosch", games.anosch), ("Sam", games.sam)] {
            let id = sqlx::query_scalar!(
                "INSERT INTO players (display_name) VALUES ($1) RETURNING player_id",
                name,
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            sqlx::query!(
                "INSERT INTO player_wfc_profiles (profile_id, player_id) VALUES ($1, $2)",
                profile,
                id,
            )
            .execute(&pool)
            .await
            .unwrap();
        }
        // Anosch at home, Sam away, each a best of 1: one played to the end;
        // one broken off with Sam 0-2 behind and Sam's login gone first; one
        // Sam forfeited; one a desync broke off with Sam 0-2 behind; one
        // whose reports disagree (Anosch's 2-0 for Anosch, Sam's 0-3 for Sam).
        for (home, away, sam_left, forfeited) in [
            (Some((2, 0, "normal")), None, false, false),
            (Some((2, 0, "disconnect")), None, true, false),
            (Some((2, 0, "disconnect")), None, false, true),
            (Some((2, 0, "desync")), Some((2, 0, "desync")), false, false),
            (Some((2, 0, "normal")), Some((0, 3, "normal")), false, false),
        ] {
            let id = sqlx::query_scalar!(
                "INSERT INTO online_matches (release, mode, best_of, state, home_mii, away_mii,
                                             home_captain, away_captain, forfeited_by)
                 VALUES ('R4QE', 'ranked', 1, 'abandoned', 'Anosch', 'Sam', 'mario', 'bowser',
                         CASE WHEN $1 THEN $2::int END)
                 RETURNING match_id",
                forfeited,
                games.sam,
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            for (side, profile, left, game) in [
                ("home", games.anosch, false, home),
                ("away", games.sam, sam_left, away),
            ] {
                sqlx::query!(
                    "INSERT INTO online_match_sides (match_id, side, profile_id, series, mii,
                                                     opponent_mii, home_captain, away_captain,
                                                     release, left_at, left_how)
                     VALUES ($1, $2, $3, $1, 'A', 'B', 'mario', 'bowser', 'R4QE',
                             CASE WHEN $4 THEN now() END, CASE WHEN $4 THEN 'closed' END)",
                    id,
                    side,
                    profile,
                    left,
                )
                .execute(&pool)
                .await
                .unwrap();
                let Some((home_score, away_score, ending)) = game else {
                    continue;
                };
                sqlx::query!(
                    "INSERT INTO online_match_games (match_id, side, number, home_score,
                                                     away_score, home_captain, away_captain,
                                                     stadium, ending, seconds)
                     VALUES ($1, $2, 1, $3, $4, 'mario', 'bowser', 'random', $5, 100)",
                    id,
                    side,
                    home_score,
                    away_score,
                    ending,
                )
                .execute(&pool)
                .await
                .unwrap();
            }
        }
        let mut conn = pool.acquire().await.unwrap();
        let shown = read(&mut conn).await.unwrap();
        assert_eq!(shown.len(), 2, "{shown:?}");
        let sam = &shown[0];
        assert_eq!(sam.name, "Sam");
        assert_eq!(
            (
                sam.ranked,
                sam.broken,
                sam.behind,
                sam.left_first,
                sam.opponents
            ),
            (5, 1, 1, 1, 1)
        );
        assert_eq!(
            (sam.desyncs, sam.desyncs_behind, sam.desyncs_ahead),
            (1, 1, 0)
        );
        assert_eq!((sam.disputed, sam.disputed_opponents), (1, 1));
        assert!(sam.last_at.is_some());
        let anosch = &shown[1];
        assert_eq!(anosch.name, "Anosch");
        assert_eq!((anosch.broken, anosch.ahead, anosch.left_first), (1, 1, 0));
        assert_eq!(
            (anosch.desyncs, anosch.desyncs_ahead, anosch.disputed),
            (1, 1, 1)
        );
    }

    fn game(number: i32, home: i32, away: i32, ending: &str) -> Game {
        Game {
            number,
            home,
            away,
            ending: ending.into(),
        }
    }

    #[test]
    fn a_match_played_to_the_end_did_not_break_off() {
        let games = [game(1, 3, 1, "normal"), game(1, 3, 1, "normal")];
        assert_eq!(broke_off("home", &games), None);
        assert!(!disputed(&games));
    }

    #[test]
    fn the_break_s_standing_goes_by_the_broken_game_then_the_series() {
        // Home won game 1; game 2 broke off at 0-2: home trails the broken
        // game (the break wins it the series).
        let games = [game(1, 3, 0, "normal"), game(2, 0, 2, "disconnect")];
        assert_eq!(
            broke_off("home", &games),
            Some((Break::Disconnect, Stood::Behind))
        );
        assert_eq!(
            broke_off("away", &games),
            Some((Break::Disconnect, Stood::Ahead))
        );
        // Away won game 1 and game 2 broke off level: home is behind in the
        // series.
        let games = [game(1, 0, 1, "normal"), game(2, 1, 1, "disconnect")];
        assert_eq!(
            broke_off("home", &games),
            Some((Break::Disconnect, Stood::Behind))
        );
        // Nothing scored in a first game broken off: level.
        assert_eq!(
            broke_off("home", &[game(1, 0, 0, "disconnect")]),
            Some((Break::Disconnect, Stood::Level))
        );
    }

    #[test]
    fn a_desync_is_a_break_of_its_own() {
        let games = [game(1, 0, 2, "desync"), game(1, 0, 2, "desync")];
        assert_eq!(
            broke_off("home", &games),
            Some((Break::Desync, Stood::Behind))
        );
        // One side saw the desync, the other only the connection lost.
        let games = [game(1, 2, 0, "desync"), game(1, 2, 0, "disconnect")];
        assert_eq!(
            broke_off("away", &games),
            Some((Break::Desync, Stood::Behind))
        );
        // Two games parted may each see its own score: that is no dispute,
        // and no standing either.
        let games = [game(1, 0, 2, "desync"), game(1, 0, 1, "desync")];
        assert!(!disputed(&games));
        assert_eq!(
            broke_off("home", &games),
            Some((Break::Desync, Stood::Disputed))
        );
    }

    #[test]
    fn two_reports_that_disagree_tell_nothing_of_either_side() {
        // Home's game says it led 2-0 at the break; away's says home trailed
        // 0-3: one of them lies (or missed a goal), so neither is counted.
        let games = [game(1, 2, 0, "disconnect"), game(1, 0, 3, "disconnect")];
        assert_eq!(
            broke_off("home", &games),
            Some((Break::Disconnect, Stood::Disputed))
        );
        assert!(disputed(&games));
        // An earlier game seen otherwise too.
        let games = [
            game(1, 3, 0, "normal"),
            game(1, 0, 3, "normal"),
            game(2, 0, 0, "disconnect"),
        ];
        assert_eq!(
            broke_off("home", &games),
            Some((Break::Disconnect, Stood::Disputed))
        );
        // Agreeing, both as played; one report alone as it is (a game
        // closed sends none: the other's is the one).
        let games = [game(1, 0, 1, "disconnect"), game(1, 0, 1, "normal")];
        assert_eq!(
            broke_off("home", &games),
            Some((Break::Disconnect, Stood::Behind))
        );
        assert!(!disputed(&games));
        assert_eq!(broke_off("away", &games[1..]), None);
        assert_eq!(
            broke_off("home", &games[..1]),
            Some((Break::Disconnect, Stood::Behind))
        );
    }

    #[test]
    fn a_match_played_to_the_end_with_two_scores_is_disputed() {
        let games = [
            game(1, 1, 0, "normal"),
            game(1, 1, 0, "normal"),
            game(2, 3, 0, "normal"),
            game(2, 0, 3, "normal"),
        ];
        assert!(disputed(&games));
        assert_eq!(broke_off("home", &games), None);
    }
}
