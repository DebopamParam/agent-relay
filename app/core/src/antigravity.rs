//! Google Antigravity's consumer gateway settings and donor-side Cloud Code Assist adapter.

use crate::{
    config,
    donor::{Donor, Identity, Login},
    net,
};

use provider::antigravity::MODELS;
#[cfg(test)]
use provider::antigravity::{AntigravityQuota, AntigravityUsageReading};
use serde_json::Value;
#[cfg(test)]
use std::collections::HashSet;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

const RECHECK: Duration = Duration::from_secs(180);
const MAX_BACKOFF: Duration = Duration::from_secs(30 * 60);
const FALLBACK_CLI_VERSION: &str = "1.5.21";

/// Environment variable that tells Google Antigravity (`agy`) to read/write its OAuth token
/// in the profile folder's `antigravity-oauth-token` file instead of the OS keyring.
pub(crate) const FORCE_FILE_STORAGE_ENV: &str = "AGY_CLI_FORCE_FILE_TOKEN_STORAGE";

fn t3_platform_dir() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "darwin-arm64",
        ("macos", "x86_64") => "darwin-x64",
        ("linux", "aarch64") => "linux-arm64",
        ("linux", "x86_64") => "linux-x64",
        ("windows", "x86_64") => "win32-x64",
        ("windows", "aarch64") => "win32-arm64",
        _ => "",
    }
}

fn t3_bundled_cli_in(home: &std::path::Path, platform: &str) -> Option<PathBuf> {
    if platform.is_empty() {
        return None;
    }
    let root = home.join(".t3/tools/antigravity-acp").join(platform);
    let bin_name = if cfg!(windows) {
        "antigravity.exe"
    } else {
        "antigravity"
    };
    let active: Value = config::read_json(&root.join("active.json"))?;
    let release_id = active
        .get("releaseId")
        .and_then(Value::as_str)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                && !s.contains("..")
        })?;
    let path = root.join("versions").join(release_id).join(bin_name);
    path.is_file().then_some(path)
}

pub(crate) fn t3_bundled_cli() -> Option<PathBuf> {
    t3_bundled_cli_in(&config::home_dir(), t3_platform_dir())
}

/// Resolves the Antigravity CLI binary: uses an explicit path or `agy` on PATH first, then
/// falls back to T3 Code's bundled `antigravity-acp` binary so T3-Code-only installs work.
pub(crate) fn resolve_cli(configured: &std::path::Path) -> PathBuf {
    let resolved = crate::launch::resolve_fresh(configured);
    if resolved.is_file() {
        return resolved;
    }
    if configured == std::path::Path::new("agy") {
        if let Some(bundled) = t3_bundled_cli() {
            return bundled;
        }
    }
    resolved
}

fn parse_cli_version(output: &str) -> Option<String> {
    output.split_whitespace().find_map(|tok| {
        let trimmed = tok.trim_start_matches('v');
        let parts: Vec<&str> = trimmed.split('.').collect();
        (parts.len() == 3
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.len() <= 6 && p.bytes().all(|b| b.is_ascii_digit())))
        .then(|| trimmed.to_owned())
    })
}

fn detect_cli_version() -> String {
    let cli = resolve_cli(std::path::Path::new("agy"));
    let mut cmd = std::process::Command::new(cli);
    cmd.arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(crate::windows::NO_WINDOW);
    }
    cmd.output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| parse_cli_version(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_else(|| FALLBACK_CLI_VERSION.to_owned())
}

static USER_AGENT: LazyLock<String> =
    LazyLock::new(|| format!("antigravity/cli/{}", detect_cli_version()));

/// Versioned `User-Agent` matching Google's official Antigravity CLI (`antigravity/cli/<ver>`).
/// Cloud Code Assist gates the `Gemini Models` quota group on a versioned `antigravity/cli/<ver>`
/// client header; unversioned `antigravity/cli` only receives third-party buckets.
pub(crate) fn user_agent() -> String {
    USER_AGENT.clone()
}

#[derive(Default)]
struct Poll {
    next: Option<Instant>,
    delay: Option<Duration>,
    attempted_fingerprint: Option<String>,
    profile: Option<Profile>,
}

impl Poll {
    fn schedule_check(
        &self,
        current_fp: &str,
        now: Instant,
    ) -> (Option<Duration>, Option<Profile>) {
        let same_token = self
            .profile
            .as_ref()
            .is_some_and(|p| p.fingerprint == current_fp);
        let cached = same_token.then(|| self.profile.clone()).flatten();
        let already_attempted = self.attempted_fingerprint.as_deref() == Some(current_fp);
        let wait = if same_token || already_attempted {
            self.next.and_then(|n| n.checked_duration_since(now))
        } else {
            None
        };
        (wait, cached)
    }

    fn record_attempt(
        &mut self,
        current_fp: String,
        refreshed: Option<&Profile>,
        now: Instant,
    ) -> Duration {
        self.attempted_fingerprint = Some(current_fp);
        let next_delay = if refreshed.is_some() {
            self.delay = None;
            RECHECK
        } else {
            let d = self
                .delay
                .map_or(RECHECK, |prev| (prev * 2).min(MAX_BACKOFF));
            self.delay = Some(d);
            d
        };
        self.next = Some(now + next_delay);
        if let Some(profile) = refreshed {
            self.profile = Some(profile.clone());
        }
        next_delay
    }
}

static POLLS: LazyLock<Mutex<HashMap<PathBuf, Poll>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) const UNSET: &[&str] = &[
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GEMINI_BASE_URL",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_APPLICATION_CREDENTIALS",
];

pub(crate) fn gateway_env(local: &str, key: &str) -> Vec<(&'static str, String)> {
    vec![
        ("AGY_LLM_GATEWAY_URL", format!("{local}/antigravity")),
        ("AGY_LLM_GATEWAY_API_KEY", key.to_owned()),
        ("AGY_LLM_GATEWAY_MODELS", MODELS.to_owned()),
        ("AGY_LLM_GATEWAY_TIER_PRO", "gemini-4-neon-high".into()),
        ("AGY_LLM_GATEWAY_TIER_FLASH", "gemini-3-flash".into()),
        (
            "AGY_LLM_GATEWAY_TIER_FLASH_LITE",
            "gemini-3.5-flash-lite".into(),
        ),
    ]
}

use upstream::antigravity::Catalog;
pub(crate) use upstream::antigravity::{unwrap, RequestError, Stream};

#[derive(Clone)]
pub(crate) struct Profile {
    catalog: Catalog,
    account: Option<String>,
    fingerprint: String,
}
impl std::ops::Deref for Profile {
    type Target = Catalog;
    fn deref(&self) -> &Catalog {
        &self.catalog
    }
}

fn account_key(identity: &Identity) -> Option<String> {
    identity.email.as_deref().map(|e| e.to_ascii_lowercase())
}

impl Profile {
    /// True when `login` belongs to the same Google account (including after an hourly
    /// access-token rotation) so requests can continue without waiting for a quota poll.
    pub fn accepts(&self, login: &Login, project: Option<&str>, identity: &Identity) -> bool {
        if project.is_some_and(|p| p != self.project) || self.account != account_key(identity) {
            return false;
        }
        self.token_matches(login) || self.account.is_some()
    }

    pub fn token_matches(&self, login: &Login) -> bool {
        self.fingerprint == crate::donor::fingerprint(&login.headers)
    }
}

async fn refresh(
    target: &net::Target,
    login: Login,
    project: Option<String>,
    identity: Identity,
    cached: Option<Profile>,
) -> Option<Profile> {
    // The catalog is reused only for the same account; upstream also checks the project.
    let cached = cached
        .filter(|p| p.accepts(&login, None, &identity))
        .map(|p| p.catalog);
    let catalog =
        upstream::antigravity::catalog(target, &login.headers, project, config::now(), cached)
            .await
            .ok()?;
    let quota = &catalog.reading.quota;
    if quota.gemini().is_none() {
        let summary: Vec<String> = quota
            .groups
            .iter()
            .map(|g| {
                let ids: Vec<&str> = g.buckets.iter().map(|b| b.bucket_id.as_str()).collect();
                format!("{}[{}]", g.display_name, ids.join(","))
            })
            .collect();
        crate::say(&format!(
            "! Antigravity quota response omitted gemini-5h/gemini-weekly (groups: {})",
            if summary.is_empty() {
                "none".into()
            } else {
                summary.join("; ")
            }
        ));
    }
    Some(Profile {
        catalog,
        account: account_key(&identity),
        fingerprint: crate::donor::fingerprint(&login.headers),
    })
}

async fn sleep_or_wake(donor: &Donor, duration: Duration) {
    tokio::select! {
        _ = tokio::time::sleep(duration) => {}
        _ = donor.antigravity_wake.notified() => {}
    }
}

pub(crate) async fn watch(donor: Arc<Donor>) {
    let folder = donor
        .logins
        .antigravity_dir
        .canonicalize()
        .unwrap_or_else(|_| donor.logins.antigravity_dir.clone());
    loop {
        if !donor.shares_antigravity() {
            sleep_or_wake(&donor, Duration::from_secs(2)).await;
            continue;
        }
        if donor.is_duplicate(provider::Provider::Antigravity) {
            sleep_or_wake(&donor, Duration::from_secs(15)).await;
            continue;
        }
        let Ok((login, project, identity)) = donor.logins.antigravity() else {
            sleep_or_wake(&donor, Duration::from_secs(30)).await;
            continue;
        };
        let now = Instant::now();
        let current_fp = crate::donor::fingerprint(&login.headers);
        let (wait, cached) = {
            let mut polls = POLLS.lock().unwrap_or_else(|e| e.into_inner());
            let poll = polls.entry(folder.clone()).or_default();
            poll.schedule_check(&current_fp, now)
        };
        if let Some(profile) = &cached {
            if profile.accepts(&login, project.as_deref(), &identity)
                && donor.antigravity_usage().is_none()
            {
                donor.set_antigravity(profile.clone());
            }
        }
        if let Some(remaining) = wait {
            sleep_or_wake(&donor, remaining).await;
            continue;
        }
        let refreshed = tokio::time::timeout(
            Duration::from_secs(20),
            refresh(donor.antigravity_target(), login, project, identity, cached),
        )
        .await
        .ok()
        .flatten();
        let delay = {
            let mut polls = POLLS.lock().unwrap_or_else(|e| e.into_inner());
            let poll = polls.entry(folder.clone()).or_default();
            poll.record_attempt(current_fp, refreshed.as_ref(), Instant::now())
        };
        if let Some(profile) = refreshed {
            // Guard against an account switch while refresh() was in flight.
            let still_matches =
                donor
                    .logins
                    .antigravity()
                    .is_ok_and(|(cur_login, cur_project, cur_identity)| {
                        profile.accepts(&cur_login, cur_project.as_deref(), &cur_identity)
                    });
            if still_matches {
                donor.set_antigravity(profile);
            }
        }
        sleep_or_wake(&donor, delay).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity_with_email(email: Option<&str>) -> Identity {
        let mut identity = Identity::default();
        identity.email = email.map(str::to_owned);
        identity
    }

    fn profile(models: &[&str], email: Option<&str>, token: &str) -> Profile {
        let login = Login {
            headers: vec![("Authorization".into(), format!("Bearer {token}"))],
            secrets: vec![],
            expires: None,
        };
        let identity = identity_with_email(email);
        Profile {
            catalog: Catalog {
                project: "proj-1".into(),
                models_expire: Instant::now() + upstream::antigravity::CATALOG_TTL,
                models: models.iter().map(|s| (*s).to_owned()).collect(),
                reading: AntigravityUsageReading {
                    read_at: 1_800_000_000.0,
                    quota: AntigravityQuota::default(),
                },
            },
            account: account_key(&identity),
            fingerprint: crate::donor::fingerprint(&login.headers),
        }
    }

    #[test]
    fn bare_model_with_no_explicit_effort_honors_the_ceiling() {
        let p = profile(&["gemini-3-flash"], None, "fixture");
        let path = "/v1beta/models/gemini-3-flash:generateContent";
        let (_, raw) = p
            .request(path, br#"{"model":"gemini-3-flash"}"#, Some("medium"))
            .unwrap();
        let v: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(
            v["request"]["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "MEDIUM"
        );
        assert_eq!(
            p.request(
                path,
                br#"{"model":"gemini-3-flash","generationConfig":false}"#,
                Some("medium")
            ),
            Err(RequestError::Invalid)
        );
    }

    #[test]
    fn profile_request_maps_effort_tiers_and_separates_missing_models() {
        let p = profile(
            &[
                "gemini-4-neon-low",
                "gemini-4-neon-high",
                "gemini-3-flash",
                "gemini-3.5-flash-lite",
            ],
            Some("user@example.test"),
            "tok-1",
        );
        let path = "/v1beta/models/gemini-4-neon:streamGenerateContent?alt=sse";

        // Exact effort match.
        let (ep, raw) = p
            .request(
                path,
                br#"{"model":"gemini-4-neon","generationConfig":{"thinkingConfig":{"thinkingLevel":"LOW"}}}"#,
                None,
            )
            .unwrap();
        assert_eq!(ep, "/v1internal:streamGenerateContent?alt=sse");
        let v: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(v["model"], "gemini-4-neon-low");
        assert_eq!(v["project"], "proj-1");
        assert_eq!(v["requestType"], "agent");

        // Down-tiering under RELAY_MAX_EFFORT=medium (no -medium in catalog -> -low).
        let (_, raw) = p
            .request(
                path,
                br#"{"model":"gemini-4-neon","generationConfig":{"thinkingConfig":{"thinkingLevel":"MEDIUM"}}}"#,
                None,
            )
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&raw).unwrap()["model"],
            "gemini-4-neon-low"
        );

        assert_eq!(
            serde_json::from_slice::<Value>(&raw).unwrap()["request"]["generationConfig"]
                ["thinkingConfig"]["thinkingLevel"],
            "LOW"
        );

        // Above highest advertised effort (XHIGH -> -high) and below lowest (MINIMAL refused).
        let (_, raw) = p
            .request(
                path,
                br#"{"model":"gemini-4-neon","generationConfig":{"thinkingConfig":{"thinkingLevel":"XHIGH"}}}"#,
                None,
            )
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&raw).unwrap()["model"],
            "gemini-4-neon-high"
        );
        assert_eq!(p.request(path, br#"{"model":"gemini-4-neon","generationConfig":{"thinkingConfig":{"thinkingLevel":"MINIMAL"}}}"#, None), Err(RequestError::ModelUnavailable));

        // No thinkingLevel picks lowest advertised effort variant.
        let (_, raw) = p
            .request(path, br#"{"model":"gemini-4-neon"}"#, None)
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&raw).unwrap()["model"],
            "gemini-4-neon-low"
        );

        // Bare model + web_search.
        let (ep, raw) = p
            .request(
                "/v1beta/models/gemini-3.5-flash-lite:generateContent",
                br#"{"model":"gemini-3.5-flash-lite","tools":[{"googleSearch":{}}]}"#,
                None,
            )
            .unwrap();
        assert_eq!(ep, "/v1internal:generateContent");
        let v: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(v["model"], "gemini-3.5-flash-lite");
        assert_eq!(v["requestType"], "web_search");

        // Missing model returns ModelUnavailable (not donor fault).
        assert_eq!(
            p.request(
                "/v1beta/models/gemini-99-unknown:generateContent",
                br#"{"model":"gemini-99-unknown"}"#,
                None,
            ),
            Err(RequestError::ModelUnavailable)
        );
        // Mismatched body model returns Invalid.
        assert_eq!(
            p.request(path, br#"{"model":"gemini-3-flash"}"#, None),
            Err(RequestError::Invalid)
        );
    }

    #[test]
    fn profile_accepts_same_account_after_token_rotation_and_rejects_switch() {
        let p = profile(&["gemini-3-flash"], Some("Alice@Example.Test"), "tok-1");
        let rotated = Login {
            headers: vec![("Authorization".into(), "Bearer tok-2".into())],
            secrets: vec![],
            expires: None,
        };
        let same = identity_with_email(Some("alice@example.test"));
        let other = identity_with_email(Some("bob@example.test"));
        assert!(p.accepts(&rotated, None, &same));
        assert!(!p.token_matches(&rotated));
        assert!(!p.accepts(&rotated, None, &other));
    }

    #[test]
    fn stream_unwraps_split_crlf_chunks_and_flushes_eof_without_blank_line() {
        let mut s = Stream::default();
        assert!(s.feed(b"data: {\"response\":{\"ok\":").unwrap().is_empty());
        let out = s
            .feed(b"1}}\r\n\r\ndata: {\"response\":{\"ok\":2}}\r\n")
            .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].as_ref(), b"data: {\"ok\":1}\n\n");
        let last = s.finish().unwrap().expect("final event flushed on EOF");
        assert_eq!(last.as_ref(), b"data: {\"ok\":2}\n\n");
        assert!(unwrap(br#"{"not_response":1}"#).is_err());
        for error in [
            r#"{"error":{"message":"private"}}"#,
            r#"{"response":{"error":{"message":"private"}}}"#,
        ] {
            let events = s.feed(format!("data: {error}\n\n").as_bytes()).unwrap();
            assert!(!String::from_utf8_lossy(&events[0]).contains("private"));
            let mut scanner = provider::UsageScanner::new(provider::Provider::Antigravity);
            scanner.feed(&events[0]);
            assert!(scanner.failed());
        }

        let mut big = Stream::default();
        let huge = vec![b'x'; provider::UsageScanner::LIMIT + 1];
        assert!(big.feed(&huge).is_err());
    }

    #[tokio::test]
    async fn quota_poll_reuses_only_an_unexpired_catalog_for_the_same_project() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target =
            net::Target::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            for catalog in [true, false, false, true, false, true, false] {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let (method, body) = if catalog {
                    (
                        "fetchAvailableModels",
                        r#"{"models":{"gemini-4-neon-low":{}}}"#,
                    )
                } else {
                    (
                        "retrieveUserQuotaSummary",
                        r#"{"buckets":[{"bucketId":"gemini-5h","displayName":"5h","remainingFraction":0.5},{"bucketId":"gemini-weekly","displayName":"week","remainingFraction":0.8}]}"#,
                    )
                };
                assert_eq!(line, format!("POST /v1internal:{method} HTTP/1.1\r\n"));
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let poll = |project: &str, cached| {
            refresh(
                &target,
                Login {
                    headers: vec![("Authorization".into(), "Bearer fixture".into())],
                    secrets: vec![],
                    expires: None,
                },
                Some(project.to_owned()),
                Identity::default(),
                cached,
            )
        };
        let first = poll("a", None).await.unwrap();
        let mut second = poll("a", Some(first)).await.unwrap();
        second.catalog.models_expire = Instant::now();
        let third = poll("a", Some(second)).await.unwrap();
        assert_eq!(poll("b", Some(third)).await.unwrap().project, "b");
        server.await.unwrap();
    }

    #[test]
    fn failed_refresh_after_token_rotation_honors_backoff_on_wakeup() {
        let mut poll = Poll::default();
        let t0 = Instant::now();
        let p = profile(&["gemini-3-flash"], Some("alice@example.test"), "tok-1");
        let fp1 = p.fingerprint.clone();
        let fp2 = crate::donor::fingerprint(&[("Authorization".into(), "Bearer tok-2".into())]);

        // Initial poll succeeds with tok-1.
        assert_eq!(poll.schedule_check(&fp1, t0).0, None);
        poll.record_attempt(fp1.clone(), Some(&p), t0);
        assert!(poll
            .schedule_check(&fp1, t0 + Duration::from_secs(1))
            .0
            .is_some());

        // Token rotates to tok-2 -> immediate poll is allowed once.
        let t1 = t0 + Duration::from_secs(10);
        assert_eq!(poll.schedule_check(&fp2, t1).0, None);

        // Refresh fails for tok-2 -> backoff MUST be honored even if woken immediately!
        let delay = poll.record_attempt(fp2.clone(), None, t1);
        assert_eq!(delay, RECHECK);
        let (wait, cached) = poll.schedule_check(&fp2, t1 + Duration::from_secs(1));
        assert!(cached.is_none());
        assert!(wait.is_some_and(|w| w > Duration::from_secs(170)));
    }

    #[test]
    fn parse_cli_version_extracts_semver_and_rejects_junk() {
        assert_eq!(parse_cli_version("1.5.21\n").as_deref(), Some("1.5.21"));
        assert_eq!(
            parse_cli_version("Antigravity CLI v1.6.0 (abc123)").as_deref(),
            Some("1.6.0")
        );
        assert_eq!(parse_cli_version("antigravity 2.0").as_deref(), None);
        assert_eq!(parse_cli_version("no version here").as_deref(), None);
    }

    #[test]
    fn t3_bundled_cli_reads_active_release_and_rejects_traversal() {
        let dir = std::env::temp_dir().join(format!("relay-agy-t3-{}", protocol::token_hex(8)));
        let root = dir.join(".t3/tools/antigravity-acp/darwin-arm64");
        let bin_name = if cfg!(windows) {
            "antigravity.exe"
        } else {
            "antigravity"
        };
        let bin = root.join("versions/rel-1.5.21").join(bin_name);
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::write(&bin, b"#!/bin/sh\n").unwrap();
        std::fs::write(root.join("active.json"), r#"{"releaseId":"rel-1.5.21"}"#).unwrap();
        assert_eq!(t3_bundled_cli_in(&dir, "darwin-arm64"), Some(bin));

        // Path traversal in active.json must be rejected.
        std::fs::write(root.join("active.json"), r#"{"releaseId":"../../escape"}"#).unwrap();
        assert_eq!(t3_bundled_cli_in(&dir, "darwin-arm64"), None);
        assert_eq!(t3_bundled_cli_in(&dir, ""), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_agent_uses_versioned_cli_format() {
        let ua = user_agent();
        assert!(ua.starts_with("antigravity/cli/"), "unexpected UA: {ua}");
        let ver = ua.strip_prefix("antigravity/cli/").unwrap();
        assert_eq!(parse_cli_version(ver).as_deref(), Some(ver));
    }

    #[test]
    fn gateway_env_tiers_are_listed_in_models() {
        let env: HashMap<&str, String> = gateway_env("http://127.0.0.1:47821", "k")
            .into_iter()
            .collect();
        let models: HashSet<&str> = env["AGY_LLM_GATEWAY_MODELS"].split(',').collect();
        for tier in [
            "AGY_LLM_GATEWAY_TIER_PRO",
            "AGY_LLM_GATEWAY_TIER_FLASH",
            "AGY_LLM_GATEWAY_TIER_FLASH_LITE",
        ] {
            let val = env[tier].as_str();
            assert!(
                models.contains(val),
                "{tier}={val} must appear in AGY_LLM_GATEWAY_MODELS so agy acp does not emit a duplicate model or drop thought_level"
            );
        }
    }
}
