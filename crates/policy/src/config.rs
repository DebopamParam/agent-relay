//! What server.py reads from the environment, as one value passed to the functions that need
//! it. Defaults are server.py's defaults; [`Config::from_env`] reads the same variables.

use crate::consts;
use provider::Provider;
use std::collections::BTreeMap;
use thiserror::Error;

/// The gateway's tunable policy. `Default` is server.py with no environment set.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// `RELAY_MAX_DONORS`: how many donor accounts the pool takes; 0 is no limit.
    pub max_donors: usize,
    /// `RELAY_CACHE_TTL_SECONDS`: how long a provider keeps a prompt cache after its last use.
    pub cache_ttl_seconds: f64,
    /// `RELAY_CACHE_AFFINITY`, 0..1: how much a cached prompt start draws a session to a donor.
    pub cache_affinity: f64,
    /// `RELAY_ACCOUNT_CEILING`, 1..100: no new work once the account's own use reaches this.
    pub account_ceiling: f64,
    /// `RELAY_QUEUE_SECONDS`: how long a request may wait for a free donor slot.
    pub queue_seconds: f64,
    /// `RELAY_PIN_WAIT_SECONDS`: how long a warm session waits for its own full donor.
    pub pin_wait_seconds: f64,
    /// `RELAY_MAX_EFFORT`: reasoning effort cap; empty is no cap.
    pub max_effort: String,
    /// `RELAY_MAX_OUTPUT_TOKENS`: Claude max_tokens cap; 0 is no cap.
    pub max_output_tokens: u64,
    /// `RELAY_CODEX_MODELS` / `RELAY_CLAUDE_MODELS`: optional model allowlists.
    pub models: BTreeMap<Provider, ModelAllowlist>,
    /// `RELAY_CODEX_CLIENTS`: exact originator names of apps that run `codex app-server`.
    pub codex_clients: Vec<String>,
    /// `RELAY_SETUP_KEY_DAYS` in seconds: an unused setup key stops working after this.
    pub setup_key_seconds: f64,
    /// A login kept out only by usage readings older than this gets one request to refresh
    /// them (see [`crate::Donor::probe_due`]); infinite turns that off, as in v1.
    pub probe_after_seconds: f64,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            max_donors: 0,
            cache_ttl_seconds: 300.0,
            cache_affinity: 1.0,
            account_ceiling: 90.0,
            queue_seconds: 240.0,
            pin_wait_seconds: 30.0,
            max_effort: String::new(),
            max_output_tokens: 0,
            models: BTreeMap::new(),
            codex_clients: Vec::new(),
            setup_key_seconds: 7.0 * 86400.0,
            probe_after_seconds: crate::consts::PROBE_AFTER_SECONDS,
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("{0} is not a number")]
    NotANumber(&'static str),
    #[error("{0}: {1}")]
    Models(&'static str, ModelPatternError),
}

impl Config {
    /// Reads the same variables as server.py, with the same clamps, from any lookup
    /// (`std::env::var` in the gateway, a map in tests).
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Config, ConfigError> {
        let num = |name: &'static str, default: f64| -> Result<f64, ConfigError> {
            match get(name) {
                None => Ok(default),
                Some(v) => provider::py_float(&v).ok_or(ConfigError::NotANumber(name)),
            }
        };
        let mut cfg = Config {
            max_donors: num("RELAY_MAX_DONORS", 0.0)?.max(0.0) as usize,
            cache_ttl_seconds: num("RELAY_CACHE_TTL_SECONDS", 300.0)?,
            cache_affinity: num("RELAY_CACHE_AFFINITY", 1.0)?.clamp(0.0, 1.0),
            account_ceiling: num("RELAY_ACCOUNT_CEILING", 90.0)?.clamp(1.0, 100.0),
            queue_seconds: num("RELAY_QUEUE_SECONDS", 240.0)?.max(1.0),
            pin_wait_seconds: num("RELAY_PIN_WAIT_SECONDS", 30.0)?.max(0.0),
            max_effort: get("RELAY_MAX_EFFORT").unwrap_or_default(),
            max_output_tokens: num("RELAY_MAX_OUTPUT_TOKENS", 0.0)?.max(0.0) as u64,
            models: BTreeMap::new(),
            codex_clients: get("RELAY_CODEX_CLIENTS")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect(),
            setup_key_seconds: num("RELAY_SETUP_KEY_DAYS", 7.0)? * 86400.0,
            probe_after_seconds: consts::PROBE_AFTER_SECONDS,
        };
        for (provider, var) in [
            (Provider::Codex, "RELAY_CODEX_MODELS"),
            (Provider::Claude, "RELAY_CLAUDE_MODELS"),
            (Provider::Antigravity, "RELAY_ANTIGRAVITY_MODELS"),
        ] {
            let list = ModelAllowlist::parse(&get(var).unwrap_or_default())
                .map_err(|e| ConfigError::Models(var, e))?;
            if !list.is_empty() {
                cfg.models.insert(provider, list);
            }
        }
        Ok(cfg)
    }

    pub fn from_env() -> Result<Config, ConfigError> {
        Config::from_lookup(|name| std::env::var(name).ok())
    }

    /// The `gateway.policy` object of `/api/state`.
    pub fn policy_view(&self) -> serde_json::Value {
        let models: serde_json::Map<String, serde_json::Value> = self
            .models
            .iter()
            .filter(|(_, l)| !l.is_empty())
            .map(|(p, l)| (p.as_str().to_string(), serde_json::json!(l.patterns)))
            .collect();
        serde_json::json!({
            "max_effort": self.max_effort,
            "max_output_tokens": self.max_output_tokens,
            "models": models,
            "cache_weight": consts::CACHE_WEIGHT,
            "cache_seconds": self.cache_ttl_seconds,
            "account_ceiling": self.account_ceiling,
            "queue_seconds": self.queue_seconds,
            "pin_wait_seconds": self.pin_wait_seconds,
        })
    }

    pub fn allowlist(&self, provider: Provider) -> Option<&ModelAllowlist> {
        self.models.get(&provider).filter(|l| !l.is_empty())
    }
}

/// An admin's model allowlist for one route: exact names, or prefixes written with a
/// trailing `*` (`claude-sonnet-*`). `*` alone allows the whole family. Empty means the whole
/// family. Unlike server.py's fnmatch globs, `?`, `[` and a `*` anywhere but the end are refused
/// when the list is read, so a pattern means what it looks like.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelAllowlist {
    pub patterns: Vec<String>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ModelPatternError {
    #[error("pattern {0:?} may only use * at its end")]
    Glob(String),
    #[error("pattern {0:?} is not a model name")]
    Name(String),
}

impl ModelAllowlist {
    /// Comma-separated patterns, blanks ignored.
    pub fn parse(raw: &str) -> Result<ModelAllowlist, ModelPatternError> {
        let mut patterns = Vec::new();
        for p in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let stem = p.strip_suffix('*').unwrap_or(p);
            if stem.contains(['*', '?', '[', ']']) {
                return Err(ModelPatternError::Glob(p.to_string()));
            }
            if !stem.is_empty()
                && !stem
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-:".contains(&c))
            {
                return Err(ModelPatternError::Name(p.to_string()));
            }
            patterns.push(p.to_string());
        }
        Ok(ModelAllowlist { patterns })
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    /// Does the model match one pattern? An empty list matches everything.
    pub fn allows(&self, model: &str) -> bool {
        self.patterns.is_empty()
            || self.patterns.iter().any(|p| match p.strip_suffix('*') {
                Some(prefix) => model.starts_with(prefix),
                None => model == p,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_patterns() {
        let l = ModelAllowlist::parse(" claude-sonnet-*, claude-haiku-5-5 ,").unwrap();
        assert!(l.allows("claude-sonnet-5-5"));
        assert!(l.allows("claude-haiku-5-5"));
        assert!(!l.allows("claude-haiku-5-5-x"));
        assert!(!l.allows("claude-opus-5-5"));
        assert!(ModelAllowlist::parse("*").unwrap().allows("anything"));
        assert!(ModelAllowlist::parse("").unwrap().allows("anything"));
        assert!(ModelAllowlist::parse("gpt-*-mini").is_err());
        assert!(ModelAllowlist::parse("gpt-?").is_err());
        assert!(ModelAllowlist::parse("gpt 6").is_err());
    }

    #[test]
    fn env_reads_and_clamps_like_server_py() {
        let env: BTreeMap<&str, &str> = [
            ("RELAY_ACCOUNT_CEILING", "150"),
            ("RELAY_CACHE_AFFINITY", "-1"),
            ("RELAY_CODEX_CLIENTS", "T3 Code, herdr ,"),
            ("RELAY_CLAUDE_MODELS", "claude-sonnet-*"),
            ("RELAY_SETUP_KEY_DAYS", "1"),
        ]
        .into_iter()
        .collect();
        let cfg = Config::from_lookup(|k| env.get(k).map(|v| v.to_string())).unwrap();
        assert_eq!(cfg.account_ceiling, 100.0);
        assert_eq!(cfg.cache_affinity, 0.0);
        assert_eq!(
            cfg.codex_clients,
            vec!["T3 Code".to_string(), "herdr".to_string()]
        );
        assert!(cfg.allowlist(Provider::Claude).is_some());
        assert!(cfg.allowlist(Provider::Codex).is_none());
        assert_eq!(cfg.setup_key_seconds, 86400.0);
        assert_eq!(Config::from_lookup(|_| None).unwrap(), Config::default());
    }
}
