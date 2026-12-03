//! Passive Codex quota reads. The login and the response body stay on the sharing device.

use crate::donor::{fingerprint, Donor, Login};
use crate::{config, net};
use bytes::Bytes;
use provider::{CodexUsageReading, Provider, Quota, CODEX_USAGE_INTERVAL};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::time::Instant;

const URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const MAX_BACKOFF: Duration = Duration::from_secs(30 * 60);
const INTERVAL: Duration = Duration::from_secs(CODEX_USAGE_INTERVAL);
const LOGIN_CHECK: Duration = Duration::from_secs(30);

// Settings changes rebuild the sharing session. Retain the polling interval and the
// last sample per login folder for the life of the process.
static POLLS: LazyLock<Mutex<HashMap<PathBuf, Poll>>> = LazyLock::new(Mutex::default);

pub(crate) fn target() -> Result<Option<net::Target>, String> {
    match std::env::var("AGENT_RELAY_CODEX_USAGE_UPSTREAM") {
        Ok(url) => net::Target::parse(&url)
            .ok()
            .filter(|target| matches!(target.host.as_str(), "127.0.0.1" | "::1"))
            .map(Some)
            .ok_or_else(|| "The Codex usage test endpoint must be a loopback URL.".into()),
        // A stand-in for model calls must not send its test login to ChatGPT.
        Err(_) if std::env::var_os("AGENT_RELAY_CODEX_UPSTREAM").is_some() => Ok(None),
        Err(_) => net::Target::parse(URL).map(Some),
    }
}

#[derive(Deserialize)]
struct Usage {
    rate_limit: Limits,
}

#[derive(Deserialize)]
struct Limits {
    limit_reached: bool,
    primary_window: Option<UsageWindow>,
    secondary_window: Option<UsageWindow>,
}

#[derive(Deserialize)]
struct UsageWindow {
    used_percent: f64,
    limit_window_seconds: u32,
    reset_at: f64,
}

fn parse(body: &[u8], read_at: f64) -> Option<CodexUsageReading> {
    let limits = serde_json::from_slice::<Usage>(body).ok()?.rate_limit;
    let mut quota = Quota::default();
    for window in [limits.primary_window, limits.secondary_window]
        .into_iter()
        .flatten()
    {
        match window.limit_window_seconds {
            18_000 => {
                quota.primary_pct = Some(window.used_percent);
                quota.primary_reset_at = Some(window.reset_at);
            }
            604_800 => {
                quota.secondary_pct = Some(window.used_percent);
                quota.secondary_reset_at = Some(window.reset_at);
            }
            _ => {}
        }
    }
    let reading = CodexUsageReading {
        read_at,
        quota,
        limit_reached: limits.limit_reached,
    };
    reading.valid().then_some(reading)
}

async fn read(donor: &Donor, target: &net::Target, login: Login) -> Option<CodexUsageReading> {
    let read_at = config::now();
    let mut headers = login.headers;
    headers.push(("User-Agent".into(), "codex_cli_rs".into()));
    let path = if target.path.is_empty() { "/" } else { "" };
    let mut response = net::request(target, "GET", path, &headers, Bytes::new())
        .await
        .ok()?;
    if response.status != 200 {
        return None;
    }
    let body = response.read_limited(128 * 1024 + 1).await.ok()?;
    if body.len() > 128 * 1024 {
        return None;
    }
    // Discard a reply if this folder changed accounts during the request. A token rotation
    // also discards one sample, and the next scheduled request uses the new token.
    if donor.logins.read(Provider::Codex).ok()?.headers != headers[..headers.len() - 1] {
        return None;
    }
    parse(&body, read_at)
}

#[derive(Default)]
struct Backoff {
    failures: u32,
}

impl Backoff {
    fn next(&mut self, ok: bool) -> Duration {
        if ok {
            self.failures = 0;
            return INTERVAL;
        }
        let delay = (INTERVAL * (1 << self.failures)).min(MAX_BACKOFF);
        self.failures = (self.failures + 1).min(4);
        delay
    }
}

#[derive(Default)]
struct Poll {
    next: Option<Instant>,
    backoff: Backoff,
    reading: Option<(String, CodexUsageReading)>,
}

impl Poll {
    fn claim(&mut self, now: Instant) -> Result<(), Instant> {
        if let Some(next) = self.next.filter(|&next| now < next) {
            return Err(next);
        }
        self.next = Some(now + INTERVAL);
        Ok(())
    }
}

pub(crate) async fn watch(donor: Arc<Donor>, target: net::Target) {
    let folder = donor
        .logins
        .codex_home
        .canonicalize()
        .unwrap_or_else(|_| donor.logins.codex_home.clone());
    loop {
        if donor.is_duplicate(Provider::Codex) {
            tokio::time::sleep(LOGIN_CHECK).await;
            continue;
        }
        let Ok(login) = donor.logins.read(Provider::Codex) else {
            tokio::time::sleep(LOGIN_CHECK).await;
            continue;
        };
        // Keep logins fresh renews in place. Check again after the renewal loop has run.
        if login.expires.is_some_and(|at| at <= config::now()) {
            tokio::time::sleep(LOGIN_CHECK).await;
            continue;
        }
        let mark = fingerprint(&login.headers);
        let began = Instant::now();
        let (claim, cached) = {
            let mut polls = POLLS.lock().unwrap_or_else(|e| e.into_inner());
            let poll = polls.entry(folder.clone()).or_default();
            let cached = poll
                .reading
                .as_ref()
                .filter(|(previous, _)| previous == &mark)
                .map(|(_, reading)| *reading);
            (poll.claim(began), cached)
        };
        if let Some(reading) = cached.filter(|r| donor.codex_usage() != Some(*r)) {
            donor.set_codex_usage(reading);
        }
        if let Err(next) = claim {
            tokio::time::sleep_until(next).await;
            continue;
        }
        let reading = tokio::time::timeout(Duration::from_secs(15), read(&donor, &target, login))
            .await
            .ok()
            .flatten();
        let next = {
            let mut polls = POLLS.lock().unwrap_or_else(|e| e.into_inner());
            let poll = polls.entry(folder.clone()).or_default();
            let next = began + poll.backoff.next(reading.is_some());
            poll.next = Some(next);
            if let Some(reading) = reading {
                poll.reading = Some((mark, reading));
            }
            next
        };
        if let Some(reading) = reading {
            donor.set_codex_usage(reading);
        }
        tokio::time::sleep_until(next).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::donor::{Logins, Settings};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[test]
    fn reads_the_window_by_duration_and_keeps_the_reported_percent() {
        let reading = parse(
            br#"{"rate_limit":{"limit_reached":false,"primary_window":{"used_percent":28.25,
                "limit_window_seconds":604800,"reset_at":1800000123},"secondary_window":null}}"#,
            1800000000.0,
        )
        .unwrap();
        assert_eq!(reading.quota.secondary_pct, Some(28.25));
        assert_eq!(reading.quota.primary_pct, None);
        assert!(parse(br#"{"rate_limit":{"limit_reached":false}}"#, 1.0).is_none());
    }

    #[test]
    fn failures_back_off_and_a_success_restores_the_normal_interval() {
        let mut backoff = Backoff::default();
        for seconds in [180, 360, 720, 1440, 1800, 1800] {
            assert_eq!(backoff.next(false), Duration::from_secs(seconds));
        }
        assert_eq!(backoff.next(true), INTERVAL);
        assert_eq!(backoff.next(false), INTERVAL);
    }

    #[test]
    fn a_second_sharing_session_cannot_poll_the_same_folder_early() {
        let mut poll = Poll::default();
        let now = Instant::now();
        assert_eq!(poll.claim(now), Ok(()));
        assert_eq!(poll.claim(now + LOGIN_CHECK), Err(now + INTERVAL));
        assert_eq!(poll.claim(now + INTERVAL), Ok(()));
    }

    #[tokio::test]
    async fn an_http_error_produces_no_sample_and_sets_the_retry_delay() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("auth.json"),
            r#"{"tokens":{"access_token":"fixture","account_id":"fixture"}}"#,
        )
        .unwrap();
        let donor = Donor::new(
            config::Paths {
                home: dir.path().join("relay"),
            },
            "http://127.0.0.1:1".into(),
            Logins {
                antigravity_dir: Default::default(),
                codex_home: dir.path().into(),
                claude_dir: dir.path().into(),
                claude_json: dir.path().join(".claude.json"),
                items: None,
            },
            Settings {
                slots: 1,
                stop_at: 100.0,
            },
        )
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = net::Target::parse(&format!(
            "http://{}/wham/usage",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                socket.read_line(&mut line).await.unwrap();
                assert_eq!(line, "GET /wham/usage HTTP/1.1\r\n");
                loop {
                    line.clear();
                    if socket.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                socket
                    .get_mut()
                    .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
                    .await
                    .unwrap();
            }
        });
        let mut backoff = Backoff::default();
        for seconds in [180, 360] {
            let login = donor.logins.read(Provider::Codex).unwrap();
            let sample = tokio::time::timeout(Duration::from_secs(2), read(&donor, &target, login))
                .await
                .unwrap();
            assert!(sample.is_none());
            assert_eq!(backoff.next(sample.is_some()), Duration::from_secs(seconds));
        }
        server.await.unwrap();
    }
}
