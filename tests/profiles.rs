//! Recharged profiles (docs/profiles.md): the launcher's sign-in through the
//! browser against a fake Discord, test sign-in, and sessions.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use axum::{
    Form, Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Request, StatusCode, header},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use recharged_wfc_srv::profiles::{Config, DiscordClient, DiscordEndpoints};
use reqwest::Url;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tower::ServiceExt;

const PUBLIC_URL: &str = "http://127.0.0.1:8080";
const CLIENT_ID: &str = "1561321462327943259";
const CLIENT_SECRET: &str = "client-secret";
const CODE: &str = "the-code";
const ACCESS_TOKEN: &str = "access-token";
const SDK_CODE: &str = "sdk-code";
const SDK_VERIFIER: &str = "sdk-verifier";
const SDK_REDIRECT: &str = "http://127.0.0.1:52411/callback";
const SDK_REFRESH: &str = "sdk-refresh-token";

#[sqlx::test]
async fn the_launcher_signs_in_with_discord(pool: PgPool) {
    let (config, discord) = fake_discord(false).await;
    let app = recharged_wfc_srv::App::new(pool).router(None, Some(config));

    let (status, _, body) = send(&app, Request::post("/api/v1/sign-in"), None).await;
    assert_eq!(status, 200);
    let sign_in: Value = serde_json::from_str(&body).unwrap();
    let id = sign_in["id"].as_str().unwrap();
    let code = sign_in["code"].as_str().unwrap();
    assert_eq!(
        sign_in["url"].as_str().unwrap(),
        format!("{PUBLIC_URL}/sign-in?id={id}")
    );
    assert_eq!(code.len(), 9);
    assert_eq!(
        poll(&app, id).await,
        (StatusCode::OK, json!({"status": "waiting"}))
    );

    // The page the launcher opens shows its code and goes on to Discord.
    let (status, headers, page) = get_page(&app, &format!("/sign-in?id={id}")).await;
    assert_eq!(status, 200);
    assert!(page.contains(code), "{page}");
    assert!(
        page.contains(&format!(r#"href="/sign-in/discord?id={id}""#)),
        "{page}"
    );
    assert!(!page.contains("Sign in as test player"));
    let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(policy.contains("frame-ancestors 'none'"));

    let params = to_discord(&app, id).await;
    discord.approve(&params, "80351110224678912", "nelly", Some("Nelly"));
    let (status, _, page) = get_page(
        &app,
        &format!(
            "/sign-in/discord/callback?code={CODE}&state={}",
            params["state"]
        ),
    )
    .await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("Signed in as <b>Nelly</b>"), "{page}");

    // The session, once.
    let (status, signed_in) = poll(&app, id).await;
    assert_eq!(status, 200);
    assert_eq!(signed_in["status"], "signed_in");
    assert_eq!(signed_in["player"]["name"], "Nelly");
    assert_eq!(signed_in["player"]["discord"], "nelly");
    assert_eq!(signed_in["player"]["test"], false);
    assert_eq!(signed_in["player"]["account"], "discord");
    assert_eq!(signed_in["player"]["friend_code"], Value::Null);
    // The sign-in made the player: the launcher shows "finish your profile".
    assert_eq!(signed_in["created"], true);
    // The Discord SDK's tokens of the same sign-in, for the launcher's
    // Discord friends: no second authorization.
    assert_eq!(
        signed_in["discord"],
        json!({
            "access_token": ACCESS_TOKEN,
            "refresh_token": "refresh-token",
            "expires_in": 604800,
            "scope": "identify openid sdk.social_layer_presence",
        })
    );
    assert_eq!(poll(&app, id).await.0, 404);

    let token = signed_in["token"].as_str().unwrap();
    let (status, _, body) = send(&app, Request::get("/api/v1/me"), Some(token)).await;
    assert_eq!(status, 200);
    let mut me: Value = serde_json::from_str(&body).unwrap();
    // With the WFC profiles proven the player's (none yet) and the Discord
    // account id, which the launcher makes the player's Mii from.
    assert_eq!(me["wfc"], json!([]));
    assert_eq!(me["discord_id"], "80351110224678912");
    // Not available for random games until the player says so.
    assert_eq!(me["available"], false);
    // A flag from where they connect (no country database here).
    assert_eq!(me["country_detected"], Value::Null);
    assert_eq!(me["country_choice"], "auto");
    for extra in [
        "wfc",
        "discord_id",
        "available",
        "country_detected",
        "country_choice",
    ] {
        me.as_object_mut().unwrap().remove(extra);
    }
    assert_eq!(me, signed_in["player"]);

    // Signing in again with the same account: the same player.
    let (_, _, body) = send(&app, Request::post("/api/v1/sign-in"), None).await;
    let again: Value = serde_json::from_str(&body).unwrap();
    let id = again["id"].as_str().unwrap();
    let params = to_discord(&app, id).await;
    discord.approve(&params, "80351110224678912", "nelly", None);
    get_page(
        &app,
        &format!(
            "/sign-in/discord/callback?code={CODE}&state={}",
            params["state"]
        ),
    )
    .await;
    let (_, signed_in_again) = poll(&app, id).await;
    assert_eq!(signed_in_again["player"]["id"], me["id"]);
    // The name is the player's own: Discord's new one doesn't change it.
    assert_eq!(signed_in_again["player"]["name"], "Nelly");
    assert_eq!(signed_in_again["created"], Value::Null);
    assert_ne!(signed_in_again["token"], signed_in["token"]);
}

#[sqlx::test]
async fn a_discord_sign_in_without_the_sdk_scopes_passes_no_tokens(pool: PgPool) {
    let (config, discord) = fake_discord(false).await;
    let app = recharged_wfc_srv::App::new(pool).router(None, Some(config));
    *discord.granted.lock().unwrap() = Some("identify".into());

    let (_, _, body) = send(&app, Request::post("/api/v1/sign-in"), None).await;
    let sign_in: Value = serde_json::from_str(&body).unwrap();
    let id = sign_in["id"].as_str().unwrap();
    let params = to_discord(&app, id).await;
    discord.approve(&params, "80351110224678912", "nelly", Some("Nelly"));
    let (status, _, page) = get_page(
        &app,
        &format!(
            "/sign-in/discord/callback?code={CODE}&state={}",
            params["state"]
        ),
    )
    .await;
    assert_eq!(status, 200, "{page}");
    let (status, signed_in) = poll(&app, id).await;
    assert_eq!(status, 200);
    assert_eq!(signed_in["status"], "signed_in");
    assert!(signed_in.get("discord").is_none(), "{signed_in}");
}

#[sqlx::test]
async fn the_lists_count_the_available_players_but_name_none(pool: PgPool) {
    let (config, _) = fake_discord(true).await;
    let app = recharged_wfc_srv::App::new(pool).router(None, Some(config));
    let nelly = test_sign_in(&app, "Nelly").await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let sam = test_sign_in(&app, "Sam").await["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let me = |body: String| serde_json::from_str::<Value>(&body).unwrap()["available"].clone();

    // Off by default: nobody counted, for nobody.
    assert_eq!(
        me(send(&app, Request::get("/api/v1/me"), Some(&nelly)).await.2),
        false
    );
    assert_eq!(available_count(&app, &nelly).await, 0);

    // The others available count, never the player themselves; no list
    // says who they are.
    set_available(&app, &nelly, true).await;
    assert_eq!(
        me(send(&app, Request::get("/api/v1/me"), Some(&nelly)).await.2),
        true
    );
    assert_eq!(available_count(&app, &nelly).await, 0);
    assert_eq!(available_count(&app, &sam).await, 1);
    set_available(&app, &sam, true).await;
    assert_eq!(available_count(&app, &nelly).await, 1);
    assert_eq!(available_count(&app, &sam).await, 1);

    set_available(&app, &sam, false).await;
    assert_eq!(available_count(&app, &nelly).await, 0);
    assert_eq!(available_count(&app, &sam).await, 1);
}

/// `available_count` of `GET /api/v1/players`, which lists nobody but the
/// player's friends and their last opponents.
async fn available_count(app: &Router, token: &str) -> i64 {
    let (status, _, body) = send(app, Request::get("/api/v1/players"), Some(token)).await;
    assert_eq!(status, 200, "{body}");
    let lists: Value = serde_json::from_str(&body).unwrap();
    for gone in ["online", "available", "game_online"] {
        assert!(lists.get(gone).is_none(), "{body}");
    }
    lists["available_count"].as_i64().unwrap()
}

async fn set_available(app: &Router, token: &str, on: bool) {
    let (status, _, body) = send(
        app,
        Request::put("/api/v1/me/available")
            .header(header::CONTENT_TYPE, "application/json")
            .with_body(&json!({ "available": on }).to_string()),
        Some(token),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({ "available": on })
    );
}

#[sqlx::test]
async fn the_discord_sdk_gets_tokens_for_the_signed_in_account(pool: PgPool) {
    let (config, discord) = fake_discord(false).await;
    let app = recharged_wfc_srv::App::new(pool).router(None, Some(config));
    let token = discord_sign_in(&app, &discord, "80351110224678912", "nelly").await;
    let exchange = |body: Value| {
        let app = app.clone();
        let token = token.clone();
        async move {
            let (status, headers, body) = send(
                &app,
                Request::post("/api/v1/discord/token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .with_body(&body.to_string()),
                Some(&token),
            )
            .await;
            (
                status,
                headers,
                serde_json::from_str::<Value>(&body).unwrap(),
            )
        }
    };
    let code = json!({
        "code": SDK_CODE,
        "code_verifier": SDK_VERIFIER,
        "redirect_uri": SDK_REDIRECT,
    });

    // The SDK's authorization signed in with the same account: its tokens,
    // never the OpenID token, and nothing for caches.
    *discord.sdk_account.lock().unwrap() = "80351110224678912".into();
    let (status, headers, tokens) = exchange(code.clone()).await;
    assert_eq!(status, 200, "{tokens}");
    assert_eq!(tokens["access_token"], "sdk-access-token");
    assert_eq!(tokens["refresh_token"], SDK_REFRESH);
    assert_eq!(tokens["expires_in"], 604800);
    assert_eq!(tokens["scope"], "openid sdk.social_layer_presence");
    assert!(tokens.get("id_token").is_none(), "{tokens}");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let (status, _, refreshed) = exchange(json!({ "refresh_token": SDK_REFRESH })).await;
    assert_eq!(status, 200, "{refreshed}");
    assert_eq!(refreshed["access_token"], "sdk-access-token");

    // Another Discord account than the player's.
    *discord.sdk_account.lock().unwrap() = "41771983423143937".into();
    let (status, _, refused) = exchange(code.clone()).await;
    assert_eq!(status, 403);
    assert!(
        refused["error"].as_str().unwrap().contains("connect nelly"),
        "{refused}"
    );

    // Discord refuses: a used code, an ended link.
    let (status, _, _) = exchange(json!({
        "code": "used",
        "code_verifier": SDK_VERIFIER,
        "redirect_uri": SDK_REDIRECT,
    }))
    .await;
    assert_eq!(status, 400);
    let (status, _, refused) = exchange(json!({ "refresh_token": "revoked" })).await;
    assert_eq!(status, 400);
    assert_eq!(refused["error"], "Discord refused: connect Discord again");

    // Only the SDK's own redirect, and one grant at a time.
    for body in [
        json!({"code": SDK_CODE, "code_verifier": SDK_VERIFIER,
               "redirect_uri": format!("{PUBLIC_URL}/sign-in/discord/callback")}),
        json!({"code": SDK_CODE, "code_verifier": SDK_VERIFIER,
               "redirect_uri": "http://127.0.0.1.example.com/callback"}),
        json!({"code": SDK_CODE, "code_verifier": SDK_VERIFIER}),
        json!({"code": SDK_CODE, "code_verifier": SDK_VERIFIER, "redirect_uri": SDK_REDIRECT,
               "refresh_token": SDK_REFRESH}),
        json!({}),
    ] {
        assert_eq!(exchange(body.clone()).await.0, 400, "{body}");
    }

    // Signed in only.
    let (status, _, _) = send(
        &app,
        Request::post("/api/v1/discord/token")
            .header(header::CONTENT_TYPE, "application/json")
            .with_body(&code.to_string()),
        None,
    )
    .await;
    assert_eq!(status, 401);
}

#[sqlx::test]
async fn discord_friends_who_play_recharged_are_found(pool: PgPool) {
    let (config, discord) = fake_discord(false).await;
    let app = recharged_wfc_srv::App::new(pool).router(None, Some(config));
    let nelly = discord_sign_in(&app, &discord, "80351110224678912", "nelly").await;
    let bob = discord_sign_in(&app, &discord, "41771983423143937", "bob").await;
    let lookup = |ids: Value| {
        let app = app.clone();
        let nelly = nelly.clone();
        async move {
            let (status, _, body) = send(
                &app,
                Request::post("/api/v1/players/discord")
                    .header(header::CONTENT_TYPE, "application/json")
                    .with_body(&json!({ "ids": ids }).to_string()),
                Some(&nelly),
            )
            .await;
            (status, serde_json::from_str::<Value>(&body).unwrap())
        }
    };

    // Of three Discord friends, one plays Recharged; the player who asks is
    // never among them.
    let (status, found) = lookup(json!([
        "41771983423143937",
        "123456789",
        "80351110224678912"
    ]))
    .await;
    assert_eq!(status, 200, "{found}");
    let players = found["players"].as_array().unwrap();
    assert_eq!(players.len(), 1, "{found}");
    assert_eq!(players[0]["name"], "bob");
    assert_eq!(players[0]["discord_id"], "41771983423143937");
    assert_eq!(players[0]["online"], true);
    assert_eq!(players[0]["friend"], false);
    assert_eq!(
        lookup(json!([])).await,
        (StatusCode::OK, json!({"players": []}))
    );

    let too_many: Vec<String> = (0..201).map(|n| n.to_string()).collect();
    assert_eq!(lookup(json!(too_many)).await.0, 400);
    assert_eq!(lookup(json!(["bob"])).await.0, 400);
    assert_eq!(lookup(json!([""])).await.0, 400);
    drop(bob);
}

#[sqlx::test]
async fn a_cancelled_sign_in_tells_the_launcher(pool: PgPool) {
    let (config, _) = fake_discord(false).await;
    let app = recharged_wfc_srv::App::new(pool).router(None, Some(config));

    let (_, _, body) = send(&app, Request::post("/api/v1/sign-in"), None).await;
    let sign_in: Value = serde_json::from_str(&body).unwrap();
    let id = sign_in["id"].as_str().unwrap();
    let params = to_discord(&app, id).await;
    let (status, _, page) = get_page(
        &app,
        &format!(
            "/sign-in/discord/callback?error=access_denied&state={}",
            params["state"]
        ),
    )
    .await;
    assert_eq!(status, 400);
    assert!(page.contains("cancelled"), "{page}");
    assert_eq!(
        poll(&app, id).await,
        (
            StatusCode::OK,
            json!({"status": "refused", "message": "Sign-in was cancelled."})
        )
    );

    // A state no sign-in has.
    let (status, _, page) = get_page(
        &app,
        &format!("/sign-in/discord/callback?code={CODE}&state=made-up"),
    )
    .await;
    assert_eq!(status, 400);
    assert!(page.contains("expired"), "{page}");
}

#[sqlx::test]
async fn a_test_player_signs_in_and_out(pool: PgPool) {
    let (config, _) = fake_discord(true).await;
    let app = recharged_wfc_srv::App::new(pool).router(None, Some(config));

    let (status, _, body) = send(&app, Request::get("/api/v1/server"), None).await;
    assert_eq!(status, 200);
    let server: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        server["sign_in"],
        json!({"discord": true, "test": true, "mii": true})
    );
    assert_eq!(server["discord_application"], CLIENT_ID);
    assert_eq!(server["version"], recharged_wfc_srv::VERSION);

    let signed_in = test_sign_in(&app, "Mario").await;
    assert_eq!(signed_in["player"]["name"], "Mario");
    assert_eq!(signed_in["player"]["test"], true);
    assert_eq!(signed_in["player"]["account"], "test");
    let token = signed_in["token"].as_str().unwrap();
    assert_eq!(
        send(&app, Request::get("/api/v1/me"), Some(token)).await.0,
        200
    );
    // The same name in other letters: the same player.
    let again = test_sign_in(&app, "mario").await;
    assert_eq!(again["player"]["id"], signed_in["player"]["id"]);

    let (status, _, _) = send(&app, Request::post("/api/v1/sign-out"), Some(token)).await;
    assert_eq!(status, 204);
    for (request, token) in [
        (Request::get("/api/v1/me"), Some(token)),
        (Request::get("/api/v1/me"), None),
        (Request::post("/api/v1/sign-out"), Some(token)),
    ] {
        assert_eq!(send(&app, request, token).await.0, 401);
    }

    let (status, _, _) = send(
        &app,
        Request::post("/api/v1/sign-in/test")
            .header(header::CONTENT_TYPE, "application/json")
            .with_body(r#"{"name": "no spaces allowed"}"#),
        None,
    )
    .await;
    assert_eq!(status, 400);
}

#[sqlx::test]
async fn the_sign_in_page_takes_a_test_name(pool: PgPool) {
    let (config, _) = fake_discord(true).await;
    let app = recharged_wfc_srv::App::new(pool).router(None, Some(config));

    let (_, _, body) = send(&app, Request::post("/api/v1/sign-in"), None).await;
    let sign_in: Value = serde_json::from_str(&body).unwrap();
    let id = sign_in["id"].as_str().unwrap();
    let (_, _, page) = get_page(&app, &format!("/sign-in?id={id}")).await;
    assert!(page.contains("Sign in as test player"), "{page}");

    let (status, _, page) = send(
        &app,
        Request::post("/sign-in/test")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .with_body(&format!("id={id}&name=Luigi")),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert!(page.contains("Signed in as <b>Luigi</b>"), "{page}");
    let (_, signed_in) = poll(&app, id).await;
    assert_eq!(signed_in["player"]["name"], "Luigi");
}

#[sqlx::test]
async fn the_owners_switch_wins_over_the_test_sign_in_setting(pool: PgPool) {
    let (config, _) = fake_discord(true).await;
    let app = recharged_wfc_srv::App::new(pool.clone()).router(None, Some(config));
    let switch = |enabled: bool| {
        sqlx::query(
            "INSERT INTO switches (name, enabled, changed_by) VALUES ('test_sign_in', $1, 'owner')
             ON CONFLICT (name) DO UPDATE SET enabled = excluded.enabled",
        )
        .bind(enabled)
        .execute(&pool)
    };
    let page = async || {
        let (_, _, body) = send(&app, Request::post("/api/v1/sign-in"), None).await;
        let sign_in: Value = serde_json::from_str(&body).unwrap();
        let id = sign_in["id"].as_str().unwrap().to_owned();
        get_page(&app, &format!("/sign-in?id={id}")).await.2
    };
    assert!(page().await.contains("Sign in as test player"));

    switch(false).await.unwrap();
    let off = page().await;
    assert!(!off.contains("Sign in as test player"), "{off}");
    let (status, _, _) = send(
        &app,
        Request::post("/api/v1/sign-in/test")
            .header(header::CONTENT_TYPE, "application/json")
            .with_body(r#"{"name": "Mario"}"#),
        None,
    )
    .await;
    assert_eq!(status, 403);

    switch(true).await.unwrap();
    assert!(page().await.contains("Sign in as test player"));
}

#[sqlx::test]
async fn test_sign_in_needs_its_setting(pool: PgPool) {
    let (config, _) = fake_discord(false).await;
    let app = recharged_wfc_srv::App::new(pool).router(None, Some(config));
    let (status, _, _) = send(
        &app,
        Request::post("/api/v1/sign-in/test")
            .header(header::CONTENT_TYPE, "application/json")
            .with_body(r#"{"name": "Mario"}"#),
        None,
    )
    .await;
    assert_eq!(status, 403);
}

#[sqlx::test]
async fn a_mii_player_links_discord_to_its_profile(pool: PgPool) {
    let (config, discord) = fake_discord(true).await;
    let app = recharged_wfc_srv::App::new(pool).router(None, Some(config));
    let nelly = mii_sign_in(&app, "Nelly").await;
    let nelly_id = nelly["player"]["id"].clone();
    let token = nelly["token"].as_str().unwrap();
    // A friend, whom the link keeps.
    let mario = test_sign_in(&app, "Mario").await;
    let (status, _, body) = send(
        &app,
        Request::post("/api/v1/friends")
            .header(header::CONTENT_TYPE, "application/json")
            .with_body(&json!({"player_id": mario["player"]["id"]}).to_string()),
        Some(token),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    // The sign-in started with Nelly's session links Discord to her.
    let (status, _, body) = send(&app, Request::post("/api/v1/sign-in"), Some(token)).await;
    assert_eq!(status, 200);
    let sign_in: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(sign_in["link"], true);
    let id = sign_in["id"].as_str().unwrap();
    let (_, _, page) = get_page(&app, &format!("/sign-in?id={id}")).await;
    assert!(
        page.contains("joins your Recharged profile <b>Nelly</b>"),
        "{page}"
    );
    assert!(!page.contains("Sign in as test player"), "{page}");
    let (status, _, _) = send(
        &app,
        Request::post("/sign-in/test")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .with_body(&format!("id={id}&name=Luigi")),
        None,
    )
    .await;
    assert_eq!(status, 400);

    let params = to_discord(&app, id).await;
    discord.approve(&params, "80351110224678912", "nelly", Some("Nelly D."));
    let (status, _, page) = get_page(
        &app,
        &format!(
            "/sign-in/discord/callback?code={CODE}&state={}",
            params["state"]
        ),
    )
    .await;
    assert_eq!(status, 200, "{page}");
    let (status, linked) = poll(&app, id).await;
    assert_eq!(status, 200, "{linked}");
    assert_eq!(linked["status"], "signed_in");
    assert_eq!(linked["player"]["id"], nelly_id);
    assert_eq!(linked["player"]["account"], "discord");
    // The Mii player keeps its name.
    assert_eq!(linked["player"]["name"], "Nelly");
    assert_eq!(linked["discord"]["access_token"], ACCESS_TOKEN);

    // Her old session goes on, with Discord and her friend request.
    let (_, _, body) = send(&app, Request::get("/api/v1/me"), Some(token)).await;
    let me: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (&me["account"], &me["discord"], &me["discord_id"]),
        (
            &json!("discord"),
            &json!("nelly"),
            &json!("80351110224678912")
        )
    );
    let (_, _, body) = send(&app, Request::get("/api/v1/players"), Some(token)).await;
    let lists: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(lists["requests_sent"][0]["id"], mario["player"]["id"]);

    // Discord signs her in from now on; her session no longer links.
    let again = discord_sign_in(&app, &discord, "80351110224678912", "nelly").await;
    let (_, _, body) = send(&app, Request::get("/api/v1/me"), Some(&again)).await;
    let me: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(me["id"], nelly_id);
    let (_, _, body) = send(&app, Request::post("/api/v1/sign-in"), Some(token)).await;
    let sign_in: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(sign_in["link"], false);
}

/// Kiki, signed in, connects the Discord account of `sam`'s profile: the
/// callback's status and page, and what the launcher's poll learns.
async fn connect_sams_discord(
    app: &Router,
    discord: &FakeDiscord,
    token: &str,
) -> (StatusCode, String, (StatusCode, Value)) {
    let (_, _, body) = send(app, Request::post("/api/v1/sign-in"), Some(token)).await;
    let sign_in: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(sign_in["link"], true);
    let id = sign_in["id"].as_str().unwrap();
    let params = to_discord(app, id).await;
    discord.approve(&params, "80351110224678912", "sam", None);
    let (status, _, page) = get_page(
        app,
        &format!(
            "/sign-in/discord/callback?code={CODE}&state={}",
            params["state"]
        ),
    )
    .await;
    let polled = poll(app, id).await;
    assert_eq!(poll(app, id).await.0, 404);
    (status, page, polled)
}

#[sqlx::test]
async fn a_new_profile_goes_into_the_one_of_its_discord(pool: PgPool) {
    let (config, discord) = fake_discord(false).await;
    let app = recharged_wfc_srv::App::new(pool).router(None, Some(config));
    let sam = discord_sign_in(&app, &discord, "80351110224678912", "sam").await;
    let (_, _, body) = send(&app, Request::get("/api/v1/me"), Some(&sam)).await;
    let sams: Value = serde_json::from_str(&body).unwrap();
    // A profile made a moment ago on a fresh install, which played nothing.
    let kiki = mii_sign_in(&app, "Kiki").await;
    let token = kiki["token"].as_str().unwrap();

    let (status, page, (polled, back)) = connect_sams_discord(&app, &discord, token).await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(polled, StatusCode::OK, "{back}");
    assert_eq!(back["status"], "signed_in");
    assert_eq!(back["welcome_back"], true);
    assert_eq!(back["player"]["id"], sams["id"]);
    assert_eq!(back["player"]["name"], sams["name"]);
    // Kiki went into it: her session is the Discord profile's, her name free.
    let (_, _, body) = send(&app, Request::get("/api/v1/me"), Some(token)).await;
    let me: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(me["id"], sams["id"]);
    mii_sign_in(&app, "Kiki").await;
}

#[sqlx::test]
async fn a_played_profile_asks_before_it_goes_into_its_discords(pool: PgPool) {
    let (config, discord) = fake_discord(false).await;
    let app = recharged_wfc_srv::App::new(pool).router(None, Some(config));
    let sam = discord_sign_in(&app, &discord, "80351110224678912", "sam").await;
    let (_, _, body) = send(&app, Request::get("/api/v1/me"), Some(&sam)).await;
    let sams: Value = serde_json::from_str(&body).unwrap();
    let kiki = mii_sign_in(&app, "Kiki").await;
    let token = kiki["token"].as_str().unwrap();
    // Kiki has played: a friend request.
    let mario = mii_sign_in(&app, "Mario").await;
    let (status, _, _) = send(
        &app,
        Request::post("/api/v1/friends")
            .header(header::CONTENT_TYPE, "application/json")
            .with_body(&json!({"player_id": mario["player"]["id"]}).to_string()),
        Some(token),
    )
    .await;
    assert_eq!(status, 200);

    let (status, page, (polled, asked)) = connect_sams_discord(&app, &discord, token).await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("it asks which profile to keep"), "{page}");
    assert_eq!(polled, StatusCode::OK, "{asked}");
    assert_eq!(asked["status"], "discord_has_profile");
    assert_eq!(asked["player"]["id"], sams["id"]);
    let takeover = asked["takeover"].as_str().unwrap();
    // Nothing changed yet.
    let (_, _, body) = send(&app, Request::get("/api/v1/me"), Some(token)).await;
    let me: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (&me["name"], &me["account"]),
        (&json!("Kiki"), &json!("mii"))
    );

    let take_over = |token: &str, takeover: &str| {
        let app = &app;
        let (token, takeover) = (token.to_owned(), takeover.to_owned());
        async move {
            let (status, _, body) = send(
                app,
                Request::post("/api/v1/sign-in/take-over")
                    .header(header::CONTENT_TYPE, "application/json")
                    .with_body(&json!({ "takeover": takeover }).to_string()),
                Some(&token),
            )
            .await;
            (
                status,
                serde_json::from_str::<Value>(&body).unwrap_or(Value::Null),
            )
        }
    };
    // Only Kiki's session takes it, with its token.
    assert_eq!(take_over(&sam, takeover).await.0, 404);
    assert_eq!(take_over(token, "other").await.0, 404);
    let (status, kept) = take_over(token, takeover).await;
    assert_eq!(status, 200, "{kept}");
    assert_eq!(kept["status"], "signed_in");
    assert_eq!(kept["player"]["id"], sams["id"]);
    // Kiki's name wins, and her friend request came along; Discord signs in to it.
    assert_eq!(kept["player"]["name"], "Kiki");
    assert_eq!(kept["player"]["discord"], "sam");
    let (_, _, body) = send(&app, Request::get("/api/v1/players"), Some(&sam)).await;
    let lists: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(lists["requests_sent"][0]["id"], mario["player"]["id"]);
    assert_eq!(take_over(token, takeover).await.0, 404);
}

#[tokio::test]
async fn profiles_are_not_served_without_their_configuration() {
    let app = recharged_wfc_srv::App::new(lazy_pool()).router(None, None);
    for uri in ["/api/v1/server", "/api/v1/me", "/sign-in"] {
        assert_eq!(send(&app, Request::get(uri), None).await.0, 404, "{uri}");
    }
}

#[tokio::test]
async fn expired_sign_ins_have_no_page() {
    let (config, _) = fake_discord(true).await;
    let app = recharged_wfc_srv::App::new(lazy_pool()).router(None, Some(config));
    for uri in ["/sign-in?id=made-up", "/sign-in/discord?id=made-up"] {
        let (status, _, page) = get_page(&app, uri).await;
        assert_eq!(status, 404, "{uri}");
        assert!(page.contains("Start again"), "{page}");
    }
    assert_eq!(poll(&app, "made-up").await.0, 404);
}

#[tokio::test]
async fn a_labelled_server_says_so_on_its_pages() {
    let (mut config, _) = fake_discord(true).await;
    config.label = Some("DEV".into());
    let app = recharged_wfc_srv::App::new(lazy_pool()).router(None, Some(config));
    let (_, _, page) = get_page(&app, "/sign-in?id=made-up").await;
    assert!(page.contains("<title>DEV · "), "{page}");
    assert!(page.contains(r#"id="server-label">DEV</span>"#), "{page}");
    assert!(!page.contains("{{"), "{page}");
}

/// Follows `/sign-in/discord?id=<id>` to Discord. Returns the query it sends
/// there.
async fn to_discord(app: &Router, id: &str) -> HashMap<String, String> {
    let (status, headers, _) = get_page(app, &format!("/sign-in/discord?id={id}")).await;
    assert_eq!(status, 303);
    let location = Url::parse(headers[header::LOCATION].to_str().unwrap()).unwrap();
    assert_eq!(
        location.as_str().split('?').next(),
        Some("https://discord.example.com/oauth2/authorize")
    );
    let params: HashMap<String, String> = location.query_pairs().into_owned().collect();
    assert_eq!(params["client_id"], CLIENT_ID);
    assert_eq!(params["scope"], "identify openid sdk.social_layer_presence");
    assert_eq!(
        params["redirect_uri"],
        format!("{PUBLIC_URL}/sign-in/discord/callback")
    );
    assert_eq!(params["code_challenge_method"], "S256");
    params
}

/// Signs in with the Discord account `id` through the browser; the session.
async fn discord_sign_in(app: &Router, discord: &FakeDiscord, id: &str, username: &str) -> String {
    let (_, _, body) = send(app, Request::post("/api/v1/sign-in"), None).await;
    let sign_in: Value = serde_json::from_str(&body).unwrap();
    let sign_in_id = sign_in["id"].as_str().unwrap();
    let params = to_discord(app, sign_in_id).await;
    discord.approve(&params, id, username, None);
    let (status, _, page) = get_page(
        app,
        &format!(
            "/sign-in/discord/callback?code={CODE}&state={}",
            params["state"]
        ),
    )
    .await;
    assert_eq!(status, 200, "{page}");
    let (_, signed_in) = poll(app, sign_in_id).await;
    signed_in["token"].as_str().unwrap().to_owned()
}

async fn poll(app: &Router, id: &str) -> (StatusCode, Value) {
    let (status, _, body) = send(app, Request::get(format!("/api/v1/sign-in/{id}")), None).await;
    (status, serde_json::from_str(&body).unwrap())
}

/// **Play with a Mii** as `name`: the sign-in's answer.
async fn mii_sign_in(app: &Router, name: &str) -> Value {
    let (status, _, body) = send(
        app,
        Request::post("/api/v1/sign-in/mii")
            .header(header::CONTENT_TYPE, "application/json")
            .with_body(&json!({ "name": name }).to_string()),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let signed_in: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(signed_in["player"]["account"], "mii");
    signed_in
}

async fn test_sign_in(app: &Router, name: &str) -> Value {
    let (status, _, body) = send(
        app,
        Request::post("/api/v1/sign-in/test")
            .header(header::CONTENT_TYPE, "application/json")
            .with_body(&json!({ "name": name }).to_string()),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

async fn get_page(app: &Router, uri: &str) -> (StatusCode, HeaderMap, String) {
    send(app, Request::get(uri), None).await
}

/// A request and the body it carries.
struct WithBody {
    request: axum::http::request::Builder,
    body: String,
}

trait RequestBody {
    fn with_body(self, body: &str) -> WithBody;
}

impl RequestBody for axum::http::request::Builder {
    fn with_body(self, body: &str) -> WithBody {
        WithBody {
            request: self,
            body: body.to_owned(),
        }
    }
}

impl From<axum::http::request::Builder> for WithBody {
    fn from(request: axum::http::request::Builder) -> Self {
        Self {
            request,
            body: String::new(),
        }
    }
}

/// Sends `request` to the router, with `token` as its bearer.
async fn send(
    app: &Router,
    request: impl Into<WithBody>,
    token: Option<&str>,
) -> (StatusCode, HeaderMap, String) {
    let WithBody { mut request, body } = request.into();
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    (
        parts.status,
        parts.headers,
        String::from_utf8(body.to_vec()).unwrap(),
    )
}

/// Discord's token and user endpoints, on a local port. It exchanges
/// [`CODE`] once for each [`FakeDiscord::approve`].
#[derive(Clone, Default)]
struct FakeDiscord {
    grant: Arc<Mutex<Option<Grant>>>,
    /// The scopes Discord grants a sign-in, when not those it asked for.
    granted: Arc<Mutex<Option<String>>>,
    user: Arc<Mutex<Option<Value>>>,
    /// The account the Discord SDK's authorization signed in with: its
    /// [`SDK_CODE`] and [`SDK_REFRESH`] give tokens for it.
    sdk_account: Arc<Mutex<String>>,
}

struct Grant {
    challenge: String,
    scope: String,
    user: Value,
}

impl FakeDiscord {
    /// As if the user signed in on Discord's page, which got `params`.
    fn approve(
        &self,
        params: &HashMap<String, String>,
        id: &str,
        username: &str,
        global_name: Option<&str>,
    ) {
        let scope = self.granted.lock().unwrap().clone();
        *self.grant.lock().unwrap() = Some(Grant {
            challenge: params["code_challenge"].clone(),
            scope: scope.unwrap_or_else(|| params["scope"].clone()),
            user: json!({
                "id": id,
                "username": username,
                "global_name": global_name,
                "avatar": null,
                "discriminator": "0",
            }),
        });
    }
}

/// A profile configuration that signs in with a new [`FakeDiscord`].
async fn fake_discord(test_sign_in: bool) -> (Config, FakeDiscord) {
    let discord = FakeDiscord::default();
    let app = Router::new()
        .route("/token", post(token))
        .route("/users/@me", get(user))
        .with_state(discord.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = DiscordClient {
        client_id: CLIENT_ID.into(),
        client_secret: CLIENT_SECRET.into(),
        endpoints: DiscordEndpoints {
            authorize: Url::parse("https://discord.example.com/oauth2/authorize").unwrap(),
            token: Url::parse(&format!("http://{address}/token")).unwrap(),
            user: Url::parse(&format!("http://{address}/users/@me")).unwrap(),
        },
    };
    let config = Config::new(PUBLIC_URL, Some(client), test_sign_in).unwrap();
    (config, discord)
}

async fn token(
    State(discord): State<FakeDiscord>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let field = |name: &str| form.get(name).map(String::as_str).unwrap_or_default();
    let refused = || {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid_grant"})),
        )
    };
    if field("client_id") != CLIENT_ID || field("client_secret") != CLIENT_SECRET {
        return Err(refused());
    }
    // The Discord SDK's grants.
    let sdk_grant = match field("grant_type") {
        "refresh_token" => Some(field("refresh_token") == SDK_REFRESH),
        _ if field("redirect_uri") != format!("{PUBLIC_URL}/sign-in/discord/callback") => Some(
            field("code") == SDK_CODE
                && field("code_verifier") == SDK_VERIFIER
                && field("redirect_uri") == SDK_REDIRECT,
        ),
        _ => None,
    };
    if let Some(valid) = sdk_grant {
        if !valid {
            return Err(refused());
        }
        let claims =
            json!({"iss": "https://discord.com", "sub": *discord.sdk_account.lock().unwrap()});
        let id_token = format!(
            "{}.{}.signature",
            URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        return Ok(Json(json!({
            "access_token": "sdk-access-token",
            "token_type": "Bearer",
            "expires_in": 604800,
            "refresh_token": SDK_REFRESH,
            "scope": "openid sdk.social_layer_presence",
            "id_token": id_token,
        })));
    }
    let grant = discord.grant.lock().unwrap().take().ok_or_else(refused)?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(field("code_verifier")).as_slice());
    if field("grant_type") != "authorization_code"
        || field("code") != CODE
        || field("redirect_uri") != format!("{PUBLIC_URL}/sign-in/discord/callback")
        || challenge != grant.challenge
    {
        return Err(refused());
    }
    *discord.user.lock().unwrap() = Some(grant.user);
    Ok(Json(json!({
        "access_token": ACCESS_TOKEN,
        "token_type": "Bearer",
        "expires_in": 604800,
        "refresh_token": "refresh-token",
        "scope": grant.scope,
    })))
}

async fn user(
    State(discord): State<FakeDiscord>,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    if headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        != Some(&format!("Bearer {ACCESS_TOKEN}"))
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let user = discord.user.lock().unwrap().take();
    user.map(Json).ok_or(StatusCode::UNAUTHORIZED)
}

/// A pool that connects on its first query: these requests never make one.
fn lazy_pool() -> PgPool {
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

    PgPoolOptions::new().connect_lazy_with(PgConnectOptions::new())
}
