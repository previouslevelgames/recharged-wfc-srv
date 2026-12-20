//! A post in a Discord channel when someone starts waiting in the RANKED queue
//! and nobody else waits (`RANKED_QUEUE_WEBHOOK`, docs/profiles.md, "RANKED
//! queue"). It never says who.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use reqwest::Url;
use serde_json::json;
use tracing::{info, warn};

/// At most one post in this time: a player who joins and leaves again and
/// again posts once.
pub const POST_EVERY: Duration = Duration::from_secs(15 * 60);

/// What the channel reads.
pub const TEXT: &str = "Someone is waiting for a RANKED match. Open Recharged and take it!";

/// The channel's webhook and when the last post went there.
pub struct QueuePosts {
    webhook: Option<Url>,
    last: Mutex<Option<Instant>>,
}

impl QueuePosts {
    pub fn new(webhook: Option<Url>) -> Self {
        Self {
            webhook,
            last: Mutex::new(None),
        }
    }

    /// Someone waits alone: posts unless a post went out within
    /// [`POST_EVERY`]. The post goes out in the background; a failure is
    /// logged.
    pub fn someone_waits(&self, http: &reqwest::Client) {
        let Some(webhook) = &self.webhook else {
            return;
        };
        if !self.due(Instant::now()) {
            return;
        }
        let http = http.clone();
        let webhook = webhook.clone();
        tokio::spawn(async move {
            post(&http, webhook).await;
        });
    }

    /// Whether a post is due at `now`; if so, it counts as sent.
    fn due(&self, now: Instant) -> bool {
        let mut last = self.last.lock().unwrap();
        if last.is_some_and(|last| now.duration_since(last) < POST_EVERY) {
            return false;
        }
        *last = Some(now);
        true
    }
}

async fn post(http: &reqwest::Client, webhook: Url) {
    // No mention pings anybody, whatever the text says.
    let body = json!({ "content": TEXT, "allowed_mentions": { "parse": [] } });
    match http.post(webhook).json(&body).send().await {
        Ok(response) if response.status().is_success() => {
            info!(target: "ranked_queue", "posted that someone waits");
        }
        Ok(response) => {
            warn!(target: "ranked_queue", status = %response.status(), "the post that someone waits failed");
        }
        Err(error) => {
            // Without the address: it holds the webhook's token.
            warn!(target: "ranked_queue", error = %error.without_url(), "the post that someone waits failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{Json, Router, extract::State, routing::post};
    use serde_json::Value;
    use tokio::sync::mpsc;

    use super::*;

    #[test]
    fn posts_once_in_fifteen_minutes() {
        let posts = QueuePosts::new(None);
        let start = Instant::now();
        assert!(posts.due(start));
        assert!(!posts.due(start + Duration::from_secs(60)));
        assert!(!posts.due(start + POST_EVERY - Duration::from_secs(1)));
        assert!(posts.due(start + POST_EVERY));
        assert!(!posts.due(start + POST_EVERY + Duration::from_secs(1)));
    }

    #[tokio::test]
    async fn posts_the_text_without_mentions() {
        let (sent, mut received) = mpsc::unbounded_channel::<Value>();
        let app = Router::new()
            .route(
                "/api/webhooks/1/secret",
                post(
                    |State(sent): State<Arc<mpsc::UnboundedSender<Value>>>,
                     Json(body): Json<Value>| async move {
                        sent.send(body).unwrap();
                        axum::http::StatusCode::NO_CONTENT
                    },
                ),
            )
            .with_state(Arc::new(sent));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let webhook = Url::parse(&format!("http://{address}/api/webhooks/1/secret")).unwrap();
        let posts = QueuePosts::new(Some(webhook));
        let http = reqwest::Client::new();

        posts.someone_waits(&http);
        let body = tokio::time::timeout(Duration::from_secs(5), received.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(body["content"], TEXT);
        assert_eq!(body["allowed_mentions"]["parse"], json!([]));
        // The next one waits for fifteen minutes.
        posts.someone_waits(&http);
        assert!(
            tokio::time::timeout(Duration::from_millis(300), received.recv())
                .await
                .is_err()
        );
    }
}
