//! A test match from the challenge to the result, as two launchers and their
//! games go through it (docs/profiles.md), with GPCM's logins faked.

use std::{net::IpAddr, sync::Arc, time::Duration};

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

use super::{
    Config, DiscordClient,
    parties::{self, Parties},
    router_with, rushes,
    versions::Versions,
};
use crate::{
    accounts,
    activity::Activity,
    gpcm::Gpcm,
    master::Master,
    nas::Tickets,
    pairing::{Pairings, Visible},
};

struct World {
    app: Router,
    gpcm: Arc<Gpcm>,
    master: Arc<Master>,
    pairings: Arc<Pairings>,
    parties: Arc<Parties>,
    versions: Arc<Versions>,
    pool: PgPool,
}

impl World {
    fn new(pool: PgPool) -> Self {
        Self::with_config(
            pool,
            Config::new("http://127.0.0.1:8080", None, true).unwrap(),
        )
    }

    fn with_config(pool: PgPool, config: Config) -> Self {
        let gpcm = Arc::new(Gpcm::new(
            pool.clone(),
            Arc::<Tickets>::default(),
            Arc::<Activity>::default(),
        ));
        let master = Arc::<Master>::default();
        let pairings = Arc::<Pairings>::default();
        let parties = Arc::<Parties>::default();
        let versions = Arc::<Versions>::default();
        let app = router_with(
            pool.clone(),
            gpcm.clone(),
            master.clone(),
            pairings.clone(),
            Arc::default(),
            config,
            parties.clone(),
            versions.clone(),
            None,
        );
        Self {
            app,
            gpcm,
            master,
            pairings,
            parties,
            versions,
            pool,
        }
    }

    async fn send(&self, method: &str, uri: &str, token: &str, body: Value) -> (StatusCode, Value) {
        self.send_from(method, uri, token, None, body).await
    }

    /// A request of the game doing `activity` (the `Recharged-Activity`
    /// header); none is the launcher.
    async fn send_from(
        &self,
        method: &str,
        uri: &str,
        token: &str,
        activity: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value) {
        let activity = activity.map(|activity| ("recharged-activity", activity));
        self.send_with(method, uri, token, activity.as_slice(), body)
            .await
    }

    /// A request with the extra `headers`.
    async fn send_with(
        &self,
        method: &str,
        uri: &str,
        token: &str,
        headers: &[(&str, &str)],
        body: Value,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json");
        if !token.is_empty() {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let body = if body.is_null() {
            Body::empty()
        } else {
            Body::from(body.to_string())
        };
        let response = self
            .app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    /// `lists`, an answer of `GET /api/v1/players` to `token`, with who has
    /// Recharged open as that player would see them under `online`. The
    /// answer names nobody else (docs/profiles.md, "Players"); these tests
    /// look at how a player is listed while their Recharged is open.
    async fn with_online(&self, mut lists: Value, token: &str) -> Value {
        assert!(lists.get("online").is_none(), "{lists}");
        let viewer = super::players::session(&self.pool, token)
            .await
            .unwrap()
            .unwrap();
        let ids: Vec<i64> = sqlx::query_scalar(
            "SELECT player_id FROM players
             WHERE heartbeat_at > now() - make_interval(secs => $2) AND player_id <> $1
             ORDER BY lower(display_name), player_id",
        )
        .bind(viewer)
        .bind(f64::from(super::matches::HEARTBEAT_TIMEOUT_SECS))
        .fetch_all(&self.pool)
        .await
        .unwrap();
        let listed = super::players::listed(&self.pool, viewer, &ids)
            .await
            .unwrap();
        lists["online"] = serde_json::to_value(listed).unwrap();
        lists
    }

    /// The players of `a` and `b` become friends: a friend request and its
    /// accept. Only friends challenge each other (docs/profiles.md,
    /// "Challenges").
    async fn befriend(&self, a: &str, b: &str) {
        let (a_id, b_id) = (self.id_of(a).await, self.id_of(b).await);
        for (token, id) in [(a, b_id), (b, a_id)] {
            let (status, body) = self
                .send("POST", "/api/v1/friends", token, json!({ "player_id": id }))
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
    }

    /// `token`'s player id.
    async fn id_of(&self, token: &str) -> i64 {
        let (_, me) = self.send("GET", "/api/v1/me", token, Value::Null).await;
        me["id"].as_i64().unwrap()
    }

    async fn sign_in(&self, name: &str) -> String {
        let (status, body) = self
            .send("POST", "/api/v1/sign-in/test", "", json!({ "name": name }))
            .await;
        assert_eq!(status, StatusCode::OK);
        body["token"].as_str().unwrap().to_owned()
    }

    /// **Play with a Mii** from the launcher at `address`, which the
    /// server's proxy names.
    async fn mii_sign_in(&self, name: &str, address: &str) -> (StatusCode, Value) {
        self.send_with(
            "POST",
            "/api/v1/sign-in/mii",
            "",
            &[("cf-connecting-ip", address)],
            json!({ "name": name }),
        )
        .await
    }

    /// The port proves its game's WFC login for the player of `token`.
    async fn prove(&self, token: &str, profile_id: i32) -> (StatusCode, Value) {
        self.send(
            "POST",
            "/api/v1/wfc",
            token,
            json!({"profile_id": profile_id, "login_ticket": format!("ticket-{profile_id}")}),
        )
        .await
    }

    /// A console logged in to WFC as a Mii slot of `game`: its profile id.
    async fn wfc_login(&self, user_id: i64, gsbrcd: &str) -> i32 {
        accounts::log_in(&self.pool, user_id).await.unwrap();
        let profile = accounts::profile_login(&self.pool, user_id, gsbrcd, Some("Mii"), "10.0.0.1")
            .await
            .unwrap();
        self.gpcm
            .fake_login(profile.profile_id, "10.0.0.1".parse::<IpAddr>().unwrap());
        profile.profile_id
    }

    /// A request of the game outside a match, where the party's requests
    /// come from.
    async fn game(&self, method: &str, uri: &str, token: &str, body: Value) -> (StatusCode, Value) {
        self.send_from(method, uri, token, Some("game"), body).await
    }

    /// `token`'s player id, with the game in its menus: only there does a
    /// party invite reach the player.
    async fn in_menus(&self, token: &str) -> i64 {
        let (_, me) = self.game("GET", "/api/v1/me", token, Value::Null).await;
        me["id"].as_i64().unwrap()
    }

    /// `token`'s party (docs/profiles.md, "Parties").
    async fn party(&self, token: &str) -> Value {
        let (status, party) = self.game("GET", "/api/v1/party", token, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{party}");
        party
    }

    /// `GET /api/v1/matches/current` of `token`'s game.
    async fn current(&self, token: &str) -> Value {
        let (status, current) = self
            .game("GET", "/api/v1/matches/current", token, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK, "{current}");
        current
    }

    /// `token`'s player invites `player_id` to their party.
    async fn invite(&self, token: &str, player_id: i64) -> (StatusCode, Value) {
        self.game(
            "POST",
            "/api/v1/party/invites",
            token,
            json!({ "player_id": player_id }),
        )
        .await
    }

    /// [`Self::invite`] of a player who is a friend on Discord, by the
    /// inviting player's word.
    async fn invite_discord_friend(&self, token: &str, player_id: i64) -> (StatusCode, Value) {
        self.game(
            "POST",
            "/api/v1/party/invites",
            token,
            json!({ "player_id": player_id, "discord_friend": true }),
        )
        .await
    }

    /// `token`'s player accepts the party invite of `from`.
    async fn join(&self, token: &str, from: i64) -> (StatusCode, Value) {
        let uri = format!("/api/v1/party/invites/{from}/accept");
        self.game("POST", &uri, token, Value::Null).await
    }

    /// The players of `leader` and `member`, friends, make a party of two:
    /// `leader` invites, `member` accepts. The party, as `member` sees it.
    async fn party_up(&self, leader: &str, member: &str) -> Value {
        let leader_id = self.in_menus(leader).await;
        let member_id = self.in_menus(member).await;
        let (status, sent) = self.invite(leader, member_id).await;
        assert_eq!(status, StatusCode::OK, "{sent}");
        let (status, party) = self.join(member, leader_id).await;
        assert_eq!(status, StatusCode::OK, "{party}");
        party
    }

    /// A local player 2 plays with `token`'s player, or no longer.
    async fn guest(&self, token: &str, guest: bool) -> (StatusCode, Value) {
        self.game(
            "PUT",
            "/api/v1/party/guest",
            token,
            json!({ "guest": guest }),
        )
        .await
    }

    /// The player `player_id` closed Recharged two minutes ago.
    async fn closed(&self, player_id: i64) {
        sqlx::query(
            "UPDATE players SET heartbeat_at = now() - interval '2 minutes' WHERE player_id = $1",
        )
        .bind(player_id)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    /// The match `id` ended, as after both reports.
    async fn finished(&self, id: i64) {
        sqlx::query("UPDATE matches SET state = 'finished' WHERE match_id = $1")
            .bind(id)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    /// `token`'s player challenges `opponent` by the first rule set.
    async fn challenge(&self, token: &str, opponent: i64) -> (StatusCode, Value) {
        self.game(
            "POST",
            "/api/v1/matches",
            token,
            json!({"opponent_id": opponent, "rule_set": 1}),
        )
        .await
    }
}

/// Asserts that `answer` refuses with `status` and `code`, and a sentence for
/// the player (docs/profiles.md, "Parties").
#[track_caller]
fn assert_refused(answer: &(StatusCode, Value), status: StatusCode, code: &str) {
    let (got, body) = answer;
    assert_eq!(
        (*got, body["code"].as_str()),
        (status, Some(code)),
        "{body}"
    );
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|error| !error.is_empty()),
        "{body}"
    );
}

/// The player ids of a list of players, or of invites (whom each came from
/// or went to).
fn ids(list: &Value) -> Vec<i64> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            let player = entry.get("from").or_else(|| entry.get("to"));
            player.unwrap_or(entry)["id"].as_i64().unwrap()
        })
        .collect()
}

/// Seconds that run down while a test runs: `value` is `seconds`, or a
/// little less.
#[track_caller]
fn about(value: &Value, seconds: u64) {
    let value = value.as_u64().unwrap();
    assert!(
        (seconds.saturating_sub(5)..=seconds).contains(&value),
        "{value} for {seconds}"
    );
}

/// A player without a party, as they see it.
fn alone(player_id: i64) -> Value {
    json!({"id": 0, "leader": player_id, "members": [], "guest": false,
           "invites": [], "invites_sent": [], "ended": null})
}

fn games(mine: [u32; 2], theirs: [u32; 2]) -> Value {
    json!({ "games": [
        {"my_score": mine[0], "opponent_score": mine[1], "my_captain": "mario",
         "opponent_captain": "bowser", "stadium": "the_palace"},
        {"my_score": theirs[0], "opponent_score": theirs[1], "my_captain": "mario",
         "opponent_captain": "bowser", "stadium": "lava_pit"},
    ]})
}

fn mirrored(report: &Value) -> Value {
    let games: Vec<Value> = report["games"]
        .as_array()
        .unwrap()
        .iter()
        .map(|game| {
            json!({
                "my_score": game["opponent_score"], "opponent_score": game["my_score"],
                "my_captain": game["opponent_captain"], "opponent_captain": game["my_captain"],
                "stadium": game["stadium"],
            })
        })
        .collect();
    json!({ "games": games })
}

#[sqlx::test]
async fn a_test_match_from_challenge_to_result(pool: PgPool) {
    let world = World::new(pool.clone());
    let mario = world.sign_in("Mario").await;
    let bowser = world.sign_in("Bowser").await;
    // Bowser shows a flag, Mario none: the set's RANKED rows show them.
    sqlx::query("UPDATE players SET country = 'DE' WHERE display_name = 'Bowser'")
        .execute(&pool)
        .await
        .unwrap();
    world.befriend(&mario, &bowser).await;

    // Each game logs in to WFC; its port proves the login with the ticket.
    let mario_pid = world.wfc_login(1, "R4QEaaaaaaa").await;
    let bowser_pid = world.wfc_login(2, "R4QEbbbbbbb").await;
    let (status, _) = world
        .send(
            "POST",
            "/api/v1/wfc",
            &mario,
            json!({"profile_id": mario_pid, "login_ticket": "wrong"}),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for (token, pid) in [(&mario, mario_pid), (&bowser, bowser_pid)] {
        let (status, body) = world
            .send(
                "POST",
                "/api/v1/wfc",
                token,
                json!({"profile_id": pid, "login_ticket": format!("ticket-{pid}")}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["game"], "R4QE");
    }
    let (_, me) = world.send("GET", "/api/v1/me", &mario, Value::Null).await;
    assert_eq!(me["wfc"][0]["profile_id"], mario_pid);

    // Mario challenges Bowser by name, with the Competitive rules.
    let (_, rules) = world.send("GET", "/api/v1/rules", "", Value::Null).await;
    let competitive = rules["rule_sets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|set| set["name"] == "Competitive")
        .unwrap()
        .clone();
    let (status, challenge) = world
        .send(
            "POST",
            "/api/v1/matches",
            &mario,
            json!({"opponent": "bowser", "rule_set": competitive["id"]}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{challenge}");
    assert_eq!(challenge["state"], "challenged");
    assert_eq!(challenge["side"], "challenger");
    assert_eq!(challenge["opponent"]["name"], "Bowser");
    assert_eq!(
        (&challenge["opponent"]["country"], &challenge["you_country"]),
        (&json!("DE"), &Value::Null)
    );
    assert_eq!(challenge["rules_hash"], competitive["hash"]);
    let id = challenge["id"].as_i64().unwrap();

    let (_, current) = world
        .send("GET", "/api/v1/matches/current", &bowser, Value::Null)
        .await;
    assert_eq!(current["match"]["id"], id);
    assert_eq!(current["match"]["side"], "challenged");
    assert_eq!(
        current["match"]["opponent"]["wfc"][0]["profile_id"],
        mario_pid
    );
    let (status, accepted) = world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/accept"),
            &bowser,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(accepted["state"], "accepted");

    // Both games say they are ready, with the match's rules: RANKED then
    // finds only the other one.
    let ready = |pid: i32, hash: &Value| json!({"profile_id": pid, "rules_hash": hash});
    let (status, _) = world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/ready"),
            &mario,
            ready(mario_pid, &json!("another hash")),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, answer) = world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/ready"),
            &mario,
            ready(mario_pid, &competitive["hash"]),
        )
        .await;
    assert_eq!(answer["paired"], false);
    assert_eq!(world.pairings.visible_to(mario_pid), Visible::Nobody);
    let (_, answer) = world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/ready"),
            &bowser,
            ready(bowser_pid, &competitive["hash"]),
        )
        .await;
    assert_eq!(answer["paired"], true);
    assert_eq!(
        world.pairings.visible_to(mario_pid),
        Visible::Only(vec![bowser_pid])
    );

    // Bowser's game can't be ready as a profile of somebody else's.
    let (status, _) = world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/ready"),
            &bowser,
            ready(mario_pid, &competitive["hash"]),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Both report the series the same way: Mario won 2-0.
    let report = games([3, 1], [2, 0]);
    let (_, first) = world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/report"),
            &mario,
            report.clone(),
        )
        .await;
    assert_eq!(first["state"], "accepted");
    assert_eq!(first["reported"], true);
    let (_, settled) = world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/report"),
            &bowser,
            mirrored(&report),
        )
        .await;
    assert_eq!(settled["state"], "finished");
    assert_eq!(settled["winner"], "opponent");
    assert_eq!(settled["games"][0]["my_score"], 1);
    assert_eq!(world.pairings.visible_to(mario_pid), Visible::Everyone);

    let (_, current) = world
        .send("GET", "/api/v1/matches/current", &mario, Value::Null)
        .await;
    assert_eq!(current["match"]["winner"], "you");
    assert_eq!(current["match"]["forfeited_by"], Value::Null, "no forfeit");
}

#[sqlx::test]
async fn challenges_need_a_known_opponent(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    for (opponent, status) in [
        ("nobody", StatusCode::NOT_FOUND),
        ("mario", StatusCode::BAD_REQUEST),
    ] {
        let (got, body) = world
            .send(
                "POST",
                "/api/v1/matches",
                &mario,
                json!({"opponent": opponent, "rule_set": 1}),
            )
            .await;
        assert_eq!(got, status, "{opponent}: {body}");
    }
    let (status, _) = world
        .send("GET", "/api/v1/matches/current", "", Value::Null)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (_, current) = world
        .send("GET", "/api/v1/matches/current", &mario, Value::Null)
        .await;
    assert_eq!(current["match"], Value::Null);
    assert_eq!(current["poll_interval"], 5);

    // A player whose Recharged is closed can't be challenged.
    world.sign_in("Luigi").await;
    sqlx::query!("UPDATE players SET heartbeat_at = now() - interval '2 minutes'")
        .execute(&world.pool)
        .await
        .unwrap();
    let (status, body) = world
        .send(
            "POST",
            "/api/v1/matches",
            &mario,
            json!({"opponent": "luigi", "rule_set": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[sqlx::test]
async fn a_challenge_plays_by_rules_of_its_own(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let luigi = world.sign_in("Luigi").await;
    world.befriend(&mario, &luigi).await;
    let daisy = world.sign_in("Daisy").await;
    world.befriend(&mario, &daisy).await;
    world.befriend(&peach, &daisy).await;
    let own = json!({"tweaks": ["fast_terrain"], "limit": "goals", "time": 180, "goals": 7, "games": 5,
                     "stadium": "the_palace", "stadium_cheat": "field_tilt", "powerup_cheat": "shells"});
    // No rules, and rules the game doesn't have, are refused.
    let mut wrong = own.clone();
    wrong["powerup_cheat"] = json!("butterfingers");
    for body in [
        json!({"opponent": "luigi"}),
        json!({"opponent": "luigi", "rules": wrong}),
        json!({"opponent": "luigi", "rules": own, "name": "x".repeat(49)}),
    ] {
        let (status, answer) = world.send("POST", "/api/v1/matches", &mario, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    }
    // The preset's name goes with them; the skill and the cheats left out
    // are the defaults.
    let (status, challenge) = world
        .send(
            "POST",
            "/api/v1/matches",
            &mario,
            json!({"opponent": "luigi", "rules": own, "name": " Palace tilt "}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{challenge}");
    assert_eq!(challenge["rule_set"], "Palace tilt");
    assert_eq!(challenge["rules"]["stadium_cheat"], "field_tilt");
    assert_eq!(challenge["rules"]["powerup_cheat"], "shells");
    assert_eq!(challenge["rules"]["player_cheat"], "none");
    assert_eq!(challenge["rules"]["skill"], "rookie");
    assert_eq!(challenge["rules_hash"].as_str().unwrap().len(), 64);
    // Without a name: Custom.
    let (status, challenge) = world
        .send(
            "POST",
            "/api/v1/matches",
            &peach,
            json!({"opponent": "daisy", "rules": own}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{challenge}");
    assert_eq!(challenge["rule_set"], "Custom");
}

#[sqlx::test]
async fn a_search_leaves_out_players_in_the_games_online_mode(pool: PgPool) {
    let world = World::new(pool);
    // Mario searches; Peach is open to challenges, but her game searches
    // RANKED (DWC's matchmaking), then plays its match.
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let mine = world.wfc_login(1, "R4QEaaaaaaa").await;
    let hers = world.wfc_login(2, "R4QEbbbbbbb").await;
    assert_eq!(world.prove(&mario, mine).await.0, StatusCode::OK);
    assert_eq!(world.prove(&peach, hers).await.0, StatusCode::OK);
    let (status, _) = world
        .send(
            "PUT",
            "/api/v1/me/available",
            &peach,
            json!({"available": true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    world.gpcm.fake_status(hers, 3);
    let rules = json!({"tweaks": [], "limit": "time", "time": 120, "goals": 5, "games": 1,
                       "stadium": "random"});
    let (status, body) = world
        .send(
            "POST",
            "/api/v1/search",
            &mario,
            json!({"rules": rules, "name": "Mine", "game": "R4QE"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["search"]["asked"], 0);
    world.gpcm.fake_status(hers, 2);
    let (_, now) = world
        .send("GET", "/api/v1/matches/current", &mario, Value::Null)
        .await;
    assert_eq!(now["search"]["asked"], 0);

    // Back in the online menu: she is asked.
    world.gpcm.fake_status(hers, 1);
    let (_, now) = world
        .send("GET", "/api/v1/matches/current", &mario, Value::Null)
        .await;
    assert_eq!(now["search"]["asked"], 1);
    assert_eq!(now["match"]["opponent"]["name"], "Peach");
}

#[sqlx::test]
async fn a_stopped_set_keeps_nobody_from_the_next(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let bowser = world.sign_in("Bowser").await;
    let peach = world.sign_in("Peach").await;
    for (a, b) in [(&mario, &bowser), (&peach, &mario), (&peach, &bowser)] {
        world.befriend(a, b).await;
    }
    let post = |path: String, token: &str, body: Value| {
        let world = &world;
        let token = token.to_owned();
        async move { world.send("POST", &path, &token, body).await }
    };
    let challenge = |from: &str, to: &str| {
        let body = json!({"opponent": to, "rule_set": 2});
        post("/api/v1/matches".to_owned(), from, body)
    };

    // Mario and Bowser's set goes; while it goes, nobody can challenge them.
    let (status, set) = challenge(&mario, "bowser").await;
    assert_eq!(status, StatusCode::CREATED, "{set}");
    let id = set["id"].as_i64().unwrap();
    let (_, go) = post(format!("/api/v1/matches/{id}/accept"), &bowser, Value::Null).await;
    assert_eq!(go["stage"], "go");
    assert_eq!(challenge(&peach, "mario").await.0, StatusCode::CONFLICT);

    // Bowser leaves its search (his Ready to play! goes back): the set stops,
    // and keeps neither of them from another one.
    let (_, open) = post(
        format!("/api/v1/matches/{id}/ready-to-play"),
        &bowser,
        json!({"ready": false}),
    )
    .await;
    assert_eq!(open["stage"], "open");
    let (status, next) = challenge(&peach, "mario").await;
    assert_eq!(status, StatusCode::CREATED, "{next}");
    // Mario takes Peach's challenge: the stopped set is called off, for
    // Bowser too, who is free for Peach after her set.
    let next_id = next["id"].as_i64().unwrap();
    let (status, accepted) = post(
        format!("/api/v1/matches/{next_id}/accept"),
        &mario,
        Value::Null,
    )
    .await;
    assert_eq!((status, &accepted["stage"]), (StatusCode::OK, &json!("go")));
    let (_, bowsers) = world
        .send("GET", "/api/v1/matches/current", &bowser, Value::Null)
        .await;
    assert_eq!(
        (&bowsers["match"]["id"], &bowsers["match"]["state"]),
        (&json!(id), &json!("cancelled"))
    );
    let (status, _) = post(
        format!("/api/v1/matches/{next_id}/cancel"),
        &peach,
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // The called-off set has no result, so no rematch: a new challenge plays
    // them again, with its challenger's turn.
    let (status, again) = post(
        format!("/api/v1/matches/{id}/rematch"),
        &bowser,
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    let (status, again) = challenge(&bowser, "mario").await;
    assert_eq!(status, StatusCode::CREATED, "{again}");
    assert_eq!(
        (&again["rematch_of"], &again["first_pick"]),
        (&Value::Null, &json!("you"))
    );
}

#[sqlx::test]
async fn a_set_pairs_players_of_two_versions(pool: PgPool) {
    let world = World::new(pool);
    // Birnen plays the EU game; Mario plays the US game. Recharged plays
    // their match by the European game's rules.
    let mario = world.sign_in("Mario").await;
    let birnen = world.sign_in("Birnen").await;
    let mine = world.wfc_login(1, "R4QEaaaaaaa").await;
    let his = world.wfc_login(2, "R4QPbbbbbbb").await;
    assert_eq!(world.prove(&mario, mine).await.0, StatusCode::OK);
    assert_eq!(world.prove(&birnen, his).await.0, StatusCode::OK);
    world.befriend(&mario, &birnen).await;
    let as_game = |game| [("recharged-game", game)];
    let (status, _) = world
        .send_with(
            "PUT",
            "/api/v1/me/available",
            &birnen,
            &as_game("R4QP"),
            json!({"available": true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // The lists say which game he plays.
    let (_, lists) = world
        .send_with(
            "GET",
            "/api/v1/players",
            &mario,
            &as_game("R4QE"),
            Value::Null,
        )
        .await;
    let lists = world.with_online(lists, &mario).await;
    assert_eq!(lists["online"][0]["game"], "R4QP", "{lists}");

    // A search asks him.
    let rules = json!({"tweaks": [], "limit": "time", "time": 120, "goals": 5, "games": 1,
                       "stadium": "random"});
    let (status, body) = world
        .send_with(
            "POST",
            "/api/v1/search",
            &mario,
            &as_game("R4QE"),
            json!({"rules": rules, "name": "Mine", "game": "R4QE"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["search"]["asked"], 1);
    let (status, _) = world
        .send("DELETE", "/api/v1/search", &mario, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // A challenge goes; accepted, the two games are paired in RANKED.
    let (status, challenge) = world
        .send_with(
            "POST",
            "/api/v1/matches",
            &mario,
            &as_game("R4QE"),
            json!({"opponent": "birnen", "rule_set": 2}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{challenge}");
    let id = challenge["id"].as_i64().unwrap();
    let (status, body) = world
        .send_with(
            "POST",
            &format!("/api/v1/matches/{id}/accept"),
            &birnen,
            &as_game("R4QP"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ready = |pid: i32| json!({"profile_id": pid, "rules_hash": challenge["rules_hash"]});
    let (status, answer) = world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/ready"),
            &mario,
            ready(mine),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["paired"], false);
    let (status, answer) = world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/ready"),
            &birnen,
            ready(his),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["paired"], true);
    assert_eq!(world.pairings.visible_to(mine), Visible::Only(vec![his]));
    assert_eq!(world.pairings.visible_to(his), Visible::Only(vec![mine]));
}

#[sqlx::test]
async fn a_search_asks_players_open_to_challenges(pool: PgPool) {
    let world = World::new(pool);
    // Mario searches; Peach and Luigi are open to challenges and play the
    // US game; Daisy isn't open; Wario is, with the European game, and is
    // asked as well.
    let names = ["Mario", "Peach", "Luigi", "Daisy", "Wario"];
    let mut tokens = Vec::new();
    for (n, name) in names.iter().enumerate() {
        let token = world.sign_in(name).await;
        let game = if *name == "Wario" {
            "R4QPwwwwwww"
        } else {
            "R4QEaaaaaaa"
        };
        let pid = world.wfc_login(n as i64 + 1, game).await;
        let (status, body) = world
            .send(
                "POST",
                "/api/v1/wfc",
                &token,
                json!({"profile_id": pid, "login_ticket": format!("ticket-{pid}")}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        if *name != "Mario" && *name != "Daisy" {
            let (status, _) = world
                .send(
                    "PUT",
                    "/api/v1/me/available",
                    &token,
                    json!({"available": true}),
                )
                .await;
            assert_eq!(status, StatusCode::OK);
        }
        tokens.push(token);
    }
    let mario = &tokens[0];
    let token_of = |name: &str| tokens[names.iter().position(|n| *n == name).unwrap()].clone();
    let own = json!({"tweaks": [], "limit": "time", "time": 120, "goals": 5, "games": 1,
                     "stadium": "the_palace", "powerup_cheat": "shells"});

    // A game id that isn't one is refused.
    let (status, _) = world
        .send(
            "POST",
            "/api/v1/search",
            mario,
            json!({"rules": own, "game": "R4"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = world
        .send(
            "POST",
            "/api/v1/search",
            mario,
            json!({"rules": own, "name": "Palace", "game": "R4QE"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["search"]["rule_set"], "Palace");
    assert_eq!(body["search"]["asked"], 1);

    // The first player asked: a random challenge by Mario's rules.
    let current = |token: String| {
        let world = &world;
        async move {
            world
                .send("GET", "/api/v1/matches/current", &token, Value::Null)
                .await
                .1
        }
    };
    let mut now = current(mario.clone()).await;
    assert_eq!(now["search"]["asked"], 1);
    assert_eq!(now["match"]["random"], true);
    assert_eq!(now["match"]["state"], "challenged");
    assert_eq!(now["match"]["rule_set"], "Palace");
    assert_eq!(now["match"]["rules"]["powerup_cheat"], "shells");
    let first = now["match"]["opponent"]["name"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut asked = vec![first];

    // They decline: another one is asked, until all three were.
    for count in 2..=3 {
        let id = now["match"]["id"].as_i64().unwrap();
        let (status, _) = world
            .send(
                "POST",
                &format!("/api/v1/matches/{id}/decline"),
                &token_of(asked.last().unwrap()),
                Value::Null,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        now = current(mario.clone()).await;
        assert_eq!(now["search"]["asked"], count);
        asked.push(
            now["match"]["opponent"]["name"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    asked.sort();
    assert_eq!(asked, ["Luigi", "Peach", "Wario"]);
    let id = now["match"]["id"].as_i64().unwrap();

    // No answer in time: nobody left to ask (Daisy isn't open), the search
    // waits.
    sqlx::query!(
        "UPDATE matches SET created_at = now() - interval '1 minute' WHERE match_id = $1",
        id
    )
    .execute(&world.pool)
    .await
    .unwrap();
    let now = current(mario.clone()).await;
    let state = sqlx::query_scalar!("SELECT state FROM matches WHERE match_id = $1", id)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(state, "expired");
    assert_eq!(now["search"]["asked"], 3);
    assert_ne!(now["match"]["state"], "challenged");

    // Stop, and search again: a challenge again, which its player accepts:
    // the set goes on, the search ends.
    let (status, _) = world
        .send("DELETE", "/api/v1/search", mario, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(current(mario.clone()).await["search"], Value::Null);
    world
        .send(
            "POST",
            "/api/v1/search",
            mario,
            json!({"rules": own, "name": "Palace", "game": "R4QE"}),
        )
        .await;
    let now = current(mario.clone()).await;
    let asked = now["match"]["opponent"]["name"]
        .as_str()
        .unwrap()
        .to_owned();
    let id = now["match"]["id"].as_i64().unwrap();
    let (status, _) = world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/accept"),
            &token_of(&asked),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let now = current(mario.clone()).await;
    assert_eq!(now["match"]["state"], "accepted");
    assert_eq!(now["search"], Value::Null);
    // With a set to play, no search.
    let (status, _) = world
        .send(
            "POST",
            "/api/v1/search",
            mario,
            json!({"rules": own, "game": "R4QE"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[sqlx::test]
async fn a_set_from_the_lobby_to_a_rematch(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let bowser = world.sign_in("Bowser").await;
    world.befriend(&mario, &bowser).await;

    // The lobby: Bowser has Recharged open; Mario challenges him from the
    // list, by his player id.
    let (status, lists) = world
        .send("GET", "/api/v1/players", &mario, Value::Null)
        .await;
    let lists = world.with_online(lists, &mario).await;
    assert_eq!(status, StatusCode::OK);
    let online = lists["online"].as_array().unwrap();
    assert_eq!(online.len(), 1);
    assert_eq!(online[0]["name"], "Bowser");
    assert_eq!(
        (&online[0]["online"], &online[0]["busy"]),
        (&json!(true), &json!(false))
    );
    let (_, me) = world.send("GET", "/api/v1/me", &mario, Value::Null).await;
    assert_eq!(me["discord_id"], Value::Null);
    let (status, challenge) = world
        .send(
            "POST",
            "/api/v1/matches",
            &mario,
            json!({"opponent_id": online[0]["id"], "rule_set": 2}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{challenge}");
    assert_eq!(challenge["stage"], "invited");
    let id = challenge["id"].as_i64().unwrap();
    let post = |path: String, token: &str, body: Value| {
        let world = &world;
        let token = token.to_owned();
        async move { world.send("POST", &path, &token, body).await }
    };
    assert_eq!(challenge["you_ready"], json!(true));
    // The challenger picked the stadium and drafts first.
    assert_eq!(challenge["first_pick"], "you");

    // The accept is Bowser's Ready to play!, the challenge was Mario's: go.
    let (status, go) = post(format!("/api/v1/matches/{id}/accept"), &bowser, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{go}");
    assert_eq!(go["first_pick"], "opponent");
    assert_eq!(
        (&go["stage"], &go["you_ready"], &go["opponent_ready"]),
        (&json!("go"), &json!(true), &json!(true))
    );
    assert!(go["go_at"].is_i64());
    // Taken back and pressed again: open, then go.
    let (_, open) = post(
        format!("/api/v1/matches/{id}/ready-to-play"),
        &mario,
        json!({"ready": false}),
    )
    .await;
    assert_eq!(
        (&open["stage"], &open["you_ready"], &open["opponent_ready"]),
        (&json!("open"), &json!(false), &json!(true))
    );
    let (_, go) = post(
        format!("/api/v1/matches/{id}/ready-to-play"),
        &mario,
        json!({"ready": true}),
    )
    .await;
    assert_eq!(go["stage"], "go");
    let (_, current) = world
        .send("GET", "/api/v1/matches/current", &bowser, Value::Null)
        .await;
    assert_eq!(
        (&current["match"]["stage"], &current["poll_interval"]),
        (&json!("go"), &json!(2))
    );

    // The games log in, prove it and meet: playing.
    for (token, user, gsbrcd) in [(&mario, 1, "R4QEaaaaaaa"), (&bowser, 2, "R4QEbbbbbbb")] {
        let pid = world.wfc_login(user, gsbrcd).await;
        post(
            "/api/v1/wfc".into(),
            token,
            json!({"profile_id": pid, "login_ticket": format!("ticket-{pid}")}),
        )
        .await;
        let (status, ready) = post(
            format!("/api/v1/matches/{id}/ready"),
            token,
            json!({"profile_id": pid, "rules_hash": go["rules_hash"]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{ready}");
    }
    let (_, current) = world
        .send("GET", "/api/v1/matches/current", &mario, Value::Null)
        .await;
    assert_eq!(current["match"]["stage"], "playing");
    assert_eq!(current["match"]["state"], "accepted");

    // Both report the same series; then both ask for a rematch.
    let report = games([2, 1], [3, 0]);
    post(
        format!("/api/v1/matches/{id}/report"),
        &mario,
        report.clone(),
    )
    .await;
    let (_, finished) = post(
        format!("/api/v1/matches/{id}/report"),
        &bowser,
        mirrored(&report),
    )
    .await;
    assert_eq!(finished["stage"], "finished");
    // The rematch is Bowser's turn: he picks its stadium, and drafts first.
    let (_, offered) = post(
        format!("/api/v1/matches/{id}/rematch"),
        &bowser,
        json!({"stadium": "the_palace"}),
    )
    .await;
    assert_eq!(
        (
            &offered["stage"],
            &offered["rematch_of"],
            &offered["first_pick"]
        ),
        (&json!("invited"), &json!(id), &json!("you"))
    );
    assert_eq!(offered["rules"]["stadium"], "the_palace");
    let (status, refused) = post(
        format!("/api/v1/matches/{id}/rematch"),
        &mario,
        json!({"stadium": "crater_field"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    let (_, again) = post(format!("/api/v1/matches/{id}/rematch"), &mario, json!({})).await;
    assert_eq!(
        (&again["id"], &again["stage"], &again["first_pick"]),
        (&offered["id"], &json!("go"), &json!("opponent"))
    );
    assert_eq!(again["rules"]["stadium"], "the_palace");
    let (_, lists) = world
        .send("GET", "/api/v1/players", &mario, Value::Null)
        .await;
    let lists = world.with_online(lists, &mario).await;
    assert_eq!(lists["recent"][0]["name"], "Bowser");
    assert_eq!(lists["online"][0]["busy"], true);

    // Bowser closes Recharged: the set ends for Mario.
    let bowser_id = again["opponent"]["id"].as_i64().unwrap();
    sqlx::query!(
        "UPDATE players SET heartbeat_at = now() - interval '2 minutes' WHERE player_id = $1",
        bowser_id,
    )
    .execute(&world.pool)
    .await
    .unwrap();
    let (_, current) = world
        .send("GET", "/api/v1/matches/current", &mario, Value::Null)
        .await;
    assert_eq!(
        (&current["match"]["stage"], &current["match"]["reason"]),
        (&json!("dissolved"), &json!("dissolved"))
    );
}

#[sqlx::test]
async fn a_set_lasts_while_its_games_call(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let bowser = world.sign_in("Bowser").await;
    world.befriend(&mario, &bowser).await;
    let (_, challenge) = world
        .send(
            "POST",
            "/api/v1/matches",
            &mario,
            json!({"opponent": "bowser", "rule_set": 2}),
        )
        .await;
    let id = challenge["id"].as_i64().unwrap();
    let (_, go) = world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/accept"),
            &bowser,
            Value::Null,
        )
        .await;
    assert_eq!(go["stage"], "go");
    let mut pids = Vec::new();
    for (token, user, gsbrcd) in [(&mario, 1, "R4QEaaaaaaa"), (&bowser, 2, "R4QEbbbbbbb")] {
        let pid = world.wfc_login(user, gsbrcd).await;
        world
            .send(
                "POST",
                "/api/v1/wfc",
                token,
                json!({"profile_id": pid, "login_ticket": format!("ticket-{pid}")}),
            )
            .await;
        pids.push(pid);
    }
    let ready = async |world: &World, token: &str, pid: i32| {
        let body = json!({"profile_id": pid, "rules_hash": go["rules_hash"]});
        world
            .send("POST", &format!("/api/v1/matches/{id}/ready"), token, body)
            .await
    };
    let stage = async |world: &World, token: &str| {
        let (_, current) = world
            .send("GET", "/api/v1/matches/current", token, Value::Null)
            .await;
        current["match"]["stage"].clone()
    };

    // Mario's game says it is ready, then his Ready to play! is taken back:
    // Bowser's game doesn't pair with it until it says so again.
    let (_, answer) = ready(&world, &mario, pids[0]).await;
    assert_eq!(answer["paired"], false);
    let (_, open) = world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/ready-to-play"),
            &mario,
            json!({"ready": false}),
        )
        .await;
    assert_eq!(open["stage"], "open");
    let (_, answer) = ready(&world, &bowser, pids[1]).await;
    assert_eq!(answer["paired"], false);
    assert_eq!(stage(&world, &bowser).await, "open");
    let (_, answer) = ready(&world, &mario, pids[0]).await;
    assert_eq!(answer["paired"], true);
    assert_eq!(stage(&world, &bowser).await, "playing");

    // The server restarts during the match: the games' GPCM logins are gone,
    // so their ready calls are refused, but they still play the set.
    let restarted = World::new(world.pool.clone());
    sqlx::query!(
        "UPDATE matches SET home_game_ready_at = now() - interval '61 seconds',
                            away_game_ready_at = now() - interval '61 seconds'
         WHERE match_id = $1",
        id,
    )
    .execute(&world.pool)
    .await
    .unwrap();
    for (token, pid) in [(&mario, pids[0]), (&bowser, pids[1])] {
        let (status, refused) = ready(&restarted, token, pid).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    }
    assert_eq!(stage(&restarted, &mario).await, "playing");

    // Bowser's game stops calling, Mario's goes on: the set was broken off,
    // though both still have Recharged open.
    sqlx::query!(
        "UPDATE matches SET away_game_ready_at = now() - interval '61 seconds'
         WHERE match_id = $1",
        id,
    )
    .execute(&world.pool)
    .await
    .unwrap();
    ready(&restarted, &mario, pids[0]).await;
    let (_, current) = restarted
        .send("GET", "/api/v1/matches/current", &bowser, Value::Null)
        .await;
    assert_eq!(
        (&current["match"]["stage"], &current["match"]["reason"]),
        (&json!("dissolved"), &json!("dissolved"))
    );
}

#[sqlx::test]
async fn friends_who_keep_each_other_chat(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let luigi = world.sign_in("Luigi").await;
    let peach = world.sign_in("Peach").await;
    let id_of = |name: &'static str| {
        let world = &world;
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT player_id FROM player_identities WHERE lower(username) = $1",
            )
            .bind(name)
            .fetch_one(&world.pool)
            .await
            .unwrap()
        }
    };
    let (luigi_id, peach_id, mario_id) = (
        id_of("luigi").await,
        id_of("peach").await,
        id_of("mario").await,
    );
    let write = |token: &str, to: i64, body: &str| {
        let (world, token, body) = (&world, token.to_owned(), body.to_owned());
        async move {
            world
                .send(
                    "POST",
                    &format!("/api/v1/chat/{to}"),
                    &token,
                    json!({ "body": body }),
                )
                .await
        }
    };

    // Each keeps the other, so they can write.
    for (token, name) in [(&mario, "luigi"), (&luigi, "mario")] {
        let (status, added) = world
            .send("POST", "/api/v1/friends", token, json!({ "name": name }))
            .await;
        assert_eq!(status, StatusCode::OK, "{added}");
    }
    let (status, sent) = write(&mario, luigi_id, "  good game?\nrematch!  ").await;
    assert_eq!(status, StatusCode::CREATED, "{sent}");
    assert_eq!(sent["body"], "good game? rematch!");
    assert_eq!(sent["mine"], json!(true));

    // Luigi sees it unread in the list, then reads it.
    let (_, lists) = world
        .send("GET", "/api/v1/players", &luigi, Value::Null)
        .await;
    let marios = &lists["friends"][0];
    assert_eq!(
        (&marios["name"], &marios["chat"], &marios["unread"]),
        (&json!("Mario"), &json!(true), &json!(1))
    );
    let (status, chat) = world
        .send(
            "GET",
            &format!("/api/v1/chat/{mario_id}"),
            &luigi,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{chat}");
    assert_eq!(chat["can_send"], json!(true));
    assert_eq!(chat["messages"][0]["body"], "good game? rematch!");
    assert_eq!(chat["messages"][0]["mine"], json!(false));
    let (_, lists) = world
        .send("GET", "/api/v1/players", &luigi, Value::Null)
        .await;
    assert_eq!(lists["friends"][0]["unread"], json!(0));
    let (status, reply) = write(&luigi, mario_id, "sure").await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let after = sent["id"].as_i64().unwrap();
    let (_, newer) = world
        .send(
            "GET",
            &format!("/api/v1/chat/{luigi_id}?after={after}"),
            &mario,
            Value::Null,
        )
        .await;
    assert_eq!(newer["messages"].as_array().unwrap().len(), 1);
    assert_eq!(newer["messages"][0]["body"], "sure");

    // Empty and too long are refused.
    assert_eq!(
        write(&mario, luigi_id, " \n ").await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        write(&mario, luigi_id, &"x".repeat(301)).await.0,
        StatusCode::BAD_REQUEST
    );

    // Only friends who keep each other: Mario keeps Peach, not she him.
    world
        .send("POST", "/api/v1/friends", &mario, json!({"name": "peach"}))
        .await;
    let (status, refused) = write(&mario, peach_id, "hello").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    world
        .send("POST", "/api/v1/friends", &peach, json!({"name": "mario"}))
        .await;
    assert_eq!(
        write(&mario, peach_id, "hello").await.0,
        StatusCode::CREATED
    );

    // At most 20 a minute.
    for _ in 0..18 {
        assert_eq!(write(&mario, peach_id, "spam").await.0, StatusCode::CREATED);
    }
    assert_eq!(
        write(&mario, peach_id, "spam").await.0,
        StatusCode::TOO_MANY_REQUESTS
    );

    // Taken off the list: no more writing.
    world
        .send(
            "DELETE",
            &format!("/api/v1/friends/{mario_id}"),
            &luigi,
            Value::Null,
        )
        .await;
    let (_, chat) = world
        .send(
            "GET",
            &format!("/api/v1/chat/{mario_id}"),
            &luigi,
            Value::Null,
        )
        .await;
    assert_eq!(chat["can_send"], json!(false));
    assert_eq!(
        write(&luigi, mario_id, "bye").await.0,
        StatusCode::FORBIDDEN
    );
}

#[sqlx::test]
async fn a_match_in_the_game_shows_and_keeps_challenges_away(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let luigi = world.sign_in("Luigi").await;
    world.befriend(&mario, &luigi).await;
    let activity_of_luigi = || async {
        let (_, lists) = world
            .send("GET", "/api/v1/players", &mario, Value::Null)
            .await;
        let lists = world.with_online(lists, &mario).await;
        lists["online"][0]["activity"].clone()
    };
    let challenge = || {
        world.send(
            "POST",
            "/api/v1/matches",
            &mario,
            json!({"opponent": "luigi", "rule_set": 1}),
        )
    };
    assert_eq!(activity_of_luigi().await, json!("launcher"));

    // Luigi's game starts a match: shown at once, and no challenge reaches it.
    world
        .send_from(
            "GET",
            "/api/v1/matches/current",
            &luigi,
            Some("game"),
            Value::Null,
        )
        .await;
    assert_eq!(activity_of_luigi().await, json!("game"));
    world
        .send_from(
            "GET",
            "/api/v1/matches/current",
            &luigi,
            Some("match"),
            Value::Null,
        )
        .await;
    assert_eq!(activity_of_luigi().await, json!("match"));
    let match_of_luigi = || async {
        let (_, lists) = world
            .send("GET", "/api/v1/players", &mario, Value::Null)
            .await;
        let lists = world.with_online(lists, &mario).await;
        lists["online"][0]["match"].clone()
    };
    // A game before 1.2.1 doesn't say which kind; a newer one does, and
    // a kind this server doesn't know is none.
    assert_eq!(match_of_luigi().await, Value::Null);
    for (kind, shown) in [
        ("cpu", json!("cpu")),
        ("ranked", json!("ranked")),
        ("golf", Value::Null),
    ] {
        world
            .send_with(
                "GET",
                "/api/v1/matches/current",
                &luigi,
                &[("recharged-activity", "match"), ("recharged-match", kind)],
                Value::Null,
            )
            .await;
        assert_eq!(match_of_luigi().await, shown, "{kind}");
    }
    let (status, refused) = challenge().await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"], "that player is playing a match right now");

    // Back in the game's menus, Luigi can be challenged again.
    world
        .send_from(
            "GET",
            "/api/v1/matches/current",
            &luigi,
            Some("game"),
            Value::Null,
        )
        .await;
    assert_eq!(match_of_luigi().await, Value::Null);
    let (status, created) = challenge().await;
    assert_eq!(status, StatusCode::CREATED, "{created}");

    // A closed Recharged has no activity.
    sqlx::query("UPDATE players SET heartbeat_at = now() - interval '2 minutes'")
        .execute(&world.pool)
        .await
        .unwrap();
    let (_, lists) = world
        .send("GET", "/api/v1/players", &mario, Value::Null)
        .await;
    assert_eq!(lists["friends"][0]["activity"], Value::Null);
}

#[sqlx::test]
async fn the_lists_show_a_players_screens_search_and_set(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let luigi = world.sign_in("Luigi").await;
    world.befriend(&mario, &luigi).await;
    let luigi_for_mario = || async {
        let (_, lists) = world
            .send("GET", "/api/v1/players", &mario, Value::Null)
            .await;
        let lists = world.with_online(lists, &mario).await;
        lists["online"][0].clone()
    };
    let luigi_says = |headers: &'static [(&'static str, &'static str)]| {
        world.send_with(
            "GET",
            "/api/v1/matches/current",
            &luigi,
            headers,
            Value::Null,
        )
    };
    let shown = luigi_for_mario().await;
    assert_eq!(
        (&shown["screen"], &shown["searching"], &shown["set"]),
        (&Value::Null, &json!(false), &Value::Null)
    );

    // Luigi's game says its screens; one this server doesn't know is none,
    // and the launcher shows none of the game's.
    luigi_says(&[
        ("recharged-activity", "game"),
        ("recharged-screen", "domination"),
    ])
    .await;
    assert_eq!(luigi_for_mario().await["screen"], "domination");
    luigi_says(&[
        ("recharged-activity", "game"),
        ("recharged-screen", "cup_team"),
    ])
    .await;
    assert_eq!(luigi_for_mario().await["screen"], "cup_team");
    luigi_says(&[("recharged-activity", "game"), ("recharged-screen", "golf")]).await;
    assert_eq!(luigi_for_mario().await["screen"], Value::Null);
    luigi_says(&[("recharged-screen", "draft")]).await;
    assert_eq!(luigi_for_mario().await["screen"], Value::Null);

    // Mario challenges Luigi: each list shows the set from that player's side.
    let (status, challenge) = world
        .send(
            "POST",
            "/api/v1/matches",
            &mario,
            json!({"opponent": "luigi", "rule_set": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{challenge}");
    let id = challenge["id"].as_i64().unwrap();
    let set = luigi_for_mario().await["set"].clone();
    assert_eq!(
        (&set["stage"], &set["challenger"], &set["opponent"]),
        (&json!("invited"), &json!(false), &json!("Mario"))
    );
    assert_eq!(set["games"], challenge["rules"]["games"]);
    assert_eq!(set["game"], Value::Null);
    let (_, lists) = world
        .send("GET", "/api/v1/players", &luigi, Value::Null)
        .await;
    let lists = world.with_online(lists, &luigi).await;
    let set = &lists["online"][0]["set"];
    assert_eq!(
        (&set["stage"], &set["challenger"], &set["opponent"]),
        (&json!("invited"), &json!(true), &json!("Luigi"))
    );

    // The accept makes the set go; Luigi's game says which game of the
    // series it plays (a game the series can't have is none).
    let (status, _) = world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/accept"),
            &luigi,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(luigi_for_mario().await["set"]["stage"], "go");
    luigi_says(&[("recharged-activity", "match"), ("recharged-set-game", "2")]).await;
    assert_eq!(luigi_for_mario().await["set"]["game"], 2);
    luigi_says(&[("recharged-activity", "game"), ("recharged-set-game", "9")]).await;
    assert_eq!(luigi_for_mario().await["set"]["game"], Value::Null);

    // Ready to play! taken back: the set waits for it again.
    let (status, _) = world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/ready-to-play"),
            &luigi,
            json!({"ready": false}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(luigi_for_mario().await["set"]["stage"], "open");

    // A search for a random opponent shows too.
    let peach = world.sign_in("Peach").await;
    let rules = json!({"tweaks": [], "limit": "time", "time": 120, "goals": 5, "games": 1,
                       "stadium": "random"});
    let (status, body) = world
        .send(
            "POST",
            "/api/v1/search",
            &peach,
            json!({"rules": rules, "name": "Mine", "game": "R4QE"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, lists) = world
        .send("GET", "/api/v1/players", &mario, Value::Null)
        .await;
    let lists = world.with_online(lists, &mario).await;
    let peach_listed = lists["online"]
        .as_array()
        .unwrap()
        .iter()
        .find(|player| player["name"] == "Peach")
        .unwrap();
    assert_eq!(peach_listed["searching"], true);
    assert_eq!(luigi_for_mario().await["searching"], false);
}

/// Friends (docs/profiles.md, "Friends"): a request waits for the other's
/// answer; accepted, the two are friends of each other until either removes
/// the other. Playing someone makes no friend.
#[sqlx::test]
async fn friends_are_asked_and_follow_the_player(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let luigi = world.sign_in("Luigi").await;
    let peach = world.sign_in("Peach").await;
    let (mario_id, luigi_id, peach_id) = (
        world.id_of(&mario).await,
        world.id_of(&luigi).await,
        world.id_of(&peach).await,
    );
    let lists = |token: String| {
        let world = &world;
        async move {
            let (status, lists) = world
                .send("GET", "/api/v1/players", &token, Value::Null)
                .await;
            assert_eq!(status, StatusCode::OK, "{lists}");
            lists
        }
    };
    let names = |list: &Value| -> Vec<String> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|friend| friend["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let befriend = async |token: &str, body: Value| {
        let (status, answer) = world.send("POST", "/api/v1/friends", token, body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        answer
    };
    let unfriend = async |token: &str, id: i64| {
        let (status, answer) = world
            .send(
                "DELETE",
                &format!("/api/v1/friends/{id}"),
                token,
                Value::Null,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        answer
    };
    let challenge = async |from: &str, to: &str| {
        let body = json!({"opponent": to, "rule_set": 1});
        world.send("POST", "/api/v1/matches", from, body).await
    };
    let marios = lists(mario.clone()).await;
    for list in ["friends", "requests", "requests_sent"] {
        assert_eq!(marios[list], json!([]), "{list}");
    }

    // Mario asks Luigi by name: a request, no friend yet, and no challenge.
    let sent = befriend(&mario, json!({"name": "luigi"})).await;
    assert_eq!(sent["friends"], json!([]));
    assert_eq!(names(&sent["requests_sent"]), ["Luigi"]);
    assert_eq!(sent["requests_sent"][0]["request"], "sent");
    assert_eq!(sent["requests_sent"][0]["friend"], json!(false));
    let again = befriend(&mario, json!({ "player_id": luigi_id })).await;
    assert_eq!(again, sent);
    let luigis = lists(luigi.clone()).await;
    assert_eq!(luigis["friends"], json!([]));
    assert_eq!(names(&luigis["requests"]), ["Mario"]);
    assert_eq!(luigis["requests"][0]["request"], "received");
    assert_eq!(challenge(&mario, "luigi").await.0, StatusCode::CONFLICT);

    // Luigi accepts: friends of each other, who challenge each other.
    let accepted = befriend(&luigi, json!({ "player_id": mario_id })).await;
    assert_eq!(names(&accepted["friends"]), ["Mario"]);
    assert_eq!(accepted["requests"], json!([]));
    let (status, set) = challenge(&mario, "luigi").await;
    assert_eq!(status, StatusCode::CREATED, "{set}");
    let id = set["id"].as_i64().unwrap();
    world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/accept"),
            &luigi,
            Value::Null,
        )
        .await;
    let luigis = lists(luigi.clone()).await;
    let mario_for_luigi = &luigis["friends"][0];
    assert_eq!(
        (
            &mario_for_luigi["online"],
            &mario_for_luigi["busy"],
            &mario_for_luigi["friend"],
            &mario_for_luigi["chat"],
            &mario_for_luigi["request"],
        ),
        (
            &json!(true),
            &json!(true),
            &json!(true),
            &json!(true),
            &Value::Null
        )
    );
    assert!(mario_for_luigi["last_online"].as_i64().unwrap() > 0);
    // The set made no friend of Peach, nor anything between Mario and her.
    assert_eq!(lists(peach.clone()).await["requests"], json!([]));

    // Luigi asks Peach: declined, gone for both; asked again and taken back,
    // gone too.
    befriend(&luigi, json!({ "player_id": peach_id })).await;
    assert_eq!(names(&lists(peach.clone()).await["requests"]), ["Luigi"]);
    let declined = unfriend(&peach, luigi_id).await;
    assert_eq!(declined["requests"], json!([]));
    assert_eq!(lists(luigi.clone()).await["requests_sent"], json!([]));
    befriend(&luigi, json!({ "player_id": peach_id })).await;
    let withdrawn = unfriend(&luigi, peach_id).await;
    assert_eq!(withdrawn["requests_sent"], json!([]));
    assert_eq!(lists(peach.clone()).await["requests"], json!([]));

    // Mario and Peach ask each other: the second request accepts the first.
    befriend(&peach, json!({"name": "MARIO"})).await;
    let both = befriend(&mario, json!({ "player_id": peach_id })).await;
    assert_eq!(names(&both["friends"]), ["Luigi", "Peach"]);
    assert_eq!(names(&lists(peach.clone()).await["friends"]), ["Mario"]);

    // Online friends first by name, the others by when they were last online.
    sqlx::query(
        "UPDATE players SET heartbeat_at = now() - interval '3 hours' WHERE player_id = $1",
    )
    .bind(luigi_id)
    .execute(&world.pool)
    .await
    .unwrap();
    let marios = lists(mario.clone()).await;
    assert_eq!(names(&marios["friends"]), ["Peach", "Luigi"]);
    assert_eq!(marios["friends"][1]["online"], json!(false));

    // Nobody adds themselves or an unknown name.
    for (body, expected) in [
        (json!({"name": "mario"}), StatusCode::BAD_REQUEST),
        (json!({"name": "wario"}), StatusCode::NOT_FOUND),
        (json!({}), StatusCode::BAD_REQUEST),
    ] {
        let (status, answer) = world.send("POST", "/api/v1/friends", &mario, body).await;
        assert_eq!(status, expected, "{answer}");
    }

    // Removing a friend: gone for both, and gone again is no error.
    for _ in 0..2 {
        let removed = unfriend(&mario, peach_id).await;
        assert_eq!(names(&removed["friends"]), ["Luigi"]);
    }
    assert_eq!(lists(peach.clone()).await["friends"], json!([]));
    let (status, _) = world
        .send(
            "POST",
            "/api/v1/friends",
            "",
            json!({ "player_id": peach_id }),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test]
async fn a_player_without_discord_plays_by_its_mii(pool: PgPool) {
    let world = World::new(pool);
    let (_, server) = world.send("GET", "/api/v1/server", "", Value::Null).await;
    assert_eq!(server["sign_in"]["mii"], true);
    // A server without Discord sign-in can't ask RANKED for it.
    assert_eq!(server["ranked_needs_discord"], false);

    for name in ["", "   ", &"x".repeat(33), "two\nlines"] {
        let (status, body) = world.mii_sign_in(name, "198.51.100.1").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name:?}: {body}");
    }
    let (status, signed_in) = world.mii_sign_in("  Nelly ☆ ", "198.51.100.1").await;
    assert_eq!(status, StatusCode::OK, "{signed_in}");
    assert_eq!(signed_in["status"], "signed_in");
    let player = &signed_in["player"];
    assert_eq!(player["name"], "Nelly ☆");
    assert_eq!(player["account"], "mii");
    assert_eq!(
        (&player["discord"], &player["test"], &player["friend_code"]),
        (&Value::Null, &json!(false), &Value::Null)
    );
    let nelly_id = player["id"].as_i64().unwrap();
    let nelly = signed_in["token"].as_str().unwrap().to_owned();
    let (_, me) = world.send("GET", "/api/v1/me", &nelly, Value::Null).await;
    assert_eq!(
        (&me["account"], &me["discord_id"], &me["wfc"]),
        (&json!("mii"), &Value::Null, &json!([]))
    );

    // Nelly's game logs in to WFC: both profiles identify her from now on,
    // her friend code is the one she played with last.
    let first = world.wfc_login(1, "R4QEaaaaaaa").await;
    let second = world.wfc_login(2, "R4QPaaaaaaa").await;
    for pid in [second, first] {
        let (status, body) = world.prove(&nelly, pid).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let first_code = accounts::friend_code(first, "R4QE");
    let (_, me) = world.send("GET", "/api/v1/me", &nelly, Value::Null).await;
    assert_eq!(me["friend_code"], first_code.as_str());
    assert_eq!(me["wfc"].as_array().unwrap().len(), 2);

    // Others see her as a Mii player with that friend code, and challenge
    // her by id: her name is no Discord username.
    let mario = world.sign_in("Mario").await;
    world.befriend(&mario, &nelly).await;
    let mario_pid = world.wfc_login(3, "R4QEbbbbbbb").await;
    world.prove(&mario, mario_pid).await;
    let (_, me) = world.send("GET", "/api/v1/me", &mario, Value::Null).await;
    assert_eq!(
        (&me["account"], &me["friend_code"]),
        (
            &json!("test"),
            &json!(accounts::friend_code(mario_pid, "R4QE"))
        )
    );
    let (_, lists) = world
        .send("GET", "/api/v1/players", &mario, Value::Null)
        .await;
    let lists = world.with_online(lists, &mario).await;
    let online = &lists["online"][0];
    assert_eq!(online["id"], nelly_id);
    assert_eq!(
        (&online["account"], &online["friend_code"]),
        (&json!("mii"), &json!(first_code))
    );
    let (status, _) = world
        .send(
            "POST",
            "/api/v1/matches",
            &mario,
            json!({"opponent": "Nelly ☆", "rule_set": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, challenge) = world
        .send(
            "POST",
            "/api/v1/matches",
            &mario,
            json!({"opponent_id": nelly_id, "rule_set": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{challenge}");
    assert_eq!(challenge["opponent"]["account"], "mii");
    assert_eq!(challenge["opponent"]["friend_code"], first_code.as_str());
    let (_, current) = world
        .send("GET", "/api/v1/matches/current", &nelly, Value::Null)
        .await;
    assert_eq!(current["match"]["opponent"]["account"], "test");
}

#[sqlx::test]
async fn a_mii_player_comes_back_by_its_wfc_login(pool: PgPool) {
    let world = World::new(pool);
    let (_, signed_in) = world.mii_sign_in("Nelly", "198.51.100.1").await;
    let nelly_id = signed_in["player"]["id"].clone();
    let nelly = signed_in["token"].as_str().unwrap().to_owned();
    let pid = world.wfc_login(1, "R4QEaaaaaaa").await;
    world.prove(&nelly, pid).await;
    let (status, _) = world
        .send("POST", "/api/v1/sign-out", &nelly, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let recover = |profile_id: i32, ticket: String| {
        let world = &world;
        async move {
            world
                .send(
                    "POST",
                    "/api/v1/sign-in/wfc",
                    "",
                    json!({"profile_id": profile_id, "login_ticket": ticket}),
                )
                .await
        }
    };
    // The game's login proves it, as for POST /api/v1/wfc.
    assert_eq!(recover(pid, "wrong".into()).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        recover(1_999_999, "ticket-1999999".into()).await.0,
        StatusCode::FORBIDDEN
    );
    // A proven profile signs in any player, one with an account of its own too.
    let mario = world.sign_in("Mario").await;
    let mario_pid = world.wfc_login(2, "R4QEbbbbbbb").await;
    world.prove(&mario, mario_pid).await;
    let (status, body) = recover(mario_pid, format!("ticket-{mario_pid}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["player"]["name"], "Mario");

    let (status, back) = recover(pid, format!("ticket-{pid}")).await;
    assert_eq!(status, StatusCode::OK, "{back}");
    assert_eq!(back["status"], "signed_in");
    assert_eq!(back["player"]["id"], nelly_id);
    assert_eq!(back["player"]["account"], "mii");
    let token = back["token"].as_str().unwrap();
    assert_ne!(token, nelly);
    let (status, me) = world.send("GET", "/api/v1/me", token, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["wfc"][0]["profile_id"], pid);

    // A second Mii player with the same Mii takes the profile, not what it
    // identifies: the login still signs Nelly in.
    let (status, taken) = world.mii_sign_in("nelly", "198.51.100.2").await;
    assert_eq!(status, StatusCode::CONFLICT, "{taken}");
    let (_, other) = world.mii_sign_in("Nelly 2", "198.51.100.2").await;
    let other_token = other["token"].as_str().unwrap().to_owned();
    assert_eq!(world.prove(&other_token, pid).await.0, StatusCode::OK);
    let (_, other_me) = world
        .send("GET", "/api/v1/me", &other_token, Value::Null)
        .await;
    assert_eq!(other_me["friend_code"], Value::Null);
    assert_eq!(other_me["wfc"][0]["profile_id"], pid);
    let (_, again) = recover(pid, format!("ticket-{pid}")).await;
    assert_eq!(again["player"]["id"], nelly_id);
    let (_, me) = world
        .send(
            "GET",
            "/api/v1/me",
            again["token"].as_str().unwrap(),
            Value::Null,
        )
        .await;
    assert_eq!(me["wfc"][0]["profile_id"], pid);
}

#[sqlx::test]
async fn a_signed_out_launcher_learns_which_miis_have_a_profile(pool: PgPool) {
    let world = World::new(pool);
    let (_, signed_in) = world.mii_sign_in("Nelly", "198.51.100.1").await;
    let nelly = signed_in["token"].as_str().unwrap().to_owned();
    let nelly_pid = world.wfc_login(1, "R4QEaaaaaaa").await;
    world.prove(&nelly, nelly_pid).await;
    let mario = world.sign_in("Mario").await;
    let mario_pid = world.wfc_login(2, "R4QEbbbbbbb").await;
    world.prove(&mario, mario_pid).await;
    let nobody_pid = world.wfc_login(3, "R4QEccccccc").await;

    let known = |ids: Value| {
        let world = &world;
        async move {
            world
                .send(
                    "POST",
                    "/api/v1/sign-in/wfc/known",
                    "",
                    json!({ "profile_ids": ids }),
                )
                .await
        }
    };
    // Nelly's and Mario's Miis sign them in again through the game; nobody's
    // is left out. No names.
    let (status, body) = known(json!([nelly_pid, mario_pid, nobody_pid, 1_999_999])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut profiles = body["profiles"].as_array().unwrap().clone();
    profiles.sort_by_key(|profile| profile["profile_id"].as_i64());
    assert_eq!(
        Value::Array(profiles),
        json!([
            {"profile_id": nelly_pid, "sign_in": "game"},
            {"profile_id": mario_pid, "sign_in": "game"},
        ])
    );
    let too_many: Vec<i32> = (0..=super::mii_sign_in::MAX_KNOWN as i32).collect();
    assert_eq!(known(json!(too_many)).await.0, StatusCode::BAD_REQUEST);
}

#[sqlx::test]
async fn an_address_makes_a_few_mii_players_an_hour(pool: PgPool) {
    let world = World::new(pool);
    // A refused name doesn't count.
    assert_eq!(
        world.mii_sign_in("", "198.51.100.7").await.0,
        StatusCode::BAD_REQUEST
    );
    for count in 0..super::mii_sign_in::NEW_PLAYERS_PER_WINDOW {
        let (status, body) = world
            .mii_sign_in(&format!("Mii {count}"), "198.51.100.7")
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (status, body) = world.mii_sign_in("One more", "198.51.100.7").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(
        body["error"].as_str().unwrap().contains("too many"),
        "{body}"
    );
    assert_eq!(
        world.mii_sign_in("Elsewhere", "198.51.100.8").await.0,
        StatusCode::OK
    );
}

#[sqlx::test]
async fn a_player_chooses_the_flag_beside_their_name(pool: PgPool) {
    let world = World::new(pool.clone());
    let mario = world.sign_in("Mario").await;
    let bowser = world.sign_in("Bowser").await;
    // Mario's launcher connected from Switzerland.
    sqlx::query("UPDATE players SET country = 'CH' WHERE display_name = 'Mario'")
        .execute(&pool)
        .await
        .unwrap();
    let (_, me) = world.send("GET", "/api/v1/me", &mario, Value::Null).await;
    assert_eq!(
        (
            &me["country"],
            &me["country_detected"],
            &me["country_choice"]
        ),
        (&json!("CH"), &json!("CH"), &json!("auto"))
    );
    let mario_in = |lists: &Value| {
        lists["online"]
            .as_array()
            .unwrap()
            .iter()
            .find(|player| player["name"] == "Mario")
            .unwrap()["country"]
            .clone()
    };
    let (_, lists) = world
        .send("GET", "/api/v1/players", &bowser, Value::Null)
        .await;
    let lists = world.with_online(lists, &bowser).await;
    assert_eq!(mario_in(&lists), "CH");

    // He hides it, then shows another, then his own again.
    let choose = async |country: &str| {
        world
            .send(
                "PUT",
                "/api/v1/me/country",
                &mario,
                json!({ "country": country }),
            )
            .await
    };
    let (status, chosen) = choose("none").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (&chosen["country"], &chosen["country_detected"]),
        (&Value::Null, &json!("CH"))
    );
    let (_, lists) = world
        .send("GET", "/api/v1/players", &bowser, Value::Null)
        .await;
    let lists = world.with_online(lists, &bowser).await;
    assert_eq!(mario_in(&lists), Value::Null);
    assert_eq!(choose("IT").await.1["country"], "IT");
    let (_, lists) = world
        .send("GET", "/api/v1/players", &bowser, Value::Null)
        .await;
    let lists = world.with_online(lists, &bowser).await;
    assert_eq!(mario_in(&lists), "IT");
    for bad in ["it", "ITA", ""] {
        assert_eq!(
            choose(bad).await.0,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{bad}"
        );
    }
    assert_eq!(choose("auto").await.1["country"], "CH");
}

#[sqlx::test]
async fn both_players_stadium_preferences_draw_a_ranked_stadium(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let mine = world.wfc_login(1, "R4QEaaaaaaa").await;
    let hers = world.wfc_login(2, "R4QEbbbbbbb").await;
    assert_eq!(world.prove(&mario, mine).await.0, StatusCode::OK);
    assert_eq!(world.prove(&peach, hers).await.0, StatusCode::OK);

    // None at first, and each has their own.
    let path = "/api/v1/me/stadiums";
    let none = json!({"liked": [], "disliked": []});
    assert_eq!(
        world.send("GET", path, &mario, Value::Null).await,
        (StatusCode::OK, none.clone())
    );
    let choice = json!({"liked": ["the_vice", "lava_pit"], "disliked": ["storm_ship"]});
    assert_eq!(
        world.send("PUT", path, &mario, choice.clone()).await,
        (StatusCode::OK, choice.clone())
    );
    assert_eq!(
        world.send("GET", path, &mario, Value::Null).await,
        (StatusCode::OK, choice.clone())
    );
    assert_eq!(world.send("GET", path, &peach, Value::Null).await.1, none);

    // Refused: more than three, one in both, one RANKED doesn't have.
    for bad in [
        json!({"liked": ["the_vice", "lava_pit", "the_dump", "the_palace"], "disliked": []}),
        json!({"liked": ["the_vice"], "disliked": ["the_vice"]}),
        json!({"liked": [], "disliked": ["low_poly_stadium"]}),
    ] {
        let (status, body) = world.send("PUT", path, &mario, bad).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
    assert_eq!(world.send("GET", path, &mario, Value::Null).await.1, choice);

    // What both dislike never comes up, whoever's game asks; the rest does.
    let (status, _) = world
        .send(
            "PUT",
            path,
            &peach,
            json!({"liked": [], "disliked": ["storm_ship"]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let pick = async |token: &str, opponent: i32| {
        let (status, body) = world
            .send(
                "POST",
                "/api/v1/ranked/stadium",
                token,
                json!({ "opponent": opponent }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["stadium"].as_str().unwrap().to_owned()
    };
    for _ in 0..150 {
        assert_ne!(pick(&mario, hers).await, "storm_ship");
        assert_ne!(pick(&peach, mine).await, "storm_ship");
    }
    // An opponent without a Recharged player is neutral.
    assert!(super::rules::STADIUMS.contains(&pick(&mario, 1_999_999_999).await.as_str()));

    // All of them reset; without a session, nothing.
    assert_eq!(
        world.send("PUT", path, &mario, none.clone()).await,
        (StatusCode::OK, none.clone())
    );
    assert_eq!(world.send("GET", path, &mario, Value::Null).await.1, none);
    for (method, path, body) in [
        ("GET", path, Value::Null),
        ("PUT", path, none),
        ("POST", "/api/v1/ranked/stadium", json!({"opponent": hers})),
    ] {
        assert_eq!(
            world.send(method, path, "", body).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
}

#[sqlx::test]
async fn a_player_who_forfeits_the_set_loses_it(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let bowser = world.sign_in("Bowser").await;
    world.befriend(&mario, &bowser).await;
    let luigi = world.sign_in("Luigi").await;
    let (_, challenge) = world
        .send(
            "POST",
            "/api/v1/matches",
            &mario,
            json!({"opponent": "bowser", "rule_set": 2}),
        )
        .await;
    let id = challenge["id"].as_i64().unwrap();
    let forfeit = async |token: &str, body: Value| {
        world
            .send(
                "POST",
                &format!("/api/v1/matches/{id}/forfeit"),
                token,
                body,
            )
            .await
    };
    let one_game = json!({"games": [
        {"my_score": 3, "opponent_score": 1, "my_captain": "mario",
         "opponent_captain": "bowser", "stadium": "the_palace"},
    ]});

    // Not before the set plays: a challenge, then a set whose games haven't
    // met; nobody else's.
    let (status, refused) = forfeit(&mario, json!({"games": []})).await;
    assert_eq!(
        (status, &refused["error"]),
        (StatusCode::CONFLICT, &json!("the match is invited"))
    );
    world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/accept"),
            &bowser,
            Value::Null,
        )
        .await;
    let (status, refused) = forfeit(&bowser, json!({"games": []})).await;
    assert_eq!(
        (status, &refused["error"]),
        (StatusCode::CONFLICT, &json!("the match is go"))
    );
    assert_eq!(
        forfeit(&luigi, json!({"games": []})).await.0,
        StatusCode::NOT_FOUND
    );

    let mut pids = Vec::new();
    for (token, user, gsbrcd) in [(&mario, 1, "R4QEaaaaaaa"), (&bowser, 2, "R4QEbbbbbbb")] {
        let pid = world.wfc_login(user, gsbrcd).await;
        world.prove(token, pid).await;
        pids.push(pid);
    }
    for (token, pid) in [(&mario, pids[0]), (&bowser, pids[1])] {
        let body = json!({"profile_id": pid, "rules_hash": challenge["rules_hash"]});
        world
            .send("POST", &format!("/api/v1/matches/{id}/ready"), token, body)
            .await;
    }
    assert_eq!(
        world.pairings.visible_to(pids[0]),
        Visible::Only(vec![pids[1]])
    );

    // Mario won game 1 and leaves game 2 on purpose: Bowser wins the set.
    let (status, gave_up) = forfeit(&mario, one_game.clone()).await;
    assert_eq!(status, StatusCode::OK, "{gave_up}");
    assert_eq!(
        (
            &gave_up["state"],
            &gave_up["winner"],
            &gave_up["forfeited_by"]
        ),
        (&json!("finished"), &json!("opponent"), &json!("you"))
    );
    assert_eq!(gave_up["games"], one_game["games"]);
    assert!(gave_up["forfeited_at"].as_i64().is_some());
    assert_eq!(world.pairings.visible_to(pids[0]), Visible::Everyone);
    let (_, current) = world
        .send("GET", "/api/v1/matches/current", &bowser, Value::Null)
        .await;
    assert_eq!(
        (
            &current["match"]["stage"],
            &current["match"]["winner"],
            &current["match"]["forfeited_by"]
        ),
        (&json!("finished"), &json!("you"), &json!("opponent"))
    );

    // Bowser's game reports the series as it saw it: kept, and it changes
    // nothing, though it disagrees.
    let bowser_saw = json!({"games": [
        {"my_score": 1, "opponent_score": 3, "my_captain": "bowser",
         "opponent_captain": "mario", "stadium": "the_palace"},
        {"my_score": 0, "opponent_score": 2, "my_captain": "bowser",
         "opponent_captain": "mario", "stadium": "lava_pit", "interrupted": true, "played": 0.5},
    ]});
    let (status, reported) = world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/report"),
            &bowser,
            bowser_saw.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reported}");
    assert_eq!(
        (
            &reported["state"],
            &reported["winner"],
            &reported["reported"]
        ),
        (&json!("finished"), &json!("you"), &json!(true))
    );
    assert_eq!(reported["games"], bowser_saw["games"]);
    let (_, current) = world
        .send("GET", "/api/v1/matches/current", &mario, Value::Null)
        .await;
    assert_eq!(
        (&current["match"]["state"], &current["match"]["winner"]),
        (&json!("finished"), &json!("opponent"))
    );

    // Once over, neither forfeits or reports again.
    for token in [&mario, &bowser] {
        assert_eq!(
            forfeit(token, json!({"games": []})).await.0,
            StatusCode::CONFLICT
        );
    }
    let (status, _) = world
        .send(
            "POST",
            &format!("/api/v1/matches/{id}/report"),
            &mario,
            one_game,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let row = sqlx::query!(
        "SELECT state, winner, forfeited_by, forfeited_at FROM matches WHERE match_id = $1",
        id
    )
    .fetch_one(&world.pool)
    .await
    .unwrap();
    let (_, me) = world.send("GET", "/api/v1/me", &mario, Value::Null).await;
    let (_, opponent) = world.send("GET", "/api/v1/me", &bowser, Value::Null).await;
    assert_eq!(
        (row.state.as_str(), row.winner, row.forfeited_by),
        ("finished", opponent["id"].as_i64(), me["id"].as_i64())
    );
    assert!(row.forfeited_at.is_some());

    // Bowser is free for the next set; the result counts among his recent.
    let (_, players) = world
        .send("GET", "/api/v1/players", &bowser, Value::Null)
        .await;
    assert_eq!(players["recent"][0]["name"], "Mario");
}

/// A Mii of the test's: 74 bytes counting from `first`, in Base64.
fn mii(first: u8) -> String {
    let data: Vec<u8> = (0..74u8).map(|n| first.wrapping_add(n)).collect();
    super::mii_data::encode(&data)
}

#[sqlx::test]
async fn players_send_their_miis_and_are_shown_by_them(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let bowser = world.sign_in("Bowser").await;
    world.befriend(&bowser, &mario).await;
    // Mario plays a US and a European game, Bowser a US one.
    let mario_us = world.wfc_login(1, "R4QEaaaaaaa").await;
    let mario_eu = world.wfc_login(2, "R4QPaaaaaaa").await;
    let bowser_pid = world.wfc_login(3, "R4QEbbbbbbb").await;
    for (token, pid) in [
        (&mario, mario_us),
        (&mario, mario_eu),
        (&bowser, bowser_pid),
    ] {
        let (status, body) = world.prove(token, pid).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let stored = |pid: i32| {
        let pool = world.pool.clone();
        async move {
            sqlx::query_scalar!("SELECT mii_data FROM profiles WHERE profile_id = $1", pid)
                .fetch_one(&pool)
                .await
                .unwrap()
                .map(|data| super::mii_data::encode(&data))
        }
    };

    // Only a Mii of a profile of his own is stored: not Bowser's, not one
    // of the wrong length, not an empty slot, not a profile nobody has.
    let empty = super::mii_data::encode(&[0; 74]);
    let short = super::mii_data::encode(&[1; 73]);
    let (status, body) = world
        .send(
            "POST",
            "/api/v1/me/miis",
            &mario,
            json!({"miis": [
                {"profile_id": mario_us, "data": mii(1)},
                {"profile_id": bowser_pid, "data": mii(2)},
                {"profile_id": mario_eu, "data": short},
                {"profile_id": mario_eu, "data": empty},
                {"profile_id": mario_eu, "data": "not base64"},
                {"profile_id": 999_999_999, "data": mii(3)},
            ]}),
        )
        .await;
    assert_eq!(
        (status, body),
        (StatusCode::OK, json!({"stored": 1, "slots": 0}))
    );
    assert_eq!(stored(mario_us).await, Some(mii(1)));
    assert_eq!(stored(mario_eu).await, None);
    assert_eq!(stored(bowser_pid).await, None);

    // At most 32 at once; a body that isn't an upload, or no session: refused.
    let many: Vec<Value> = (0..33)
        .map(|_| json!({"profile_id": mario_us, "data": mii(4)}))
        .collect();
    for (token, body, refused) in [
        (&mario, json!({ "miis": many }), StatusCode::BAD_REQUEST),
        (&mario, json!({"miis": "Mario"}), StatusCode::BAD_REQUEST),
        (
            &mario,
            json!({"miis": [{"profile_id": "one"}]}),
            StatusCode::BAD_REQUEST,
        ),
        (
            &String::new(),
            json!({"miis": []}),
            StatusCode::UNAUTHORIZED,
        ),
    ] {
        let (status, _) = world.send("POST", "/api/v1/me/miis", token, body).await;
        assert_eq!(status, refused);
    }
    assert_eq!(stored(mario_us).await, Some(mii(1)));

    // Mario shows by it, to himself and in Bowser's lists; Bowser sent none.
    let (_, me) = world.send("GET", "/api/v1/me", &mario, Value::Null).await;
    assert_eq!(me["mii_data"], mii(1));
    let (_, me) = world.send("GET", "/api/v1/me", &bowser, Value::Null).await;
    assert_eq!(me["mii_data"], Value::Null);
    let mii_of_mario = || async {
        let (_, lists) = world
            .send("GET", "/api/v1/players", &bowser, Value::Null)
            .await;
        let lists = world.with_online(lists, &bowser).await;
        let online = lists["online"].as_array().unwrap();
        let mario = online.iter().find(|player| player["name"] == "Mario");
        mario.unwrap()["mii_data"].clone()
    };
    assert_eq!(mii_of_mario().await, json!(mii(1)));

    // A Mii sent again replaces the one before. A player shows by the Mii of
    // the profile that logged in last, of those with one.
    let (_, body) = world
        .send(
            "POST",
            "/api/v1/me/miis",
            &mario,
            json!({"miis": [
                {"profile_id": mario_us, "data": mii(5)},
                {"profile_id": mario_eu, "data": mii(6)},
            ]}),
        )
        .await;
    assert_eq!(body, json!({"stored": 2, "slots": 0}));
    for (pid, ago) in [(mario_us, 1), (mario_eu, 2)] {
        sqlx::query!(
            "UPDATE profiles SET last_login_at = now() - make_interval(hours => $2)
             WHERE profile_id = $1",
            pid,
            ago,
        )
        .execute(&world.pool)
        .await
        .unwrap();
    }
    assert_eq!(mii_of_mario().await, json!(mii(5)));
    world.wfc_login(2, "R4QPaaaaaaa").await;
    assert_eq!(mii_of_mario().await, json!(mii(6)));
    let (_, me) = world.send("GET", "/api/v1/me", &mario, Value::Null).await;
    assert_eq!(me["mii_data"], mii(6));

    // A Mii profile shows by its own Mii; a Wii's has none.
    let wii = world.wfc_login(4, "R4QEccccccc").await;
    for pid in [mario_us, wii] {
        let (status, _) = world
            .send(
                "POST",
                "/api/v1/friends/miis",
                &bowser,
                json!({ "profile_id": pid }),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
    }
    let (_, lists) = world
        .send("GET", "/api/v1/players", &bowser, Value::Null)
        .await;
    let friends: Vec<(Value, Value)> = lists["mii_friends"]
        .as_array()
        .unwrap()
        .iter()
        .map(|friend| (friend["profile_id"].clone(), friend["mii_data"].clone()))
        .collect();
    assert_eq!(
        friends,
        [(json!(mario_us), json!(mii(5))), (json!(wii), Value::Null)]
    );

    // A set's opponent shows by theirs.
    let (status, challenge) = world
        .send(
            "POST",
            "/api/v1/matches",
            &bowser,
            json!({"opponent": "Mario", "rule_set": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{challenge}");
    assert_eq!(challenge["opponent"]["mii_data"], mii(6));
    let (_, current) = world
        .send("GET", "/api/v1/matches/current", &mario, Value::Null)
        .await;
    assert_eq!(current["match"]["opponent"]["mii_data"], Value::Null);
}

#[sqlx::test]
async fn the_launcher_shows_the_newest_message_until_it_ends_or_goes(pool: PgPool) {
    use crate::launcher_message::{self, Tone};

    let world = World::new(pool);
    let shown = async || {
        let response = world
            .app
            .clone()
            .oneshot(Request::get("/api/v1/message").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        serde_json::from_slice::<Value>(&bytes).unwrap()
    };
    let post = |markdown: &'static str, tone, ends_at| {
        let pool = world.pool.clone();
        async move {
            launcher_message::post(&pool, markdown, tone, ends_at, "owner@example.com")
                .await
                .unwrap()
                .unwrap()
                .message
        }
    };

    // None yet, and no session needed to ask.
    assert_eq!(shown().await, json!({ "message": null }));

    let restart = post("Server restart tonight at **22:00**", Tone::Info, None).await;
    let answer = shown().await;
    let message = &answer["message"];
    assert_eq!(message["id"], restart.id);
    assert_eq!(message["markdown"], "Server restart tonight at **22:00**");
    assert_eq!(message["tone"], "info");
    assert!(message["ends_at"].is_null(), "{answer}");
    assert!(
        time::OffsetDateTime::parse(
            message["posted_at"].as_str().unwrap(),
            &time::format_description::well_known::Rfc3339
        )
        .is_ok(),
        "{answer}"
    );
    assert!(message.get("posted_by").is_none(), "no owner's address");

    // An edit is a new post: a new id, which a player who closed the first
    // one sees again.
    let ends_at = time::OffsetDateTime::now_utc() + time::Duration::hours(2);
    let edited = post("Server restart at **23:00**", Tone::Warning, Some(ends_at)).await;
    assert_ne!(edited.id, restart.id);
    let answer = shown().await;
    assert_eq!(answer["message"]["id"], edited.id);
    assert_eq!(answer["message"]["tone"], "warning");
    assert!(answer["message"]["ends_at"].is_string(), "{answer}");

    // Once it ends, none shows, not the older one.
    sqlx::query!(
        "UPDATE launcher_messages SET ends_at = now() - interval '1 second' WHERE id = $1",
        edited.id
    )
    .execute(&world.pool)
    .await
    .unwrap();
    assert_eq!(shown().await, json!({ "message": null }));

    let back = post("We're back", Tone::Info, None).await;
    assert_eq!(shown().await["message"]["id"], back.id);
    launcher_message::remove(&world.pool, "owner@example.com")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shown().await, json!({ "message": null }));
}

#[sqlx::test]
async fn a_hidden_tournament_is_gone_from_the_game(pool: PgPool) {
    use super::tournaments::{bracket::Format, store};

    let world = World::new(pool);
    let rule_set = super::rules::list(&world.pool)
        .await
        .unwrap()
        .into_iter()
        .find(|set| set.name == "Competitive")
        .unwrap();
    let id = store::create(
        &world.pool,
        &store::NewTournament {
            name: "Test Cup".into(),
            organizer: None,
            format: Format::Single,
            rule_set,
            best_of: 3,
            semifinals_best_of: 3,
            finals_best_of: 5,
            max_entrants: None,
            registration_ends_at: None,
            starts_at: None,
        },
    )
    .await
    .unwrap();
    let uri = format!("/api/v1/tournaments/{id}");
    let names = |listed: &Value| -> Vec<String> {
        listed["tournaments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tournament| tournament["name"].as_str().unwrap().to_owned())
            .collect()
    };
    store::cancel(&world.pool, id).await.unwrap().unwrap();
    store::hide(&world.pool, id, true).await.unwrap().unwrap();
    let (_, listed) = world
        .send("GET", "/api/v1/tournaments", "", Value::Null)
        .await;
    assert!(names(&listed).is_empty());
    let (status, _) = world.send("GET", &uri, "", Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    store::hide(&world.pool, id, false).await.unwrap().unwrap();
    let (_, listed) = world
        .send("GET", "/api/v1/tournaments", "", Value::Null)
        .await;
    assert_eq!(names(&listed), ["Test Cup"]);
    // The game is never told it was hidden.
    assert!(listed["tournaments"][0].get("hidden_at").is_none());
    let (status, page) = world.send("GET", &uri, "", Value::Null).await;
    assert_eq!(
        (status, &page["tournament"]["state"]),
        (StatusCode::OK, &json!("cancelled"))
    );
}

#[sqlx::test]
async fn a_tournament_set_from_join_to_ready(pool: PgPool) {
    use super::tournaments::{bracket::Format, store};

    let world = World::new(pool);
    let rule_set = super::rules::list(&world.pool)
        .await
        .unwrap()
        .into_iter()
        .find(|set| set.name == "Competitive")
        .unwrap();
    let id = store::create(
        &world.pool,
        &store::NewTournament {
            name: "Recharged Cup".into(),
            organizer: None,
            format: Format::Single,
            rule_set,
            best_of: 3,
            semifinals_best_of: 3,
            finals_best_of: 5,
            max_entrants: None,
            registration_ends_at: None,
            starts_at: None,
        },
    )
    .await
    .unwrap();
    let mario = world.sign_in("Mario").await;
    let bowser = world.sign_in("Bowser").await;
    let uri = format!("/api/v1/tournaments/{id}");

    // Anybody sees the list and the page; a session adds the player's own.
    let (status, listed) = world
        .send("GET", "/api/v1/tournaments", "", Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["tournaments"][0]["name"], "Recharged Cup");
    assert_eq!(listed["tournaments"][0]["joined"], Value::Null);
    let (_, page) = world.send("GET", &uri, "", Value::Null).await;
    assert_eq!(page["me"], Value::Null);

    // A Mii player needs Discord; test players play on a test server.
    let (_, toad) = world.mii_sign_in("Toad", "198.51.100.1").await;
    let toad = toad["token"].as_str().unwrap().to_owned();
    let (_, page) = world.send("GET", &uri, &toad, Value::Null).await;
    assert_eq!(
        (&page["me"]["eligible"], &page["me"]["reason"]),
        (&json!(false), &json!("discord_required"))
    );
    let (status, refused) = world
        .send("POST", &format!("{uri}/join"), &toad, Value::Null)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(refused["error"], "discord_required");
    for token in [&mario, &bowser] {
        let (status, page) = world
            .send("POST", &format!("{uri}/join"), token, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page["me"]["entrant"], true);
    }
    let (status, _) = world
        .send("POST", &format!("{uri}/join"), &mario, Value::Null)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, listed) = world
        .send("GET", "/api/v1/tournaments", &mario, Value::Null)
        .await;
    assert_eq!(
        (
            &listed["tournaments"][0]["joined"],
            &listed["tournaments"][0]["entrants"],
            &listed["tournaments"][0]["place"]
        ),
        (&json!(true), &json!(2), &Value::Null)
    );

    // It starts: the one set is Mario's and Bowser's, best of 5 (a final).
    store::start(&world.pool, id, store::Seeding::Joined)
        .await
        .unwrap()
        .unwrap();
    let (_, page) = world.send("GET", &uri, &mario, Value::Null).await;
    let set = page["me"]["set"].as_i64().unwrap();
    assert_eq!(page["sets"][0]["state"], "ready");
    assert_eq!(page["sets"][0]["games"], 5);
    assert_eq!(page["entrants"][0]["player"]["name"], "Mario");
    assert_eq!(
        page["sets"][0]["from"],
        json!([{ "seed": 0 }, { "seed": 1 }])
    );
    let ready_uri = format!("{uri}/sets/{set}/ready");
    let (status, _) = world
        .send("POST", &ready_uri, &toad, json!({ "ready": true }))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Mario's READY makes the match; it is his current one, with the
    // tournament's rules; Bowser's makes it go.
    let (status, made) = world
        .send("POST", &ready_uri, &mario, json!({ "ready": true }))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(made["match"]["stage"], "open");
    // One game at a time, each drafted again: the set's best of 5 is the
    // tournament's to count.
    assert_eq!(made["match"]["rules"]["games"], 1);
    assert_eq!(made["match"]["tournament"]["games"], 5);
    assert_eq!(made["match"]["tournament"]["home_wins"], 0);
    assert_eq!(made["match"]["tournament"]["name"], "Recharged Cup");
    assert_eq!(made["match"]["tournament"]["set"], set);
    let (_, current) = world
        .send("GET", "/api/v1/matches/current", &bowser, Value::Null)
        .await;
    assert_eq!(current["match"]["id"], made["match"]["id"]);
    assert_eq!(current["match"]["opponent_ready"], true);
    // Mario waits for him: RANKED doesn't call it off.
    let (status, _) = world
        .send(
            "POST",
            "/api/v1/ranked/queue",
            &bowser,
            json!({"game": "R4QE"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, going) = world
        .send("POST", &ready_uri, &bowser, json!({ "ready": true }))
        .await;
    assert_eq!(going["match"]["stage"], "go");
    assert_eq!(going["match"]["id"], made["match"]["id"]);
    let (_, page) = world.send("GET", &uri, &bowser, Value::Null).await;
    assert_eq!(page["sets"][0]["state"], "playing");
    assert_eq!(page["sets"][0]["match"], made["match"]["id"]);
}

#[sqlx::test]
async fn a_name_belongs_to_one_player(pool: PgPool) {
    let world = World::new(pool);
    let (_, nelly) = world.mii_sign_in("Nelly", "198.51.100.1").await;
    let nelly = nelly["token"].as_str().unwrap().to_owned();
    let kiki = world.sign_in("Kiki").await;

    let free = |name: &'static str| {
        let world = &world;
        async move {
            let uri = format!("/api/v1/names?name={}", name.replace(' ', "%20"));
            world.send("GET", &uri, "", Value::Null).await
        }
    };
    let (status, answer) = free("NELLY").await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer, json!({ "name": "NELLY", "free": false }));
    assert_eq!(
        free(" Nelly B. ").await.1,
        json!({ "name": "Nelly B.", "free": true })
    );
    assert_eq!(free("%20").await.0, StatusCode::BAD_REQUEST);

    let rename = |token: String, name: &'static str| {
        let world = &world;
        async move {
            world
                .send("PUT", "/api/v1/me/name", &token, json!({ "name": name }))
                .await
        }
    };
    assert_eq!(rename(kiki.clone(), "nelly").await.0, StatusCode::CONFLICT);
    let (status, renamed) = rename(nelly.clone(), "Nelly B.").await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    assert_eq!(renamed["name"], "Nelly B.");
    // The old name is free at once.
    let (status, renamed) = rename(kiki.clone(), "Nelly").await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    assert_eq!(renamed["name"], "Nelly");
    assert_eq!(
        rename(String::new(), "Sam").await.0,
        StatusCode::UNAUTHORIZED
    );
    let (_, me) = world.send("GET", "/api/v1/me", &nelly, Value::Null).await;
    assert_eq!(me["name"], "Nelly B.");
}

#[sqlx::test]
async fn a_player_comes_back_from_its_game_save(pool: PgPool) {
    let world = World::new(pool);
    let from_save = |user_id: i64, gsbrcd: &'static str, address: &'static str| {
        let world = &world;
        async move {
            world
                .send_with(
                    "POST",
                    "/api/v1/sign-in/save",
                    "",
                    &[("cf-connecting-ip", address)],
                    json!({ "user_id": user_id, "gsbrcd": gsbrcd }),
                )
                .await
        }
    };
    let (_, nelly) = world.mii_sign_in("Nelly", "198.51.100.1").await;
    let nelly_id = nelly["player"]["id"].clone();
    let nelly = nelly["token"].as_str().unwrap().to_owned();
    let pid = world.wfc_login(7, "R4QEaaaaaaa").await;
    // Before the profile is proven it signs nobody in.
    assert_eq!(
        from_save(7, "R4QEaaaaaaa", "198.51.100.2").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(world.prove(&nelly, pid).await.0, StatusCode::OK);
    assert_eq!(
        world
            .send("POST", "/api/v1/sign-out", &nelly, Value::Null)
            .await
            .0,
        StatusCode::NO_CONTENT
    );

    // The slot's userid and gsbrcd, as the game's login sends them.
    let (status, back) = from_save(7, "R4QEaaaaaaa", "198.51.100.2").await;
    assert_eq!(status, StatusCode::OK, "{back}");
    assert_eq!(back["status"], "signed_in");
    assert_eq!(back["player"]["id"], nelly_id);
    let token = back["token"].as_str().unwrap();
    let (status, me) = world.send("GET", "/api/v1/me", token, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        me["friend_code"],
        accounts::friend_code(pid, "R4QE").as_str()
    );

    // Another console's, another slot's or another game's: nobody.
    for (user_id, gsbrcd) in [(8, "R4QEaaaaaaa"), (7, "R4QEbbbbbbb"), (7, "R4QPaaaaaaa")] {
        assert_eq!(
            from_save(user_id, gsbrcd, "198.51.100.2").await.0,
            StatusCode::NOT_FOUND
        );
    }
    // A banned console's: refused.
    sqlx::raw_sql(
        "INSERT INTO bans (name, banned_by) VALUES ('Nelly', 'admin@example.com');
         INSERT INTO banned_accounts (user_id, ban_id) SELECT 7, ban_id FROM bans",
    )
    .execute(&world.pool)
    .await
    .unwrap();
    assert_eq!(
        from_save(7, "R4QEaaaaaaa", "198.51.100.4").await.0,
        StatusCode::FORBIDDEN
    );
    // One address tries a few, not every console.
    for _ in 0..10 {
        from_save(9, "R4QEaaaaaaa", "198.51.100.3").await;
    }
    assert_eq!(
        from_save(7, "R4QEaaaaaaa", "198.51.100.3").await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[sqlx::test]
async fn a_player_chooses_the_face_of_their_profile(pool: PgPool) {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let world = World::new(pool);
    let nelly = world.sign_in("Nelly").await;
    let face = STANDARD.encode([7u8; 74]);
    let (status, player) = world
        .send("PUT", "/api/v1/me/mii", &nelly, json!({ "data": face }))
        .await;
    assert_eq!(status, StatusCode::OK, "{player}");
    assert_eq!(player["mii_data"], face.as_str());
    let (_, me) = world.send("GET", "/api/v1/me", &nelly, Value::Null).await;
    assert_eq!(me["mii_data"], face.as_str());
    for refused in [
        STANDARD.encode([0u8; 74]),
        STANDARD.encode([7u8; 70]),
        "?".into(),
    ] {
        assert_eq!(
            world
                .send("PUT", "/api/v1/me/mii", &nelly, json!({ "data": refused }))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        world
            .send("PUT", "/api/v1/me/mii", "", json!({ "data": face }))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
}

#[sqlx::test]
async fn a_fresh_install_gets_the_players_slots_back(pool: PgPool) {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let world = World::new(pool);
    let nelly = world.sign_in("Nelly").await;
    let kiki = world.sign_in("Kiki").await;
    let us = world.wfc_login(1, "R4QEaaaaaaa").await;
    let eu = world.wfc_login(1, "R4QPaaaaaaa").await;
    let kikis = world.wfc_login(2, "R4QEbbbbbbb").await;
    for pid in [us, eu] {
        world.prove(&nelly, pid).await;
    }
    world.prove(&kiki, kikis).await;
    let upload = |token: String, miis: Value| {
        let world = &world;
        async move {
            world
                .send("POST", "/api/v1/me/miis", &token, json!({ "miis": miis }))
                .await
        }
    };
    let (mii, slot) = (STANDARD.encode([1u8; 74]), STANDARD.encode([2u8; 0xB10]));
    // Nelly's slots; one that isn't a slot; Kiki can't send one of Nelly's.
    let (status, stored) = upload(
        nelly.clone(),
        json!([
            {"profile_id": us, "data": mii, "slot": slot},
            {"profile_id": eu, "data": mii, "slot": STANDARD.encode([2u8; 100])},
        ]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stored}");
    assert_eq!(stored, json!({ "stored": 2, "slots": 1 }));
    let (_, stored) = upload(
        kiki.clone(),
        json!([{"profile_id": us, "data": mii, "slot": STANDARD.encode([3u8; 0xB10])}]),
    )
    .await;
    assert_eq!(stored["slots"], 0);
    let face = STANDARD.encode([5u8; 74]);
    world
        .send("PUT", "/api/v1/me/mii", &nelly, json!({ "data": face }))
        .await;

    let (status, restore) = world
        .send("GET", "/api/v1/me/restore", &nelly, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{restore}");
    assert_eq!(
        restore,
        json!({
            "mii": face,
            "slots": [{
                "profile_id": us,
                "game": "R4QE",
                "friend_code": accounts::friend_code(us, "R4QE"),
                "data": slot,
            }],
        })
    );
    let (_, restore) = world
        .send("GET", "/api/v1/me/restore", &kiki, Value::Null)
        .await;
    assert_eq!(restore, json!({ "mii": null, "slots": [] }));
    assert_eq!(
        world
            .send("GET", "/api/v1/me/restore", "", Value::Null)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
}

#[sqlx::test]
async fn an_imported_profile_goes_into_the_signed_in_one(pool: PgPool) {
    let world = World::new(pool);
    let import = |token: String, user_id: i64, gsbrcd: &'static str| {
        let world = &world;
        async move {
            world
                .send(
                    "POST",
                    "/api/v1/me/take-over-save",
                    &token,
                    json!({ "user_id": user_id, "gsbrcd": gsbrcd }),
                )
                .await
        }
    };
    // Sam is signed in (with Discord, on a fresh install); Nelly is the
    // profile of an old game save, with a friend.
    let sam = world.sign_in("Sam").await;
    let (_, nelly) = world.mii_sign_in("Nelly", "198.51.100.1").await;
    let nelly = nelly["token"].as_str().unwrap().to_owned();
    let (_, mario) = world.mii_sign_in("Mario", "198.51.100.1").await;
    world
        .send(
            "POST",
            "/api/v1/friends",
            &nelly,
            json!({ "player_id": mario["player"]["id"] }),
        )
        .await;
    let pid = world.wfc_login(7, "R4QEaaaaaaa").await;
    world.prove(&nelly, pid).await;

    // A Mii never online here: nothing to import.
    assert_eq!(
        import(sam.clone(), 8, "R4QEaaaaaaa").await.0,
        StatusCode::NOT_FOUND
    );
    let (status, player) = import(sam.clone(), 7, "R4QEaaaaaaa").await;
    assert_eq!(status, StatusCode::OK, "{player}");
    // The import wins: its name and friend code, and its friend request came
    // along.
    assert_eq!(player["name"], "Nelly");
    assert_eq!(
        player["friend_code"],
        accounts::friend_code(pid, "R4QE").as_str()
    );
    let (_, lists) = world
        .send("GET", "/api/v1/players", &sam, Value::Null)
        .await;
    assert_eq!(lists["requests_sent"][0]["id"], mario["player"]["id"]);
    // The save signs in to it now; again changes nothing.
    let (_, back) = world
        .send(
            "POST",
            "/api/v1/sign-in/save",
            "",
            json!({ "user_id": 7, "gsbrcd": "R4QEaaaaaaa" }),
        )
        .await;
    assert_eq!(back["player"]["id"], player["id"]);
    assert_eq!(
        import(sam.clone(), 7, "R4QEaaaaaaa").await.0,
        StatusCode::OK
    );

    // A Mii that played for nobody becomes the player's, its friend code first.
    let other = world.wfc_login(9, "R4QPbbbbbbb").await;
    let (status, player) = import(sam.clone(), 9, "R4QPbbbbbbb").await;
    assert_eq!(status, StatusCode::OK, "{player}");
    assert_eq!(
        player["friend_code"],
        accounts::friend_code(other, "R4QP").as_str()
    );
    assert_eq!(
        import(String::new(), 9, "R4QPbbbbbbb").await.0,
        StatusCode::UNAUTHORIZED
    );
}

/// A blocked player (docs/profiles.md, "Blocked players") is no friend, and
/// their friend requests, party invites and challenges don't arrive, a
/// Discord friend's, a Mii friend's and a rematch too; nor does the player
/// who blocked them challenge them. Unblocked, they are strangers.
#[sqlx::test]
async fn blocked_players_reach_nobody(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let wario = world.sign_in("Wario").await;
    world.befriend(&mario, &wario).await;
    let mario_id = world.in_menus(&mario).await;
    let wario_id = world.in_menus(&wario).await;
    let wario_pid = world.wfc_login(3, "R4QEbbbbbbb").await;
    world.prove(&wario, wario_pid).await;
    let keep_mii = async || {
        let body = json!({ "profile_id": wario_pid });
        let (status, _) = world
            .game("POST", "/api/v1/friends/miis", &mario, body)
            .await;
        assert_eq!(status, StatusCode::OK);
    };
    keep_mii().await;
    let block = async |token: &str, id: i64| {
        world
            .game("POST", "/api/v1/blocks", token, json!({ "player_id": id }))
            .await
    };
    let lists = async |token: &str| {
        world
            .game("GET", "/api/v1/players", token, Value::Null)
            .await
            .1
    };

    // A set they played, one that waits for Mario's answer, and an invite.
    let (_, played) = world.challenge(&wario, mario_id).await;
    let played = played["id"].as_i64().unwrap();
    world.finished(played).await;
    assert_eq!(ids(&lists(&mario).await["recent"]), [wario_id]);
    let (status, waiting) = world.challenge(&wario, mario_id).await;
    assert_eq!(status, StatusCode::CREATED, "{waiting}");
    assert_eq!(world.invite(&wario, mario_id).await.0, StatusCode::OK);

    assert_eq!(block(&mario, mario_id).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(block(&mario, i64::MAX).await.0, StatusCode::NOT_FOUND);
    let (status, after) = block(&mario, wario_id).await;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_eq!(after["friends"], json!([]));
    assert_eq!(ids(&after["blocked"]), [wario_id]);
    assert_eq!(after["blocked"][0]["blocked"], json!(true));
    let marios = lists(&mario).await;
    for list in ["friends", "requests", "recent", "mii_friends"] {
        assert_eq!(marios[list], json!([]), "{list}");
    }
    assert_eq!(marios["blocked"], after["blocked"]);
    assert_eq!(world.party(&mario).await["invites"], json!([]));
    assert_eq!(world.current(&wario).await["match"]["state"], "declined");

    // Wario isn't told: Mario is no friend, and takes no challenge.
    let warios = lists(&wario).await;
    assert_eq!(warios["friends"], json!([]));
    assert_eq!(warios["blocked"], json!([]));
    assert_eq!(warios["recent"][0]["do_not_disturb"], json!(true));
    assert_eq!(warios["recent"][0]["blocked"], json!(false));
    let (status, asked) = world
        .game(
            "POST",
            "/api/v1/friends",
            &wario,
            json!({ "player_id": mario_id }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ids(&asked["requests_sent"]), [mario_id]);
    assert_eq!(lists(&mario).await["requests"], json!([]));
    // Discord friends or not: no party invite either way.
    for (from, to) in [(&wario, mario_id), (&mario, wario_id)] {
        for refused in [
            world.invite(from, to).await,
            world.invite_discord_friend(from, to).await,
        ] {
            assert_refused(&refused, StatusCode::FORBIDDEN, "not_friends");
        }
    }
    keep_mii().await;
    let rematch = format!("/api/v1/matches/{played}/rematch");
    for discord_friend in [false, true] {
        let body =
            |id: i64| json!({"opponent_id": id, "rule_set": 1, "discord_friend": discord_friend});
        for (from, to, why) in [
            (&wario, mario_id, "only friends"),
            (&mario, wario_id, "unblock"),
        ] {
            let challenge = world.game("POST", "/api/v1/matches", from, body(to)).await;
            let again = world.game("POST", &rematch, from, Value::Null).await;
            for (status, refused) in [challenge, again] {
                assert_eq!(status, StatusCode::CONFLICT, "{refused}");
                assert!(
                    refused["error"].as_str().unwrap().contains(why),
                    "{refused}"
                );
            }
        }
    }
    let (status, _) = world
        .game(
            "POST",
            "/api/v1/friends",
            &mario,
            json!({ "player_id": wario_id }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Unblocked: Wario's request shows, and makes them friends again.
    let (status, after) = world
        .game(
            "DELETE",
            &format!("/api/v1/blocks/{wario_id}"),
            &mario,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after["blocked"], json!([]));
    assert_eq!(ids(&after["requests"]), [wario_id]);
    world.befriend(&mario, &wario).await;
    assert_eq!(
        world.challenge(&wario, mario_id).await.0,
        StatusCode::CREATED
    );
}

/// Blocking the party's other player ends the party, whoever leads it, but
/// not while its set goes on; a challenge the player sent them is withdrawn.
#[sqlx::test]
async fn a_block_ends_the_party(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let wario = world.sign_in("Wario").await;
    let wario_id = world.id_of(&wario).await;
    let block = async |token: &str, id: i64| {
        world
            .game("POST", "/api/v1/blocks", token, json!({ "player_id": id }))
            .await
    };
    for (leader, member) in [(&mario, &wario), (&wario, &mario)] {
        world.befriend(&mario, &wario).await;
        world.party_up(leader, member).await;
        let (status, set) = world
            .game(
                "POST",
                "/api/v1/matches",
                leader,
                json!({"coop": true, "rule_set": 1}),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{set}");
        assert_refused(
            &block(&mario, wario_id).await,
            StatusCode::CONFLICT,
            "in_set",
        );
        world.finished(set["id"].as_i64().unwrap()).await;
        assert_eq!(block(&mario, wario_id).await.0, StatusCode::OK);
        assert_eq!(world.party(&mario).await["members"], json!([]));
        assert_eq!(world.party(&wario).await["members"], json!([]));
        let uri = format!("/api/v1/blocks/{wario_id}");
        world.game("DELETE", &uri, &mario, Value::Null).await;
    }

    world.befriend(&mario, &wario).await;
    let (status, _) = world.challenge(&mario, wario_id).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(block(&mario, wario_id).await.0, StatusCode::OK);
    assert_eq!(world.current(&wario).await["match"]["state"], "cancelled");
}

/// Only friends challenge each other (docs/profiles.md, "Challenges"): the
/// two keep each other as friends, the challenged keeps a Mii profile of the
/// challenger's as a Mii friend, or the challenger's Discord says they are
/// friends there. The lists say it as the challenger sees it
/// (`do_not_disturb`); being available for random games changes nothing.
#[sqlx::test]
async fn only_friends_are_challenged(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let bowser = world.sign_in("Bowser").await;
    let (mario_id, bowser_id) = (world.id_of(&mario).await, world.id_of(&bowser).await);
    let challenge = async |discord_friend: bool| {
        let body =
            json!({"opponent_id": bowser_id, "rule_set": 1, "discord_friend": discord_friend});
        let (status, body) = world.send("POST", "/api/v1/matches", &mario, body).await;
        if status == StatusCode::CREATED {
            let id = body["id"].as_i64().unwrap();
            let (cancelled, _) = world
                .send(
                    "POST",
                    &format!("/api/v1/matches/{id}/cancel"),
                    &mario,
                    Value::Null,
                )
                .await;
            assert_eq!(cancelled, StatusCode::OK);
        }
        (status, body)
    };
    let bowser_for_mario = async || {
        let (_, found) = world
            .send(
                "GET",
                "/api/v1/players/search?q=bowser",
                &mario,
                Value::Null,
            )
            .await;
        found["players"][0]["do_not_disturb"].clone()
    };
    let befriend = async |token: &str, id: i64| {
        let (status, body) = world
            .send("POST", "/api/v1/friends", token, json!({ "player_id": id }))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    };

    // Strangers: refused, available for random games or not.
    assert_eq!(bowser_for_mario().await, json!(true));
    let (status, refused) = challenge(false).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("only friends"),
        "{refused}"
    );
    let (status, _) = world
        .send(
            "PUT",
            "/api/v1/me/available",
            &bowser,
            json!({"available": true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(challenge(false).await.0, StatusCode::CONFLICT);
    // Discord friends: the server takes Mario's word.
    assert_eq!(challenge(true).await.0, StatusCode::CREATED);

    // A request waiting for its answer isn't enough; accepted, it is.
    befriend(&mario, bowser_id).await;
    assert_eq!(bowser_for_mario().await, json!(true));
    assert_eq!(challenge(false).await.0, StatusCode::CONFLICT);
    befriend(&bowser, mario_id).await;
    assert_eq!(bowser_for_mario().await, json!(false));
    assert_eq!(challenge(false).await.0, StatusCode::CREATED);

    // Bowser removes Mario; then keeps him by his Mii instead.
    let (status, _) = world
        .send(
            "DELETE",
            &format!("/api/v1/friends/{mario_id}"),
            &bowser,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(challenge(false).await.0, StatusCode::CONFLICT);
    let mario_pid = world.wfc_login(3, "R4QEbbbbbbb").await;
    world.prove(&mario, mario_pid).await;
    let (status, _) = world
        .send(
            "POST",
            "/api/v1/friends/miis",
            &bowser,
            json!({"profile_id": mario_pid}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bowser_for_mario().await, json!(false));
    assert_eq!(challenge(false).await.0, StatusCode::CREATED);
    let (status, _) = world
        .send(
            "DELETE",
            &format!("/api/v1/friends/miis/{mario_pid}"),
            &bowser,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bowser_for_mario().await, json!(true));
}

#[sqlx::test]
async fn a_player_is_found_by_name_and_added(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let bowser = world.sign_in("Bowser").await;
    world.sign_in("BowserJr").await;
    sqlx::query("UPDATE players SET heartbeat_at = NULL WHERE display_name = 'BowserJr'")
        .execute(&world.pool)
        .await
        .unwrap();
    let search = async |token: &str, query: &str| {
        world
            .send(
                "GET",
                &format!("/api/v1/players/search?q={query}"),
                token,
                Value::Null,
            )
            .await
    };

    // Strangers by part of their name: online or not, and not to be
    // challenged.
    let (status, found) = search(&mario, "BOW").await;
    assert_eq!(status, StatusCode::OK, "{found}");
    let players = found["players"].as_array().unwrap();
    let shown: Vec<_> = players
        .iter()
        .map(|player| {
            (
                player["name"].as_str().unwrap(),
                player["online"].as_bool().unwrap(),
                player["friend"].as_bool().unwrap(),
                player["do_not_disturb"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("Bowser", true, false, true),
            ("BowserJr", false, false, true)
        ]
    );

    // Asked from the search, a request; accepted, a friend.
    let bowser_id = players[0]["id"].as_i64().unwrap();
    let (status, _) = world
        .send(
            "POST",
            "/api/v1/friends",
            &mario,
            json!({"player_id": bowser_id}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, found) = search(&mario, "bowser").await;
    assert_eq!(found["players"][0]["friend"], json!(false));
    assert_eq!(found["players"][0]["request"], "sent");
    world.befriend(&bowser, &mario).await;
    let (_, found) = search(&mario, "bowser").await;
    assert_eq!(found["players"][0]["friend"], json!(true));
    assert_eq!(found["players"][0]["do_not_disturb"], json!(false));

    // Never the one who searches; one character finds that name only;
    // nothing or too long is no search, and it needs a session.
    let (_, found) = search(&mario, "mario").await;
    assert_eq!(found["players"], json!([]));
    let (status, found) = search(&mario, "b").await;
    assert_eq!((status, &found["players"]), (StatusCode::OK, &json!([])));
    assert_eq!(search(&mario, "%20%20").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        search(&mario, &"b".repeat(33)).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(search("", "bowser").await.0, StatusCode::UNAUTHORIZED);
}

#[sqlx::test]
async fn a_player_s_own_standing_carries_their_ranked_ticket(pool: PgPool) {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use ring::signature::{ED25519, UnparsedPublicKey};

    let world = World::new(pool.clone());
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let mine = world.wfc_login(1, "R4QEaaaaaaa").await;
    let hers = world.wfc_login(2, "R4QEbbbbbbb").await;
    assert_eq!(world.prove(&mario, mine).await.0, StatusCode::OK);
    assert_eq!(world.prove(&peach, hers).await.0, StatusCode::OK);
    let path = |profile: i32| format!("/api/v1/wfc/{profile}/mariostrikers");

    // Mario's own profile: its ticket, with no ELO (the server has no
    // site's key), and the key it is checked with.
    let (status, body) = world.send("GET", &path(mine), &mario, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mariostrikers"], Value::Null);
    let ticket = STANDARD
        .decode(body["ranked_ticket"]["ticket"].as_str().unwrap())
        .unwrap();
    let key = STANDARD
        .decode(body["ranked_ticket"]["key"].as_str().unwrap())
        .unwrap();
    assert_eq!((ticket.len(), key.len()), (76, 32));
    assert_eq!(&ticket[0..4], &(mine as u32).to_le_bytes());
    assert_eq!(&ticket[4..8], &(-1i32).to_le_bytes());
    let mut signed = b"RRT1".to_vec();
    signed.extend_from_slice(&ticket[..12]);
    assert!(
        UnparsedPublicKey::new(&ED25519, &key)
            .verify(&signed, &ticket[12..])
            .is_ok()
    );

    // Peach's profile, asked by Mario for his RANKED rows: her standing and
    // her flag, never her ticket.
    sqlx::query("UPDATE players SET country = 'IT' WHERE display_name = 'Peach'")
        .execute(&pool)
        .await
        .unwrap();
    let (status, body) = world.send("GET", &path(hers), &mario, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"mariostrikers": null, "country": "IT", "avatar_url": null, "name": null})
    );
}

#[sqlx::test]
async fn a_wfc_profile_s_standing_needs_a_session(pool: PgPool) {
    let world = World::new(pool);
    let path = "/api/v1/wfc/1000000001/mariostrikers";
    let (status, _) = world.send("GET", path, "", Value::Null).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (_, signed_in) = world.mii_sign_in("Nelly", "198.51.100.1").await;
    let token = signed_in["token"].as_str().unwrap().to_owned();
    // A profile of nobody, on a server without the site's key: none.
    let (status, body) = world.send("GET", path, &token, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"mariostrikers": null, "country": null, "avatar_url": null, "name": null})
    );
}

/// Mario invites Peach, who accepts: a party of two that Mario leads. He
/// makes Peach the leader, and she takes him out (docs/profiles.md,
/// "Parties").
#[sqlx::test]
async fn a_party_forms_changes_its_leader_and_ends(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let luigi = world.sign_in("Luigi").await;
    world.befriend(&mario, &peach).await;
    world.befriend(&luigi, &mario).await;
    let luigi_id = world.id_of(&luigi).await;
    let mario_id = world.in_menus(&mario).await;
    let peach_id = world.in_menus(&peach).await;
    // Luigi's friend Mario as his launcher lists him: whether his party is
    // full.
    let mario_for_luigi = async || {
        let (status, lists) = world
            .send("GET", "/api/v1/players", &luigi, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK, "{lists}");
        assert_eq!(lists["friends"][0]["name"], "Mario");
        lists["friends"][0]["party"].clone()
    };

    // Nobody in a party yet.
    assert_eq!(world.party(&mario).await, alone(mario_id));
    let current = world.current(&mario).await;
    assert_eq!(
        (&current["party"], &current["poll_interval"]),
        (&alone(mario_id), &json!(5))
    );
    assert_eq!(mario_for_luigi().await, json!(false));

    // The invite: Peach sees it, and both games follow it closely.
    let (status, sent) = world.invite(&mario, peach_id).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!((&sent["id"], &sent["invites"]), (&json!(0), &json!([])));
    assert_eq!(ids(&sent["invites_sent"]), [peach_id]);
    about(&sent["invites_sent"][0]["expires_in"], 60);
    let invited = world.party(&peach).await;
    assert_eq!(invited["invites"][0]["from"]["name"], "Mario");
    about(&invited["invites"][0]["expires_in"], 60);
    assert_eq!(world.current(&peach).await["poll_interval"], 2);
    assert_eq!(world.current(&mario).await["poll_interval"], 2);

    // Accepted: a party, Mario its leader and first member.
    let (status, party) = world.join(&peach, mario_id).await;
    assert_eq!(status, StatusCode::OK, "{party}");
    assert_eq!(
        (&party["id"], &party["leader"], &party["guest"]),
        (&json!(1), &json!(mario_id), &json!(false))
    );
    assert_eq!(ids(&party["members"]), [mario_id, peach_id]);
    assert_eq!(
        (
            &party["members"][0]["online"],
            &party["members"][0]["party"]
        ),
        (&json!(true), &json!(true))
    );
    assert_eq!(
        (&party["invites"], &party["invites_sent"], &party["ended"]),
        (&json!([]), &json!([]), &Value::Null)
    );
    let current = world.current(&mario).await;
    assert_eq!(ids(&current["party"]["members"]), [mario_id, peach_id]);
    assert_eq!(current["poll_interval"], 2);
    assert_eq!(mario_for_luigi().await, json!(true));

    // Only the leader hands over, and only to the other member.
    let hand_over = async |token: &str, to: i64| {
        world
            .game(
                "PUT",
                "/api/v1/party/leader",
                token,
                json!({ "player_id": to }),
            )
            .await
    };
    assert_refused(
        &hand_over(&peach, mario_id).await,
        StatusCode::FORBIDDEN,
        "not_leader",
    );
    assert_refused(
        &hand_over(&mario, luigi_id).await,
        StatusCode::NOT_FOUND,
        "not_member",
    );
    let (status, party) = hand_over(&mario, peach_id).await;
    assert_eq!(status, StatusCode::OK, "{party}");
    assert_eq!(
        (&party["id"], &party["leader"]),
        (&json!(1), &json!(peach_id))
    );
    assert_eq!(ids(&party["members"]), [peach_id, mario_id]);

    // The leader Peach takes Mario out: the party ends, and Mario learns
    // why.
    let kick = async |token: &str, member: i64| {
        let uri = format!("/api/v1/party/members/{member}");
        world.game("DELETE", &uri, token, Value::Null).await
    };
    assert_refused(
        &kick(&mario, peach_id).await,
        StatusCode::FORBIDDEN,
        "not_leader",
    );
    for member in [peach_id, luigi_id] {
        assert_refused(
            &kick(&peach, member).await,
            StatusCode::NOT_FOUND,
            "not_member",
        );
    }
    let (status, party) = kick(&peach, mario_id).await;
    assert_eq!((status, party), (StatusCode::OK, alone(peach_id)));
    let kicked = world.party(&mario).await;
    assert_eq!((&kicked["id"], &kicked["members"]), (&json!(0), &json!([])));
    assert_eq!(
        (&kicked["ended"]["by"]["id"], &kicked["ended"]["why"]),
        (&json!(peach_id), &json!("kicked"))
    );
    assert!(kicked["ended"]["at"].is_i64(), "{kicked}");
    assert_eq!(world.current(&mario).await["poll_interval"], 5);
    assert_eq!(mario_for_luigi().await, json!(false));
    // Without a party, there is nobody to take out.
    assert_refused(
        &kick(&peach, mario_id).await,
        StatusCode::NOT_FOUND,
        "not_member",
    );
}

/// A member leaves: the party ends, and the other member learns why for two
/// minutes. Leaving sends a local player 2 away as well; with neither, it
/// does nothing.
#[sqlx::test]
async fn a_member_leaves_the_party(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    world.befriend(&mario, &peach).await;
    world.party_up(&mario, &peach).await;
    let mario_id = world.in_menus(&mario).await;
    let peach_id = world.in_menus(&peach).await;
    let leave = async |token: &str| {
        world
            .game("DELETE", "/api/v1/party", token, Value::Null)
            .await
    };

    // Peach leaves; again, and nothing more happens.
    for _ in 0..2 {
        let (status, left) = leave(&peach).await;
        assert_eq!((status, left), (StatusCode::OK, alone(peach_id)));
    }
    let behind = world.party(&mario).await;
    assert_eq!((&behind["id"], &behind["members"]), (&json!(0), &json!([])));
    assert_eq!(
        (&behind["ended"]["by"]["name"], &behind["ended"]["why"]),
        (&json!("Peach"), &json!("left"))
    );
    world.parties.pass(Duration::from_secs(parties::ENDED_SECS));
    assert_eq!(world.party(&mario).await, alone(mario_id));

    // A party Peach leads: Mario leaves it.
    let party = world.party_up(&peach, &mario).await;
    assert_eq!(
        (&party["id"], &party["leader"]),
        (&json!(2), &json!(peach_id))
    );
    let (status, left) = leave(&mario).await;
    assert_eq!((status, left), (StatusCode::OK, alone(mario_id)));
    let behind = world.party(&peach).await;
    assert_eq!(
        (&behind["ended"]["by"]["id"], &behind["ended"]["why"]),
        (&json!(mario_id), &json!("left"))
    );

    // Mario's local player 2 goes with a leave.
    let (status, party) = world.guest(&mario, true).await;
    assert_eq!((status, &party["guest"]), (StatusCode::OK, &json!(true)));
    let (status, left) = leave(&mario).await;
    assert_eq!((status, left), (StatusCode::OK, alone(mario_id)));
}

/// The invited player declines an invite, or its player takes it back.
#[sqlx::test]
async fn an_invite_is_declined_or_taken_back(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    world.befriend(&mario, &peach).await;
    let mario_id = world.in_menus(&mario).await;
    let peach_id = world.in_menus(&peach).await;
    let end = async |token: &str, other: i64| {
        let uri = format!("/api/v1/party/invites/{other}");
        world.game("DELETE", &uri, token, Value::Null).await
    };

    // Peach declines; again, and it is still gone.
    world.invite(&mario, peach_id).await;
    for _ in 0..2 {
        let (status, declined) = end(&peach, mario_id).await;
        assert_eq!((status, declined), (StatusCode::OK, alone(peach_id)));
    }
    assert_eq!(world.party(&mario).await, alone(mario_id));
    assert_refused(
        &world.join(&peach, mario_id).await,
        StatusCode::NOT_FOUND,
        "invite_gone",
    );

    // Mario takes his next one back.
    world.invite(&mario, peach_id).await;
    assert_eq!(ids(&world.party(&peach).await["invites"]), [mario_id]);
    let (status, withdrawn) = end(&mario, peach_id).await;
    assert_eq!((status, withdrawn), (StatusCode::OK, alone(mario_id)));
    assert_eq!(world.party(&peach).await, alone(peach_id));
}

/// Mario invites Peach and Daisy, the latest first in his list, and Peach
/// again: her invite waits its whole minute again. Then Peach invites Mario:
/// she joins his party, which he leads, and his invite to Daisy goes.
#[sqlx::test]
async fn invites_are_sent_again_and_cross(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let daisy = world.sign_in("Daisy").await;
    world.befriend(&mario, &peach).await;
    world.befriend(&mario, &daisy).await;
    let mario_id = world.in_menus(&mario).await;
    let peach_id = world.in_menus(&peach).await;
    let daisy_id = world.in_menus(&daisy).await;

    world.invite(&mario, peach_id).await;
    world.parties.pass(Duration::from_secs(30));
    let (status, sent) = world.invite(&mario, daisy_id).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(ids(&sent["invites_sent"]), [daisy_id, peach_id]);
    about(&sent["invites_sent"][1]["expires_in"], 30);
    let (status, sent) = world.invite(&mario, peach_id).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(ids(&sent["invites_sent"]), [peach_id, daisy_id]);
    about(&sent["invites_sent"][0]["expires_in"], 60);

    let (status, party) = world.invite(&peach, mario_id).await;
    assert_eq!(status, StatusCode::OK, "{party}");
    assert_eq!(
        (&party["id"], &party["leader"]),
        (&json!(1), &json!(mario_id))
    );
    assert_eq!(ids(&party["members"]), [mario_id, peach_id]);
    assert_eq!(world.party(&daisy).await, alone(daisy_id));
}

/// An invite waits a minute for its answer.
#[sqlx::test]
async fn an_invite_runs_out(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    world.befriend(&mario, &peach).await;
    let mario_id = world.in_menus(&mario).await;
    let peach_id = world.in_menus(&peach).await;

    world.invite(&mario, peach_id).await;
    world
        .parties
        .pass(Duration::from_secs(parties::INVITE_SECS - 5));
    about(&world.party(&peach).await["invites"][0]["expires_in"], 5);
    world.parties.pass(Duration::from_secs(5));
    assert_eq!(world.party(&peach).await, alone(peach_id));
    assert_eq!(world.party(&mario).await, alone(mario_id));
    assert_refused(
        &world.join(&peach, mario_id).await,
        StatusCode::NOT_FOUND,
        "invite_gone",
    );
    assert_eq!(world.current(&mario).await["poll_interval"], 5);
}

/// A member who closes Recharged ends the party, and a local player 2 goes
/// with its player's Recharged; a member who signs out leaves the party.
#[sqlx::test]
async fn a_party_ends_with_its_players_recharged(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let luigi = world.sign_in("Luigi").await;
    world.befriend(&mario, &peach).await;
    world.party_up(&mario, &peach).await;
    let peach_id = world.in_menus(&peach).await;
    let luigi_id = world.in_menus(&luigi).await;

    // Peach closed Recharged: Mario's next request ends the party.
    world.closed(peach_id).await;
    let behind = world.party(&mario).await;
    assert_eq!((&behind["id"], &behind["members"]), (&json!(0), &json!([])));
    assert_eq!(
        (&behind["ended"]["by"]["id"], &behind["ended"]["why"]),
        (&json!(peach_id), &json!("offline"))
    );
    // Back, she has no party, and nothing to learn.
    assert_eq!(world.party(&peach).await, alone(peach_id));

    // Luigi's local player 2 goes with his Recharged.
    assert_eq!(world.guest(&luigi, true).await.0, StatusCode::OK);
    world.closed(luigi_id).await;
    world.party(&mario).await;
    assert_eq!(world.party(&luigi).await, alone(luigi_id));

    // Peach joins again, and signs out: she left.
    world.party_up(&mario, &peach).await;
    let (status, _) = world
        .send("POST", "/api/v1/sign-out", &peach, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let behind = world.party(&mario).await;
    assert_eq!(
        (&behind["ended"]["by"]["id"], &behind["ended"]["why"]),
        (&json!(peach_id), &json!("left"))
    );
}

/// Only a friend is invited, while they have Recharged open, their game is
/// in its menus and no set of theirs goes on; an invite is accepted while
/// its player has Recharged open (docs/profiles.md, "Parties").
#[sqlx::test]
async fn invites_reach_friends_in_the_menus(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let luigi = world.sign_in("Luigi").await;
    let wario = world.sign_in("Wario").await;
    world.befriend(&mario, &peach).await;
    world.befriend(&luigi, &peach).await;
    let mario_id = world.in_menus(&mario).await;
    let peach_id = world.in_menus(&peach).await;
    let wario_id = world.in_menus(&wario).await;
    let invite = async |player_id: i64| world.invite(&mario, player_id).await;

    assert_refused(&invite(mario_id).await, StatusCode::BAD_REQUEST, "yourself");
    assert_refused(&invite(i64::MAX).await, StatusCode::NOT_FOUND, "no_player");
    assert_refused(
        &invite(wario_id).await,
        StatusCode::FORBIDDEN,
        "not_friends",
    );

    // Peach closed Recharged; open, it shows its launcher; then her game
    // plays a match.
    world.closed(peach_id).await;
    assert_refused(&invite(peach_id).await, StatusCode::CONFLICT, "offline");
    world.send("GET", "/api/v1/me", &peach, Value::Null).await;
    assert_refused(&invite(peach_id).await, StatusCode::CONFLICT, "busy");
    world
        .send_from("GET", "/api/v1/me", &peach, Some("match"), Value::Null)
        .await;
    assert_refused(&invite(peach_id).await, StatusCode::CONFLICT, "busy");

    // Back in the menus, Luigi challenges her: she is invited still. She
    // accepts: while the set goes on, nobody invites her.
    world.in_menus(&peach).await;
    let (status, challenge) = world.challenge(&luigi, peach_id).await;
    assert_eq!(status, StatusCode::CREATED, "{challenge}");
    assert_eq!(invite(peach_id).await.0, StatusCode::OK);
    let id = challenge["id"].as_i64().unwrap();
    let accept = format!("/api/v1/matches/{id}/accept");
    let (status, accepted) = world.game("POST", &accept, &peach, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    assert_refused(&invite(peach_id).await, StatusCode::CONFLICT, "busy");
    world.finished(id).await;
    assert_eq!(invite(peach_id).await.0, StatusCode::OK);

    // Mario closed Recharged: his invite waits, but isn't accepted until he
    // is back.
    world.closed(mario_id).await;
    assert_refused(
        &world.join(&peach, mario_id).await,
        StatusCode::CONFLICT,
        "offline",
    );
    world.in_menus(&mario).await;
    assert_eq!(world.join(&peach, mario_id).await.0, StatusCode::OK);
}

/// Discord friends who aren't friends here invite each other by the inviting
/// player's word, which the server takes as in a challenge; everything else
/// of an invite stays as it is for friends (docs/profiles.md, "Parties").
#[sqlx::test]
async fn discord_friends_make_a_party(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let mario_id = world.in_menus(&mario).await;
    let peach_id = world.in_menus(&peach).await;

    assert_refused(
        &world.invite(&mario, peach_id).await,
        StatusCode::FORBIDDEN,
        "not_friends",
    );
    world.closed(peach_id).await;
    assert_refused(
        &world.invite_discord_friend(&mario, peach_id).await,
        StatusCode::CONFLICT,
        "offline",
    );
    world.in_menus(&peach).await;
    let (status, sent) = world.invite_discord_friend(&mario, peach_id).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(sent["invites_sent"][0]["to"]["id"], json!(peach_id));

    // Peach, whose Discord isn't connected, accepts: an invite is enough.
    let (status, party) = world.join(&peach, mario_id).await;
    assert_eq!(status, StatusCode::OK, "{party}");
    assert_eq!(party["leader"], json!(mario_id));
    assert_eq!(party["members"][1]["friend"], json!(false));
}

/// A party of two, or a player with a local player 2, is full: nobody
/// invites its players, and they invite nobody. Five of a player's invites
/// wait at most; one sent again, or one that crosses another, is no new one.
#[sqlx::test]
async fn a_full_party_takes_no_invites(pool: PgPool) {
    let world = World::new(pool);
    let names = [
        "Mario", "Peach", "Luigi", "Wario", "Toad", "Bowser", "Koopa", "Daisy", "Yoshi", "Waluigi",
    ];
    let mut tokens = Vec::new();
    for name in names {
        tokens.push(world.sign_in(name).await);
    }
    let [
        mario,
        peach,
        luigi,
        wario,
        toad,
        bowser,
        koopa,
        daisy,
        yoshi,
        waluigi,
    ]: [String; 10] = tokens.try_into().unwrap();
    let friends = [
        &peach, &luigi, &wario, &toad, &bowser, &koopa, &daisy, &yoshi, &waluigi,
    ];
    for friend in friends {
        world.befriend(&mario, friend).await;
    }
    world.befriend(&daisy, &yoshi).await;
    let mario_id = world.in_menus(&mario).await;
    let mut friend_ids = Vec::new();
    for friend in friends {
        friend_ids.push(world.in_menus(friend).await);
    }
    let [
        peach_id,
        luigi_id,
        wario_id,
        toad_id,
        bowser_id,
        koopa_id,
        daisy_id,
        yoshi_id,
        waluigi_id,
    ] = friend_ids[..]
    else {
        unreachable!()
    };

    // Daisy and Yoshi are a party; a local player 2 plays with Waluigi.
    world.party_up(&daisy, &yoshi).await;
    assert_eq!(world.guest(&waluigi, true).await.0, StatusCode::OK);
    for full in [daisy_id, yoshi_id, waluigi_id] {
        assert_refused(
            &world.invite(&mario, full).await,
            StatusCode::CONFLICT,
            "in_party",
        );
    }
    for full in [&daisy, &yoshi, &waluigi] {
        assert_refused(
            &world.invite(full, mario_id).await,
            StatusCode::CONFLICT,
            "party_full",
        );
    }
    assert_eq!(world.guest(&mario, true).await.0, StatusCode::OK);
    assert_refused(
        &world.invite(&mario, peach_id).await,
        StatusCode::CONFLICT,
        "party_full",
    );
    assert_eq!(world.guest(&mario, false).await.0, StatusCode::OK);

    // Five invites wait; a sixth is refused, one sent again isn't new.
    for to in [peach_id, luigi_id, wario_id, toad_id, bowser_id] {
        assert_eq!(world.invite(&mario, to).await.0, StatusCode::OK);
    }
    assert_refused(
        &world.invite(&mario, koopa_id).await,
        StatusCode::CONFLICT,
        "too_many_invites",
    );
    let (status, sent) = world.invite(&mario, peach_id).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!(
        ids(&sent["invites_sent"]),
        [peach_id, bowser_id, toad_id, wario_id, luigi_id]
    );

    // Koopa invites Mario, who invites him back: their party forms, and
    // Mario's other invites go.
    assert_eq!(world.invite(&koopa, mario_id).await.0, StatusCode::OK);
    let (status, party) = world.invite(&mario, koopa_id).await;
    assert_eq!(status, StatusCode::OK, "{party}");
    assert_eq!(
        (&party["leader"], &party["invites_sent"]),
        (&json!(koopa_id), &json!([]))
    );
    assert_eq!(ids(&party["members"]), [koopa_id, mario_id]);
    assert_eq!(world.party(&peach).await, alone(peach_id));
    for to in [peach_id, luigi_id] {
        assert_refused(
            &world.invite(&mario, to).await,
            StatusCode::CONFLICT,
            "party_full",
        );
    }
}

/// A local player 2 plays with Mario: his party is full, and his invites
/// either way go. Nobody in a party of two has one.
#[sqlx::test]
async fn a_local_player_2_plays_with_the_player(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let luigi = world.sign_in("Luigi").await;
    world.befriend(&mario, &peach).await;
    world.befriend(&luigi, &mario).await;
    world.befriend(&peach, &luigi).await;
    let mario_id = world.in_menus(&mario).await;
    let peach_id = world.in_menus(&peach).await;
    let luigi_id = world.in_menus(&luigi).await;

    // Mario's invite to Peach and Luigi's to him go.
    world.invite(&mario, peach_id).await;
    world.invite(&luigi, mario_id).await;
    let mut with_guest = alone(mario_id);
    with_guest["guest"] = json!(true);
    assert_eq!(
        world.guest(&mario, true).await,
        (StatusCode::OK, with_guest.clone())
    );
    assert_eq!(world.party(&peach).await, alone(peach_id));
    assert_eq!(world.party(&luigi).await, alone(luigi_id));
    let current = world.current(&mario).await;
    assert_eq!(
        (&current["party"], &current["poll_interval"]),
        (&with_guest, &json!(2))
    );
    let (_, lists) = world
        .game("GET", "/api/v1/players", &peach, Value::Null)
        .await;
    let listed = lists["friends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|friend| friend["id"] == mario_id)
        .unwrap();
    assert_eq!(listed["party"], true);
    // Again: nothing changes.
    assert_eq!(
        world.guest(&mario, true).await,
        (StatusCode::OK, with_guest)
    );

    // Peach and Luigi are a party: no room for one.
    world.party_up(&peach, &luigi).await;
    for token in [&peach, &luigi] {
        assert_refused(
            &world.guest(token, true).await,
            StatusCode::CONFLICT,
            "party_full",
        );
    }

    // Mario's goes; again, and nothing changes.
    for _ in 0..2 {
        assert_eq!(
            world.guest(&mario, false).await,
            (StatusCode::OK, alone(mario_id))
        );
    }
}

/// A set of games that don't play two against one has as many players on both
/// sides: a local player 2 on each, or on neither. They stay as many while
/// the set goes on.
#[sqlx::test]
async fn a_set_has_as_many_players_on_both_sides(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let daisy = world.sign_in("Daisy").await;
    let bowser = world.sign_in("Bowser").await;
    world.befriend(&mario, &daisy).await;
    world.befriend(&mario, &bowser).await;
    let mario_id = world.in_menus(&mario).await;
    let daisy_id = world.in_menus(&daisy).await;
    let bowser_id = world.in_menus(&bowser).await;
    let post = async |token: &str, path: &str| world.game("POST", path, token, Value::Null).await;

    // A local player 2 plays with Mario, none with Bowser.
    assert_eq!(world.guest(&mario, true).await.0, StatusCode::OK);
    assert_refused(
        &world.challenge(&mario, bowser_id).await,
        StatusCode::CONFLICT,
        "party_shape",
    );
    assert_refused(
        &world.challenge(&bowser, mario_id).await,
        StatusCode::CONFLICT,
        "party_shape",
    );

    // And one with Daisy: two on each side.
    assert_eq!(world.guest(&daisy, true).await.0, StatusCode::OK);
    let (status, challenge) = world.challenge(&mario, daisy_id).await;
    assert_eq!(status, StatusCode::CREATED, "{challenge}");
    assert_eq!(challenge["local_players"], json!({"you": 2, "opponent": 2}));
    let id = challenge["id"].as_i64().unwrap();
    let accept = format!("/api/v1/matches/{id}/accept");
    // Mario's goes before Daisy accepts: refused; back, she accepts.
    assert_eq!(world.guest(&mario, false).await.0, StatusCode::OK);
    let current = world.current(&daisy).await;
    assert_eq!(
        current["match"]["local_players"],
        json!({"you": 2, "opponent": 1})
    );
    assert_eq!(current["party"]["guest"], true);
    assert!(current["poll_interval"].as_u64().unwrap() <= 2, "{current}");
    assert_refused(
        &post(&daisy, &accept).await,
        StatusCode::CONFLICT,
        "party_shape",
    );
    assert_eq!(world.guest(&mario, true).await.0, StatusCode::OK);
    let (status, go) = post(&daisy, &accept).await;
    assert_eq!(status, StatusCode::OK, "{go}");
    assert_eq!(
        (&go["stage"], &go["local_players"]),
        (&json!("go"), &json!({"you": 2, "opponent": 2}))
    );

    // While the set goes on, neither sends theirs away.
    for token in [&mario, &daisy] {
        assert_refused(
            &world.guest(token, false).await,
            StatusCode::CONFLICT,
            "busy",
        );
        assert_eq!(world.guest(token, true).await.0, StatusCode::OK);
    }

    // After it, Mario's goes: no rematch while Daisy's stays.
    world.finished(id).await;
    assert_eq!(world.guest(&mario, false).await.0, StatusCode::OK);
    let rematch = format!("/api/v1/matches/{id}/rematch");
    for token in [&mario, &daisy] {
        assert_refused(
            &post(token, &rematch).await,
            StatusCode::CONFLICT,
            "party_shape",
        );
    }
    assert_eq!(world.guest(&daisy, false).await.0, StatusCode::OK);
    let (status, offered) = post(&mario, &rematch).await;
    assert_eq!(status, StatusCode::OK, "{offered}");
    assert_eq!(
        (&offered["stage"], &offered["local_players"]),
        (&json!("invited"), &json!({"you": 1, "opponent": 1}))
    );
}

/// Two against one at two computers (docs/profiles.md, "Two against one"): a
/// player with a local player 2 plays one alone, either way round, once both
/// games say they play it; the challenge, the accept and the rematch of a
/// game that doesn't are refused. The two games meet as any two.
#[sqlx::test]
async fn a_local_pair_plays_one_alone(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let bowser = world.sign_in("Bowser").await;
    world.befriend(&mario, &bowser).await;
    let pids = proven(&world, &[&mario, &bowser]).await;
    let mario_id = world.in_menus(&mario).await;
    let bowser_id = world.in_menus(&bowser).await;
    let post = async |token: &str, path: &str, body: Value| {
        world
            .game("POST", &format!("/api/v1/matches{path}"), token, body)
            .await
    };
    let challenge = |opponent: i64| json!({"opponent_id": opponent, "rule_set": 1, "uneven": true});
    let plays = json!({"uneven": true});
    let computers = |set: &Value| (set["uneven"].clone(), set["local_players"].clone());

    // A local player 2 plays with Bowser, and Mario alone challenges them.
    assert_eq!(world.guest(&bowser, true).await.0, StatusCode::OK);
    assert_refused(
        &world.challenge(&mario, bowser_id).await,
        StatusCode::CONFLICT,
        "party_shape",
    );
    let (status, made) = post(&mario, "", challenge(bowser_id)).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(
        computers(&made),
        (json!(true), json!({"you": 1, "opponent": 2}))
    );
    assert!(made.get("team").is_none(), "{made}");
    let id = made["id"].as_i64().unwrap();
    let accept = format!("/{id}/accept");
    assert_refused(
        &post(&bowser, &accept, Value::Null).await,
        StatusCode::CONFLICT,
        "party_shape",
    );
    let (status, go) = post(&bowser, &accept, plays.clone()).await;
    assert_eq!((status, &go["stage"]), (StatusCode::OK, &json!("go")));
    assert_eq!(
        computers(&go),
        (json!(true), json!({"you": 2, "opponent": 1}))
    );

    // Their local player 2 stays while it goes on; the two games meet.
    assert_refused(
        &world.guest(&bowser, false).await,
        StatusCode::CONFLICT,
        "busy",
    );
    for (index, (token, pid)) in [(&bowser, pids[1]), (&mario, pids[0])]
        .into_iter()
        .enumerate()
    {
        let body = json!({"profile_id": pid, "rules_hash": made["rules_hash"]});
        let (status, answer) = post(token, &format!("/{id}/ready"), body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["paired"], index == 1, "{index}");
    }
    assert_eq!(
        world.pairings.visible_to(pids[1]),
        Visible::Only(vec![pids[0]])
    );

    // Played again, offered by Bowser: Mario's rematch accepts it.
    world.finished(id).await;
    let rematch = format!("/{id}/rematch");
    assert_refused(
        &post(&bowser, &rematch, Value::Null).await,
        StatusCode::CONFLICT,
        "party_shape",
    );
    let (status, offered) = post(&bowser, &rematch, plays.clone()).await;
    assert_eq!(status, StatusCode::OK, "{offered}");
    assert_eq!(
        (&offered["stage"], &offered["uneven"]),
        (&json!("invited"), &json!(true))
    );
    assert_refused(
        &post(&mario, &rematch, Value::Null).await,
        StatusCode::CONFLICT,
        "party_shape",
    );
    let (status, again) = post(&mario, &rematch, plays.clone()).await;
    assert_eq!(
        (status, &again["id"], &again["stage"], &again["uneven"]),
        (StatusCode::OK, &offered["id"], &json!("go"), &json!(true))
    );
    world.finished(offered["id"].as_i64().unwrap()).await;

    // Bowser challenges, and his local player 2 goes before the accept: one
    // against one, which needs nothing new.
    let (status, made) = post(&bowser, "", challenge(mario_id)).await;
    assert_eq!(
        (status, &made["uneven"]),
        (StatusCode::CREATED, &json!(true))
    );
    assert_eq!(world.guest(&bowser, false).await.0, StatusCode::OK);
    let id = made["id"].as_i64().unwrap();
    let (status, go) = post(&mario, &format!("/{id}/accept"), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{go}");
    assert_eq!(
        computers(&go),
        (json!(false), json!({"you": 1, "opponent": 1}))
    );
    world.finished(id).await;

    // The other way round, Mario's game never said it plays two against
    // one: the accept is refused.
    let (status, made) = world.challenge(&mario, bowser_id).await;
    assert_eq!(
        (status, &made["uneven"]),
        (StatusCode::CREATED, &json!(false))
    );
    assert_eq!(world.guest(&bowser, true).await.0, StatusCode::OK);
    let id = made["id"].as_i64().unwrap();
    assert_refused(
        &post(&bowser, &format!("/{id}/accept"), plays).await,
        StatusCode::CONFLICT,
        "party_shape",
    );
}

/// Two against one at three computers, with a ready check (docs/profiles.md,
/// "Two against one"): a party of two and one alone, whose games all say
/// they play it. Their three games meet; a local player 2 who comes in
/// between calls the ready check off.
#[sqlx::test]
async fn a_party_plays_one_alone_in_three_games(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let bowser = world.sign_in("Bowser").await;
    world.befriend(&mario, &peach).await;
    world.befriend(&mario, &bowser).await;
    let pids = proven(&world, &[&mario, &peach, &bowser]).await;
    world.party_up(&mario, &peach).await;
    let mario_id = world.in_menus(&mario).await;
    let peach_id = world.in_menus(&peach).await;
    let bowser_id = world.in_menus(&bowser).await;
    let challenge = async || {
        let body =
            json!({"opponent_id": mario_id, "rule_set": 1, "ready_check": true, "uneven": true});
        let (status, made) = world.game("POST", "/api/v1/matches", &bowser, body).await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        made
    };
    let answer = async |token: &str, id: i64, body: Value| {
        let path = format!("/api/v1/matches/{id}/ready-check");
        world.game("POST", &path, token, body).await
    };
    let ready = json!({"ready": true, "uneven": true});

    let made = challenge().await;
    let id = made["id"].as_i64().unwrap();
    assert_eq!(
        (&made["uneven"], &made["team"]["games"]),
        (&json!(true), &json!(3))
    );
    assert_eq!(
        computers(&made),
        [
            computer(bowser_id, "yours", 1, "ready"),
            computer(mario_id, "theirs", 1, "waiting"),
            computer(peach_id, "theirs", 1, "waiting"),
        ]
    );
    // The partner's game must play it too.
    let (status, waiting) = answer(&mario, id, ready.clone()).await;
    assert_eq!(
        (status, &waiting["stage"]),
        (StatusCode::OK, &json!("invited"))
    );
    assert_refused(
        &answer(&peach, id, json!({"ready": true})).await,
        StatusCode::CONFLICT,
        "party_shape",
    );
    let (status, went) = answer(&peach, id, ready.clone()).await;
    assert_eq!(
        (status, &went["stage"], &went["uneven"]),
        (StatusCode::OK, &json!("go"), &json!(true))
    );
    let game = |pid: i32| json!({"profile_id": pid, "rules_hash": made["rules_hash"]});
    for (index, (token, pid)) in [(&bowser, pids[2]), (&mario, pids[0]), (&peach, pids[1])]
        .into_iter()
        .enumerate()
    {
        let (status, answer) = world
            .send(
                "POST",
                &format!("/api/v1/matches/{id}/ready"),
                token,
                game(pid),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["paired"], index == 2, "{index}");
    }
    let mut others = vec![pids[0], pids[1]];
    others.sort_unstable();
    assert_eq!(world.pairings.visible_to(pids[2]), Visible::Only(others));
    world.finished(id).await;

    // A local player 2 comes to Bowser during the next ready check: two
    // against two is another set.
    let made = challenge().await;
    let id = made["id"].as_i64().unwrap();
    assert_eq!(world.guest(&bowser, true).await.0, StatusCode::OK);
    assert_eq!(world.current(&mario).await["match"]["state"], "cancelled");
    let (status, _) = answer(&mario, id, ready).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

/// A party of two plays no one-on-one set (docs/profiles.md, "Sets of a
/// party") while the games don't say they play two against one: its leader
/// plays only another full side, its other member starts and answers none,
/// and nobody alone plays one with them.
#[sqlx::test]
async fn a_party_of_two_plays_no_one_on_one(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let bowser = world.sign_in("Bowser").await;
    let wario = world.sign_in("Wario").await;
    let toad = world.sign_in("Toad").await;
    world.befriend(&mario, &peach).await;
    world.befriend(&mario, &bowser).await;
    world.befriend(&peach, &bowser).await;
    world.befriend(&peach, &wario).await;
    world.befriend(&toad, &mario).await;
    world.befriend(&toad, &peach).await;
    let mario_id = world.in_menus(&mario).await;
    let peach_id = world.in_menus(&peach).await;
    let bowser_id = world.in_menus(&bowser).await;
    let post =
        async |token: &str, path: String| world.game("POST", &path, token, Value::Null).await;
    let id = |created: (StatusCode, Value)| {
        assert_eq!(created.0, StatusCode::CREATED, "{}", created.1);
        created.1["id"].as_i64().unwrap()
    };

    // Before the party: Mario played a set with Bowser, who challenges him
    // again; Wario challenges Peach.
    let earlier = id(world.challenge(&mario, bowser_id).await);
    let accepted = post(&bowser, format!("/api/v1/matches/{earlier}/accept")).await;
    assert_eq!(accepted.0, StatusCode::OK, "{}", accepted.1);
    world.finished(earlier).await;
    let bowsers = id(world.challenge(&bowser, mario_id).await);
    let warios = id(world.challenge(&wario, peach_id).await);
    world.party_up(&mario, &peach).await;

    // The leader plays nobody alone, and the other member starts nothing;
    // neither searches.
    assert_refused(
        &world.challenge(&mario, bowser_id).await,
        StatusCode::CONFLICT,
        "party_shape",
    );
    assert_refused(
        &world.challenge(&peach, bowser_id).await,
        StatusCode::FORBIDDEN,
        "not_leader",
    );
    let search = json!({"rule_set": 1, "game": "R4QE"});
    for (token, status, code) in [
        (&mario, StatusCode::CONFLICT, "in_party"),
        (&peach, StatusCode::FORBIDDEN, "not_leader"),
    ] {
        assert_refused(
            &world
                .game("POST", "/api/v1/search", token, search.clone())
                .await,
            status,
            code,
        );
    }
    assert_refused(
        &post(&mario, format!("/api/v1/matches/{bowsers}/accept")).await,
        StatusCode::CONFLICT,
        "party_shape",
    );
    assert_refused(
        &post(&peach, format!("/api/v1/matches/{warios}/accept")).await,
        StatusCode::FORBIDDEN,
        "not_leader",
    );
    assert_refused(
        &post(&mario, format!("/api/v1/matches/{earlier}/rematch")).await,
        StatusCode::CONFLICT,
        "party_shape",
    );

    // Nobody alone plays one with them either; Peach is challenged through
    // her leader.
    assert_refused(
        &world.challenge(&toad, mario_id).await,
        StatusCode::CONFLICT,
        "party_shape",
    );
    assert_refused(
        &world.challenge(&toad, peach_id).await,
        StatusCode::CONFLICT,
        "in_party",
    );
    assert_refused(
        &post(&bowser, format!("/api/v1/matches/{earlier}/rematch")).await,
        StatusCode::CONFLICT,
        "party_shape",
    );

    // Mario leaves the party: he takes Bowser's challenge.
    world
        .game("DELETE", "/api/v1/party", &mario, Value::Null)
        .await;
    let (status, go) = post(&mario, format!("/api/v1/matches/{bowsers}/accept")).await;
    assert_eq!((status, &go["stage"]), (StatusCode::OK, &json!("go")));
}

/// Players with their games' WFC logins proven, one console each: their
/// profile ids.
async fn proven(world: &World, players: &[&str]) -> Vec<i32> {
    let mut pids = Vec::new();
    for (user, token) in (1..).zip(players) {
        let pid = world.wfc_login(user, &format!("R4QE{user:07}")).await;
        assert_eq!(world.prove(token, pid).await.0, StatusCode::OK);
        pids.push(pid);
    }
    pids
}

/// Two parties of two play a set (docs/profiles.md, "Sets of a party"): the
/// leaders challenge and answer, the partners see it from their side, and
/// the four games, one per computer, meet in RANKED once all are ready. Only
/// the leaders report.
#[sqlx::test]
async fn two_parties_play_a_set_of_four_games(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let bowser = world.sign_in("Bowser").await;
    let wario = world.sign_in("Wario").await;
    let toad = world.sign_in("Toad").await;
    world.befriend(&mario, &peach).await;
    world.befriend(&bowser, &wario).await;
    world.befriend(&mario, &bowser).await;
    let pids = proven(&world, &[&mario, &peach, &bowser, &wario]).await;
    world.party_up(&mario, &peach).await;
    world.party_up(&bowser, &wario).await;
    let bowser_id = world.in_menus(&bowser).await;
    let wario_id = world.in_menus(&wario).await;
    let post =
        async |token: &str, path: String| world.game("POST", &path, token, Value::Null).await;
    let team = |set: &Value| {
        let team = &set["team"];
        (
            team["you"].clone(),
            team["partner"]["name"].clone(),
            team["opponent_partner"]["name"].clone(),
            team["games"].clone(),
        )
    };

    // Only a leader challenges, and only the other side's leader.
    assert_refused(
        &world.challenge(&peach, bowser_id).await,
        StatusCode::FORBIDDEN,
        "not_leader",
    );
    assert_refused(
        &world.challenge(&mario, wario_id).await,
        StatusCode::CONFLICT,
        "in_party",
    );
    let (status, challenge) = world.challenge(&mario, bowser_id).await;
    assert_eq!(status, StatusCode::CREATED, "{challenge}");
    let id = challenge["id"].as_i64().unwrap();
    assert_eq!(
        team(&challenge),
        (json!("leader"), json!("Peach"), json!("Wario"), json!(4))
    );
    assert_eq!(
        challenge["team"]["partner"]["wfc"][0]["profile_id"],
        pids[1]
    );
    assert_eq!(challenge["team"]["partner"]["online"], true);

    // The partners see it from their side: Peach from Mario's, Wario from
    // Bowser's; nobody else does.
    let seen = world.current(&peach).await["match"].clone();
    assert_eq!(
        (&seen["id"], &seen["stage"], &seen["side"]),
        (&json!(id), &json!("invited"), &json!("challenger"))
    );
    assert_eq!(
        (&seen["opponent"]["name"], &seen["first_pick"]),
        (&json!("Bowser"), &json!("you"))
    );
    assert_eq!(
        team(&seen),
        (json!("partner"), json!("Mario"), json!("Wario"), json!(4))
    );
    let (status, seen) = world
        .game("GET", &format!("/api/v1/matches/{id}"), &wario, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{seen}");
    assert_eq!(
        (
            &seen["side"],
            &seen["opponent"]["name"],
            &seen["first_pick"]
        ),
        (&json!("challenged"), &json!("Mario"), &json!("opponent"))
    );
    assert_eq!(seen["local_players"], json!({"you": 1, "opponent": 1}));
    assert_eq!(
        team(&seen),
        (json!("partner"), json!("Bowser"), json!("Peach"), json!(4))
    );
    let (status, _) = world
        .game("GET", &format!("/api/v1/matches/{id}"), &toad, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The partners have no say in it.
    for (token, action) in [(&wario, "accept"), (&wario, "decline"), (&peach, "cancel")] {
        assert_refused(
            &post(token, format!("/api/v1/matches/{id}/{action}")).await,
            StatusCode::FORBIDDEN,
            "not_leader",
        );
    }
    let (status, accepted) = post(&bowser, format!("/api/v1/matches/{id}/accept")).await;
    assert_eq!((status, &accepted["stage"]), (StatusCode::OK, &json!("go")));
    assert_refused(
        &world
            .game(
                "POST",
                &format!("/api/v1/matches/{id}/ready-to-play"),
                &peach,
                json!({"ready": true}),
            )
            .await,
        StatusCode::FORBIDDEN,
        "not_leader",
    );

    // Each game says it is ready; the set is paired once all four are, and
    // a game's ranked search then lists the three others.
    let ready = |pid: i32| json!({"profile_id": pid, "rules_hash": challenge["rules_hash"]});
    for (index, token) in [&peach, &mario, &bowser, &wario].into_iter().enumerate() {
        let pid = pids[[1, 0, 2, 3][index]];
        let (status, answer) = world
            .send(
                "POST",
                &format!("/api/v1/matches/{id}/ready"),
                token,
                ready(pid),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(
            answer,
            json!({"paired": index == 3, "replaced": false}),
            "{index}"
        );
        if index < 3 {
            assert_eq!(world.pairings.visible_to(pid), Visible::Nobody);
        }
    }
    for &pid in &pids {
        let mut others: Vec<i32> = pids.iter().copied().filter(|&other| other != pid).collect();
        others.sort_unstable();
        assert_eq!(world.pairings.visible_to(pid), Visible::Only(others));
    }
    let playing = world.current(&wario).await["match"].clone();
    assert_eq!(
        (&playing["stage"], &playing["paired"], &playing["you_ready"]),
        (&json!("playing"), &json!(true), &json!(true))
    );

    // A partner neither reports nor forfeits; the leaders' reports settle
    // the set, and each partner sees its outcome from their side.
    let report = games([3, 1], [2, 0]);
    let uri = |action: &str| format!("/api/v1/matches/{id}/{action}");
    assert_refused(
        &world
            .send("POST", &uri("report"), &peach, report.clone())
            .await,
        StatusCode::FORBIDDEN,
        "not_leader",
    );
    assert_refused(
        &world
            .send("POST", &uri("forfeit"), &wario, json!({"games": []}))
            .await,
        StatusCode::FORBIDDEN,
        "not_leader",
    );
    let (status, _) = world
        .send("POST", &uri("report"), &mario, report.clone())
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, settled) = world
        .send("POST", &uri("report"), &bowser, mirrored(&report))
        .await;
    assert_eq!(
        (status, &settled["state"]),
        (StatusCode::OK, &json!("finished"))
    );
    for (token, winner, my_score) in [(&peach, "you", 3), (&wario, "opponent", 1)] {
        let ended = world.current(token).await["match"].clone();
        assert_eq!(
            (
                &ended["stage"],
                &ended["winner"],
                &ended["games"][0]["my_score"]
            ),
            (&json!("finished"), &json!(winner), &json!(my_score))
        );
    }
    assert_eq!(world.pairings.visible_to(pids[1]), Visible::Everyone);
    assert_refused(
        &post(&peach, uri("rematch")).await,
        StatusCode::FORBIDDEN,
        "not_leader",
    );
}

/// A partner's game stops on its way to the match (docs/profiles.md, "Sets of
/// a party"): the set needs it, so it waits for Ready to play! again, and the
/// other games see that and leave their search. Readying stays the leaders'.
#[sqlx::test]
async fn a_partners_game_that_stops_sets_the_set_back(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let bowser = world.sign_in("Bowser").await;
    let wario = world.sign_in("Wario").await;
    world.befriend(&mario, &peach).await;
    world.befriend(&bowser, &wario).await;
    world.befriend(&mario, &bowser).await;
    let tokens = [&mario, &peach, &bowser, &wario].map(String::as_str);
    let pids = proven(&world, &tokens).await;
    world.party_up(&mario, &peach).await;
    world.party_up(&bowser, &wario).await;
    let bowser_id = world.in_menus(&bowser).await;
    world.in_menus(&wario).await;
    let (status, made) = world.challenge(&mario, bowser_id).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let id = made["id"].as_i64().unwrap();
    let uri = |action: &str| format!("/api/v1/matches/{id}/{action}");
    let (status, _) = world
        .game("POST", &uri("accept"), &bowser, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    let says = async |token: &str, ready: bool| {
        world
            .game(
                "POST",
                &uri("ready-to-play"),
                token,
                json!({"ready": ready}),
            )
            .await
    };
    let game_ready = async |player: usize| {
        let body = json!({"profile_id": pids[player], "rules_hash": made["rules_hash"]});
        let (status, answer) = world
            .send("POST", &uri("ready"), tokens[player], body)
            .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        answer["paired"].clone()
    };
    let standing = async |token: &str| {
        let set = world.current(token).await["match"].clone();
        (
            set["stage"].clone(),
            set["you_ready"].clone(),
            set["opponent_ready"].clone(),
        )
    };
    for player in 0..4 {
        assert_eq!(game_ready(player).await, player == 3);
    }
    assert_eq!(
        standing(&mario).await,
        (json!("playing"), json!(true), json!(true))
    );

    // Wario's game stops with a popup: the set is open again, and his side
    // is the one that is not ready.
    let (status, back) = says(&wario, false).await;
    assert_eq!(
        (status, &back["stage"], &back["you_ready"]),
        (StatusCode::OK, &json!("open"), &json!(false))
    );
    assert_eq!(
        standing(&mario).await,
        (json!("open"), json!(true), json!(false))
    );
    assert_eq!(
        standing(&bowser).await,
        (json!("open"), json!(false), json!(true))
    );
    // Nobody meets in RANKED meanwhile.
    for (player, &pid) in pids.iter().enumerate().take(3) {
        assert_eq!(game_ready(player).await, false);
        assert_eq!(world.pairings.visible_to(pid), Visible::Nobody);
    }

    // The other games leave it too. Both leaders are ready again, or one is:
    // a partner's game that says so late changes nothing.
    for token in [&mario, &peach, &bowser] {
        assert_eq!(says(token, false).await.0, StatusCode::OK);
    }
    assert_eq!(says(&mario, true).await.0, StatusCode::OK);
    let (status, waits) = says(&peach, false).await;
    assert_eq!(
        (status, &waits["stage"], &waits["you_ready"]),
        (StatusCode::OK, &json!("open"), &json!(true))
    );
    assert_refused(
        &says(&wario, true).await,
        StatusCode::FORBIDDEN,
        "not_leader",
    );
    let (status, went) = says(&bowser, true).await;
    assert_eq!((status, &went["stage"]), (StatusCode::OK, &json!("go")));
    for player in 0..4 {
        assert_eq!(game_ready(player).await, player == 3);
    }

    // With a result no partner's game sets it back any more.
    let report = games([3, 1], [2, 0]);
    let (status, _) = world.send("POST", &uri("report"), &mario, report).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(says(&wario, false).await.0, StatusCode::CONFLICT);
    assert_eq!(standing(&mario).await.0, "playing");
}

/// A party plays a player with a local player 2 (docs/profiles.md, "Sets of
/// a party"): three games, the party's two and the pair's one.
#[sqlx::test]
async fn a_party_plays_a_local_pair_in_three_games(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let bowser = world.sign_in("Bowser").await;
    world.befriend(&mario, &peach).await;
    world.befriend(&mario, &bowser).await;
    let pids = proven(&world, &[&mario, &peach, &bowser]).await;
    world.party_up(&mario, &peach).await;
    let mario_id = world.in_menus(&mario).await;
    assert_eq!(world.guest(&bowser, true).await.0, StatusCode::OK);

    let (status, challenge) = world.challenge(&bowser, mario_id).await;
    assert_eq!(status, StatusCode::CREATED, "{challenge}");
    let id = challenge["id"].as_i64().unwrap();
    assert_eq!(challenge["local_players"], json!({"you": 2, "opponent": 1}));
    assert_eq!(
        (
            &challenge["team"]["you"],
            &challenge["team"]["opponent_partner"]["name"],
            &challenge["team"]["games"]
        ),
        (&json!("leader"), &json!("Peach"), &json!(3))
    );
    assert!(challenge["team"].get("partner").is_none(), "{challenge}");
    let seen = world.current(&peach).await["match"].clone();
    assert_eq!(
        (
            &seen["team"]["you"],
            &seen["team"]["partner"]["name"],
            &seen["team"]["games"]
        ),
        (&json!("partner"), &json!("Mario"), &json!(3))
    );
    assert!(seen["team"].get("opponent_partner").is_none(), "{seen}");
    assert_eq!(seen["local_players"], json!({"you": 1, "opponent": 2}));

    let (status, accepted) = world
        .game(
            "POST",
            &format!("/api/v1/matches/{id}/accept"),
            &mario,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    let ready = |pid: i32| json!({"profile_id": pid, "rules_hash": challenge["rules_hash"]});
    for (index, (token, pid)) in [(&bowser, pids[2]), (&mario, pids[0]), (&peach, pids[1])]
        .into_iter()
        .enumerate()
    {
        let (status, answer) = world
            .send(
                "POST",
                &format!("/api/v1/matches/{id}/ready"),
                token,
                ready(pid),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["paired"], index == 2, "{index}");
    }
    let mut others = vec![pids[0], pids[1]];
    others.sort_unstable();
    assert_eq!(world.pairings.visible_to(pids[2]), Visible::Only(others));
}

/// A party stays as it was while its set goes on (docs/profiles.md, "Sets
/// of a party"): before the accept it may change, and the accept takes it
/// as it stands; then neither member leaves, the leader takes nobody out
/// nor hands over, and a partner who closes Recharged ends the set.
#[sqlx::test]
async fn a_party_stays_together_while_its_set_goes_on(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let bowser = world.sign_in("Bowser").await;
    let wario = world.sign_in("Wario").await;
    world.befriend(&mario, &peach).await;
    world.befriend(&bowser, &wario).await;
    world.befriend(&mario, &bowser).await;
    world.party_up(&mario, &peach).await;
    world.party_up(&bowser, &wario).await;
    let peach_id = world.in_menus(&peach).await;
    let bowser_id = world.in_menus(&bowser).await;
    let wario_id = world.in_menus(&wario).await;
    let (status, challenge) = world.challenge(&mario, bowser_id).await;
    assert_eq!(status, StatusCode::CREATED, "{challenge}");
    let id = challenge["id"].as_i64().unwrap();
    let accept = async || {
        world
            .game(
                "POST",
                &format!("/api/v1/matches/{id}/accept"),
                &bowser,
                Value::Null,
            )
            .await
    };

    // Wario leaves before Bowser accepts: Bowser alone can't; back, he can.
    let (status, _) = world
        .game("DELETE", "/api/v1/party", &wario, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_refused(&accept().await, StatusCode::CONFLICT, "party_shape");
    world.party_up(&bowser, &wario).await;
    let (status, accepted) = accept().await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    assert_eq!(accepted["team"]["partner"]["name"], "Wario");

    // Now nobody leaves, takes out or hands over.
    for token in [&peach, &mario, &wario] {
        assert_refused(
            &world
                .game("DELETE", "/api/v1/party", token, Value::Null)
                .await,
            StatusCode::CONFLICT,
            "in_set",
        );
    }
    assert_refused(
        &world
            .game(
                "DELETE",
                &format!("/api/v1/party/members/{wario_id}"),
                &bowser,
                Value::Null,
            )
            .await,
        StatusCode::CONFLICT,
        "in_set",
    );
    assert_refused(
        &world
            .game(
                "PUT",
                "/api/v1/party/leader",
                &mario,
                json!({ "player_id": peach_id }),
            )
            .await,
        StatusCode::CONFLICT,
        "in_set",
    );

    // Peach closes Recharged: her party ends, and so does the set.
    world.closed(peach_id).await;
    let current = world.current(&mario).await;
    assert_eq!(
        (&current["match"]["id"], &current["match"]["stage"]),
        (&json!(id), &json!("dissolved"))
    );
    assert_eq!(
        (
            &current["party"]["ended"]["by"]["id"],
            &current["party"]["ended"]["why"]
        ),
        (&json!(peach_id), &json!("offline"))
    );
    // The other party is still one, and may change again.
    assert_eq!(
        ids(&world.party(&bowser).await["members"]),
        [bowser_id, wario_id]
    );
    let (status, _) = world
        .game("DELETE", "/api/v1/party", &wario, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
}

/// A search asks only players of its player's shape: nobody in a party of
/// two, and a player with a local player 2 only another one, as one without
/// only one without. A party that forms stops its players' searches.
#[sqlx::test]
async fn a_search_pairs_players_of_one_shape(pool: PgPool) {
    let world = World::new(pool);
    let mut tokens = Vec::new();
    for name in ["Mario", "Peach", "Luigi", "Daisy", "Wario"] {
        tokens.push(world.sign_in(name).await);
    }
    let [mario, peach, luigi, daisy, wario]: [String; 5] = tokens.try_into().unwrap();
    for token in [&peach, &luigi, &daisy, &wario] {
        let (status, _) = world
            .send(
                "PUT",
                "/api/v1/me/available",
                token,
                json!({"available": true}),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
    }
    world.befriend(&mario, &luigi).await;
    world.befriend(&daisy, &wario).await;
    // Peach, Luigi, Daisy and Wario take challenges; Daisy and Wario are a
    // party, and a local player 2 plays with Peach.
    world.party_up(&daisy, &wario).await;
    assert_eq!(world.guest(&peach, true).await.0, StatusCode::OK);
    let search = json!({"rule_set": 1, "game": "R4QE"});
    let searched = async |token: &str| {
        let (status, body) = world
            .game("POST", "/api/v1/search", token, search.clone())
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        world.current(token).await
    };
    let decline = async |token: &str, current: &Value| {
        let id = current["match"]["id"].as_i64().unwrap();
        let uri = format!("/api/v1/matches/{id}/decline");
        let (status, _) = world.game("POST", &uri, token, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
    };

    // Mario alone: only Luigi is asked. He declines, and nobody else is.
    let now = searched(&mario).await;
    assert_eq!(
        (&now["search"]["asked"], &now["match"]["opponent"]["name"]),
        (&json!(1), &json!("Luigi"))
    );
    decline(&luigi, &now).await;
    let now = world.current(&mario).await;
    assert_eq!(now["search"]["asked"], 1);
    assert_ne!(now["match"]["state"], "challenged");

    // Mario with a local player 2: only Peach.
    let (status, _) = world
        .game("DELETE", "/api/v1/search", &mario, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(world.guest(&mario, true).await.0, StatusCode::OK);
    let now = searched(&mario).await;
    assert_eq!(
        (&now["search"]["asked"], &now["match"]["opponent"]["name"]),
        (&json!(1), &json!("Peach"))
    );
    decline(&peach, &now).await;
    let now = world.current(&mario).await;
    assert_eq!(now["search"]["asked"], 1);
    assert_ne!(now["match"]["state"], "challenged");

    // Luigi searches: nobody of his shape is free. Mario stops, his local
    // player 2 goes, and he invites Luigi to a party: Luigi's search stops.
    world
        .game("DELETE", "/api/v1/search", &mario, Value::Null)
        .await;
    assert_eq!(world.guest(&mario, false).await.0, StatusCode::OK);
    let now = searched(&luigi).await;
    assert_eq!(now["search"]["asked"], 0);
    let party = world.party_up(&mario, &luigi).await;
    assert_eq!(party["members"].as_array().unwrap().len(), 2);
    assert_eq!(world.current(&luigi).await["search"], Value::Null);
}

/// Parties and local players 2 of others change nothing for players without
/// either: their sets, polls, lists and sign-out stay as they were.
#[sqlx::test]
async fn players_alone_play_as_before(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let daisy = world.sign_in("Daisy").await;
    let bowser = world.sign_in("Bowser").await;
    let wario = world.sign_in("Wario").await;
    world.befriend(&mario, &peach).await;
    world.befriend(&bowser, &wario).await;
    world.befriend(&bowser, &mario).await;
    world.befriend(&bowser, &daisy).await;
    let bowser_id = world.in_menus(&bowser).await;
    let wario_id = world.in_menus(&wario).await;
    world.in_menus(&daisy).await;
    world.party_up(&mario, &peach).await;
    assert_eq!(world.guest(&daisy, true).await.0, StatusCode::OK);
    let post =
        async |token: &str, path: String| world.game("POST", &path, token, Value::Null).await;

    // Bowser and Wario see no party, and their games ask as often as before.
    for (token, id) in [(&bowser, bowser_id), (&wario, wario_id)] {
        let current = world.current(token).await;
        assert_eq!(
            (&current["party"], &current["poll_interval"]),
            (&alone(id), &json!(5))
        );
    }

    // Their set and its rematch go as before, a player on each side.
    let (status, challenge) = world.challenge(&bowser, wario_id).await;
    assert_eq!(status, StatusCode::CREATED, "{challenge}");
    assert_eq!(challenge["local_players"], json!({"you": 1, "opponent": 1}));
    let id = challenge["id"].as_i64().unwrap();
    let current = world.current(&wario).await;
    assert_eq!(
        (&current["party"], &current["poll_interval"]),
        (&alone(wario_id), &json!(2))
    );
    let (status, go) = post(&wario, format!("/api/v1/matches/{id}/accept")).await;
    assert_eq!((status, &go["stage"]), (StatusCode::OK, &json!("go")));
    world.finished(id).await;
    assert_eq!(world.current(&bowser).await["poll_interval"], 5);
    let rematch = format!("/api/v1/matches/{id}/rematch");
    let (status, offered) = post(&bowser, rematch.clone()).await;
    assert_eq!(
        (status, &offered["stage"]),
        (StatusCode::OK, &json!("invited"))
    );
    let (status, taken) = post(&wario, rematch).await;
    assert_eq!(
        (status, &taken["stage"], &taken["local_players"]),
        (
            StatusCode::OK,
            &json!("go"),
            &json!({"you": 1, "opponent": 1})
        )
    );

    // Bowser's list says who has a full party: Mario with Peach, Daisy with
    // her local player 2.
    let (status, lists) = world
        .send("GET", "/api/v1/players", &bowser, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{lists}");
    let mut parties: Vec<(String, bool)> = lists["friends"]
        .as_array()
        .unwrap()
        .iter()
        .map(|friend| {
            let name = friend["name"].as_str().unwrap().to_owned();
            (name, friend["party"].as_bool().unwrap())
        })
        .collect();
    parties.sort();
    assert_eq!(
        parties,
        [
            ("Daisy".to_owned(), true),
            ("Mario".to_owned(), true),
            ("Wario".to_owned(), false)
        ]
    );

    // Wario signs out as before; the party and the local player 2 stay.
    let (status, _) = world
        .send("POST", "/api/v1/sign-out", &wario, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        world.party(&peach).await["members"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(world.party(&daisy).await["guest"], true);
}

/// A party of two plays a set together against the game's CPU
/// (docs/profiles.md, "Co-op against the CPU"): only its leader starts one,
/// with a partner who has Recharged open; it goes at once, each sees the
/// other as the opponent, and the first report settles it for both.
#[sqlx::test]
async fn a_party_plays_a_co_op_set_against_the_cpu(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let toad = world.sign_in("Toad").await;
    world.befriend(&mario, &peach).await;
    let pids = proven(&world, &[&mario, &peach]).await;
    let mario_id = world.in_menus(&mario).await;
    let peach_id = world.in_menus(&peach).await;
    world.in_menus(&toad).await;
    let rules = |skill: &str| {
        json!({"tweaks": [], "skill": skill, "limit": "time", "time": 180, "goals": 5,
               "games": 3, "stadium": "random"})
    };
    let coop =
        async |token: &str, body: Value| world.game("POST", "/api/v1/matches", token, body).await;
    let training = json!({"coop": true, "rules": rules("training"), "name": "Practice"});

    // Alone, or with a local player 2, nobody plays one.
    assert_refused(
        &coop(&mario, training.clone()).await,
        StatusCode::CONFLICT,
        "party_shape",
    );
    assert_eq!(world.guest(&toad, true).await.0, StatusCode::OK);
    assert_refused(
        &coop(&toad, training.clone()).await,
        StatusCode::CONFLICT,
        "party_shape",
    );

    // In a party only the leader starts one, with no opponent, by rules the
    // game has, while the partner has Recharged open.
    world.party_up(&mario, &peach).await;
    assert_refused(
        &coop(&peach, training.clone()).await,
        StatusCode::FORBIDDEN,
        "not_leader",
    );
    let mut with_opponent = training.clone();
    with_opponent["opponent_id"] = json!(peach_id);
    let (status, _) = coop(&mario, with_opponent).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = coop(&mario, json!({"coop": true, "rules": rules("godlike")})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    world.closed(peach_id).await;
    assert_refused(
        &coop(&mario, training.clone()).await,
        StatusCode::CONFLICT,
        "partner_offline",
    );
    world.in_menus(&peach).await;

    let (status, made) = coop(&mario, training.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let id = made["id"].as_i64().unwrap();
    let seen_by = |made: &Value| {
        (
            made["coop"].clone(),
            made["state"].clone(),
            made["stage"].clone(),
            made["side"].clone(),
            made["opponent"]["id"].clone(),
            made["first_pick"].clone(),
            made["local_players"].clone(),
            made["you_ready"].clone(),
            made["opponent_ready"].clone(),
        )
    };
    assert_eq!(
        seen_by(&made),
        (
            json!(true),
            json!("accepted"),
            json!("go"),
            json!("challenger"),
            json!(peach_id),
            Value::Null,
            json!({"you": 1, "opponent": 1}),
            json!(true),
            json!(true),
        )
    );
    assert_eq!(
        (
            &made["rule_set"],
            &made["rules"]["skill"],
            &made["coop_result"]
        ),
        (&json!("Practice"), &json!("training"), &Value::Null)
    );
    assert!(made.get("team").is_none(), "{made}");
    let seen = world.current(&peach).await["match"].clone();
    assert_eq!(
        seen_by(&seen),
        (
            json!(true),
            json!("accepted"),
            json!("go"),
            json!("challenged"),
            json!(mario_id),
            Value::Null,
            json!({"you": 1, "opponent": 1}),
            json!(true),
            json!(true),
        )
    );
    let (status, seen) = world
        .game("GET", &format!("/api/v1/matches/{id}"), &peach, Value::Null)
        .await;
    assert_eq!((status, &seen["coop"]), (StatusCode::OK, &json!(true)));

    // Both are busy with it; the party stays as it is until it is over.
    let (status, _) = coop(&mario, training.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_refused(
        &world
            .game("DELETE", "/api/v1/party", &peach, Value::Null)
            .await,
        StatusCode::CONFLICT,
        "in_set",
    );

    // Ready to play! as any set's: taken back, it stops; a stopped one gives
    // way to the next.
    let uri = |id: i64, action: &str| format!("/api/v1/matches/{id}/{action}");
    let (status, stopped) = world
        .game(
            "POST",
            &uri(id, "ready-to-play"),
            &peach,
            json!({"ready": false}),
        )
        .await;
    assert_eq!(
        (status, &stopped["stage"], &stopped["opponent_ready"]),
        (StatusCode::OK, &json!("open"), &json!(true))
    );
    let (status, made) = coop(&mario, training.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let (status, old) = world
        .game("GET", &format!("/api/v1/matches/{id}"), &mario, Value::Null)
        .await;
    assert_eq!(
        (status, &old["state"]),
        (StatusCode::OK, &json!("cancelled"))
    );
    let id = made["id"].as_i64().unwrap();

    // The two games meet; nobody forfeits.
    let ready = |pid: i32| json!({"profile_id": pid, "rules_hash": made["rules_hash"]});
    for (index, (token, pid)) in [(&mario, pids[0]), (&peach, pids[1])]
        .into_iter()
        .enumerate()
    {
        let (status, answer) = world
            .send("POST", &uri(id, "ready"), token, ready(pid))
            .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["paired"], index == 1, "{index}");
    }
    assert_eq!(
        world.pairings.visible_to(pids[0]),
        Visible::Only(vec![pids[1]])
    );
    let (status, _) = world
        .send("POST", &uri(id, "forfeit"), &mario, json!({"games": []}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Peach's report, from the players' side, settles it: they won. Mario's
    // is kept and changes nothing; a third one is refused.
    let (status, settled) = world
        .send("POST", &uri(id, "report"), &peach, games([3, 1], [2, 2]))
        .await;
    assert_eq!(
        (
            status,
            &settled["state"],
            &settled["winner"],
            &settled["coop_result"]
        ),
        (
            StatusCode::OK,
            &json!("finished"),
            &json!("you"),
            &json!("players")
        )
    );
    let (status, kept) = world
        .send("POST", &uri(id, "report"), &mario, games([0, 4], [0, 4]))
        .await;
    assert_eq!(
        (status, &kept["state"], &kept["winner"], &kept["reported"]),
        (
            StatusCode::OK,
            &json!("finished"),
            &json!("you"),
            &json!(true)
        )
    );
    let (status, _) = world
        .send("POST", &uri(id, "report"), &mario, games([0, 4], [0, 4]))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let ended = world.current(&peach).await["match"].clone();
    assert_eq!(
        (&ended["winner"], &ended["games"][0]["my_score"]),
        (&json!("you"), &json!(3))
    );
    assert_eq!(world.pairings.visible_to(pids[0]), Visible::Everyone);

    // Only the leader plays it again, at once, and picks the stadium.
    assert_refused(
        &world
            .game("POST", &uri(id, "rematch"), &peach, Value::Null)
            .await,
        StatusCode::FORBIDDEN,
        "not_leader",
    );
    let (status, again) = world
        .game(
            "POST",
            &uri(id, "rematch"),
            &mario,
            json!({"stadium": "lava_pit"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(
        (
            &again["coop"],
            &again["stage"],
            &again["rematch_of"],
            &again["rules"]["stadium"],
            &again["rules"]["skill"],
        ),
        (
            &json!(true),
            &json!("go"),
            &json!(id),
            &json!("lava_pit"),
            &json!("training"),
        )
    );

    // The CPU wins this one, for both; then a draw; then a set that broke
    // off before anything counted ends without a result.
    let mut id = again["id"].as_i64().unwrap();
    for (report, winner, result) in [
        (games([0, 2], [1, 3]), "opponent", "cpu"),
        (games([2, 1], [0, 1]), "draw", "draw"),
    ] {
        let (status, settled) = world.send("POST", &uri(id, "report"), &mario, report).await;
        assert_eq!(status, StatusCode::OK, "{settled}");
        for token in [&mario, &peach] {
            let ended = world.current(token).await["match"].clone();
            assert_eq!(
                (&ended["id"], &ended["winner"], &ended["coop_result"]),
                (&json!(id), &json!(winner), &json!(result))
            );
        }
        let (status, again) = world
            .game("POST", &uri(id, "rematch"), &mario, Value::Null)
            .await;
        assert_eq!((status, &again["stage"]), (StatusCode::OK, &json!("go")));
        id = again["id"].as_i64().unwrap();
    }
    let broken = json!({"games": [
        {"my_score": 0, "opponent_score": 0, "my_captain": "mario", "opponent_captain": "bowser",
         "stadium": "the_palace", "interrupted": true, "played": 0.5},
    ]});
    let (status, ended) = world.send("POST", &uri(id, "report"), &peach, broken).await;
    assert_eq!(
        (
            status,
            &ended["stage"],
            &ended["winner"],
            &ended["coop_result"]
        ),
        (
            StatusCode::OK,
            &json!("dissolved"),
            &Value::Null,
            &Value::Null
        )
    );

    // Nobody played against them: their recent players stay empty.
    for token in [&mario, &peach] {
        let (status, lists) = world
            .send("GET", "/api/v1/players", token, Value::Null)
            .await;
        assert_eq!((status, &lists["recent"]), (StatusCode::OK, &json!([])));
    }
}

/// A co-op set is played again by the same party, led by the one who asks
/// (docs/profiles.md, "Co-op against the CPU"): not after the partner left
/// or closed Recharged.
#[sqlx::test]
async fn a_co_op_rematch_needs_the_same_party(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let luigi = world.sign_in("Luigi").await;
    world.befriend(&mario, &peach).await;
    world.befriend(&mario, &luigi).await;
    world.befriend(&peach, &luigi).await;
    world.party_up(&mario, &peach).await;
    let peach_id = world.in_menus(&peach).await;
    let (status, made) = world
        .game(
            "POST",
            "/api/v1/matches",
            &mario,
            json!({"coop": true, "rule_set": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let id = made["id"].as_i64().unwrap();
    let rematch = format!("/api/v1/matches/{id}/rematch");

    // Not before it was played.
    let (status, _) = world.game("POST", &rematch, &mario, Value::Null).await;
    assert_eq!(status, StatusCode::CONFLICT);
    world.finished(id).await;

    // Peach closed Recharged: no rematch, and her party ends.
    world.closed(peach_id).await;
    assert_refused(
        &world.game("POST", &rematch, &mario, Value::Null).await,
        StatusCode::CONFLICT,
        "partner_offline",
    );
    world.party(&mario).await;
    assert_refused(
        &world.game("POST", &rematch, &mario, Value::Null).await,
        StatusCode::CONFLICT,
        "party_shape",
    );

    // Back, she leads a party with Luigi: hers is another one.
    world.party_up(&peach, &luigi).await;
    assert_refused(
        &world.game("POST", &rematch, &peach, Value::Null).await,
        StatusCode::CONFLICT,
        "party_shape",
    );

    // With Mario again, now as its leader: she plays it again, leading it.
    world
        .game("DELETE", "/api/v1/party", &luigi, Value::Null)
        .await;
    world.party_up(&peach, &mario).await;
    let (status, again) = world.game("POST", &rematch, &peach, Value::Null).await;
    assert_eq!(
        (
            status,
            &again["stage"],
            &again["side"],
            &again["rematch_of"]
        ),
        (
            StatusCode::OK,
            &json!("go"),
            &json!("challenger"),
            &json!(id)
        )
    );
    assert_eq!(again["opponent"]["name"], "Mario");
}

/// The computers of a set's ready check as `set` shows them
/// (docs/profiles.md, "Ready checks"): each one's player, team, players and
/// answer.
fn computers(set: &Value) -> Vec<(i64, String, i64, String)> {
    set["ready_check"]["computers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|computer| {
            (
                computer["player_id"].as_i64().unwrap(),
                computer["team"].as_str().unwrap().to_owned(),
                computer["players"].as_i64().unwrap(),
                computer["answer"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// A computer of a ready check: `(player, team, players, answer)`.
fn computer(player: i64, team: &str, players: i64, answer: &str) -> (i64, String, i64, String) {
    (player, team.into(), players, answer.into())
}

/// The set `id`'s ready check started `seconds` ago.
async fn started_ago(world: &World, id: i64, seconds: i64) {
    sqlx::query(
        "UPDATE matches SET created_at = now() - make_interval(secs => $2) WHERE match_id = $1",
    )
    .bind(id)
    .bind(seconds as f64)
    .execute(&world.pool)
    .await
    .unwrap();
}

/// A co-op set with a ready check (docs/profiles.md, "Ready checks"): it
/// waits for the partner's READY, ends with a NOT NOW or the leader's
/// call-off, after 60 seconds, or when the party ends, and a rematch asks
/// again.
#[sqlx::test]
async fn a_co_op_ready_check_waits_for_the_partner(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    world.befriend(&mario, &peach).await;
    let mario_id = world.in_menus(&mario).await;
    let peach_id = world.in_menus(&peach).await;
    world.party_up(&mario, &peach).await;
    let coop = json!({"coop": true, "rule_set": 1, "ready_check": true});
    let start = async || {
        let (status, made) = world
            .game("POST", "/api/v1/matches", &mario, coop.clone())
            .await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        made
    };
    let answer = async |token: &str, id: i64, body: Value| {
        let path = format!("/api/v1/matches/{id}/ready-check");
        world.game("POST", &path, token, body).await
    };

    // It waits for Peach, whom Mario's start doesn't make ready.
    let made = start().await;
    let id = made["id"].as_i64().unwrap();
    assert_eq!(
        (&made["state"], &made["stage"], &made["coop"]),
        (&json!("challenged"), &json!("invited"), &json!(true))
    );
    let check = &made["ready_check"];
    assert_eq!(
        (&check["started_by"], &check["ended_by"]),
        (&json!(mario_id), &Value::Null)
    );
    about(&check["expires_in"], 60);
    assert_eq!(
        computers(&made),
        [
            computer(mario_id, "yours", 1, "ready"),
            computer(peach_id, "yours", 1, "waiting"),
        ]
    );
    let seen = world.current(&peach).await;
    assert_eq!(seen["match"]["stage"], "invited");
    assert_eq!(seen["poll_interval"], 2);
    assert_eq!(computers(&seen["match"]), computers(&made));
    // Nobody starts another meanwhile; only Mario's turn picks a stadium,
    // and a rematch's at that.
    let (status, _) = world
        .game("POST", "/api/v1/matches", &mario, coop.clone())
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = answer(&peach, id, json!({"ready": true, "stadium": "the_palace"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Peach's READY makes it go at once.
    let (status, went) = answer(&peach, id, json!({"ready": true})).await;
    assert_eq!(status, StatusCode::OK, "{went}");
    assert_eq!(
        (
            &went["state"],
            &went["stage"],
            &went["ready_check"]["expires_in"]
        ),
        (&json!("accepted"), &json!("go"), &json!(0))
    );
    assert_eq!(
        computers(&went),
        [
            computer(mario_id, "yours", 1, "ready"),
            computer(peach_id, "yours", 1, "ready"),
        ]
    );
    let (status, _) = answer(&peach, id, json!({"ready": true})).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // A rematch asks again.
    world.finished(id).await;
    let path = format!("/api/v1/matches/{id}/rematch");
    let (status, again) = world
        .game("POST", &path, &mario, json!({"ready_check": true}))
        .await;
    assert_eq!(
        (status, &again["stage"]),
        (StatusCode::OK, &json!("invited"))
    );
    let again_id = again["id"].as_i64().unwrap();

    // Peach's NOT NOW ends it for both, and says who.
    let (status, declined) = answer(&peach, again_id, json!({"ready": false})).await;
    assert_eq!(status, StatusCode::OK, "{declined}");
    let seen = world.current(&mario).await["match"].clone();
    assert_eq!(
        (
            &seen["state"],
            &seen["stage"],
            &seen["ready_check"]["ended_by"]
        ),
        (&json!("declined"), &json!("dissolved"), &json!(peach_id))
    );
    assert_eq!(
        computers(&seen),
        [
            computer(mario_id, "yours", 1, "ready"),
            computer(peach_id, "yours", 1, "not_now"),
        ]
    );

    // Mario calls the next one off.
    let id = start().await["id"].as_i64().unwrap();
    let (status, off) = world
        .game(
            "POST",
            &format!("/api/v1/matches/{id}/cancel"),
            &mario,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{off}");
    assert_eq!(
        (&off["state"], &off["ready_check"]["ended_by"]),
        (&json!("cancelled"), &json!(mario_id))
    );
    assert_eq!(computers(&off)[0].3, "not_now");

    // Unanswered for 60 seconds, it expires.
    let id = start().await["id"].as_i64().unwrap();
    started_ago(&world, id, 59).await;
    assert_eq!(world.current(&peach).await["match"]["stage"], "invited");
    started_ago(&world, id, 61).await;
    world.current(&peach).await;
    let (_, seen) = world
        .game("GET", &format!("/api/v1/matches/{id}"), &peach, Value::Null)
        .await;
    assert_eq!(
        (
            &seen["state"],
            &seen["reason"],
            &seen["ready_check"]["ended_by"]
        ),
        (&json!("expired"), &json!("expired"), &Value::Null)
    );
    assert_eq!(computers(&seen)[1].3, "waiting");
    let (status, _) = answer(&peach, id, json!({"ready": true})).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Peach leaves the party: its ready check ends.
    let id = start().await["id"].as_i64().unwrap();
    let (status, _) = world
        .game("DELETE", "/api/v1/party", &peach, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    let seen = world.current(&mario).await["match"].clone();
    assert_eq!(
        (
            &seen["id"],
            &seen["state"],
            &seen["ready_check"]["ended_by"]
        ),
        (&json!(id), &json!("cancelled"), &Value::Null)
    );

    // A set without a ready check takes no answer to one.
    world.party_up(&mario, &peach).await;
    let (status, plain) = world
        .game(
            "POST",
            "/api/v1/matches",
            &mario,
            json!({"coop": true, "rule_set": 1}),
        )
        .await;
    assert_eq!(
        (status, &plain["stage"]),
        (StatusCode::CREATED, &json!("go"))
    );
    assert_eq!(plain["ready_check"], Value::Null);
    let (status, _) = answer(
        &peach,
        plain["id"].as_i64().unwrap(),
        json!({"ready": true}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

/// A set is viewable only when its challenger asked for it and the
/// challenged player's accept agreed (docs/profiles.md, "Viewable sets"); its
/// rematch is asked again.
#[sqlx::test]
async fn a_set_is_viewable_when_both_say_so(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let bowser = world.sign_in("Bowser").await;
    world.befriend(&mario, &bowser).await;
    world.in_menus(&mario).await;
    let bowser_id = world.in_menus(&bowser).await;
    // The set after Mario's challenge and Bowser's accept.
    let set = async |asked: Value, answered: Value| {
        let mut body = json!({"opponent_id": bowser_id, "rule_set": 1});
        if asked != Value::Null {
            body["viewable"] = asked.clone();
        }
        let (status, made) = world.game("POST", "/api/v1/matches", &mario, body).await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        let wanted = json!(asked == json!(true));
        assert_eq!(made["viewable"], wanted);
        // The challenged player sees what they are asked.
        assert_eq!(world.current(&bowser).await["match"]["viewable"], wanted);
        let id = made["id"].as_i64().unwrap();
        let path = format!("/api/v1/matches/{id}/accept");
        let (status, set) = world.game("POST", &path, &bowser, answered).await;
        assert_eq!(status, StatusCode::OK, "{set}");
        assert_eq!(set["stage"], "go", "{set}");
        assert_eq!(
            world.current(&mario).await["match"]["viewable"],
            set["viewable"]
        );
        (id, set["viewable"].as_bool().unwrap())
    };
    let ended = async |id: i64| world.finished(id).await;
    let yes = json!({"viewable": true});
    for (asked, answered, viewable) in [
        // A game from before 1.2.12 says nothing.
        (Value::Null, Value::Null, false),
        (Value::Null, yes.clone(), false),
        (json!(false), yes.clone(), false),
        (json!(true), Value::Null, false),
        (json!(true), json!({"viewable": false}), false),
        (json!(true), yes.clone(), true),
    ] {
        let (id, public) = set(asked.clone(), answered.clone()).await;
        assert_eq!(public, viewable, "{asked} {answered}");
        ended(id).await;
    }

    // The rematch is asked for it and answered as a challenge.
    let (id, _) = set(json!(true), yes.clone()).await;
    ended(id).await;
    let rematch = async |token: &str, id: i64, viewable: bool| {
        let path = format!("/api/v1/matches/{id}/rematch");
        let body = json!({ "viewable": viewable });
        let (status, set) = world.game("POST", &path, token, body).await;
        assert!(status.is_success(), "{set}");
        set
    };
    let offered = rematch(&mario, id, true).await;
    assert_eq!(
        (&offered["stage"], &offered["viewable"]),
        (&json!("invited"), &json!(true))
    );
    // The other's own rematch accepts it, with their answer.
    let again = rematch(&bowser, id, true).await;
    assert_eq!(
        (&again["stage"], &again["viewable"]),
        (&json!("go"), &json!(true))
    );
    let id = again["id"].as_i64().unwrap();
    ended(id).await;
    let offered = rematch(&bowser, id, true).await;
    assert_eq!(offered["viewable"], json!(true));
    let again = rematch(&mario, id, false).await;
    assert_eq!(
        (&again["stage"], &again["viewable"]),
        (&json!("go"), &json!(false))
    );
    // Nor when the one who asks for the rematch doesn't want it any more.
    let id = again["id"].as_i64().unwrap();
    ended(id).await;
    assert_eq!(rematch(&bowser, id, false).await["viewable"], json!(false));
    assert_eq!(rematch(&mario, id, true).await["viewable"], json!(false));
}

/// With a ready check every computer's READY says whether anyone may watch
/// (docs/profiles.md, "Viewable sets"): one without it is enough for a no.
#[sqlx::test]
async fn a_ready_check_asks_every_computer_for_spectators(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let bowser = world.sign_in("Bowser").await;
    let wario = world.sign_in("Wario").await;
    world.befriend(&mario, &peach).await;
    world.befriend(&bowser, &wario).await;
    world.befriend(&mario, &bowser).await;
    for token in [&mario, &peach, &wario] {
        world.in_menus(token).await;
    }
    let bowser_id = world.in_menus(&bowser).await;
    world.party_up(&mario, &peach).await;
    world.party_up(&bowser, &wario).await;
    let plain = json!({"ready": true});
    let yes = json!({"ready": true, "viewable": true});
    // What Mario's own READY says again doesn't count: he asked for it.
    for (answers, viewable) in [
        (
            [
                (&mario, &plain),
                (&peach, &yes),
                (&bowser, &yes),
                (&wario, &yes),
            ],
            true,
        ),
        (
            [
                (&mario, &yes),
                (&peach, &yes),
                (&bowser, &yes),
                (&wario, &plain),
            ],
            false,
        ),
        (
            [
                (&mario, &yes),
                (&peach, &plain),
                (&bowser, &yes),
                (&wario, &yes),
            ],
            false,
        ),
    ] {
        let body = json!({"opponent_id": bowser_id, "rule_set": 1, "ready_check": true,
                          "viewable": true});
        let (status, made) = world.game("POST", "/api/v1/matches", &mario, body).await;
        assert_eq!(
            (status, &made["viewable"]),
            (StatusCode::CREATED, &json!(true)),
            "{made}"
        );
        let id = made["id"].as_i64().unwrap();
        let mut set = made;
        for (token, answer) in answers {
            let path = format!("/api/v1/matches/{id}/ready-check");
            let (status, answered) = world.game("POST", &path, token, answer.clone()).await;
            assert_eq!(status, StatusCode::OK, "{answered}");
            set = answered;
        }
        assert_eq!(
            (&set["stage"], &set["viewable"]),
            (&json!("go"), &json!(viewable)),
            "{set}"
        );
        world.finished(id).await;
    }
}

/// A set of two parties with a ready check (docs/profiles.md, "Ready
/// checks"): all four computers answer, the challenged leader's accept
/// among them, and the last READY makes it go; a partner's NOT NOW ends it.
/// A pair at one computer answers once.
#[sqlx::test]
async fn a_ready_check_asks_every_computer_of_a_set(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let peach = world.sign_in("Peach").await;
    let bowser = world.sign_in("Bowser").await;
    let wario = world.sign_in("Wario").await;
    world.befriend(&mario, &peach).await;
    world.befriend(&bowser, &wario).await;
    world.befriend(&mario, &bowser).await;
    let mario_id = world.in_menus(&mario).await;
    let peach_id = world.in_menus(&peach).await;
    let bowser_id = world.in_menus(&bowser).await;
    let wario_id = world.in_menus(&wario).await;
    world.party_up(&mario, &peach).await;
    world.party_up(&bowser, &wario).await;
    let challenge = async || {
        let body = json!({"opponent_id": bowser_id, "rule_set": 1, "ready_check": true});
        let (status, made) = world.game("POST", "/api/v1/matches", &mario, body).await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        made["id"].as_i64().unwrap()
    };
    let answer = async |token: &str, id: i64, ready: bool| {
        let path = format!("/api/v1/matches/{id}/ready-check");
        let (status, set) = world
            .game("POST", &path, token, json!({ "ready": ready }))
            .await;
        assert_eq!(status, StatusCode::OK, "{set}");
        set
    };

    let id = challenge().await;
    // Wario sees all four computers, his side's as his.
    let seen = world.current(&wario).await["match"].clone();
    assert_eq!(
        computers(&seen),
        [
            computer(mario_id, "theirs", 1, "ready"),
            computer(bowser_id, "yours", 1, "waiting"),
            computer(peach_id, "theirs", 1, "waiting"),
            computer(wario_id, "yours", 1, "waiting"),
        ]
    );
    // Bowser's accept is his READY: it waits for the partners.
    let (status, accepted) = world
        .game(
            "POST",
            &format!("/api/v1/matches/{id}/accept"),
            &bowser,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    assert_eq!(
        (&accepted["state"], &accepted["stage"]),
        (&json!("challenged"), &json!("invited"))
    );
    assert_eq!(answer(&wario, id, true).await["stage"], "invited");
    let went = answer(&peach, id, true).await;
    assert_eq!(
        (
            &went["state"],
            &went["stage"],
            &went["you_ready"],
            &went["opponent_ready"]
        ),
        (&json!("accepted"), &json!("go"), &json!(true), &json!(true))
    );
    assert!(
        computers(&went)
            .iter()
            .all(|computer| computer.3 == "ready")
    );
    assert_eq!(world.current(&bowser).await["match"]["stage"], "go");

    // Wario's NOT NOW ends the next one for all four.
    world
        .game(
            "POST",
            &format!("/api/v1/matches/{id}/cancel"),
            &mario,
            Value::Null,
        )
        .await;
    let id = challenge().await;
    answer(&peach, id, true).await;
    let declined = answer(&wario, id, false).await;
    assert_eq!(
        (&declined["state"], &declined["ready_check"]["ended_by"]),
        (&json!("declined"), &json!(wario_id))
    );
    let seen = world.current(&mario).await["match"].clone();
    assert_eq!(
        computers(&seen),
        [
            computer(mario_id, "yours", 1, "ready"),
            computer(bowser_id, "theirs", 1, "waiting"),
            computer(peach_id, "yours", 1, "ready"),
            computer(wario_id, "theirs", 1, "not_now"),
        ]
    );

    // Bowser with a local player 2 instead: three computers, his for both.
    world
        .game("DELETE", "/api/v1/party", &wario, Value::Null)
        .await;
    assert_eq!(world.guest(&bowser, true).await.0, StatusCode::OK);
    let id = challenge().await;
    let seen = world.current(&bowser).await["match"].clone();
    assert_eq!(
        computers(&seen),
        [
            computer(mario_id, "theirs", 1, "ready"),
            computer(bowser_id, "yours", 2, "waiting"),
            computer(peach_id, "theirs", 1, "waiting"),
        ]
    );
    answer(&bowser, id, true).await;
    assert_eq!(answer(&peach, id, true).await["stage"], "go");
}

/// One against one, a ready check is the challenge and its accept, as
/// without one, but waits only 60 seconds (docs/profiles.md, "Ready
/// checks").
#[sqlx::test]
async fn a_one_on_one_ready_check_goes_with_the_accept(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let luigi = world.sign_in("Luigi").await;
    world.befriend(&mario, &luigi).await;
    world.in_menus(&mario).await;
    let luigi_id = world.in_menus(&luigi).await;
    let body = json!({"opponent_id": luigi_id, "rule_set": 1, "ready_check": true});
    let (status, made) = world.game("POST", "/api/v1/matches", &mario, body).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let id = made["id"].as_i64().unwrap();
    assert_eq!(computers(&made).len(), 2);
    let (status, went) = world
        .game(
            "POST",
            &format!("/api/v1/matches/{id}/accept"),
            &luigi,
            Value::Null,
        )
        .await;
    assert_eq!((status, &went["stage"]), (StatusCode::OK, &json!("go")));

    // Unanswered, the next one expires after a minute, not ten.
    world
        .game(
            "POST",
            &format!("/api/v1/matches/{id}/cancel"),
            &mario,
            Value::Null,
        )
        .await;
    let body = json!({"opponent_id": luigi_id, "rule_set": 1, "ready_check": true});
    let (_, made) = world.game("POST", "/api/v1/matches", &mario, body).await;
    let id = made["id"].as_i64().unwrap();
    started_ago(&world, id, 61).await;
    world.current(&luigi).await;
    let (_, seen) = world
        .game("GET", &format!("/api/v1/matches/{id}"), &luigi, Value::Null)
        .await;
    assert_eq!(seen["state"], "expired");
    let (status, _) = world
        .game(
            "POST",
            &format!("/api/v1/matches/{id}/decline"),
            &luigi,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[sqlx::test]
async fn the_leaderboards_show_each_rush_from_its_start_to_a_day_past_its_end(pool: PgPool) {
    let world = World::new(pool);
    let (status, none) = world.send("GET", "/api/v1/rushes", "", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(none["rushes"], json!([]));
    // Still to come, running, ended hours ago, ended two days ago, called
    // off, and ended four days ago with standings published hours ago.
    sqlx::query!(
        "INSERT INTO ranked_rushes (name, starts_at, ends_at, cancelled_at, settled_at,
                                    published_at) VALUES
           ('Next', now() + interval '1 hour', now() + interval '2 hours', NULL, NULL, NULL),
           ('Hot Saturday', now() - interval '1 hour', now() + interval '1 hour', NULL, NULL, NULL),
           ('Friday', now() - interval '8 hours', now() - interval '6 hours', NULL, NULL, NULL),
           ('Old', now() - interval '3 days', now() - interval '2 days', NULL, NULL, NULL),
           ('Off', now() - interval '1 hour', now() + interval '3 hours', now(), NULL, NULL),
           ('Late', now() - interval '5 days', now() - interval '4 days', NULL,
            now() - interval '4 days', now() - interval '3 hours')"
    )
    .execute(&world.pool)
    .await
    .unwrap();
    let (status, shown) = world.send("GET", "/api/v1/rushes", "", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<_> = shown["rushes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|rush| rush["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["Late", "Friday", "Hot Saturday"]);
    assert_eq!(shown["rushes"][2]["stage"], "running");
    assert_eq!(shown["rushes"][1]["stage"], "settling");
    assert_eq!(shown["rushes"][1]["published_at"], Value::Null);
    assert!(shown["rushes"][0]["published_at"].is_i64());
    assert!(shown["now"].as_i64().is_some());
}

#[sqlx::test]
async fn the_game_shows_the_ranked_rush_and_the_player_s_place(pool: PgPool) {
    let world = World::new(pool);
    let (_, none) = world
        .send("GET", "/api/v1/rushes/current", "", Value::Null)
        .await;
    assert_eq!(none["rush"], Value::Null);

    // Two signed-in players with Discord, each with a WFC profile: Birnen
    // beat Kiki, who began at 1200.
    let mut players = Vec::new();
    for (n, name) in [(1_i64, "Birnen"), (2, "Kiki")] {
        let token = world.sign_in(name).await;
        let id = world.id_of(&token).await;
        let profile = world.wfc_login(n, &format!("R4QE{n:07}")).await;
        sqlx::query!(
            "INSERT INTO player_identities (provider, external_id, player_id, username)
             VALUES ('discord', $1, $2, $3)",
            format!("10000000000000000{n}"),
            id,
            name.to_lowercase(),
        )
        .execute(&world.pool)
        .await
        .unwrap();
        sqlx::query!(
            "INSERT INTO player_wfc_profiles (profile_id, player_id) VALUES ($1, $2)",
            profile,
            id,
        )
        .execute(&world.pool)
        .await
        .unwrap();
        players.push((token, id, profile));
    }
    let id = sqlx::query_scalar!(
        "WITH rush AS (INSERT INTO ranked_rushes (name, starts_at, ends_at)
                       VALUES ('Weekend Rush', now() - interval '1 hour', now() + interval '1 hour')
                       RETURNING rush_id),
              played AS (INSERT INTO online_matches (release, mode, best_of, state, home_mii,
                                                     away_mii, home_captain, away_captain,
                                                     home_wins, away_wins, winner, started_at,
                                                     ended_at)
                         VALUES ('R4QE', 'ranked', 3, 'finished', 'A', 'B', 'mario', 'bowser',
                                 2, 0, 'home', now() - interval '20 minutes',
                                 now() - interval '10 minutes')
                         RETURNING match_id)
         INSERT INTO online_match_sides (match_id, side, profile_id, series, mii, opponent_mii,
                                         home_captain, away_captain, release, rules, reason, elo,
                                         elo_at)
         SELECT match_id, side, profile, match_id, 'A', 'B', 'mario', 'bowser', 'R4QE', 0,
                'decided', elo, now()
         FROM played, (VALUES ('home', $1::int, 1100), ('away', $2::int, 1200))
                      AS sides (side, profile, elo)
         RETURNING (SELECT rush_id FROM rush)",
        players[0].2,
        players[1].2,
    )
    .fetch_one(&world.pool)
    .await
    .unwrap()
    .unwrap();

    let (status, shown) = world
        .send("GET", "/api/v1/rushes/current", &players[1].0, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(shown["rush"]["id"], id);
    assert_eq!(shown["rush"]["stage"], "running");
    // Nobody reads how the others stand before an admin publishes it: a
    // player only their own wins and losses, without their place.
    let hidden = |shown: &Value| {
        assert_eq!(shown["rush"]["published_at"], Value::Null);
        assert_eq!(shown["standings"], json!([]));
        assert_eq!(shown["players"], Value::Null);
    };
    hidden(&shown);
    assert_eq!(
        shown["me"],
        json!({"place": null, "player_id": players[1].1, "name": "Kiki", "wins": 0,
               "losses": 1, "last_win_at": null})
    );
    let whole = format!("/api/v1/rushes/{id}");
    let (status, shown) = world.send("GET", &whole, "", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    hidden(&shown);
    assert_eq!(shown["me"], Value::Null);
    let (status, _) = world
        .send("GET", "/api/v1/rushes/999", "", Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // With rules of its own, the games get them as RANKED's official ones
    // while it runs.
    let official = |rules: &Value| {
        rules["rule_sets"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|set| set["official"] == true)
            .map(|set| set["name"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let (_, rules) = world.send("GET", "/api/v1/rules", "", Value::Null).await;
    assert!(official(&rules).is_empty(), "{rules}");
    sqlx::query!(
        "UPDATE ranked_rushes
         SET rule_set_id = (SELECT rule_set_id FROM rule_sets WHERE name = 'Competitive')"
    )
    .execute(&world.pool)
    .await
    .unwrap();
    let (_, rules) = world.send("GET", "/api/v1/rules", "", Value::Null).await;
    assert_eq!(official(&rules), ["Competitive"]);
    let (_, shown) = world
        .send("GET", "/api/v1/rushes/current", "", Value::Null)
        .await;
    assert_eq!(shown["rush"]["rule_set"]["name"], "Competitive");
    sqlx::query!("UPDATE ranked_rushes SET cancelled_at = now()")
        .execute(&world.pool)
        .await
        .unwrap();
    let (_, rules) = world.send("GET", "/api/v1/rules", "", Value::Null).await;
    assert!(official(&rules).is_empty(), "{rules}");

    // Over by the official rules: final, it stays hidden until an admin
    // publishes it.
    sqlx::query!(
        "UPDATE ranked_rushes
         SET cancelled_at = NULL, rule_set_id = NULL, ends_at = now() - interval '5 minutes'"
    )
    .execute(&world.pool)
    .await
    .unwrap();
    rushes::store::settle_due(&world.pool).await.unwrap();
    let (_, shown) = world.send("GET", &whole, "", Value::Null).await;
    assert_eq!(shown["rush"]["stage"], "finished");
    hidden(&shown);
    rushes::store::publish(&world.pool, id, true)
        .await
        .unwrap()
        .unwrap();
    let (_, shown) = world.send("GET", &whole, &players[1].0, Value::Null).await;
    assert!(shown["rush"]["published_at"].is_i64());
    assert_eq!(shown["players"], 2);
    assert_eq!(shown["standings"].as_array().unwrap().len(), 2);
    assert_eq!(
        shown["standings"][0],
        json!({"place": 1, "player_id": players[0].1, "name": "Birnen", "wins": 1,
               "losses": 0, "last_win_at": shown["standings"][0]["last_win_at"]})
    );
    assert!(shown["standings"][0]["last_win_at"].is_i64());
    assert_eq!(shown["me"]["place"], 2);
    // No row says the opponents' ELO, which over one match is one player's.
    assert_eq!(shown["me"].get("opponents_elo"), None);
}

/// The RANKED queue (docs/profiles.md, "RANKED queue"): one player joins in
/// the game and plays against the computer, another from the launcher; both
/// accept the offer, their games meet in RANKED, and the match is rated (no
/// set keeps the games).
#[sqlx::test]
async fn a_ranked_queue_from_join_to_match(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let birnen = world.sign_in("Birnen").await;
    let mine = world.wfc_login(1, "R4QEaaaaaaa").await;
    let his = world.wfc_login(2, "R4QPbbbbbbb").await;
    assert_eq!(world.prove(&mario, mine).await.0, StatusCode::OK);
    assert_eq!(world.prove(&birnen, his).await.0, StatusCode::OK);
    let against_cpu = [("recharged-activity", "match"), ("recharged-match", "cpu")];
    let in_ranked = [
        ("recharged-activity", "match"),
        ("recharged-match", "ranked"),
    ];

    let (status, body) = world
        .send_from(
            "POST",
            "/api/v1/ranked/queue",
            &mario,
            Some("game"),
            json!({"game": "R4QE"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ranked_queue"]["state"], "waiting", "{body}");
    assert_eq!(body["ranked_queue"]["via"], "game");
    assert!(body["ranked_waiting"].is_null(), "{body}");

    // Somebody waits, says the launcher, without saying who.
    let (_, current) = world
        .send("GET", "/api/v1/matches/current", &birnen, Value::Null)
        .await;
    assert_eq!(current["ranked_waiting"]["count"], 1, "{current}");
    assert!(current["ranked_queue"].is_null());

    // Mario plays against the computer meanwhile.
    let (status, _) = world
        .send_with(
            "GET",
            "/api/v1/matches/current",
            &mario,
            &against_cpu,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // Birnen joins from the launcher: the offer goes out at once.
    let (status, body) = world
        .send(
            "POST",
            "/api/v1/ranked/queue",
            &birnen,
            json!({"game": "R4QP", "via": "launcher"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ranked_queue"]["state"], "offered", "{body}");
    assert_eq!(body["ranked_queue"]["offer"]["accepted"], false);
    let (_, current) = world
        .send_with(
            "GET",
            "/api/v1/matches/current",
            &mario,
            &against_cpu,
            Value::Null,
        )
        .await;
    assert_eq!(current["ranked_queue"]["state"], "offered", "{current}");
    assert_eq!(current["poll_interval"], 2);
    about(&current["ranked_queue"]["offer"]["expires_in"], 30);

    let (status, body) = world
        .send(
            "POST",
            "/api/v1/ranked/queue/answer",
            &mario,
            json!({"accept": true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ranked_queue"]["offer"]["accepted"], true, "{body}");
    assert_eq!(body["ranked_queue"]["offer"]["opponent_accepted"], false);
    // Not ready before both accepted.
    let (status, _) = world
        .send(
            "POST",
            "/api/v1/ranked/queue/ready",
            &mario,
            json!({"profile_id": mine}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, body) = world
        .send(
            "POST",
            "/api/v1/ranked/queue/answer",
            &birnen,
            json!({"accept": true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ranked_queue"]["state"], "going", "{body}");
    about(&body["ranked_queue"]["offer"]["expires_in"], 150);

    // Their games come online and meet each other alone.
    let (status, answer) = world
        .send(
            "POST",
            "/api/v1/ranked/queue/ready",
            &mario,
            json!({"profile_id": mine}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["paired"], false);
    assert!(answer["opponent_profile"].is_null(), "{answer}");
    assert_eq!(world.pairings.search_visible_to(mine), Visible::Nobody);
    let (status, _) = world
        .send(
            "POST",
            "/api/v1/ranked/queue/ready",
            &birnen,
            json!({"profile_id": mine}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "not his profile");
    let (_, answer) = world
        .send(
            "POST",
            "/api/v1/ranked/queue/ready",
            &birnen,
            json!({"profile_id": his}),
        )
        .await;
    assert_eq!(answer["paired"], true, "{answer}");
    assert_eq!(answer["opponent_profile"], mine, "{answer}");
    assert_eq!(
        world.pairings.search_visible_to(mine),
        Visible::Only(vec![his])
    );
    assert_eq!(
        world.pairings.search_visible_to(his),
        Visible::Only(vec![mine])
    );
    // No set: the match is rated.
    assert_eq!(world.pairings.visible_to(mine), Visible::Everyone);
    assert!(!world.pairings.kept(his));

    // They choose their teams for longer than the games had to meet.
    let (_, answer) = world
        .send(
            "POST",
            "/api/v1/ranked/queue/ready",
            &mario,
            json!({"profile_id": mine, "met": true}),
        )
        .await;
    assert_eq!(answer["opponent_profile"], his, "{answer}");
    sqlx::query("UPDATE ranked_offers SET going_at = now() - interval '200 seconds'")
        .execute(&world.pool)
        .await
        .unwrap();
    for token in [&mario, &birnen] {
        let (_, current) = world
            .send("GET", "/api/v1/matches/current", token, Value::Null)
            .await;
        assert_eq!(current["ranked_queue"]["state"], "going", "{current}");
        assert_eq!(current["ranked_queue"]["offer"]["expires_in"], 0);
    }

    // Their RANKED match starts: the stay in the queue is over.
    for token in [&mario, &birnen] {
        world
            .send_with(
                "GET",
                "/api/v1/matches/current",
                token,
                &in_ranked,
                Value::Null,
            )
            .await;
    }
    let (_, current) = world
        .send_with(
            "GET",
            "/api/v1/matches/current",
            &mario,
            &in_ranked,
            Value::Null,
        )
        .await;
    assert!(current["ranked_queue"].is_null(), "{current}");
    assert_eq!(current["ranked_queue_ended"]["outcome"], "played");
    assert_eq!(world.pairings.search_visible_to(mine), Visible::Everyone);
    let outcome: String =
        sqlx::query_scalar("SELECT outcome FROM ranked_offers ORDER BY offer_id DESC LIMIT 1")
            .fetch_one(&world.pool)
            .await
            .unwrap();
    assert_eq!(outcome, "played");
}

/// The Discord channel hears when someone starts waiting alone, never who,
/// and nothing while somebody already waits.
#[sqlx::test]
async fn a_ranked_queue_alone_is_posted_to_the_channel(pool: PgPool) {
    use axum::{Json, Router, extract::State, routing::post};
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let channel = Router::new()
        .route(
            "/api/webhooks/1/secret",
            post(
                |State(sent): State<Arc<tokio::sync::mpsc::UnboundedSender<Value>>>,
                 Json(body): Json<Value>| async move {
                    sent.send(body).unwrap();
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .with_state(Arc::new(sent));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, channel).await.unwrap() });
    let mut config = Config::new("http://127.0.0.1:8080", None, true).unwrap();
    config.ranked_queue_webhook = Some(
        format!("http://{address}/api/webhooks/1/secret")
            .parse()
            .unwrap(),
    );
    let world = World::with_config(pool, config);
    let mario = world.sign_in("Mario").await;
    let birnen = world.sign_in("Birnen").await;
    let join_via = async |token: &str, via: &str| {
        world
            .send(
                "POST",
                "/api/v1/ranked/queue",
                token,
                json!({"game": "R4QE", "via": via}),
            )
            .await
    };
    let join = async |token: &str| join_via(token, "game").await;

    // Mario takes a notice too late: nothing yet, he may leave again.
    let (status, body) = join_via(&mario, "notice").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ranked_queue"]["notice"], "already_gone", "{body}");
    assert!(
        tokio::time::timeout(Duration::from_millis(300), received.recv())
            .await
            .is_err()
    );
    // He stays: his game joins again.
    assert_eq!(join(&mario).await.0, StatusCode::OK);
    let body = tokio::time::timeout(Duration::from_secs(5), received.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(body["content"], super::queue_posts::TEXT);
    assert!(!body.to_string().contains("Mario"), "{body}");
    // Somebody waits: an offer, no post.
    let (_, offered) = join(&birnen).await;
    assert_eq!(offered["ranked_queue"]["state"], "offered", "{offered}");
    assert!(
        tokio::time::timeout(Duration::from_millis(300), received.recv())
            .await
            .is_err()
    );
}

/// Opponents who decline, don't answer or never come: the other player goes
/// back to waiting, keeping their place, and is asked whether they stay.
#[sqlx::test]
async fn a_ranked_queue_opponent_who_is_gone(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let birnen = world.sign_in("Birnen").await;
    let peach = world.sign_in("Peach").await;
    let luigi = world.sign_in("Luigi").await;
    let mine = world.wfc_login(1, "R4QEaaaaaaa").await;
    assert_eq!(world.prove(&mario, mine).await.0, StatusCode::OK);
    let join = async |token: &str| {
        world
            .send(
                "POST",
                "/api/v1/ranked/queue",
                token,
                json!({"game": "R4QE"}),
            )
            .await
    };
    let queue = async |token: &str| {
        world
            .send("GET", "/api/v1/matches/current", token, Value::Null)
            .await
            .1
    };

    assert_eq!(join(&mario).await.0, StatusCode::OK);
    let since = queue(&mario).await["ranked_queue"]["since"].clone();
    let (_, body) = join(&birnen).await;
    assert_eq!(body["ranked_queue"]["state"], "offered", "{body}");

    // Birnen: not now. He leaves the queue; Mario waits again, and is asked
    // whether he stays until he says so (his game joins again).
    let (status, body) = world
        .send(
            "POST",
            "/api/v1/ranked/queue/answer",
            &birnen,
            json!({"accept": false}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["ranked_queue"].is_null(), "{body}");
    assert_eq!(body["ranked_queue_ended"]["outcome"], "declined");
    let current = queue(&mario).await;
    assert_eq!(current["ranked_queue"]["state"], "waiting", "{current}");
    assert_eq!(current["ranked_queue"]["notice"], "opponent_gone");
    assert_eq!(current["ranked_queue"]["since"], since, "his place stays");
    assert_eq!(
        queue(&mario).await["ranked_queue"]["notice"],
        "opponent_gone"
    );
    let (_, body) = join(&mario).await;
    assert!(body["ranked_queue"]["notice"].is_null(), "{body}");
    assert_eq!(body["ranked_queue"]["since"], since, "his place stays");
    assert!(queue(&mario).await["ranked_queue"]["notice"].is_null());

    // Peach comes; Mario accepts, she doesn't answer in time.
    assert_eq!(join(&peach).await.0, StatusCode::OK);
    world
        .send(
            "POST",
            "/api/v1/ranked/queue/answer",
            &mario,
            json!({"accept": true}),
        )
        .await;
    sqlx::query("UPDATE ranked_offers SET offered_at = now() - interval '31 seconds'")
        .execute(&world.pool)
        .await
        .unwrap();
    let current = queue(&mario).await;
    assert_eq!(current["ranked_queue"]["state"], "waiting", "{current}");
    assert_eq!(current["ranked_queue"]["notice"], "opponent_gone");
    let current = queue(&peach).await;
    assert!(current["ranked_queue"].is_null(), "{current}");
    assert_eq!(current["ranked_queue_ended"]["outcome"], "unanswered");

    // Luigi comes; both accept, his game never reaches the search.
    assert_eq!(join(&luigi).await.0, StatusCode::OK);
    for token in [&mario, &luigi] {
        let (status, _) = world
            .send(
                "POST",
                "/api/v1/ranked/queue/answer",
                token,
                json!({"accept": true}),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
    }
    assert_eq!(queue(&mario).await["ranked_queue"]["state"], "going");
    let (_, answer) = world
        .send(
            "POST",
            "/api/v1/ranked/queue/ready",
            &mario,
            json!({"profile_id": mine}),
        )
        .await;
    assert_eq!(answer["paired"], false, "{answer}");
    sqlx::query("UPDATE ranked_offers SET going_at = now() - interval '151 seconds'")
        .execute(&world.pool)
        .await
        .unwrap();
    let current = queue(&mario).await;
    assert_eq!(current["ranked_queue"]["state"], "waiting", "{current}");
    assert_eq!(current["ranked_queue"]["notice"], "opponent_gone");
    assert_eq!(world.pairings.search_visible_to(mine), Visible::Everyone);
    let current = queue(&luigi).await;
    assert_eq!(
        current["ranked_queue_ended"]["outcome"], "not_arrived",
        "{current}"
    );

    // Luigi joins again: not put together with Mario so soon.
    assert_eq!(join(&luigi).await.0, StatusCode::OK);
    assert_eq!(queue(&luigi).await["ranked_queue"]["state"], "waiting");

    // Mario leaves for the cup.
    let (status, _) = world
        .send(
            "DELETE",
            "/api/v1/ranked/queue?for=cup",
            &mario,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let current = queue(&mario).await;
    assert_eq!(
        current["ranked_queue_ended"]["outcome"], "left",
        "{current}"
    );
    assert_eq!(current["ranked_queue_ended"]["left_for"], "cup");
}

/// One of the two meets somebody else in RANKED on the way: the other waits
/// again, told that their opponent is gone.
#[sqlx::test]
async fn a_ranked_queue_opponent_who_plays_somebody_else(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let birnen = world.sign_in("Birnen").await;
    for token in [&mario, &birnen] {
        world
            .send(
                "POST",
                "/api/v1/ranked/queue",
                token,
                json!({"game": "R4QE"}),
            )
            .await;
    }
    for token in [&mario, &birnen] {
        world
            .send(
                "POST",
                "/api/v1/ranked/queue/answer",
                token,
                json!({"accept": true}),
            )
            .await;
    }
    let mut current = Value::Null;
    for _ in 0..2 {
        (_, current) = world
            .send_with(
                "GET",
                "/api/v1/matches/current",
                &birnen,
                &[
                    ("recharged-activity", "match"),
                    ("recharged-match", "ranked"),
                ],
                Value::Null,
            )
            .await;
    }
    assert_eq!(
        current["ranked_queue_ended"]["outcome"], "played",
        "{current}"
    );
    let (_, current) = world
        .send("GET", "/api/v1/matches/current", &mario, Value::Null)
        .await;
    assert_eq!(current["ranked_queue"]["state"], "waiting", "{current}");
    assert_eq!(current["ranked_queue"]["notice"], "opponent_gone");
    assert!(current["ranked_waiting"].is_null(), "{current}");
}

/// Somebody waits, says a notice, but they left or found another match before
/// the player took it: the player waits, and is asked whether they stay.
#[sqlx::test]
async fn a_ranked_queue_notice_taken_too_late(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let birnen = world.sign_in("Birnen").await;
    let peach = world.sign_in("Peach").await;
    let take = async |token: &str, via: &str| {
        let (status, body) = world
            .send(
                "POST",
                "/api/v1/ranked/queue",
                token,
                json!({"game": "R4QE", "via": via}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["ranked_queue"].clone()
    };
    let queue = async |token: &str| {
        world
            .send("GET", "/api/v1/matches/current", token, Value::Null)
            .await
            .1
    };

    // Mario waited, and left.
    take(&mario, "game").await;
    assert_eq!(queue(&birnen).await["ranked_waiting"]["count"], 1);
    world
        .send("DELETE", "/api/v1/ranked/queue", &mario, Value::Null)
        .await;
    let entry = take(&birnen, "notice").await;
    assert_eq!(entry["state"], "waiting", "{entry}");
    assert_eq!(entry["notice"], "already_gone", "{entry}");
    // Asked until he says: he stays, with his place.
    let current = queue(&birnen).await;
    assert_eq!(current["ranked_queue"]["state"], "waiting", "{current}");
    assert_eq!(
        current["ranked_queue"]["notice"], "already_gone",
        "{current}"
    );
    // Nobody hears that he waits before he says so.
    assert!(queue(&peach).await["ranked_waiting"].is_null());
    let again = take(&birnen, "game").await;
    assert!(again["notice"].is_null(), "{again}");
    assert_eq!(again["since"], entry["since"]);
    assert_eq!(queue(&peach).await["ranked_waiting"]["count"], 1);

    // Peach takes the notice about Birnen first, then Mario.
    let entry = take(&peach, "notice").await;
    assert_eq!(entry["state"], "offered", "{entry}");
    assert_eq!(entry["offer"]["accepted"], true, "{entry}");
    let entry = take(&mario, "notice").await;
    assert_eq!(entry["state"], "waiting", "{entry}");
    assert_eq!(entry["notice"], "already_gone", "{entry}");
    // Peach leaves after all: Birnen, told so, meets Mario instead. Mario's
    // TAKE IT came too late for a match, so both are asked.
    world
        .send("DELETE", "/api/v1/ranked/queue", &peach, Value::Null)
        .await;
    for token in [&birnen, &mario] {
        let current = queue(token).await;
        assert_eq!(current["ranked_queue"]["state"], "offered", "{current}");
        assert!(current["ranked_queue"]["notice"].is_null(), "{current}");
        assert_eq!(
            current["ranked_queue"]["offer"]["accepted"], false,
            "{current}"
        );
    }
}

/// TAKE IT on a notice that someone waits is the player's yes to the match:
/// only the one who waited is asked, and their yes sends both games.
#[sqlx::test]
async fn a_ranked_queue_taker_is_asked_nothing_more(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let birnen = world.sign_in("Birnen").await;
    let peach = world.sign_in("Peach").await;
    let post = async |token: &str, path: &str, body: Value| {
        let (status, answer) = world.send("POST", path, token, body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        answer["ranked_queue"].clone()
    };
    let join = async |token: &str, via: &str| {
        post(
            token,
            "/api/v1/ranked/queue",
            json!({"game": "R4QE", "via": via}),
        )
        .await
    };
    let queue = async |token: &str| {
        world
            .send("GET", "/api/v1/matches/current", token, Value::Null)
            .await
            .1["ranked_queue"]
            .clone()
    };

    // Mario waits, Birnen takes it.
    join(&mario, "game").await;
    let entry = join(&birnen, "notice").await;
    assert_eq!(entry["state"], "offered", "{entry}");
    assert_eq!(entry["offer"]["accepted"], true, "{entry}");
    assert_eq!(entry["offer"]["opponent_accepted"], false);
    let entry = queue(&mario).await;
    assert_eq!(entry["state"], "offered", "{entry}");
    assert_eq!(entry["offer"]["accepted"], false, "{entry}");
    assert_eq!(entry["offer"]["opponent_accepted"], true);
    // Mario's yes is the last one needed.
    let entry = post(
        &mario,
        "/api/v1/ranked/queue/answer",
        json!({"accept": true}),
    )
    .await;
    assert_eq!(entry["state"], "going", "{entry}");
    assert_eq!(queue(&birnen).await["state"], "going");

    // The next time Mario doesn't want to: Birnen is told, and waits. That
    // TAKE IT was for the one match: the next offer asks Birnen as well.
    for token in [&mario, &birnen] {
        world
            .send("DELETE", "/api/v1/ranked/queue", token, Value::Null)
            .await;
    }
    join(&mario, "game").await;
    assert_eq!(join(&birnen, "notice").await["offer"]["accepted"], true);
    world
        .send(
            "POST",
            "/api/v1/ranked/queue/answer",
            &mario,
            json!({"accept": false}),
        )
        .await;
    let entry = queue(&birnen).await;
    assert_eq!(entry["state"], "waiting", "{entry}");
    assert_eq!(entry["notice"], "opponent_gone", "{entry}");
    join(&peach, "game").await;
    let entry = queue(&birnen).await;
    assert_eq!(entry["state"], "offered", "{entry}");
    assert_eq!(entry["offer"]["accepted"], false, "{entry}");

    // Already in the queue as well (the notice was still up in the launcher):
    // it answers the offer that is there.
    let entry = join(&birnen, "notice").await;
    assert_eq!(entry["state"], "offered", "{entry}");
    assert_eq!(entry["offer"]["accepted"], true, "{entry}");
}

/// Nobody hears of a player waiting whom they would not be put together with.
#[sqlx::test]
async fn a_ranked_queue_says_who_waits_for_whom(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let birnen = world.sign_in("Birnen").await;
    let his = world.wfc_login(1, "R4QEaaaaaaa").await;
    assert_eq!(world.prove(&mario, his).await.0, StatusCode::OK);
    let waiting = async |token: &str| {
        world
            .send("GET", "/api/v1/matches/current", token, Value::Null)
            .await
            .1["ranked_waiting"]
            .clone()
    };
    world
        .send(
            "POST",
            "/api/v1/ranked/queue",
            &mario,
            json!({"game": "R4QE"}),
        )
        .await;
    assert_eq!(waiting(&birnen).await["count"], 1);
    assert!(waiting(&mario).await.is_null(), "not himself");

    // He plays somebody else meanwhile: no offer for him, so no notice.
    let play = async |kind: &str| {
        world
            .send_with(
                "GET",
                "/api/v1/matches/current",
                &mario,
                &[("recharged-activity", "match"), ("recharged-match", kind)],
                Value::Null,
            )
            .await
    };
    play("local").await;
    assert!(waiting(&birnen).await.is_null());
    play("cpu").await;
    assert_eq!(waiting(&birnen).await["count"], 1);

    // One of them blocked the other.
    sqlx::query(
        "INSERT INTO blocks (player_id, blocked_id)
         SELECT a.player_id, b.player_id FROM players a, players b
         WHERE a.player_id < b.player_id",
    )
    .execute(&world.pool)
    .await
    .unwrap();
    assert!(waiting(&birnen).await.is_null());
}

/// A heartbeat of a game in the game's own RANKED search for one player:
/// WFC profile `pid`, online version word `version`, rules `rules`.
fn ranked_heartbeat(pid: i32, version: u32, rules: i64) -> Vec<u8> {
    let mut packet = b"\x03\x5c\xd6s\x9f".to_vec();
    for (name, value) in [
        ("localip0", "192.168.1.131".to_owned()),
        ("localport", "53103".to_owned()),
        ("gamename", "mschargedwii".to_owned()),
        ("numplayers", "0".to_owned()),
        ("maxplayers", "1".to_owned()),
        ("dwc_pid", pid.to_string()),
        ("dwc_mtype", "0".to_owned()),
        ("dwc_mresv", "0".to_owned()),
        ("dwc_mver", "3".to_owned()),
        ("GT", "0".to_owned()),
        ("PI", pid.to_string()),
        ("AP", version.to_string()),
        ("CO", "0".to_owned()),
        ("RR", rules.to_string()),
    ] {
        for part in [name, value.as_str()] {
            packet.extend_from_slice(part.as_bytes());
            packet.push(0);
        }
    }
    packet.extend_from_slice(&[0; 3]);
    packet
}

/// Somebody in the game's own RANKED search (an older Recharged's or any
/// game's) shows to a player whose Recharged says how its game would search,
/// as somebody in the queue does: only whom that search would meet.
#[sqlx::test]
async fn the_games_own_ranked_search_shows_beside_the_queue(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let birnen = world.sign_in("Birnen").await;
    let his = world.wfc_login(1, "R4QEaaaaaaa").await;
    let hers = world.wfc_login(2, "R4QPbbbbbbb").await;
    assert_eq!(world.prove(&mario, his).await.0, StatusCode::OK);
    assert_eq!(world.prove(&birnen, hers).await.0, StatusCode::OK);
    // Her game searches RANKED (protocol 2, the game's own rules).
    world.master.answer(
        &ranked_heartbeat(hers, 1380122626, 0),
        "198.51.100.2:51579".parse().unwrap(),
    );
    world.gpcm.fake_status(hers, 3);
    let searching = async |token: &str, search: &str| {
        world
            .send_with(
                "GET",
                "/api/v1/matches/current",
                token,
                &[
                    ("recharged-activity", "game"),
                    ("recharged-ranked-search", search),
                ],
                Value::Null,
            )
            .await
            .1["ranked_searching"]
            .clone()
    };
    let found = searching(&mario, "1380122626 0").await;
    assert_eq!(found["count"], 1, "{found}");
    assert!(found["since"].is_i64(), "{found}");
    assert_eq!(searching(&mario, "1380122626").await["count"], 1);
    // Not his own game; nobody by other rules or another protocol; an
    // answer without the header says nothing about it.
    assert!(searching(&birnen, "1380122626 0").await.is_null());
    assert!(searching(&mario, "1380122626 12345").await.is_null());
    assert!(searching(&mario, "1380122627 0").await.is_null());
    assert!(
        world
            .current(&mario)
            .await
            .get("ranked_searching")
            .is_none()
    );
    assert!(
        searching(&mario, "AP").await.is_null(),
        "a header it can't read"
    );

    // Her game left the search (its session lasts a while): nobody.
    world.gpcm.fake_status(hers, 1);
    assert!(searching(&mario, "1380122626 0").await.is_null());
    world.gpcm.fake_status(hers, 3);

    // The queue's routes say it too.
    let (status, joined) = world
        .send_with(
            "POST",
            "/api/v1/ranked/queue",
            &mario,
            &[("recharged-ranked-search", "1380122626 0")],
            json!({"game": "R4QE"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{joined}");
    assert_eq!(joined["ranked_searching"]["count"], 1, "{joined}");

    // One of them blocked the other.
    sqlx::query(
        "INSERT INTO blocks (player_id, blocked_id)
         SELECT a.player_id, b.player_id FROM players a, players b
         WHERE a.player_id < b.player_id",
    )
    .execute(&world.pool)
    .await
    .unwrap();
    assert!(searching(&mario, "1380122626 0").await.is_null());
}

/// Where RANKED needs Discord, the game's own RANKED search shows only the
/// games of players RANKED is for, as the server browser lists only those.
#[sqlx::test]
async fn the_games_own_ranked_search_shows_only_whom_ranked_is_for(pool: PgPool) {
    let discord = DiscordClient {
        client_id: "client".to_owned(),
        client_secret: "secret".to_owned(),
        endpoints: Default::default(),
    };
    let config = Config::new("http://127.0.0.1:8080", Some(discord), true).unwrap();
    assert!(config.ranked_discord_only());
    let world = World::with_config(pool, config);
    // Mario's test name counts (test sign-in is on); the console searching
    // plays for no player.
    let mario = world.sign_in("Mario").await;
    let console = world.wfc_login(3, "R4QEccccccc").await;
    world.master.answer(
        &ranked_heartbeat(console, 1380122626, 0),
        "198.51.100.3:51580".parse().unwrap(),
    );
    world.gpcm.fake_status(console, 3);
    let (_, current) = world
        .send_with(
            "GET",
            "/api/v1/matches/current",
            &mario,
            &[("recharged-ranked-search", "1380122626 0")],
            Value::Null,
        )
        .await;
    assert!(current["ranked_searching"].is_null(), "{current}");

    // A test player's game counts.
    let peach = world.sign_in("Peach").await;
    let hers = world.wfc_login(4, "R4QEddddddd").await;
    assert_eq!(world.prove(&peach, hers).await.0, StatusCode::OK);
    world.master.answer(
        &ranked_heartbeat(hers, 1380122626, 0),
        "198.51.100.4:51581".parse().unwrap(),
    );
    world.gpcm.fake_status(hers, 3);
    let (_, current) = world
        .send_with(
            "GET",
            "/api/v1/matches/current",
            &mario,
            &[("recharged-ranked-search", "1380122626 0")],
            Value::Null,
        )
        .await;
    assert_eq!(current["ranked_searching"]["count"], 1, "{current}");
}

/// A set keeps its players from the RANKED queue only while they play it: a
/// stopped one is called off as they join, and one they have reported no
/// longer counts, however long the opponent's report takes.
#[sqlx::test]
async fn a_set_keeps_nobody_from_the_ranked_queue_who_is_done_with_it(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let bowser = world.sign_in("Bowser").await;
    let birnen = world.sign_in("Birnen").await;
    world.befriend(&mario, &bowser).await;
    let post = |path: String, token: &str, body: Value| {
        let world = &world;
        let token = token.to_owned();
        async move { world.send("POST", &path, &token, body).await }
    };
    let queue = |token: &str| {
        post(
            "/api/v1/ranked/queue".into(),
            token,
            json!({"game": "R4QE"}),
        )
    };
    let a_set = || async {
        let body = json!({"opponent": "bowser", "rule_set": 2});
        let (status, set) = post("/api/v1/matches".into(), &mario, body).await;
        assert_eq!(status, StatusCode::CREATED, "{set}");
        // Still to be answered.
        assert_eq!(queue(&mario).await.0, StatusCode::CONFLICT);
        let id = set["id"].as_i64().unwrap();
        let (_, go) = post(format!("/api/v1/matches/{id}/accept"), &bowser, Value::Null).await;
        assert_eq!(go["stage"], "go");
        for token in [&mario, &bowser] {
            assert_eq!(queue(token).await.0, StatusCode::CONFLICT);
        }
        id
    };

    // Mario's game stopped on its way: the set stops, and he waits for a
    // RANKED match instead.
    let stopped = a_set().await;
    let (_, open) = post(
        format!("/api/v1/matches/{stopped}/ready-to-play"),
        &mario,
        json!({"ready": false}),
    )
    .await;
    assert_eq!(open["stage"], "open");
    let (status, body) = queue(&mario).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ranked_queue"]["state"], "waiting", "{body}");
    let bowsers = world.current(&bowser).await;
    assert_eq!(
        (&bowsers["match"]["id"], &bowsers["match"]["state"]),
        (&json!(stopped), &json!("cancelled"))
    );
    let (status, _) = world
        .send("DELETE", "/api/v1/ranked/queue", &mario, Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Mario reports the next one, and Bowser's report is still to come.
    let played = a_set().await;
    let report = games([3, 1], [2, 0]);
    let (_, first) = post(
        format!("/api/v1/matches/{played}/report"),
        &mario,
        report.clone(),
    )
    .await;
    assert_eq!(first["state"], "accepted", "{first}");
    assert_eq!(queue(&bowser).await.0, StatusCode::CONFLICT);
    let (status, body) = queue(&mario).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = queue(&birnen).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ranked_queue"]["state"], "offered", "{body}");
    let marios = world.current(&mario).await;
    assert_eq!(marios["ranked_queue"]["state"], "offered", "{marios}");

    // The report still settles the set.
    let (_, settled) = post(
        format!("/api/v1/matches/{played}/report"),
        &bowser,
        mirrored(&report),
    )
    .await;
    assert_eq!(settled["state"], "finished", "{settled}");
}

/// The games met, but the match falls through before it starts: the two wait
/// again with their places, told why once, and are not put together again
/// soon; whoever didn't answer the game's connection screen leaves.
#[sqlx::test]
async fn a_ranked_queue_match_that_falls_through(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let birnen = world.sign_in("Birnen").await;
    let mine = world.wfc_login(1, "R4QEaaaaaaa").await;
    let his = world.wfc_login(2, "R4QPbbbbbbb").await;
    assert_eq!(world.prove(&mario, mine).await.0, StatusCode::OK);
    assert_eq!(world.prove(&birnen, his).await.0, StatusCode::OK);
    let post = async |token: &str, route: &str, body: Value| {
        world
            .send("POST", &format!("/api/v1/ranked/queue{route}"), token, body)
            .await
    };
    let queue = async |token: &str| {
        world
            .send("GET", "/api/v1/matches/current", token, Value::Null)
            .await
            .1
    };
    let outcome = async || -> String {
        sqlx::query_scalar("SELECT outcome FROM ranked_offers ORDER BY offer_id DESC LIMIT 1")
            .fetch_one(&world.pool)
            .await
            .unwrap()
    };

    // Without an offer there is nothing to end.
    let (status, body) = post(&mario, "/failed", json!({"why": "lost"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["ranked_queue"].is_null(), "{body}");
    let (status, _) = post(&mario, "/failed", json!({"why": "bored"})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // What each game says, then what both players are told, whether the
    // other stays, and how the offer ended.
    for (says, me, them, them_after, ended) in [
        (
            "declined",
            "turned_down",
            Some("opponent_gone"),
            "waiting",
            "refused",
        ),
        (
            "opponent_declined",
            "opponent_gone",
            Some("turned_down"),
            "waiting",
            "refused",
        ),
        (
            "opponent_unanswered",
            "opponent_gone",
            None,
            "waiting",
            "unanswered",
        ),
        (
            "lost",
            "no_connection",
            Some("no_connection"),
            "waiting",
            "lost",
        ),
    ] {
        for token in [&mario, &birnen] {
            assert_eq!(
                post(token, "", json!({"game": "R4QE"})).await.0,
                StatusCode::OK
            );
        }
        let since = queue(&mario).await["ranked_queue"]["since"].clone();
        // An offer both didn't accept yet can't fall through this way.
        post(&mario, "/answer", json!({"accept": true})).await;
        post(&mario, "/failed", json!({"why": says})).await;
        assert_eq!(queue(&mario).await["ranked_queue"]["state"], "offered");
        post(&birnen, "/answer", json!({"accept": true})).await;
        for (token, profile) in [(&mario, mine), (&birnen, his)] {
            post(token, "/ready", json!({"profile_id": profile, "met": true})).await;
        }
        assert_eq!(
            world.pairings.search_visible_to(mine),
            Visible::Only(vec![his])
        );

        let (status, body) = post(&mario, "/failed", json!({"why": says})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["ranked_queue"]["state"], "waiting", "{says}: {body}");
        assert_eq!(body["ranked_queue"]["notice"], me, "{says}: {body}");
        assert_eq!(body["ranked_queue"]["since"], since, "his place stays");
        assert_eq!(world.pairings.search_visible_to(mine), Visible::Everyone);
        assert_eq!(outcome().await, ended, "{says}");
        // The other game says it too, from its side: told as the first said.
        let (_, body) = post(&birnen, "/failed", json!({"why": "lost"})).await;
        assert_eq!(body["ranked_queue"]["state"], them_after, "{says}: {body}");
        match them {
            Some(them) => assert_eq!(body["ranked_queue"]["notice"], them, "{says}"),
            None => assert!(body["ranked_queue"]["notice"].is_null(), "{says}: {body}"),
        }
        assert_eq!(outcome().await, ended, "{says}: the first one counts");

        // Both stay: they wait on, apart for now, and don't hear of each
        // other.
        for token in [&mario, &birnen] {
            post(token, "", json!({"game": "R4QE"})).await;
            let current = queue(token).await;
            assert_eq!(current["ranked_queue"]["state"], "waiting", "{current}");
            assert!(current["ranked_queue"]["notice"].is_null(), "{current}");
            assert!(current["ranked_waiting"].is_null(), "{current}");
        }
        sqlx::query("UPDATE ranked_queue SET avoid_until = now()")
            .execute(&world.pool)
            .await
            .unwrap();
        assert_eq!(queue(&mario).await["ranked_queue"]["state"], "offered");
        for token in [&mario, &birnen] {
            world
                .send("DELETE", "/api/v1/ranked/queue", token, Value::Null)
                .await;
        }
    }

    // Mario didn't answer on the connection screen: he leaves the queue.
    for token in [&mario, &birnen] {
        post(token, "", json!({"game": "R4QE"})).await;
        post(token, "/answer", json!({"accept": true})).await;
    }
    for token in [&mario, &birnen] {
        post(token, "/answer", json!({"accept": true})).await;
    }
    assert_eq!(queue(&mario).await["ranked_queue"]["state"], "going");
    let (_, body) = post(&mario, "/failed", json!({"why": "unanswered"})).await;
    assert!(body["ranked_queue"].is_null(), "{body}");
    assert_eq!(body["ranked_queue_ended"]["outcome"], "unanswered");
    let (_, body) = post(&birnen, "/failed", json!({"why": "opponent_unanswered"})).await;
    assert_eq!(body["ranked_queue"]["state"], "waiting", "{body}");
    assert_eq!(body["ranked_queue"]["notice"], "opponent_gone");
    assert_eq!(outcome().await, "unanswered");
}

/// The online version word of Recharged 1.2.12, the first that says its own,
/// and the next one.
const VERSION: u32 = 1380122627;

impl World {
    /// `token`'s Recharged says its online version `word`; none: it is one
    /// from before 1.2.12, which never does.
    async fn plays_version(&self, token: &str, word: Option<u32>) {
        let word = word.map(|word| word.to_string());
        let said = word
            .as_deref()
            .map(|word| ("recharged-online-version", word));
        let (status, _) = self
            .send_with("GET", "/api/v1/me", token, said.as_slice(), Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK);
        if said.is_none() {
            self.send_from("GET", "/api/v1/me", token, Some("game"), Value::Null)
                .await;
            self.versions.pass(Duration::from_secs(60));
        }
    }
}

/// Games of different online versions never find each other: their players
/// learn it from the challenge, whoever sends it, instead of searching
/// forever.
#[sqlx::test]
async fn different_versions_start_no_set(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let luigi = world.sign_in("Luigi").await;
    world.befriend(&mario, &luigi).await;
    let mario_id = world.in_menus(&mario).await;
    let luigi_id = world.in_menus(&luigi).await;
    let error = |answer: &(StatusCode, Value)| answer.1["error"].as_str().unwrap().to_owned();

    // Mario has 1.2.12, Luigi an older one.
    world.plays_version(&luigi, None).await;
    world.plays_version(&mario, Some(VERSION)).await;
    let refused = world.challenge(&mario, luigi_id).await;
    assert_refused(&refused, StatusCode::CONFLICT, "version_newer");
    assert_eq!(
        error(&refused),
        "You need the same version of Recharged: Luigi has an older one."
    );
    assert_eq!(
        (&refused.1["older"], &refused.1["newer"]),
        (&json!("Luigi"), &json!("Mario"))
    );
    let refused = world.challenge(&luigi, mario_id).await;
    assert_refused(&refused, StatusCode::CONFLICT, "version_older");
    assert_eq!(
        error(&refused),
        "You need the same version of Recharged: Mario has a newer one."
    );
    assert_eq!(world.current(&mario).await["match"], Value::Null);
    assert_eq!(world.current(&luigi).await["match"], Value::Null);

    // Luigi updates: they play.
    world.plays_version(&luigi, Some(VERSION)).await;
    world.plays_version(&mario, Some(VERSION)).await;
    let (status, sent) = world.challenge(&mario, luigi_id).await;
    assert_eq!(status, StatusCode::CREATED, "{sent}");
    let uri = |what: &str| format!("/api/v1/matches/{}/{what}", sent["id"]);

    // Mario's next one comes before Luigi answers: no accept, but a decline
    // or, once they have the same again, the accept.
    world.plays_version(&mario, Some(VERSION + 1)).await;
    assert_refused(
        &world
            .game("POST", &uri("accept"), &luigi, Value::Null)
            .await,
        StatusCode::CONFLICT,
        "version_older",
    );
    world.plays_version(&luigi, Some(VERSION + 1)).await;
    let (status, go) = world
        .game("POST", &uri("accept"), &luigi, Value::Null)
        .await;
    assert_eq!((status, &go["stage"]), (StatusCode::OK, &json!("go")));

    // Their games stopped, and Luigi went back to the older one: no Ready to
    // play! (but taking it back), and no rematch once the set is over.
    let ready = async |token: &str, ready: bool| {
        world
            .game(
                "POST",
                &uri("ready-to-play"),
                token,
                json!({ "ready": ready }),
            )
            .await
    };
    assert_eq!(ready(&mario, false).await.0, StatusCode::OK);
    world.plays_version(&luigi, Some(VERSION)).await;
    assert_refused(
        &ready(&mario, true).await,
        StatusCode::CONFLICT,
        "version_newer",
    );
    assert_eq!(ready(&luigi, false).await.0, StatusCode::OK);
    world.finished(sent["id"].as_i64().unwrap()).await;
    assert_refused(
        &world
            .game("POST", &uri("rematch"), &luigi, Value::Null)
            .await,
        StatusCode::CONFLICT,
        "version_older",
    );
    world.plays_version(&luigi, Some(VERSION + 1)).await;
    let (status, again) = world
        .game("POST", &uri("rematch"), &luigi, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    // A challenge is declined whatever the versions.
    world.plays_version(&mario, Some(VERSION)).await;
    let decline = format!("/api/v1/matches/{}/decline", again["id"]);
    let (status, _) = world.game("POST", &decline, &mario, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
}

/// Two players nobody knows the versions of, or whose older Recharged say
/// nothing, challenge each other as before.
#[sqlx::test]
async fn unknown_versions_are_no_refusal(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let luigi = world.sign_in("Luigi").await;
    world.befriend(&mario, &luigi).await;
    let luigi_id = world.in_menus(&luigi).await;
    world.plays_version(&mario, None).await;
    world.plays_version(&luigi, None).await;
    let (status, sent) = world.challenge(&mario, luigi_id).await;
    assert_eq!(status, StatusCode::CREATED, "{sent}");
}

/// Every computer of a set of parties, and of a co-op set, has the same
/// version; also when it only gets another one during the ready check.
#[sqlx::test]
async fn a_partys_versions_count(pool: PgPool) {
    let world = World::new(pool);
    let mut tokens = Vec::new();
    for name in ["Mario", "Peach", "Luigi", "Daisy"] {
        tokens.push(world.sign_in(name).await);
    }
    let [mario, peach, luigi, daisy]: [String; 4] = tokens.try_into().unwrap();
    world.befriend(&mario, &peach).await;
    world.befriend(&mario, &luigi).await;
    world.befriend(&luigi, &daisy).await;
    world.party_up(&mario, &peach).await;
    world.party_up(&luigi, &daisy).await;
    let luigi_id = world.in_menus(&luigi).await;
    for token in [&mario, &peach, &luigi] {
        world.plays_version(token, Some(VERSION)).await;
    }

    // The other leader's partner, whom the challenger never picked.
    world.plays_version(&daisy, Some(VERSION + 1)).await;
    let refused = world.challenge(&mario, luigi_id).await;
    assert_refused(&refused, StatusCode::CONFLICT, "version_older");
    assert!(
        refused.1["error"]
            .as_str()
            .unwrap()
            .contains("Daisy has a newer one")
    );
    // Two others, where nobody knows the challenger's.
    world.plays_version(&mario, None).await;
    for token in [&peach, &luigi] {
        world.plays_version(token, Some(1380122626)).await;
    }
    world.plays_version(&daisy, Some(1380122625)).await;
    let refused = world.challenge(&mario, luigi_id).await;
    assert_refused(&refused, StatusCode::CONFLICT, "version_other");
    assert_eq!(
        refused.1["error"],
        "You need the same version of Recharged: Daisy has an older one than Peach."
    );

    // A co-op set and its ready check.
    let coop = async || {
        world
            .game(
                "POST",
                "/api/v1/matches",
                &mario,
                json!({"coop": true, "rule_set": 1, "ready_check": true}),
            )
            .await
    };
    world.plays_version(&mario, Some(VERSION)).await;
    assert_refused(&coop().await, StatusCode::CONFLICT, "version_newer");
    world.plays_version(&peach, Some(VERSION)).await;
    let (status, made) = coop().await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    world.plays_version(&mario, Some(VERSION + 1)).await;
    let check = format!("/api/v1/matches/{}/ready-check", made["id"]);
    let answer = async |ready: bool| {
        world
            .game("POST", &check, &peach, json!({ "ready": ready }))
            .await
    };
    assert_refused(&answer(true).await, StatusCode::CONFLICT, "version_older");
    assert_eq!(answer(false).await.0, StatusCode::OK);
}

/// A search for a random opponent asks nobody whose game the searcher's
/// can't meet.
#[sqlx::test]
async fn a_search_pairs_players_of_one_version(pool: PgPool) {
    let world = World::new(pool);
    let mario = world.sign_in("Mario").await;
    let luigi = world.sign_in("Luigi").await;
    let (status, _) = world
        .send(
            "PUT",
            "/api/v1/me/available",
            &luigi,
            json!({"available": true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    world.plays_version(&luigi, None).await;
    world.plays_version(&mario, Some(VERSION)).await;
    let (status, body) = world
        .game(
            "POST",
            "/api/v1/search",
            &mario,
            json!({"rule_set": 1, "game": "R4QE"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let now = world.current(&mario).await;
    assert_eq!(
        (&now["search"]["asked"], &now["match"]),
        (&json!(0), &Value::Null)
    );
    // Luigi updates: asked at once.
    world.plays_version(&luigi, Some(VERSION)).await;
    let now = world.current(&mario).await;
    assert_eq!(
        (&now["search"]["asked"], &now["match"]["opponent"]["name"]),
        (&json!(1), &json!("Luigi"))
    );
}
