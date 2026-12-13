//! Registration and login as the port does them (docs/login.md): NAS
//! `acctcreate` and `login` over HTTP, GPCM over TCP with friend requests,
//! the master server's availability check and heartbeats over UDP, and the
//! server browser's lookup of a host and its messages to one over TCP, NAT
//! negotiation over UDP, and a Recharged build's match reports over HTTP
//! (docs/reports.md).

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use md5::{Digest, Md5};
use recharged_wfc_srv::App;
use sqlx::PgPool;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const GSBRCD: &str = "R4QEabcdefg";
const CLIENT_CHALLENGE: &str = "0123456789abcdefghijklmnopqrstuv";

#[sqlx::test]
async fn a_new_console_registers_logs_in_and_keeps_its_profile(pool: PgPool) {
    let server = Server::start(pool).await;

    let reply = server.nas(&[("action", b"acctcreate")]).await;
    assert_eq!(reply["returncd"], "002");
    assert_eq!(reply["datetime"].len(), 14);
    let user_id: i64 = reply["userid"].parse().unwrap();
    assert!((0..1 << 43).contains(&user_id));

    let (token, challenge) = server.nas_login(user_id).await;
    assert_eq!(challenge.len(), 8);

    // The first login of a Mii slot: DWC finds no login id in the profile,
    // stores one, checks it, and logs in again.
    let mut client = Client::connect(server.gpcm).await;
    let login = client.log_in(&token, &challenge).await;
    let profile_id = login["profileid"].clone();
    assert!(profile_id.parse::<i32>().unwrap() >= 1_000_000_000);
    assert_eq!(login["userid"], user_id.to_string());

    let profile = client.get_profile(&profile_id).await;
    assert_eq!(profile["lastname"], "");
    assert!(!profile["sig"].is_empty());
    client
        .send(&format!(
            r"\updatepro\\sesskey\{}\lastname\loginid123\partnerid\11\final\",
            login["sesskey"]
        ))
        .await;
    assert_eq!(
        client.get_profile(&profile_id).await["lastname"],
        "loginid123"
    );
    client.send(r"\logout\\final\").await;
    assert!(client.closed().await);

    // The same token again: the same profile.
    let mut client = Client::connect(server.gpcm).await;
    let again = client.log_in(&token, &challenge).await;
    assert_eq!(again["profileid"], profile_id);
    client
        .send(r"\status\1\sesskey\1\statstring\\locstring\bG9j\final\")
        .await;
    assert_eq!(client.get_profile(&profile_id).await["loc"], "bG9j");
}

#[sqlx::test]
async fn a_new_login_disconnects_the_old_one(pool: PgPool) {
    let server = Server::start(pool).await;
    let (token, challenge) = server.nas_login(42).await;

    let mut first = Client::connect(server.gpcm).await;
    first.log_in(&token, &challenge).await;
    let mut second = Client::connect(server.gpcm).await;
    second.log_in(&token, &challenge).await;

    let error = first.receive().await;
    assert_eq!(error["error"], "");
    assert_eq!(error["err"], "6");
    assert!(first.closed().await);
}

#[sqlx::test]
async fn friend_requests_get_no_answer(pool: PgPool) {
    let server = Server::start(pool).await;
    let (token, challenge) = server.nas_login(42).await;
    let mut client = Client::connect(server.gpcm).await;
    let login = client.log_in(&token, &challenge).await;

    // A friend code, the player's own and a broken one: at any GP error DWC
    // would go offline.
    for friend in ["1000000001", &login["profileid"], "x"] {
        client
            .send(&format!(
                r"\addbuddy\\sesskey\{}\newprofileid\{friend}\reason\\final\",
                login["sesskey"]
            ))
            .await;
    }
    client.send(r"\ka\\final\").await;
    let reply = client.receive().await;
    assert!(reply.contains_key("ka"), "{reply:?}");
}

#[sqlx::test]
async fn the_cpu_buddy_accepts_at_once(pool: PgPool) {
    let server = Server::start(pool).await;
    let (token, challenge) = server.nas_login(42).await;
    let mut client = Client::connect(server.gpcm).await;
    let login = client.log_in(&token, &challenge).await;

    client
        .send(&format!(
            r"\addbuddy\\sesskey\{}\newprofileid\999999999\reason\\final\",
            login["sesskey"]
        ))
        .await;
    let accepted = client.receive().await;
    assert_eq!(
        (accepted["bm"].as_str(), accepted["f"].as_str()),
        ("4", "999999999")
    );
    let status = client.receive().await;
    assert_eq!(
        (status["bm"].as_str(), status["f"].as_str()),
        ("100", "999999999")
    );
    assert!(status["msg"].starts_with("|s|1|"), "{status:?}");

    // DWC then asks for the buddy's profile.
    let buddy = client.get_profile("999999999").await;
    assert_eq!(buddy["userid"], "0");
}

#[sqlx::test]
async fn friends_who_add_each_other_see_each_other(pool: PgPool) {
    let server = Server::start(pool).await;
    let mut alice = Player::log_in(&server, 42).await;
    let mut bob = Player::log_in(&server, 43).await;
    alice.status(1, "QWxpY2U*").await;
    bob.status(1, "Qm9i").await;

    // Alice asks first: Bob has not asked for her, so nothing comes back.
    alice.add(&bob.profile_id).await;
    alice.client.send(r"\ka\\final\").await;
    assert!(alice.client.receive().await.contains_key("ka"));

    // Bob asks too: each gets the other's acceptance and status.
    bob.add(&alice.profile_id).await;
    let (alice_id, bob_id) = (alice.profile_id.clone(), bob.profile_id.clone());
    for (player, friend, locstring) in [
        (&mut bob, &alice_id, "QWxpY2U*"),
        (&mut alice, &bob_id, "Qm9i"),
    ] {
        let accepted = player.client.receive().await;
        assert_eq!((accepted["bm"].as_str(), &accepted["f"]), ("4", friend));
        let status = player.client.receive().await;
        assert_eq!((status["bm"].as_str(), &status["f"]), ("100", friend));
        assert_eq!(
            status["msg"],
            format!("|s|1|ss||ls|{locstring}|ip|0|p|0|qm|0")
        );
    }

    // A new status goes to the friend; leaving sends the offline one.
    alice.status(2, "UGxheQ**").await;
    assert!(bob.client.receive().await["msg"].starts_with("|s|2|ss||ls|UGxheQ**|"));
    bob.client.send(r"\logout\\final\").await;
    let offline = alice.client.receive().await;
    assert_eq!(offline["f"], bob_id);
    assert!(
        offline["msg"].starts_with("|s|0|ss|Offline|"),
        "{offline:?}"
    );
}

#[sqlx::test]
async fn a_deleted_friend_sees_the_player_offline(pool: PgPool) {
    let server = Server::start(pool).await;
    let mut alice = Player::log_in(&server, 42).await;
    let mut bob = Player::log_in(&server, 43).await;
    alice.add(&bob.profile_id).await;
    bob.add(&alice.profile_id).await;
    // Each gets the other's acceptance; neither has sent a status.
    assert_eq!(bob.client.receive().await["bm"], "4");
    assert_eq!(alice.client.receive().await["bm"], "4");

    let (alice_id, bob_id) = (alice.profile_id.clone(), bob.profile_id.clone());
    for friend in ["x", &bob_id] {
        let message = format!(
            r"\delbuddy\\sesskey\{}\delprofileid\{friend}\final\",
            alice.sesskey
        );
        alice.client.send(&message).await;
    }
    let offline = bob.client.receive().await;
    assert_eq!(offline["f"], alice_id);
    assert!(
        offline["msg"].starts_with("|s|0|ss|Offline|"),
        "{offline:?}"
    );

    // Neither answer nor status comes after that.
    alice.status(1, "U0MyAQ**").await;
    for player in [&mut alice, &mut bob] {
        player.client.send(r"\ka\\final\").await;
        let reply = player.client.receive().await;
        assert!(reply.contains_key("ka"), "{reply:?}");
    }
}

#[sqlx::test]
async fn matchmaking_messages_pass_between_mutual_friends(pool: PgPool) {
    let server = Server::start(pool).await;
    let mut alice = Player::log_in(&server, 42).await;
    let mut bob = Player::log_in(&server, 43).await;
    alice.add(&bob.profile_id).await;
    bob.add(&alice.profile_id).await;
    assert_eq!(bob.client.receive().await["bm"], "4");
    assert_eq!(alice.client.receive().await["bm"], "4");

    // A reservation, as the port's DWC sent it: command byte 1, then the
    // values.
    let reservation = "GPCM3vMAT\u{1}3/16781740/33007";
    for (to, msg) in [
        ("1000000099", reservation),
        (bob.profile_id.as_str(), "not DWC's"),
        (bob.profile_id.as_str(), reservation),
    ] {
        let message = format!(r"\bm\1\sesskey\{}\t\{to}\msg\{msg}\final\", alice.sesskey);
        alice.client.send(&message).await;
    }
    let relayed = bob.client.receive().await;
    assert_eq!(relayed["bm"], "1");
    assert_eq!(relayed["f"], alice.profile_id);
    assert_eq!(relayed["msg"], reservation);

    // Nothing comes back to the sender.
    alice.client.send(r"\ka\\final\").await;
    assert!(alice.client.receive().await.contains_key("ka"));
}

#[sqlx::test]
async fn a_logged_in_game_reports_its_series(pool: PgPool) {
    let server = Server::start(pool).await;
    let mut player = Player::log_in(&server, 42).await;
    let report = serde_json::json!({
        "profile_id": player.profile_id.parse::<i32>().unwrap(), "release": "R4QE",
        "event": "start", "series": 1_792_000_000_i64, "mode": "friends", "best_of": 1,
        "side": "home", "mii": "Mario", "opponent_mii": "Luigi",
        "captains": {"home": "mario", "away": "luigi"},
        "sidekicks": {"home": [], "away": []}, "game": null, "reason": null,
    })
    .to_string();

    // From the address of its GPCM login: this test's.
    let (status, body) = server.report(&report).await;
    assert_eq!(status, 200, "{body}");
    let answer: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(answer["match_id"].as_i64().is_some(), "{body}");

    player.client.send(r"\logout\\final\").await;
    assert!(player.client.closed().await);
    let (status, body) = server.report(&report).await;
    assert_eq!(
        (status, body.as_str()),
        (
            403,
            r#"{"error":"profile not logged in from this address"}"#
        )
    );
}

/// A network that sends the game's HTTP out by another address than its
/// GPCM connection (a carrier's NAT, a provider's web proxy): its reports
/// count from where its NAS login came from, and from nowhere else.
#[cfg(target_os = "linux")]
#[sqlx::test]
async fn a_game_whose_http_leaves_by_another_address_reports(pool: PgPool) {
    let mut server = Server::start(pool).await;
    server.http_from = Some(IpAddr::from([127, 0, 0, 2]));
    // NAS from 127.0.0.2, GPCM from 127.0.0.1.
    let player = Player::log_in(&server, 42).await;
    let report = serde_json::json!({
        "profile_id": player.profile_id.parse::<i32>().unwrap(), "release": "R4QE",
        "event": "start", "series": 1_792_000_000_i64, "mode": "friends", "best_of": 1,
        "side": "home", "mii": "Mario", "opponent_mii": "Luigi",
        "captains": {"home": "mario", "away": "luigi"},
    })
    .to_string();

    let (status, body) = server.report(&report).await;
    assert_eq!(status, 200, "{body}");
    server.http_from = Some(IpAddr::from([127, 0, 0, 3]));
    assert_eq!(server.report(&report).await.0, 403);
}

#[sqlx::test]
async fn a_game_that_leaves_wfc_in_a_match_is_noted(pool: PgPool) {
    let server = Server::start(pool.clone()).await;
    for (user_id, how) in [(42, "logout"), (43, "closed")] {
        let mut player = Player::log_in(&server, user_id).await;
        let profile_id: i32 = player.profile_id.parse().unwrap();
        let report = serde_json::json!({
            "profile_id": profile_id, "release": "R4QE", "event": "start",
            "series": 1_792_000_000_i64, "mode": "friends", "best_of": 1, "side": "home",
            "mii": "Mario", "opponent_mii": "Luigi", "captains": {"home": "mario", "away": "luigi"},
        })
        .to_string();
        assert_eq!(server.report(&report).await.0, 200);

        if how == "logout" {
            player.client.send(r"\logout\\final\").await;
            assert!(player.client.closed().await);
        } else {
            // The game is closed: its connection ends without a logout.
            drop(player);
        }
        let mut noted = None;
        for _ in 0..50 {
            noted = sqlx::query_scalar::<_, Option<String>>(
                "SELECT left_how FROM online_match_sides WHERE profile_id = $1",
            )
            .bind(profile_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            if noted.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(noted.as_deref(), Some(how));
    }
}

/// How the match side of `profile_id` is noted to have left, once it is
/// `expected`, or after a second.
async fn left_how(pool: &PgPool, profile_id: &str, expected: Option<&str>) -> Option<String> {
    let mut noted = None;
    for _ in 0..50 {
        noted = sqlx::query_scalar::<_, Option<String>>(
            "SELECT left_how FROM online_match_sides WHERE profile_id = $1",
        )
        .bind(profile_id.parse::<i32>().unwrap())
        .fetch_one(pool)
        .await
        .unwrap();
        if noted.as_deref() == expected {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    noted
}

/// An update: the server stops and another starts in its place. The games in
/// a match go on reporting it, and come back to their logins.
#[sqlx::test]
async fn games_go_on_across_a_restart(pool: PgPool) {
    let before = Start::new(&pool).await;
    let mut alice = Player::log_in(&before.server, 42).await;
    let mut bob = Player::log_in(&before.server, 43).await;
    alice.add(&bob.profile_id).await;
    bob.add(&alice.profile_id).await;
    for player in [&mut alice, &mut bob] {
        assert_eq!(player.client.receive().await["bm"], "4");
    }
    alice.status(2, "QQ**").await;
    assert_eq!(
        bob.client.receive().await["msg"],
        "|s|2|ss||ls|QQ**|ip|0|p|0|qm|0"
    );
    assert_eq!(before.server.report(&alice.start_report()).await.0, 200);
    let (token, challenge) = before.server.nas_login(44).await;
    before.stop().await;
    assert!(alice.client.closed().await);

    let after = Start::new(&pool).await;
    // Before the game is back on GPCM: its reports do not wait for that.
    let (status, body) = after.server.report(&alice.start_report()).await;
    assert_eq!(status, 200, "{body}");
    assert!(bob.resume(&after.server).await);
    // Alice, not back yet, is still playing for her friend.
    assert_eq!(bob.client.receive().await["bm"], "4");
    let status = bob.client.receive().await;
    assert_eq!(status["f"], alice.profile_id);
    assert_eq!(status["msg"], "|s|2|ss||ls|QQ**|ip|0|p|0|qm|0");
    assert!(alice.resume(&after.server).await);
    assert_eq!(alice.client.receive().await["f"], bob.profile_id);
    assert_eq!(bob.client.receive().await["bm"], "100");

    // The login is the one it was: messages pass, and only from the friends.
    let reservation = "GPCM3vMAT\u{1}2048/0/1/0/0/3";
    alice
        .client
        .send(&format!(
            r"\bm\1\sesskey\{}\t\{}\msg\{reservation}\final\",
            alice.sesskey, bob.profile_id
        ))
        .await;
    assert_eq!(bob.client.receive().await["msg"], reservation);
    assert_eq!(left_how(&pool, &alice.profile_id, None).await, None);

    // A login under way: NAS answered before the restart.
    Client::connect(after.server.gpcm)
        .await
        .log_in(&token, &challenge)
        .await;
    after.stop().await;
}

/// The server is killed: it stored every login as it changed.
#[sqlx::test]
async fn games_come_back_to_a_server_that_was_killed(pool: PgPool) {
    let before = Start::new(&pool).await;
    let mut player = Player::log_in(&before.server, 42).await;
    player.status(1, "QQ**").await;
    assert_eq!(
        player.client.get_profile(&player.profile_id).await["loc"],
        "QQ**"
    );
    // The write follows the change; here it must be done before the kill.
    before.app.stop().await.unwrap();
    sqlx::query("UPDATE server_runs SET stopped_at = NULL")
        .execute(&pool)
        .await
        .unwrap();
    drop(before);

    let after = Start::new(&pool).await;
    assert!(player.resume(&after.server).await);
    assert_eq!(
        player.client.get_profile(&player.profile_id).await["loc"],
        "QQ**"
    );
    after.stop().await;
}

#[sqlx::test]
async fn a_game_whose_connection_broke_off_comes_back(pool: PgPool) {
    let start = Start::new(&pool).await;
    let server = &start.server;
    let mut player = Player::log_in(server, 42).await;
    assert_eq!(server.report(&player.start_report()).await.0, 200);

    player.client = Client::connect(server.gpcm).await;
    assert_eq!(
        left_how(&pool, &player.profile_id, Some("closed"))
            .await
            .as_deref(),
        Some("closed")
    );
    assert!(player.resume(server).await);
    assert_eq!(left_how(&pool, &player.profile_id, None).await, None);
    assert_eq!(server.report(&player.start_report()).await.0, 200);

    // The game noticed first: its old connection is still there. It ends
    // without an error, and the match does not note that the game left.
    let mut old = std::mem::replace(&mut player.client, Client::connect(server.gpcm).await);
    let ticket = player.login_ticket.clone();
    assert!(player.client.resume(&player.profile_id, &ticket).await);
    assert!(old.closed().await);
    player.client.send(r"\ka\\final\").await;
    assert!(player.client.receive().await.contains_key("ka"));
    assert_eq!(
        left_how(&pool, &player.profile_id, Some("closed")).await,
        None
    );
    start.stop().await;
}

#[sqlx::test]
async fn only_the_login_s_own_game_comes_back(pool: PgPool) {
    let start = Start::new(&pool).await;
    let server = &start.server;
    let mut player = Player::log_in(server, 42).await;
    let ticket = player.login_ticket.clone();
    for (profile_id, lt) in [
        (player.profile_id.as_str(), "wrong"),
        (player.profile_id.as_str(), ""),
        ("1999999999", &ticket),
        ("x", &ticket),
    ] {
        let mut other = Client::connect(server.gpcm).await;
        assert!(!other.resume(profile_id, lt).await, "{profile_id} {lt}");
    }

    // Logged in anew elsewhere: the login before is over.
    let mut newer = Player::log_in(server, 42).await;
    assert_eq!(player.client.receive().await["err"], "6");
    assert!(!player.resume(server).await);

    // Logged out: over as well.
    newer.client.send(r"\logout\\final\").await;
    assert!(newer.client.closed().await);
    assert!(!newer.resume(server).await);
    start.stop().await;

    // A server on its own keeps no logins.
    let alone = Server::start(pool).await;
    let mut player = Player::log_in(&alone, 42).await;
    assert!(!player.resume(&alone).await);
}

#[sqlx::test]
async fn a_banned_console_does_not_come_back(pool: PgPool) {
    let before = Start::new(&pool).await;
    let mut player = Player::log_in(&before.server, 42).await;
    before.stop().await;
    sqlx::raw_sql(
        "INSERT INTO bans (name, banned_by) VALUES ('Cheater', 'admin@example.com');
         INSERT INTO banned_accounts (user_id, ban_id) SELECT 42, ban_id FROM bans;",
    )
    .execute(&pool)
    .await
    .unwrap();
    let after = Start::new(&pool).await;
    assert!(!player.resume(&after.server).await);
    after.stop().await;
}

#[sqlx::test]
async fn a_login_needs_the_token_and_its_proof(pool: PgPool) {
    let server = Server::start(pool).await;
    let (token, challenge) = server.nas_login(42).await;

    // A proof from the wrong NAS challenge.
    let mut client = Client::connect(server.gpcm).await;
    client.send_login(&token, "WRONGCHA").await;
    assert_eq!(client.receive().await["err"], "256");
    assert!(client.closed().await);

    // A token this server did not sign.
    let mut client = Client::connect(server.gpcm).await;
    client
        .send_login("NDSAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", &challenge)
        .await;
    assert_eq!(client.receive().await["err"], "266");
    assert!(client.closed().await);

    // Anything else before logging in.
    let mut client = Client::connect(server.gpcm).await;
    client
        .send(r"\getprofile\\profileid\1000000000\id\2\final\")
        .await;
    assert_eq!(client.receive().await["err"], "2");
}

#[sqlx::test]
async fn a_banned_console_logs_in_nowhere(pool: PgPool) {
    let server = Server::start(pool.clone()).await;
    // A token from before the ban.
    let (token, challenge) = server.nas_login(42).await;
    sqlx::raw_sql(
        "INSERT INTO bans (name, banned_by) VALUES ('Cheater', 'admin@example.com');
         INSERT INTO banned_accounts (user_id, ban_id) SELECT 42, ban_id FROM bans;",
    )
    .execute(&pool)
    .await
    .unwrap();

    let name: Vec<u8> = "Mario".encode_utf16().flat_map(u16::to_be_bytes).collect();
    let reply = server
        .nas(&[
            ("action", b"login"),
            ("gsbrcd", GSBRCD.as_bytes()),
            ("userid", b"0000000000042"),
            ("ingamesn", &name),
        ])
        .await;
    assert_eq!(reply["returncd"], "120");
    assert!(!reply.contains_key("token"));

    let mut client = Client::connect(server.gpcm).await;
    client.send_login(&token, &challenge).await;
    assert_eq!(client.receive().await["err"], "256");
    assert!(client.closed().await);
    let profiles: i64 = sqlx::query_scalar("SELECT count(*) FROM profiles WHERE user_id = 42")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(profiles, 0, "no profile made");

    // Lifted, it logs in again.
    sqlx::raw_sql("DELETE FROM bans")
        .execute(&pool)
        .await
        .unwrap();
    let (token, challenge) = server.nas_login(42).await;
    let mut client = Client::connect(server.gpcm).await;
    assert!(!client.log_in(&token, &challenge).await["profileid"].is_empty());
}

#[sqlx::test]
async fn nas_refuses_logins_without_their_fields(pool: PgPool) {
    let server = Server::start(pool).await;
    let reply = server.nas(&[("action", b"login"), ("userid", b"42")]).await;
    assert_eq!(reply["returncd"], "103");
    assert!(!reply.contains_key("token"));
}

#[tokio::test]
async fn the_game_is_available() {
    let master = Master::start().await;
    let reply = master.send(b"\x09\0\0\0\0mschargedwii\0").await;
    assert_eq!(reply, b"\xFE\xFD\x09\0\0\0\0");
}

#[tokio::test]
async fn a_logged_in_game_is_challenged() {
    let master = Master::start().await;
    let reply = master
        .send(b"\x03\x01\x02\x03\x04statechanged\x001\x00gamename\x00mschargedwii\x00\x00\x00")
        .await;
    assert!(
        reply.starts_with(b"\xFE\xFD\x01\x01\x02\x03\x04"),
        "{reply:?}"
    );
    // 6 letters, options 00, then the address the heartbeat came from.
    let port = master.client.local_addr().unwrap().port();
    let challenge = String::from_utf8(reply[7..].to_vec()).unwrap();
    assert_eq!(challenge[6..], format!("007F000001{port:04X}\0"));
}

#[tokio::test]
async fn the_server_browser_finds_a_hosts_session() {
    let master = Master::start().await;
    master
        .send(b"\x03\x01\x02\x03\x04localip0\x00192.168.1.131\x00localport\x0051021\x00natneg\x001\x00statechanged\x001\x00gamename\x00mschargedwii\x00dwc_pid\x001000000000\x00dwc_mtype\x002\x00\x00\x00")
        .await;

    // The port's request for its host's session, and one for nobody.
    let lookup = b"\x00\x8d\x00\x01\x03\x00\x00\x00\x00mschargedwii\x00mschargedwii\x00Y];98goldwc_pid = 1000000000\x00\\numplayers\\maxplayers\\dwc_pid\\dwc_mtype\\dwc_mresv\\dwc_mver\\dwc_eval\x00\x00\x00\x00\x80\x06\x00\x00\x00";
    let found = master.list(lookup).await;
    let nobody = master
        .list(&lookup.map(|byte| if byte == b'0' { b'1' } else { byte }))
        .await;
    // The encryption's header: 5 bytes, then 13 more of key.
    for reply in [&found, &nobody] {
        assert_eq!((reply[0] ^ 0xEC, reply[6] ^ 0xEA), (5, 13), "{reply:?}");
    }
    // The host's session, 17 bytes and its 7 fields, is in the first only.
    assert!(
        found.len() > nobody.len() + 17,
        "{} {}",
        found.len(),
        nobody.len()
    );
}

#[tokio::test]
async fn the_server_browser_passes_messages_on_until_acked() {
    let master = Master::start().await;
    master
        .send(b"\x03\x01\x02\x03\x04localip0\x00192.168.1.131\x00localport\x0051021\x00statechanged\x001\x00gamename\x00mschargedwii\x00dwc_pid\x001000000000\x00\x00\x00")
        .await;

    // The port's message to its host: a match command (SBCM), command 6.
    let message: &[u8] = b"SBCM\x03\x00\x00\x00\x06\x08\x5b\xa3\xac\x11\x00\x01\x01\xca\x9a\x3b\xc0\xa8\x01\x83\x2a\xdf\x00\x00";
    let host = master.client.local_addr().unwrap();
    let mut request = vec![0, 0, 2, 127, 0, 0, 1];
    request.extend_from_slice(&host.port().to_be_bytes());
    request.extend_from_slice(message);
    request[1] = request.len() as u8;
    let mut stream = TcpStream::connect(master.browser).await.unwrap();
    stream.write_all(&request).await.unwrap();

    // FE FD 06, the instance key, a message key and the message; again
    // until the game acks it.
    let mut packet = [0; 1500];
    let mut keys = Vec::new();
    for _ in 0..2 {
        let len = master.client.recv(&mut packet).await.unwrap();
        assert_eq!(packet[..7], *b"\xFE\xFD\x06\x01\x02\x03\x04");
        assert_eq!(&packet[11..len], message);
        keys.push(packet[7..11].to_vec());
    }
    assert_eq!(keys[0], keys[1]);
    let mut ack = b"\x07\x01\x02\x03\x04".to_vec();
    ack.extend_from_slice(&keys[0]);
    master.client.send_to(&ack, master.address).await.unwrap();
    let again = tokio::time::timeout(
        std::time::Duration::from_millis(1500),
        master.client.recv(&mut packet),
    )
    .await;
    assert!(again.is_err(), "sent again after the ack");
}

#[tokio::test]
async fn nat_negotiation_gives_each_game_the_others_address() {
    use tokio::net::UdpSocket;

    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy_with(sqlx::postgres::PgConnectOptions::new());
    let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let natneg = server.local_addr().unwrap();
    tokio::spawn(async move { App::new(pool).serve_natneg(server, None).await });

    let packet = |kind: u8, body: &[u8]| {
        let mut packet = b"\xFD\xFC\x1E\x66\x6A\xB2\x03".to_vec();
        packet.push(kind);
        packet.extend_from_slice(&0xC0FF_EE00u32.to_be_bytes());
        packet.extend_from_slice(body);
        packet
    };
    async fn recv(socket: &UdpSocket) -> Vec<u8> {
        let mut packet = [0; 512];
        let len = socket.recv(&mut packet).await.unwrap();
        packet[..len].to_vec()
    }

    // Each game: its game socket's INIT, then its negotiation socket's three.
    let mut games = Vec::new();
    for index in 0..2u8 {
        let game = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let negotiate = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        for port_type in 0..4u8 {
            let socket = if port_type == 0 { &game } else { &negotiate };
            let init = packet(0, &[port_type, index, 1, 127, 0, 0, 1, 0, 0, b'm', 0]);
            socket.send_to(&init, natneg).await.unwrap();
        }
        games.push((game, negotiate));
    }

    // INIT_ACKs to each socket, and once both games are known, a CONNECT
    // with the other game's game socket to each negotiation socket.
    for (index, (game, negotiate)) in games.iter().enumerate() {
        let ack = recv(game).await;
        assert_eq!((ack[7], ack[12], ack[13]), (1, 0, index as u8));
        let other = games[1 - index].0.local_addr().unwrap();
        let (mut acks, mut connects) = (Vec::new(), 0);
        while acks.len() < 3 || connects == 0 {
            let packet = recv(negotiate).await;
            match packet[7] {
                1 => acks.push(packet[12]),
                5 => {
                    assert_eq!(packet[12..16], [127, 0, 0, 1]);
                    assert_eq!(packet[16..18], other.port().to_be_bytes());
                    assert_eq!(packet[19], 0, "no error");
                    connects += 1;
                }
                kind => panic!("packet type {kind}"),
            }
        }
        acks.sort();
        assert_eq!(acks, [1, 2, 3]);
    }
    // Only the first acks; the second gets its CONNECT again.
    let first = &games[0].1;
    first.send_to(&packet(6, &[0, 0]), natneg).await.unwrap();
    assert_eq!(recv(&games[1].1).await[7], 5);

    // The report, acked.
    let mut report = vec![1, 0, 1, 2, 0, 0, 0, 1, 0, 0, 0];
    report.extend_from_slice(&[0; 50]);
    first.send_to(&packet(0x0D, &report), natneg).await.unwrap();
    let mut ack = recv(first).await;
    while ack[7] == 5 {
        ack = recv(first).await;
    }
    assert_eq!(ack[7], 0x0E);
}

#[sqlx::test]
async fn the_relay_carries_the_pings_and_the_match(pool: PgPool) {
    use recharged_wfc_srv::relay::{Config, Mode};
    use tokio::net::UdpSocket;

    let db = pool.clone();
    let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let natneg = server.local_addr().unwrap();
    let relay = Config {
        mode: Mode::Always,
        address: "127.0.0.1".into(),
        max: 4,
        port: natneg.port(),
        ports: Vec::new(),
    };
    tokio::spawn(async move { App::new(pool).serve_natneg(server, Some(relay)).await });

    let games = negotiate(natneg).await;

    // The pings, as natneg.c sends them, reach the other game from the relay.
    let (first, second) = (&games[0].0, &games[1].0);
    let ping = natneg_packet(7, &[127, 0, 0, 1, 0, 0, 0, 0]);
    first.send_to(&ping, natneg).await.unwrap();
    assert_eq!(natneg_recv(second).await, (ping.clone(), natneg));
    second.send_to(&ping, natneg).await.unwrap();
    assert_eq!(natneg_recv(first).await, (ping, natneg));

    // Then the match: GT2 packets, either way.
    let mut match_packet = b"\xFE\xFE".to_vec();
    match_packet.resize(1400, 0x5A);
    first.send_to(&match_packet, natneg).await.unwrap();
    assert_eq!(natneg_recv(second).await, (match_packet.clone(), natneg));
    second.send_to(b"\xFE\xFE\x01", natneg).await.unwrap();
    assert_eq!(natneg_recv(first).await.0, b"\xFE\xFE\x01");

    // A negotiation socket is no relayed game: its report is answered.
    let mut report = vec![1, 0, 1, 2, 0, 0, 0, 1, 0, 0, 0];
    report.extend_from_slice(&[0; 50]);
    let negotiate = &games[0].1;
    negotiate
        .send_to(&natneg_packet(0x0D, &report), natneg)
        .await
        .unwrap();
    assert_eq!(natneg_recv(negotiate).await.0[7], 0x0E);

    // The relayed match is in the database, for /admin.
    let mut stored = None;
    for _ in 0..50 {
        stored = sqlx::query!(
            "SELECT reason, first_address, ended_at FROM relay_sessions WHERE cookie = 'c0ffee01'"
        )
        .fetch_optional(&db)
        .await
        .unwrap();
        if stored.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let stored = stored.expect("the relayed match stored");
    assert_eq!(stored.reason, "always");
    assert_eq!(
        stored.first_address,
        first.local_addr().unwrap().to_string()
    );
    assert!(stored.ended_at.is_none(), "still relayed");
}

/// The relay goes on with the match after a restart: the games only send on.
#[sqlx::test]
async fn the_relay_goes_on_with_a_match_after_a_restart(pool: PgPool) {
    use recharged_wfc_srv::relay::{Config, Mode};
    use tokio::net::UdpSocket;

    let free = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let natneg = free.local_addr().unwrap();
    drop(free);
    let serve = async |start: &Start| {
        let app = start.app.clone();
        let relay = Config {
            mode: Mode::Always,
            address: "127.0.0.1".into(),
            max: 4,
            port: natneg.port(),
            ports: Vec::new(),
        };
        let (bound, is_bound) = tokio::sync::oneshot::channel();
        start.runtime.as_ref().unwrap().spawn(async move {
            // The start before may still hold the port.
            let socket = loop {
                match UdpSocket::bind(natneg).await {
                    Ok(socket) => break socket,
                    Err(_) => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
                }
            };
            bound.send(()).unwrap();
            app.serve_natneg(socket, Some(relay)).await
        });
        is_bound.await.unwrap();
    };
    /// Sends from one game until the other has a packet: the server may not
    /// have taken the match over yet.
    async fn passes(from: &UdpSocket, to: &UdpSocket, natneg: SocketAddr) -> bool {
        let mut packet = [0; 64];
        for _ in 0..100 {
            from.send_to(b"\xFE\xFE\x01", natneg).await.unwrap();
            let received = tokio::time::timeout(
                std::time::Duration::from_millis(50),
                to.recv_from(&mut packet),
            );
            if let Ok(Ok((len, server))) = received.await {
                return server == natneg && packet[..len] == *b"\xFE\xFE\x01";
            }
        }
        false
    }

    let before = Start::new(&pool).await;
    serve(&before).await;
    let games = negotiate(natneg).await;
    let (first, second) = (&games[0].0, &games[1].0);
    assert!(passes(first, second, natneg).await);
    // Its row, by which the next start knows it.
    for _ in 0..100 {
        let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM relay_sessions")
            .fetch_one(&pool)
            .await
            .unwrap();
        if stored == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    before.stop().await;

    let after = Start::new(&pool).await;
    serve(&after).await;
    assert!(passes(first, second, natneg).await);
    assert!(passes(second, first, natneg).await);
    let stored: Vec<(String, bool)> =
        sqlx::query_as("SELECT cookie, ended_at IS NULL FROM relay_sessions")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(stored, [("c0ffee01".to_owned(), true)]);
    after.stop().await;
}

/// A NAT negotiation packet of the session `c0ffee01`.
fn natneg_packet(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut packet = b"\xFD\xFC\x1E\x66\x6A\xB2\x03".to_vec();
    packet.push(kind);
    packet.extend_from_slice(&0xC0FF_EE01u32.to_be_bytes());
    packet.extend_from_slice(body);
    packet
}

async fn natneg_recv(socket: &tokio::net::UdpSocket) -> (Vec<u8>, SocketAddr) {
    let mut packet = [0; 2048];
    let (len, from) = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        socket.recv_from(&mut packet),
    )
    .await
    .expect("a packet")
    .unwrap();
    (packet[..len].to_vec(), from)
}

/// Two games negotiate at `natneg`, whose relay takes every match: each gets
/// a CONNECT that names it. Their game sockets and their negotiation sockets.
async fn negotiate(natneg: SocketAddr) -> Vec<(tokio::net::UdpSocket, tokio::net::UdpSocket)> {
    use tokio::net::UdpSocket;

    let mut games = Vec::new();
    for index in 0..2u8 {
        let game = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let negotiate = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        for port_type in 0..4u8 {
            let socket = if port_type == 0 { &game } else { &negotiate };
            let init = natneg_packet(0, &[port_type, index, 1, 127, 0, 0, 1, 0, 0, b'm', 0]);
            socket.send_to(&init, natneg).await.unwrap();
        }
        games.push((game, negotiate));
    }

    // Each CONNECT names the relay: this server's NAT negotiation port.
    for (index, (game, negotiate)) in games.iter().enumerate() {
        assert_eq!(natneg_recv(game).await.0[7], 1);
        loop {
            let (connect, _) = natneg_recv(negotiate).await;
            if connect[7] == 5 {
                assert_eq!(connect[12..16], [127, 0, 0, 1]);
                assert_eq!(connect[16..18], natneg.port().to_be_bytes());
                break;
            }
        }
        negotiate
            .send_to(&natneg_packet(6, &[0, index as u8]), natneg)
            .await
            .unwrap();
    }
    games
}

/// The master server on a local UDP port with its server browser on a TCP
/// port, and a client socket.
struct Master {
    address: SocketAddr,
    browser: SocketAddr,
    client: tokio::net::UdpSocket,
}

impl Master {
    async fn start() -> Self {
        use tokio::net::UdpSocket;

        // The master server and the server browser keep nothing in the
        // database.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy_with(sqlx::postgres::PgConnectOptions::new());
        let app = App::new(pool);
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let browser = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let master = Self {
            address: socket.local_addr().unwrap(),
            browser: browser.local_addr().unwrap(),
            client: UdpSocket::bind("127.0.0.1:0").await.unwrap(),
        };
        let browsing = app.clone();
        tokio::spawn(async move { app.serve_master(socket).await });
        tokio::spawn(async move { browsing.serve_server_browser(browser).await });
        master
    }

    /// A list request to the server browser; the encrypted reply.
    async fn list(&self, request: &[u8]) -> Vec<u8> {
        let mut stream = TcpStream::connect(self.browser).await.unwrap();
        stream.write_all(request).await.unwrap();
        let mut reply = vec![0; 4096];
        let len = stream.read(&mut reply).await.unwrap();
        reply.truncate(len);
        reply
    }

    async fn send(&self, packet: &[u8]) -> Vec<u8> {
        self.client.send_to(packet, self.address).await.unwrap();
        let mut reply = [0; 1500];
        let len = self.client.recv(&mut reply).await.unwrap();
        reply[..len].to_vec()
    }
}

/// The server on local ports: HTTP for NAS, TCP for GPCM.
struct Server {
    http: SocketAddr,
    gpcm: SocketAddr,
    /// The local address the HTTP requests leave from, if not the default.
    http_from: Option<IpAddr>,
}

impl Server {
    async fn start(pool: PgPool) -> Self {
        Self::of(App::new(pool)).await
    }

    async fn of(app: App) -> Self {
        let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gpcm = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Self {
            http: http.local_addr().unwrap(),
            gpcm: gpcm.local_addr().unwrap(),
            http_from: None,
        };
        let router = app.router(None, None);
        tokio::spawn(async move {
            axum::serve(
                http,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
        });
        tokio::spawn(async move { app.serve_gpcm(gpcm).await });
        server
    }

    /// `POST /ac` as DWC sends it, Host header twice included. Returns the
    /// reply's fields, decoded.
    async fn nas(&self, fields: &[(&str, &[u8])]) -> HashMap<String, String> {
        let body: Vec<String> = fields
            .iter()
            .map(|(key, value)| format!("{key}={}", nas_base64(value)))
            .collect();
        let body = body.join("&");
        let request = format!(
            "POST /ac HTTP/1.1\r\nHost: naswii.nintendowifi.net\r\nHost: naswii.nintendowifi.net\r\n\
             User-Agent: RVL SDK/1.0\r\nHTTP_X_GAMECD: R4QE\r\n\
             Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
        let mut stream = self.connect_http().await;
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 200 "), "{response}");

        let (_, body) = response.split_once("\r\n\r\n").unwrap();
        let body = body.strip_suffix('\0').expect("ends with a NUL");
        body.split('&')
            .map(|pair| {
                let (key, value) = pair.split_once('=').unwrap();
                let value = STANDARD
                    .decode(value.replace('.', "+").replace('-', "/").replace('*', "="))
                    .unwrap();
                (key.to_owned(), String::from_utf8(value).unwrap())
            })
            .collect()
    }

    /// `POST /api/v1/wfc/reports` as the port sends it, to the server's
    /// address rather than a host name. Returns the status and the body.
    async fn report(&self, report: &str) -> (u16, String) {
        let request = format!(
            "POST /api/v1/wfc/reports HTTP/1.1\r\nHost: 2.31.48.136\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{report}",
            report.len()
        );
        let mut stream = self.connect_http().await;
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, body.to_owned())
    }

    /// A connection to the HTTP port, from [`Self::http_from`] if set.
    async fn connect_http(&self) -> TcpStream {
        let Some(source) = self.http_from else {
            return TcpStream::connect(self.http).await.unwrap();
        };
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind(SocketAddr::new(source, 0)).unwrap();
        socket.connect(self.http).await.unwrap()
    }

    /// A NAS login of `user_id` to [`GSBRCD`]. Returns the token and the
    /// challenge.
    async fn nas_login(&self, user_id: i64) -> (String, String) {
        let name: Vec<u8> = "Mario".encode_utf16().flat_map(u16::to_be_bytes).collect();
        let reply = self
            .nas(&[
                ("action", b"login"),
                ("gsbrcd", GSBRCD.as_bytes()),
                ("userid", format!("{user_id:013}").as_bytes()),
                ("ingamesn", &name),
                ("sdkver", b"001000"),
                ("gamecd", b"R4QE"),
                ("makercd", b"01"),
                ("unitcd", b"1"),
                ("macadr", b"0223456789ab"),
                ("lang", b"01"),
                ("region", b"01"),
            ])
            .await;
        assert_eq!(reply["returncd"], "001");
        assert_eq!(reply["locator"], "gamespy.com");
        (reply["token"].clone(), reply["challenge"].clone())
    }
}

/// One start of the server as its container runs it, on a runtime of its own:
/// when it is over, nothing of it is left but what it stored.
struct Start {
    runtime: Option<tokio::runtime::Runtime>,
    app: App,
    server: Server,
}

impl Start {
    async fn new(pool: &PgPool) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let database = (*pool.connect_options()).clone();
        let (app, server) = runtime
            .spawn(async move {
                let pool = sqlx::postgres::PgPoolOptions::new()
                    .max_connections(4)
                    .connect_with(database)
                    .await
                    .unwrap();
                let app = App::start(pool).await.unwrap();
                (app.clone(), Server::of(app).await)
            })
            .await
            .unwrap();
        Self {
            runtime: Some(runtime),
            app,
            server,
        }
    }

    /// Stops as at an update: what the next start goes on with is stored.
    async fn stop(mut self) {
        let app = self.app.clone();
        let runtime = self.runtime.take().unwrap();
        runtime
            .spawn(async move { app.stop().await })
            .await
            .unwrap()
            .unwrap();
        runtime.shutdown_background();
    }
}

/// The server is killed.
impl Drop for Start {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

fn nas_base64(value: &[u8]) -> String {
    STANDARD
        .encode(value)
        .replace('+', ".")
        .replace('/', "-")
        .replace('=', "*")
}

fn md5_hex(data: &str) -> String {
    Md5::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A logged-in GP client of its own account.
struct Player {
    client: Client,
    profile_id: String,
    sesskey: String,
    login_ticket: String,
}

impl Player {
    async fn log_in(server: &Server, user_id: i64) -> Self {
        let (token, challenge) = server.nas_login(user_id).await;
        let mut client = Client::connect(server.gpcm).await;
        let login = client.log_in(&token, &challenge).await;
        Self {
            client,
            profile_id: login["profileid"].clone(),
            sesskey: login["sesskey"].clone(),
            login_ticket: login["lt"].clone(),
        }
    }

    /// Comes back to the login on a new connection to `server`, as the port
    /// does when the one it has breaks off. Whether the server has it.
    async fn resume(&mut self, server: &Server) -> bool {
        self.client = Client::connect(server.gpcm).await;
        self.client
            .resume(&self.profile_id, &self.login_ticket)
            .await
    }

    /// A report of the first match's start, from this player's game.
    fn start_report(&self) -> String {
        serde_json::json!({
            "profile_id": self.profile_id.parse::<i32>().unwrap(), "release": "R4QE",
            "event": "start", "series": 1_792_000_000_i64, "mode": "friends", "best_of": 1,
            "side": "home", "mii": "Mario", "opponent_mii": "Luigi",
            "captains": {"home": "mario", "away": "luigi"},
        })
        .to_string()
    }

    async fn status(&mut self, status: u8, locstring: &str) {
        let message = format!(
            r"\status\{status}\sesskey\{}\statstring\\locstring\{locstring}\final\",
            self.sesskey
        );
        self.client.send(&message).await;
    }

    async fn add(&mut self, profile_id: &str) {
        let message = format!(
            r"\addbuddy\\sesskey\{}\newprofileid\{profile_id}\reason\\final\",
            self.sesskey
        );
        self.client.send(&message).await;
    }
}

/// A GP client: sends raw messages and reads them back as fields.
struct Client {
    stream: TcpStream,
    buffer: Vec<u8>,
    server_challenge: String,
}

impl Client {
    async fn connect(address: SocketAddr) -> Self {
        let mut client = Self {
            stream: TcpStream::connect(address).await.unwrap(),
            buffer: Vec::new(),
            server_challenge: String::new(),
        };
        let hello = client.receive().await;
        assert_eq!((hello["lc"].as_str(), hello["id"].as_str()), ("1", "1"));
        client.server_challenge = hello["challenge"].clone();
        client
    }

    async fn send(&mut self, message: &str) {
        self.stream.write_all(message.as_bytes()).await.unwrap();
    }

    async fn receive(&mut self) -> HashMap<String, String> {
        loop {
            if let Some(end) = self.buffer.windows(7).position(|w| w == b"\\final\\") {
                let message = String::from_utf8(self.buffer[1..end].to_vec()).unwrap();
                self.buffer.drain(..end + 7);
                let parts: Vec<&str> = message.split('\\').collect();
                return parts
                    .chunks(2)
                    .map(|pair| (pair[0].to_owned(), pair.get(1).unwrap_or(&"").to_string()))
                    .collect();
            }
            let mut chunk = [0; 1024];
            let read = self.stream.read(&mut chunk).await.unwrap();
            assert!(read > 0, "closed while waiting for a message");
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }

    /// Whether the server closed the connection.
    async fn closed(&mut self) -> bool {
        let mut chunk = [0; 64];
        matches!(self.stream.read(&mut chunk).await, Ok(0) | Err(_))
    }

    /// GameSpy's proof for this connection, with `first`'s challenge first.
    fn proof(&self, nas_challenge: &str, token: &str, first: &str, second: &str) -> String {
        let password = md5_hex(nas_challenge);
        md5_hex(&format!(
            "{password}{}{token}{first}{second}{password}",
            " ".repeat(48)
        ))
    }

    async fn send_login(&mut self, token: &str, nas_challenge: &str) {
        let response = self.proof(
            nas_challenge,
            token,
            CLIENT_CHALLENGE,
            &self.server_challenge.clone(),
        );
        self.send(&format!(
            r"\login\\challenge\{CLIENT_CHALLENGE}\authtoken\{token}\partnerid\11\response\{response}\firewall\1\port\0\productid\10927\gamename\mschargedwii\namespaceid\16\sdkrevision\3\id\1\final\"
        ))
        .await;
    }

    /// Logs in and checks the server's proof. Returns `\lc\2`'s fields.
    async fn log_in(&mut self, token: &str, nas_challenge: &str) -> HashMap<String, String> {
        self.send_login(token, nas_challenge).await;
        let reply = self.receive().await;
        assert_eq!(reply.get("lc").map(String::as_str), Some("2"), "{reply:?}");
        let proof = self.proof(
            nas_challenge,
            token,
            &self.server_challenge.clone(),
            CLIENT_CHALLENGE,
        );
        assert_eq!(reply["proof"], proof);
        reply
    }

    /// Whether the server lets this connection, of no login yet, go on with
    /// the login that got `login_ticket`.
    async fn resume(&mut self, profile_id: &str, login_ticket: &str) -> bool {
        self.send(&format!(
            r"\resume\\profileid\{profile_id}\lt\{login_ticket}\id\1\final\"
        ))
        .await;
        let reply = self.receive().await;
        assert_eq!(reply["id"], "1", "{reply:?}");
        match reply["resume"].as_str() {
            "1" => true,
            "0" => {
                assert!(self.closed().await);
                false
            }
            _ => panic!("{reply:?}"),
        }
    }

    async fn get_profile(&mut self, profile_id: &str) -> HashMap<String, String> {
        self.send(&format!(
            r"\getprofile\\sesskey\1\profileid\{profile_id}\id\5\final\"
        ))
        .await;
        let reply = self.receive().await;
        assert_eq!(reply["profileid"], profile_id, "{reply:?}");
        assert_eq!(reply["id"], "5");
        reply
    }
}

/// How replays weigh on a relayed match (docs/reports.md, "Replays"): its
/// packets go back and forth through the relay at 60 a second, first alone,
/// then while games report their games and send their replays, 10 a second
/// and then as fast as 8 games at once can, far above the real rate (about a
/// hundred a day). The server runs on a runtime of its own, as in its
/// container; the games that send replays on another, the match on a third.
/// Prints each phase's round trips and the replays' times. Makes a database
/// of its own next to DATABASE_URL's and drops it after:
/// `cargo test --release --test login -- --ignored --nocapture replays`.
#[test]
#[ignore = "a load check that takes a minute"]
fn replays_add_no_lag_to_a_relayed_match() {
    lag::run();
}

mod lag {
    use std::{
        collections::HashMap,
        net::SocketAddr,
        str::FromStr,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    use recharged_wfc_srv::{
        App,
        relay::{self, Mode},
        replays,
    };
    use sqlx::{
        Connection, Executor, PgConnection,
        postgres::{PgConnectOptions, PgPoolOptions},
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream, UdpSocket},
        runtime::Runtime,
    };

    use super::{Player, Server};

    #[derive(Clone, Copy)]
    enum Load {
        None,
        /// Replays a second.
        Rate(u32),
        /// Games sending one after another.
        Games(usize),
        /// Games streaming at once, each STREAM_CHUNK every STREAM_EVERY.
        Streams(usize),
    }

    const PHASES: [(&str, u64, Load); 5] = [
        ("alone", 20, Load::None),
        ("10 replays a second", 20, Load::Rate(10)),
        ("8 games at once, as fast as they can", 20, Load::Games(8)),
        ("16 games streaming, 10 KB/s each", 20, Load::Streams(16)),
        ("alone again", 10, Load::None),
    ];
    /// A live stream's pace: 50 times a real game's (about 200 bytes a second).
    const STREAM_CHUNK: usize = 1024;
    const STREAM_EVERY: Duration = Duration::from_millis(100);
    /// A replay's size: a 3-minute game of two players with Wii Remotes.
    const REPLAY_BYTES: usize = 90 * 1024;

    fn runtime(threads: Option<usize>) -> Runtime {
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        if let Some(threads) = threads {
            builder.worker_threads(threads);
        }
        builder.enable_all().build().unwrap()
    }

    pub fn run() {
        let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
        let options = PgConnectOptions::from_str(&url).unwrap();
        let database = format!("replays_lag_{}", std::process::id());
        let dir = std::env::temp_dir().join(&database);

        let server = runtime(None);
        let games = runtime(Some(2));
        let pinger = runtime(Some(1));

        let pool = server.block_on(async {
            let mut admin = PgConnection::connect_with(&options).await.unwrap();
            admin
                .execute(sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                    "CREATE DATABASE {database}"
                ))))
                .await
                .unwrap();
            let pool = PgPoolOptions::new()
                .max_connections(5)
                .connect_with(options.clone().database(&database))
                .await
                .unwrap();
            sqlx::migrate!().run(&pool).await.unwrap();
            pool
        });

        // The server, as main.rs starts it, with replays and the relay.
        let app = App::new(pool.clone()).with_replays(Some(replays::Config {
            games: replays::Games::Top(10),
            dir: dir.clone(),
        }));
        let (http, gpcm, natneg) = server.block_on(async {
            let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let gpcm = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let natneg = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let addresses = (
                http.local_addr().unwrap(),
                gpcm.local_addr().unwrap(),
                natneg.local_addr().unwrap(),
            );
            let relay = relay::Config {
                mode: Mode::Always,
                address: "127.0.0.1".into(),
                max: 4,
                port: addresses.2.port(),
                ports: Vec::new(),
            };
            let router = app.router(None, None);
            tokio::spawn(async move {
                axum::serve(
                    http,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .await
            });
            let gpcm_app = app.clone();
            tokio::spawn(async move { gpcm_app.serve_gpcm(gpcm).await });
            let natneg_app = app.clone();
            tokio::spawn(async move { natneg_app.serve_natneg(natneg, Some(relay)).await });
            addresses
        });

        // A top player, logged in from here as a game is.
        let (player, profile_id) = games.block_on(async {
            let server = Server {
                http,
                gpcm,
                http_from: None,
            };
            let player = Player::log_in(&server, 7).await;
            let profile_id: i32 = player.profile_id.parse().unwrap();
            let today = time::OffsetDateTime::now_utc().date();
            let mut userdata = vec![0; 128];
            userdata[0] = today.day();
            userdata[1] = u8::from(today.month());
            userdata[2..4].copy_from_slice(&(today.year() as u16).to_le_bytes());
            userdata[4..8].copy_from_slice(&1i32.to_le_bytes());
            sqlx::query(
                "INSERT INTO scores (profile_id, category, region, score, userdata)
                 VALUES ($1, 0, 2, 100, $2)",
            )
            .bind(profile_id)
            .bind(userdata)
            .execute(&pool)
            .await
            .unwrap();
            (player, profile_id)
        });
        let finder = app.clone();
        server.spawn(async move { finder.find_replay_players().await });
        let series = Arc::new(AtomicUsize::new(0));
        games.block_on(async {
            // The first look at the board runs at once; wait for it.
            for _ in 0..100 {
                if one_game(http, profile_id, &series, None).await.is_ok() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("the server never asked for a replay");
        });

        let phase = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let samples: Arc<Mutex<Vec<(usize, f64)>>> = Arc::default();
        let status: Arc<Mutex<Vec<(usize, f64)>>> = Arc::default();
        let games_done: Arc<Mutex<Vec<(usize, f64, f64)>>> = Arc::default();
        let failures = Arc::new(AtomicUsize::new(0));

        pinger.spawn(relayed_match(
            natneg,
            phase.clone(),
            done.clone(),
            samples.clone(),
        ));
        pinger.spawn(status_checks(
            http,
            phase.clone(),
            done.clone(),
            status.clone(),
        ));
        let replay = Arc::new(replay_file(REPLAY_BYTES));
        // Lets the match settle before the first phase counts.
        std::thread::sleep(Duration::from_secs(2));
        for (index, (name, seconds, load)) in PHASES.iter().enumerate() {
            phase.store(index, Ordering::SeqCst);
            eprintln!("phase {index}: {name}, {seconds} s");
            let until = Instant::now() + Duration::from_secs(*seconds);
            let senders: Vec<_> = match *load {
                Load::None => Vec::new(),
                Load::Rate(rate) => {
                    let (series, replay, games_done, failures) = (
                        series.clone(),
                        replay.clone(),
                        games_done.clone(),
                        failures.clone(),
                    );
                    vec![games.spawn(async move {
                        let mut tick = tokio::time::interval(Duration::from_secs(1) / rate);
                        while Instant::now() < until {
                            tick.tick().await;
                            let (series, replay, games_done, failures) = (
                                series.clone(),
                                replay.clone(),
                                games_done.clone(),
                                failures.clone(),
                            );
                            tokio::spawn(async move {
                                match one_game(http, profile_id, &series, Some(&replay)).await {
                                    Ok((report, upload)) => {
                                        games_done.lock().unwrap().push((index, report, upload))
                                    }
                                    Err(_) => {
                                        failures.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            });
                        }
                    })]
                }
                Load::Streams(count) => (0..count)
                    .map(|_| {
                        let (series, games_done, failures) =
                            (series.clone(), games_done.clone(), failures.clone());
                        games.spawn(async move {
                            match one_stream(http, profile_id, &series, until).await {
                                Ok(bytes) => games_done.lock().unwrap().push((index, bytes, 0.0)),
                                Err(error) => {
                                    eprintln!("stream: {error}");
                                    failures.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        })
                    })
                    .collect(),
                Load::Games(count) => (0..count)
                    .map(|_| {
                        let (series, replay, games_done, failures) = (
                            series.clone(),
                            replay.clone(),
                            games_done.clone(),
                            failures.clone(),
                        );
                        games.spawn(async move {
                            while Instant::now() < until {
                                match one_game(http, profile_id, &series, Some(&replay)).await {
                                    Ok((report, upload)) => {
                                        games_done.lock().unwrap().push((index, report, upload))
                                    }
                                    Err(_) => {
                                        failures.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            }
                        })
                    })
                    .collect(),
            };
            std::thread::sleep(until.saturating_duration_since(Instant::now()));
            for sender in senders {
                games.block_on(sender).unwrap();
            }
        }
        done.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(500));
        drop(player);

        // What each phase saw.
        let samples = samples.lock().unwrap().clone();
        let status = status.lock().unwrap().clone();
        let games_done = games_done.lock().unwrap().clone();
        eprintln!("\nrelayed match, round trip through the relay at 60 packets a second (ms):");
        for (index, (name, _, _)) in PHASES.iter().enumerate() {
            let phase: Vec<f64> = samples
                .iter()
                .filter(|(at, _)| *at == index)
                .map(|(_, rtt)| *rtt)
                .collect();
            eprintln!("  {name:<38} {}", summary(phase));
        }
        eprintln!("\nGET /status from the match's machine (ms):");
        for (index, (name, _, _)) in PHASES.iter().enumerate() {
            let phase: Vec<f64> = status
                .iter()
                .filter(|(at, _)| *at == index)
                .map(|(_, ms)| *ms)
                .collect();
            eprintln!("  {name:<38} {}", summary(phase));
        }
        eprintln!("\nreplays sent: game report answered, then the replay kept (ms):");
        for (index, (name, seconds, load)) in PHASES.iter().enumerate() {
            if matches!(load, Load::None) {
                continue;
            }
            if matches!(load, Load::Streams(_)) {
                let sent: f64 = games_done
                    .iter()
                    .filter(|(at, _, _)| *at == index)
                    .map(|(_, bytes, _)| *bytes)
                    .sum();
                eprintln!("  {name}: {:.1} MB streamed", sent / 1e6);
                continue;
            }
            let phase: Vec<&(usize, f64, f64)> = games_done
                .iter()
                .filter(|(at, _, _)| *at == index)
                .collect();
            eprintln!(
                "  {name}: {} replays ({:.1} a second)",
                phase.len(),
                phase.len() as f64 / *seconds as f64
            );
            eprintln!(
                "    report {}",
                summary(phase.iter().map(|(_, report, _)| *report).collect())
            );
            eprintln!(
                "    upload {}",
                summary(phase.iter().map(|(_, _, upload)| *upload).collect())
            );
        }
        let (files, bytes) = files_in(&dir);
        let failed = failures.load(Ordering::Relaxed);
        eprintln!(
            "\nfailed games: {failed}; files kept: {files}, {:.1} MB",
            bytes as f64 / 1e6
        );

        drop(pinger);
        drop(games);
        server.block_on(async {
            pool.close().await;
            let mut admin = PgConnection::connect_with(&options).await.unwrap();
            admin
                .execute(sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                    "DROP DATABASE {database} WITH (FORCE)"
                ))))
                .await
                .unwrap();
        });
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(failed, 0);
        // Every replay sent was kept (the first game, which waited for the
        // server to ask, sent none; streams keep no file).
        let streams = PHASES
            .iter()
            .enumerate()
            .filter(|(_, (_, _, load))| matches!(load, Load::Streams(_)))
            .map(|(index, _)| games_done.iter().filter(|(at, _, _)| *at == index).count())
            .sum::<usize>();
        assert_eq!(files, games_done.len() - streams);
    }

    /// Count, median, 90th, 99th, 99.9th percentile and the largest.
    fn summary(mut values: Vec<f64>) -> String {
        if values.is_empty() {
            return "none".into();
        }
        values.sort_by(f64::total_cmp);
        let at = |share: f64| values[((values.len() - 1) as f64 * share).round() as usize];
        format!(
            "n {:5}  median {:6.3}  p90 {:6.3}  p99 {:6.3}  p99.9 {:6.3}  max {:7.3}",
            values.len(),
            at(0.5),
            at(0.9),
            at(0.99),
            at(0.999),
            values[values.len() - 1]
        )
    }

    fn files_in(dir: &std::path::Path) -> (usize, u64) {
        let mut found = (0, 0);
        let Ok(entries) = std::fs::read_dir(dir) else {
            return found;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let (files, bytes) = files_in(&path);
                found.0 += files;
                found.1 += bytes;
            } else if path.extension().is_some_and(|ext| ext == "msc") {
                found.0 += 1;
                found.1 += entry.metadata().unwrap().len();
            }
        }
        found
    }

    /// A replay file of `size` bytes in all, its stream bytes made up.
    fn replay_file(size: usize) -> Vec<u8> {
        let build = b"1.2.0 (lagtest)";
        let mut header = vec![build.len() as u8];
        header.extend_from_slice(build);
        header.extend_from_slice(b"R4QE01");
        header.push(1);
        header.extend_from_slice(&1_795_000_000i64.to_le_bytes());
        let packed = size - 12 - (1 + build.len() + 6 + 1 + 8 + 4 + 4 + 15);
        header.extend_from_slice(&(packed as u32 * 4).to_le_bytes());
        header.extend_from_slice(&(packed as u32).to_le_bytes());
        header.extend_from_slice(&9000u32.to_le_bytes());
        header.extend_from_slice(&[1, 0, 2, 0, 16, 0, 3, 0, 1, 0, 0]);
        let mut file = b"MSCRPLY\x1a".to_vec();
        file.extend_from_slice(&1u16.to_le_bytes());
        file.extend_from_slice(&(header.len() as u16).to_le_bytes());
        file.extend_from_slice(&header);
        let mut state = 0x2545_f491_u32;
        file.extend((0..packed).map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        }));
        assert_eq!(file.len(), size);
        file
    }

    /// One game of a series of its own: its start, its end with the
    /// server's answer, and, given `replay`, the replay sent. The times of the
    /// game's report and of the replay, in ms.
    async fn one_game(
        http: SocketAddr,
        profile_id: i32,
        series: &AtomicUsize,
        replay: Option<&[u8]>,
    ) -> Result<(f64, f64), String> {
        let series = 1_800_000_000 + series.fetch_add(1, Ordering::Relaxed) as i64;
        let report = |event: &str| {
            let game = (event == "game").then(|| {
                serde_json::json!({
                    "number": 1, "score": {"home": 2, "away": 1},
                    "captains": {"home": "mario", "away": "bowser"},
                    "stadium": "unknown", "ending": "normal", "seconds": 180,
                })
            });
            serde_json::json!({
                "profile_id": profile_id, "release": "R4QE", "event": event, "series": series,
                "mode": "ranked", "best_of": 3, "side": "home", "mii": "Mario",
                "opponent_mii": "Luigi", "captains": {"home": "mario", "away": "bowser"},
                "sidekicks": {"home": [], "away": []}, "game": game, "reason": null,
                "replays": true,
            })
            .to_string()
        };
        let (status, body) = post(http, "/api/v1/wfc/reports", report("start").as_bytes()).await?;
        if status != 200 {
            return Err(format!("start: {status} {body}"));
        }
        let asked = Instant::now();
        let (status, body) = post(http, "/api/v1/wfc/reports", report("game").as_bytes()).await?;
        let report_ms = asked.elapsed().as_secs_f64() * 1e3;
        if status != 200 || !body.contains(r#""replay":true"#) {
            return Err(format!("game: {status} {body}"));
        }
        let Some(replay) = replay else {
            return Ok((report_ms, 0.0));
        };
        let sent = Instant::now();
        let path = format!("/api/v1/wfc/replays?profile_id={profile_id}&series={series}&game=1");
        let (status, body) = post(http, &path, replay).await?;
        if status != 200 {
            return Err(format!("replay: {status} {body}"));
        }
        Ok((report_ms, sent.elapsed().as_secs_f64() * 1e3))
    }

    /// One game of a series of its own streaming until `until`: its start
    /// (answered `"stream": true`), then one chunked request of its steps.
    /// The bytes sent.
    async fn one_stream(
        http: SocketAddr,
        profile_id: i32,
        series: &AtomicUsize,
        until: Instant,
    ) -> Result<f64, String> {
        let series = 1_800_000_000 + series.fetch_add(1, Ordering::Relaxed) as i64;
        let start = serde_json::json!({
            "profile_id": profile_id, "release": "R4QE", "event": "start", "series": series,
            "mode": "ranked", "best_of": 3, "side": "home", "mii": "Mario",
            "opponent_mii": "Luigi", "captains": {"home": "mario", "away": "bowser"},
            "sidekicks": {"home": [], "away": []}, "game": null, "reason": null,
            "replays": true,
        })
        .to_string();
        let (status, body) = post(http, "/api/v1/wfc/reports", start.as_bytes()).await?;
        if status != 200 || !body.contains(r#""stream":true"#) {
            return Err(format!("start: {status} {body}"));
        }
        let mut stream = TcpStream::connect(http).await.map_err(|e| e.to_string())?;
        let head = format!(
            "POST /api/v1/wfc/streams?profile_id={profile_id}&series={series}&game=1&offset=0 HTTP/1.1\r\n\
             Host: 2.31.48.136\r\nContent-Type: application/octet-stream\r\n\
             Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        );
        stream
            .write_all(head.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let chunk = [0x5a; STREAM_CHUNK];
        let mut sent = 0;
        let mut tick = tokio::time::interval(STREAM_EVERY);
        while Instant::now() < until {
            tick.tick().await;
            stream
                .write_all(format!("{STREAM_CHUNK:x}\r\n").as_bytes())
                .await
                .map_err(|e| e.to_string())?;
            stream.write_all(&chunk).await.map_err(|e| e.to_string())?;
            stream.write_all(b"\r\n").await.map_err(|e| e.to_string())?;
            sent += STREAM_CHUNK;
        }
        stream
            .write_all(b"0\r\n\r\n")
            .await
            .map_err(|e| e.to_string())?;
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .await
            .map_err(|e| e.to_string())?;
        if !response.starts_with("HTTP/1.1 200") {
            return Err(format!(
                "stream: {}",
                response.lines().next().unwrap_or_default()
            ));
        }
        Ok(sent as f64)
    }

    async fn post(http: SocketAddr, path: &str, body: &[u8]) -> Result<(u16, String), String> {
        let mut stream = TcpStream::connect(http).await.map_err(|e| e.to_string())?;
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: 2.31.48.136\r\nContent-Length: {}\r\n\
             Content-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream
            .write_all(head.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        stream.write_all(body).await.map_err(|e| e.to_string())?;
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .await
            .map_err(|e| e.to_string())?;
        let (head, body) = response.split_once("\r\n\r\n").ok_or("no head")?;
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|status| status.parse().ok())
            .ok_or("no status")?;
        Ok((status, body.to_owned()))
    }

    /// `GET /status` every 50 ms, timed, by phase.
    async fn status_checks(
        http: SocketAddr,
        phase: Arc<AtomicUsize>,
        done: Arc<AtomicBool>,
        times: Arc<Mutex<Vec<(usize, f64)>>>,
    ) {
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        while !done.load(Ordering::SeqCst) {
            tick.tick().await;
            let at = phase.load(Ordering::SeqCst);
            let started = Instant::now();
            let mut stream = TcpStream::connect(http).await.unwrap();
            stream
                .write_all(
                    b"GET /status HTTP/1.1\r\nHost: 2.31.48.136\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            let mut response = Vec::new();
            stream.read_to_end(&mut response).await.unwrap();
            times
                .lock()
                .unwrap()
                .push((at, started.elapsed().as_secs_f64() * 1e3));
        }
    }

    /// Two games the relay carries (as the relay test sets them up), the
    /// first sending a 200-byte match packet 60 times a second, the second
    /// sending each back: each round trip, by the phase it was sent in.
    async fn relayed_match(
        natneg: SocketAddr,
        phase: Arc<AtomicUsize>,
        done: Arc<AtomicBool>,
        samples: Arc<Mutex<Vec<(usize, f64)>>>,
    ) {
        let packet = |kind: u8, body: &[u8]| {
            let mut packet = b"\xFD\xFC\x1E\x66\x6A\xB2\x03".to_vec();
            packet.push(kind);
            packet.extend_from_slice(&0x1A61_0001u32.to_be_bytes());
            packet.extend_from_slice(body);
            packet
        };
        async fn recv(socket: &UdpSocket) -> Vec<u8> {
            let mut packet = [0; 2048];
            let (len, _) =
                tokio::time::timeout(Duration::from_secs(5), socket.recv_from(&mut packet))
                    .await
                    .expect("a packet")
                    .unwrap();
            packet[..len].to_vec()
        }
        let mut games = Vec::new();
        for index in 0..2u8 {
            let game = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let negotiate = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            for port_type in 0..4u8 {
                let socket = if port_type == 0 { &game } else { &negotiate };
                let init = packet(0, &[port_type, index, 1, 127, 0, 0, 1, 0, 0, b'm', 0]);
                socket.send_to(&init, natneg).await.unwrap();
            }
            games.push((game, negotiate));
        }
        for (index, (game, negotiate)) in games.iter().enumerate() {
            assert_eq!(recv(game).await[7], 1);
            while recv(negotiate).await[7] != 5 {}
            negotiate
                .send_to(&packet(6, &[0, index as u8]), natneg)
                .await
                .unwrap();
        }
        let mut games = games.into_iter().map(|(game, _)| Arc::new(game));
        let (first, second) = (games.next().unwrap(), games.next().unwrap());

        // The second game sends every packet back.
        let echo = second.clone();
        let echo_done = done.clone();
        tokio::spawn(async move {
            let mut packet = [0; 2048];
            while !echo_done.load(Ordering::SeqCst) {
                if let Ok(Ok((len, _))) =
                    tokio::time::timeout(Duration::from_millis(200), echo.recv_from(&mut packet))
                        .await
                {
                    echo.send_to(&packet[..len], natneg).await.unwrap();
                }
            }
        });
        let sent: Arc<Mutex<HashMap<u32, (Instant, usize)>>> = Arc::default();
        let receiver = first.clone();
        let (receiver_sent, receiver_done) = (sent.clone(), done.clone());
        tokio::spawn(async move {
            let mut packet = [0; 2048];
            while !receiver_done.load(Ordering::SeqCst) {
                if let Ok(Ok((len, _))) = tokio::time::timeout(
                    Duration::from_millis(200),
                    receiver.recv_from(&mut packet),
                )
                .await
                    && len >= 6
                {
                    let sequence = u32::from_le_bytes(packet[2..6].try_into().unwrap());
                    if let Some((at, phase)) = receiver_sent.lock().unwrap().remove(&sequence) {
                        samples
                            .lock()
                            .unwrap()
                            .push((phase, at.elapsed().as_secs_f64() * 1e3));
                    }
                }
            }
        });
        let mut tick = tokio::time::interval(Duration::from_secs(1) / 60);
        let mut match_packet = vec![0x5A; 200];
        match_packet[..2].copy_from_slice(b"\xFE\xFE");
        for sequence in 0u32.. {
            if done.load(Ordering::SeqCst) {
                break;
            }
            tick.tick().await;
            match_packet[2..6].copy_from_slice(&sequence.to_le_bytes());
            sent.lock()
                .unwrap()
                .insert(sequence, (Instant::now(), phase.load(Ordering::SeqCst)));
            first.send_to(&match_packet, natneg).await.unwrap();
        }
    }
}
