//! `/admin`: Google sign-in against a fake Google, and what it guards.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use axum::{
    Form, Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Request, StatusCode, header, request},
    routing::post,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use recharged_wfc_srv::admin::Config;
use reqwest::Url;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tower::ServiceExt;

const PUBLIC_URL: &str = "http://127.0.0.1:8080";
const CLIENT_ID: &str = "client.apps.googleusercontent.com";
const CLIENT_SECRET: &str = "client-secret";
const CODE: &str = "the-code";

/// The pages every admin sees: all but the owners' Settings, Maintenance and
/// API keys pages.
const PAGES: [&str; 12] = [
    "/admin",
    "/admin/players",
    "/admin/matchmaking",
    "/admin/matches",
    "/admin/monitoring",
    "/admin/streams",
    "/admin/leaderboards",
    "/admin/stats",
    "/admin/competitive",
    "/admin/events",
    "/admin/database",
    "/admin/logs",
];

#[sqlx::test]
async fn an_admin_signs_in_sees_every_section_and_signs_out(pool: PgPool) {
    let (config, google) = fake_google().await;
    let mut browser = Browser::new(recharged_wfc_srv::App::new(pool).router(Some(config), None));

    let (status, _, page) = browser.get("/admin").await;
    assert_eq!(status, 200);
    assert!(page.contains(r#"href="http://127.0.0.1:8080/admin/login""#));
    assert_eq!(browser.get("/admin/api/overview").await.0, 401);
    assert_eq!(browser.get("/admin/api/desyncs/1/1/home").await.0, 401);
    assert_eq!(browser.get("/admin/api/desyncs/1/1").await.0, 401);

    let params = start_sign_in(&mut browser, "/admin/login").await;
    google.approve(&params, "Admin@Example.com");
    let (status, headers, _) = browser.callback(CODE, &params["state"]).await;
    assert_eq!(status, 303);
    assert_eq!(headers[header::LOCATION], "/admin");
    let session = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap())
        .find(|value| value.starts_with("wfc_admin="))
        .unwrap();
    for attribute in ["HttpOnly", "SameSite=Lax", "Path=/admin"] {
        assert!(session.contains(attribute), "{session}");
    }
    assert!(!browser.cookies.contains_key("wfc_admin_login"));

    for path in PAGES {
        let (status, _, page) = browser.get(path).await;
        assert_eq!(status, 200, "{path}");
        assert!(page.contains("/admin/admin.js"), "{path}");
    }
    assert_eq!(browser.get("/admin/elsewhere").await.0, 404);
    // A profile's or a match's own page, for a number only.
    assert_eq!(browser.get("/admin/players/999999999").await.0, 200);
    assert_eq!(browser.get("/admin/api/desyncs/1/1/home").await.0, 404);
    assert_eq!(browser.get("/admin/api/desyncs/1/1").await.0, 404);
    assert_eq!(browser.get("/admin/matches/12").await.0, 200);
    for path in [
        "/admin/matches/twelve",
        "/admin/matches/",
        "/admin/leaderboards/1",
    ] {
        assert_eq!(browser.get(path).await.0, 404, "{path}");
    }

    for (api, check) in [
        ("overview", "/players/accounts"),
        ("overview", "/matchmaking/sessions"),
        ("overview", "/matches/in_progress"),
        ("players", "/profiles/0/friend_code"),
        ("matchmaking", "/totals/searching"),
        ("matches", "/totals/one_sided"),
        ("monitoring", "/by_day/0/errors"),
        ("monitoring", "/desyncs"),
        ("monitoring", "/divergences"),
        ("database", "/tables/0/name"),
        ("leaderboards", "/totals/entries"),
        ("stats", "/totals/games"),
        ("competitive", "/rule_sets/0/rules/tweaks"),
        ("logs", "/files"),
    ] {
        let (status, _, body) = browser.get(&format!("/admin/api/{api}")).await;
        assert_eq!(status, 200, "{api}");
        let data: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(data["viewer"]["email"], "admin@example.com", "{api}");
        assert_eq!(data["server"]["version"], recharged_wfc_srv::VERSION);
        assert_eq!(data["server"]["revision"], recharged_wfc_srv::REVISION);
        assert!(data["error"].is_null(), "{body}");
        assert!(data["content"].pointer(check).is_some(), "{body}");
    }

    let (status, _, body) = browser.get("/admin/api/players/999999999").await;
    assert_eq!(status, 200);
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        data["content"]["profile"]["friend_code"], "1770-9365-9135",
        "{body}"
    );
    assert_eq!(data["content"]["stats"][0]["mode"], "ranked", "{body}");

    // No match 12 yet: no content, and no error either.
    let (status, _, body) = browser.get("/admin/api/matches/12").await;
    assert_eq!(status, 200);
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(
        data["content"].is_null() && data["error"].is_null(),
        "{body}"
    );

    let (status, _, _) = browser
        .send(Request::post("/admin/logout").header(header::ORIGIN, PUBLIC_URL))
        .await;
    assert_eq!(status, 303);
    assert!(!browser.cookies.contains_key("wfc_admin"));
    assert_eq!(browser.get("/admin/api/overview").await.0, 401);
    assert_eq!(browser.get("/admin/api/matches/12").await.0, 401);
}

/// Neither waits for the other's connections: a long CSV download never keeps
/// a login waiting, and a busy evening never the dashboard.
#[sqlx::test]
async fn the_pages_and_the_games_have_connections_of_their_own(pool: PgPool) {
    let admin_pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(pool.connect_options().as_ref().clone())
        .await
        .unwrap();
    let (config, google) = fake_google().await;
    let app = recharged_wfc_srv::App::new(pool.clone()).with_admin_pool(admin_pool.clone());
    let mut browser = Browser::new(app.router(Some(config), None));
    sign_in(&mut browser, &google, "admin@example.com").await;

    // Every connection of the games' in use.
    let max = pool.options().get_max_connections();
    let mut busy = Vec::new();
    for _ in 0..max {
        busy.push(pool.acquire().await.unwrap());
    }
    for path in PAGES {
        // The logs are files, and off here.
        let api = match path.trim_start_matches("/admin").trim_start_matches('/') {
            "logs" => continue,
            "" => "overview",
            page => page,
        };
        let (status, _, body) = browser.get(&format!("/admin/api/{api}")).await;
        assert_eq!(status, 200, "{api}");
        let data: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(data["error"].is_null(), "{api}: {}", data["error"]);
        // The pages show the games' connections, not their own.
        assert_eq!(
            data["server"]["pool"],
            serde_json::json!({ "size": max, "idle": 0, "max": max }),
            "{api}"
        );
    }
    drop(busy);

    // The dashboard's only one in use, as during a download.
    let download = admin_pool.acquire().await.unwrap();
    let online = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        browser.get("/api/v1/online"),
    );
    assert_eq!(online.await.expect("the games' own connections").0, 200);
    drop(download);
    // The test's database goes once nothing is connected to it.
    admin_pool.close().await;
}

#[sqlx::test]
async fn only_an_owner_wipes_the_leaderboards_and_only_when_asked_twice(pool: PgPool) {
    const ASK: &str = "/admin/api/maintenance/wipe-leaderboards";
    const CONFIRM: &str = "/admin/api/maintenance/wipe-leaderboards/confirm";
    for (profile_id, category) in [(1, 0), (2, 1)] {
        sqlx::query(
            "INSERT INTO scores (profile_id, category, region, score, userdata)
             VALUES ($1, $2, 4, 10, '')",
        )
        .bind(profile_id)
        .bind(category)
        .execute(&pool)
        .await
        .unwrap();
    }
    let scores = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM scores")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let (config, google) = fake_google().await;
    let app = recharged_wfc_srv::App::new(pool.clone()).router(Some(config), None);

    // An admin, not an owner: no page, no nav item, no wipe.
    let mut admin = Browser::new(app.clone());
    sign_in(&mut admin, &google, "second@example.com").await;
    assert_eq!(admin.get("/admin/maintenance").await.0, 404);
    assert_eq!(admin.get("/admin/api/maintenance").await.0, 403);
    assert_eq!(admin.get("/admin/settings").await.0, 404);
    assert_eq!(admin.get("/admin/api/settings").await.0, 403);
    assert_eq!(admin.post_json(ASK, None).await.0, 403);
    let (_, _, body) = admin.get("/admin/api/overview").await;
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(data["viewer"]["owner"], false, "{body}");

    // The owner, who is in OWNER_GOOGLE_EMAILS only.
    let mut owner = Browser::new(app);
    sign_in(&mut owner, &google, "owner@example.com").await;
    assert_eq!(owner.get("/admin/maintenance").await.0, 200);
    let (status, _, body) = owner.get("/admin/api/maintenance").await;
    assert_eq!(status, 200);
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(data["viewer"]["owner"], true, "{body}");
    assert_eq!(data["content"]["leaderboards"]["entries"], 2, "{body}");
    assert_eq!(data["content"]["daily"]["running"], false, "{body}");
    // Without profiles, launchers get no message to post.
    assert_eq!(owner.get("/admin/settings").await.0, 200);
    let (status, _, body) = owner.get("/admin/api/settings").await;
    assert_eq!(status, 200);
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(data["content"]["launcher_message"].is_null(), "{body}");
    assert!(data["content"]["texture_pack"].is_null(), "{body}");
    let message = serde_json::json!({ "markdown": "Hi", "tone": "info" });
    let (status, _) = owner
        .post_json("/admin/api/settings/launcher-message", Some(message))
        .await;
    assert_eq!(status, 404);

    // Never from another site, nor without the first ask.
    let (status, _, _) = owner
        .send(Request::post(ASK).header(header::ORIGIN, "https://elsewhere.example"))
        .await;
    assert_eq!(status, 403);
    let confirm =
        |token: &str, phrase: &str| Some(serde_json::json!({ "token": token, "phrase": phrase }));
    let (status, answer) = owner
        .post_json(CONFIRM, confirm("made-up", "wipe all leaderboards"))
        .await;
    assert_eq!(status, 409, "{answer}");

    // The first ask tells what goes; a wrong phrase uses its token up.
    let (status, asked) = owner.post_json(ASK, None).await;
    assert_eq!(status, 200, "{asked}");
    assert_eq!(asked["phrase"], "wipe all leaderboards");
    assert_eq!(asked["impact"]["entries"], 2, "{asked}");
    let token = asked["token"].as_str().unwrap();
    let (status, answer) = owner.post_json(CONFIRM, confirm(token, "wipe")).await;
    assert_eq!(status, 400, "{answer}");
    let (status, _) = owner
        .post_json(CONFIRM, confirm(token, "wipe all leaderboards"))
        .await;
    assert_eq!(status, 409);
    assert_eq!(scores().await, 2, "nothing wiped yet");

    let (_, asked) = owner.post_json(ASK, None).await;
    let token = asked["token"].as_str().unwrap();
    let (status, wiped) = owner
        .post_json(CONFIRM, confirm(token, "wipe all leaderboards"))
        .await;
    assert_eq!(status, 200, "{wiped}");
    assert_eq!(wiped, serde_json::json!({ "scores": 2, "past_scores": 0 }));
    assert_eq!(scores().await, 0);
}

#[sqlx::test]
async fn only_an_owner_makes_and_revokes_api_keys_and_sees_where_they_came_from(pool: PgPool) {
    const KEYS: &str = "/admin/api/keys";
    let (config, google) = fake_google().await;
    let dir = std::env::temp_dir().join(format!("wfc-admin-keys-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let replays = recharged_wfc_srv::replays::Config {
        games: recharged_wfc_srv::replays::Games::All,
        dir: dir.clone(),
    };
    // Behind the server's own proxy, as in production.
    let app = recharged_wfc_srv::App::new(pool)
        .with_replays(Some(replays))
        .router(Some(config), None)
        .layer(axum::extract::connect_info::MockConnectInfo(
            std::net::SocketAddr::from(([127, 0, 0, 1], 5000)),
        ));
    let new_key = serde_json::json!({
        "name": "Match archive",
        "note": "Keeps a copy of the replays",
        "actions": ["replays"],
    });

    // An admin, not an owner: no page, no keys.
    let mut admin = Browser::new(app.clone());
    sign_in(&mut admin, &google, "second@example.com").await;
    assert_eq!(admin.get("/admin/keys").await.0, 404);
    assert_eq!(admin.get(KEYS).await.0, 403);
    assert_eq!(admin.post_json(KEYS, Some(new_key.clone())).await.0, 403);
    assert_eq!(
        admin.post_json(&format!("{KEYS}/1/revoke"), None).await.0,
        403
    );

    let mut owner = Browser::new(app.clone());
    sign_in(&mut owner, &google, "owner@example.com").await;
    assert_eq!(owner.get("/admin/keys").await.0, 200);
    let read = |body: String| serde_json::from_str::<serde_json::Value>(&body).unwrap();
    let (status, _, body) = owner.get(KEYS).await;
    assert_eq!(status, 200);
    let content = read(body)["content"].clone();
    assert_eq!(content["keys"], serde_json::json!([]));
    assert_eq!(content["replays"], true);
    assert_eq!(content["max_age_days"], 7);
    assert_eq!(content["per_minute"], 60);
    assert_eq!(content["actions"][0]["id"], "replays");

    // A key needs a name, an action and an expiry still to come.
    for wrong in [
        serde_json::json!({ "name": "", "actions": ["replays"] }),
        serde_json::json!({ "name": "Archive", "actions": [] }),
        serde_json::json!({ "name": "Archive", "actions": ["replays"],
                            "expires_at": "2020-01-01T00:00:00Z" }),
    ] {
        let (status, answer) = owner.post_json(KEYS, Some(wrong.clone())).await;
        assert_eq!(status, 400, "{wrong}: {answer}");
    }
    let (status, made) = owner.post_json(KEYS, Some(new_key)).await;
    assert_eq!(status, 201, "{made}");
    let key = made["key"].as_str().unwrap().to_owned();
    let id = made["id"].as_i64().unwrap();
    assert!(key.starts_with("rwfc_"), "{key}");

    // Its holder lists the replays from an address the owner then sees.
    let mut api = Browser::new(app);
    let call = |key: &str| {
        Request::get("/api/public/v1/replays")
            .header(header::AUTHORIZATION, format!("Bearer {key}"))
            .header("x-forwarded-proto", "https")
            .header("cf-connecting-ip", "203.0.113.7")
    };
    let (status, _, body) = api.send(call(&key)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(read(body)["replays"], serde_json::json!([]));
    let (_, _, body) = owner.get(KEYS).await;
    assert!(!body.contains(&key), "a key shows once only");
    let listed = read(body)["content"]["keys"][0].clone();
    assert_eq!(listed["id"], id, "{listed}");
    assert_eq!(listed["name"], "Match archive", "{listed}");
    assert_eq!(listed["prefix"], key[..12], "{listed}");
    assert_eq!(
        listed["actions"],
        serde_json::json!(["replays"]),
        "{listed}"
    );
    assert_eq!(listed["state"], "active", "{listed}");
    assert_eq!(listed["created_by"], "owner@example.com", "{listed}");
    assert_eq!(listed["requests"], 1, "{listed}");
    assert_eq!(listed["addresses"][0]["address"], "203.0.113.7", "{listed}");
    assert_eq!(listed["addresses"][0]["requests"], 1, "{listed}");

    // Revoked once, for good: its next request is refused.
    let revoke = format!("{KEYS}/{id}/revoke");
    assert_eq!(owner.post_json(&revoke, None).await.0, 200);
    assert_eq!(owner.post_json(&revoke, None).await.0, 409);
    assert_eq!(
        owner
            .post_json(&format!("{KEYS}/999999/revoke"), None)
            .await
            .0,
        404
    );
    let (status, _, body) = api.send(call(&key)).await;
    assert_eq!(status, 401, "{body}");
    assert_eq!(read(body)["code"], "key_revoked");
    let (_, _, body) = owner.get(KEYS).await;
    let listed = read(body)["content"]["keys"][0].clone();
    assert_eq!(listed["state"], "revoked", "{listed}");
    assert_eq!(listed["revoked_by"], "owner@example.com", "{listed}");
    assert_eq!(listed["requests"], 2, "{listed}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[sqlx::test]
async fn an_admin_deletes_a_player_and_only_when_asked_twice(pool: PgPool) {
    const ASK: &str = "/admin/api/players/delete";
    const CONFIRM: &str = "/admin/api/players/delete/confirm";
    let mut conn = pool.acquire().await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO accounts (user_id) VALUES (5);
         INSERT INTO profiles (profile_id, user_id, gsbrcd, unique_nick, ingamesn)
             VALUES (1000000005, 5, 'R4QEaaaaaaa', '5R4QEaaaaaaa', 'Cheater');
         INSERT INTO players (display_name) VALUES ('Cheater');
         INSERT INTO player_wfc_profiles (profile_id, player_id)
             SELECT 1000000005, player_id FROM players;
         INSERT INTO scores (profile_id, category, region, score, userdata)
             VALUES (1000000005, 0, 2, 999999, ''), (1000000005, 1, 2, 999999, '');",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    drop(conn);
    let count = |sql: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let (config, google) = fake_google().await;
    let app = recharged_wfc_srv::App::new(pool.clone()).router(Some(config), None);
    let ask = Some(serde_json::json!({ "profile_id": 1000000005 }));
    let confirm = |token: &str, phrase: &str| {
        Some(serde_json::json!({ "profile_id": 1000000005, "token": token, "phrase": phrase }))
    };

    // An admin who is not an owner may, never from another site.
    let mut admin = Browser::new(app.clone());
    sign_in(&mut admin, &google, "second@example.com").await;
    let elsewhere = Request::post(ASK)
        .header(header::ORIGIN, "https://elsewhere.example")
        .header(header::CONTENT_TYPE, "application/json");
    let body = Body::from(r#"{"profile_id": 1000000005}"#);
    assert_eq!(admin.send_body(elsewhere, body).await.0, 403);
    let (status, answer) = admin
        .post_json(ASK, Some(serde_json::json!({ "profile_id": 7 })))
        .await;
    assert_eq!(status, 409, "{answer}");
    let (status, asked) = admin.post_json(ASK, ask.clone()).await;
    assert_eq!(status, 200, "{asked}");
    assert_eq!(asked["phrase"], "delete and ban this player");
    assert_eq!(asked["impact"]["player"]["name"], "Cheater", "{asked}");
    assert_eq!(asked["impact"]["scores"], 2, "{asked}");
    let token = asked["token"].as_str().unwrap();
    let (status, _) = admin.post_json(CONFIRM, confirm(token, "delete")).await;
    assert_eq!(status, 400);
    // A confirmation is its own admin's: the owner can't use it.
    let (_, asked) = admin.post_json(ASK, ask.clone()).await;
    let token = asked["token"].as_str().unwrap();
    let mut owner = Browser::new(app);
    sign_in(&mut owner, &google, "owner@example.com").await;
    let (status, _) = owner
        .post_json(CONFIRM, confirm(token, "delete and ban this player"))
        .await;
    assert_eq!(status, 409);
    assert_eq!(
        count("SELECT count(*) FROM players").await,
        1,
        "nothing deleted yet"
    );

    let (_, asked) = admin.post_json(ASK, ask).await;
    let token = asked["token"].as_str().unwrap();
    let (status, deleted) = admin
        .post_json(CONFIRM, confirm(token, "delete and ban this player"))
        .await;
    assert_eq!(status, 200, "{deleted}");
    assert_eq!(deleted["scores"], 2, "{deleted}");
    assert_eq!(count("SELECT count(*) FROM players").await, 0);
    assert_eq!(count("SELECT count(*) FROM scores").await, 0);
    assert_eq!(
        count("SELECT count(*) FROM profiles WHERE profile_id = 1000000005").await,
        1
    );

    // The console is banned, as the player was named, until an admin lifts it.
    assert_eq!(deleted["consoles"], 1, "{deleted}");
    let ban_id = deleted["ban_id"].as_i64().unwrap();
    let (status, _, detail) = admin.get("/admin/api/players/1000000005").await;
    assert_eq!(status, 200);
    let detail: serde_json::Value = serde_json::from_str(&detail).unwrap();
    assert_eq!(
        detail["content"]["profile"]["ban"]["ban_id"], ban_id,
        "{detail}"
    );
    assert_eq!(
        detail["content"]["profile"]["ban"]["name"], "Cheater",
        "{detail}"
    );
    assert_eq!(
        detail["content"]["profile"]["ban"]["banned_by"],
        "second@example.com"
    );
    let (_, _, list) = admin.get("/admin/api/players").await;
    let list: serde_json::Value = serde_json::from_str(&list).unwrap();
    let row = list["content"]["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["profile_id"] == 1000000005)
        .unwrap();
    assert_eq!(row["banned"], true, "{row}");
    let lift = format!("/admin/api/bans/{ban_id}");
    let (status, _) = admin.send_json(Request::delete(&lift), None).await;
    assert_eq!(status, 204);
    assert_eq!(count("SELECT count(*) FROM banned_accounts").await, 0);
    let (status, _) = admin.send_json(Request::delete(&lift), None).await;
    assert_eq!(status, 404);
}

#[sqlx::test]
async fn only_an_owner_switches_test_sign_in_and_profiles_follow_at_once(pool: PgPool) {
    const SWITCH: &str = "/admin/api/settings/test-sign-in";
    let (config, google) = fake_google().await;
    let profiles = recharged_wfc_srv::profiles::Config::new(PUBLIC_URL, None, false).unwrap();
    let app = recharged_wfc_srv::App::new(pool).router(Some(config), Some(profiles));
    let mut launcher = Browser::new(app.clone());
    let mut test_sign_in = async || {
        let (_, _, body) = launcher.get("/api/v1/server").await;
        let server: serde_json::Value = serde_json::from_str(&body).unwrap();
        server["sign_in"]["test"].clone()
    };
    assert_eq!(test_sign_in().await, false);

    // An admin, not an owner, can't.
    let mut admin = Browser::new(app.clone());
    sign_in(&mut admin, &google, "second@example.com").await;
    let on = serde_json::json!({ "enabled": true });
    assert_eq!(admin.put_json(SWITCH, on.clone()).await.0, 403);

    // The owner sees PROFILES_TEST_SIGN_IN's value until switching it.
    let mut owner = Browser::new(app);
    sign_in(&mut owner, &google, "owner@example.com").await;
    let (_, _, body) = owner.get("/admin/api/settings").await;
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    let state = &data["content"]["test_sign_in"];
    assert_eq!(state["enabled"], false, "{body}");
    assert_eq!(state["switch"], serde_json::Value::Null, "{body}");

    let (status, state) = owner.put_json(SWITCH, on).await;
    assert_eq!(status, 200, "{state}");
    assert_eq!(state["enabled"], true);
    assert_eq!(state["default"], false);
    assert_eq!(state["switch"]["changed_by"], "owner@example.com");
    assert_eq!(test_sign_in().await, true);

    let (status, state) = owner
        .put_json(SWITCH, serde_json::json!({ "enabled": false }))
        .await;
    assert_eq!(status, 200, "{state}");
    assert_eq!(test_sign_in().await, false);
}

#[sqlx::test]
async fn only_an_owner_switches_ranked_by_skill_and_it_needs_profiles(pool: PgPool) {
    const SWITCH: &str = "/admin/api/settings/ranked-by-skill";
    let (config, google) = fake_google().await;
    let profiles = recharged_wfc_srv::profiles::Config::new(PUBLIC_URL, None, false).unwrap();
    let app =
        recharged_wfc_srv::App::new(pool.clone()).router(Some(config.clone()), Some(profiles));
    let on = serde_json::json!({ "enabled": true });

    let mut admin = Browser::new(app.clone());
    sign_in(&mut admin, &google, "second@example.com").await;
    assert_eq!(admin.put_json(SWITCH, on.clone()).await.0, 403);

    // Off until an owner switches it on.
    let mut owner = Browser::new(app);
    sign_in(&mut owner, &google, "owner@example.com").await;
    let (_, _, body) = owner.get("/admin/api/settings").await;
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    let state = &data["content"]["ranked_by_skill"];
    assert_eq!(state["enabled"], false, "{body}");
    assert_eq!(state["switch"], serde_json::Value::Null, "{body}");

    let (status, state) = owner.put_json(SWITCH, on).await;
    assert_eq!(status, 200, "{state}");
    assert_eq!(state["enabled"], true);
    assert_eq!(state["switch"]["changed_by"], "owner@example.com");
    let kept: bool =
        sqlx::query_scalar("SELECT enabled FROM switches WHERE name = 'ranked_by_skill'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(kept);

    // Without profiles there is nothing to switch.
    let bare = recharged_wfc_srv::App::new(pool).router(Some(config), None);
    let mut owner = Browser::new(bare);
    sign_in(&mut owner, &google, "owner@example.com").await;
    let (_, _, body) = owner.get("/admin/api/settings").await;
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(data["content"]["ranked_by_skill"].is_null(), "{body}");
    let on = serde_json::json!({ "enabled": true });
    assert_eq!(owner.put_json(SWITCH, on).await.0, 404);
}

#[sqlx::test]
async fn only_an_owner_sets_the_streams_limits_and_stops_them_and_a_restart_keeps_them(
    pool: PgPool,
) {
    const LIMITS: &str = "/admin/api/streams/limits";
    const STOP: &str = "/admin/api/streams/stop";
    let (config, google) = fake_google().await;
    let replays = || recharged_wfc_srv::replays::Config {
        games: recharged_wfc_srv::replays::Games::All,
        dir: std::env::temp_dir().join(format!("wfc-admin-seats-{}", std::process::id())),
    };
    let app = recharged_wfc_srv::App::new(pool.clone())
        .with_replays(Some(replays()))
        .router(Some(config), None);
    let mut launcher = Browser::new(app.clone());
    let mut all_seats = async || {
        let (status, headers, body) = launcher.get("/api/v1/wfc/live").await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["seats"].clone()
    };
    assert_eq!(
        all_seats().await,
        serde_json::json!({ "taken": 0, "total": null, "stopped": false })
    );
    let limits = serde_json::json!({
        "per_stream": 8, "total": 40, "per_address": 2, "catch_up_kib": 512,
    });

    // An admin sees the page, but can't change a thing.
    let mut admin = Browser::new(app.clone());
    sign_in(&mut admin, &google, "second@example.com").await;
    let (status, _, body) = admin.get("/admin/api/streams").await;
    assert_eq!(status, 200, "{body}");
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    let streams = &data["content"]["streams"];
    // None set: no limit.
    assert_eq!(
        streams["limits"],
        serde_json::json!({
            "per_stream": null, "total": null, "per_address": null, "catch_up_kib": null,
        }),
        "{body}"
    );
    assert_eq!(
        (&streams["set"], &streams["stopped"], &streams["taken"]),
        (
            &serde_json::Value::Null,
            &serde_json::json!(false),
            &serde_json::json!(0)
        )
    );
    assert_eq!(
        streams["now"],
        serde_json::json!({ "spectators": 0, "admins": 0, "downloads": 0 })
    );
    assert_eq!(
        (&streams["watched"], &streams["history"]),
        (&serde_json::json!([]), &serde_json::json!([]))
    );
    assert_eq!(admin.put_json(LIMITS, limits.clone()).await.0, 403);
    assert_eq!(
        admin
            .put_json(STOP, serde_json::json!({ "enabled": true }))
            .await
            .0,
        403
    );

    // An address watches at least one game; a limit is at most 100,000; the
    // catch-up at least 1 KiB a second.
    let mut owner = Browser::new(app);
    sign_in(&mut owner, &google, "owner@example.com").await;
    for wrong in [
        serde_json::json!({ "per_address": 0 }),
        serde_json::json!({ "total": 100_001 }),
        serde_json::json!({ "catch_up_kib": 0 }),
    ] {
        assert_eq!(owner.put_json(LIMITS, wrong).await.0, 400);
    }

    let (status, answer) = owner.put_json(LIMITS, limits.clone()).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer, serde_json::json!({ "ended": 0 }));
    let (_, _, body) = owner.get("/admin/api/streams").await;
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    let streams = &data["content"]["streams"];
    assert_eq!(streams["limits"], limits);
    assert_eq!(streams["set"]["changed_by"], "owner@example.com");
    assert_eq!(
        all_seats().await,
        serde_json::json!({ "taken": 0, "total": 40, "stopped": false })
    );

    // Stopped: the Live page says so.
    let (status, answer) = owner
        .put_json(STOP, serde_json::json!({ "enabled": true }))
        .await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer, serde_json::json!({ "ended": 0 }));
    let (_, _, body) = owner.get("/admin/api/streams").await;
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    let streams = &data["content"]["streams"];
    assert_eq!(streams["stopped"], true);
    assert_eq!(streams["switched"]["changed_by"], "owner@example.com");
    assert_eq!(all_seats().await["stopped"], true);

    // A server that starts again keeps both.
    let restarted = recharged_wfc_srv::App::new(pool).with_replays(Some(replays()));
    let (kept, stopped) = restarted.load_stream_seats().await.unwrap().unwrap();
    assert_eq!(
        (
            kept.per_stream,
            kept.total,
            kept.per_address,
            kept.catch_up_kib,
            stopped
        ),
        (Some(8), Some(40), Some(2), Some(512), true)
    );
}

#[sqlx::test]
async fn only_an_owner_runs_the_maintenance_now_and_the_maintenance_page_shows_it(pool: PgPool) {
    const RUN: &str = "/admin/api/maintenance/run";
    let (config, google) = fake_google().await;
    let app = recharged_wfc_srv::App::new(pool).router(Some(config), None);

    // An admin, not an owner, can't.
    let mut admin = Browser::new(app.clone());
    sign_in(&mut admin, &google, "second@example.com").await;
    assert_eq!(admin.post_json(RUN, None).await.0, 403);

    // It goes on after the answer: running, then what it did.
    let mut owner = Browser::new(app);
    sign_in(&mut owner, &google, "owner@example.com").await;
    let (status, answer) = owner.post_json(RUN, None).await;
    assert_eq!(status, 202, "{answer}");
    let mut waited = 0;
    let run = loop {
        let (_, _, body) = owner.get("/admin/api/maintenance").await;
        let data: serde_json::Value = serde_json::from_str(&body).unwrap();
        let maintenance = &data["content"]["daily"];
        let run = &maintenance["runs"][0];
        if maintenance["running"] == false && !run["finished_at"].is_null() {
            break run.clone();
        }
        waited += 1;
        assert!(waited < 200, "{maintenance}");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    assert_eq!(run["started_by"], "owner@example.com", "{run}");
    let tasks = run["tasks"].as_array().unwrap();
    assert!(tasks.iter().all(|task| task["error"].is_null()), "{run}");
    assert_eq!(tasks.last().unwrap()["task"], "vacuum", "{run}");
}

#[sqlx::test]
async fn only_an_owner_sets_the_texture_pack_launchers_offer(pool: PgPool) {
    const PACK: &str = "/admin/api/settings/texture-pack";
    let (config, google) = fake_google().await;
    let profiles = recharged_wfc_srv::profiles::Config::new(PUBLIC_URL, None, false).unwrap();
    let app = recharged_wfc_srv::App::new(pool).router(Some(config), Some(profiles));
    let mut launcher = Browser::new(app.clone());
    let mut offered = async || {
        let (status, headers, body) = launcher.get("/api/v1/texture-pack").await;
        assert_eq!(status, 200);
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["pack"].clone()
    };
    assert!(offered().await.is_null());
    let pack = serde_json::json!({
        "name": "HD textures",
        "author": "Someone",
        "author_page": "https://www.youtube.com/@someone",
        "link": "https://drive.google.com/file/d/1AbC_dEf-GhIjKl/view?usp=drive_link",
        "file_name": "R4Q.zip",
        "bytes": 576_091_163,
        "sha256": "ab".repeat(32),
    });

    // An admin, not an owner, can't.
    let mut admin = Browser::new(app.clone());
    sign_in(&mut admin, &google, "second@example.com").await;
    assert_eq!(admin.post_json(PACK, Some(pack.clone())).await.0, 403);
    assert_eq!(admin.send_json(Request::delete(PACK), None).await.0, 403);

    let mut owner = Browser::new(app);
    sign_in(&mut owner, &google, "owner@example.com").await;
    let (_, _, body) = owner.get("/admin/api/settings").await;
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(data["content"]["texture_pack"].is_object(), "{body}");
    assert!(
        data["content"]["texture_pack"]["current"].is_null(),
        "{body}"
    );
    assert_eq!(
        owner.send_json(Request::delete(PACK), None).await.0,
        404,
        "none to remove"
    );

    let (status, state) = owner.post_json(PACK, Some(pack.clone())).await;
    assert_eq!(status, 200, "{state}");
    assert_eq!(state["current"]["posted_by"], "owner@example.com");
    let first = offered().await;
    assert_eq!(
        first,
        serde_json::json!({
            "id": state["current"]["id"],
            "name": "HD textures",
            "author": "Someone",
            "author_page": "https://www.youtube.com/@someone",
            "file_name": "R4Q.zip",
            "url": "https://drive.usercontent.google.com/download?id=1AbC_dEf-GhIjKl&export=download&confirm=t",
            "page": "https://drive.google.com/file/d/1AbC_dEf-GhIjKl/view",
            "bytes": 576_091_163,
            "sha256": "ab".repeat(32),
        }),
        "and no owner's address"
    );

    // Refused, and the pack stays.
    let mut unsafe_page = pack.clone();
    unsafe_page["author_page"] = "javascript:alert(1)".into();
    let (status, answer) = owner.post_json(PACK, Some(unsafe_page)).await;
    assert_eq!(status, 400, "{answer}");
    assert_eq!(offered().await, first);
    let mut unsafe_name = pack;
    unsafe_name["file_name"] = "../R4Q.zip".into();
    let (status, answer) = owner.post_json(PACK, Some(unsafe_name)).await;
    assert_eq!(status, 400, "{answer}");
    assert_eq!(offered().await, first);

    let (status, state) = owner.send_json(Request::delete(PACK), None).await;
    assert_eq!(status, 200, "{state}");
    assert!(state["current"].is_null(), "{state}");
    assert!(offered().await.is_null());
}

#[sqlx::test]
async fn only_an_owner_posts_the_launcher_message_and_launchers_show_it_at_once(pool: PgPool) {
    const MESSAGE: &str = "/admin/api/settings/launcher-message";
    let (config, google) = fake_google().await;
    let profiles = recharged_wfc_srv::profiles::Config::new(PUBLIC_URL, None, false).unwrap();
    let app = recharged_wfc_srv::App::new(pool).router(Some(config), Some(profiles));
    let mut launcher = Browser::new(app.clone());
    let mut shown = async || {
        let (status, headers, body) = launcher.get("/api/v1/message").await;
        assert_eq!(status, 200);
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["message"].clone()
    };
    assert!(shown().await.is_null());
    let restart = serde_json::json!({ "markdown": "Restart at **22:00**", "tone": "warning" });

    // An admin, not an owner, can't.
    let mut admin = Browser::new(app.clone());
    sign_in(&mut admin, &google, "second@example.com").await;
    assert_eq!(admin.post_json(MESSAGE, Some(restart.clone())).await.0, 403);
    assert_eq!(admin.send_json(Request::delete(MESSAGE), None).await.0, 403);

    let mut owner = Browser::new(app);
    sign_in(&mut owner, &google, "owner@example.com").await;
    let (_, _, body) = owner.get("/admin/api/settings").await;
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    let state = &data["content"]["launcher_message"];
    assert!(state["current"].is_null(), "{body}");
    assert_eq!(state["max_length"], 2000, "{body}");

    // Never from another site.
    let request = Request::post(MESSAGE)
        .header(header::ORIGIN, "https://elsewhere.example")
        .header(header::CONTENT_TYPE, "application/json");
    let (status, _, _) = owner
        .send_body(request, Body::from(restart.to_string()))
        .await;
    assert_eq!(status, 403);

    let (status, state) = owner.post_json(MESSAGE, Some(restart)).await;
    assert_eq!(status, 200, "{state}");
    let current = &state["current"];
    assert_eq!(current["markdown"], "Restart at **22:00**");
    assert_eq!(current["tone"], "warning");
    assert_eq!(current["posted_by"], "owner@example.com");
    assert!(current["ends_at"].is_null(), "{state}");
    let first = shown().await;
    assert_eq!(first["id"], current["id"]);
    assert_eq!(first["markdown"], "Restart at **22:00**");
    assert!(first.get("posted_by").is_none(), "{first}");

    // Too long, empty or ended: refused, and the message stays.
    let ended = (time::OffsetDateTime::now_utc() - time::Duration::minutes(5))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    for (form, problem) in [
        (
            serde_json::json!({ "markdown": "x".repeat(2001), "tone": "info" }),
            "a message has at most 2000 characters",
        ),
        (
            serde_json::json!({ "markdown": "  ", "tone": "info" }),
            "write a message",
        ),
        (
            serde_json::json!({ "markdown": "Soon", "tone": "info", "ends_at": ended }),
            "\"Show until\" must be in the future",
        ),
    ] {
        let (status, answer) = owner.post_json(MESSAGE, Some(form)).await;
        assert_eq!(status, 400, "{answer}");
        assert_eq!(answer["error"], problem);
    }
    assert_eq!(shown().await["id"], first["id"]);

    // An edit is a new post, with a new id and an end.
    let ends_at = "2099-01-01T21:00:00Z";
    let edit =
        serde_json::json!({ "markdown": "Restart at 23:00", "tone": "info", "ends_at": ends_at });
    let (status, state) = owner.post_json(MESSAGE, Some(edit)).await;
    assert_eq!(status, 200, "{state}");
    let second = shown().await;
    assert_ne!(second["id"], first["id"]);
    assert_eq!(second["id"], state["current"]["id"]);
    assert_eq!(second["tone"], "info");
    assert_eq!(second["ends_at"], ends_at);

    let (status, state) = owner.send_json(Request::delete(MESSAGE), None).await;
    assert_eq!(status, 200, "{state}");
    assert!(state["current"].is_null(), "{state}");
    assert!(shown().await.is_null());
    let (status, answer) = owner.send_json(Request::delete(MESSAGE), None).await;
    assert_eq!(status, 404, "{answer}");
}

#[tokio::test]
async fn an_admin_reads_and_downloads_the_log_files() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("admin-logs");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let day = "2026-10-24T09:00:00.000000Z  INFO gpcm: logged in profile_id=7\n\
               2026-10-24T09:01:00.000000Z  WARN admin: sign-in refused\n";
    std::fs::write(dir.join("recharged-wfc-srv.2026-10-24.log"), day).unwrap();
    std::fs::write(dir.join("secret.txt"), "not a log").unwrap();

    let (mut config, google) = fake_google().await;
    config.log_dir = Some(dir.clone());
    let mut browser =
        Browser::new(recharged_wfc_srv::App::new(lazy_pool()).router(Some(config), None));
    assert_eq!(browser.get("/admin/api/logs").await.0, 401);
    assert_eq!(browser.get("/admin/api/logs/2026-10-24").await.0, 401);

    let params = start_sign_in(&mut browser, "/admin/login").await;
    google.approve(&params, "admin@example.com");
    browser.callback(CODE, &params["state"]).await;

    let (status, _, body) = browser.get("/admin/api/logs?level=warn").await;
    assert_eq!(status, 200);
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    let logs = &data["content"];
    assert_eq!(logs["day"], "2026-10-24", "{body}");
    assert_eq!(logs["files"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(logs["matched"], 1, "{body}");
    assert_eq!(logs["lines"][0]["level"], "WARN", "{body}");
    assert_eq!(logs["lines"][0]["target"], "admin", "{body}");

    let (status, headers, body) = browser.get("/admin/api/logs/2026-10-24").await;
    assert_eq!(status, 200);
    assert_eq!(body, day);
    assert_eq!(
        headers[header::CONTENT_DISPOSITION],
        r#"attachment; filename="recharged-wfc-srv.2026-10-24.log""#
    );
    for uri in [
        "/admin/api/logs/2026-10-23",
        "/admin/api/logs/..%2Fsecret.txt",
        "/admin/api/logs/secret.txt",
    ] {
        assert_eq!(browser.get(uri).await.0, 404, "{uri}");
    }

    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_labelled_server_says_so_on_its_pages() {
    let (config, _) = fake_google().await;
    let mut browser =
        Browser::new(recharged_wfc_srv::App::new(lazy_pool()).router(Some(config), None));
    let (_, _, page) = browser.get("/admin").await;
    assert!(
        page.contains("<title>Sign in · Recharged WFC</title>"),
        "{page}"
    );
    assert!(
        !page.contains("server-label") && !page.contains("{{"),
        "{page}"
    );

    let (mut config, google) = fake_google().await;
    config.label = Some("DEV".into());
    let mut browser =
        Browser::new(recharged_wfc_srv::App::new(lazy_pool()).router(Some(config), None));
    let (status, _, page) = browser.get("/admin").await;
    assert_eq!(status, 200);
    assert!(
        page.contains("<title>DEV · Sign in · Recharged WFC</title>"),
        "{page}"
    );
    assert!(page.contains(r#"id="server-label">DEV</span>"#), "{page}");

    let params = start_sign_in(&mut browser, "/admin/login").await;
    google.approve(&params, "admin@example.com");
    browser.callback(CODE, &params["state"]).await;
    let (status, _, page) = browser.get("/admin").await;
    assert_eq!(status, 200);
    assert!(
        page.contains("<title>DEV · Admin · Recharged WFC</title>"),
        "{page}"
    );
    assert!(page.contains(r#"id="server-label">DEV</span>"#), "{page}");
    assert!(!page.contains("{{"), "{page}");
}

#[tokio::test]
async fn other_google_accounts_are_refused() {
    let (config, google) = fake_google().await;
    let mut browser =
        Browser::new(recharged_wfc_srv::App::new(lazy_pool()).router(Some(config), None));

    let params = start_sign_in(&mut browser, "/admin/login").await;
    google.approve(&params, "someone@example.com");
    let (status, _, page) = browser.callback(CODE, &params["state"]).await;
    assert_eq!(status, 403);
    assert!(page.contains("someone@example.com is not an admin"));
    assert!(!browser.cookies.contains_key("wfc_admin"));
    assert_eq!(browser.get("/admin/api/overview").await.0, 401);
}

#[tokio::test]
async fn a_callback_must_belong_to_a_sign_in_in_this_browser() {
    let (config, google) = fake_google().await;
    let mut browser =
        Browser::new(recharged_wfc_srv::App::new(lazy_pool()).router(Some(config), None));

    // No sign-in cookie.
    let (status, _, page) = browser.callback(CODE, "state").await;
    assert_eq!(status, 400);
    assert!(page.contains("expired"));

    // Another sign-in's state.
    let params = start_sign_in(&mut browser, "/admin/login").await;
    google.approve(&params, "admin@example.com");
    let (status, _, page) = browser.callback(CODE, "another-state").await;
    assert_eq!(status, 400);
    assert!(page.contains("did not start in this browser"));

    // Cancelled on Google's page.
    start_sign_in(&mut browser, "/admin/login").await;
    let (status, _, page) = browser.get("/admin/callback?error=access_denied").await;
    assert_eq!(status, 400);
    assert!(page.contains("cancelled"));

    assert!(!browser.cookies.contains_key("wfc_admin"));
}

#[tokio::test]
async fn sign_in_returns_to_the_page_it_began_on() {
    let (config, google) = fake_google().await;
    let mut browser =
        Browser::new(recharged_wfc_srv::App::new(lazy_pool()).router(Some(config), None));

    let (status, _, page) = browser.get("/admin/database").await;
    assert_eq!(status, 200);
    assert!(page.contains(r#"href="http://127.0.0.1:8080/admin/login?next=/admin/database""#));

    let (_, _, page) = browser.get("/admin/matches/12").await;
    assert!(page.contains(r#"href="http://127.0.0.1:8080/admin/login?next=/admin/matches/12""#));

    for (login, page) in [
        ("/admin/login?next=/admin/database", "/admin/database"),
        ("/admin/login?next=/admin/matches/12", "/admin/matches/12"),
        ("/admin/login?next=/admin/matches/../logs", "/admin"),
        ("/admin/login?next=https://elsewhere.example", "/admin"),
    ] {
        let params = start_sign_in(&mut browser, login).await;
        google.approve(&params, "admin@example.com");
        let (status, headers, _) = browser.callback(CODE, &params["state"]).await;
        assert_eq!(status, 303, "{login}");
        assert_eq!(headers[header::LOCATION], page, "{login}");
    }
}

#[tokio::test]
async fn admin_pages_are_locked_down() {
    let (config, _) = fake_google().await;
    let mut browser =
        Browser::new(recharged_wfc_srv::App::new(lazy_pool()).router(Some(config), None));

    for uri in ["/admin", "/admin/admin.js", "/admin/api/database"] {
        let (_, headers, _) = browser.get(uri).await;
        assert_eq!(headers[header::CACHE_CONTROL], "no-store", "{uri}");
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY", "{uri}");
        let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(policy.contains("script-src 'self'"), "{uri}");
    }

    let (status, _, _) = browser
        .send(Request::post("/admin/logout").header(header::ORIGIN, "https://elsewhere.example"))
        .await;
    assert_eq!(status, 403);
}

#[sqlx::test]
async fn an_admin_schedules_a_tournament(pool: PgPool) {
    let rule_set: i64 =
        sqlx::query_scalar("SELECT rule_set_id FROM rule_sets WHERE name = 'Competitive'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let (config, google) = fake_google().await;
    let mut admin = Browser::new(recharged_wfc_srv::App::new(pool).router(Some(config), None));
    sign_in(&mut admin, &google, "second@example.com").await;
    let tournament = |closes: i64, starts: i64| {
        Some(serde_json::json!({
            "name": "Cup", "format": "double", "rule_set": rule_set,
            "best_of": 3, "semifinals_best_of": 3, "finals_best_of": 5,
            "registration_ends_at": closes, "starts_at": starts,
        }))
    };
    // Entries close before the games begin, not after.
    let (status, answer) = admin
        .post_json(
            "/admin/api/tournaments",
            tournament(1_900_000_000, 1_800_000_000),
        )
        .await;
    assert_eq!(status, 400, "{answer}");
    let (status, answer) = admin
        .post_json(
            "/admin/api/tournaments",
            tournament(1_800_000_000, 1_800_003_600),
        )
        .await;
    assert_eq!(status, 201, "{answer}");
    let id = answer["id"].as_i64().unwrap();
    // A draft: on the Drafts tab, not the Live one.
    let (_, _, body) = admin.get("/admin/api/tournaments").await;
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        data["content"]["tournaments"],
        serde_json::json!([]),
        "{body}"
    );
    assert_eq!(data["content"]["counts"]["drafts"], 1, "{body}");
    let (_, _, body) = admin.get("/admin/api/tournaments?tab=drafts").await;
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    let made = &data["content"]["tournaments"][0];
    assert_eq!(made["registration_ends_at"], 1_800_000_000_i64, "{body}");
    assert_eq!(made["starts_at"], 1_800_003_600_i64, "{body}");
    assert!(made["hidden_at"].is_i64(), "{body}");

    // Its settings change; no rule set keeps its rules.
    let mut changed = tournament(1_800_000_000, 1_800_003_600).unwrap();
    changed["name"] = "Winter Cup".into();
    changed["rule_set"] = serde_json::Value::Null;
    let settings = format!("/admin/api/tournaments/{id}/settings");
    let (status, answer) = admin.post_json(&settings, Some(changed)).await;
    assert_eq!(status, 204, "{answer}");

    // Published, it is live; the game shows it, so it isn't archived.
    let hide = format!("/admin/api/tournaments/{id}/hide");
    let (status, _) = admin
        .post_json(&hide, Some(serde_json::json!({ "hidden": false })))
        .await;
    assert_eq!(status, 204);
    let (_, _, body) = admin.get("/admin/api/tournaments?tab=live").await;
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        data["content"]["tournaments"][0]["name"], "Winter Cup",
        "{body}"
    );
    assert_eq!(
        data["content"]["tournaments"][0]["rule_set"], "Competitive",
        "{body}"
    );
    let archive = format!("/admin/api/tournaments/{id}/archive");
    let (status, answer) = admin
        .post_json(&archive, Some(serde_json::json!({ "archived": true })))
        .await;
    assert_eq!(status, 409, "{answer}");
}

#[sqlx::test]
async fn an_admin_runs_a_ranked_rush_on_the_events_page(pool: PgPool) {
    let (config, google) = fake_google().await;
    let mut admin = Browser::new(recharged_wfc_srv::App::new(pool).router(Some(config), None));
    sign_in(&mut admin, &google, "second@example.com").await;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let rush = |name: &str, starts: i64, ends: i64| {
        Some(serde_json::json!({ "name": name, "starts_at": starts, "ends_at": ends }))
    };

    let (status, answer) = admin
        .post_json(
            "/admin/api/rushes",
            rush("Weekend Rush", now + 3600, now + 7200),
        )
        .await;
    assert_eq!(status, 201, "{answer}");
    let id = answer["id"].as_i64().unwrap();
    // Another over the same hours is refused; one ending before it starts too.
    let (status, answer) = admin
        .post_json("/admin/api/rushes", rush("Other", now + 5400, now + 9000))
        .await;
    assert_eq!(status, 409, "{answer}");
    assert_eq!(answer["error"], "it would overlap Weekend Rush");
    let (status, _) = admin
        .post_json(
            "/admin/api/rushes",
            rush("Backwards", now + 9000, now + 8000),
        )
        .await;
    assert_eq!(status, 400);

    // On the Live tab, beside the tournaments, without standings yet.
    let (_, _, body) = admin.get("/admin/api/events").await;
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    let shown = &data["content"]["rushes"][0];
    assert_eq!(shown["name"], "Weekend Rush", "{body}");
    assert_eq!(shown["stage"], "scheduled", "{body}");
    assert_eq!(shown["standings"], serde_json::json!([]), "{body}");
    assert_eq!(data["content"]["rush_counts"]["live"], 1, "{body}");
    assert_eq!(
        data["content"]["tournaments"],
        serde_json::json!([]),
        "{body}"
    );

    // Called off, it ends; then it goes.
    let (status, _) = admin
        .post_json(&format!("/admin/api/rushes/{id}/cancel"), None)
        .await;
    assert_eq!(status, 204);
    let (_, _, body) = admin.get("/admin/api/events?tab=ended").await;
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(data["content"]["rushes"][0]["stage"], "cancelled", "{body}");
    let (status, _) = admin
        .post_json(&format!("/admin/api/rushes/{id}/delete"), None)
        .await;
    assert_eq!(status, 204);
    let (status, _) = admin
        .post_json(&format!("/admin/api/rushes/{id}/cancel"), None)
        .await;
    assert_eq!(status, 404);

    // The old page's address leads to Events.
    let (status, headers, _) = admin.get("/admin/tournaments").await;
    assert_eq!(status, 308);
    assert_eq!(headers[header::LOCATION], "/admin/events");
}

#[sqlx::test]
async fn a_ranked_rush_keeps_its_rules_until_it_is_settled(pool: PgPool) {
    let (rule_set, rules): (i64, String) =
        sqlx::query_as("SELECT rule_set_id, rules FROM rule_sets WHERE name = 'Competitive'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let rules = |goals: i64| {
        let mut rules: serde_json::Value = serde_json::from_str(&rules).unwrap();
        rules["goals"] = goals.into();
        rules
    };
    let (config, google) = fake_google().await;
    let mut admin =
        Browser::new(recharged_wfc_srv::App::new(pool.clone()).router(Some(config), None));
    sign_in(&mut admin, &google, "second@example.com").await;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let (status, answer) = admin
        .post_json(
            "/admin/api/rushes",
            Some(
                serde_json::json!({ "name": "Weekend Rush", "starts_at": now + 3600,
                                     "ends_at": now + 7200, "rule_set_id": rule_set }),
            ),
        )
        .await;
    assert_eq!(status, 201, "{answer}");
    let rush = answer["id"].as_i64().unwrap();
    let (_, _, body) = admin.get("/admin/api/events").await;
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        data["content"]["rushes"][0]["rule_set"], "Competitive",
        "{body}"
    );

    // Nobody deletes them; before its start they may change.
    let set = format!("/admin/api/rules/{rule_set}");
    let (status, answer) = admin.send_json(Request::delete(&set), None).await;
    assert_eq!(status, 409, "{answer}");
    let save = |name: &str, goals| serde_json::json!({ "name": name, "rules": rules(goals) });
    let (status, answer) = admin.put_json(&set, save("Competitive", 9)).await;
    assert_eq!(status, 200, "{answer}");

    // Once it began, they stay: a new name is all.
    sqlx::query("UPDATE ranked_rushes SET starts_at = now() - interval '1 minute'")
        .execute(&pool)
        .await
        .unwrap();
    let (status, answer) = admin.put_json(&set, save("Competitive", 8)).await;
    assert_eq!(status, 409, "{answer}");
    assert!(
        answer["error"]
            .as_str()
            .unwrap()
            .starts_with("Weekend Rush plays RANKED"),
        "{answer}"
    );
    let (status, answer) = admin.put_json(&set, save("Rush rules", 9)).await;
    assert_eq!(status, 200, "{answer}");

    // Called off, it plays by nothing.
    let (status, _) = admin
        .post_json(&format!("/admin/api/rushes/{rush}/cancel"), None)
        .await;
    assert_eq!(status, 204);
    let (status, _) = admin.send_json(Request::delete(&set), None).await;
    assert_eq!(status, 204);
}

#[sqlx::test]
async fn a_diagnostics_token_reads_the_pages_but_changes_nothing(pool: PgPool) {
    const TOKEN: &str = "diagnostics-0123456789abcdefghijklmnop";
    let (mut config, _google) = fake_google().await;
    config.diagnostics_token = Some(TOKEN.into());
    let set: i64 = sqlx::query_scalar(
        "WITH players AS (
             INSERT INTO players (display_name) VALUES ('Mario'), ('Bowser') RETURNING player_id)
         INSERT INTO matches (kind, state, home, away, rule_set, rules, rules_hash)
         SELECT 'test', 'accepted', min(player_id), max(player_id), 'Competitive', '{}', 'h'
         FROM players
         RETURNING match_id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut browser =
        Browser::new(recharged_wfc_srv::App::new(pool.clone()).router(Some(config), None));
    let bearer = |uri: &str, token: &str| {
        Request::get(uri).header(header::AUTHORIZATION, format!("Bearer {token}"))
    };

    // Without a sign-in, and with another token: nothing.
    let timeline = format!("/admin/api/sets/{set}");
    assert_eq!(browser.get(&timeline).await.0, 401);
    let other = "diagnostics-0123456789abcdefghijklmnoq";
    assert_eq!(browser.send(bearer(&timeline, other)).await.0, 401);

    // With it: the pages' data, read as the diagnostics token.
    for uri in [
        "/admin/api/overview",
        "/admin/api/matchmaking",
        "/admin/api/competitive",
        "/admin/api/tournaments",
        "/admin/api/events",
        "/admin/api/logs",
        "/admin/api/stats",
        timeline.as_str(),
    ] {
        let (status, _, body) = browser.send(bearer(uri, TOKEN)).await;
        assert_eq!(status, 200, "{uri}");
        let data: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(data["viewer"]["email"], "diagnostics", "{uri}");
        assert!(data["error"].is_null(), "{body}");
    }
    let (_, _, body) = browser.send(bearer(&timeline, TOKEN)).await;
    let content = serde_json::from_str::<serde_json::Value>(&body).unwrap()["content"].clone();
    assert_eq!(content["set"]["id"], set, "{body}");
    assert_eq!(content["set"]["state"], "accepted", "{body}");
    assert_eq!(content["sides"][0]["name"], "Mario", "{body}");
    assert_eq!(content["sides"][1]["name"], "Bowser", "{body}");
    assert_eq!(content["pairing"]["pairing"], "waiting", "{body}");
    assert!(content["set"]["forfeited_by"].is_null(), "{body}");
    // Mario gives the set up: the set and the Competitive page say so.
    sqlx::query(
        "UPDATE matches SET state = 'finished', winner = away, forfeited_by = home,
                            forfeited_at = now()
         WHERE match_id = $1",
    )
    .bind(set)
    .execute(&pool)
    .await
    .unwrap();
    let (_, _, body) = browser.send(bearer(&timeline, TOKEN)).await;
    let content = serde_json::from_str::<serde_json::Value>(&body).unwrap()["content"].clone();
    assert_eq!(
        content["set"]["forfeited_by"], content["sides"][0]["player_id"],
        "{body}"
    );
    let (_, _, body) = browser.send(bearer("/admin/api/competitive", TOKEN)).await;
    let content = serde_json::from_str::<serde_json::Value>(&body).unwrap()["content"].clone();
    let listed = &content["matches"][0];
    assert_eq!(
        (&listed["winner"], &listed["forfeited_by"]),
        (&serde_json::json!("Bowser"), &serde_json::json!("Mario")),
        "{body}"
    );
    let (_, _, body) = browser.send(bearer("/admin/api/sets/999999", TOKEN)).await;
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(data["content"].is_null(), "{body}");

    // The owners' pages and every change stay a signed-in admin's.
    for uri in [
        "/admin/api/settings",
        "/admin/api/maintenance",
        "/admin/api/keys",
    ] {
        assert_eq!(browser.send(bearer(uri, TOKEN)).await.0, 401, "{uri}");
    }
    for (method, uri) in [
        ("POST", "/admin/api/players/merge"),
        ("POST", "/admin/api/players/delete"),
        ("POST", "/admin/api/maintenance/wipe-leaderboards"),
        ("POST", "/admin/api/maintenance/run"),
        ("PUT", "/admin/api/settings/test-sign-in"),
        ("PUT", "/admin/api/settings/ranked-by-skill"),
        ("PUT", "/admin/api/settings/mariostrikers-reports"),
        ("POST", "/admin/api/settings/launcher-message"),
        ("DELETE", "/admin/api/settings/launcher-message"),
        ("POST", "/admin/api/settings/texture-pack"),
        ("DELETE", "/admin/api/settings/texture-pack"),
        ("PUT", "/admin/api/streams/stop"),
        ("PUT", "/admin/api/streams/limits"),
        ("POST", "/admin/api/keys"),
        ("POST", "/admin/api/keys/1/revoke"),
        ("POST", "/admin/api/rules"),
        ("POST", "/admin/api/tournaments"),
        ("POST", "/admin/api/tournaments/1/start"),
        ("POST", "/admin/api/rushes"),
        ("POST", "/admin/api/rushes/1/cancel"),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .header(header::ORIGIN, PUBLIC_URL)
            .header(header::CONTENT_TYPE, "application/json");
        let (status, _, _) = browser.send_body(request, Body::from("{}")).await;
        assert!(!status.is_success(), "{method} {uri}: {status}");
    }
}

#[sqlx::test]
async fn a_kept_replay_is_listed_downloaded_and_watched_from_its_match(pool: PgPool) {
    const TOKEN: &str = "diagnostics-0123456789abcdefghijklmnop";
    let (mut config, _google) = fake_google().await;
    config.diagnostics_token = Some(TOKEN.into());
    let match_id: i64 = sqlx::query_scalar(
        "INSERT INTO online_matches (release, mode, best_of, home_mii, away_mii, home_captain, away_captain)
         VALUES ('R4QP', 'ranked', 3, 'Anosch', 'Sam', 'mario', 'bowser') RETURNING match_id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let dir = std::env::temp_dir().join(format!(
        "wfc-admin-replays-{}-{match_id}",
        std::process::id()
    ));
    let file = format!("2026/11/{match_id}-2.msc");
    std::fs::create_dir_all(dir.join("2026/11")).unwrap();
    let replay = b"MSCRPLY\x1a\x01\x00the game's replay".to_vec();
    std::fs::write(dir.join(&file), &replay).unwrap();
    sqlx::query(
        "INSERT INTO replays (match_id, game, side, file, bytes, steps, received_at)
         VALUES ($1, 2, 'away', $2, $3, 9150, now())",
    )
    .bind(match_id)
    .bind(&file)
    .bind(replay.len() as i32)
    .execute(&pool)
    .await
    .unwrap();
    let replays = recharged_wfc_srv::replays::Config {
        games: recharged_wfc_srv::replays::Games::All,
        dir: dir.clone(),
    };
    let mut browser = Browser::new(
        recharged_wfc_srv::App::new(pool.clone())
            .with_replays(Some(replays))
            .router(Some(config), None),
    );
    let bearer =
        |uri: &str| Request::get(uri).header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));

    // The match lists the game; its file comes as it was sent.
    let (status, _, body) = browser
        .send(bearer(&format!("/admin/api/matches/{match_id}")))
        .await;
    assert_eq!(status, 200);
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(data["content"]["replays"][0]["game"], 2, "{body}");
    assert_eq!(data["content"]["replays"][0]["steps"], 9150, "{body}");
    let (status, headers, body) = browser
        .send(bearer(&format!("/admin/api/matches/{match_id}/replays/2")))
        .await;
    assert_eq!(status, 200);
    assert_eq!(body.as_bytes(), replay.as_slice());
    assert!(
        headers[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .contains(&format!("match-{match_id}-game-2.msc"))
    );
    for uri in [
        format!("/admin/api/matches/{match_id}/replays/1"),
        format!("/admin/api/matches/{match_id}/watch?as=link&game=1"),
    ] {
        assert_eq!(browser.send(bearer(&uri)).await.0, 404, "{uri}");
    }
    assert_eq!(
        browser
            .get(&format!("/admin/api/matches/{match_id}/replays/2"))
            .await
            .0,
        401
    );

    // Replay: a link that names the game, or the same ticket as a file.
    let (status, _, body) = browser
        .send(bearer(&format!(
            "/admin/api/matches/{match_id}/watch?as=link&game=2"
        )))
        .await;
    assert_eq!(status, 200);
    let link: serde_json::Value = serde_json::from_str(&body).unwrap();
    let url = link["url"].as_str().unwrap();
    assert!(
        url.starts_with(&format!("recharged://replay/{match_id}?game=2&ticket="))
            && url.ends_with("&release=R4QP"),
        "{url}"
    );
    let (status, _, body) = browser
        .send(bearer(&format!(
            "/admin/api/matches/{match_id}/watch?game=2"
        )))
        .await;
    assert_eq!(status, 200);
    let size = usize::from(u16::from_le_bytes([
        body.as_bytes()[10],
        body.as_bytes()[11],
    ]));
    let header: serde_json::Value =
        serde_json::from_slice(&body.as_bytes()[12..12 + size]).unwrap();
    assert_eq!(
        (header["match"].as_i64(), header["game"].as_i64()),
        (Some(match_id), Some(2))
    );
    // A finished match without a game given streams nothing.
    assert_eq!(
        browser
            .send(bearer(&format!("/admin/api/matches/{match_id}/watch")))
            .await
            .0,
        404
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[sqlx::test]
async fn a_tournament_set_with_both_players_is_watched_before_its_first_game(pool: PgPool) {
    const TOKEN: &str = "diagnostics-0123456789abcdefghijklmnop";
    let (mut config, _google) = fake_google().await;
    config.diagnostics_token = Some(TOKEN.into());
    let players: Vec<i64> = sqlx::query_scalar(
        "INSERT INTO players (display_name) VALUES ('nana_6161'), ('BKXO') RETURNING player_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let tournament: i64 = sqlx::query_scalar(
        "INSERT INTO tournaments (name, format, state, rule_set, rules, best_of,
                                  semifinals_best_of, finals_best_of, started_at)
         SELECT 'Cup', 'single', 'running', name, rules, 3, 3, 3, now()
         FROM rule_sets WHERE name = 'Competitive'
         RETURNING tournament_id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    // The final waits for its players; the semifinal has them.
    let sets: Vec<i64> = sqlx::query_scalar(
        "INSERT INTO tournament_sets (tournament_id, index, side, round, position, games, state,
                                      home, away, players_at)
         VALUES ($1, 0, 'winners', 1, 0, 3, 'ready', $2, $3, now()),
                ($1, 1, 'winners', 2, 0, 5, 'pending', NULL, NULL, NULL)
         RETURNING tournament_set_id",
    )
    .bind(tournament)
    .bind(players[0])
    .bind(players[1])
    .fetch_all(&pool)
    .await
    .unwrap();
    let dir = std::env::temp_dir().join(format!("wfc-admin-sets-{}", std::process::id()));
    let replays = recharged_wfc_srv::replays::Config {
        games: recharged_wfc_srv::replays::Games::All,
        dir: dir.clone(),
    };
    let mut browser = Browser::new(
        recharged_wfc_srv::App::new(pool.clone())
            .with_replays(Some(replays))
            .router(Some(config), None),
    );
    let bearer =
        |uri: &str| Request::get(uri).header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));

    // The page offers Watch on the set with both players only.
    let (status, _, body) = browser.send(bearer("/admin/api/tournaments")).await;
    assert_eq!(status, 200);
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    let shown = &data["content"]["tournaments"][0]["sets"];
    assert_eq!(
        (&shown[0]["watchable"], &shown[1]["watchable"]),
        (&serde_json::json!(true), &serde_json::json!(false)),
        "{body}"
    );
    assert_eq!(shown[0]["online"], serde_json::json!([]));

    // Watch: a link that names the set; Watch (file): the same ticket.
    let base = format!("/admin/api/tournaments/{tournament}/sets");
    let (status, _, body) = browser
        .send(bearer(&format!("{base}/{}/watch?as=link", sets[0])))
        .await;
    assert_eq!(status, 200, "{body}");
    let link: serde_json::Value = serde_json::from_str(&body).unwrap();
    let url = link["url"].as_str().unwrap();
    assert!(
        url.starts_with(&format!("recharged://watch-set/{}?ticket=", sets[0]))
            && url.ends_with("&release=R4QE"),
        "{url}"
    );
    let (status, headers, body) = browser
        .send(bearer(&format!("{base}/{}/watch", sets[0])))
        .await;
    assert_eq!(status, 200);
    assert!(
        headers[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .contains(&format!("watch-set-{}.msc", sets[0]))
    );
    let size = usize::from(u16::from_le_bytes([
        body.as_bytes()[10],
        body.as_bytes()[11],
    ]));
    let header: serde_json::Value =
        serde_json::from_slice(&body.as_bytes()[12..12 + size]).unwrap();
    assert_eq!(header["set"].as_i64(), Some(sets[0]));

    // Not a set without its players, nor one of another tournament, nor
    // without signing in.
    for uri in [
        format!("{base}/{}/watch?as=link", sets[1]),
        format!(
            "/admin/api/tournaments/{}/sets/{}/watch?as=link",
            tournament + 1,
            sets[0]
        ),
    ] {
        assert_eq!(browser.send(bearer(&uri)).await.0, 404, "{uri}");
    }
    assert_eq!(
        browser
            .get(&format!("{base}/{}/watch?as=link", sets[0]))
            .await
            .0,
        401
    );

    // Finished: no Watch until its recording has a game the server keeps the
    // replay of; then Watch plays it again.
    sqlx::query("UPDATE tournament_sets SET state = 'finished', updated_at = now() WHERE tournament_set_id = $1")
        .bind(sets[0])
        .execute(&pool)
        .await
        .unwrap();
    let link = format!("{base}/{}/watch?as=link", sets[0]);
    assert_eq!(browser.send(bearer(&link)).await.0, 404);
    let played: i64 = sqlx::query_scalar(
        "INSERT INTO online_matches (release, mode, best_of, state, home_mii, away_mii,
                                     home_captain, away_captain)
         VALUES ('R4QP', 'friends', 1, 'finished', 'BKXO', 'nana', 'diddy_kong', 'waluigi')
         RETURNING match_id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO replays (match_id, game, side, file) VALUES ($1, 1, 'home', '2026/12/game.msc');
         ",
    )
    .bind(played)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO tournament_set_games
             (tournament_set_id, number, match_id, game, flipped, home_goals, away_goals, winner, forfeit)
         VALUES ($1, 1, $2, 1, true, 9, 10, 'away', false)",
    )
    .bind(sets[0])
    .bind(played)
    .execute(&pool)
    .await
    .unwrap();
    let (status, _, body) = browser.send(bearer("/admin/api/tournaments")).await;
    assert_eq!(status, 200);
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    let shown = &data["content"]["tournaments"][0]["sets"][0];
    assert_eq!(
        (&shown["watchable"], &shown["recorded"]),
        (&serde_json::json!(false), &serde_json::json!(1)),
        "{body}"
    );
    let (status, _, body) = browser.send(bearer(&link)).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn admin_is_not_served_without_its_configuration() {
    let mut browser = Browser::new(recharged_wfc_srv::App::new(lazy_pool()).router(None, None));
    for uri in ["/admin", "/admin/login", "/admin/api/overview"] {
        assert_eq!(browser.get(uri).await.0, 404, "{uri}");
    }
}

/// Signs `email` in, through [`FakeGoogle`].
async fn sign_in(browser: &mut Browser, google: &FakeGoogle, email: &str) {
    let params = start_sign_in(browser, "/admin/login").await;
    google.approve(&params, email);
    let (status, _, _) = browser.callback(CODE, &params["state"]).await;
    assert_eq!(status, 303, "{email}");
}

/// Follows `login`, a `/admin/login` URI, to Google. Returns the query it
/// sends there.
async fn start_sign_in(browser: &mut Browser, login: &str) -> HashMap<String, String> {
    let (status, headers, _) = browser.get(login).await;
    assert_eq!(status, 303);
    assert!(browser.cookies.contains_key("wfc_admin_login"));
    let location = Url::parse(headers[header::LOCATION].to_str().unwrap()).unwrap();
    assert_eq!(
        location.as_str().split('?').next(),
        Some("https://accounts.example.com/authorize")
    );
    let params: HashMap<String, String> = location.query_pairs().into_owned().collect();
    assert_eq!(params["client_id"], CLIENT_ID);
    assert_eq!(
        params["redirect_uri"],
        format!("{PUBLIC_URL}/admin/callback")
    );
    assert_eq!(params["code_challenge_method"], "S256");
    params
}

/// Sends requests to the router like a browser: keeps the cookies it gets.
struct Browser {
    app: Router,
    cookies: HashMap<String, String>,
}

impl Browser {
    fn new(app: Router) -> Self {
        Self {
            app,
            cookies: HashMap::new(),
        }
    }

    async fn get(&mut self, uri: &str) -> (StatusCode, HeaderMap, String) {
        self.send(Request::get(uri)).await
    }

    async fn callback(&mut self, code: &str, state: &str) -> (StatusCode, HeaderMap, String) {
        self.get(&format!("/admin/callback?code={code}&state={state}"))
            .await
    }

    /// A change from this server's own pages: `json`, or no body. Returns
    /// the JSON answer, or `null`.
    async fn post_json(
        &mut self,
        uri: &str,
        json: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        self.send_json(Request::post(uri), json).await
    }

    async fn put_json(
        &mut self,
        uri: &str,
        json: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        self.send_json(Request::put(uri), Some(json)).await
    }

    async fn send_json(
        &mut self,
        request: request::Builder,
        json: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        let request = request
            .header(header::ORIGIN, PUBLIC_URL)
            .header(header::CONTENT_TYPE, "application/json");
        let body = json.map_or_else(Body::empty, |json| Body::from(json.to_string()));
        let (status, _, answer) = self.send_body(request, body).await;
        (status, serde_json::from_str(&answer).unwrap_or_default())
    }

    async fn send(&mut self, request: request::Builder) -> (StatusCode, HeaderMap, String) {
        self.send_body(request, Body::empty()).await
    }

    async fn send_body(
        &mut self,
        mut request: request::Builder,
        body: Body,
    ) -> (StatusCode, HeaderMap, String) {
        if !self.cookies.is_empty() {
            let cookies: Vec<String> = self
                .cookies
                .iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect();
            request = request.header(header::COOKIE, cookies.join("; "));
        }
        let response = self
            .app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        for cookie in response.headers().get_all(header::SET_COOKIE) {
            let cookie = cookie.to_str().unwrap();
            let (pair, attributes) = cookie.split_once(';').unwrap_or((cookie, ""));
            let (name, value) = pair.split_once('=').unwrap();
            if attributes.contains("Max-Age=0") {
                self.cookies.remove(name);
            } else {
                self.cookies.insert(name.to_owned(), value.to_owned());
            }
        }
        let (parts, body) = response.into_parts();
        let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
        (
            parts.status,
            parts.headers,
            String::from_utf8(body.to_vec()).unwrap(),
        )
    }
}

/// Google's token endpoint, on a local port. It exchanges [`CODE`] once
/// for each [`FakeGoogle::approve`].
#[derive(Clone, Default)]
struct FakeGoogle {
    grant: Arc<Mutex<Option<Grant>>>,
}

struct Grant {
    challenge: String,
    nonce: String,
    email: String,
}

impl FakeGoogle {
    /// As if `email` signed in on Google's page, which got `params`.
    fn approve(&self, params: &HashMap<String, String>, email: &str) {
        *self.grant.lock().unwrap() = Some(Grant {
            challenge: params["code_challenge"].clone(),
            nonce: params["nonce"].clone(),
            email: email.to_owned(),
        });
    }
}

/// An admin configuration that signs in with a new [`FakeGoogle`].
async fn fake_google() -> (Config, FakeGoogle) {
    let google = FakeGoogle::default();
    let app = Router::new()
        .route("/token", post(token))
        .with_state(google.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mut config = Config::new(
        PUBLIC_URL,
        CLIENT_ID,
        CLIENT_SECRET,
        "admin@example.com, second@example.com",
    )
    .unwrap();
    config.owners = vec!["owner@example.com".into()];
    config.google.authorize = Url::parse("https://accounts.example.com/authorize").unwrap();
    config.google.token = Url::parse(&format!("http://{address}/token")).unwrap();
    (config, google)
}

async fn token(
    State(google): State<FakeGoogle>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let field = |name: &str| form.get(name).map(String::as_str).unwrap_or_default();
    let grant = google
        .grant
        .lock()
        .unwrap()
        .take()
        .ok_or(StatusCode::BAD_REQUEST)?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(field("code_verifier")).as_slice());
    if field("grant_type") != "authorization_code"
        || field("code") != CODE
        || field("client_id") != CLIENT_ID
        || field("client_secret") != CLIENT_SECRET
        || field("redirect_uri") != format!("{PUBLIC_URL}/admin/callback")
        || challenge != grant.challenge
    {
        return Err(StatusCode::BAD_REQUEST);
    }

    let encode = |value: serde_json::Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let claims = serde_json::json!({
        "iss": "https://accounts.google.com",
        "aud": CLIENT_ID,
        "sub": "1234567890",
        "exp": time::OffsetDateTime::now_utc().unix_timestamp() + 3600,
        "nonce": grant.nonce,
        "email": grant.email,
        "email_verified": true,
        "name": "Test Admin",
    });
    Ok(Json(serde_json::json!({
        "access_token": "access-token",
        "expires_in": 3600,
        "token_type": "Bearer",
        "id_token": format!(
            "{}.{}.signature",
            encode(serde_json::json!({"alg": "RS256"})),
            encode(claims)
        ),
    })))
}

/// A pool that connects on its first query: these requests never make one.
fn lazy_pool() -> PgPool {
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

    PgPoolOptions::new().connect_lazy_with(PgConnectOptions::new())
}
