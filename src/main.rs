use std::{
    env,
    error::Error,
    io::{self, IsTerminal},
    net::SocketAddr,
    num::NonZeroUsize,
    sync::Arc,
    time::Duration,
};

use recharged_wfc_srv::App;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tokio::{
    net::{TcpListener, UdpSocket},
    sync::Notify,
};
use tracing::{info, warn};
use tracing_appender::{
    non_blocking::WorkerGuard,
    rolling::{RollingFileAppender, Rotation},
};
use tracing_subscriber::{EnvFilter, fmt, layer::SubscriberExt, util::SubscriberInitExt};

/// How long the HTTP requests under way may take once the server stops…
const STOP_WITHIN: Duration = Duration::from_secs(1);
/// …and the database then, to store what the next start goes on with.
const STORE_WITHIN: Duration = Duration::from_secs(3);

/// Logs to stderr and, with `LOG_DIR`, to one file per day (UTC) there. The
/// guard flushes the file when dropped.
fn init_tracing() -> Result<Option<WorkerGuard>, Box<dyn Error>> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let stderr = fmt::layer()
        .with_writer(io::stderr)
        .with_ansi(io::stderr().is_terminal());

    let (file, guard) = match var("LOG_DIR") {
        Some(dir) => {
            let appender = RollingFileAppender::builder()
                .rotation(Rotation::DAILY)
                .filename_prefix(recharged_wfc_srv::LOG_FILE_PREFIX)
                .filename_suffix(recharged_wfc_srv::LOG_FILE_SUFFIX)
                .max_log_files(retention_days()?.get())
                .build(&dir)
                .map_err(|error| format!("LOG_DIR {dir}: {error}"))?;
            let (writer, guard) = tracing_appender::non_blocking(appender);
            (
                Some(fmt::layer().with_writer(writer).with_ansi(false)),
                Some(guard),
            )
        }
        None => (None, None),
    };

    tracing_subscriber::registry()
        .with(filter)
        .with(stderr)
        .with(file)
        .init();
    Ok(guard)
}

/// How many daily files `LOG_DIR` keeps: `LOG_RETENTION_DAYS`, or 14.
fn retention_days() -> Result<NonZeroUsize, Box<dyn Error>> {
    match var("LOG_RETENTION_DAYS") {
        Some(days) => days
            .parse()
            .map_err(|error| format!("LOG_RETENTION_DAYS: {error}").into()),
        None => Ok(NonZeroUsize::new(14).unwrap()),
    }
}

/// The variable `name`, unless it is unset or empty.
fn var(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}

/// How many connections to the database the games' endpoints and the server's
/// own work share.
const CONNECTIONS: u32 = 5;
/// ...and how many `/admin` has: a maintenance run takes two, a CSV download
/// one for as long as it lasts, and a page one.
const ADMIN_CONNECTIONS: u32 = 4;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let logs = init_tracing()?;

    let admin = recharged_wfc_srv::admin::Config::from_env()?;
    let profiles = recharged_wfc_srv::profiles::Config::from_env()?;
    let relay = recharged_wfc_srv::relay::Config::from_env()?;
    let mut replays = recharged_wfc_srv::replays::Config::from_env()?;
    let maintenance = recharged_wfc_srv::maintenance::Config::from_env()?;

    // DATABASE_URL in local development; the container provides PG* instead.
    let database = match env::var("DATABASE_URL") {
        Ok(url) => url.parse()?,
        Err(_) => PgConnectOptions::new(),
    }
    // Names the server's connections in pg_stat_activity and on /admin.
    .application_name("recharged-wfc-srv");
    // The dashboard's own, opened as its pages ask.
    let admin_pool = PgPoolOptions::new()
        .max_connections(ADMIN_CONNECTIONS)
        .connect_lazy_with(database.clone().application_name("recharged-wfc-srv-admin"));
    let pool = PgPoolOptions::new()
        .max_connections(CONNECTIONS)
        .connect_with(database)
        .await?;
    sqlx::migrate!().run(&pool).await?;

    let http = TcpListener::bind(("0.0.0.0", port("PORT", 8080)?)).await?;
    let gpcm = TcpListener::bind(("0.0.0.0", port("GPCM_PORT", 29900)?)).await?;
    let master = UdpSocket::bind(("0.0.0.0", port("MASTER_PORT", 27900)?)).await?;
    let browser = TcpListener::bind(("0.0.0.0", port("SERVER_BROWSER_PORT", 28910)?)).await?;
    let natneg = UdpSocket::bind(("0.0.0.0", port("NATNEG_PORT", 27901)?)).await?;
    info!(
        "recharged-wfc-srv listening on {} (HTTP), {} (GPCM), {}/udp (master), {} (server browser) and {}/udp (NAT negotiation) (revision {})",
        http.local_addr()?,
        gpcm.local_addr()?,
        master.local_addr()?,
        browser.local_addr()?,
        natneg.local_addr()?,
        recharged_wfc_srv::REVISION
    );

    match &admin {
        Some(config) => info!("Admin dashboard at {}/admin", config.public_url),
        None => info!(
            "Admin dashboard disabled: set {} to enable it",
            recharged_wfc_srv::admin::VARIABLES.join(", ")
        ),
    }

    match &profiles {
        Some(config) => info!(
            "Profiles at {}/api/v1 (sign-in: {})",
            config.public_url,
            match (config.discord.is_some(), config.test_sign_in) {
                (true, true) => "Discord and test names",
                (true, false) => "Discord",
                _ => "test names only",
            }
        ),
        None => info!(
            "Profiles disabled: set {} to enable them",
            recharged_wfc_srv::profiles::VARIABLES.join(", ")
        ),
    }

    match &relay {
        Some(config) => info!(
            "NAT negotiation relay at {}, {} ({}, at most {} matches at once)",
            config.address,
            match config.ports[..] {
                [] => format!("port {} shared", config.port),
                [port] => format!("port {port} per pair"),
                ref ports => format!("{} ports per pair from {}", ports.len(), ports[0]),
            },
            match config.mode {
                recharged_wfc_srv::relay::Mode::Auto => "for games that cannot reach each other",
                recharged_wfc_srv::relay::Mode::Always => "for every match",
            },
            config.capacity()
        ),
        None => info!("NAT negotiation relay off: set NATNEG_RELAY_ADDRESS to enable it"),
    }

    match &replays {
        Some(config) => match config.prepare() {
            Ok(()) => info!(
                "Replays of {} kept in {}",
                config.describe(),
                config.dir.display()
            ),
            Err(error) => {
                warn!(
                    "Replays off: {} cannot be written to: {error}",
                    config.dir.display()
                );
                replays = None;
            }
        },
        None => info!("Replays off: set REPLAYS to all, ranked or top to keep online games"),
    }

    let app = App::start(pool)
        .await?
        .with_admin_pool(admin_pool)
        .with_replays(replays)
        .with_ranked_discord(profiles.as_ref())
        .with_ranked_skill(profiles.as_ref());
    if profiles
        .as_ref()
        .is_some_and(recharged_wfc_srv::profiles::Config::ranked_discord_only)
    {
        info!("RANKED outside a match meets only Discord players");
    }
    match app.join_split_matches().await {
        Ok(0) => {}
        Ok(joined) => info!("Split matches joined: {joined} (each side had opened one)"),
        Err(error) => warn!("Split matches not joined: {error}"),
    }
    match &maintenance {
        Some(config) => {
            let next = recharged_wfc_srv::maintenance::next_run(app.pool(), config)
                .await
                .map_err(|error| {
                    format!("MAINTENANCE_TIME_ZONE: {} ({error})", config.describe())
                })?;
            info!("Daily maintenance at {} (next {next})", config.describe());
        }
        None => info!("Daily maintenance off: MAINTENANCE_AT is off"),
    }
    recharged_wfc_srv::maintenance::note(maintenance.as_ref());
    match app.load_stream_seats().await {
        Ok(None) => {}
        Ok(Some((limits, paused))) => info!(
            "Streams{}: seats {} a game, {} in all, {} streams an address; catch-up {}",
            if paused { " stopped by an owner" } else { "" },
            seats(limits.per_stream),
            seats(limits.total),
            seats(limits.per_address),
            limits
                .catch_up_kib
                .map_or_else(|| "no limit".into(), |kib| format!("{kib} KiB/s")),
        ),
        Err(error) => warn!("Streams' limits not read, none limited: {error}"),
    }
    let router = app.router(admin, profiles);
    // On a signal the HTTP requests under way get a moment to end. A live
    // stream, a replay or a spectator's stream would go on for minutes: its
    // client tries again at the server that comes back. The others stop then.
    let stopping = Arc::new(Notify::new());
    let stopped = stopping.clone();
    tokio::select! {
        result = axum::serve(http, router.into_make_service_with_connect_info::<SocketAddr>())
            .with_graceful_shutdown(async move {
                shutdown().await;
                stopping.notify_one();
            }) => result?,
        () = async {
            stopped.notified().await;
            tokio::time::sleep(STOP_WITHIN).await;
        } => {}
        result = app.keep_run() => result?,
        result = app.serve_gpcm(gpcm) => result?,
        result = app.serve_master(master) => result?,
        result = app.serve_server_browser(browser) => result?,
        result = app.serve_natneg(natneg, relay) => result?,
        result = app.sample_online() => result?,
        result = app.sample_streams() => result?,
        result = app.find_replay_players() => result?,
        result = app.read_game_stats() => result?,
        result = app.record_sets() => result?,
        result = app.maintain(maintenance) => result?,
    }
    // The next start goes on where this one stops. Quickly: Docker waits 10
    // seconds before it kills the server.
    match tokio::time::timeout(STORE_WITHIN, app.stop()).await {
        Ok(Ok(())) => info!("Stopped"),
        Ok(Err(error)) => warn!("The stop was not stored: {error}"),
        Err(_) => warn!("The stop was not stored: the database did not answer"),
    }
    // Not waiting for the threads that still read or write a replay.
    drop(logs);
    std::process::exit(0);
}

/// A seat limit for the log: its number, or "no limit".
fn seats(limit: Option<u32>) -> String {
    limit.map_or_else(|| "no limit".into(), |limit| limit.to_string())
}

/// The port in the variable `name`, or `default`.
fn port(name: &str, default: u16) -> Result<u16, Box<dyn Error>> {
    match env::var(name) {
        Ok(port) => port
            .parse()
            .map_err(|error| format!("{name}: {error}").into()),
        Err(_) => Ok(default),
    }
}

async fn shutdown() {
    let interrupt = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to listen for Ctrl+C");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to listen for SIGTERM")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = interrupt => {},
        () = terminate => {},
    }
    info!("Shutting down");
}
