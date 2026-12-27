//! The live games the launcher's Live page lists (docs/reports.md, "Live
//! games"): the ranked matches whose games stream, the tournament sets under
//! way and the sets between friends both sides made viewable, with
//! their players, captains and sidekicks, how far the series is and the game
//! being played, and a Watch link for anyone. No other friends' matches and
//! no co-op sets' games: only those everyone may watch. Each holder
//! of a link takes a seat while they watch ([`crate::streams::Seats`]); the
//! list says how many watch and whether the seats are taken.
//!
//! Every launcher with the page open asks every few seconds: the database
//! is asked at most once in [`FRESH_FOR`], the seats each time.

use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use serde::Serialize;
use sqlx::PgPool;
use time::OffsetDateTime;
use tokio::sync::Mutex;

use crate::{
    admin::{self, Playing, PlayingSide},
    profiles::{
        countries::Flag,
        matches::{self, Told},
        tournaments::watched::{self, Named, SetMatch, WatchedSet},
    },
    reports::{coming::ComingMatch, report::Teams},
    streams::{self, Streams, Watched},
};

/// How long one look at the database answers.
const FRESH_FOR: Duration = Duration::from_secs(5);
/// Games listed at most.
const MOST_GAMES: usize = 100;

/// The list as the launcher gets it.
#[derive(Serialize)]
pub struct Live {
    games: Vec<LiveGame>,
    /// All the spectators' seats: how many are taken and how many there are
    /// (none: no limit), and whether an owner stopped the streams (every game
    /// is `full` then).
    seats: SeatCount,
}

#[derive(Clone, Copy, Serialize)]
struct SeatCount {
    taken: u32,
    total: Option<u32>,
    stopped: bool,
}

/// A game being played, or a tournament set between two of its games.
#[derive(Clone, Serialize)]
struct LiveGame {
    /// `ranked`, `tournament` or `friendly` (a viewable set's match; Recharged
    /// before 1.2.12 skips the kinds it doesn't know).
    kind: &'static str,
    /// The ranked or friendly match; none for a tournament set.
    #[serde(rename = "match")]
    match_id: Option<i64>,
    /// The tournament set; none for a ranked match.
    set: Option<i64>,
    tournament: Option<Tournament>,
    release: String,
    /// The games of the series (a tournament set's, whatever its matches'
    /// are).
    best_of: i32,
    home: LiveSide,
    away: LiveSide,
    /// Games won so far, of those that count.
    series: Teams<i32>,
    /// The game being played: its number in the series and its goals; none
    /// between two games of a set.
    game: Option<GameNow>,
    /// A match about to be played ([`super::coming`]): `captains` (its
    /// players have theirs) or `loading` (its stream begins).
    #[serde(skip_serializing_if = "Option::is_none")]
    coming: Option<&'static str>,
    /// When the match under way (or the set's last one) started; when a
    /// coming one was told of.
    #[serde(with = "time::serde::rfc3339")]
    started_at: OffsetDateTime,
    /// `recharged://watch/...` or `recharged://watch-set/...`: Recharged
    /// opens it and watches.
    watch: String,
    /// Spectators watching now.
    watching: u32,
    /// Its seats; none: no limit.
    seats: Option<u32>,
    /// No seat is free (its own, or the server's).
    full: bool,
}

#[derive(Clone, Serialize)]
struct Tournament {
    id: i64,
    name: String,
    /// `single`, `double` or `single_ash`, and the set's side, round and the
    /// side's last round: the launcher names the round from them.
    format: String,
    side: String,
    round: i32,
    last_round: i32,
}

#[derive(Clone, Serialize)]
struct LiveSide {
    name: String,
    /// The player's flag, if they show one.
    #[serde(flatten)]
    flag: Flag,
    /// The server's names (`donkey_kong`, `hammer_bro`); none for a side not
    /// known yet.
    captain: Option<String>,
    sidekicks: Vec<String>,
}

#[derive(Clone, Copy, Serialize)]
struct GameNow {
    number: i32,
    score: Teams<i32>,
}

/// The last look at the database: when, its games and what each one's
/// spectators watch.
type Looked = (Instant, Vec<LiveGame>, Vec<Watched>);

/// The last look at the database.
#[derive(Default)]
pub struct Cache {
    looked: Mutex<Option<Looked>>,
}

/// The list, with each game's seats as they are now; with `coming`, also the
/// ranked and friendly matches whose stream has not begun (a Recharged before 1.2.12
/// gives one up).
pub async fn list(
    pool: &PgPool,
    streams: &Streams,
    cache: &Cache,
    coming: bool,
) -> Result<Live, sqlx::Error> {
    let mut looked = cache.looked.lock().await;
    if looked
        .as_ref()
        .is_none_or(|(at, _, _)| at.elapsed() >= FRESH_FOR)
    {
        let (games, watched) = look(pool, streams).await?;
        *looked = Some((Instant::now(), games, watched));
    }
    let (_, games, watched) = looked.as_ref().unwrap();
    let limits = streams.seats.limits();
    let games = games
        .iter()
        .zip(watched)
        .filter(|(game, _)| {
            coming || game.set.is_some() || game.coming.is_none() || game.game.is_some()
        })
        .map(|(game, &watched)| LiveGame {
            watching: streams.seats.watching(watched),
            seats: limits.per_stream,
            full: streams.seats.full(watched),
            ..game.clone()
        })
        .collect();
    Ok(Live {
        games,
        seats: SeatCount {
            taken: streams.seats.taken(),
            total: limits.total,
            stopped: streams.seats.paused(),
        },
    })
}

/// The games from the database, and what each one's spectators watch.
async fn look(
    pool: &PgPool,
    streams: &Streams,
) -> Result<(Vec<LiveGame>, Vec<Watched>), sqlx::Error> {
    let now = streams::now();
    let mut games = Vec::new();
    let mut watched = Vec::new();
    // The tournament sets first: their matches are not listed again.
    let mut in_sets = HashSet::new();
    let coming = streams.coming.list();
    for (set, matches) in watched::under_way(pool, &coming).await? {
        in_sets.extend(matches.iter().map(|set_match| set_match.match_id));
        if let Some(game) = set_game(pool, streams, &set, &matches, &coming, now).await? {
            games.push(game);
            watched.push(Watched::Set(set.id));
        }
    }
    let playing = admin::playing(pool, None, MOST_GAMES as i64).await?;
    // Co-op sets' games are their players' own (docs/profiles.md, "Co-op
    // against the CPU").
    let ids: Vec<i64> = playing.iter().map(|playing| playing.id).collect();
    in_sets.extend(coop_games(pool, &ids).await?);
    let mut listed = Vec::new();
    for coming in &coming {
        listed.push((coming.playing(pool).await?, Some(coming.phase.as_str())));
    }
    listed.extend(
        playing
            .into_iter()
            .filter(|playing| streams.live(playing.id))
            .map(|playing| (playing, None)),
    );
    let told: Vec<Told> = listed
        .iter()
        .map(|(playing, _)| Told {
            profiles: [playing.profiles.home, playing.profiles.away],
            since: playing.started_at,
        })
        .collect();
    let viewable = matches::viewable(pool, &told).await?;
    for ((playing, coming), viewable) in listed.into_iter().zip(viewable) {
        let kind = match playing.mode.as_str() {
            "ranked" => "ranked",
            _ if viewable => "friendly",
            _ => continue,
        };
        if in_sets.contains(&playing.id) {
            continue;
        }
        let ticket = streams.public_ticket(playing.id, now);
        games.push(LiveGame {
            kind,
            match_id: Some(playing.id),
            set: None,
            tournament: None,
            watch: streams::watch_link(playing.id, &ticket, &playing.release),
            release: playing.release,
            best_of: playing.best_of,
            home: side(&playing.sides.home),
            away: side(&playing.sides.away),
            series: playing.score,
            game: game_now(streams, playing.id, playing.playing)
                .map(|(number, score)| GameNow { number, score }),
            coming,
            started_at: playing.started_at,
            watching: 0,
            seats: None,
            full: false,
        });
        watched.push(Watched::Match(playing.id));
    }
    games.truncate(MOST_GAMES);
    watched.truncate(MOST_GAMES);
    Ok((games, watched))
}

/// Those of the online matches `ids` that are games of a co-op set.
async fn coop_games(pool: &PgPool, ids: &[i64]) -> Result<Vec<i64>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_scalar!(
        r#"SELECT id AS "id!" FROM unnest($1::BIGINT[]) AS id WHERE coop_online_match(id)"#,
        ids,
    )
    .fetch_all(pool)
    .await
}

/// The game of `match_id` being played and its goals: as a side's game told
/// them last, else the game streaming, which no goal was told of yet.
fn game_now(
    streams: &Streams,
    match_id: i64,
    told: Option<(i32, Teams<i32>)>,
) -> Option<(i32, Teams<i32>)> {
    told.or_else(|| {
        let number = streams.streaming(match_id)?;
        Some((number, Teams { home: 0, away: 0 }))
    })
}

fn side(playing: &PlayingSide) -> LiveSide {
    LiveSide {
        name: playing.name.clone(),
        flag: playing.flag.clone(),
        captain: Some(playing.captain.clone()),
        sidekicks: playing.sidekicks.clone(),
    }
}

/// A set under way as the list shows it: its players in the set's places,
/// the captains and sidekicks of the match under way (else of the last one),
/// the games each won and the game being played.
async fn set_game(
    pool: &PgPool,
    streams: &Streams,
    set: &WatchedSet,
    matches: &[SetMatch],
    coming: &[ComingMatch],
    now: i64,
) -> Result<Option<LiveGame>, sqlx::Error> {
    let Some((home_player, away_player)) = set.players else {
        return Ok(None);
    };
    let Some(current) = matches
        .iter()
        .rev()
        .find(|set_match| set_match.in_progress)
        .or_else(|| matches.last())
    else {
        return Ok(None);
    };
    let mut named = watched::named(pool, &[home_player, away_player]).await?;
    let mut player = |id: i64| {
        named.remove(&id).unwrap_or(Named {
            name: String::new(),
            flag: Flag::default(),
        })
    };
    let (home_named, away_named) = (player(home_player), player(away_player));
    // The match's sides in the set's places: flipped when the set's home
    // player played the match's away side.
    let coming = coming.iter().find(|coming| coming.id == current.match_id);
    let playing = match coming {
        Some(coming) => Some(coming.playing(pool).await?),
        None => admin::playing(pool, Some(&[current.match_id]), 1)
            .await?
            .pop(),
    };
    let in_places = |sides: Option<&Teams<PlayingSide>>, home: bool| {
        let sides = sides?;
        let side = if home != current.flipped {
            &sides.home
        } else {
            &sides.away
        };
        Some(side.clone())
    };
    let sides = playing.as_ref().map(|playing| &playing.sides);
    let place = |named: Named, side: Option<PlayingSide>| LiveSide {
        name: if named.name.is_empty() {
            side.as_ref()
                .map(|side| side.name.clone())
                .unwrap_or_default()
        } else {
            named.name
        },
        flag: named.flag,
        captain: side.as_ref().map(|side| side.captain.clone()),
        sidekicks: side.map(|side| side.sidekicks).unwrap_or_default(),
    };
    let home = place(home_named, in_places(sides, true));
    let away = place(away_named, in_places(sides, false));
    let game = playing
        .as_ref()
        .filter(|_| current.in_progress)
        .and_then(|playing| game_now(streams, playing.id, playing.playing))
        .map(|(number, score)| GameNow {
            number: watched::number_of(matches, current.match_id, number),
            score: if current.flipped {
                Teams {
                    home: score.away,
                    away: score.home,
                }
            } else {
                score
            },
        });
    let release = watched::release(pool, set).await?;
    let started_at = playing.as_ref().map_or(
        set.since.unwrap_or_else(OffsetDateTime::now_utc),
        |playing: &Playing| playing.started_at,
    );
    let ticket = streams.public_set_ticket(set.id, now);
    Ok(Some(LiveGame {
        kind: "tournament",
        match_id: None,
        set: Some(set.id),
        tournament: Some(Tournament {
            id: set.tournament_id,
            name: set.tournament.clone(),
            format: set.format.clone(),
            side: set.side.clone(),
            round: set.round,
            last_round: set.last_round,
        }),
        watch: streams::watch_set_link(set.id, &ticket, &release),
        release,
        best_of: set.best_of,
        home,
        away,
        series: watched::standing(matches),
        game,
        coming: coming.map(|coming| coming.phase.as_str()),
        started_at,
        watching: 0,
        seats: None,
        full: false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        admin::Games,
        profiles::players::{self, Identity},
    };

    /// The games of a co-op set are not listed (docs/profiles.md, "Co-op
    /// against the CPU"); a set between two sides' are.
    #[sqlx::test]
    async fn a_co_op_sets_games_are_left_out(pool: PgPool) {
        let games = Games::new(pool).await;
        let pool = &games.pool;
        let match_id = games
            .send(&games.report(games.anosch, 100, "home", "start"))
            .await;
        let mut ids = Vec::new();
        for name in ["mario", "peach"] {
            let identity = Identity {
                provider: "test",
                external_id: name,
                username: name,
                display_name: name,
                avatar_url: None,
            };
            ids.push(players::sign_in(pool, &identity).await.unwrap());
        }
        players::bind_wfc(pool, ids[0], games.anosch).await.unwrap();
        let set = async |coop: bool| {
            sqlx::query!(
                "INSERT INTO matches (kind, state, home, away, rule_set, rules, rules_hash,
                                      playing_at, coop)
                 VALUES ('test', 'accepted', $1, $2, 'x', '{}', 'h', now(), $3)",
                ids[0],
                ids[1],
                coop,
            )
            .execute(pool)
            .await
            .unwrap();
        };
        set(false).await;
        assert!(coop_games(pool, &[match_id]).await.unwrap().is_empty());
        sqlx::query!("UPDATE matches SET state = 'finished'")
            .execute(pool)
            .await
            .unwrap();
        set(true).await;
        assert_eq!(coop_games(pool, &[match_id]).await.unwrap(), [match_id]);
    }
}
