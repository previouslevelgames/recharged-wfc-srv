//! How fast the spectators who catch up and the replays may take the
//! server's upload, all of them together (docs/reports.md, "Streams"): a
//! bucket that fills at the owner's rate, one second of it at most, and that
//! a frame may take into debt; the next frame waits until the debt is paid.
//! So 50 spectators who come at once share the rate instead of filling the
//! upload the matches need. Without a rate, nothing waits.

use std::{sync::Mutex, time::Duration};

use tokio::time::Instant;

/// A frame waits at most this long before it looks again: a new rate holds
/// within it.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(crate) struct Pacer {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Bytes a second; none: no limit.
    rate: Option<u64>,
    /// What may go now; below 0, the debt.
    tokens: f64,
    at: Option<Instant>,
}

impl Pacer {
    /// From now on, `kib` KiB a second; none: no limit.
    pub fn set_rate(&self, kib: Option<u32>) {
        let mut state = self.state.lock().unwrap();
        state.rate = kib.map(|kib| u64::from(kib) * 1024);
        state.tokens = state.tokens.min(state.rate.unwrap_or(0) as f64);
    }

    /// Waits until `bytes` may go, then takes them.
    pub async fn take(&self, bytes: usize) {
        loop {
            let wait = {
                let mut state = self.state.lock().unwrap();
                let Some(rate) = state.rate else {
                    return;
                };
                let now = Instant::now();
                let rate = rate as f64;
                if let Some(at) = state.at {
                    // One second's worth at most: a quiet time is no licence
                    // for a burst.
                    state.tokens =
                        (state.tokens + rate * now.duration_since(at).as_secs_f64()).min(rate);
                } else {
                    state.tokens = rate;
                }
                state.at = Some(now);
                if state.tokens >= 0.0 {
                    state.tokens -= bytes as f64;
                    return;
                }
                Duration::from_secs_f64(-state.tokens / rate)
            };
            tokio::time::sleep(wait.min(LOOK_AGAIN)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn frames_share_the_rate() {
        let pacer = Pacer::default();
        // No rate: nothing waits.
        let start = tokio::time::Instant::now();
        for _ in 0..100 {
            pacer.take(1 << 20).await;
        }
        assert_eq!(start.elapsed(), Duration::ZERO);

        // 64 KiB a second: a second's worth goes at once, the rest at the
        // rate (a frame may take the bucket into debt).
        pacer.set_rate(Some(64));
        let start = tokio::time::Instant::now();
        for _ in 0..4 {
            pacer.take(32 * 1024).await;
        }
        // 128 KiB: 64 at once (two frames), then 32 into debt, paid in half a
        // second, then 32 more into debt...
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(400) && elapsed <= Duration::from_millis(1100),
            "{elapsed:?}"
        );

        // A big frame waits its debt off once.
        let start = tokio::time::Instant::now();
        pacer.take(256 * 1024).await;
        pacer.take(1).await;
        assert!(
            start.elapsed() >= Duration::from_secs(3),
            "{:?}",
            start.elapsed()
        );

        // Lifted: at once again.
        pacer.set_rate(None);
        let start = tokio::time::Instant::now();
        pacer.take(1 << 20).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
    }
}
