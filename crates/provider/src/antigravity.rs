//! The Gemini quota buckets Antigravity returns for a personal Google login.

use crate::{Quota, Window};
use serde::{Deserialize, Serialize};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

pub const UPSTREAM: &str = "https://daily-cloudcode-pa.googleapis.com";
pub const MODELS: &str = concat!(
    "gemini-4-neon-high,gemini-4-neon-medium,gemini-4-neon-low,gemini-4-neon-xhigh,",
    "gemini-4-carbon-high,gemini-4-carbon-medium,gemini-4-carbon-low,",
    "gemini-4-hydrogen-high,gemini-4-hydrogen-medium,gemini-4-hydrogen-low,gemini-4-hydrogen-xhigh,",
    "gemini-3-flash,gemini-3.5-flash-lite",
);

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct AntigravityQuota {
    #[serde(default)]
    pub groups: Vec<QuotaGroup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buckets: Vec<QuotaBucket>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaGroup {
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub buckets: Vec<QuotaBucket>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaBucket {
    pub bucket_id: String,
    pub display_name: String,
    #[serde(default)]
    pub window: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_fraction: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "amount"
    )]
    pub remaining_amount: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_time: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
}

fn amount<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    use serde::de::Error as _;
    let value = Option::<serde_json::Value>::deserialize(d)?;
    value
        .map(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str()?.parse().ok())
                .filter(|n| *n >= 0)
                .map(|n| n.to_string())
                .ok_or_else(|| D::Error::custom("Invalid quota amount"))
        })
        .transpose()
}

/// How long an Antigravity usage sample may support routing.
pub const FRESH_SECONDS: f64 = 480.0;

impl AntigravityQuota {
    pub fn valid(&self) -> bool {
        let valid_bucket = |b: &QuotaBucket| {
            b.bucket_id.len() <= 80
                && b.display_name.len() <= 128
                && b.window.len() <= 32
                && b.remaining_amount
                    .as_ref()
                    .is_none_or(|n| n.parse::<u64>().is_ok())
                && b.remaining_fraction
                    .is_none_or(|f| (0.0..=1.0).contains(&f))
                && b.reset_time
                    .as_deref()
                    .is_none_or(|t| t.len() <= 40 && timestamp(t).is_some())
        };
        self.buckets.len() <= 8
            && self.buckets.iter().all(valid_bucket)
            && self.groups.len() <= 8
            && self.groups.iter().all(|group| {
                group.display_name.len() <= 128
                    && group.description.as_ref().is_none_or(|d| d.len() <= 512)
                    && group.buckets.len() <= 8
                    && group.buckets.iter().all(valid_bucket)
            })
    }

    /// Only the Gemini group governs routing. Other groups are display data.
    pub fn gemini(&self) -> Option<Quota> {
        let mut usage = Quota::default();
        for bucket in self
            .groups
            .iter()
            .flat_map(|group| &group.buckets)
            .chain(&self.buckets)
        {
            let used = if bucket.disabled {
                Some(100.0)
            } else {
                bucket.remaining_fraction.map(|f| 100.0 * (1.0 - f))
            };
            let reset = bucket.reset_time.as_deref().and_then(timestamp);
            match bucket.bucket_id.as_str() {
                "gemini-5h" => {
                    usage.primary_pct = used;
                    usage.primary_reset_at = reset;
                }
                "gemini-weekly" => {
                    usage.secondary_pct = used;
                    usage.secondary_reset_at = reset;
                }
                _ => {}
            }
        }
        Window::ALL
            .iter()
            .all(|&window| usage.pct(window).is_some())
            .then_some(usage)
    }
}

pub fn timestamp(value: &str) -> Option<f64> {
    let date = OffsetDateTime::parse(value, &Rfc3339).ok()?;
    let ts = date.unix_timestamp() as f64 + f64::from(date.nanosecond()) / 1e9;
    (ts.is_finite() && ts > 0.0).then_some(ts)
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct AntigravityUsageReading {
    pub read_at: f64,
    pub quota: AntigravityQuota,
}

impl AntigravityUsageReading {
    pub fn valid(&self) -> bool {
        self.read_at.is_finite() && self.read_at > 0.0 && self.quota.valid()
    }
}

/// The routing data a donor reports to its gateway. Native groups stay on the donor.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct AntigravityShareReading {
    pub read_at: f64,
    pub gemini: Option<Quota>,
}

impl AntigravityShareReading {
    pub fn valid(&self) -> bool {
        self.read_at.is_finite()
            && self.read_at > 0.0
            && self.gemini.is_none_or(|quota| {
                Window::ALL.iter().all(|&window| {
                    quota
                        .pct(window)
                        .is_some_and(|p| (0.0..=100.0).contains(&p))
                        && quota
                            .reset_at(window)
                            .is_none_or(|t| t.is_finite() && t > 0.0)
                })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_rejects_epoch_and_pre_epoch() {
        assert!(timestamp("1970-01-01T00:00:00Z").is_none());
        assert!(timestamp("1969-12-31T23:59:59Z").is_none());
        assert!(timestamp("not-a-timestamp").is_none());
        assert!(timestamp("2026-12-08T08:33:41Z").is_some_and(|t| t > 1_700_000_000.0));
    }

    #[test]
    fn quota_validation_matches_share_reading_validation() {
        let bad: AntigravityQuota = serde_json::from_value(serde_json::json!({
            "groups": [{
                "displayName": "Gemini Models",
                "buckets": [{
                    "bucketId": "gemini-5h",
                    "displayName": "Five Hour",
                    "window": "5h",
                    "remainingFraction": 0.5,
                    "resetTime": "1970-01-01T00:00:00Z"
                }]
            }]
        }))
        .unwrap();
        assert!(
            !bad.valid(),
            "zero-value protobuf timestamp must be rejected"
        );
    }
}
