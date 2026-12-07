//! The database's answers that all the spectators of a stream share
//! (docs/reports.md, "Streams"): whether a match is still played, a set and
//! its matches, what Recharged shows over the game. Each is asked again at
//! most every so often, whatever the number of spectators: the database has
//! a few connections, which the games' reports need too. While one
//! spectator asks, the others wait for its answer instead of asking too. An
//! answer that failed is not kept.

use std::{
    collections::HashMap,
    future::Future,
    hash::Hash,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Answers not asked for this long go, as new ones come.
const FORGET_AFTER: Duration = Duration::from_secs(60);

type Slot<V> = Arc<tokio::sync::Mutex<Option<(Instant, V)>>>;

pub(crate) struct Shared<K, V> {
    fresh: Duration,
    slots: Mutex<HashMap<K, Slot<V>>>,
}

impl<K: Copy + Eq + Hash, V: Clone> Shared<K, V> {
    /// Answers that hold for `fresh`.
    pub fn new(fresh: Duration) -> Self {
        Self {
            fresh,
            slots: Mutex::default(),
        }
    }

    /// The answer for `key`: the last one while it is fresh, else `ask`'s.
    pub async fn get<E, F>(&self, key: K, ask: impl FnOnce() -> F) -> Result<V, E>
    where
        F: Future<Output = Result<V, E>>,
    {
        let slot = {
            let mut slots = self.slots.lock().unwrap();
            if !slots.contains_key(&key) {
                // Only as a new one comes: the old ones are few.
                slots.retain(|_, slot| {
                    slot.try_lock().map_or(true, |held| {
                        held.as_ref()
                            .is_some_and(|(at, _)| at.elapsed() < FORGET_AFTER)
                    })
                });
            }
            slots.entry(key).or_default().clone()
        };
        let mut held = slot.lock().await;
        if let Some((at, value)) = held.as_ref()
            && at.elapsed() < self.fresh
        {
            return Ok(value.clone());
        }
        let value = ask().await?;
        *held = Some((Instant::now(), value.clone()));
        Ok(value)
    }

    /// Forgets every answer: a test that changed the database asks again.
    #[cfg(test)]
    pub fn forget(&self) {
        self.slots.lock().unwrap().clear();
    }

    /// Whether `key` has an answer now, fresh or not: for tests.
    #[cfg(test)]
    pub fn has(&self, key: K) -> bool {
        self.slots
            .lock()
            .unwrap()
            .get(&key)
            .and_then(|slot| slot.try_lock().ok().map(|held| held.is_some()))
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    #[tokio::test]
    async fn many_ask_once() {
        let shared = Arc::new(Shared::<i64, u32>::new(Duration::from_secs(60)));
        let asked = Arc::new(AtomicU32::new(0));
        let ask = |asked: Arc<AtomicU32>| async move {
            // Slow, so that the others come while it asks.
            tokio::time::sleep(Duration::from_millis(50)).await;
            Ok::<_, ()>(asked.fetch_add(1, Ordering::SeqCst) + 1)
        };
        let answers = futures_util::future::join_all((0..20).map(|_| {
            let (shared, asked) = (shared.clone(), asked.clone());
            async move { shared.get(1, || ask(asked)).await.unwrap() }
        }))
        .await;
        assert!(answers.iter().all(|&answer| answer == 1));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        // Another key asks for itself.
        assert_eq!(shared.get(2, || ask(asked.clone())).await, Ok(2));
    }

    #[tokio::test]
    async fn a_failure_is_not_kept_and_a_stale_answer_is_asked_again() {
        let shared = Shared::<i64, u32>::new(Duration::from_millis(30));
        assert_eq!(
            shared.get(1, || async { Err::<u32, _>("down") }).await,
            Err("down")
        );
        assert!(!shared.has(1));
        assert_eq!(shared.get(1, || async { Ok::<_, ()>(5) }).await, Ok(5));
        assert_eq!(shared.get(1, || async { Ok::<_, ()>(6) }).await, Ok(5));
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(shared.get(1, || async { Ok::<_, ()>(7) }).await, Ok(7));
    }
}
