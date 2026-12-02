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
const MAX_BACKOFF: Duration = Duration::from_secs(30 * 60);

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
        ("AGY_LLM_GATEWAY_TIER_PRO", "gemini-4-neon".into()),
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
        if self.fingerprint == crate::donor::fingerprint(&login.headers) {
            return true;
        }
        let Some(expected) = self.account.as_deref() else {
            return false;
        };
        let same_email = account_key(identity).as_deref() == Some(expected);
        let same_project = project.is_none_or(|p| p == self.project);
        same_email && same_project
    }

    pub fn token_matches(&self, login: &Login) -> bool {
        self.fingerprint == crate::donor::fingerprint(&login.headers)
    }

    fn resolve_model(&self, base: &str, thinking: Option<&str>) -> Option<String> {
        if let Some(level) = thinking {
            let lower = level.to_ascii_lowercase();
            let exact = format!("{base}-{lower}");
            if self.models.contains(&exact) {
                return Some(exact);
            }
            // If this model uses effort-suffixed catalog IDs (e.g. `-low` / `-high` without
            // `-medium`), pick the highest advertised tier at or below the requested effort,
            // or the lowest advertised tier when all advertised tiers are above it.
            if let Some(rank) = policy::consts::EFFORTS.iter().position(|&e| e == lower) {
                let advertised: Vec<(usize, String)> = policy::consts::EFFORTS
                    .iter()
                    .enumerate()
                    .filter_map(|(i, effort)| {
                        let name = format!("{base}-{effort}");
                        self.models.contains(&name).then_some((i, name))
                    })
                    .collect();
                if !advertised.is_empty() {
                    return advertised
                        .iter()
                        .rev()
                        .find(|(i, _)| *i <= rank)
                        .or_else(|| advertised.first())
                        .map(|(_, name)| name.clone());
                }
            }
            return self.models.contains(base).then(|| base.to_owned());
        }
        if self.models.contains(base) {
            return Some(base.to_owned());
        }
        // If no level was sent, choose the lowest advertised effort variant.
        ["low", "medium", "high", "xhigh", "minimal", "max"]
            .into_iter()
            .map(|level| format!("{base}-{level}"))
            .find(|model| self.models.contains(model))
    }

    pub fn request(&self, path: &str, body: &[u8]) -> Result<(&'static str, Bytes), RequestError> {
        let (path, query) = split_query(path);
        let (base, streaming) = antigravity_route(path, query).ok_or(RequestError::Invalid)?;
        let mut inner: Value = serde_json::from_slice(body).map_err(|_| RequestError::Invalid)?;
        let request = inner.as_object_mut().ok_or(RequestError::Invalid)?;
        if request.remove("model").as_ref().and_then(Value::as_str) != Some(base) {
            return Err(RequestError::Invalid);
        }
        let thinking = inner
            .pointer("/generationConfig/thinkingConfig/thinkingLevel")
            .and_then(Value::as_str);
        // Gateway-mode agy sends a bare model path and puts the effort in thinkingLevel.
        let model = self
            .resolve_model(base, thinking)
            .ok_or(RequestError::ModelUnavailable)?;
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

async fn refresh(
    donor: &Donor,
    login: Login,
    project: Option<String>,
    identity: Identity,
) -> Option<Profile> {
    let target = donor.antigravity_target();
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
    let models = json_call(
        target,
        &login,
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
    if models.is_empty() {
        return None;
    }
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
    Some(Profile {
        project,
        models,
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
        if let Some(profile) = cached {
            if donor.antigravity_usage().is_none() {
                donor.set_antigravity(profile);
            }
        }
        if let Some(remaining) = wait {
            sleep_or_wake(&donor, remaining).await;
            continue;
        }
        let refreshed = tokio::time::timeout(
            Duration::from_secs(20),
            refresh(&donor, login, project, identity),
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
            )
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&raw).unwrap()["model"],
            "gemini-4-neon-low"
        );

        // Above highest advertised effort (XHIGH -> -high) and below lowest (MINIMAL -> -low).
        let (_, raw) = p
            .request(
                path,
                br#"{"model":"gemini-4-neon","generationConfig":{"thinkingConfig":{"thinkingLevel":"XHIGH"}}}"#,
            )
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&raw).unwrap()["model"],
            "gemini-4-neon-high"
        );
        let (_, raw) = p
            .request(
                path,
                br#"{"model":"gemini-4-neon","generationConfig":{"thinkingConfig":{"thinkingLevel":"MINIMAL"}}}"#,
            )
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&raw).unwrap()["model"],
            "gemini-4-neon-low"
        );

        // No thinkingLevel picks lowest advertised effort variant.
        let (_, raw) = p.request(path, br#"{"model":"gemini-4-neon"}"#).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&raw).unwrap()["model"],
            "gemini-4-neon-low"
        );

        // Bare model + web_search.
        let (ep, raw) = p
            .request(
                "/v1beta/models/gemini-3.5-flash-lite:generateContent",
                br#"{"model":"gemini-3.5-flash-lite","tools":[{"googleSearch":{}}]}"#,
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
            ),
            Err(RequestError::ModelUnavailable)
        );
        // Mismatched body model returns Invalid.
        assert_eq!(
            p.request(path, br#"{"model":"gemini-3-flash"}"#),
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

        let mut big = Stream::default();
        let huge = vec![b'x'; provider::UsageScanner::LIMIT + 1];
        assert!(big.feed(&huge).is_err());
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
}
