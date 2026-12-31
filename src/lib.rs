use std::{sync::Arc, time::Duration};

use axum::{Json, Router, http::header, routing::get};
use serde::Serialize;
use tokio::net::{TcpListener, UdpSocket};
use tower_http::trace::TraceLayer;

mod accounts;
mod activity;
pub mod admin;
mod api_keys;
mod bans;
mod game_stats;
mod gamestats;
mod gpcm;
mod html;
mod launcher_message;
pub mod maintenance;
mod master;
mod nas;
mod natneg;
mod online;
mod pairing;
pub mod profiles;
mod public_api;
pub mod relay;
mod relay_store;
pub mod replays;
mod reports;
mod runs;
mod serverbrowser;
mod streams;
mod switches;
mod texture_pack;

pub const REVISION: &str = env!("BUILD_REVISION");
/// The release, from `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The daily log files in `LOG_DIR` are `recharged-wfc-srv.2026-10-24.log`;
/// `/admin` reads them.
pub const LOG_FILE_PREFIX: &str = "recharged-wfc-srv";
pub const LOG_FILE_SUFFIX: &str = "log";

/// The one game this server serves, as GameSpy names it.
const GAME_NAME: &str = "mschargedwii";

/// The server's services and what they share: the database, NAS's login
/// tokens, which GPCM checks, GPCM's logins, which gamestats2 checks and
/// `/admin` shows, and the master server's sessions.
#[derive(Clone)]
pub struct App {
    pool: sqlx::PgPool,
    /// `/admin`'s connections ([`App::with_admin_pool`]).
    admin_pool: sqlx::PgPool,
    tickets: Arc<nas::Tickets>,
    gpcm: Arc<gpcm::Gpcm>,
    master: Arc<master::Master>,
    /// What happened in matchmaking lately, which `/admin` shows.
    activity: Arc<activity::Activity>,
    /// Matches' games kept for RANKED: the profile service sets them, the
    /// server browser lists by them.
    pairings: Arc<pairing::Pairings>,
    /// Replays of ranked games with a top player, when kept.
    replays: Option<Arc<replays::Replays>>,
    /// The games streaming as they are played, with replays.
    streams: Option<Arc<streams::Streams>>,
    /// RANKED with Discord players only, when it needs Discord.
    ranked_discord: Option<Arc<serverbrowser::DiscordGate>>,
    /// RANKED by skill, with profiles (whose players have an ELO).
    ranked_skill: Option<Arc<serverbrowser::SkillGate>>,
    /// This start of the server, which goes on where the one before stopped;
    /// none in a server on its own, as in tests ([`App::new`]).
    run: Option<runs::Run>,
    keys: Keys,
}

/// The keys the server signs with: the same after a restart, or, in a server
/// on its own, of this process.
#[derive(Clone)]
struct Keys {
    nas_tokens: [u8; 32],
    watch_tickets: [u8; 32],
    ranked_tickets: [u8; 32],
}

impl App {
    /// A server on its own, which forgets its logins as it stops: for tests.
    pub fn new(pool: sqlx::PgPool) -> Self {
        let keys = Keys {
            nas_tokens: rand::random(),
            watch_tickets: rand::random(),
            ranked_tickets: rand::random(),
        };
        Self::of_run(pool, keys, None)
    }

    /// A start of the server (docs/install.md, "Updates and restarts"): it
    /// signs with the keys of the one before, knows its logins, whose games
    /// come back, and goes on with the matches it relayed.
    pub async fn start(pool: sqlx::PgPool) -> Result<Self, sqlx::Error> {
        let keys = Keys {
            nas_tokens: runs::key(&pool, runs::NAS_TOKENS).await?,
            watch_tickets: runs::key(&pool, runs::WATCH_TICKETS).await?,
            ranked_tickets: runs::key(&pool, runs::RANKED_TICKETS).await?,
        };
        let run = runs::Run::begin(&pool).await?;
        let app = Self::of_run(pool, keys, Some(run));
        app.gpcm.take_over().await?;
        Ok(app)
    }

    fn of_run(pool: sqlx::PgPool, keys: Keys, run: Option<runs::Run>) -> Self {
        let tickets = Arc::new(nas::Tickets::with_key(keys.nas_tokens));
        let activity = Arc::<activity::Activity>::default();
        let pairings = Arc::<pairing::Pairings>::default();
        let mut gpcm = gpcm::Gpcm::new(pool.clone(), tickets.clone(), activity.clone())
            .with_pairings(pairings.clone());
        if let Some(run) = run {
            gpcm = gpcm.keeping(run);
        }
        Self {
            gpcm: Arc::new(gpcm),
            master: Arc::default(),
            activity,
            pairings,
            replays: None,
            streams: None,
            ranked_discord: None,
            ranked_skill: None,
            admin_pool: pool.clone(),
            pool,
            tickets,
            run,
            keys,
        }
    }

    /// Says that this start of the server is there, and looks after the
    /// logins and matches of the one before, for as long as it runs; a server
    /// on its own waits for good.
    pub async fn keep_run(&self) -> std::io::Result<()> {
        let Some(run) = self.run else {
            return std::future::pending().await;
        };
        tokio::select! {
            result = run.keep(&self.pool) => result,
            result = self.gpcm.keep_logins() => result,
            result = reports::keep_settled(self.pool.clone()) => result,
            result = profiles::rushes::store::keep_settled(self.pool.clone()) => result,
        }
    }

    /// The server stops: the next start takes over at once. What its
    /// services still do until the process ends counts too.
    pub async fn stop(&self) -> Result<(), sqlx::Error> {
        self.gpcm.flush().await;
        match self.run {
            Some(run) => run.stop(&self.pool).await,
            None => Ok(()),
        }
    }

    /// `/admin` reads and changes the database on the connections of `pool`,
    /// to the same database: a long report or CSV download then never keeps
    /// a game's login waiting for one. Without it `/admin` shares the games'.
    pub fn with_admin_pool(mut self, pool: sqlx::PgPool) -> Self {
        self.admin_pool = pool;
        self
    }

    /// Keeps replays of ranked games with a top player, with `config`.
    pub fn with_replays(mut self, config: Option<replays::Config>) -> Self {
        self.streams = config
            .as_ref()
            .map(|_| Arc::new(streams::Streams::with_key(self.keys.watch_tickets)));
        self.replays = config.map(|config| Arc::new(replays::Replays::new(config)));
        self
    }

    /// RANKED meets only Discord players outside a match, when `profiles`
    /// says so ([`profiles::Config::ranked_discord_only`]).
    pub fn with_ranked_discord(mut self, profiles: Option<&profiles::Config>) -> Self {
        self.ranked_discord =
            profiles
                .filter(|config| config.ranked_discord_only())
                .map(|config| {
                    Arc::new(serverbrowser::DiscordGate::new(
                        self.pool.clone(),
                        config.test_sign_in,
                    ))
                });
        self
    }

    /// RANKED by skill, when the profile service runs (`profiles`): its
    /// players' ELOs are on mariostrikers.gg.
    pub fn with_ranked_skill(mut self, profiles: Option<&profiles::Config>) -> Self {
        self.ranked_skill =
            profiles.map(|_| Arc::new(serverbrowser::SkillGate::new(self.pool.clone())));
        self
    }

    /// The HTTP routes: status, players online, NAS, gamestats2, match
    /// reports, the public API, and `/admin` and the profile service with
    /// their configurations. NAS, gamestats2, the reports and the public API
    /// need the caller's
    /// address: serve them with
    /// `into_make_service_with_connect_info::<SocketAddr>()`.
    pub fn router(
        &self,
        admin: Option<admin::Config>,
        profiles: Option<profiles::Config>,
    ) -> Router {
        let mut router = Router::new()
            .route("/status", get(status))
            .merge(nas::router(self.pool.clone(), self.tickets.clone()))
            .merge(gamestats::router(
                self.pool.clone(),
                self.gpcm.clone(),
                self.pairings.clone(),
            ))
            .merge(reports::router(
                self.pool.clone(),
                self.gpcm.clone(),
                self.replays.clone(),
                self.streams.clone(),
            ))
            .merge(online::router(self.pool.clone(), self.gpcm.clone()));
        // Players' flags and the addresses of the public API's keys, from
        // the country database profiles name.
        let countries = Arc::new(
            profiles
                .as_ref()
                .and_then(|config| config.countries.as_deref())
                .map(profiles::countries::Countries::open)
                .unwrap_or_default(),
        );
        router = router.merge(public_api::router(
            self.pool.clone(),
            self.replays.clone(),
            self.streams.clone(),
            countries.clone(),
        ));
        // The Settings page switches test sign-in and posts the launcher's
        // message while profiles run.
        let test_sign_in = profiles.as_ref().map(|config| config.test_sign_in);
        // ...and mariostrikers.gg's reports with its key.
        let mariostrikers = profiles
            .as_ref()
            .is_some_and(|config| config.mariostrikers.is_some());
        if let Some(config) = admin {
            router = router.merge(admin::router(
                self.admin_pool.clone(),
                self.pool.clone(),
                self.gpcm.clone(),
                self.master.clone(),
                self.activity.clone(),
                self.pairings.clone(),
                config,
                test_sign_in,
                mariostrikers,
                self.streams.clone(),
                self.replays.clone(),
            ));
        }
        if let Some(config) = profiles {
            router = router.merge(profiles::router(
                self.pool.clone(),
                self.gpcm.clone(),
                self.master.clone(),
                self.pairings.clone(),
                countries,
                config,
                self.keys.ranked_tickets,
                self.run.is_some(),
            ));
        }
        // One span per request; its events are at `debug` (`RUST_LOG=tower_http=debug`).
        router.layer(TraceLayer::new_for_http())
    }

    /// GPCM, the GameSpy login, on `listener` (TCP 29900).
    pub async fn serve_gpcm(&self, listener: TcpListener) -> std::io::Result<()> {
        self.gpcm.clone().serve(listener).await
    }

    /// The server browser, which lists the master server's sessions, on
    /// `listener` (TCP 28910).
    pub async fn serve_server_browser(&self, listener: TcpListener) -> std::io::Result<()> {
        serverbrowser::serve(
            self.master.clone(),
            self.activity.clone(),
            self.pairings.clone(),
            self.ranked_discord.clone(),
            self.ranked_skill.clone(),
            listener,
        )
        .await
    }

    /// NAT negotiation on `socket` (UDP 27901), with the relay for games
    /// that cannot reach each other if `relay` has its settings. The relayed
    /// matches go to the database, for `/admin`.
    pub async fn serve_natneg(
        &self,
        socket: UdpSocket,
        relay: Option<relay::Config>,
    ) -> std::io::Result<()> {
        // Started without the relay too: it ends the matches a run with the
        // relay left open.
        let (recorder, records) = relay_store::Recorder::new();
        let here = relay_store::Here {
            run: self.run,
            address: relay.as_ref().map(|config| config.address.clone()),
        };
        let natneg = Arc::new(natneg::Natneg::new(
            self.activity.clone(),
            self.master.clone(),
            Some(self.gpcm.clone()),
            self.pairings.clone(),
            relay,
            Some(recorder),
        ));
        if here.address.is_some() {
            match relay_store::failures(&self.pool).await {
                Ok(failures) => natneg.recall(failures),
                Err(error) => {
                    tracing::warn!(target: "natneg", %error, "failures without the relay not recalled");
                }
            }
        }
        self.relay_on(&natneg, &here).await;
        tokio::spawn(relay_store::run(self.pool.clone(), here.clone(), records));
        tokio::select! {
            result = natneg.clone().serve(socket) => result,
            never = async {
                // A server that was killed is gone half a minute later only.
                for _ in 0..12 {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    self.relay_on(&natneg, &here).await;
                }
                std::future::pending().await
            } => never,
        }
    }

    /// Goes on with the matches the server relayed before it restarted.
    async fn relay_on(&self, natneg: &natneg::Natneg, here: &relay_store::Here) {
        match relay_store::take_over(&self.pool, here).await {
            Ok(matches) => natneg.relay_on(matches),
            Err(error) => {
                tracing::warn!(target: "natneg", %error, "relayed matches not taken over");
            }
        }
    }

    /// The QR2 master server on `socket` (UDP 27900).
    pub async fn serve_master(&self, socket: UdpSocket) -> std::io::Result<()> {
        self.master.clone().serve(socket).await
    }

    /// Joins the matches whose two sides each opened one (docs/reports.md,
    /// "Pairing"): when the server starts, and daily in the maintenance.
    /// How many it joined.
    pub async fn join_split_matches(&self) -> Result<usize, sqlx::Error> {
        let (joined, dropped) = reports::join_split(&self.pool).await?;
        if let Some(replays) = &self.replays {
            replays.forget(dropped).await;
        }
        Ok(joined)
    }

    /// The streams' limits as an owner set them last, and whether an owner
    /// stopped them (docs/reports.md, "Streams"): a limit not set is no
    /// limit. Without streams, nothing to do.
    pub async fn load_stream_seats(
        &self,
    ) -> Result<Option<(streams::SeatLimits, bool)>, sqlx::Error> {
        let Some(streams) = &self.streams else {
            return Ok(None);
        };
        let limits = streams::stored_seat_limits(&self.pool)
            .await?
            .map(|set| set.limits)
            .unwrap_or_default();
        let paused = switches::enabled(&self.pool, switches::STREAMS_PAUSED, false).await?;
        streams.apply_limits(limits);
        streams.seats.set_paused(paused);
        Ok(Some((limits, paused)))
    }

    /// Meters the streams for `/admin`'s Streams page: every few seconds,
    /// and a sample a minute in the database; without streams, waits for
    /// good.
    pub async fn sample_streams(&self) -> std::io::Result<()> {
        match &self.streams {
            Some(streams) => {
                streams
                    .clone()
                    .run_meter(self.pool.clone(), online::server())
                    .await
            }
            None => std::future::pending().await,
        }
    }

    /// Samples the players online once a minute, for `/admin`'s Monitoring.
    pub async fn sample_online(&self) -> std::io::Result<()> {
        online::run(self.pool.clone(), self.gpcm.clone()).await
    }

    /// Records the tournament sets that are over, every half minute, so that
    /// their Watch plays them again (docs/tournaments.md, "Watching a set").
    pub async fn record_sets(&self) -> std::io::Result<()> {
        profiles::tournaments::watched::run_recorder(self.pool.clone()).await
    }

    /// Works out the top players whose ranked games are kept as replays,
    /// once a minute; without replays, waits for good.
    pub async fn find_replay_players(&self) -> std::io::Result<()> {
        match &self.replays {
            Some(replays) => replays.run(self.pool.clone()).await,
            None => std::future::pending().await,
        }
    }

    /// Runs the daily maintenance (docs/install.md, "Daily maintenance") at
    /// `config`'s time, for good; off, waits for good.
    pub async fn maintain(&self, config: Option<maintenance::Config>) -> std::io::Result<()> {
        match config {
            Some(config) => maintenance::run(self.pool.clone(), self.replays.clone(), config).await,
            None => std::future::pending().await,
        }
    }

    /// The database, for the start's checks.
    pub fn pool(&self) -> &sqlx::PgPool {
        &self.pool
    }

    /// Reads the game stats of the kept replays not read yet (docs/stats.md),
    /// at once and then every few minutes; without replays, waits for good.
    pub async fn read_game_stats(&self) -> std::io::Result<()> {
        match &self.replays {
            Some(replays) => replays.read_stats(self.pool.clone()).await,
            None => std::future::pending().await,
        }
    }
}

#[derive(Serialize)]
struct Status {
    status: &'static str,
    revision: &'static str,
}

async fn status() -> impl axum::response::IntoResponse {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(Status {
            status: "ok",
            revision: REVISION,
        }),
    )
}
