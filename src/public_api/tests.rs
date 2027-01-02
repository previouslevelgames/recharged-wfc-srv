use axum::{
    body::Body,
    extract::connect_info::MockConnectInfo,
    http::{Request, request},
};
use serde_json::{Value, json};
use sha2::Digest as _;
use tower::ServiceExt;

use super::*;
use crate::{
    admin::Games,
    api_keys::{NewKey, Revoked},
    replays::{self, tests::replay},
    streams::SeatLimits,
};

#[test]
fn only_the_servers_own_proxy_saying_https_counts() {
    let headers = |pairs: &[(&'static str, &'static str)]| {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(*name, HeaderValue::from_static(value));
        }
        headers
    };
    assert!(forwarded_https(&headers(&[("x-forwarded-proto", "https")])));
    assert!(forwarded_https(&headers(&[(
        "x-forwarded-proto",
        "http, HTTPS"
    )])));
    assert!(forwarded_https(&headers(&[(
        "cf-visitor",
        r#"{"scheme": "https"}"#
    )])));
    assert!(!forwarded_https(&headers(&[])));
    assert!(!forwarded_https(&headers(&[("x-forwarded-proto", "http")])));
    assert!(!forwarded_https(&headers(&[(
        "cf-visitor",
        r#"{"scheme":"http"}"#
    )])));
}

#[test]
fn a_key_comes_as_a_bearer() {
    let with = |value: &'static str| {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static(value));
        headers
    };
    assert_eq!(bearer(&with("Bearer rwfc_abc")), Some("rwfc_abc"));
    assert_eq!(bearer(&with("bearer  rwfc_abc ")), Some("rwfc_abc"));
    assert_eq!(bearer(&with("Basic abc")), None);
    assert_eq!(bearer(&with("Bearer ")), None);
    assert_eq!(bearer(&HeaderMap::new()), None);
}

#[test]
fn a_key_asks_sixty_times_a_minute() {
    let asks = PerKey::default();
    for _ in 0..PER_MINUTE {
        assert_eq!(asks.allow(1), Ok(()));
    }
    let wait = asks.allow(1).unwrap_err();
    assert!(wait > Duration::from_secs(59) && wait <= MINUTE, "{wait:?}");
    // Another key has its own.
    assert_eq!(asks.allow(2), Ok(()));
    let refused = too_many(wait);
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(refused.headers()[header::RETRY_AFTER], "60");
}

#[test]
fn a_listing_stays_within_the_last_seven_days() {
    let now = OffsetDateTime::parse("2026-12-06T12:00:00Z", &Rfc3339).unwrap();
    let at = |text: &str| OffsetDateTime::parse(text, &Rfc3339).unwrap();
    let params = |from: Option<&str>, to: Option<&str>, limit: Option<&str>| ListParams {
        from: from.map(Into::into),
        to: to.map(Into::into),
        cursor: None,
        limit: limit.map(Into::into),
        friendly: None,
    };
    let read = |params: ListParams| Listing::read(&params, now);
    // The last day.
    assert_eq!(
        read(params(None, None, None)),
        Ok(Listing {
            from: at("2026-12-05T12:00:00Z"),
            to: now,
            friendly: false,
            after: None,
            limit: DEFAULT_LIMIT,
        })
    );
    // A day before `to`; never past now, never before 7 days ago.
    let listing = read(params(None, Some("2026-12-04T00:00:00+01:00"), Some("5"))).unwrap();
    assert_eq!(
        (listing.from, listing.to, listing.limit),
        (at("2026-12-02T23:00:00Z"), at("2026-12-03T23:00:00Z"), 5)
    );
    let listing = read(params(
        Some("2026-11-01T00:00:00Z"),
        Some("2027-01-01T00:00:00Z"),
        None,
    ))
    .unwrap();
    assert_eq!((listing.from, listing.to), (now - MAX_AGE, now));

    for wrong in [
        params(Some("yesterday"), None, None),
        params(None, Some("2026-12-06"), None),
        params(
            Some("2026-12-05T00:00:00Z"),
            Some("2026-12-04T00:00:00Z"),
            None,
        ),
        params(None, None, Some("0")),
        params(None, None, Some("501")),
        params(None, None, Some("many")),
        ListParams {
            friendly: Some("yes".into()),
            ..Default::default()
        },
        ListParams {
            cursor: Some("not-a-cursor".into()),
            ..Default::default()
        },
    ] {
        assert!(read(wrong).is_err());
    }
}

#[test]
fn a_cursor_carries_its_listing_and_its_place() {
    let now = OffsetDateTime::parse("2026-12-06T12:00:00Z", &Rfc3339).unwrap();
    let cursor = Cursor {
        from: now - time::Duration::days(10),
        to: now,
        friendly: false,
        at: now - time::Duration::microseconds(1_234_567),
        match_id: 5092,
        game: 3,
    };
    let text = cursor.encode();
    assert_eq!(Cursor::decode(&text), Some(cursor));
    let listing = Listing::read(
        &ListParams {
            // Not read with a cursor.
            from: Some("nonsense".into()),
            cursor: Some(text),
            ..Default::default()
        },
        now,
    )
    .unwrap();
    // A cursor's span is within the last 7 days too.
    assert_eq!((listing.from, listing.to), (now - MAX_AGE, now));
    assert!(!listing.friendly);
    assert_eq!(listing.after.unwrap().match_id, 5092);

    // With the viewable sets, so are the next pages.
    let cursor = Cursor {
        from: now,
        to: now,
        friendly: true,
        at: now,
        match_id: 5092,
        game: 3,
    };
    let text = cursor.encode();
    assert_eq!(Cursor::decode(&text), Some(cursor));
    let listing = Listing::read(
        &ListParams {
            cursor: Some(text),
            friendly: Some("nonsense".into()),
            ..Default::default()
        },
        now,
    )
    .unwrap();
    assert!(listing.friendly);
}

/// A folder of its own under the system's temporary one, gone when dropped.
struct Folder(std::path::PathBuf);

impl Folder {
    fn new() -> Self {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("public-api-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Where the tests' requests come from: through the server's proxy, from
/// a client in Switzerland.
const CLIENT: &str = "203.0.113.7";

struct Api {
    app: Router,
    pool: PgPool,
    folder: Folder,
    /// With replays.
    streams: Option<Arc<Streams>>,
}

impl Api {
    fn new(pool: PgPool, keeps_replays: bool) -> Self {
        let folder = Folder::new();
        let kept = keeps_replays.then(|| {
            Arc::new(Replays::new(replays::Config {
                games: replays::Games::All,
                dir: folder.0.clone(),
            }))
        });
        let streams = keeps_replays.then(Arc::<Streams>::default);
        let countries = Countries::fixed(&[(CLIENT.parse().unwrap(), "CH")]);
        let app = router(pool.clone(), kept, streams.clone(), Arc::new(countries))
            .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
        Self {
            app,
            pool,
            folder,
            streams,
        }
    }

    /// A request through the proxy, over HTTPS, with `key`.
    fn request(uri: &str, key: Option<&str>) -> request::Builder {
        let mut request = Request::get(uri)
            .header("x-forwarded-proto", "https")
            .header("cf-connecting-ip", CLIENT);
        if let Some(key) = key {
            request = request.header(header::AUTHORIZATION, format!("Bearer {key}"));
        }
        request
    }

    async fn send(&self, request: request::Builder) -> (StatusCode, HeaderMap, Vec<u8>) {
        let response = self
            .app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
        (parts.status, parts.headers, body.to_vec())
    }

    async fn json(&self, uri: &str, key: Option<&str>) -> (StatusCode, Value) {
        let (status, _, body) = self.send(Self::request(uri, key)).await;
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    async fn key(&self, actions: Vec<Action>) -> (String, i64) {
        let settings = NewKey {
            name: "Match archive".into(),
            note: String::new(),
            actions,
            expires_at: None,
        };
        api_keys::create(&self.pool, &settings, "owner@example.com")
            .await
            .unwrap()
    }

    /// Keeps `file` as the replay of `match_id`'s game `game`, sent by the
    /// home side `age` ago.
    async fn keep(&self, match_id: i64, game: i32, file: &[u8], age: time::Duration) {
        let name = format!("{match_id}-{game}.msc");
        std::fs::write(self.folder.0.join(&name), file).unwrap();
        sqlx::query!(
            "INSERT INTO replays (match_id, game, side, file, bytes, sha256, steps, received_at)
             VALUES ($1, $2, 'home', $3, $4, $5, 900, now() - make_interval(secs => $6))",
            match_id,
            game,
            name,
            file.len() as i32,
            sha2::Sha256::digest(file).to_vec(),
            age.as_seconds_f64(),
        )
        .execute(&self.pool)
        .await
        .unwrap();
    }
}

/// A ranked match of Anosch (home) and Sam with `games` games, or a match
/// between friends.
async fn played(games: &Games, series: i64, mode: &str, number: i32) -> i64 {
    let mut home = games.report(games.anosch, series, "home", "start");
    let mut away = games.report(games.sam, series + 1, "away", "start");
    home["mode"] = json!(mode);
    away["mode"] = json!(mode);
    let match_id = games.send(&home).await;
    assert_eq!(games.send(&away).await, match_id);
    for game in 1..=number {
        games.send(&Games::game(home.clone(), game, 3, 1)).await;
        games.send(&Games::game(away.clone(), game, 3, 1)).await;
    }
    match_id
}

#[sqlx::test]
async fn a_key_lists_and_downloads_the_last_weeks_ranked_replays_only(pool: PgPool) {
    let api = Api::new(pool.clone(), true);
    let games = Games::new(pool.clone()).await;
    let ranked = played(&games, 100, "ranked", 2).await;
    let friends = played(&games, 200, "friends", 1).await;
    let old = played(&games, 300, "ranked", 1).await;
    let hour = time::Duration::hours(1);
    let (first, second) = (
        replay("1.2.3", 900, b"first"),
        replay("1.2.3", 900, b"second"),
    );
    api.keep(ranked, 1, &first, hour * 3).await;
    api.keep(ranked, 2, &second, hour * 2).await;
    api.keep(friends, 1, &replay("1.2.3", 900, b"friends"), hour)
        .await;
    api.keep(
        old,
        1,
        &replay("1.2.3", 900, b"old"),
        time::Duration::days(8),
    )
    .await;
    let (key, id) = api.key(vec![Action::Replays]).await;

    // The last day: both ranked games, not the friends' game.
    let (status, page) = api.json("/api/public/v1/replays", Some(&key)).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let listed: Vec<_> = page["replays"]
        .as_array()
        .unwrap()
        .iter()
        .map(|replay| {
            (
                replay["match_id"].as_i64().unwrap(),
                replay["game"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(listed, [(ranked, 1), (ranked, 2)], "{page}");
    assert_eq!(page["next_cursor"], Value::Null);
    let replay_one = &page["replays"][0];
    assert_eq!(
        replay_one["home"],
        json!({ "name": "Anosch", "captain": "mario", "goals": 3 })
    );
    assert_eq!(
        replay_one["away"],
        json!({ "name": "Sam", "captain": "bowser", "goals": 1 })
    );
    assert_eq!(
        (
            &replay_one["release"],
            &replay_one["stadium"],
            &replay_one["ending"]
        ),
        (&json!("R4QE"), &json!("the_palace"), &json!("normal"))
    );
    assert_eq!(replay_one["bytes"], first.len());
    assert_eq!(replay_one["sha256"], hex(&sha2::Sha256::digest(&first)));
    assert_eq!(
        replay_one["url"],
        format!("/api/public/v1/replays/{ranked}/1")
    );

    // A page at a time.
    let (_, page) = api.json("/api/public/v1/replays?limit=1", Some(&key)).await;
    assert_eq!(page["replays"][0]["game"], 1, "{page}");
    let cursor = page["next_cursor"].as_str().unwrap().to_owned();
    let (_, page) = api
        .json(
            &format!("/api/public/v1/replays?limit=1&cursor={cursor}"),
            Some(&key),
        )
        .await;
    assert_eq!(page["replays"][0]["game"], 2, "{page}");
    assert_eq!(page["next_cursor"], Value::Null, "{page}");

    // Never before 7 days ago, nor from a span without them.
    let (status, page) = api
        .json(
            "/api/public/v1/replays?from=2000-01-01T00:00:00Z",
            Some(&key),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["replays"].as_array().unwrap().len(), 2, "{page}");
    let from = OffsetDateTime::parse(page["from"].as_str().unwrap(), &Rfc3339).unwrap();
    let (age, minute) = (OffsetDateTime::now_utc() - from, time::Duration::minutes(1));
    assert!(age > MAX_AGE - minute && age <= MAX_AGE + minute, "{age}");
    let to = (OffsetDateTime::now_utc() - time::Duration::hours(4))
        .format(&Rfc3339)
        .unwrap();
    let (_, page) = api
        .json(
            &format!("/api/public/v1/replays?to={}", to.replace('+', "%2B")),
            Some(&key),
        )
        .await;
    assert_eq!(page["replays"], json!([]), "{page}");
    let (status, wrong) = api.json("/api/public/v1/replays?limit=0", Some(&key)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(wrong["code"], "invalid_parameter", "{wrong}");

    // The file, and again only when it changed.
    let uri = format!("/api/public/v1/replays/{ranked}/1");
    let (status, headers, body) = api.send(Api::request(&uri, Some(&key))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, first);
    assert_eq!(headers[header::CONTENT_TYPE], "application/octet-stream");
    let etag = headers[header::ETAG].to_str().unwrap().to_owned();
    assert_eq!(etag, format!(r#""{}""#, hex(&sha2::Sha256::digest(&first))));
    let (status, _, body) = api
        .send(Api::request(&uri, Some(&key)).header(header::IF_NONE_MATCH, &etag))
        .await;
    assert_eq!((status, body.len()), (StatusCode::NOT_MODIFIED, 0));
    for (match_id, game) in [(friends, 1), (old, 1), (ranked, 3)] {
        let (status, missing) = api
            .json(
                &format!("/api/public/v1/replays/{match_id}/{game}"),
                Some(&key),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{match_id}/{game}");
        assert_eq!(missing["code"], "not_found");
    }

    // Every request noted, from the client's address and country.
    let keys = api_keys::list(&pool).await.unwrap();
    let noted = &keys
        .iter()
        .find(|listed| listed.id == id)
        .unwrap()
        .addresses;
    assert_eq!(noted.len(), 1);
    assert_eq!(
        (noted[0].address.as_str(), noted[0].country.as_deref()),
        (CLIENT, Some("CH"))
    );
    assert_eq!((noted[0].requests, noted[0].downloads), (11, 1));
}

/// The replays of a set all its players made viewable (docs/profiles.md,
/// "Viewable sets") are listed when asked, as `friendly`, and given; those of
/// their other matches never.
#[sqlx::test]
async fn a_viewable_sets_replays_are_public(pool: PgPool) {
    let api = Api::new(pool.clone(), true);
    let games = Games::new(pool.clone()).await;
    for (player_id, name, profile_id) in [(1, "Anosch", games.anosch), (2, "Sam", games.sam)] {
        sqlx::query(
            "WITH named AS (INSERT INTO players (display_name) VALUES ($1) RETURNING player_id)
             INSERT INTO player_wfc_profiles (profile_id, player_id) SELECT $2, player_id FROM named",
        )
        .bind(name)
        .bind(profile_id)
        .execute(&pool)
        .await
        .unwrap();
        let bound: i64 =
            sqlx::query_scalar("SELECT player_id FROM player_wfc_profiles WHERE profile_id = $1")
                .bind(profile_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(bound, player_id);
    }
    // Four matches, one an hour, the first four hours ago: before the
    // viewable set, in it, in the private one that came next, and after both.
    let mut matches = Vec::new();
    for hours in [4, 3, 2, 1] {
        let id = played(&games, 1000 * i64::from(hours), "friends", 1).await;
        sqlx::query(
            "UPDATE online_matches SET started_at = now() - make_interval(hours => $2)
             WHERE match_id = $1",
        )
        .bind(id)
        .bind(hours)
        .execute(&pool)
        .await
        .unwrap();
        api.keep(
            id,
            1,
            &replay("1.2.3", 900, b"game"),
            time::Duration::hours(i64::from(hours)),
        )
        .await;
        matches.push(id);
    }
    let ranked = played(&games, 9000, "ranked", 1).await;
    api.keep(
        ranked,
        1,
        &replay("1.2.3", 900, b"ranked"),
        time::Duration::minutes(5),
    )
    .await;
    // The viewable set was only settled later (updated_at), long after the
    // private one began.
    sqlx::query(
        "INSERT INTO matches (kind, state, home, away, rule_set, rules, rules_hash, viewable,
                              playing_at, updated_at) VALUES
             ('test', 'finished', 2, 1, 'x', '{}', 'h', true, now() - interval '190 minutes',
              now() - interval '90 minutes'),
             ('test', 'finished', 1, 2, 'x', '{}', 'h', false, now() - interval '130 minutes',
              now() - interval '110 minutes')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (key, _) = api.key(vec![Action::Replays]).await;
    let listed = async |uri: &str| {
        let (status, page) = api.json(uri, Some(&key)).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let listed: Vec<_> = page["replays"]
            .as_array()
            .unwrap()
            .iter()
            .map(|replay| {
                (
                    replay["match_id"].as_i64().unwrap(),
                    replay["kind"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        (listed, page["next_cursor"].clone())
    };
    let (ranked_one, friendly) = ((ranked, "ranked".into()), (matches[1], "friendly".into()));
    let none = Value::Null;
    // As before without asking.
    assert_eq!(
        listed("/api/public/v1/replays").await,
        (vec![(ranked, "ranked".into())], none.clone())
    );
    assert_eq!(
        listed("/api/public/v1/replays?friendly=true").await,
        (vec![friendly.clone(), ranked_one.clone()], none.clone())
    );
    // The next page still has them.
    let (first, cursor) = listed("/api/public/v1/replays?friendly=true&limit=1").await;
    assert_eq!(first, [friendly]);
    let next = format!("/api/public/v1/replays?cursor={}", cursor.as_str().unwrap());
    assert_eq!(listed(&next).await, (vec![ranked_one], none));

    for (at, match_id) in matches.into_iter().enumerate() {
        let (status, _, _) = api
            .send(Api::request(
                &format!("/api/public/v1/replays/{match_id}/1"),
                Some(&key),
            ))
            .await;
        let expected = if at == 1 {
            StatusCode::OK
        } else {
            StatusCode::NOT_FOUND
        };
        assert_eq!(status, expected, "match {at}");
    }
}

#[sqlx::test]
async fn a_download_holds_a_seat_of_the_streams(pool: PgPool) {
    let api = Api::new(pool.clone(), true);
    let games = Games::new(pool.clone()).await;
    let ranked = played(&games, 100, "ranked", 1).await;
    let file = replay("1.2.3", 900, b"first");
    api.keep(ranked, 1, &file, time::Duration::hours(1)).await;
    let (key, _) = api.key(vec![Action::Replays]).await;
    let streams = api.streams.clone().unwrap();
    let uri = format!("/api/public/v1/replays/{ranked}/1");

    // Its length known, and the seat free again once it went.
    let (status, headers, body) = api.send(Api::request(&uri, Some(&key))).await;
    assert_eq!((status, body.len()), (StatusCode::OK, file.len()));
    assert_eq!(headers[header::CONTENT_LENGTH], file.len().to_string());
    assert_eq!(headers[header::CACHE_CONTROL], "private, no-cache");
    assert_eq!(streams.seats.counts().downloads, 0);

    // The server's seats taken: later.
    streams.apply_limits(SeatLimits {
        total: Some(0),
        ..SeatLimits::default()
    });
    let (status, headers, body) = api.send(Api::request(&uri, Some(&key))).await;
    let refused: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        (status, refused["code"].as_str()),
        (StatusCode::TOO_MANY_REQUESTS, Some("server_busy"))
    );
    assert_eq!(headers[header::RETRY_AFTER], "30");

    // An owner stopped the streams: later still.
    streams.apply_limits(SeatLimits::default());
    streams.seats.set_paused(true);
    let (status, headers, body) = api.send(Api::request(&uri, Some(&key))).await;
    let refused: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        (status, refused["code"].as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, Some("streams_stopped"))
    );
    assert_eq!(headers[header::RETRY_AFTER], "300");
    // Unchanged files are still answered.
    let etag = format!(r#""{}""#, hex(&sha2::Sha256::digest(&file)));
    let (status, _, _) = api
        .send(Api::request(&uri, Some(&key)).header(header::IF_NONE_MATCH, &etag))
        .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
}

#[sqlx::test]
async fn a_key_is_refused_over_http_without_its_action_or_once_revoked(pool: PgPool) {
    let api = Api::new(pool.clone(), true);
    let (key, id) = api.key(vec![Action::Replays]).await;
    const LIST: &str = "/api/public/v1/replays";

    // Plain HTTP: straight to the server, or through a proxy that says so.
    let direct = router(pool.clone(), None, None, Arc::default()).layer(MockConnectInfo(
        SocketAddr::from(([198, 51, 100, 9], 40000)),
    ));
    let response = direct
        .oneshot(Api::request(LIST, Some(&key)).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let plain = Request::get(LIST).header(header::AUTHORIZATION, format!("Bearer {key}"));
    let (status, _, body) = api.send(plain).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let problem: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(problem["code"], "https_required", "{problem}");

    // No key, or one the server never made.
    let (status, headers, _) = api.send(Api::request(LIST, None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        headers[header::WWW_AUTHENTICATE],
        r#"Bearer realm="Recharged WFC""#
    );
    assert_eq!(headers[header::CONTENT_TYPE], "application/problem+json");
    let made_up = format!("rwfc_{}", "a".repeat(40));
    let (status, problem) = api.json(LIST, Some(&made_up)).await;
    assert_eq!(
        (status, &problem["code"]),
        (StatusCode::UNAUTHORIZED, &json!("invalid_key"))
    );

    // Revoked: refused, and still noted.
    assert_eq!(
        api_keys::revoke(&pool, id, "owner@example.com")
            .await
            .unwrap(),
        Revoked::Now
    );
    assert_eq!(
        api_keys::revoke(&pool, id, "owner@example.com")
            .await
            .unwrap(),
        Revoked::Before
    );
    let (status, problem) = api.json(LIST, Some(&key)).await;
    assert_eq!(
        (status, &problem["code"]),
        (StatusCode::UNAUTHORIZED, &json!("key_revoked"))
    );
    let keys = api_keys::list(&pool).await.unwrap();
    assert_eq!(keys[0].requests, 1);
    assert_eq!(keys[0].state, KeyState::Revoked);

    // Expired.
    let (key, id) = api.key(vec![Action::Replays]).await;
    sqlx::query!(
        "UPDATE api_keys SET expires_at = now() - interval '1 minute' WHERE api_key_id = $1",
        id
    )
    .execute(&pool)
    .await
    .unwrap();
    let (status, problem) = api.json(LIST, Some(&key)).await;
    assert_eq!(
        (status, &problem["code"]),
        (StatusCode::UNAUTHORIZED, &json!("key_expired"))
    );
}

#[sqlx::test]
async fn a_server_without_replays_has_none_to_give(pool: PgPool) {
    let api = Api::new(pool, false);
    let (key, _) = api.key(vec![Action::Replays]).await;
    for uri in ["/api/public/v1/replays", "/api/public/v1/replays/1/1"] {
        let (status, problem) = api.json(uri, Some(&key)).await;
        assert_eq!(
            (status, &problem["code"]),
            (StatusCode::NOT_FOUND, &json!("no_replays")),
            "{uri}"
        );
    }
    // The description needs no key, nor HTTPS.
    let (status, headers, body) = api.send(Request::get("/api/public/v1/openapi.yaml")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers[header::CONTENT_TYPE],
        "application/yaml; charset=utf-8"
    );
    let text = String::from_utf8(body).unwrap();
    assert!(text.contains(&format!("version: \"{}\"", crate::VERSION)));
}

/// The description names every route of the router, and no other.
#[test]
fn the_description_names_the_routes() {
    let paths: Vec<&str> = OPENAPI
        .lines()
        .filter_map(|line| line.strip_prefix("  /api/"))
        .map(|rest| rest.trim_end_matches(':'))
        .collect();
    assert_eq!(
        paths,
        [
            "public/v1/replays",
            "public/v1/replays/{match_id}/{game}",
            "public/v1/openapi.yaml"
        ]
    );
    assert!(OPENAPI.contains(&format!("maximum: {MAX_LIMIT}")));
    assert!(OPENAPI.contains(&format!("default: {DEFAULT_LIMIT}")));
    assert!(OPENAPI.contains(&format!("{PER_MINUTE} requests a minute")));
}
