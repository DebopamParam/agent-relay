use crate::net;
use bytes::{Bytes, BytesMut};
use policy::spec::{antigravity_route, split_query};
use provider::antigravity::{AntigravityQuota, AntigravityUsageReading};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    io,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestError {
    Invalid,
    ModelUnavailable,
}

#[derive(Clone)]
pub struct Catalog {
    pub project: String,
    pub models: HashSet<String>,
    /// When `models` must be fetched again. Usage is read on every poll.
    pub models_expire: Instant,
    pub reading: AntigravityUsageReading,
}

/// How long a model catalog is reused for the same login and project.
pub const CATALOG_TTL: Duration = Duration::from_secs(3 * 60 * 60);

impl Catalog {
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

    /// Wrap a consumer's Gemini request for Cloud Code Assist. `ceiling` is the gateway's
    /// `x-relay-max-effort`: no model variant or thinking level above it is chosen.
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

async fn json_call(
    target: &net::Target,
    headers: &[(String, String)],
    path: &str,
    body: Value,
) -> Result<Value, u16> {
    let mut reply = net::request(target, "POST", path, headers, Bytes::from(body.to_string()))
        .await
        .map_err(|_| 502u16)?;
    if reply.status != 200 {
        return Err(reply.status);
    }
    let raw = reply
        .read_limited(512 * 1024 + 1)
        .await
        .map_err(|_| 502u16)?;
    if raw.len() > 512 * 1024 {
        return Err(502);
    }
    serde_json::from_slice(&raw).map_err(|_| 502)
}

async fn fetch_models(
    target: &net::Target,
    headers: &[(String, String)],
    project: &str,
) -> Result<HashSet<String>, u16> {
    let models = json_call(
        target,
        headers,
        "/v1internal:fetchAvailableModels",
        json!({"project": project}),
    )
    .await?["models"]
        .as_object()
        .ok_or(502u16)?
        .keys()
        .filter(|key| {
            key.starts_with("gemini-") && policy::spec::model_well_formed(key) && !key.contains(':')
        })
        .cloned()
        .collect::<HashSet<_>>();
    if models.is_empty() {
        return Err(502);
    }
    Ok(models)
}

/// Read the project, model catalog and quota with `headers`. `cached` must come from the
/// same Google account; its models are reused only for the same project until they expire.
pub async fn catalog(
    target: &net::Target,
    headers: &[(String, String)],
    project: Option<String>,
    read_at: f64,
    cached: Option<Catalog>,
) -> Result<Catalog, u16> {
    let project = match project {
        Some(project) => project,
        None => json_call(target, headers, "/v1internal:loadCodeAssist", json!({
            "metadata": {"ideType": "ANTIGRAVITY", "platform": "PLATFORM_UNSPECIFIED", "pluginType": "GEMINI"}
        }))
        .await?["cloudaicompanionProject"]
            .as_str()
            .filter(|s| !s.is_empty()).ok_or(502u16)?
            .to_owned(),
    };
    // Refresh usage every poll. Reuse only an unexpired catalog for the same project.
    let (models, models_expire) =
        match cached.filter(|c| c.project == project && Instant::now() < c.models_expire) {
            Some(c) => (c.models, c.models_expire),
            None => (
                fetch_models(target, headers, &project).await?,
                Instant::now() + CATALOG_TTL,
            ),
        };
    // Consumer Google logins reject X-Goog-User-Project. The project only goes in the body.
    let data = json_call(
        target,
        headers,
        "/v1internal:retrieveUserQuotaSummary",
        json!({"project": &project}),
    )
    .await?;
    let quota: AntigravityQuota = serde_json::from_value(data).map_err(|_| 502u16)?;
    if !quota.valid() {
        return Err(502);
    }
    Ok(Catalog {
        project,
        models,
        models_expire,
        reading: AntigravityUsageReading { read_at, quota },
    })
}

/// Extract the Gemini response, preserving tool calls, thought signatures and grounding.
pub fn unwrap(body: &[u8]) -> io::Result<Vec<u8>> {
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
pub struct Stream {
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

    fn catalog(models: &[&str]) -> Catalog {
        Catalog {
            project: "proj-1".into(),
            models: models.iter().map(|s| (*s).to_owned()).collect(),
            models_expire: Instant::now() + CATALOG_TTL,
            reading: AntigravityUsageReading {
                read_at: 1_800_000_000.0,
                quota: AntigravityQuota::default(),
            },
        }
    }

    #[test]
    fn high_only_catalog_refuses_medium() {
        let c = catalog(&["gemini-4-neon-high"]);
        assert_eq!(c.resolve_model("gemini-4-neon", Some("MEDIUM"), None), None);
        assert_eq!(c.resolve_model("gemini-4-neon", None, Some("medium")), None);
        assert_eq!(
            c.resolve_model("gemini-4-neon", Some("HIGH"), Some("medium")),
            None
        );
    }
}
