//! RANKED disconnects, for the Competitive page (docs/reports.md, "RANKED
//! disconnects"): a RANKED game a disconnect broke off decides nothing
//! ("Games and states"), so a player who cuts their connection while losing
//! loses nothing. Each player's last [`WINDOW`] RANKED matches show how many
//! broke off, and how the player stood then, where the two games' reports
//! agree on the score (each game sends its own, and a game changed to lie
//! could say anything: two that agree are what was played; one alone is
//! the usual case of a game closed, the other's report): an honest bad
//! connection breaks off matches won and lost alike, one cut on purpose
//! nearly only lost ones.
//! Whether the player's own login left WFC first comes too, as a hint only: a
//! game blocked from its opponent stays logged in. Nothing is penalised here.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::Serialize;
use sqlx::PgConnection;
use time::OffsetDateTime;

/// The latest RANKED matches of each player that are looked at.
pub const WINDOW: i64 = 20;
/// Players shown, the most broken off while behind first.
const SHOWN: usize = 50;

/// A player's last [`WINDOW`] RANKED matches, those a disconnect broke off.
#[derive(Debug, PartialEq, Serialize)]
pub struct Leaver {
    pub player_id: i64,
    pub name: String,
    /// The RANKED matches looked at (at most [`WINDOW`], 90 days back).
    pub ranked: i64,
    /// Broken off by a disconnect (not a desync, not a forfeit).
    pub broken: i64,
    /// Of those, by how the player stood at the break: behind in the broken
    /// game's score, or level there and behind in the series; level; ahead;
    /// or not known, the two reports of a game up to the break disagreeing.
    pub behind: i64,
    pub level: i64,
    pub ahead: i64,
    pub disputed: i64,
    /// Of those, the player's login left WFC before the opponent's (a hint:
    /// the game closed or its connection lost).
    pub left_first: i64,
    /// The opponents of the matches broken off while behind, each once.
    pub opponents: i64,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_broken_at: Option<OffsetDateTime>,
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

/// How `side` (`home` or `away`) stood when its match broke off, from the
/// match's games as both sides reported them; none when no disconnect broke
/// it off. By the broken game's score, and with it level by the series (the
/// games played to the end before the break); disputed when the two reports
/// of one of those games give other scores (a game alone is taken as it is).
pub fn stood(side: &str, games: &[Game]) -> Option<Stood> {
    use std::cmp::Ordering::{Equal, Greater, Less};
    let broken = games
        .iter()
        .filter(|game| game.ending == "disconnect")
        .map(|game| game.number)
        .min()?;
    // Each game up to the break once, both reports agreeing.
    let mut numbers: BTreeMap<i32, &Game> = BTreeMap::new();
    for game in games.iter().filter(|game| game.number <= broken) {
        if let Some(seen) = numbers.get(&game.number) {
            if (seen.home, seen.away) != (game.home, game.away) {
                return Some(Stood::Disputed);
            }
            // The ending its side saw: a break on either side is one.
            if game.ending != "normal" {
                numbers.insert(game.number, game);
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
    let (mut mine, mut theirs) = (0, 0);
    for game in numbers.range(..broken).map(|(_, game)| game) {
        if game.ending != "normal" {
            continue;
        }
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
    Some(match (for_.cmp(&against), mine.cmp(&theirs)) {
        (Less, _) | (Equal, Less) => Stood::Behind,
        (Greater, _) | (Equal, Greater) => Stood::Ahead,
        (Equal, Equal) => Stood::Level,
    })
}

/// The players with a RANKED match a disconnect broke off among their last
/// [`WINDOW`] (within 90 days), the most broken off while behind first.
pub async fn read(conn: &mut PgConnection) -> Result<Vec<Leaver>, sqlx::Error> {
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

    let mut players: BTreeMap<i64, (Leaver, HashSet<i64>)> = BTreeMap::new();
    for side in &sides {
        let (leaver, opponents) = players.entry(side.player_id).or_insert_with(|| {
            (
                Leaver {
                    player_id: side.player_id,
                    name: side.name.clone(),
                    ranked: 0,
                    broken: 0,
                    behind: 0,
                    level: 0,
                    ahead: 0,
                    disputed: 0,
                    left_first: 0,
                    opponents: 0,
                    last_broken_at: None,
                },
                HashSet::new(),
            )
        });
        leaver.ranked += 1;
        // A forfeit decides its match: it is a loss, not a disconnect.
        if side.forfeited {
            continue;
        }
        let Some(stood) = stood(
            &side.side,
            games.get(&side.match_id).map_or(&[], Vec::as_slice),
        ) else {
            continue;
        };
        leaver.broken += 1;
        leaver.last_broken_at = leaver.last_broken_at.max(Some(side.started_at));
        match stood {
            Stood::Behind => {
                leaver.behind += 1;
                if let Some(opponent) = side.opponent {
                    opponents.insert(opponent);
                }
            }
            Stood::Level => leaver.level += 1,
            Stood::Ahead => leaver.ahead += 1,
            Stood::Disputed => leaver.disputed += 1,
        }
        if let Some(left) = side.left_at
            && side.opponent_left_at.is_none_or(|theirs| left < theirs)
        {
            leaver.left_first += 1;
        }
    }
    let mut shown: Vec<Leaver> = players
        .into_values()
        .filter(|(leaver, _)| leaver.broken > 0)
        .map(|(mut leaver, opponents)| {
            leaver.opponents = opponents.len() as i64;
            leaver
        })
        .collect();
    shown.sort_by(|a, b| (b.behind, b.broken, &a.name).cmp(&(a.behind, a.broken, &b.name)));
    shown.truncate(SHOWN);
    Ok(shown)
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;
    use crate::admin::matches::tests::Games;

    #[sqlx::test]
    async fn a_player_who_breaks_off_losing_shows_first_with_who_left_wfc(pool: PgPool) {
        let games = Games::new(pool.clone()).await;
        let mut players = Vec::new();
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
            players.push(id);
        }
        // Anosch at home, Sam away: one played to the end, one broken off
        // with Sam 0-2 behind and Sam's login gone first, one Sam forfeited.
        for (ending, forfeited, sam_left) in [
            ("normal", false, false),
            ("disconnect", false, true),
            ("disconnect", true, false),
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
            for (side, profile, left) in
                [("home", games.anosch, false), ("away", games.sam, sam_left)]
            {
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
            }
            sqlx::query!(
                "INSERT INTO online_match_games (match_id, side, number, home_score, away_score,
                                                 home_captain, away_captain, stadium, ending,
                                                 seconds)
                 VALUES ($1, 'home', 1, 2, 0, 'mario', 'bowser', 'random', $2, 100)",
                id,
                ending,
            )
            .execute(&pool)
            .await
            .unwrap();
        }
        let mut conn = pool.acquire().await.unwrap();
        let shown = read(&mut conn).await.unwrap();
        assert_eq!(shown.len(), 2, "{shown:?}");
        assert_eq!(
            (
                shown[0].name.as_str(),
                shown[0].ranked,
                shown[0].broken,
                shown[0].behind
            ),
            ("Sam", 3, 1, 1)
        );
        assert_eq!((shown[0].left_first, shown[0].opponents), (1, 1));
        assert_eq!(
            (
                shown[1].name.as_str(),
                shown[1].broken,
                shown[1].ahead,
                shown[1].left_first
            ),
            ("Anosch", 1, 1, 0)
        );
        assert!(shown[0].last_broken_at.is_some());
        let _ = players;
    }

    /// A game as `_reporter` (home or away) saw it.
    fn game(_reporter: &str, number: i32, home: i32, away: i32, ending: &str) -> Game {
        Game {
            number,
            home,
            away,
            ending: ending.into(),
        }
    }

    #[test]
    fn a_match_played_to_the_end_did_not_break_off() {
        let games = [
            game("home", 1, 3, 1, "normal"),
            game("away", 1, 3, 1, "normal"),
        ];
        assert_eq!(stood("home", &games), None);
        // A desync is no one's doing.
        assert_eq!(stood("home", &[game("home", 1, 0, 2, "desync")]), None);
    }

    #[test]
    fn the_break_s_standing_goes_by_the_broken_game_then_the_series() {
        // Home won game 1; game 2 broke off at 0-2: home trails the broken
        // game (the break wins it the series).
        let games = [
            game("home", 1, 3, 0, "normal"),
            game("home", 2, 0, 2, "disconnect"),
        ];
        assert_eq!(stood("home", &games), Some(Stood::Behind));
        assert_eq!(stood("away", &games), Some(Stood::Ahead));
        // Away won game 1 and game 2 broke off level: home is behind in the
        // series.
        let games = [
            game("away", 1, 0, 1, "normal"),
            game("away", 2, 1, 1, "disconnect"),
        ];
        assert_eq!(stood("home", &games), Some(Stood::Behind));
        assert_eq!(stood("away", &games), Some(Stood::Ahead));
        // Nothing scored in a first game broken off: level.
        assert_eq!(
            stood("home", &[game("home", 1, 0, 0, "disconnect")]),
            Some(Stood::Level)
        );
    }

    #[test]
    fn two_reports_that_disagree_tell_nothing_of_either_side() {
        // Home's game says it led 2-0 at the break; away's says home trailed
        // 0-3: one of them lies (or missed a goal), so neither is counted.
        let games = [
            game("home", 1, 2, 0, "disconnect"),
            game("away", 1, 0, 3, "disconnect"),
        ];
        assert_eq!(stood("home", &games), Some(Stood::Disputed));
        assert_eq!(stood("away", &games), Some(Stood::Disputed));
        // An earlier game seen otherwise too.
        let games = [
            game("home", 1, 3, 0, "normal"),
            game("away", 1, 0, 3, "normal"),
            game("home", 2, 0, 0, "disconnect"),
        ];
        assert_eq!(stood("home", &games), Some(Stood::Disputed));
        // Agreeing, both as played; one report alone as it is (a game
        // closed sends none: the other's is the one).
        let games = [
            game("home", 1, 0, 1, "disconnect"),
            game("away", 1, 0, 1, "normal"),
        ];
        assert_eq!(stood("home", &games), Some(Stood::Behind));
        assert_eq!(stood("away", &games[1..]), None);
        assert_eq!(stood("home", &games[..1]), Some(Stood::Behind));
    }
}
