//! The dashboard's event stream (`/api/events`) and the state pusher.
//!
//! Behind Cloudflare a response that sends nothing for 100 s is cut, so the stream sends a
//! `: ping` comment every 15 s, events or not. (server.py sends one only after 15 s without
//! an event; the state pushes every 5 s mean it rarely does.)

use crate::http::{admin_session, Req};
use crate::relay::{BusMessage, Relay};
use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::{self, error::RecvError};

/// Longest silence on the event stream.
pub const PING_SECONDS: u64 = 15;

struct Feed {
    relay: Arc<Relay>,
    rx: broadcast::Receiver<BusMessage>,
    sid: String,
    hello: Option<String>,
    ping: tokio::time::Interval,
}

impl Feed {
    async fn next(&mut self) -> Option<String> {
        if let Some(hello) = self.hello.take() {
            return Some(hello);
        }
        // Logged out or expired: the stream ends with the login.
        if !self.relay.lock().admin.valid(&self.sid, crate::now()) {
            return None;
        }
        loop {
            tokio::select! {
                _ = self.ping.tick() => return Some(": ping\n\n".into()),
                got = self.rx.recv() => match got {
                    Ok((kind, data)) => return Some(format!("event: {kind}\ndata: {data}\n\n")),
                    // A slow reader misses events, as server.py's full queue drops them.
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return None,
                },
            }
        }
    }
}

/// `GET /api/events`: a hello with the snapshot, then every event, chunked.
pub fn stream(relay: Arc<Relay>, req: &Req) -> Response {
    // Subscribe before the snapshot, so nothing between the two is lost.
    let rx = relay.bus.subscribe();
    let hello = format!("event: hello\ndata: {}\n\n", relay.snapshot());
    let feed = Feed {
        relay,
        rx,
        sid: admin_session(req),
        hello: Some(hello),
        ping: {
            let every = Duration::from_secs(PING_SECONDS);
            let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
            ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ping
        },
    };
    let body = futures_util::stream::unfold(feed, |mut feed| async move {
        let text = feed.next().await?;
        Some((Ok::<Bytes, std::io::Error>(Bytes::from(text)), feed))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-accel-buffering", "no")
        .header(header::CONNECTION, "close")
        .body(Body::from_stream(body))
        .expect("valid response")
}

/// Pushes a snapshot after changes, and every 5 s so offline donors show up.
pub async fn state_pusher(relay: Arc<Relay>) {
    loop {
        let _ = tokio::time::timeout(Duration::from_secs(5), relay.dirty.notified()).await;
        if relay.bus.receiver_count() > 0 {
            let snapshot = relay.snapshot();
            relay.publish("state", &snapshot);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}
