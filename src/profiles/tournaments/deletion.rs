//! Deleting a tournament (docs/tournaments.md, "Deleting a tournament"): an
//! admin's tool for one made to try something out, which shouldn't stay. It
//! goes as if it had never been made: its settings, entrants, the Discord
//! accounts still waiting for their place, its bracket's sets and their
//! recordings, the matches its players were paired for (with their reports),
//! and the online matches played as its games, with their sides, games,
//! replays and stats. The players stay, and so does whatever they played
//! outside it. Set games stay off the RANKED boards, so no board row goes.

use serde::Serialize;
use sqlx::{PgConnection, PgPool};

use crate::reports;

/// What deleting a tournament removes, as its first ask shows it and its
/// second does it.
#[derive(Debug, PartialEq, Serialize)]
pub struct Deletion {
    pub id: i64,
    pub name: String,
    /// `registration`, `running`, `finished` or `cancelled`.
    pub state: String,
    /// Its entrants, those who left included. The players stay.
    pub entrants: i64,
    /// Discord accounts entered by an admin, still waiting for their first
    /// sign-in.
    pub invites: i64,
    /// The sets of its bracket.
    pub sets: i64,
    /// The matches its players were paired for (a set's games, READY), with
    /// what their games reported.
    pub matches: i64,
    /// Of those, the ones still open: their players' launchers stop waiting.
    pub open: i64,
    /// The online matches played as its sets' games (as its page and a set's
    /// Watch count them), with their sides, games, replays and stats. An
    /// online match another tournament counts too stays.
    pub online_matches: i64,
    /// Of their replays, the files the server keeps.
    pub replays: i64,
}

/// What the delete leaves to do once it is done.
pub struct Deleted {
    pub deletion: Deletion,
    /// The open matches it removed: their pairings end.
    pub called_off: Vec<i64>,
    /// The replay files of the online matches it removed (`replays.file`).
    pub replay_files: Vec<String>,
}

/// Why a tournament can't be deleted now.
pub const NOT_FOUND: &str = "no such tournament";
pub const PLAYING: &str = "a game of its sets is played now: wait until it is over";

/// What deleting tournament `id` would remove, or why it can't be: no such
/// tournament, or a game of its sets in progress.
pub async fn plan(pool: &PgPool, id: i64) -> Result<Result<Deletion, &'static str>, sqlx::Error> {
    reports::settle_idle(pool).await?;
    let mut conn = pool.acquire().await?;
    Ok(plan_in(&mut conn, id).await?.map(|(deletion, ..)| deletion))
}

/// The plan, with the ids of the matches it removes, the open ones among
/// them, and of the online matches.
async fn plan_in(
    conn: &mut PgConnection,
    id: i64,
) -> Result<Result<(Deletion, Vec<i64>, Vec<i64>, Vec<i64>), &'static str>, sqlx::Error> {
    // Held until the delete is done: nothing joins or starts it meanwhile.
    let Some(tournament) = sqlx::query!(
        "SELECT name, state FROM tournaments WHERE tournament_id = $1 FOR UPDATE",
        id,
    )
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(Err(NOT_FOUND));
    };
    // A report after the delete would open its online match again, without
    // its start. Any game in progress of a set's player while the set had
    // them, whoever reported it.
    let playing = sqlx::query_scalar!(
        r#"SELECT EXISTS (
               SELECT 1 FROM tournament_sets s
               JOIN player_wfc_profiles b ON b.player_id IN (s.home, s.away)
               JOIN online_match_sides side ON side.profile_id = b.profile_id
               JOIN online_matches m ON m.match_id = side.match_id
               WHERE s.tournament_id = $1 AND m.state = 'in_progress'
                 AND m.started_at >= s.players_at
                 AND (s.state NOT IN ('finished', 'void') OR m.started_at <= s.updated_at)
           ) AS "playing!""#,
        id,
    )
    .fetch_one(&mut *conn)
    .await?;
    if playing {
        return Ok(Err(PLAYING));
    }

    let counts = sqlx::query!(
        r#"SELECT
             (SELECT count(*) FROM tournament_entrants WHERE tournament_id = $1) AS "entrants!",
             (SELECT count(*) FROM tournament_invites WHERE tournament_id = $1) AS "invites!",
             (SELECT count(*) FROM tournament_sets WHERE tournament_id = $1) AS "sets!""#,
        id,
    )
    .fetch_one(&mut *conn)
    .await?;
    let matches = sqlx::query!(
        r#"SELECT match_id, state IN ('challenged', 'accepted') AS "open!" FROM matches
           WHERE tournament_set_id IN (SELECT tournament_set_id FROM tournament_sets
                                       WHERE tournament_id = $1)
           ORDER BY match_id"#,
        id,
    )
    .fetch_all(&mut *conn)
    .await?;
    let open: Vec<i64> = matches
        .iter()
        .filter(|row| row.open)
        .map(|row| row.match_id)
        .collect();
    let matches: Vec<i64> = matches.into_iter().map(|row| row.match_id).collect();
    // A set's games are the online matches its two players play each other
    // once it has them (`watched::matches_by_set`), and the ones its
    // recording names.
    let online = sqlx::query_scalar!(
        r#"WITH set_games AS (
               SELECT s.tournament_id, m.match_id
               FROM tournament_sets s
               JOIN online_matches m
                 ON m.started_at >= s.players_at
                AND (s.state NOT IN ('finished', 'void') OR m.started_at <= s.updated_at)
               JOIN online_match_sides hs ON hs.match_id = m.match_id AND hs.side = 'home'
               JOIN player_wfc_profiles hb ON hb.profile_id = hs.profile_id
               JOIN online_match_sides aws ON aws.match_id = m.match_id AND aws.side = 'away'
               JOIN player_wfc_profiles ab ON ab.profile_id = aws.profile_id
               WHERE hb.player_id = s.home AND ab.player_id = s.away
                  OR hb.player_id = s.away AND ab.player_id = s.home
               UNION
               SELECT s.tournament_id, g.match_id
               FROM tournament_set_games g JOIN tournament_sets s USING (tournament_set_id)
               WHERE g.match_id IS NOT NULL
           )
           SELECT match_id AS "match_id!" FROM set_games WHERE tournament_id = $1
           EXCEPT
           SELECT match_id FROM set_games WHERE tournament_id <> $1
           ORDER BY 1"#,
        id,
    )
    .fetch_all(&mut *conn)
    .await?;
    let replays = sqlx::query_scalar!(
        r#"SELECT count(*) AS "replays!" FROM replays
           WHERE match_id = ANY($1) AND file IS NOT NULL"#,
        &online,
    )
    .fetch_one(&mut *conn)
    .await?;
    let deletion = Deletion {
        id,
        name: tournament.name,
        state: tournament.state,
        entrants: counts.entrants,
        invites: counts.invites,
        sets: counts.sets,
        matches: matches.len() as i64,
        open: open.len() as i64,
        online_matches: online.len() as i64,
        replays,
    };
    Ok(Ok((deletion, matches, open, online)))
}

/// Deletes tournament `id` and what [`plan`] lists, all at once. The caller
/// ends the pairings of [`Deleted::called_off`] and removes
/// [`Deleted::replay_files`]. Err: why not (as [`plan`]).
pub async fn delete(pool: &PgPool, id: i64) -> Result<Result<Deleted, &'static str>, sqlx::Error> {
    reports::settle_idle(pool).await?;
    let mut tx = pool.begin().await?;
    let (deletion, matches, called_off, online) = match plan_in(&mut tx, id).await? {
        Ok(planned) => planned,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let replay_files = sqlx::query_scalar!(
        r#"SELECT file AS "file!" FROM replays WHERE match_id = ANY($1) AND file IS NOT NULL"#,
        &online,
    )
    .fetch_all(&mut *tx)
    .await?;
    // Their reports go with them.
    sqlx::query!("DELETE FROM matches WHERE match_id = ANY($1)", &matches)
        .execute(&mut *tx)
        .await?;
    // Their sides, games, timelines, replays and stats go with them.
    sqlx::query!(
        "DELETE FROM online_matches WHERE match_id = ANY($1)",
        &online
    )
    .execute(&mut *tx)
    .await?;
    // Its entrants, invites, sets and their recordings go with it.
    sqlx::query!("DELETE FROM tournaments WHERE tournament_id = $1", id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Ok(Deleted {
        deletion,
        called_off,
        replay_files,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::{
        players::{self, Identity},
        rules,
        tournaments::{
            bracket::Format,
            store::{self, NewTournament, Seeding},
        },
    };

    async fn run(pool: &PgPool, sql: &str) {
        let mut conn = pool.acquire().await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&mut *conn)
            .await
            .unwrap();
    }

    async fn count(pool: &PgPool, sql: &str) -> i64 {
        let mut conn = pool.acquire().await.unwrap();
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(&mut *conn)
            .await
            .unwrap()
    }

    /// A player signed in, with a WFC profile of their own (`user_id`'s
    /// console).
    async fn player(pool: &PgPool, name: &str, user_id: i64) -> (i64, i32) {
        let id = name.to_lowercase();
        let player_id = players::sign_in(
            pool,
            &Identity {
                provider: "test",
                external_id: &id,
                username: name,
                display_name: name,
                avatar_url: None,
            },
        )
        .await
        .unwrap();
        crate::accounts::log_in(pool, user_id).await.unwrap();
        let profile_id = crate::accounts::profile_login(
            pool,
            user_id,
            &format!("R4QE{user_id:07}"),
            Some(name),
            "10.0.0.1",
        )
        .await
        .unwrap()
        .profile_id;
        run(
            pool,
            &format!(
                "INSERT INTO player_wfc_profiles (profile_id, player_id) VALUES ({profile_id}, {player_id})"
            ),
        )
        .await;
        (player_id, profile_id)
    }

    /// A tournament of `players`, started (each first-round set to play).
    async fn tournament(pool: &PgPool, name: &str, players: &[i64]) -> i64 {
        let rule_set = rules::list(pool)
            .await
            .unwrap()
            .into_iter()
            .find(|set| set.name == "Competitive")
            .unwrap();
        let id = store::create(
            pool,
            &NewTournament {
                name: name.into(),
                organizer: None,
                format: Format::Single,
                rule_set,
                best_of: 3,
                semifinals_best_of: 3,
                finals_best_of: 3,
                max_entrants: None,
                registration_ends_at: None,
                starts_at: None,
            },
        )
        .await
        .unwrap();
        for &player_id in players {
            store::join(pool, id, player_id).await.unwrap().unwrap();
        }
        store::start(pool, id, Seeding::Joined)
            .await
            .unwrap()
            .unwrap();
        id
    }

    /// An online match between two profiles, both sides reported, in
    /// `state`, started `minutes` from now (negative: before). Its id.
    async fn online_match(pool: &PgPool, state: &str, home: i32, away: i32, minutes: i32) -> i64 {
        let match_id: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "INSERT INTO online_matches (release, mode, best_of, state, home_mii, away_mii,
                                         home_captain, away_captain, started_at)
             VALUES ('R4QE', 'ranked', 1, '{state}', 'A', 'B', 'mario', 'wario',
                     now() + interval '{minutes} minutes')
             RETURNING match_id"
        )))
        .fetch_one(pool)
        .await
        .unwrap();
        for (side, profile) in [("home", home), ("away", away)] {
            run(
                pool,
                &format!(
                    "INSERT INTO online_match_sides (match_id, side, profile_id, series, mii,
                                                     opponent_mii, home_captain, away_captain, release)
                     VALUES ({match_id}, '{side}', {profile}, {match_id}, 'A', 'B', 'mario', 'wario', 'R4QE')"
                ),
            )
            .await;
        }
        match_id
    }

    /// The first-round set of tournament `id` that `player` plays.
    async fn set_of(pool: &PgPool, id: i64, player: i64) -> i64 {
        count(
            pool,
            &format!(
                "SELECT tournament_set_id FROM tournament_sets
                 WHERE tournament_id = {id} AND {player} IN (home, away) AND round = 1"
            ),
        )
        .await
    }

    /// The sets of tournament `id` that have their players got them
    /// `minutes` ago.
    async fn players_since(pool: &PgPool, id: i64, minutes: i32) {
        run(
            pool,
            &format!(
                "UPDATE tournament_sets SET players_at = now() - interval '{minutes} minutes'
                 WHERE tournament_id = {id} AND home IS NOT NULL AND away IS NOT NULL"
            ),
        )
        .await;
    }

    /// A match of set `set_id` between `home` and `away` in `state`.
    async fn set_match(pool: &PgPool, set_id: i64, home: i64, away: i64, state: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "INSERT INTO matches (kind, state, home, away, rule_set, rules, rules_hash,
                                  tournament_set_id)
             VALUES ('test', '{state}', {home}, {away}, 'x', '{{}}', 'h', {set_id})
             RETURNING match_id"
        )))
        .fetch_one(pool)
        .await
        .unwrap()
    }

    #[sqlx::test]
    async fn a_tournament_goes_with_everything_of_it_and_nothing_else(pool: PgPool) {
        let (birnen, birnens) = player(&pool, "Birnen", 11).await;
        let (kiki, kikis) = player(&pool, "Kiki", 12).await;
        let (sam, sams) = player(&pool, "Sam", 13).await;
        let (anosch, anoschs) = player(&pool, "Anosch", 14).await;
        // Birnen plays Kiki and Sam plays Anosch in the test cup (seeds 0
        // and 3, 1 and 2); Birnen and Kiki also meet in another tournament.
        let cup = tournament(&pool, "Test cup", &[birnen, sam, anosch, kiki]).await;
        run(
            &pool,
            &format!(
                "INSERT INTO tournament_invites (tournament_id, discord_id, name)
                 VALUES ({cup}, '123456789012345678', 'waiting')"
            ),
        )
        .await;
        // Its sets got their players an hour ago.
        players_since(&pool, cup, 60).await;
        let first = set_of(&pool, cup, birnen).await;
        let second = set_of(&pool, cup, sam).await;

        // Birnen and Kiki played the first set's game, its match finished;
        // the second set's match waits for READY.
        let finished = set_match(&pool, first, birnen, kiki, "finished").await;
        run(
            &pool,
            &format!(
                "INSERT INTO match_reports (match_id, player_id, games)
                 VALUES ({finished}, {birnen}, '[]')"
            ),
        )
        .await;
        let open = set_match(&pool, second, sam, anosch, "accepted").await;
        let game = online_match(&pool, "finished", birnens, kikis, -30).await;
        run(
            &pool,
            &format!(
                "INSERT INTO replays (match_id, game, side, file) VALUES
                     ({game}, 1, 'home', 'r/{game}-1.msc');
                 INSERT INTO tournament_set_games (tournament_set_id, number, match_id, game,
                                                   flipped, home_goals, away_goals, winner, forfeit)
                 VALUES ({first}, 1, {game}, 1, false, 2, 1, 'home', false)"
            ),
        )
        .await;
        // Before the set, and against someone else: not the cup's.
        let before = online_match(&pool, "finished", birnens, kikis, -120).await;
        let other = online_match(&pool, "finished", birnens, sams, -20).await;

        // Another tournament, which has had Birnen against Kiki for a
        // quarter of an hour: a game since is the other one's too, and stays.
        let other_cup = tournament(&pool, "Other cup", &[birnen, kiki]).await;
        players_since(&pool, other_cup, 15).await;
        let shared = online_match(&pool, "finished", kikis, birnens, -10).await;

        // A game in progress of a set's player waits.
        let playing = online_match(&pool, "in_progress", anoschs, sams, -5).await;
        assert_eq!(delete(&pool, cup).await.unwrap().err(), Some(PLAYING));
        assert_eq!(plan(&pool, cup).await.unwrap(), Err(PLAYING));
        run(
            &pool,
            &format!("UPDATE online_matches SET state = 'abandoned' WHERE match_id = {playing}"),
        )
        .await;
        assert_eq!(plan(&pool, 999).await.unwrap(), Err(NOT_FOUND));

        let planned = plan(&pool, cup).await.unwrap().unwrap();
        let deleted = delete(&pool, cup).await.unwrap().unwrap();
        assert_eq!(planned, deleted.deletion);
        assert_eq!(
            deleted.deletion,
            Deletion {
                id: cup,
                name: "Test cup".into(),
                state: "running".into(),
                entrants: 4,
                invites: 1,
                sets: 3,
                matches: 2,
                open: 1,
                // The first set's game and Sam's abandoned one with Anosch.
                online_matches: 2,
                replays: 1,
            }
        );
        assert_eq!(deleted.called_off, [open]);
        assert_eq!(deleted.replay_files, [format!("r/{game}-1.msc")]);

        // Nothing of the cup is left.
        for table in [
            format!("tournaments WHERE tournament_id = {cup}"),
            format!("tournament_entrants WHERE tournament_id = {cup}"),
            format!("tournament_invites WHERE tournament_id = {cup}"),
            format!("tournament_sets WHERE tournament_id = {cup}"),
            format!("tournament_set_games WHERE tournament_set_id IN ({first}, {second})"),
            format!("matches WHERE match_id IN ({finished}, {open})"),
            format!("match_reports WHERE match_id = {finished}"),
            format!("online_matches WHERE match_id IN ({game}, {playing})"),
            format!("online_match_sides WHERE match_id IN ({game}, {playing})"),
            format!("replays WHERE match_id = {game}"),
        ] {
            assert_eq!(
                count(&pool, &format!("SELECT count(*) FROM {table}")).await,
                0,
                "{table}"
            );
        }
        // The players, the other tournament and the games not the cup's stay.
        assert_eq!(count(&pool, "SELECT count(*) FROM players").await, 4);
        assert_eq!(
            count(
                &pool,
                &format!(
                    "SELECT count(*) FROM tournament_entrants WHERE tournament_id = {other_cup}"
                )
            )
            .await,
            2
        );
        let left: Vec<i64> =
            sqlx::query_scalar("SELECT match_id FROM online_matches ORDER BY match_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(left, [before, other, shared]);

        assert_eq!(delete(&pool, cup).await.unwrap().err(), Some(NOT_FOUND));
    }

    #[sqlx::test]
    async fn a_tournament_still_taking_entries_goes_too(pool: PgPool) {
        let (birnen, _) = player(&pool, "Birnen", 11).await;
        let rule_set = rules::list(&pool).await.unwrap().remove(0);
        let id = store::create(
            &pool,
            &NewTournament {
                name: "Try-out".into(),
                organizer: None,
                format: Format::Double,
                rule_set,
                best_of: 1,
                semifinals_best_of: 1,
                finals_best_of: 3,
                max_entrants: Some(8),
                registration_ends_at: None,
                starts_at: None,
            },
        )
        .await
        .unwrap();
        store::join(&pool, id, birnen).await.unwrap().unwrap();

        let deleted = delete(&pool, id).await.unwrap().unwrap();
        assert_eq!(
            (
                deleted.deletion.state.as_str(),
                deleted.deletion.entrants,
                deleted.deletion.sets,
                deleted.deletion.matches,
                deleted.deletion.online_matches,
            ),
            ("registration", 1, 0, 0, 0)
        );
        assert!(store::get(&pool, id).await.unwrap().is_none());
        assert!(!store::still_in_one(&pool, birnen).await.unwrap());
    }
}
