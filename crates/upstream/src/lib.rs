//! Provider transport and adapters. No login discovery, file access or renewal commands.
pub mod antigravity;
pub mod net;
use bytes::Bytes;
use provider::{CodexUsageReading, Quota};
use serde::Deserialize;
use serde_json::Value;

pub const CODEX_USAGE: &str = "https://chatgpt.com/backend-api/wham/usage";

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

pub fn parse_codex(body: &[u8], read_at: f64) -> Option<CodexUsageReading> {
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

/// Reduce a bounded Codex 429 body to a delay. Never put provider text into metadata.
pub fn codex_reset_delay(raw: &[u8], now: f64) -> Option<f64> {
    let body: Value = serde_json::from_slice(raw).ok()?;
    let error = body.get("error")?;
    if error.get("type")?.as_str()? != "usage_limit_reached" {
        return None;
    }
    let valid =
        |seconds: &f64| *seconds > 0.0 && *seconds <= policy::consts::MAX_RETRY_AFTER_SECONDS;
    error
        .get("resets_at")
        .and_then(Value::as_f64)
        .map(|at| at - now)
        .filter(valid)
        .or_else(|| {
            error
                .get("resets_in_seconds")
                .and_then(Value::as_f64)
                .filter(valid)
        })
}

pub async fn codex_usage(
    target: &net::Target,
    auth: &[(String, String)],
    read_at: f64,
) -> Result<CodexUsageReading, u16> {
    let mut headers = auth.to_vec();
    headers.push(("User-Agent".into(), "codex_cli_rs".into()));
    let path = if target.path.is_empty() { "/" } else { "" };
    let mut response = net::request(target, "GET", path, &headers, Bytes::new())
        .await
        .map_err(|_| 502u16)?;
    if response.status != 200 {
        return Err(response.status);
    }
    let body = response
        .read_limited(128 * 1024 + 1)
        .await
        .map_err(|_| 502u16)?;
    if body.len() > 128 * 1024 {
        return Err(502);
    }
    parse_codex(&body, read_at).ok_or(502)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_reset_hints_are_bounded_and_structured() {
        let delay =
            |error: Value| codex_reset_delay(json!({"error":error}).to_string().as_bytes(), 1000.0);
        let reset = |at: Value, seconds: Value| {
            delay(json!({"type":"usage_limit_reached","resets_at":at,"resets_in_seconds":seconds}))
        };
        assert_eq!(reset(json!(1120), json!(30)), Some(120.0));
        assert_eq!(reset(json!(990), json!(30)), Some(30.0));
        assert_eq!(reset(json!(null), json!(0.5)), Some(0.5));
        for bad in [
            json!(null),
            json!(false),
            json!(-1),
            json!(0),
            json!(9999999),
            json!("1234"),
        ] {
            assert_eq!(reset(bad.clone(), bad), None);
        }
        assert_eq!(
            delay(json!({"type":"overloaded_error","resets_in_seconds":42})),
            None
        );
        assert_eq!(codex_reset_delay(b"not json", 1000.0), None);
    }
}
