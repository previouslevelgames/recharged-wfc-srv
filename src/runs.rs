//! A server's runs (docs/install.md, "Updates and restarts"): each start is
//! one, in `server_runs`. What a run holds in memory and the next must know,
//! GPCM's logins ([`crate::gpcm`]) and the relayed matches
//! ([`crate::relay_store`]), is in the database under it. A run takes over
//! from the runs that are gone: they said so as they stopped, their server
//! (by its host name) started again, or their heartbeat stopped.

use std::time::Duration;

use sqlx::PgPool;
use tokio::time::MissedTickBehavior;
use tracing::warn;

use crate::online;

/// A run says this often that it is there.
const HEARTBEAT: Duration = Duration::from_secs(10);
/// Runs that are gone are forgotten after this long, with their logins.
const KEPT_DAYS: i32 = 1;

/// Signs NAS's login tokens.
pub const NAS_TOKENS: &str = "nas tokens";
/// Signs the streams' watch tickets.
pub const WATCH_TICKETS: &str = "watch tickets";
/// Signs the RANKED tickets, unless `RANKED_TICKET_KEY` does.
pub const RANKED_TICKETS: &str = "ranked tickets";

/// This run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run(pub i64);

impl Run {
    /// Begins a run of this server: a run of it before is gone.
    pub async fn begin(pool: &PgPool) -> Result<Self, sqlx::Error> {
        let mut tx = pool.begin().await?;
        sqlx::query!(
            "UPDATE server_runs SET stopped_at = heartbeat_at
             WHERE server = $1 AND stopped_at IS NULL",
            online::server(),
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query!(
            "DELETE FROM server_runs WHERE heartbeat_at < now() - make_interval(days => $1)",
            KEPT_DAYS,
        )
        .execute(&mut *tx)
        .await?;
        let run_id = sqlx::query_scalar!(
            "INSERT INTO server_runs (server, version) VALUES ($1, $2) RETURNING run_id",
            online::server(),
            crate::VERSION,
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Self(run_id))
    }

    /// Says every [`HEARTBEAT`] that the run is there, for as long as it is;
    /// one that fails is skipped.
    pub async fn keep(self, pool: &PgPool) -> std::io::Result<()> {
        let mut every = tokio::time::interval(HEARTBEAT);
        every.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            let kept = sqlx::query!(
                "UPDATE server_runs SET heartbeat_at = now(), stopped_at = NULL WHERE run_id = $1",
                self.0,
            )
            .execute(pool)
            .await;
            if let Err(error) = kept {
                warn!(target: "runs", %error, "heartbeat not stored");
            }
        }
    }

    /// The run is over: the next takes over from it at once.
    pub async fn stop(self, pool: &PgPool) -> Result<(), sqlx::Error> {
        sqlx::query!(
            "UPDATE server_runs SET heartbeat_at = now(), stopped_at = now() WHERE run_id = $1",
            self.0,
        )
        .execute(pool)
        .await?;
        Ok(())
    }
}

/// The server's key `name`: made by the first start that asks for it, the
/// same ever after, so that what it signed holds across restarts.
pub async fn key(pool: &PgPool, name: &str) -> Result<[u8; 32], sqlx::Error> {
    let made: [u8; 32] = rand::random();
    sqlx::query!(
        "INSERT INTO server_keys (name, key) VALUES ($1, $2) ON CONFLICT (name) DO NOTHING",
        name,
        &made[..],
    )
    .execute(pool)
    .await?;
    let key = sqlx::query_scalar!("SELECT key FROM server_keys WHERE name = $1", name)
        .fetch_one(pool)
        .await?;
    key.try_into()
        .map_err(|_| sqlx::Error::Decode(format!("server key {name}: not 32 bytes").into()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Another server's run, last heard from `ago` seconds ago.
    pub(crate) async fn other(pool: &PgPool, server: &str, ago: i32) -> Run {
        Run(sqlx::query_scalar(
            "INSERT INTO server_runs (server, version, heartbeat_at)
             VALUES ($1, '1.0.0', now() - make_interval(secs => $2)) RETURNING run_id",
        )
        .bind(server)
        .bind(f64::from(ago))
        .fetch_one(pool)
        .await
        .unwrap())
    }

    async fn stopped(pool: &PgPool, run: Run) -> bool {
        sqlx::query_scalar("SELECT stopped_at IS NOT NULL FROM server_runs WHERE run_id = $1")
            .bind(run.0)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[sqlx::test]
    async fn a_start_ends_the_server_s_run_before_it_and_no_other_s(pool: PgPool) {
        let other = other(&pool, "another-server", 5).await;
        let killed = Run::begin(&pool).await.unwrap();
        let next = Run::begin(&pool).await.unwrap();
        assert_ne!(killed, next);
        assert!(stopped(&pool, killed).await);
        assert!(!stopped(&pool, other).await);
        assert!(!stopped(&pool, next).await);
        next.stop(&pool).await.unwrap();
        assert!(stopped(&pool, next).await);
    }

    #[sqlx::test]
    async fn runs_long_gone_are_forgotten(pool: PgPool) {
        let gone = other(&pool, "another-server", 2 * 24 * 60 * 60).await;
        Run::begin(&pool).await.unwrap();
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM server_runs WHERE run_id = $1")
            .bind(gone.0)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 0);
    }

    #[sqlx::test]
    async fn a_key_stays_the_same_across_starts(pool: PgPool) {
        let key = super::key(&pool, NAS_TOKENS).await.unwrap();
        assert_eq!(super::key(&pool, NAS_TOKENS).await.unwrap(), key);
        assert_ne!(super::key(&pool, WATCH_TICKETS).await.unwrap(), key);
    }
}
