//! Google Antigravity's consumer gateway settings and donor-side Cloud Code Assist adapter.

use crate::{
    config,
    donor::{Donor, Identity, Login},
    net,
};
use bytes::{Bytes, BytesMut};
use policy::spec::{antigravity_route, split_query};
use provider::antigravity::{AntigravityQuota, AntigravityUsageReading, MODELS};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    io,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

const RECHECK: Duration = Duration::from_secs(180);
const CATALOG_TTL: Duration = Duration::from_secs(3 * 60 * 60);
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
    let resolved = crate::launch::resolve(configured);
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RequestError {
    Invalid,
    ModelUnavailable,
}

#[derive(Clone)]
pub(crate) struct Profile {
    project: String,
    models: HashSet<String>,
    catalog_expires: Instant,
    account: Option<String>,
    fingerprint: String,
    pub reading: AntigravityUsageReading,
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

    fn resolve_model(
        &self,
        base: &str,
        thinking: Option<&str>,
        ceiling: Option<&str>,
    ) -> Option<(String, Option<&'static str>)> {
        use policy::consts::EFFORTS;
        let rank = |level: &str| EFFORTS.iter().position(|e| e.eq_ignore_ascii_case(level));
        let max = match ceiling {
            Some(level) => rank(level)?,
            None => EFFORTS.len() - 1,
        };
        let variant = |&level: &&'static str| {
            let name = format!("{base}-{level}");
            self.models.contains(&name).then_some((name, Some(level)))
        };
        if let Some(level) = thinking {
            let requested = rank(level)?.min(max);
            // Prefer the nearest lower tier. A bare model takes the capped level directly.
            EFFORTS[..=requested]
                .iter()
                .rev()
                .find_map(variant)
                .or_else(|| {
                    self.models
                        .contains(base)
                        .then(|| (base.to_owned(), Some(EFFORTS[requested])))
                })
        } else if self.models.contains(base) {
            // Under a cap, don't leave a bare model's default effort up to the provider.
            Some((base.to_owned(), ceiling.map(|_| EFFORTS[max])))
        } else {
            EFFORTS[..=max].iter().find_map(variant)
        }
    }

    pub fn request(
        &self,
        path: &str,
        body: &[u8],
        ceiling: Option<&str>,
    ) -> Result<(&'static str, Bytes), RequestError> {
        let (path, query) = split_query(path);
        let (base, streaming) = antigravity_route(path, query).ok_or(RequestError::Invalid)?;
        let mut inner: Value = serde_json::from_slice(body).map_err(|_| RequestError::Invalid)?;
        let request = inner.as_object_mut().ok_or(RequestError::Invalid)?;
        if request.remove("model").as_ref().and_then(Value::as_str) != Some(base) {
            return Err(RequestError::Invalid);
        }
        let thinking = match inner.pointer("/generationConfig/thinkingConfig/thinkingLevel") {
            Some(Value::String(level)) => Some(level.as_str()),
            Some(_) => return Err(RequestError::Invalid),
            None => None,
        };
        // Gateway-mode agy sends a bare model path and puts the effort in thinkingLevel.
        let (model, level) = self
            .resolve_model(base, thinking, ceiling)
            .ok_or(RequestError::ModelUnavailable)?;
        if let Some(level) = level {
            let mut config = &mut inner;
            for key in ["generationConfig", "thinkingConfig"] {
                config = config
                    .as_object_mut()
                    .ok_or(RequestError::Invalid)?
                    .entry(key)
                    .or_insert_with(|| json!({}));
            }
            config
                .as_object_mut()
                .ok_or(RequestError::Invalid)?
                .insert("thinkingLevel".into(), json!(level.to_ascii_uppercase()));
        }
        let search = inner["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|t| t.get("googleSearch").is_some()));
        let endpoint = if streaming {
            "/v1internal:streamGenerateContent?alt=sse"
        } else {
            "/v1internal:generateContent"
        };
        let body = json!({
            "project": self.project,
            "model": model,
            "requestId": protocol::new_request_id(),
            "userAgent": "antigravity",
            "requestType": if search { "web_search" } else { "agent" },
            "request": inner,
        });
        Ok((endpoint, Bytes::from(body.to_string())))
    }
}

async fn json_call(target: &net::Target, login: &Login, path: &str, body: Value) -> Option<Value> {
    let mut reply = net::request(
        target,
        "POST",
        path,
        &login.headers,
        Bytes::from(body.to_string()),
    )
    .await
    .ok()?;
    if reply.status != 200 {
        return None;
    }
    let raw = reply.read_limited(512 * 1024 + 1).await.ok()?;
    if raw.len() > 512 * 1024 {
        return None;
    }
    serde_json::from_slice(&raw).ok()
}

async fn fetch_models(
    target: &net::Target,
    login: &Login,
    project: &str,
) -> Option<HashSet<String>> {
    let models = json_call(
        target,
        login,
        "/v1internal:fetchAvailableModels",
        json!({"project": &project}),
    )
    .await?["models"]
        .as_object()?
        .keys()
        .filter(|key| {
            key.starts_with("gemini-") && policy::spec::model_well_formed(key) && !key.contains(':')
        })
        .cloned()
        .collect::<HashSet<_>>();
    (!models.is_empty()).then_some(models)
}

async fn refresh(
    target: &net::Target,
    login: Login,
    project: Option<String>,
    identity: Identity,
    cached: Option<Profile>,
) -> Option<Profile> {
    let project = match project {
        Some(project) => project,
        None => json_call(target, &login, "/v1internal:loadCodeAssist", json!({
            "metadata": {"ideType": "ANTIGRAVITY", "platform": "PLATFORM_UNSPECIFIED", "pluginType": "GEMINI"}
        }))
        .await?["cloudaicompanionProject"]
            .as_str()
            .filter(|s| !s.is_empty())?
            .to_owned(),
    };
    // Refresh usage every poll. Reuse only an unexpired catalog for this login and project.
    let (models, catalog_expires) = match cached.filter(|p| {
        p.accepts(&login, Some(&project), &identity) && Instant::now() < p.catalog_expires
    }) {
        Some(p) => (p.models, p.catalog_expires),
        None => (
            fetch_models(target, &login, &project).await?,
            Instant::now() + CATALOG_TTL,
        ),
    };
    // Consumer Google logins reject X-Goog-User-Project. The project only goes in the body.
    let data = json_call(
        target,
        &login,
        "/v1internal:retrieveUserQuotaSummary",
        json!({"project": &project}),
    )
    .await?;
    let quota: AntigravityQuota = serde_json::from_value(data).ok()?;
    if !quota.valid() {
        return None;
    }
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
        project,
        models,
        catalog_expires,
        account: account_key(&identity),
        fingerprint: crate::donor::fingerprint(&login.headers),
        reading: AntigravityUsageReading {
            read_at: config::now(),
            quota,
        },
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

/// Extract the Gemini response, preserving tool calls, thought signatures and grounding.
pub(crate) fn unwrap(body: &[u8]) -> io::Result<Vec<u8>> {
    let mut value: Value = serde_json::from_slice(body).map_err(io::Error::other)?;
    // Error envelopes can include the donor's project and account. Expose only a fixed
    // marker so the scanner can distinguish a provider error from a truncated stream.
    if value.get("error").is_some_and(Value::is_object)
        || value
            .pointer("/response/error")
            .is_some_and(Value::is_object)
    {
        return Ok(
            br#"{"error":{"status":"UNAVAILABLE","message":"Antigravity provider error"}}"#
                .to_vec(),
        );
    }
    let inner = value
        .as_object_mut()
        .and_then(|obj| obj.remove("response"))
        .filter(Value::is_object)
        .ok_or_else(|| io::Error::other("Antigravity response envelope is missing"))?;
    serde_json::to_vec(&inner).map_err(io::Error::other)
}

#[derive(Default)]
pub(crate) struct Stream {
    pending: BytesMut,
    event: Vec<u8>,
}

impl Stream {
    /// Consume one transport chunk, keeping only an incomplete SSE event.
    pub fn feed(&mut self, data: &[u8]) -> io::Result<Vec<Bytes>> {
        self.pending.extend_from_slice(data);
        let mut out = Vec::new();
        while let Some(end) = self.pending.iter().position(|&b| b == b'\n') {
            let line = self.pending.split_to(end + 1);
            let line = line[..end].strip_suffix(b"\r").unwrap_or(&line[..end]);
            if let Some(data) = line.strip_prefix(b"data:") {
                self.event.extend_from_slice(data);
                self.event.push(b'\n');
            } else if line.is_empty() && !self.event.is_empty() {
                let json = unwrap(&self.event)?;
                self.event.clear();
                let mut event = Vec::with_capacity(json.len() + 8);
                event.extend_from_slice(b"data: ");
                event.extend_from_slice(&json);
                event.extend_from_slice(b"\n\n");
                out.push(event.into());
            }
            if self.event.len() > provider::UsageScanner::LIMIT {
                return Err(io::Error::other("Antigravity event is too large"));
            }
        }
        if self.pending.len() > provider::UsageScanner::LIMIT {
            return Err(io::Error::other("Antigravity event is too large"));
        }
        Ok(out)
    }

    /// Flush any final SSE event when upstream closes without a trailing blank line.
    pub fn finish(&mut self) -> io::Result<Option<Bytes>> {
        if !self.pending.is_empty() {
            let line = self.pending.strip_suffix(b"\r").unwrap_or(&self.pending);
            if let Some(data) = line.strip_prefix(b"data:") {
                self.event.extend_from_slice(data);
                self.event.push(b'\n');
            }
            self.pending.clear();
        }
        if self.event.is_empty() {
            return Ok(None);
        }
        let json = unwrap(&self.event)?;
        self.event.clear();
        let mut event = Vec::with_capacity(json.len() + 8);
        event.extend_from_slice(b"data: ");
        event.extend_from_slice(&json);
        event.extend_from_slice(b"\n\n");
        Ok(Some(event.into()))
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
            project: "proj-1".into(),
            catalog_expires: Instant::now() + CATALOG_TTL,
            models: models.iter().map(|s| (*s).to_owned()).collect(),
            account: account_key(&identity),
            fingerprint: crate::donor::fingerprint(&login.headers),
            reading: AntigravityUsageReading {
                read_at: 1_800_000_000.0,
                quota: AntigravityQuota::default(),
            },
        }
    }

    #[test]
    fn high_only_catalog_refuses_medium() {
        let p = profile(&["gemini-4-neon-high"], None, "fixture");
        assert_eq!(p.resolve_model("gemini-4-neon", Some("MEDIUM"), None), None);
        assert_eq!(p.resolve_model("gemini-4-neon", None, Some("medium")), None);
        assert_eq!(
            p.resolve_model("gemini-4-neon", Some("HIGH"), Some("medium")),
            None
        );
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
        second.catalog_expires = Instant::now();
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
