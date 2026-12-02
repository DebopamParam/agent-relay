//! Google Antigravity's consumer gateway settings and donor-side Cloud Code Assist adapter.

use crate::{
    config,
    donor::{Donor, Login},
    net,
};
use bytes::{Bytes, BytesMut};
use policy::spec::{antigravity_route, split_query};
use provider::antigravity::{AntigravityQuota, AntigravityUsageReading, MODELS};
use serde_json::{json, Value};
use std::{collections::HashSet, io, sync::Arc, time::Duration};

const RECHECK: Duration = Duration::from_secs(180);
const MAX_BACKOFF: Duration = Duration::from_secs(30 * 60);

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

#[derive(Clone)]
pub(crate) struct Profile {
    project: String,
    models: HashSet<String>,
    fingerprint: String,
    pub reading: AntigravityUsageReading,
}

impl Profile {
    pub fn accepts(&self, login: &Login) -> bool {
        self.fingerprint == crate::donor::fingerprint(&login.headers)
    }

    pub fn request(&self, path: &str, body: &[u8]) -> Option<(&'static str, Bytes)> {
        let (path, query) = split_query(path);
        let (base, streaming) = antigravity_route(path, query)?;
        let mut inner: Value = serde_json::from_slice(body).ok()?;
        let request = inner.as_object_mut()?;
        if request.remove("model").as_ref().and_then(Value::as_str) != Some(base) {
            return None;
        }
        let thinking = inner
            .pointer("/generationConfig/thinkingConfig/thinkingLevel")
            .and_then(Value::as_str);
        // Gateway-mode agy sends a bare model path and puts the effort in thinkingLevel.
        let variant = thinking.map(|level| format!("{base}-{}", level.to_ascii_lowercase()));
        let model = variant
            .as_deref()
            .filter(|m| self.models.contains(*m))
            .or_else(|| self.models.contains(base).then_some(base))
            .or_else(|| {
                // If no level was sent, choose the lowest advertised effort variant.
                thinking
                    .is_none()
                    .then(|| {
                        ["low", "medium", "high", "xhigh"]
                            .into_iter()
                            .map(|level| format!("{base}-{level}"))
                            .find_map(|model| self.models.get(&model).map(String::as_str))
                    })
                    .flatten()
            })?;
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
        Some((endpoint, Bytes::from(body.to_string())))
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

async fn refresh(donor: &Donor, login: Login, project: Option<String>) -> Option<Profile> {
    let target = donor.antigravity_target();
    let project = match project {
        Some(project) => project,
        None => json_call(target, &login, "/v1internal:loadCodeAssist", json!({
            "metadata": {"ideType": "ANTIGRAVITY", "platform": "PLATFORM_UNSPECIFIED", "pluginType": "GEMINI"}
        })).await?["cloudaicompanionProject"].as_str()?.to_owned(),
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
        fingerprint: crate::donor::fingerprint(&login.headers),
        reading: AntigravityUsageReading {
            read_at: config::now(),
            quota,
        },
    })
}

pub(crate) async fn watch(donor: Arc<Donor>) {
    let mut delay = RECHECK;
    loop {
        if !donor.shares_antigravity() {
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        }
        let Ok((login, project)) = donor.logins.antigravity() else {
            delay = RECHECK;
            tokio::time::sleep(Duration::from_secs(30)).await;
            continue;
        };
        if let Ok(Some(profile)) =
            tokio::time::timeout(Duration::from_secs(20), refresh(&donor, login, project)).await
        {
            donor.set_antigravity(profile);
            delay = RECHECK;
            tokio::time::sleep(delay).await;
        } else {
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(MAX_BACKOFF);
        }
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
