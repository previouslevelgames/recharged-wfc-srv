//! `just preview`: the dashboard on 127.0.0.1 with made-up matches and desync
//! dossiers, to look at a page without Google or a game. A fake Google signs
//! anyone in who clicks Sign in; the data is a test database's, gone when it
//! stops. A test, so it reaches the server's own code: the reports and the
//! dossiers go in as the games' would.
//!
//! `just preview-dev`: the same dashboard on the development database
//! (DATABASE_URL), as it is: the matches games played against `just run`.

use std::{collections::HashMap, net::SocketAddr, sync::Arc, sync::Mutex};

use axum::{
    Form, Json, Router,
    extract::{Query, State},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::Url;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use super::{Config, matches::tests::Games};
use crate::game_stats::{self, Moment, ReplayStats};
use crate::profiles::{
    rules,
    tournaments::{
        bracket::Format,
        store::{self, NewTournament, Seeding},
    },
};
use crate::reports::{
    dossiers::{
        self, Dossier,
        tests::{dossier, field, step},
    },
    report::Side,
};

/// Where the browser opens it: PUBLIC_URL, which the sign-in returns to.
const ADDRESS: &str = "127.0.0.1:8080";
const EMAIL: &str = "preview@example.com";

#[sqlx::test]
#[ignore = "serves the dashboard until stopped: just preview"]
async fn preview_the_dashboard(pool: PgPool) {
    seed(&pool).await;
    seed_rushes(&pool).await;
    seed_queue(&pool).await;
    seed_api_keys(&pool).await;
    seed_maintenance(&pool).await;
    serve(pool, true).await;
}

/// Ranked Rushes: one running with its standings, one to publish, one
/// published last week and one in two weeks. Their players
/// signed in with Discord; each played RANKED against the others.
async fn seed_rushes(pool: &PgPool) {
    let names = ["Kiki", "Lumi", "Toadette99", "Rex", "Mona", "Pyro"];
    let mut profiles = Vec::new();
    for (n, name) in (1_i64..).zip(names) {
        let user_id = 7_000_000 + n;
        crate::accounts::log_in(pool, user_id).await.unwrap();
        let profile = crate::accounts::profile_login(
            pool,
            user_id,
            &format!("R4QE{n:07}"),
            Some(name),
            "10.0.0.9",
        )
        .await
        .unwrap()
        .profile_id;
        sqlx::query(
            "WITH player AS (INSERT INTO players (display_name) VALUES ($1) RETURNING player_id),
                  account AS (INSERT INTO player_identities (provider, external_id, player_id, username)
                              SELECT 'discord', $2, player_id, lower($1) FROM player)
             INSERT INTO player_wfc_profiles (profile_id, player_id) SELECT $3, player_id FROM player",
        )
        .bind(name)
        .bind(format!("90000000000000{n:04}"))
        .bind(profile)
        .execute(pool)
        .await
        .unwrap();
        profiles.push(profile);
    }
    // (winner, loser, the loser's ELO, hours ago): last week's, the one to
    // publish, then the running Rush's.
    let played: [(usize, usize, i32, f64); 19] = [
        (3, 0, 1210, 170.0),
        (3, 1, 980, 168.0),
        (2, 3, 1180, 166.0),
        (0, 2, 1110, 89.0),
        (0, 3, 1190, 88.0),
        (1, 4, 930, 87.0),
        (1, 5, 870, 86.0),
        (4, 5, 865, 85.0),
        (0, 1, 990, 40.0),
        (0, 2, 1105, 36.0),
        (0, 4, 1020, 30.0),
        (1, 2, 1100, 28.0),
        (1, 5, 870, 20.0),
        (1, 3, 1195, 12.0),
        (2, 3, 1190, 10.0),
        (3, 4, 905, 8.0),
        (4, 5, 860, 6.0),
        (5, 0, 1240, 3.0),
        (2, 5, 880, 1.0),
    ];
    for (winner, loser, elo, hours) in played {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO online_matches (release, mode, best_of, state, home_mii, away_mii,
                                         home_captain, away_captain, home_wins, away_wins, winner,
                                         started_at, ended_at)
             VALUES ('R4QE', 'ranked', 3, 'finished', $1, $2, 'mario', 'bowser', 2, 1, 'home',
                     now() - make_interval(hours => 0, secs => $3 * 3600 + 900),
                     now() - make_interval(secs => $3 * 3600))
             RETURNING match_id",
        )
        .bind(names[winner])
        .bind(names[loser])
        .bind(hours)
        .fetch_one(pool)
        .await
        .unwrap();
        for (side, profile, elo) in [
            ("home", profiles[winner], 1150),
            ("away", profiles[loser], elo),
        ] {
            sqlx::query(
                "INSERT INTO online_match_sides (match_id, side, profile_id, series, mii, opponent_mii,
                                                 home_captain, away_captain, release, rules, reason,
                                                 elo, elo_at)
                 VALUES ($1, $2, $3, $1, 'A', 'B', 'mario', 'bowser', 'R4QE', 0, 'decided', $4, now())",
            )
            .bind(id)
            .bind(side)
            .bind(profile)
            .bind(elo)
            .execute(pool)
            .await
            .unwrap();
        }
    }
    sqlx::query(
        "INSERT INTO ranked_rushes (name, starts_at, ends_at) VALUES
             ('December Rush', now() - interval '8 days', now() - interval '6 days'),
             ('Hot Saturday', now() - interval '90 hours', now() - interval '84 hours'),
             ('Weekend Rush', now() - interval '2 days', now() + interval '1 day 3 hours'),
             ('New Year Rush', now() + interval '14 days', now() + interval '16 days')",
    )
    .execute(pool)
    .await
    .unwrap();
    // The made-up RANKED matches of days ago still in progress would keep the
    // ended Rushes from being final.
    sqlx::query(
        "UPDATE online_matches SET state = 'abandoned'
         WHERE mode = 'ranked' AND state = 'in_progress' AND started_at < now() - interval '1 day'",
    )
    .execute(pool)
    .await
    .unwrap();
    crate::profiles::rushes::store::settle_due(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE ranked_rushes SET published_at = settled_at WHERE name = 'December Rush'")
        .execute(pool)
        .await
        .unwrap();
}

/// Two daily maintenance runs, one with a failed task, an owner's run, and
/// when it runs.
/// The RANKED queue with the Rushes' players: one waits in the launcher,
/// kept from another who blocked them and plays a friend; two have an offer
/// one accepted; two more go to RANKED. Before that, a played offer two
/// hours ago, one declined, and someone who closed Recharged.
async fn seed_queue(pool: &PgPool) {
    let ids: HashMap<String, i64> = sqlx::query_as::<_, (String, i64)>(
        "SELECT display_name, player_id FROM players WHERE display_name = ANY($1)",
    )
    .bind(vec!["Kiki", "Lumi", "Toadette99", "Rex", "Mona", "Pyro"])
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .collect();
    let [kiki, lumi, toadette, rex, mona, pyro] =
        ["Kiki", "Lumi", "Toadette99", "Rex", "Mona", "Pyro"].map(|name| ids[name]);
    sqlx::query(
        "UPDATE players SET heartbeat_at = now() - interval '4 seconds',
                            activity = CASE player_id WHEN $1 THEN 'match' WHEN $2 THEN 'match'
                                                      WHEN $3 THEN 'game' END,
                            match_kind = CASE player_id WHEN $1 THEN 'friends' WHEN $2 THEN 'cpu' END
         WHERE player_id = ANY($4)",
    )
    .bind(mona)
    .bind(pyro)
    .bind(rex)
    .bind(vec![kiki, lumi, toadette, rex, mona, pyro])
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO blocks (player_id, blocked_id) VALUES ($1, $2)")
        .bind(mona)
        .bind(kiki)
        .execute(pool)
        .await
        .unwrap();
    // A stay: (player, via, joined, ended and how; minutes ago).
    let stay = |player: i64, via: &'static str, joined: f64, ended: Option<(f64, &'static str)>| async move {
        sqlx::query_scalar::<_, i64>(
            "INSERT INTO ranked_queue (player_id, via, game, joined_at, ended_at, outcome, left_for)
             VALUES ($1, $2, 'R4QE', now() - make_interval(secs => $3 * 60),
                     now() - make_interval(secs => $4 * 60), $5,
                     CASE WHEN $5 = 'left' THEN 'cup' END)
             RETURNING entry_id",
        )
        .bind(player)
        .bind(via)
        .bind(joined)
        .bind(ended.map(|(minutes, _)| minutes))
        .bind(ended.map(|(_, outcome)| outcome))
        .fetch_one(pool)
        .await
        .unwrap()
    };
    // An offer: (entries, offered, accepted by each, going, ended and how;
    // minutes ago).
    let offer = |entries: [i64; 2],
                 offered: f64,
                 accepted: [Option<f64>; 2],
                 going: Option<f64>,
                 ended: Option<(f64, &'static str)>| async move {
        let offer_id: i64 = sqlx::query_scalar(
            "INSERT INTO ranked_offers (first_entry, second_entry, offered_at, first_accepted_at,
                                        second_accepted_at, going_at, ended_at, outcome)
             VALUES ($1, $2, now() - make_interval(secs => $3 * 60),
                     now() - make_interval(secs => $4 * 60), now() - make_interval(secs => $5 * 60),
                     now() - make_interval(secs => $6 * 60), now() - make_interval(secs => $7 * 60),
                     $8)
             RETURNING offer_id",
        )
        .bind(entries[0])
        .bind(entries[1])
        .bind(offered)
        .bind(accepted[0])
        .bind(accepted[1])
        .bind(going)
        .bind(ended.map(|(minutes, _)| minutes))
        .bind(ended.map(|(_, outcome)| outcome))
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query("UPDATE ranked_queue SET offer_id = $1 WHERE entry_id = ANY($2)")
            .bind(offer_id)
            .bind(entries.to_vec())
            .execute(pool)
            .await
            .unwrap();
    };

    // Two hours ago: Kiki and Rex played; Lumi declined Mona, who left for a
    // cup later; Pyro closed Recharged.
    let played = [
        stay(kiki, "launcher", 140.0, Some((120.0, "played"))).await,
        stay(rex, "game", 130.0, Some((120.0, "played"))).await,
    ];
    offer(
        played,
        125.0,
        [Some(125.0), Some(124.5)],
        Some(124.5),
        Some((120.0, "played")),
    )
    .await;
    let declined = [
        stay(lumi, "game", 55.0, Some((50.0, "declined"))).await,
        stay(mona, "notice", 52.0, Some((40.0, "left"))).await,
    ];
    offer(
        declined,
        50.5,
        [None, Some(50.4)],
        None,
        Some((50.0, "declined")),
    )
    .await;
    stay(pyro, "game", 30.0, Some((25.0, "gone"))).await;

    // Now.
    let kiki_now = stay(kiki, "launcher", 3.2, None).await;
    sqlx::query("UPDATE ranked_queue SET notice = 'opponent_gone' WHERE entry_id = $1")
        .bind(kiki_now)
        .execute(pool)
        .await
        .unwrap();
    stay(mona, "game", 2.5, None).await;
    let offered = [
        stay(rex, "game", 1.4, None).await,
        stay(lumi, "notice", 0.4, None).await,
    ];
    offer(offered, 0.2, [Some(0.15), None], None, None).await;
    let going = [
        stay(toadette, "launcher", 6.0, None).await,
        stay(pyro, "game", 4.0, None).await,
    ];
    offer(going, 1.5, [Some(1.4), Some(1.0)], Some(1.0), None).await;
}

async fn seed_maintenance(pool: &PgPool) {
    crate::maintenance::note(crate::maintenance::Config::from_env().unwrap().as_ref());
    sqlx::query(
        r#"INSERT INTO maintenance_runs (started_at, finished_at, size_bytes, tasks)
           VALUES (now() - interval '2 days', now() - interval '2 days' + interval '41 seconds',
                   140230656,
                   '[{"task":"settle_idle","count":3,"bytes":null,"ms":12,"error":null},
                     {"task":"join_split","count":1,"bytes":null,"ms":30,"error":null},
                     {"task":"expired_sessions","count":17,"bytes":null,"ms":4,"error":null},
                     {"task":"orphan_replay_files","count":2,"bytes":91341,"ms":220,"error":null},
                     {"task":"old_runs","count":0,"bytes":null,"ms":1,"error":null},
                     {"task":"vacuum","count":0,"bytes":5242880,"ms":40310,"error":null}]'),
                  (now() - interval '1 day', now() - interval '1 day' + interval '38 seconds',
                   141557760,
                   '[{"task":"settle_idle","count":0,"bytes":null,"ms":9,"error":null},
                     {"task":"join_split","count":0,"bytes":null,"ms":22,"error":null},
                     {"task":"expired_sessions","count":4,"bytes":null,"ms":3,"error":null},
                     {"task":"orphan_replay_files","count":0,"bytes":null,"ms":0,
                      "error":"file: Permission denied (os error 13)"},
                     {"task":"old_runs","count":0,"bytes":null,"ms":1,"error":null},
                     {"task":"vacuum","count":0,"bytes":0,"ms":37900,"error":null}]')"#,
    )
    .execute(pool)
    .await
    .unwrap();
    // One an owner started from the page.
    sqlx::query(
        r#"INSERT INTO maintenance_runs (started_at, finished_at, started_by, size_bytes, tasks)
           VALUES (now() - interval '3 hours', now() - interval '3 hours' + interval '12 seconds',
                   $1, 141295616,
                   '[{"task":"settle_idle","count":1,"bytes":null,"ms":8,"error":null},
                     {"task":"join_split","count":0,"bytes":null,"ms":20,"error":null},
                     {"task":"expired_sessions","count":0,"bytes":null,"ms":2,"error":null},
                     {"task":"old_runs","count":0,"bytes":null,"ms":1,"error":null},
                     {"task":"vacuum","count":0,"bytes":262144,"ms":11800,"error":null}]')"#,
    )
    .bind(EMAIL)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "serves the dashboard until stopped: just preview-dev"]
async fn preview_the_dev_database() {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL, the development database's");
    serve(PgPool::connect(&url).await.unwrap(), false).await;
}

/// The dashboard on [`ADDRESS`], signed in by a fake Google, until stopped;
/// with made-up streams ([`seed_streams`]) when asked.
async fn serve(pool: PgPool, seed_streams_too: bool) {
    let google = fake_google().await;
    let mut config =
        Config::new(&format!("http://{ADDRESS}"), "preview", "preview", EMAIL).unwrap();
    config.google = google;
    // The preview's admin is an owner, for the owners' pages too.
    config.owners = vec![EMAIL.into()];
    // The game's routes, and the dashboard as on a server with profiles, a
    // mariostrikers.gg key and streams: every card of the Settings page, and
    // made-up streams on the Streams page when asked.
    let app = crate::App::new(pool.clone());
    let streams = Arc::<crate::streams::Streams>::default();
    // Held while it serves: the spectators of the Streams page.
    let _seats = if seed_streams_too {
        seed_streams(&pool, streams.clone()).await
    } else {
        Vec::new()
    };
    let router = app.router(None, None).merge(super::router(
        pool.clone(),
        pool,
        app.gpcm.clone(),
        app.master.clone(),
        app.activity.clone(),
        app.pairings.clone(),
        config,
        Some(false),
        true,
        Some(streams),
        None,
    ));
    let listener = tokio::net::TcpListener::bind(ADDRESS).await.unwrap();
    println!(
        "\nThe dashboard: http://{ADDRESS}/admin/monitoring (Sign in signs you in). Ctrl-C stops it.\n"
    );
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .unwrap();
}

/// Streams as on a busy evening: two days of samples with a restart's gap,
/// limits an owner set, two live matches with spectators (the first full),
/// an admin watching, and the meter running on made-up bytes.
async fn seed_streams(
    pool: &PgPool,
    streams: Arc<crate::streams::Streams>,
) -> Vec<crate::streams::Seat> {
    use crate::streams::{Holder, SeatLimits, Sent, Watched};
    sqlx::query(
        "INSERT INTO stream_samples (at, server, spectators, admins, downloads, joins, refused,
                                     ended, replays, live_bytes, catch_up_bytes, replay_bytes,
                                     games)
         SELECT at, 'preview', spectators, (minute % 97 < 20)::int, (minute % 13 = 0)::int,
                spectators / 4, greatest(0, spectators - 28), (minute = 900)::int * 3,
                (minute % 13 = 0)::int, spectators * 30720::bigint,
                (spectators / 4) * 180000::bigint, (minute % 13 = 0)::int * 61440::bigint,
                greatest(1, spectators / 6)
         FROM (SELECT date_trunc('minute', now()) - make_interval(mins => minute) AS at, minute,
                      greatest(0, round(14 + 12 * sin(minute / 230.0) + 4 * sin(minute / 17.0)))::int
                          AS spectators
               FROM generate_series(1, 2880) AS minute
               WHERE minute NOT BETWEEN 600 AND 640) AS minutes",
    )
    .execute(pool)
    .await
    .unwrap();
    let limits = SeatLimits {
        per_stream: Some(6),
        total: Some(32),
        per_address: Some(2),
        catch_up_kib: Some(512),
    };
    crate::streams::store_seat_limits(pool, limits, EMAIL)
        .await
        .unwrap();
    streams.apply_limits(limits);

    let matches: Vec<i64> =
        sqlx::query_scalar("SELECT match_id FROM online_matches ORDER BY match_id DESC LIMIT 2")
            .fetch_all(pool)
            .await
            .unwrap();
    for &match_id in &matches {
        streams.feed(match_id, 1, 0, &vec![0; 48 * 1024]).unwrap();
    }
    let address = |n: u8| std::net::IpAddr::from([203, 0, 113, n]);
    let mut seats = Vec::new();
    for n in 0..6 {
        let watched = Watched::Match(matches[0]);
        seats.push(
            streams
                .seats
                .take(watched, Holder::Public, address(n))
                .unwrap(),
        );
    }
    for n in 6..9 {
        let watched = Watched::Match(matches[1]);
        seats.push(
            streams
                .seats
                .take(watched, Holder::Public, address(n))
                .unwrap(),
        );
    }
    let watched = Watched::Match(matches[1]);
    seats.push(
        streams
            .seats
            .take(watched, Holder::Admin, address(100))
            .unwrap(),
    );

    // Half a KB a second for each spectator; now and then one who catches
    // up, and a replay.
    let meter = streams.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(std::time::Duration::from_millis(250));
        for tick in 0u64.. {
            every.tick().await;
            meter.meter.sent(Sent::Live, 10 * 128);
            if tick % 40 == 0 {
                meter.meter.sent(Sent::CatchUp, 160 * 1024);
            }
            if tick % 120 == 0 {
                meter.meter.replay_sent();
                meter.meter.sent(Sent::Replay, 60 * 1024);
            }
        }
    });
    tokio::spawn(streams.run_meter(pool.clone(), "preview"));
    seats
}

const BUILD: &str = "1.1.6+g0123456789ab";
/// Systems, as the reports' `os` and the dossiers' `platform`.
type System = (&'static str, &'static str);
const LINUX: System = ("Linux (SteamOS), x86_64", "linux x86_64");
const WINDOWS: System = ("Windows 11 (26100), x86_64", "windows x86_64");
const WINE: System = (
    "Windows 11 (26100), x86_64, Wine 9.0 on Linux",
    "windows x86_64",
);

/// Two keys of the public API: one in use from two addresses, one revoked.
async fn seed_api_keys(pool: &PgPool) {
    sqlx::query(
        "WITH made AS (
             INSERT INTO api_keys (name, note, prefix, sha256, actions, created_by, created_at,
                                   expires_at, revoked_by, revoked_at)
             VALUES ('Kestrel training', 'Ranked replays for the bot', 'rwfc_Kx7Qa2B',
                     sha256('preview-1'), '{replays}', 'owner@example.com',
                     now() - interval '3 days', now() + interval '90 days', NULL, NULL),
                    ('Old test key', '', 'rwfc_T3stK3y', sha256('preview-2'), '{replays}',
                     'owner@example.com', now() - interval '20 days', NULL,
                     'owner@example.com', now() - interval '12 days')
             RETURNING api_key_id, name)
         INSERT INTO api_key_addresses (api_key_id, address, country, first_at, last_at,
                                        requests, downloads)
         SELECT api_key_id, address, country, now() - first, now() - last, requests, downloads
         FROM made
         JOIN (VALUES ('Kestrel training', '203.0.113.7', 'CH', interval '3 days',
                       interval '4 minutes', 412, 380),
                      ('Kestrel training', '2001:db8::17', 'DE', interval '1 day',
                       interval '2 hours', 35, 31),
                      ('Old test key', '198.51.100.20', NULL, interval '20 days',
                       interval '12 days', 3, 0))
             AS used (name, address, country, first, last, requests, downloads)
             USING (name)",
    )
    .execute(pool)
    .await
    .unwrap();
}

/// One match for each thing the Desync dossiers card tells apart. Each goes
/// as a Recharged build's would: the start, the game that went out of sync,
/// the end it stopped (`abandoned`, by a `desync`), then the dossiers.
async fn seed(pool: &PgPool) {
    let games = Games::new(pool.clone()).await;
    // Anosch's profile is the Recharged player Birnen's: the pages show
    // "Birnen (Anosch)". Sam's player has the Mii's name: just "Sam".
    sqlx::query(
        "WITH named AS (INSERT INTO players (display_name) VALUES ('Birnen'), ('Sam')
                        RETURNING player_id, display_name)
         INSERT INTO player_wfc_profiles (profile_id, player_id)
         SELECT CASE display_name WHEN 'Birnen' THEN $1 ELSE $2 END, player_id FROM named",
    )
    .bind(games.anosch)
    .bind(games.sam)
    .execute(pool)
    .await
    .unwrap();

    // The same binary, a value: field 1 of the desync's step.
    let (home, mut away) = series(&games, 1_792_000_000, [LINUX, LINUX]).await;
    away.steps[1] = step(4812, &[1, 9, 3]);
    send(pool, &[home, away]).await;

    // The same binary, another place: the games ran different code. A
    // DebugPrintf branch one side took and the other did not.
    let (mut home, away) = series(&games, 1_792_100_000, [LINUX, LINUX]).await;
    let mut branch = field(0xB012_3456, 0);
    branch.bytes[..12].copy_from_slice(b"shoot power ");
    branch.size = 20;
    home.steps[0].fields[2] = branch;
    send(pool, &[home, away]).await;

    // Linux against Windows: the same code at other offsets, a pose apart.
    let (mut home, mut away) = series(&games, 1_792_200_000, [LINUX, WINDOWS]).await;
    for field in away.steps.iter_mut().flat_map(|step| &mut step.fields) {
        field.caller += 0x4_0000;
    }
    let pose = |x: f32| {
        let mut pose = field(0xF000_1203, 0);
        pose.size = 64;
        pose.hash = x.to_bits();
        pose.bytes[..4].copy_from_slice(&x.to_le_bytes());
        pose
    };
    home.steps[1].fields.push(pose(1.25));
    away.steps[1].fields.push(pose(1.250_000_1));
    send(pool, &[home, away]).await;

    // Every field the same: the seed, or state outside the checksum.
    let (home, away) = series(&games, 1_792_300_000, [LINUX, WINE]).await;
    send(pool, &[home, away]).await;

    // One side's alone: the other's dossier did not come (yet).
    let (home, _) = series(&games, 1_792_400_000, [LINUX, WINDOWS]).await;
    send(pool, &[home]).await;

    // Tournaments halfway, for the bracket: a double elimination of 8 and
    // a single one of 12 with its ash bracket.
    tournament(pool, "Winter Cup", Format::Double, 8, Some(9)).await;
    tournament(pool, "Ash Open", Format::SingleAsh, 12, Some(7)).await;
    // One still taking entries, for the seeds the admin gives.
    tournament(pool, "Spring Open", Format::Single, 6, None).await;
    // Two entered by their Discord accounts who never signed in here.
    let spring: i64 =
        sqlx::query_scalar("SELECT tournament_id FROM tournaments WHERE name = 'Spring Open'")
            .fetch_one(pool)
            .await
            .unwrap();
    for (discord_id, name) in [
        ("402081736271085570", "kirbo_fan"),
        ("551209847316217856", "Tekko"),
    ] {
        store::enter(pool, spring, discord_id, name)
            .await
            .unwrap()
            .unwrap();
    }
    // Finished sets recorded, for their Replay.
    recordings(pool, "Winter Cup").await;
    recordings(pool, "Ash Open").await;
    game_stats(&games).await;
}

/// Ranked series of Anosch and Sam over the last three weeks whose replays
/// had stats, for the Stats page: made-up characters, scores and counters,
/// stored as the server stores a kept replay's. One game in twelve was cut
/// short by a disconnect.
async fn game_stats(games: &Games) {
    let mut seed = 0x2545_f491_u32;
    let mut next = move |below: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % below
    };
    for n in 0..40 {
        let home = games.report(games.anosch, 1_800_000_000 + n, "home", "start");
        let away = games.report(games.sam, 1_810_000_000 + n, "away", "start");
        let match_id = games.send(&home).await;
        games.send(&away).await;
        let days_ago = next(21);
        for number in 1..=1 + next(3) as i32 {
            let score = [next(8) as i32, next(8) as i32];
            let ending = if next(12) == 0 {
                "disconnect"
            } else {
                "normal"
            };
            for report in [&home, &away] {
                let mut report = Games::game(report.clone(), number, score[0], score[1]);
                report["game"]["ending"] = json!(ending);
                games.send(&report).await;
            }
            let mut counts = [[[0u32; game_stats::COUNTERS.len()]; 5]; 2];
            for (side, team) in counts.iter_mut().enumerate() {
                for _ in 0..score[side] {
                    team[next(4) as usize][11] += 1; // goals
                }
                for (slot, counts) in team.iter_mut().enumerate().take(4) {
                    for (counter, most) in [(0, 3), (1, 3), (2, 4), (13, 12), (18, 5), (20, 4)] {
                        counts[counter] = next(most + 1);
                    }
                    if slot > 0 {
                        counts[4] = next(3); // Skillshots
                    }
                }
                if next(4) == 0 {
                    let balls = 3 + next(4);
                    team[0][9] = balls; // Mega Strike
                    team[0][10] = next(balls + 1);
                }
            }
            // A moment for each shot, goal, hit and steal, home shooting at
            // the far goal.
            let mut moments = Vec::new();
            let mut step = 0;
            for (side, team) in counts.iter().enumerate() {
                for (slot, character) in team.iter().enumerate() {
                    for stat in [0, 1, 2, 4, 11, 18, 20] {
                        for _ in 0..character[stat] {
                            step += 20 + next(80);
                            let toward = if side == 0 { 1.0 } else { -1.0 };
                            let at = match stat {
                                11 => [0.0, 0.0],
                                0..=4 => [
                                    toward * (5.0 + next(250) as f32 / 10.0),
                                    next(300) as f32 / 10.0 - 15.0,
                                ],
                                _ => [
                                    next(600) as f32 / 10.0 - 30.0,
                                    next(340) as f32 / 10.0 - 17.0,
                                ],
                            };
                            moments.push(Moment {
                                step,
                                clock: Some(step as f32 / 50.0),
                                stat: stat as u8,
                                side: side as u8,
                                player: Some(slot as u8),
                                other: -1,
                                count: 1,
                                at,
                                ..Moment::default()
                            });
                        }
                    }
                }
            }
            let stats = ReplayStats {
                stadium: next(16) as i32,
                captains: [next(12) as i32, next(12) as i32],
                sidekicks: [
                    [next(8) as i32, next(8) as i32, next(8) as i32],
                    [next(8) as i32, next(8) as i32, next(8) as i32],
                ],
                steps: 9000 + next(3000),
                score,
                counts,
                moments,
                names: ["Anosch".into(), "Sam".into()],
                ..game_stats::tests::sample()
            };
            sqlx::query(
                "INSERT INTO replays (match_id, game, side, file, received_at)
                 VALUES ($1, $2, 'home', $3, now() - make_interval(days => $4, mins => $5))",
            )
            .bind(match_id)
            .bind(number)
            .bind(format!("preview/{match_id}-{number}.msc"))
            .bind(days_ago as i32)
            .bind(number * 5)
            .execute(&games.pool)
            .await
            .unwrap();
            game_stats::store(&games.pool, match_id, number, Some(&stats))
                .await
                .unwrap();
        }
        begun(games, match_id, days_ago).await;
    }
    // Friends sets, longer and without replays: they count only on the
    // Stats page's Ranked and friends.
    for n in 0..15 {
        let mut home = games.report(games.anosch, 1_820_000_000 + n, "home", "start");
        let mut away = games.report(games.sam, 1_830_000_000 + n, "away", "start");
        let best_of = [3, 5][next(2) as usize];
        for report in [&mut home, &mut away] {
            report["mode"] = json!("friends");
            report["best_of"] = json!(best_of);
        }
        let match_id = games.send(&home).await;
        games.send(&away).await;
        for number in 1..=(best_of / 2 + 1 + next(best_of as u32 / 2 + 1) as i32) {
            let seconds = 180 + next(120);
            for report in [&home, &away] {
                let mut report =
                    Games::game(report.clone(), number, next(6) as i32, next(6) as i32);
                report["game"]["seconds"] = json!(seconds);
                games.send(&report).await;
            }
        }
        begun(games, match_id, next(21)).await;
    }
}

/// Dates the start of match `match_id` `days_ago`.
async fn begun(games: &Games, match_id: i64, days_ago: u32) {
    sqlx::query(
        "UPDATE online_matches SET started_at = now() - make_interval(days => $2)
         WHERE match_id = $1",
    )
    .bind(match_id)
    .bind(days_ago as i32)
    .execute(&games.pool)
    .await
    .unwrap();
}

/// The finished sets of tournament `name` with both players, recorded as if
/// their games had been played online (best-of-one matches, the hosts taking
/// turns) and their replays kept: a 2-1 for the home player. The last such
/// set's replays were not kept: it has no Replay.
async fn recordings(pool: &PgPool, name: &str) {
    let sets: Vec<i64> = sqlx::query_scalar(
        "SELECT s.tournament_set_id FROM tournament_sets s JOIN tournaments t USING (tournament_id)
         WHERE t.name = $1 AND s.state = 'finished' AND s.home IS NOT NULL AND s.away IS NOT NULL
         ORDER BY s.round, s.position",
    )
    .bind(name)
    .fetch_all(pool)
    .await
    .unwrap();
    for (n, &set_id) in sets.iter().enumerate() {
        let kept = n + 1 < sets.len();
        for (number, (home, away, winner)) in [(10, 7, "home"), (8, 10, "away"), (10, 9, "home")]
            .into_iter()
            .enumerate()
        {
            let match_id: i64 = sqlx::query_scalar(
                "INSERT INTO online_matches (release, mode, best_of, state, home_mii, away_mii,
                                             home_captain, away_captain, winner, ended_at)
                 VALUES ('R4QE', 'friends', 1, 'finished', 'Anosch', 'Sam', 'wario', 'peach', 'home', now())
                 RETURNING match_id",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            if kept {
                sqlx::query(
                    "INSERT INTO replays (match_id, game, side, file) VALUES ($1, 1, 'home', $2)",
                )
                .bind(match_id)
                .bind(format!("preview/{match_id}-1.msc"))
                .execute(pool)
                .await
                .unwrap();
            }
            sqlx::query(
                "INSERT INTO tournament_set_games
                     (tournament_set_id, number, match_id, game, flipped, home_goals, away_goals,
                      winner, forfeit)
                 VALUES ($1, $2, $3, 1, $4, $5, $6, $7, false)",
            )
            .bind(set_id)
            .bind(number as i32 + 1)
            .bind(match_id)
            .bind(number % 2 == 1)
            .bind(home)
            .bind(away)
            .bind(winner)
            .execute(pool)
            .await
            .unwrap();
        }
        sqlx::query("UPDATE tournament_sets SET recorded_at = now() WHERE tournament_set_id = $1")
            .bind(set_id)
            .execute(pool)
            .await
            .unwrap();
    }
}

/// A tournament of `entrants` made-up players: started, its first `decided`
/// sets to play decided by the organizer, the home player winning; without
/// `decided`, still taking entries.
async fn tournament(
    pool: &PgPool,
    name: &str,
    format: Format,
    entrants: usize,
    decided: Option<usize>,
) {
    let rule_set = rules::list(pool)
        .await
        .unwrap()
        .into_iter()
        .find(|set| set.name == "Competitive")
        .unwrap();
    let new = NewTournament {
        name: name.to_owned(),
        organizer: None,
        format,
        rule_set,
        best_of: 3,
        semifinals_best_of: 3,
        finals_best_of: 5,
        max_entrants: None,
        registration_ends_at: None,
        starts_at: None,
    };
    let id = store::create(pool, &new).await.unwrap();
    for n in 0..entrants {
        let player_id: i64 = sqlx::query_scalar(
            "INSERT INTO players (display_name) VALUES ($1) RETURNING player_id",
        )
        .bind(format!("{name} player {}", n + 1))
        .fetch_one(pool)
        .await
        .unwrap();
        store::join(pool, id, player_id).await.unwrap().unwrap();
    }
    let Some(decided) = decided else {
        return;
    };
    store::start(pool, id, Seeding::Joined)
        .await
        .unwrap()
        .unwrap();
    for _ in 0..decided {
        let sets = store::sets(pool, id).await.unwrap();
        let Some(set) = sets.iter().find(|set| set.state == "ready") else {
            break;
        };
        store::decide(pool, id, set.id, set.home)
            .await
            .unwrap()
            .unwrap();
    }
}

/// A new series between Anosch (home, on `systems[0]`) and Sam (away, on
/// `systems[1]`) whose first game went out of sync at frame 4812, as both
/// games report it; the dossiers they would send.
async fn series(games: &Games, series: i64, systems: [System; 2]) -> (Dossier, Dossier) {
    let sides = [
        (games.anosch, series, "home", systems[0]),
        (games.sam, series + 1, "away", systems[1]),
    ];
    let report = |(profile_id, series, side, (os, _)): (i32, i64, &str, System), event: &str| {
        let mut report = games.report(profile_id, series, side, event);
        report["sidekicks"] =
            json!({"home": ["toad", "toad", "boo"], "away": ["koopa", "shy_guy", "birdo"]});
        report["build"] = json!(BUILD);
        report["os"] = json!(os);
        report
    };
    // Event by event, both sides' each time: the second game joins the
    // first's match while it is still open.
    for side in sides {
        games.send(&report(side, "start")).await;
    }
    for side in sides {
        let mut desync = Games::game(report(side, "game"), 1, 1, 0);
        desync["game"]["ending"] = json!("desync");
        desync["game"]["seconds"] = json!(97);
        desync["game"]["sync"] = json!({"check": "checksum", "frame": 4812});
        games.send(&desync).await;
    }
    for side in sides {
        let mut end = report(side, "end");
        end["reason"] = json!("abandoned");
        end["cause"] = json!("desync");
        games.send(&end).await;
    }
    let dossier = |side, (profile_id, series, _, (_, platform)): (i32, i64, &str, System)| {
        let mut dossier = dossier(side);
        (dossier.profile_id, dossier.series, dossier.game) = (profile_id, series, 1);
        dossier.build = BUILD.to_owned();
        dossier.platform = platform.to_owned();
        dossier
    };
    (dossier(Side::Home, sides[0]), dossier(Side::Away, sides[1]))
}

async fn send(pool: &PgPool, dossiers: &[Dossier]) {
    for dossier in dossiers {
        let body = dossier.encode();
        dossiers::store(pool, dossier, &body, "preview")
            .await
            .unwrap();
    }
}

/// A Google whose sign-in page lets anybody in as [`EMAIL`] at once.
#[derive(Clone, Default)]
struct FakeGoogle {
    /// By code: the sign-in's PKCE challenge and nonce.
    grants: Arc<Mutex<HashMap<String, (String, String)>>>,
}

async fn fake_google() -> super::GoogleEndpoints {
    let google = FakeGoogle::default();
    let app = Router::new()
        .route("/authorize", get(authorize))
        .route("/token", post(token))
        .with_state(google);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    super::GoogleEndpoints {
        authorize: Url::parse(&format!("http://{address}/authorize")).unwrap(),
        token: Url::parse(&format!("http://{address}/token")).unwrap(),
    }
}

async fn authorize(
    State(google): State<FakeGoogle>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let code = format!("code-{}", google.grants.lock().unwrap().len());
    google.grants.lock().unwrap().insert(
        code.clone(),
        (params["code_challenge"].clone(), params["nonce"].clone()),
    );
    let mut back = Url::parse(&params["redirect_uri"]).unwrap();
    back.query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &params["state"]);
    Redirect::to(back.as_str()).into_response()
}

async fn token(
    State(google): State<FakeGoogle>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Json<Value>, axum::http::StatusCode> {
    let field = |name: &str| form.get(name).map(String::as_str).unwrap_or_default();
    let (challenge, nonce) = google
        .grants
        .lock()
        .unwrap()
        .remove(field("code"))
        .ok_or(axum::http::StatusCode::BAD_REQUEST)?;
    if URL_SAFE_NO_PAD.encode(Sha256::digest(field("code_verifier")).as_slice()) != challenge {
        return Err(axum::http::StatusCode::BAD_REQUEST);
    }
    let encode = |value: Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let claims = json!({
        "iss": "https://accounts.google.com", "aud": "preview", "sub": "preview",
        "exp": time::OffsetDateTime::now_utc().unix_timestamp() + 3600, "nonce": nonce,
        "email": EMAIL, "email_verified": true, "name": "Preview",
    });
    Ok(Json(json!({
        "access_token": "preview", "expires_in": 3600, "token_type": "Bearer",
        "id_token": format!("{}.{}.signature", encode(json!({"alg": "RS256"})), encode(claims)),
    })))
}
