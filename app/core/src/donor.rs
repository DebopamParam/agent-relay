//! Sharing this device's logins: donor.py over the v2 socket.
//!
//! A job arrives as `job` plus its body frames. The donor repeats the gateway's checks
//! (endpoint, the owner's pause, the local stop-at, body fields, model), reads the login
//! from its file at that moment, swaps it in, calls the provider and streams the answer
//! back as `res_head`, binary frames within the window, and `res_end` or `res_abort`.
//!
//! Logins are read on every request and never written, copied or sent: Codex from
//! `$CODEX_HOME/auth.json`, Claude Code from `$CLAUDE_CONFIG_DIR/.credentials.json`. On macOS
//! Claude Code keeps its login in the login keychain (the file only when the keychain refused
//! it), and Codex there when `cli_auth_credentials_store` says so: both are read from there,
//! read-only, through [`crate::keychain`]. A login the provider rejects is left out of
//! `status` until it changes on the device. Which account a login belongs to ([`Identity`]:
//! email and plan) is read from the same files and Claude Code's `.claude.json`, for the
//! person on this device only.

use crate::config::{self, Paths};
use crate::link::{self, Out};
use crate::net::{self, Target};
use bytes::Bytes;
use policy::donor_side::{self, Decline};
use policy::Headers;
use protocol::frame::{self, BodyAssembler, MAX_CHUNK};
use protocol::messages::Usage;
use protocol::{Control, RequestId, WINDOW};
use provider::{CodexUsageReading, Meta, Provider, UsageScanner, CODEX_USAGE_FRESH_SECONDS};
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, Semaphore};
use tokio::task::AbortHandle;
use tokio_tungstenite::tungstenite::Message;

/// Jobs one donor holds at once, running or receiving their body. The gateway sends at most
/// `slots` (64 at most); anything past this is cancelled.
const MAX_JOBS: usize = 96;
/// Upstream timeout for the head and for each read, as donor.py's socket timeout.
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(120);

/// Where this device's own logins are. Resolved once from the environment, as the agents
/// themselves resolve them.
#[derive(Clone, Debug)]
pub struct Logins {
    pub codex_home: PathBuf,
    pub antigravity_dir: PathBuf,
    pub claude_dir: PathBuf,
    /// Claude Code's own settings file, which names the login's account:
    /// `$CLAUDE_CONFIG_DIR/.claude.json`, else `~/.claude.json`. Read only for [`Identity`].
    pub claude_json: PathBuf,
    /// The agents' keychain items (macOS), or None to read the files only.
    pub items: Option<LoginItems>,
}

/// macOS Keychain `(service, account)` written by `agy` via `zalando/go-keyring`:
/// `keyring.Set("gemini", "antigravity", ...)` -> `security find-generic-password -s gemini -a antigravity`.
const ANTIGRAVITY_KEYCHAIN: (&str, &str) = ("gemini", "antigravity");

/// Where the agents keep their logins in the keychain, as they name the items themselves
/// ([`crate::keychain::claude_service`], [`crate::keychain::codex_item`], [`ANTIGRAVITY_KEYCHAIN`]).
#[derive(Clone, Debug)]
pub struct LoginItems {
    pub keychain: crate::keychain::Keychain,
    /// Claude Code's service name (any account).
    pub claude: String,
    /// Codex's service and account.
    pub codex: (String, String),
}

/// A login read from its file: the provider headers, every secret to redact from errors,
/// and when it expires (Unix seconds) if the file says.
pub struct Login {
    pub headers: Vec<(String, String)>,
    pub secrets: Vec<String>,
    pub expires: Option<f64>,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Login([redacted])")
    }
}

impl Logins {
    pub fn from_env() -> Logins {
        let home = crate::config::home_dir();
        let codex_home = std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".codex"));
        let claude_set = std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let claude_json = claude_set.as_ref().unwrap_or(&home).join(".claude.json");
        let claude_dir = claude_set.unwrap_or_else(|| home.join(".claude"));
        let items = cfg!(target_os = "macos").then(|| LoginItems {
            keychain: crate::keychain::Keychain::from_env(),
            claude: crate::keychain::claude_service(
                std::env::var_os("CLAUDE_CONFIG_DIR")
                    .filter(|v| !v.is_empty())
                    .as_deref(),
            ),
            codex: crate::keychain::codex_item(&codex_home),
        });
        Logins {
            codex_home,
            antigravity_dir: home.join(".gemini/antigravity-cli"),
            claude_dir,
            claude_json,
            items,
        }
    }

    pub fn for_folder(folder: &crate::login_finder::Folder, keychain: bool) -> Self {
        let mut logins = Self {
            codex_home: PathBuf::new(),
            antigravity_dir: PathBuf::new(),
            claude_dir: PathBuf::new(),
            claude_json: PathBuf::new(),
            items: None,
        };
        match folder.provider {
            Provider::Codex => logins.codex_home = folder.path.clone(),
            Provider::Antigravity => logins.antigravity_dir = folder.path.clone(),
            Provider::Claude => {
                logins.claude_dir = folder.path.clone();
                let config_dir = if folder.implicit_claude {
                    folder.path.parent().unwrap_or(&folder.path)
                } else {
                    &folder.path
                };
                logins.claude_json = config_dir.join(".claude.json");
            }
        }
        if keychain {
            logins.items = Some(LoginItems {
                keychain: crate::keychain::Keychain::from_env(),
                codex: crate::keychain::codex_item(&logins.codex_home),
                claude: crate::keychain::claude_service(
                    (!folder.implicit_claude).then(|| folder.path.as_os_str()),
                ),
            });
        }
        logins
    }

    pub fn has_marker(&self, provider: Provider) -> bool {
        self.has_identity_marker(provider) || self.has_credential_source(provider)
    }

    pub(crate) fn has_identity_marker(&self, provider: Provider) -> bool {
        provider == Provider::Claude
            && (self.claude_json.is_file() || self.claude_dir.join(".claude.json").is_file())
    }

    /// Checks for a login file or item without reading the login.
    pub(crate) fn has_credential_source(&self, provider: Provider) -> bool {
        self.file(provider).is_file()
            || self.items.as_ref().is_some_and(|items| match provider {
                Provider::Codex => items
                    .keychain
                    .contains(&items.codex.0, Some(&items.codex.1)),
                Provider::Claude => items.keychain.contains(&items.claude, None),
                Provider::Antigravity => {
                    self.antigravity_primary()
                        && items
                            .keychain
                            .contains(ANTIGRAVITY_KEYCHAIN.0, Some(ANTIGRAVITY_KEYCHAIN.1))
                }
            })
    }

    /// Finder may read display claims from files, and only checks existence in Keychain
    /// (except Antigravity's primary `("gemini", "antigravity")` item, which `agy` writes via
    /// `/usr/bin/security` and therefore reads without prompting so Keychain-backed
    /// `antigravity-cli` deduplicates against file-backed T3 Code `antigravity-acp` profiles).
    pub fn finder_identity(&self, provider: Provider) -> Identity {
        match provider {
            Provider::Antigravity => config::read_json::<Value>(&self.file(provider))
                .or_else(|| {
                    let items = self.items.as_ref()?;
                    if !self.antigravity_primary() {
                        return None;
                    }
                    let secret = items
                        .keychain
                        .find_cached(ANTIGRAVITY_KEYCHAIN.0, Some(ANTIGRAVITY_KEYCHAIN.1))
                        .ok()?;
                    crate::keychain::json(&secret)
                })
                .as_ref()
                .map(antigravity_identity)
                .unwrap_or_default(),
            Provider::Codex => {
                #[derive(serde::Deserialize)]
                struct Auth {
                    tokens: Option<Tokens>,
                }
                #[derive(serde::Deserialize)]
                struct Tokens {
                    id_token: Option<Value>,
                    account_id: Option<String>,
                }
                let data =
                    config::read_json::<Auth>(&self.file(provider)).and_then(|auth| auth.tokens);
                let mut identity =
                    codex_token_identity(data.as_ref().and_then(|t| t.id_token.as_ref()));
                identity.account_id = data.and_then(|t| t.account_id).filter(|id| !id.is_empty());
                identity
            }
            Provider::Claude => {
                #[derive(serde::Deserialize)]
                struct Credentials {
                    #[serde(rename = "claudeAiOauth")]
                    oauth: Option<Plan>,
                }
                #[derive(serde::Deserialize, serde::Serialize)]
                #[serde(rename_all = "camelCase")]
                struct Plan {
                    subscription_type: Option<String>,
                    rate_limit_tier: Option<String>,
                }
                let mut identity = claude_config_identity(&self.claude_identity_path());
                if identity.plan.is_none() {
                    identity.plan = config::read_json::<Credentials>(&self.file(provider))
                        .and_then(|c| c.oauth)
                        .and_then(|plan| claude_plan(&json!(plan)));
                }
                identity
            }
        }
    }

    fn claude_identity_path(&self) -> PathBuf {
        let legacy = self.claude_dir.join(".config.json");
        match std::fs::metadata(&legacy) {
            Ok(m) if m.is_file() && m.len() > 0 => legacy,
            _ if self.claude_json.is_file() => self.claude_json.clone(),
            _ => self.claude_dir.join(".claude.json"),
        }
    }

    /// The same files, without the keychain: for `relay status`, which must not make macOS
    /// ask for a password.
    pub fn files_only(mut self) -> Logins {
        self.items = None;
        self
    }

    pub(crate) fn antigravity_primary(&self) -> bool {
        let primary = config::home_dir().join(".gemini/antigravity-cli");
        self.antigravity_dir == primary
            || primary
                .canonicalize()
                .is_ok_and(|p| p == self.antigravity_dir)
    }

    pub fn file(&self, provider: Provider) -> PathBuf {
        match provider {
            Provider::Codex => self.codex_home.join("auth.json"),
            Provider::Antigravity => self.antigravity_dir.join("antigravity-oauth-token"),
            Provider::Claude => self.claude_dir.join(".credentials.json"),
        }
    }

    pub fn read(&self, provider: Provider) -> Result<Login, String> {
        match provider {
            Provider::Codex => self.codex(),
            Provider::Antigravity => self.antigravity().map(|(login, _, _)| login),
            Provider::Claude => self.claude(),
        }
    }

    fn json(&self, provider: Provider) -> Result<Value, String> {
        use crate::keychain::Error as Kc;
        let path = self.file(provider);
        let file = || match std::fs::read(&path) {
            Ok(raw) => {
                Some(serde_json::from_slice(&raw).map_err(|_| "unreadable login file".into()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => Some(Err(format!("no login file ({})", e.kind()))),
        };
        let Some(items) = &self.items else {
            return file().unwrap_or_else(|| Err("no login file (NotFound)".into()));
        };
        // Codex keeps a file unless told to use the keychain; Claude Code reads the keychain
        // first and its file only when the keychain refused to keep the login.
        let (service, account) = match provider {
            Provider::Codex => match file() {
                Some(found) => return found,
                None => (items.codex.0.as_str(), Some(items.codex.1.as_str())),
            },
            Provider::Claude => (items.claude.as_str(), None),
            Provider::Antigravity => match file() {
                Some(found) => return found,
                None if self.antigravity_primary() => {
                    (ANTIGRAVITY_KEYCHAIN.0, Some(ANTIGRAVITY_KEYCHAIN.1))
                }
                None => return Err("no Antigravity login in this folder".into()),
            },
        };
        match items.keychain.find_cached(service, account) {
            Ok(secret) => crate::keychain::json(&secret)
                .ok_or_else(|| "unreadable login in the keychain".into()),
            Err(Kc::NotFound) => file().unwrap_or_else(|| Err("no login file or keychain item (NotFound)".into())),
            Err(Kc::Denied(why)) => file().unwrap_or_else(|| {
                Err(format!(
                    "macOS did not let Agent Relay read the {} login from the keychain ({why}). Allow it when macOS asks.",
                    provider.name()
                ))
            }),
        }
    }

    pub(crate) fn antigravity(&self) -> Result<(Login, Option<String>, Identity), String> {
        let data = self.json(Provider::Antigravity)?;
        if data.get("auth_method").and_then(Value::as_str) != Some("consumer") {
            return Err("Antigravity sharing requires a personal Google sign-in.".into());
        }
        let identity = antigravity_identity(&data);
        let token = &data["token"];
        let access = token["access_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("Antigravity has no access token.")?;
        let expires = token["expiry"]
            .as_str()
            .and_then(provider::antigravity::timestamp);
        if expires.is_none_or(|at| at <= config::now()) {
            return Err(
                "The Antigravity login has expired. Open Antigravity to refresh it.".into(),
            );
        }
        let project = data["project_id"]
            .as_str()
            .filter(|p| !p.is_empty())
            .map(str::to_owned);
        let mut secrets = secrets_of(token);
        secrets.extend(project.iter().cloned());
        Ok((
            Login {
                headers: vec![
                    ("Authorization".into(), format!("Bearer {access}")),
                    ("User-Agent".into(), crate::antigravity::user_agent()),
                    ("Content-Type".into(), "application/json".into()),
                ],
                secrets,
                expires,
            },
            project,
            identity,
        ))
    }

    /// Project exactly one access token from a single credential read. In
    /// particular, never serialize Login, its redaction list or the OAuth object.
    pub(crate) fn hosted_token(
        &self,
        p: Provider,
        gateway: &str,
    ) -> Option<(protocol::messages::HostedToken, String)> {
        let data = self.json(p).ok()?;
        let (access, expires, id) = match p {
            Provider::Codex => {
                let a = data["tokens"]["access_token"].as_str()?;
                (a, jwt_exp(a)?, codex_identity(&data))
            }
            Provider::Claude => {
                let oauth = &data["claudeAiOauth"];
                (
                    oauth["accessToken"].as_str()?,
                    oauth["expiresAt"].as_f64()? / 1000.,
                    claude_config_identity(&self.claude_identity_path()),
                )
            }
            Provider::Antigravity => {
                if data["auth_method"] != "consumer" {
                    return None;
                }
                (
                    data["token"]["access_token"].as_str()?,
                    provider::antigravity::timestamp(data["token"]["expiry"].as_str()?)?,
                    antigravity_identity(&data),
                )
            }
        };
        let email = id.email.as_deref().map(str::to_ascii_lowercase);
        let who = id.user_id.as_ref().or(email.as_ref()).or_else(|| {
            (p == Provider::Claude)
                .then_some(id.account_id.as_ref())
                .flatten()
        })?;
        let identity =
            policy::request::digest(&json!([gateway, p, who, id.account_id]).to_string());
        let upload = protocol::messages::HostedToken {
            challenge: String::new(),
            access_token: access.to_owned(),
            expires_at: expires as i64,
            chatgpt_account_id: if p == Provider::Codex {
                id.account_id
            } else {
                None
            },
        };
        Some((upload, identity))
    }

    fn codex(&self) -> Result<Login, String> {
        let data = self.json(Provider::Codex)?;
        let tokens = data.get("tokens").cloned().unwrap_or(Value::Null);
        let access = tokens
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|a| !a.is_empty())
            .ok_or("Codex is not signed in with ChatGPT on this device. Run `codex login`.")?;
        let mut headers = vec![("Authorization".to_string(), format!("Bearer {access}"))];
        if let Some(account) = tokens
            .get("account_id")
            .and_then(Value::as_str)
            .filter(|a| !a.is_empty())
        {
            headers.push(("ChatGPT-Account-ID".to_string(), account.to_string()));
        }
        Ok(Login {
            headers,
            secrets: secrets_of(&tokens),
            expires: jwt_exp(access),
        })
    }

    fn claude(&self) -> Result<Login, String> {
        let data = self.json(Provider::Claude)?;
        let oauth = data.get("claudeAiOauth").cloned().unwrap_or(Value::Null);
        let access = oauth
            .get("accessToken")
            .and_then(Value::as_str)
            .filter(|a| !a.is_empty())
            .ok_or("Claude Code is not signed in with a Claude account on this device. Run `claude` and /login.")?;
        let expires = oauth
            .get("expiresAt")
            .and_then(Value::as_f64)
            .filter(|e| *e > 0.0)
            .map(|e| e / 1000.0);
        if expires.is_some_and(|e| e < config::now()) {
            return Err(
                "The Claude Code login has expired. Open Claude Code on this device once to refresh it."
                    .into(),
            );
        }
        Ok(Login {
            headers: vec![("Authorization".to_string(), format!("Bearer {access}"))],
            secrets: secrets_of(&oauth),
            expires,
        })
    }

    /// When the login expires, without the expired-login refusal: for the renewal.
    pub fn expiry(&self, provider: Provider) -> Option<f64> {
        let data = self.json(provider).ok()?;
        match provider {
            Provider::Codex => jwt_exp(data.get("tokens")?.get("access_token")?.as_str()?),
            Provider::Antigravity => data["token"]["expiry"]
                .as_str()
                .and_then(provider::antigravity::timestamp),
            Provider::Claude => data
                .get("claudeAiOauth")?
                .get("expiresAt")?
                .as_f64()
                .filter(|e| *e > 0.0)
                .map(|e| e / 1000.0),
        }
    }

    /// Which account the agent's login belongs to (email and plan), as the agent's own files
    /// say; empty when they do not. A shared login may report its display email in status.
    /// Plans stay on this device.
    pub fn identity(&self, provider: Provider) -> Identity {
        match provider {
            Provider::Antigravity => self
                .json(provider)
                .as_ref()
                .map(antigravity_identity)
                .unwrap_or_default(),
            Provider::Codex => self
                .json(Provider::Codex)
                .map(|d| codex_identity(&d))
                .unwrap_or_default(),
            Provider::Claude => {
                // Claude Code reads a non-empty `.config.json` in its folder before `.claude.json`.
                let mut id = claude_config_identity(&self.claude_identity_path());
                if id.plan.is_none() {
                    id.plan = self
                        .json(Provider::Claude)
                        .ok()
                        .and_then(|d| claude_plan(d.get("claudeAiOauth")?));
                }
                id
            }
        }
    }

    /// provider → fingerprint of its current login. The fingerprint stays on this device.
    pub fn available(&self) -> HashMap<Provider, String> {
        Provider::ALL
            .iter()
            .filter_map(|p| Some((*p, fingerprint(&self.read(*p).ok()?.headers))))
            .collect()
    }
}

fn antigravity_identity(data: &Value) -> Identity {
    Identity {
        email: data["id_token_email"]
            .as_str()
            .filter(|s| {
                s.contains('@')
                    && s.len() <= 254
                    && !s.chars().any(|c| c.is_control() || c.is_whitespace())
            })
            .map(str::to_owned),
        ..Identity::default()
    }
}

fn secrets_of(obj: &Value) -> Vec<String> {
    obj.as_object()
        .map(|o| {
            o.values()
                .filter_map(Value::as_str)
                .filter(|v| v.len() >= provider::MIN_SECRET_LEN)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn fingerprint(headers: &[(String, String)]) -> String {
    let sorted: std::collections::BTreeMap<&str, &str> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let text = serde_json::to_string(&sorted).unwrap_or_default();
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The `exp` of a JWT access token; None when the token is not a JWT.
pub fn jwt_exp(token: &str) -> Option<f64> {
    jwt_claims(token)?.get("exp")?.as_f64()
}

/// A JWT's claims, unverified: only for what this device shows or schedules itself.
fn jwt_claims(token: &str) -> Option<Value> {
    use base64::Engine as _;
    let mut parts = token.split('.');
    let (_, payload, _) = (parts.next()?, parts.next()?, parts.next()?);
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice(&raw).ok()
}

/// The account a login belongs to: for the person on this device only (see
/// [`Logins::identity`]). Its `Debug` shows nothing, so it cannot reach a log by accident.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Identity {
    pub email: Option<String>,
    pub plan: Option<String>,
    /// Codex: the ChatGPT workspace (`tokens.account_id`), which every seat of a Team or
    /// Business workspace shares. Claude Code: the account itself (`accountUuid`).
    account_id: Option<String>,
    /// Codex: the person within the workspace (`chatgpt_user_id` in the `id_token`).
    user_id: Option<String>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Identity([redacted])")
    }
}

impl Identity {
    /// The same login, so one of the two folders is left out. Two seats of one ChatGPT
    /// workspace share its `account_id` but are different people with their own limits: the
    /// user id, or else the email, tells them apart.
    pub fn same_account(&self, other: &Self) -> bool {
        let emails = self.email.as_ref().zip(other.email.as_ref());
        let same_email = emails.map(|(a, b)| a.eq_ignore_ascii_case(b));
        if let (Some(a), Some(b)) = (&self.user_id, &other.user_id) {
            return a == b && self.account_id == other.account_id;
        }
        match (&self.account_id, &other.account_id) {
            (Some(a), Some(b)) => a == b && same_email != Some(false),
            _ => same_email == Some(true),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.email.is_none() && self.plan.is_none()
    }

    /// Normalized canonical account identifier for duplicate-account arbitration across peers.
    /// Prefers normalized email (matching Gateway arbitration), falling back to user/account IDs.
    pub fn canonical_key(&self) -> Option<String> {
        if let Some(email) = self
            .email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(format!("email:{}", email.to_ascii_lowercase()));
        }
        match (self.account_id.as_deref(), self.user_id.as_deref()) {
            (Some(a), Some(u)) if !a.is_empty() && !u.is_empty() => Some(format!("id:{a}:{u}")),
            (Some(a), None) if !a.is_empty() => Some(format!("id:{a}")),
            (None, Some(u)) if !u.is_empty() => Some(format!("user:{u}")),
            _ => None,
        }
    }

    /// `riya@example.com · Claude Max`, or either alone; None when nothing is known.
    pub fn label(&self) -> Option<String> {
        let parts: Vec<&str> = [self.email.as_deref(), self.plan.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    /// `{"email", "plan"}`, each null when not known.
    pub fn to_json(&self) -> Value {
        json!({"email": self.email, "plan": self.plan})
    }
}

/// A short display value from a file: trimmed, no control characters, at most `max` chars.
fn shown(v: Option<&Value>, max: usize) -> Option<String> {
    let s = v?.as_str()?.trim();
    (!s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control))
        .then(|| s.to_string())
}

fn email(v: Option<&Value>) -> Option<String> {
    shown(v, 254).filter(|e| e.contains('@') && !e.contains(char::is_whitespace))
}

/// `max` → `Max`, `pro_lite` → `Pro Lite`: a plan code as words; None for anything else.
fn plan_words(code: &str) -> Option<String> {
    let code = code.trim();
    if code.is_empty()
        || code.len() > 32
        || code.eq_ignore_ascii_case("unknown")
        || !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    let words: Vec<String> = code
        .split('_')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_ascii_uppercase().to_string() + &c.as_str().to_ascii_lowercase())
                .unwrap_or_default()
        })
        .collect();
    Some(words.join(" "))
}

/// Codex keeps the account in the login's `id_token`: `email`, and the ChatGPT plan as
/// `https://api.openai.com/auth` → `chatgpt_plan_type`.
fn codex_identity(auth: &Value) -> Identity {
    let tokens = auth.get("tokens");
    let mut identity = codex_token_identity(tokens.and_then(|t| t.get("id_token")));
    identity.account_id = shown(tokens.and_then(|t| t.get("account_id")), 128);
    identity
}

fn codex_token_identity(token: Option<&Value>) -> Identity {
    let token = token
        .and_then(Value::as_str)
        .or_else(|| token?.get("raw_jwt")?.as_str());
    let Some(claims) = token.and_then(jwt_claims) else {
        return Identity::default();
    };
    let profile = claims.get("https://api.openai.com/profile");
    let auth = claims.get("https://api.openai.com/auth");
    let plan = auth
        .and_then(|a| a.get("chatgpt_plan_type"))
        .and_then(Value::as_str)
        .and_then(|p| match p {
            "prolite" => Some("Pro Lite".to_string()),
            p => plan_words(p),
        })
        .map(|p| format!("ChatGPT {p}"));
    Identity {
        email: email(claims.get("email")).or_else(|| email(profile?.get("email"))),
        plan,
        account_id: None,
        user_id: shown(auth.and_then(|a| a.get("chatgpt_user_id")), 128),
    }
}

/// Claude Code's plan from its login: `subscriptionType` (`max`, `pro`, `team`, …) and, for
/// Max, the `rateLimitTier` (`default_claude_max_20x`).
fn claude_plan(oauth: &Value) -> Option<String> {
    let plan = plan_words(oauth.get("subscriptionType")?.as_str()?)?;
    let tier = oauth
        .get("rateLimitTier")
        .and_then(Value::as_str)
        .unwrap_or("");
    let size = ["20x", "5x"]
        .into_iter()
        .find(|x| plan == "Max" && tier.ends_with(&format!("_{x}")));
    Some(match size {
        Some(x) => format!("Claude Max {x}"),
        None => format!("Claude {plan}"),
    })
}

/// `oauthAccount.emailAddress` and `planDisplayName` from Claude Code's settings file. The
/// file also holds project history and can be megabytes, so the last answer is kept until
/// the file changes.
fn claude_config_identity(path: &std::path::Path) -> Identity {
    static LAST: Mutex<Option<(PathBuf, std::time::SystemTime, u64, Identity)>> = Mutex::new(None);
    let Ok(meta) = std::fs::metadata(path) else {
        return Identity::default();
    };
    let stamp = (meta.modified().unwrap_or(std::time::UNIX_EPOCH), meta.len());
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((p, m, l, id)) = last.as_ref() {
        if p == path && (*m, *l) == stamp {
            return id.clone();
        }
    }
    let id = std::fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .map(|config| {
            let account = config.get("oauthAccount");
            Identity {
                email: email(account.and_then(|a| a.get("emailAddress"))),
                account_id: shown(account.and_then(|a| a.get("accountUuid")), 128),
                user_id: None,
                plan: shown(account.and_then(|a| a.get("planDisplayName")), 40).map(|p| {
                    if p.starts_with("Claude") {
                        p
                    } else {
                        format!("Claude {p}")
                    }
                }),
            }
        })
        .unwrap_or_default();
    *last = Some((path.to_path_buf(), stamp.0, stamp.1, id.clone()));
    id
}

/// A provider that keeps refusing renewed tokens gets no renewal storm.
const EARLY_RENEWAL_EVERY: Duration = Duration::from_secs(300);

/// How this device shares, from the command line.
#[derive(Clone, Debug)]
pub struct Settings {
    pub slots: u32,
    pub stop_at: f64,
}

/// A job whose body is still arriving: assembler, provider, path, headers.
type Pending = (BodyAssembler, Provider, String, Vec<(String, String)>);

struct Job {
    pending: Option<Pending>,
    credit: Arc<Semaphore>,
    task: Option<AbortHandle>,
    /// What the log calls the job: the request id the consumer's app made (the same on the
    /// gateway's and the consumer's lines), else the start of the socket id.
    label: String,
}

struct State {
    owner: policy::Owner,
    panel_key: String,
    owner_stamp: Option<std::time::SystemTime>,
    weekly_usage: HashMap<Provider, (f64, Option<f64>, f64)>,
    primary_usage: HashMap<Provider, (f64, Option<f64>, f64)>,
    codex_usage: Option<CodexUsageReading>,
    antigravity: Option<crate::antigravity::Profile>,
    logins: (Option<Instant>, HashMap<Provider, String>),
    rejected: HashMap<Provider, String>,
    force_refresh: Vec<Provider>,
    /// When a refused login last asked for an early renewal.
    asked_renewal: HashMap<Provider, Instant>,
    view: Value,
    view_at: f64,
    history: VecDeque<Value>,
    jobs: HashMap<RequestId, Job>,
    renew_failed: Vec<Provider>,
}

pub struct Donor {
    pub logins: Logins,
    pub settings: Settings,
    pub providers: Vec<Provider>,
    pub folder: Option<crate::login_finder::Folder>,
    pub default_donor: Option<Arc<Donor>>,
    owner_path: PathBuf,
    pub paths: Paths,
    pub gateway: String,
    upstream: HashMap<Provider, Target>,
    pub(crate) codex_usage_target: Option<Target>,
    st: Mutex<State>,
    /// A change the gateway should hear now (the link sends `status`).
    pub changed: Arc<Notify>,
    /// Wakes `antigravity::watch` immediately when the login changes or renews.
    pub(crate) antigravity_wake: Arc<Notify>,
    /// Wakes `refresh::watch` immediately when Antigravity sharing begins or a duplicate is promoted.
    pub(crate) refresh_wake: Arc<Notify>,
}

impl Donor {
    #[cfg(test)]
    pub(crate) fn use_standin(&mut self, target: Target) {
        for value in self.upstream.values_mut() {
            *value = target.clone();
        }
    }
    pub fn new(
        paths: Paths,
        gateway: String,
        logins: Logins,
        settings: Settings,
    ) -> Result<Donor, String> {
        let owner_path = config::active_gateway_paths(&paths).owner();
        Self::open(paths, gateway, logins, settings, owner_path)
    }

    pub fn account_owner_path(paths: &Paths, folder: &crate::login_finder::Folder) -> PathBuf {
        paths.home.join(format!("owner-{}.json", folder.key()))
    }

    pub fn new_account(
        paths: Paths,
        gateway: String,
        folder: crate::login_finder::Folder,
        settings: Settings,
    ) -> Result<Self, String> {
        let logins = Logins::for_folder(&folder, cfg!(target_os = "macos"));
        let owner_path = Self::account_owner_path(&paths, &folder);
        let mut donor = Self::open(paths, gateway, logins, settings, owner_path)?;
        donor.providers = vec![folder.provider];
        donor.folder = Some(folder);
        Ok(donor)
    }

    fn open(
        paths: Paths,
        gateway: String,
        logins: Logins,
        settings: Settings,
        owner_path: PathBuf,
    ) -> Result<Self, String> {
        let mut upstream = HashMap::new();
        for (p, var, default) in [
            (
                Provider::Codex,
                "AGENT_RELAY_CODEX_UPSTREAM",
                "https://chatgpt.com/backend-api/codex",
            ),
            (
                Provider::Claude,
                "AGENT_RELAY_CLAUDE_UPSTREAM",
                "https://api.anthropic.com",
            ),
            (
                Provider::Antigravity,
                "AGENT_RELAY_ANTIGRAVITY_UPSTREAM",
                provider::antigravity::UPSTREAM,
            ),
        ] {
            let url = std::env::var(var).unwrap_or_else(|_| default.to_string());
            upstream.insert(p, Target::parse(&url)?);
        }
        let (owner, panel_key, stamp) = load_owner(&owner_path, None);
        Ok(Donor {
            logins,
            settings,
            providers: Provider::ALL.to_vec(),
            folder: None,
            default_donor: None,
            owner_path,
            paths,
            gateway,
            upstream,
            codex_usage_target: crate::codex_usage::target()?,
            st: Mutex::new(State {
                owner,
                panel_key,
                owner_stamp: stamp,
                weekly_usage: HashMap::new(),
                primary_usage: HashMap::new(),
                codex_usage: None,
                antigravity: None,
                logins: (None, HashMap::new()),
                rejected: HashMap::new(),
                force_refresh: Vec::new(),
                asked_renewal: HashMap::new(),
                view: Value::Null,
                view_at: 0.0,
                history: VecDeque::new(),
                jobs: HashMap::new(),
                renew_failed: Vec::new(),
            }),
            changed: Arc::new(Notify::new()),
            antigravity_wake: Arc::new(Notify::new()),
            refresh_wake: Arc::new(Notify::new()),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn panel_key(&self) -> String {
        self.lock().panel_key.clone()
    }

    pub fn owner(&self) -> policy::Owner {
        self.lock().owner.clone()
    }

    /// The owner changed their settings (page or `relay owner`): keep and report at once.
    /// If they cannot be saved, only the pauses among them take effect: a restart would
    /// bring the saved settings back, and those must never be less strict than they look.
    pub fn set_owner(&self, data: &Value) -> Result<policy::Owner, String> {
        let owner = policy::clean_owner(data);
        let written = {
            let mut st = self.lock();
            let mut saved = owner.to_json();
            saved["key"] = json!(st.panel_key);
            let written = config::write_json(&self.owner_path, &saved);
            match &written {
                Ok(()) => {
                    st.owner = owner.clone();
                    st.owner_stamp = stamp(&self.owner_path);
                }
                Err(_) => {
                    for p in &owner.paused {
                        if !st.owner.paused.contains(p) {
                            st.owner.paused.push(*p);
                        }
                    }
                }
            }
            written
        };
        self.changed.notify_one();
        written.map_err(|e| format!("The sharing settings could not be saved: {}", e.kind()))?;
        Ok(owner)
    }

    /// Picks up `owner.json` written by another process (`relay owner`).
    pub fn reload_owner(&self) {
        let now = stamp(&self.owner_path);
        let changed = {
            let st = self.lock();
            now != st.owner_stamp
        };
        if changed {
            let (owner, key, s) = load_owner(&self.owner_path, Some(self.panel_key()));
            let mut st = self.lock();
            let differs = st.owner != owner;
            st.owner = owner;
            st.panel_key = key;
            st.owner_stamp = s;
            drop(st);
            if differs {
                self.changed.notify_one();
            }
        }
    }

    pub fn set_view(&self, view: Value) {
        let (wake_antigravity, wake_refresh) = {
            let mut st = self.lock();
            let had_agy = st.view_at > 0.0 && st.view["providers"]["antigravity"].is_object();
            let has_agy = view["providers"]["antigravity"].is_object();
            let is_dup = |p: Provider, v: &Value| {
                v["providers"][p.as_str()]["state"].as_str() == Some("duplicate")
            };
            let promoted_antigravity =
                is_dup(Provider::Antigravity, &st.view) && !is_dup(Provider::Antigravity, &view);
            let promoted_any = self
                .providers
                .iter()
                .any(|&p| is_dup(p, &st.view) && !is_dup(p, &view));
            st.view = view;
            st.view_at = config::now();
            (
                (!had_agy && has_agy) || promoted_antigravity,
                (!had_agy && has_agy) || promoted_any,
            )
        };
        if wake_antigravity {
            self.antigravity_wake.notify_one();
        }
        if wake_refresh {
            self.refresh_wake.notify_one();
        }
    }

    /// True when the gateway turned this donor's provider off because another device started
    /// sharing the same account earlier.
    pub(crate) fn is_duplicate(&self, provider: Provider) -> bool {
        let state = self.lock();
        config::now() - state.view_at < 60.0
            && state.view["providers"][provider.as_str()]["state"].as_str() == Some("duplicate")
    }

    pub(crate) fn shares_antigravity(&self) -> bool {
        let state = self.lock();
        config::now() - state.view_at < 20.0 && state.view["providers"]["antigravity"].is_object()
    }

    pub(crate) fn antigravity_target(&self) -> &Target {
        &self.upstream[&Provider::Antigravity]
    }

    pub(crate) fn set_antigravity(&self, profile: crate::antigravity::Profile) {
        let mut st = self.lock();
        let read_at = profile.reading.read_at;
        let weekly = profile.reading.quota.gemini();
        st.antigravity = Some(profile);
        let p = Provider::Antigravity;
        if st
            .weekly_usage
            .get(&p)
            .is_none_or(|usage| usage.2 <= read_at)
        {
            match weekly.and_then(|q| q.secondary_pct.map(|pct| (pct, q.secondary_reset_at))) {
                Some((pct, reset)) => {
                    st.weekly_usage.insert(p, (pct, reset, read_at));
                }
                None => {
                    st.weekly_usage.remove(&p);
                }
            }
        }
        if st
            .primary_usage
            .get(&p)
            .is_none_or(|usage| usage.2 <= read_at)
        {
            match weekly.and_then(|q| q.primary_pct.map(|pct| (pct, q.primary_reset_at))) {
                Some((pct, reset)) => {
                    st.primary_usage.insert(p, (pct, reset, read_at));
                }
                None => {
                    st.primary_usage.remove(&p);
                }
            }
        }
        drop(st);
        self.changed.notify_one();
    }

    pub fn antigravity_usage(&self) -> Option<provider::antigravity::AntigravityUsageReading> {
        let profile = self.lock().antigravity.clone()?;
        let (login, project, identity) = self.logins.antigravity().ok()?;
        profile
            .accepts(&login, project.as_deref(), &identity)
            .then_some(profile.reading.clone())
    }

    /// Clears the cached login scan after in-place renewal so the renewed token is picked up
    /// immediately (and wakes the Antigravity poller without waiting for its 3-minute timer).
    pub(crate) fn request_refresh(&self, p: Provider, rejected: bool) {
        if rejected {
            let mut st = self.lock();
            if !st.force_refresh.contains(&p) {
                st.force_refresh.push(p);
            }
        }
        self.refresh_wake.notify_one();
    }

    pub(crate) fn take_rejection(&self, p: Provider) -> bool {
        let mut st = self.lock();
        let rejected = st.force_refresh.contains(&p);
        st.force_refresh.retain(|x| *x != p);
        rejected
    }

    pub(crate) fn login_renewed(&self, provider: Provider) {
        {
            let mut st = self.lock();
            st.logins.0 = None;
            st.rejected.remove(&provider);
        }
        if provider == Provider::Antigravity {
            self.antigravity_wake.notify_one();
        }
        self.changed.notify_one();
    }

    pub(crate) fn codex_usage(&self) -> Option<CodexUsageReading> {
        self.lock().codex_usage
    }

    pub(crate) fn set_codex_usage(&self, reading: CodexUsageReading) {
        let mut st = self.lock();
        st.codex_usage = Some(reading);
        let p = Provider::Codex;
        if st
            .weekly_usage
            .get(&p)
            .is_none_or(|usage| usage.2 <= reading.read_at)
        {
            match reading.quota.secondary_pct {
                Some(pct) => {
                    st.weekly_usage
                        .insert(p, (pct, reading.quota.secondary_reset_at, reading.read_at));
                }
                None => {
                    st.weekly_usage.remove(&p);
                }
            }
        }
        if st
            .primary_usage
            .get(&p)
            .is_none_or(|usage| usage.2 <= reading.read_at)
        {
            match reading.quota.primary_pct {
                Some(pct) => {
                    st.primary_usage
                        .insert(p, (pct, reading.quota.primary_reset_at, reading.read_at));
                }
                None => {
                    st.primary_usage.remove(&p);
                }
            }
        }
        drop(st);
        self.changed.notify_one();
    }

    pub fn set_renew_failed(&self, failed: Vec<Provider>) {
        let changed = {
            let mut st = self.lock();
            let changed = st.renew_failed != failed;
            st.renew_failed = failed;
            changed
        };
        if changed {
            self.changed.notify_one();
        }
    }

    /// The logins this device can serve. A login the provider rejected is left out until it
    /// changes on the device, so the gateway stops routing to it and starts again by itself.
    pub fn current_logins(&self) -> Vec<Provider> {
        let stale = {
            let st = self.lock();
            let ttl = if st.rejected.is_empty() { 30 } else { 5 };
            st.logins
                .0
                .is_none_or(|t| t.elapsed() > Duration::from_secs(ttl))
        };
        if stale {
            let found: HashMap<_, _> = self
                .providers
                .iter()
                .filter_map(|p| Some((*p, fingerprint(&self.logins.read(*p).ok()?.headers))))
                .collect();
            let mut back = Vec::new();
            let mut wake_antigravity = false;
            {
                let mut st = self.lock();
                if st.logins.1.get(&Provider::Antigravity) != found.get(&Provider::Antigravity) {
                    wake_antigravity = true;
                    if let Some(profile) = st.antigravity.as_ref() {
                        let still_same =
                            self.logins
                                .antigravity()
                                .is_ok_and(|(login, project, identity)| {
                                    profile.accepts(&login, project.as_deref(), &identity)
                                });
                        if !still_same {
                            st.antigravity = None;
                            st.weekly_usage.remove(&Provider::Antigravity);
                            st.primary_usage.remove(&Provider::Antigravity);
                        }
                    }
                }
                st.logins = (Some(Instant::now()), found.clone());
                let rejected: Vec<(Provider, String)> =
                    st.rejected.iter().map(|(p, m)| (*p, m.clone())).collect();
                for (p, mark) in rejected {
                    if found.get(&p) != Some(&mark) {
                        st.rejected.remove(&p);
                        if found.contains_key(&p) {
                            back.push(p);
                        }
                    }
                }
            }
            for p in back {
                crate::say(&format!(
                    "the {} login changed. Offering it again.",
                    p.name()
                ));
            }
            if wake_antigravity {
                self.antigravity_wake.notify_one();
            }
        }
        let st = self.lock();
        self.providers
            .iter()
            .copied()
            .filter(|p| st.logins.1.contains_key(p) && !st.rejected.contains_key(p))
            .collect()
    }

    /// Checks whether an explicitly selected login is readable and not rejected by the provider.
    /// For Antigravity, also requires a fresh catalog reading under the configured caps.
    pub(crate) fn circle_ready_at(
        &self,
        provider: Provider,
        stop_at_5h: f64,
        stop_at_week: f64,
    ) -> bool {
        let Ok(login) = self.logins.read(provider) else {
            return false;
        };
        let st = self.lock();
        if st
            .rejected
            .get(&provider)
            .is_some_and(|mark| *mark == fingerprint(&login.headers))
        {
            return false;
        }
        provider != Provider::Antigravity
            || st.antigravity.as_ref().is_some_and(|profile| {
                config::now() - profile.reading.read_at < provider::antigravity::FRESH_SECONDS
                    && profile.reading.quota.gemini().is_some_and(|q| {
                        q.primary_pct.is_some_and(|v| v < stop_at_5h)
                            && q.secondary_pct.is_some_and(|v| v < stop_at_week)
                    })
            })
    }

    pub(crate) fn is_rejected(&self, provider: Provider) -> bool {
        let Ok(login) = self.logins.read(provider) else {
            return false;
        };
        let mark = fingerprint(&login.headers);
        self.lock()
            .rejected
            .get(&provider)
            .is_some_and(|m| *m == mark)
    }

    pub(crate) fn renew_failed(&self, provider: Provider) -> bool {
        self.lock().renew_failed.contains(&provider)
    }

    fn fresh_reading(
        &self,
        provider: Provider,
        entry: Option<&(f64, Option<f64>, f64)>,
        now: f64,
    ) -> Option<(f64, Option<f64>, f64)> {
        let &(pct, reset, read) = entry?;
        let fresh = match provider {
            Provider::Codex => {
                self.codex_usage_target.is_none() || now - read <= CODEX_USAGE_FRESH_SECONDS
            }
            Provider::Antigravity => now - read <= provider::antigravity::FRESH_SECONDS,
            Provider::Claude => true,
        };
        (fresh && reset.is_none_or(|at| now < at)).then_some((pct, reset, read))
    }

    /// Checks whether this donor has hit either its 5-hour or weekly stop-at ceiling.
    pub(crate) fn limited_at(
        &self,
        provider: Provider,
        stop_at_5h: f64,
        stop_at_week: f64,
    ) -> Option<(&'static str, f64, f64)> {
        let now = config::now();
        let st = self.lock();
        if let Some((pct, _, _)) =
            self.fresh_reading(provider, st.primary_usage.get(&provider), now)
        {
            if donor_side::limited_locally(stop_at_5h, Some(pct)) {
                return Some(("5h", pct, stop_at_5h));
            }
        }
        if let Some((pct, _, _)) = self.fresh_reading(provider, st.weekly_usage.get(&provider), now)
        {
            if donor_side::limited_locally(stop_at_week, Some(pct)) {
                return Some(("week", pct, stop_at_week));
            }
        }
        None
    }

    /// Non-secret live quota snapshot for Circle account monitoring.
    pub(crate) fn quota_snapshot(&self, provider: Provider) -> Value {
        let now = config::now();
        if provider == Provider::Antigravity {
            if let Some(reading) = self.antigravity_usage() {
                let stale = now - reading.read_at >= provider::antigravity::FRESH_SECONDS;
                let gem = reading.quota.gemini();
                return json!({
                    "primary_pct": gem.and_then(|g| g.primary_pct),
                    "primary_reset_at": gem.and_then(|g| g.primary_reset_at),
                    "secondary_pct": gem.and_then(|g| g.secondary_pct),
                    "secondary_reset_at": gem.and_then(|g| g.secondary_reset_at),
                    "groups": reading.quota.groups,
                    "buckets": reading.quota.buckets,
                    "read_at": reading.read_at,
                    "stale": stale,
                });
            }
        }
        let st = self.lock();
        let p_raw = st.primary_usage.get(&provider).copied();
        let w_raw = st.weekly_usage.get(&provider).copied();
        let read_at = match (p_raw, w_raw) {
            (Some(a), Some(b)) => Some(a.2.max(b.2)),
            (Some(a), None) => Some(a.2),
            (None, Some(b)) => Some(b.2),
            (None, None) => None,
        };
        let Some(read_at) = read_at else {
            return Value::Null;
        };
        let fresh_limit = match provider {
            Provider::Codex => CODEX_USAGE_FRESH_SECONDS,
            Provider::Antigravity => provider::antigravity::FRESH_SECONDS,
            Provider::Claude => 3600.0,
        };
        let stale = provider != Provider::Claude
            && (provider != Provider::Codex || self.codex_usage_target.is_some())
            && now - read_at > fresh_limit;
        let active = |entry: Option<(f64, Option<f64>, f64)>| {
            entry
                .and_then(|(pct, reset, _)| reset.is_none_or(|at| now < at).then_some((pct, reset)))
        };
        let primary = active(p_raw);
        let secondary = active(w_raw);
        if primary.is_none() && secondary.is_none() {
            return Value::Null;
        }
        json!({
            "primary_pct": primary.map(|(pct, _)| pct),
            "primary_reset_at": primary.and_then(|(_, r)| r),
            "secondary_pct": secondary.map(|(pct, _)| pct),
            "secondary_reset_at": secondary.and_then(|(_, r)| r),
            "read_at": read_at,
            "stale": stale,
        })
    }

    /// The provider refused the login a request went out with (`mark`, its [`fingerprint`]).
    /// Stops offering that login until it changes, and asks the renewal loop, if one runs,
    /// for one early try. When the login was renewed while the request was on its way, the
    /// answer says nothing about the new token: it is read again, not refused.
    fn reject(&self, provider: Provider, mark: &str) {
        let current = self
            .logins
            .read(provider)
            .ok()
            .map(|l| fingerprint(&l.headers));
        let mut st = self.lock();
        st.logins.0 = None;
        let stale = current.is_some_and(|now| now != mark);
        let mut renew = false;
        if !stale {
            st.rejected.insert(provider, mark.to_string());
            renew = st
                .asked_renewal
                .get(&provider)
                .is_none_or(|at| at.elapsed() > EARLY_RENEWAL_EVERY);
            if renew {
                st.asked_renewal.insert(provider, Instant::now());
            }
        }
        drop(st);
        if renew {
            self.request_refresh(provider, true);
        }
        self.changed.notify_one();
    }

    /// What `status` carries for this donor.
    pub fn report(&self) -> (Vec<Provider>, u32, Value, Vec<Provider>) {
        let logins = self.current_logins();
        let st = self.lock();
        (
            logins,
            self.settings.slots,
            st.owner.to_json(),
            st.renew_failed.clone(),
        )
    }

    /// The owner page's state.
    pub fn page_state(&self) -> Value {
        let logins: Vec<&str> = self.current_logins().iter().map(|p| p.as_str()).collect();
        let st = self.lock();
        let history: Vec<Value> = st.history.iter().rev().cloned().collect();
        json!({
            "gateway": self.gateway,
            "logins": logins,
            "owner": st.owner.to_json(),
            "default_share": policy::consts::DEFAULT_OWNER_SHARE,
            "view": st.view,
            "view_age": if st.view_at > 0.0 { json!(provider::py_round(config::now() - st.view_at, 1)) } else { Value::Null },
            "history": history,
            "renew_failed": st.renew_failed.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
        })
    }

    /// For the tray: a login could not be renewed, and the admin paused sharing.
    pub(crate) fn alarms(&self) -> (bool, bool) {
        let st = self.lock();
        (!st.renew_failed.is_empty(), st.view["paused_by"] == "admin")
    }

    pub(crate) fn paused(&self, provider: Provider) -> bool {
        self.lock().owner.paused.contains(&provider)
            || self
                .default_donor
                .as_ref()
                .is_some_and(|d| d.paused(provider))
    }

    pub(crate) fn limited(&self, provider: Provider) -> bool {
        let now = config::now();
        let st = self.lock();
        let pct = st
            .weekly_usage
            .get(&provider)
            .and_then(|(pct, reset, read)| {
                let fresh = match provider {
                    Provider::Codex => {
                        self.codex_usage_target.is_none() || now - read <= CODEX_USAGE_FRESH_SECONDS
                    }
                    Provider::Antigravity => now - read <= provider::antigravity::FRESH_SECONDS,
                    Provider::Claude => true,
                };
                (fresh && reset.is_none_or(|at| now < at)).then_some(*pct)
            });
        donor_side::limited_locally(self.settings.stop_at, pct)
    }

    // --- Jobs from the socket ---------------------------------------------------------

    #[allow(clippy::too_many_arguments)] // the fields of one wire message
    pub async fn job(
        self: &Arc<Self>,
        out: Out,
        id: RequestId,
        provider: Provider,
        path: String,
        headers: Vec<(String, String)>,
        body_len: u64,
        rid: Option<String>,
    ) {
        let label = rid.unwrap_or_else(|| short(id));
        let asm = match BodyAssembler::new(id, body_len) {
            Ok(a) if self.lock().jobs.len() < MAX_JOBS && !self.lock().jobs.contains_key(&id) => a,
            _ => {
                let cancel = Control::Cancel {
                    id,
                    reason: "refused".into(),
                };
                link::send(&out, &cancel).await;
                return;
            }
        };
        let credit = Arc::new(Semaphore::new(WINDOW as usize));
        if body_len == 0 {
            self.lock().jobs.insert(
                id,
                Job {
                    pending: None,
                    credit: credit.clone(),
                    task: None,
                    label,
                },
            );
            self.start(out, id, provider, path, headers, Bytes::new(), credit);
        } else {
            self.lock().jobs.insert(
                id,
                Job {
                    pending: Some((asm, provider, path, headers)),
                    credit,
                    task: None,
                    label,
                },
            );
        }
    }

    /// A body frame of a job.
    pub async fn frame(self: &Arc<Self>, out: Out, id: RequestId, data: &[u8]) {
        let done = {
            let mut st = self.lock();
            let Some(job) = st.jobs.get_mut(&id) else {
                return;
            };
            let Some((asm, ..)) = job.pending.as_mut() else {
                return;
            };
            match asm.push(data) {
                Ok(Some(body)) => {
                    let (_, p, path, headers) = job.pending.take().expect("checked");
                    Some(Ok((p, path, headers, body, job.credit.clone())))
                }
                Ok(None) => None,
                Err(_) => {
                    st.jobs.remove(&id);
                    Some(Err(()))
                }
            }
        };
        match done {
            Some(Ok((p, path, headers, body, credit))) => {
                self.start(out, id, p, path, headers, Bytes::from(body), credit)
            }
            Some(Err(())) => {
                let cancel = Control::Cancel {
                    id,
                    reason: "bad body".into(),
                };
                link::send(&out, &cancel).await;
            }
            None => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn start(
        self: &Arc<Self>,
        out: Out,
        id: RequestId,
        provider: Provider,
        path: String,
        headers: Vec<(String, String)>,
        body: Bytes,
        credit: Arc<Semaphore>,
    ) {
        let me = self.clone();
        let label = self
            .lock()
            .jobs
            .get(&id)
            .map_or_else(|| short(id), |j| j.label.clone());
        let task = tokio::spawn(async move {
            let started = config::now();
            crate::say(&format!(
                "→ {}  {} request received, using this device's {} login",
                label,
                provider.name(),
                provider.name()
            ));
            let job = JobRun {
                donor: me.clone(),
                out: Output::Gateway(out),
                id,
                credit,
                label,
                spend: AtomicU8::new(NOT_SENT),
            };
            let status = job.serve(provider, &path, &headers, body).await;
            let mut st = me.lock();
            st.jobs.remove(&id);
            st.history.push_back(json!({
                "id": id.to_string(), "provider": provider.as_str(), "at": started,
                "seconds": provider::py_round(config::now() - started, 2), "status": status,
            }));
            while st.history.len() > 30 {
                st.history.pop_front();
            }
        });
        if let Some(job) = self.lock().jobs.get_mut(&id) {
            job.task = Some(task.abort_handle());
        }
    }

    /// The gateway acknowledged `bytes` of a job's stream.
    pub fn ack(&self, id: RequestId, bytes: u64) {
        let st = self.lock();
        if let Some(job) = st.jobs.get(&id) {
            let room = (WINDOW as usize).saturating_sub(job.credit.available_permits());
            job.credit.add_permits((bytes as usize).min(room));
        }
    }

    /// The gateway dropped a job: stop it, and the provider request with it.
    pub fn cancel(&self, id: RequestId) {
        if let Some(job) = self.lock().jobs.remove(&id) {
            job.credit.close();
            if let Some(t) = job.task {
                t.abort();
                crate::say(&format!("■ {}  cancelled", job.label));
            }
        }
    }

    /// The socket closed: every job stops (the gateway requeues or ends them).
    pub fn drop_all(&self) {
        let jobs: Vec<Job> = self.lock().jobs.drain().map(|(_, j)| j).collect();
        for job in jobs {
            job.credit.close();
            if let Some(t) = job.task {
                t.abort();
            }
        }
    }

    pub fn active(&self) -> usize {
        self.lock().jobs.len()
    }
}

fn short(id: RequestId) -> String {
    id.to_string()[..8].to_string()
}

fn stamp(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The owner's saved settings with the page key, as the file holds them. No file: the
/// defaults. A file that is there and unusable never means the defaults, since it may have
/// said "paused": every agent is paused until the person chooses again. A damaged file is
/// moved aside and the pause saved in its place. The bool: whether `path` may be written.
pub fn read_owner(path: &Path) -> (policy::Owner, Option<String>, bool) {
    let paused = || policy::clean_owner(&json!({ "paused": Provider::ALL }));
    match config::read_state::<Value>(path) {
        Ok(None) => (policy::Owner::default(), None, true),
        Ok(Some(data)) if data.is_object() => {
            let key = data
                .get("key")
                .and_then(Value::as_str)
                .filter(|k| k.len() >= 24)
                .map(String::from);
            (policy::clean_owner(&data), key, true)
        }
        Err(config::BadFile::Io(e)) => {
            crate::say(&format!(
                "! the sharing settings cannot be read ({}). Sharing is paused.",
                e.kind()
            ));
            (paused(), None, false)
        }
        Ok(Some(_)) | Err(config::BadFile::Corrupt) => {
            let owner = paused();
            let moved = config::quarantine(path).is_ok();
            if moved {
                let _ = config::write_json(path, &owner.to_json());
            }
            crate::say("! the sharing settings were damaged. Sharing is paused; choose them again and resume.");
            (owner, None, moved)
        }
    }
}

/// (settings, page key, file time). The key is made once and kept, so a bookmarked page
/// keeps working. No file time: the file could not be read, and is looked at again.
fn load_owner(
    path: &Path,
    known: Option<String>,
) -> (policy::Owner, String, Option<std::time::SystemTime>) {
    let (owner, key, usable) = read_owner(path);
    if let Some(key) = key {
        return (owner, key, stamp(path));
    }
    let key = known.unwrap_or_else(|| protocol::token_urlsafe(24));
    if !usable {
        return (owner, key, None);
    }
    let mut saved = owner.to_json();
    saved["key"] = json!(key);
    let _ = config::write_json(path, &saved);
    (owner, key, stamp(path))
}

/// Counts a served request off the async threads: it waits for its turn and for the disk.
fn record_served(d: &Donor, usage: Usage) {
    let paths = d.paths.clone();
    tokio::task::spawn_blocking(move || crate::usage::record_served(&paths, usage));
}

/// Gateway frames and peer streams share one provider execution path.
enum Output {
    Gateway(Out),
    Circle(tokio::sync::mpsc::Sender<link::Event>),
}

impl Donor {
    /// Use the same login, upstream request, filters and scanner on either transport.
    /// The circle owns this future, so dropping its stream drops the provider call.
    pub(crate) async fn serve_circle(
        self: &Arc<Self>,
        provider: Provider,
        path: &str,
        headers: &[(String, String)],
        body: Bytes,
        out: tokio::sync::mpsc::Sender<link::Event>,
    ) {
        let job = JobRun {
            donor: self.clone(),
            out: Output::Circle(out),
            id: RequestId::random(),
            credit: Arc::new(Semaphore::new(0)),
            label: protocol::new_request_id(),
            spend: AtomicU8::new(NOT_SENT),
        };
        job.serve(provider, path, headers, body).await;
    }
}

struct JobRun {
    donor: Arc<Donor>,
    out: Output,
    id: RequestId,
    credit: Arc<Semaphore>,
    label: String,
    /// How far the job got, as far as quota goes: [`NOT_SENT`], [`SENT`] or [`REFUSED`].
    spend: AtomicU8,
}

/// Nothing went to the provider yet.
const NOT_SENT: u8 = 0;
/// The request is out, and nothing says that it cost nothing.
const SENT: u8 = 1;
/// The provider answered with an error that means it did not run the model.
const REFUSED: u8 = 2;

/// On an answer's head inside this process, never on the wire: the job certainly spent no
/// quota, so a circle may take back what it reserved.
pub(crate) const UNSPENT: &str = "relay-unspent";

/// The statuses of a request the provider turned down rather than ran. A gateway timeout
/// (504, Cloudflare's 524) is not one: the model may have been running behind it.
fn costs_nothing(status: u16) -> bool {
    matches!(status, 400 | 401 | 403 | 404 | 413 | 422)
        || ((500..=599).contains(&status) && !matches!(status, 504 | 524))
}

/// Normalize a Codex 429 response: keep a valid `retry-after` header over body reset hints,
/// drop invalid `retry-after` values, and replace raw upstream error text with a generic body.
fn normalize_codex_429(meta: &mut Meta, raw: &[u8], now: f64) -> Vec<u8> {
    if let Some(delay) =
        policy::relay::retry_after_seconds(meta).or_else(|| upstream::codex_reset_delay(raw, now))
    {
        meta.insert("retry-after".into(), delay.to_string());
    } else {
        meta.remove("retry-after");
    }
    error_body("Codex rate limit reached", "usage_limit_reached")
}

impl JobRun {
    async fn send(&self, msg: Control) -> bool {
        match &self.out {
            Output::Gateway(out) => link::send(out, &msg).await,
            Output::Circle(out) => {
                let event = match msg {
                    Control::ResHead {
                        status, mut meta, ..
                    } => {
                        meta.remove(UNSPENT);
                        if status != 200 && self.spend.load(Relaxed) != SENT {
                            meta.insert(UNSPENT.into(), "1".into());
                        }
                        link::Event::Head { status, meta }
                    }
                    Control::ResEnd { usage, .. } => link::Event::End(usage),
                    Control::ResAbort { reason, .. } => link::Event::Abort(reason),
                    _ => return false,
                };
                out.send(event).await.is_ok()
            }
        }
    }

    /// Data within the window: each frame waits for its credit.
    async fn data(&self, data: &[u8]) -> bool {
        let out = match &self.out {
            Output::Gateway(out) => out,
            Output::Circle(out) => {
                for chunk in data.chunks(MAX_CHUNK) {
                    if out
                        .send(link::Event::Data(Bytes::copy_from_slice(chunk)))
                        .await
                        .is_err()
                    {
                        return false;
                    }
                }
                return true;
            }
        };
        for chunk in data.chunks(MAX_CHUNK) {
            let cost = frame::cost(chunk.len()) as u32;
            match self.credit.acquire_many(cost).await {
                Ok(p) => p.forget(),
                Err(_) => return false,
            }
            let Ok(f) = frame::encode(self.id, chunk) else {
                return false;
            };
            if out.send(Message::Binary(Bytes::from(f))).await.is_err() {
                return false;
            }
        }
        true
    }

    /// A whole answer: head, body, end.
    async fn answer(&self, status: u16, meta: Meta, body: &[u8]) -> u16 {
        let _ = self
            .send(Control::ResHead {
                id: self.id,
                status,
                meta,
            })
            .await
            && self.data(body).await
            && self
                .send(Control::ResEnd {
                    id: self.id,
                    usage: Usage::default(),
                    first_byte_ms: None,
                })
                .await;
        status
    }

    async fn refuse(&self, provider: Provider, decline: Decline) -> u16 {
        let mut meta = Meta::new();
        if let Some(r) = decline.reason() {
            meta.insert("relay-reason".into(), r.into());
        }
        let body = error_body(&decline.message(provider), decline.kind());
        self.answer(decline.status(), meta, &body).await
    }

    async fn serve(
        &self,
        provider: Provider,
        path: &str,
        headers: &[(String, String)],
        body: Bytes,
    ) -> u16 {
        let d = &self.donor;
        let name = provider.name();
        let id = self.label.clone();
        let circle_job = matches!(self.out, Output::Circle(_));
        if let Err(decline) = donor_side::check_job(
            provider,
            path,
            !circle_job && d.paused(provider),
            !circle_job && d.limited(provider),
        ) {
            crate::say(&match decline {
                Decline::Paused => format!("■ {id}  {name} is paused on this device. Declining."),
                Decline::StopAt => format!(
                    "■ weekly {name} usage past --stop-at {:.0}%. Declining.",
                    d.settings.stop_at
                ),
                _ => format!("✗ {id}  refused: not a relayed endpoint"),
            });
            return self.refuse(provider, decline).await;
        }
        let antigravity = provider == Provider::Antigravity;
        let (login, agy_project, agy_identity) = if antigravity {
            match d.logins.antigravity() {
                Ok((l, p, id)) => (l, p, Some(id)),
                Err(e) => {
                    crate::say(&format!("✗ cannot read the {name} login: {e}"));
                    d.lock().logins.0 = None; // report it missing at once
                    d.changed.notify_one();
                    let mut meta = Meta::new();
                    meta.insert("relay-reason".into(), "login_unavailable".into());
                    return self
                        .answer(
                            503,
                            meta,
                            &error_body("Donor login unavailable", "api_error"),
                        )
                        .await;
                }
            }
        } else {
            match d.logins.read(provider) {
                Ok(l) => (l, None, None),
                Err(e) => {
                    crate::say(&format!("✗ cannot read the {name} login: {e}"));
                    d.lock().logins.0 = None; // report it missing at once
                    d.changed.notify_one();
                    let mut meta = Meta::new();
                    meta.insert("relay-reason".into(), "login_unavailable".into());
                    return self
                        .answer(
                            503,
                            meta,
                            &error_body("Donor login unavailable", "api_error"),
                        )
                        .await;
                }
            }
        };
        if let Err(decline) = donor_side::check_body(provider, &body) {
            crate::say(&format!("✗ {id}  refused: {}", decline.message(provider)));
            return self.refuse(provider, decline).await;
        }
        let (path, send_headers, body) = if antigravity {
            let identity = agy_identity.as_ref().expect("antigravity identity");
            let profile = {
                let st = d.lock();
                st.antigravity
                    .as_ref()
                    .filter(|profile| {
                        profile.accepts(&login, agy_project.as_deref(), identity)
                            && config::now() - profile.reading.read_at
                                < provider::antigravity::FRESH_SECONDS
                    })
                    .cloned()
            };
            let Some(profile) = profile else {
                d.antigravity_wake.notify_one();
                let mut meta = Meta::new();
                meta.insert("relay-reason".into(), "unreachable".into());
                return self
                    .answer(
                        502,
                        meta,
                        &error_body("This Antigravity login has no current quota", "api_error"),
                    )
                    .await;
            };
            if !profile.token_matches(&login) {
                // Same account with a rotated access token: continue serving, refresh in background.
                d.antigravity_wake.notify_one();
            }
            match profile.request(path, &body, headers.header("x-relay-max-effort")) {
                Ok((path, body)) => (path, login.headers.clone(), body),
                Err(crate::antigravity::RequestError::ModelUnavailable) => {
                    let mut meta = Meta::new();
                    meta.insert("content-type".into(), "application/json".into());
                    let raw = json!({"error":{"code":404,"status":"NOT_FOUND","message":"Requested Gemini model is not available on this donor"}})
                        .to_string()
                        .into_bytes();
                    return self.answer(404, meta, &raw).await;
                }
                Err(crate::antigravity::RequestError::Invalid) => {
                    let mut meta = Meta::new();
                    meta.insert("content-type".into(), "application/json".into());
                    let raw = json!({"error":{"code":400,"status":"INVALID_ARGUMENT","message":"Invalid Antigravity request"}})
                        .to_string()
                        .into_bytes();
                    return self.answer(400, meta, &raw).await;
                }
            }
        } else {
            (
                path,
                donor_side::provider_headers(provider, headers, &login.headers),
                body,
            )
        };
        let target = &d.upstream[&provider];
        let started = Instant::now();
        self.spend.store(SENT, Relaxed);
        let resp = tokio::time::timeout(
            UPSTREAM_TIMEOUT,
            net::request(target, "POST", path, &send_headers, body),
        )
        .await;
        let mut resp = match resp {
            Ok(Ok(r)) => r,
            _ => {
                crate::say(&format!("✗ {id}  could not reach the {name} provider"));
                let mut meta = Meta::new();
                meta.insert("relay-reason".into(), "unreachable".into());
                return self
                    .answer(
                        502,
                        meta,
                        &error_body("Donor could not reach the provider", "api_error"),
                    )
                    .await;
            }
        };
        let mut meta = provider::meta_from_headers(
            provider,
            resp.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())),
        );
        if policy::routing::provider_failure(resp.status, &meta) {
            // An outage says nothing about this login, even if it carries stale quota headers.
            meta.insert("relay-reason".into(), "upstream_error".into());
        } else {
            let quota = provider::quota_from_meta(provider, &meta);
            let primary_pct = quota.as_ref().and_then(|q| q.primary_pct);
            let primary_reset = quota
                .as_ref()
                .and_then(|q| q.primary_reset_at)
                .filter(|at| *at > 0.0);
            let weekly_pct = provider::weekly_pct(provider, &meta);
            let weekly_reset = quota
                .as_ref()
                .and_then(|q| q.secondary_reset_at)
                .filter(|at| *at > 0.0);
            if primary_pct.is_some() || weekly_pct.is_some() {
                let now = config::now();
                let mut st = d.lock();
                if let Some(pct) = primary_pct {
                    let usage = st.primary_usage.entry(provider).or_default();
                    let previous_reset = usage.1.filter(|at| *at > now);
                    *usage = (pct, primary_reset.or(previous_reset), now);
                }
                if let Some(pct) = weekly_pct {
                    let usage = st.weekly_usage.entry(provider).or_default();
                    let previous_reset = usage.1.filter(|at| *at > now);
                    *usage = (pct, weekly_reset.or(previous_reset), now);
                }
            }
        }
        if resp.status != 200 {
            if costs_nothing(resp.status) {
                self.spend.store(REFUSED, Relaxed);
            }
            let raw = if antigravity {
                meta.insert("content-type".into(), "application/json".into());
                let kind = match resp.status {
                    400 => "INVALID_ARGUMENT",
                    401 => "UNAUTHENTICATED",
                    403 => "PERMISSION_DENIED",
                    404 => "NOT_FOUND",
                    429 => "RESOURCE_EXHAUSTED",
                    _ => "UNAVAILABLE",
                };
                json!({"error":{"code":resp.status,"status":kind,"message":"Antigravity refused the request"}}).to_string().into_bytes()
            } else {
                let raw = tokio::time::timeout(
                    UPSTREAM_TIMEOUT,
                    resp.read_limited(provider::ERROR_BODY_LIMIT),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
                if provider == Provider::Codex && resp.status == 429 {
                    normalize_codex_429(&mut meta, &raw, config::now())
                } else {
                    let secrets: Vec<&str> = login.secrets.iter().map(String::as_str).collect();
                    provider::redact(&raw, &secrets)
                }
            };
            match resp.status {
                429 => {
                    meta.insert("relay-reason".into(), "upstream_limit".into());
                    crate::say(&format!("! {name} provider answered 429"));
                }
                401 => {
                    // The gateway sends this request to another donor; this one stops
                    // offering the login.
                    meta.insert("relay-reason".into(), "login_rejected".into());
                    d.reject(provider, &fingerprint(&login.headers));
                    crate::say(&format!("✗ provider rejected the {name} login. Open {name} once on this device to refresh it."));
                }
                s => crate::say(&format!("! {name} provider answered {s}")),
            }
            return self.answer(resp.status, meta, &raw).await;
        }
        if antigravity && path == "/v1internal:generateContent" {
            const LIMIT: usize = provider::UsageScanner::LIMIT;
            let body = tokio::time::timeout(UPSTREAM_TIMEOUT, resp.read_limited(LIMIT + 1))
                .await
                .ok()
                .and_then(Result::ok)
                .filter(|raw| raw.len() <= LIMIT)
                .and_then(|raw| crate::antigravity::unwrap(&raw).ok());
            let Some(body) = body else {
                return self
                    .answer(
                        502,
                        Meta::new(),
                        &error_body("Invalid Antigravity response", "api_error"),
                    )
                    .await;
            };
            let mut scanner = UsageScanner::new(provider);
            scanner.parse_json(&body);
            if scanner.failed() {
                meta.insert("relay-reason".into(), "upstream_error".into());
                return self.answer(502, meta, &body).await;
            }
            let (input, cached, output) = scanner.tokens();
            let usage = Usage {
                input: input.max(0) as u64,
                cached: cached.max(0) as u64,
                output: output.max(0) as u64,
            };
            meta.entry("content-type".into())
                .or_insert_with(|| "application/json".into());
            if self
                .send(Control::ResHead {
                    id: self.id,
                    status: 200,
                    meta,
                })
                .await
                && self.data(&body).await
            {
                self.send(Control::ResEnd {
                    id: self.id,
                    usage,
                    first_byte_ms: Some(started.elapsed().as_millis() as u64),
                })
                .await;
                record_served(d, usage);
            }
            return 200;
        }
        let streaming = provider::streams(provider, path, &meta["content-type"]);
        if !self
            .send(Control::ResHead {
                id: self.id,
                status: 200,
                meta,
            })
            .await
        {
            return 200;
        }
        let mut scanner = UsageScanner::new(provider);
        let mut first: Option<Duration> = None;
        let mut bytes = 0usize;
        let mut events = crate::antigravity::Stream::default();
        loop {
            match tokio::time::timeout(UPSTREAM_TIMEOUT, resp.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    first.get_or_insert_with(|| started.elapsed());
                    bytes += chunk.len();
                    if antigravity {
                        let Ok(unwrapped) = events.feed(&chunk) else {
                            self.send(Control::ResAbort {
                                id: self.id,
                                reason: "upstream_broke".into(),
                            })
                            .await;
                            return 200;
                        };
                        for event in unwrapped {
                            scanner.feed(&event);
                            if !self.data(&event).await {
                                return 200;
                            }
                        }
                    } else {
                        scanner.feed(&chunk);
                        if !self.data(&chunk).await {
                            return 200;
                        }
                    }
                    if streaming && scanner.failed() {
                        break;
                    }
                }
                Ok(Ok(None)) => {
                    if antigravity {
                        match events.finish() {
                            Ok(Some(event)) => {
                                scanner.feed(&event);
                                if !self.data(&event).await {
                                    return 200;
                                }
                            }
                            Ok(None) => {}
                            Err(_) => {
                                self.send(Control::ResAbort {
                                    id: self.id,
                                    reason: "upstream_broke".into(),
                                })
                                .await;
                                return 200;
                            }
                        }
                    }
                    break;
                }
                _ => {
                    crate::say(&format!("✗ {id}  transport error"));
                    self.send(Control::ResAbort {
                        id: self.id,
                        reason: "upstream_broke".into(),
                    })
                    .await;
                    return 200;
                }
            }
        }
        if streaming && !scanner.finished() {
            let reason = if scanner.failed() {
                "upstream_error"
            } else {
                "stream_truncated"
            };
            self.send(Control::ResAbort {
                id: self.id,
                reason: reason.into(),
            })
            .await;
            return 502;
        }
        let (input, cached, output) = scanner.tokens();
        let usage = Usage {
            input: input.max(0) as u64,
            cached: cached.max(0) as u64,
            output: output.max(0) as u64,
        };
        self.send(Control::ResEnd {
            id: self.id,
            usage,
            first_byte_ms: first.map(|f| f.as_millis() as u64),
        })
        .await;
        record_served(d, usage);
        let pct = d.lock().weekly_usage.get(&provider).map(|usage| usage.0);
        crate::say(&format!(
            "✓ {id}  {name}  first token {}  total {:.1}s  {:.0} KB{}",
            first.map_or("-".into(), |f| format!("{:.1}s", f.as_secs_f64())),
            started.elapsed().as_secs_f64(),
            bytes as f64 / 1024.0,
            pct.map_or(String::new(), |p| format!("  weekly {p:.0}%"))
        ));
        200
    }
}

pub fn error_body(message: &str, kind: &str) -> Vec<u8> {
    json!({"type": "error", "error": {"message": message, "type": kind}})
        .to_string()
        .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn logins(dir: &std::path::Path) -> Logins {
        Logins {
            codex_home: dir.join("codex"),
            antigravity_dir: dir.join("antigravity"),
            claude_dir: dir.join("claude"),
            claude_json: dir.join("claude").join(".claude.json"),
            items: None,
        }
    }

    #[test]
    fn the_local_weekly_stop_expires_at_the_reported_reset() {
        let dir = tempfile::tempdir().unwrap();
        let d = Donor::new(
            Paths {
                home: dir.path().to_owned(),
            },
            "http://127.0.0.1:1".into(),
            logins(dir.path()),
            Settings {
                slots: 1,
                stop_at: 90.0,
            },
        )
        .unwrap();
        let now = config::now();
        d.lock()
            .weekly_usage
            .insert(Provider::Codex, (95.0, Some(now + 60.0), now));
        assert!(d.limited(Provider::Codex));
        d.lock()
            .weekly_usage
            .insert(Provider::Codex, (95.0, Some(now - 1.0), now));
        assert!(!d.limited(Provider::Codex));
        d.lock()
            .weekly_usage
            .insert(Provider::Codex, (95.0, None, now));
        assert!(d.limited(Provider::Codex));
    }

    #[test]
    fn logins_read_from_files_only_where_told() {
        let dir = tempfile::tempdir().unwrap();
        let l = logins(dir.path());
        assert!(l.read(Provider::Codex).is_err());
        std::fs::create_dir_all(dir.path().join("codex")).unwrap();
        std::fs::write(
            l.file(Provider::Codex),
            r#"{"tokens":{"access_token":"access-token-123456","account_id":"acct","refresh_token":"refresh-123456789"}}"#,
        )
        .unwrap();
        let got = l.read(Provider::Codex).unwrap();
        assert_eq!(got.headers[0].1, "Bearer access-token-123456");
        assert_eq!(got.headers[1], ("ChatGPT-Account-ID".into(), "acct".into()));
        assert!(got.secrets.contains(&"refresh-123456789".to_string()));
        assert!(!got.secrets.contains(&"acct".to_string()));
        assert_eq!(got.expires, None);

        std::fs::create_dir_all(dir.path().join("claude")).unwrap();
        let past = (config::now() - 10.0) * 1000.0;
        std::fs::write(
            l.file(Provider::Claude),
            json!({"claudeAiOauth": {"accessToken": "sk-ant-oat-xyz-123", "expiresAt": past}})
                .to_string(),
        )
        .unwrap();
        assert!(l.read(Provider::Claude).unwrap_err().contains("expired"));
        assert!(l.expiry(Provider::Claude).is_some());
        assert_eq!(
            l.available().keys().copied().collect::<Vec<_>>(),
            vec![Provider::Codex]
        );
    }

    /// macOS: Claude Code's login from its keychain item before its file, Codex's from its
    /// file before its item, in a throwaway keychain under test service names.
    #[cfg(target_os = "macos")]
    #[test]
    fn logins_read_from_the_keychain() {
        let t = crate::keychain::tests::Throwaway::new();
        let dir = tempfile::tempdir().unwrap();
        let mut l = logins(dir.path());
        let codex_item = (
            "Agent Relay test Codex Auth".to_string(),
            "cli|0123456789abcdef".to_string(),
        );
        l.items = Some(LoginItems {
            keychain: t.kc.clone(),
            claude: "Agent Relay test Claude Code-credentials".into(),
            codex: codex_item.clone(),
        });
        assert!(l.read(Provider::Claude).unwrap_err().contains("NotFound"));
        let later = (config::now() + 3600.0) * 1000.0;
        let login =
            json!({"claudeAiOauth": {"accessToken": "sk-ant-oat-keychain-1", "expiresAt": later}});
        // Claude Code writes its item as hex through `security -X`; `-w` prints it as text.
        t.kc.set(
            "Agent Relay test Claude Code-credentials",
            "someone",
            "x",
            login.to_string().as_bytes(),
        )
        .unwrap();
        crate::keychain::forget_reads();
        std::fs::create_dir_all(dir.path().join("claude")).unwrap();
        std::fs::write(
            l.file(Provider::Claude),
            json!({"claudeAiOauth": {"accessToken": "sk-ant-oat-file-2"}}).to_string(),
        )
        .unwrap();
        let got = l.read(Provider::Claude).unwrap();
        assert_eq!(got.headers[0].1, "Bearer sk-ant-oat-keychain-1");
        assert_eq!(l.expiry(Provider::Claude), Some(later / 1000.0));

        let codex = json!({"tokens": {"access_token": "codex-keychain-123", "account_id": "a"}});
        t.kc.set(
            &codex_item.0,
            &codex_item.1,
            "x",
            codex.to_string().as_bytes(),
        )
        .unwrap();
        crate::keychain::forget_reads();
        assert_eq!(
            l.read(Provider::Codex).unwrap().headers[0].1,
            "Bearer codex-keychain-123"
        );
        std::fs::create_dir_all(dir.path().join("codex")).unwrap();
        std::fs::write(
            l.file(Provider::Codex),
            json!({"tokens": {"access_token": "codex-file-456"}}).to_string(),
        )
        .unwrap();
        assert_eq!(
            l.read(Provider::Codex).unwrap().headers[0].1,
            "Bearer codex-file-456"
        );

        // Antigravity primary login: go-keyring writes `-s gemini -a antigravity` with a
        // `go-keyring-base64:` payload. Use the primary path so `antigravity_primary()` is true;
        // skip only if this developer machine has a real token file at that path.
        l.antigravity_dir = config::home_dir().join(".gemini/antigravity-cli");
        if !l.file(Provider::Antigravity).is_file() {
            use base64::Engine as _;
            let agy = json!({
                "auth_method": "consumer",
                "id_token_email": "ada@example.invalid",
                "token": {"access_token": "ya29.antigravity-keychain-1", "expiry": "2099-01-01T00:00:00Z"}
            });
            let encoded = format!(
                "go-keyring-base64:{}",
                base64::engine::general_purpose::STANDARD.encode(agy.to_string().as_bytes())
            );
            t.kc.set(
                ANTIGRAVITY_KEYCHAIN.0,
                ANTIGRAVITY_KEYCHAIN.1,
                "x",
                encoded.as_bytes(),
            )
            .unwrap();
            crate::keychain::forget_reads();
            assert!(l.has_credential_source(Provider::Antigravity));
            assert_eq!(
                l.finder_identity(Provider::Antigravity).email.as_deref(),
                Some("ada@example.invalid")
            );
            assert_eq!(
                l.read(Provider::Antigravity).unwrap().headers[0].1,
                "Bearer ya29.antigravity-keychain-1"
            );
        }
    }

    #[test]
    fn antigravity_keychain_service_and_account_match_go_keyring() {
        assert_eq!(ANTIGRAVITY_KEYCHAIN, ("gemini", "antigravity"));
    }

    #[test]
    fn jwt_expiry() {
        use base64::Engine as _;
        let b = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let token = format!(
            "{}.{}.sig",
            b.encode(b"{\"alg\":\"none\"}"),
            b.encode(b"{\"exp\":1700000000}")
        );
        assert_eq!(jwt_exp(&token), Some(1_700_000_000.0));
        assert_eq!(jwt_exp("not-a-jwt"), None);
    }

    /// A JWT as the CLIs store it: header, claims, signature (never checked here).
    fn jwt(claims: Value) -> String {
        use base64::Engine as _;
        let b64 = |v: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v);
        format!(
            "{}.{}.{}",
            b64(br#"{"alg":"RS256","typ":"JWT"}"#),
            b64(claims.to_string().as_bytes()),
            b64(b"not-a-real-signature")
        )
    }

    /// The files of two signed-in agents with made-up accounts, shaped as Codex 0.170 and
    /// Claude Code 2.1 write them.
    fn signed_in(l: &Logins) {
        std::fs::create_dir_all(&l.codex_home).unwrap();
        std::fs::create_dir_all(&l.claude_dir).unwrap();
        let id_token = jwt(json!({
            "iss": "https://auth.openai.com", "aud": ["app_test"], "exp": 1_900_000_000,
            "email": "riya.codex@example.com", "email_verified": true,
            "https://api.openai.com/auth": {"chatgpt_plan_type": "plus", "chatgpt_account_id": "acct-1",
                                            "chatgpt_user_id": "user-1"},
        }));
        std::fs::write(
            l.file(Provider::Codex),
            json!({"OPENAI_API_KEY": null, "tokens": {"id_token": id_token,
                   "access_token": jwt(json!({"exp": 1_900_000_000})), "refresh_token": "rt-test-0123456789",
                   "account_id": "acct-1"}, "last_refresh": "2026-11-20T10:00:00Z"})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            l.file(Provider::Claude),
            json!({"claudeAiOauth": {"accessToken": "sk-ant-oat01-test-0123456789",
                   "refreshToken": "sk-ant-ort01-test-0123456789", "expiresAt": (config::now() + 3600.0) * 1000.0,
                   "scopes": ["user:inference", "user:profile"], "subscriptionType": "max",
                   "rateLimitTier": "default_claude_max_20x"}})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            &l.claude_json,
            json!({"numStartups": 12, "projects": {"/home/riya/code": {"allowedTools": []}},
                   "oauthAccount": {"accountUuid": "00000000-0000-4000-8000-000000000001",
                                    "emailAddress": "riya.claude@example.com",
                                    "organizationUuid": "00000000-0000-4000-8000-000000000002",
                                    "organizationName": "riya.claude@example.com's Organization",
                                    "displayName": "Riya", "billingType": "stripe_subscription"}})
            .to_string(),
        )
        .unwrap();
    }

    #[test]
    fn identity_comes_from_the_agents_own_files() {
        let dir = tempfile::tempdir().unwrap();
        let l = logins(dir.path());
        assert!(l.identity(Provider::Codex).is_empty());
        assert!(l.identity(Provider::Claude).is_empty());
        assert_eq!(l.identity(Provider::Claude).label(), None);

        signed_in(&l);
        let codex = l.identity(Provider::Codex);
        assert_eq!(codex.email.as_deref(), Some("riya.codex@example.com"));
        assert_eq!(codex.plan.as_deref(), Some("ChatGPT Plus"));
        let claude = l.identity(Provider::Claude);
        assert_eq!(
            claude.label().as_deref(),
            Some("riya.claude@example.com · Claude Max 20x"),
            "the plan from the login when the settings file has none"
        );
        assert_eq!(format!("{claude:?}"), "Identity([redacted])");

        // The plan name Claude Code saved wins; a legacy .config.json wins over .claude.json.
        let config = |email: &str, plan: &str| {
            json!({"oauthAccount": {"emailAddress": email, "planDisplayName": plan}}).to_string()
        };
        std::fs::write(&l.claude_json, config("riya.claude@example.com", "Pro")).unwrap();
        assert_eq!(
            l.identity(Provider::Claude).plan.as_deref(),
            Some("Claude Pro")
        );
        std::fs::write(
            l.claude_dir.join(".config.json"),
            config("old@example.com", "Claude Team"),
        )
        .unwrap();
        assert_eq!(
            l.identity(Provider::Claude).label().as_deref(),
            Some("old@example.com · Claude Team")
        );
        std::fs::write(l.claude_dir.join(".config.json"), "").unwrap();
        assert_eq!(
            l.identity(Provider::Claude).email.as_deref(),
            Some("riya.claude@example.com"),
            "an empty legacy file is not read"
        );

        // Unreadable or odd values show nothing rather than something wrong.
        std::fs::write(&l.claude_json, "{not json").unwrap();
        std::fs::write(
            l.file(Provider::Claude),
            r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat01-x"}}"#,
        )
        .unwrap();
        assert!(l.identity(Provider::Claude).is_empty());
        std::fs::write(
            &l.claude_json,
            json!({"oauthAccount": {"emailAddress": "not an email", "planDisplayName": "x\u{7}y"}})
                .to_string(),
        )
        .unwrap();
        assert!(l.identity(Provider::Claude).is_empty());
        // An API-key Codex login has no account; an id_token that is not a JWT neither.
        std::fs::write(
            l.file(Provider::Codex),
            r#"{"OPENAI_API_KEY":"sk-test","tokens":null}"#,
        )
        .unwrap();
        assert!(l.identity(Provider::Codex).is_empty());
        std::fs::write(
            l.file(Provider::Codex),
            r#"{"tokens":{"id_token":"garbage","access_token":"a"}}"#,
        )
        .unwrap();
        assert!(l.identity(Provider::Codex).is_empty());

        assert_eq!(plan_words("pro_lite").as_deref(), Some("Pro Lite"));
        assert_eq!(plan_words("unknown"), None);
        assert_eq!(plan_words("a b"), None);
        assert_eq!(
            claude_plan(&json!({"subscriptionType": "team"})).as_deref(),
            Some("Claude Team")
        );
    }

    /// The account's email is for the person on this device: what the app sends the gateway
    /// (`status`, the owner page) never holds it, and an error report that quotes it loses it.
    #[tokio::test]
    async fn legacy_status_and_owner_page_omit_email_and_error_reports_scrub_it() {
        let dir = tempfile::tempdir().unwrap();
        let l = logins(dir.path());
        signed_in(&l);
        let emails = ["riya.codex@example.com", "riya.claude@example.com"];
        assert!(emails.iter().all(|e| {
            let ids = [l.identity(Provider::Codex), l.identity(Provider::Claude)];
            ids.iter().any(|i| i.email.as_deref() == Some(*e))
        }));
        let d = Donor::new(
            Paths {
                home: dir.path().join("app"),
            },
            "http://127.0.0.1:9".into(),
            l.clone(),
            Settings {
                slots: 1,
                stop_at: 100.0,
            },
        )
        .unwrap();
        let (logins, slots, owner, renew_failed) = d.report();
        assert_eq!(logins.len(), 2);
        let status = Control::Status {
            logins,
            slots,
            owner,
            version: "0.0.0".into(),
            share: true,
            renew_failed,
            pool: true,
            accounts: Vec::new(),
        }
        .encode();
        let page = d.page_state().to_string();
        let mut event = json!({
            "message": format!("could not read the login of {}", emails[1]),
            "extra": {"account": emails[0]},
            "breadcrumbs": [{"message": format!("signed in as {}", emails[1])}],
        });
        provider::scrub::scrub_event(&mut event, &[]);
        let event = event.to_string();
        for e in emails {
            assert!(!status.contains(e), "{status}");
            assert!(!page.contains(e), "{page}");
            assert!(!event.contains(e), "{event}");
        }
        assert!(!status.contains('@') && !page.contains('@'));
    }

    #[tokio::test]
    async fn a_rejected_login_is_offered_again_once_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        let l = logins(dir.path());
        std::fs::create_dir_all(&l.codex_home).unwrap();
        std::fs::write(
            l.file(Provider::Codex),
            r#"{"tokens":{"access_token":"first-login-123456"}}"#,
        )
        .unwrap();
        let paths = Paths {
            home: dir.path().join("app"),
        };
        let d = Donor::new(
            paths,
            "http://127.0.0.1:9".into(),
            l.clone(),
            Settings {
                slots: 1,
                stop_at: 100.0,
            },
        )
        .unwrap();
        assert_eq!(d.current_logins(), vec![Provider::Codex]);
        let mark = |l: &Logins| fingerprint(&l.read(Provider::Codex).unwrap().headers);
        let first = mark(&l);
        d.reject(Provider::Codex, &first);
        assert!(d.current_logins().is_empty());
        assert!(d.take_rejection(Provider::Codex), "one early renewal");
        d.reject(Provider::Codex, &first);
        assert!(!d.take_rejection(Provider::Codex), "and no storm of them");
        std::fs::write(
            l.file(Provider::Codex),
            r#"{"tokens":{"access_token":"renewed-login-123456"}}"#,
        )
        .unwrap();
        d.lock().logins.0 = None;
        assert_eq!(d.current_logins(), vec![Provider::Codex]);

        // A 401 for the old token, answered after the renewal, says nothing about the new one.
        d.reject(Provider::Codex, &first);
        assert_eq!(d.current_logins(), vec![Provider::Codex]);
        assert!(!d.is_rejected(Provider::Codex));
        d.reject(Provider::Codex, &mark(&l));
        assert!(d.current_logins().is_empty());
    }

    #[test]
    fn unusable_owner_settings_pause_sharing_and_failed_saves_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().join("app"),
        };
        let open = || {
            Donor::new(
                paths.clone(),
                "http://127.0.0.1:9".into(),
                logins(dir.path()),
                Settings {
                    slots: 1,
                    stop_at: 100.0,
                },
            )
            .unwrap()
        };
        let d = open();
        let key = d.panel_key();
        assert!(d.owner().paused.is_empty(), "no file: the defaults");
        std::fs::write(paths.owner(), b"{\"paused\": [\"cla").unwrap();
        d.lock().owner_stamp = None;
        d.reload_owner();
        assert_eq!(d.owner().paused.len(), Provider::ALL.len());
        assert_eq!(d.panel_key(), key, "the page's link keeps working");
        assert_eq!(open().owner().paused.len(), 3, "and after a restart");
        let kept = std::fs::read_dir(&paths.home)
            .unwrap()
            .filter_map(|e| e.unwrap().file_name().into_string().ok())
            .filter(|n| n.starts_with("owner.json.corrupt-"))
            .count();
        assert_eq!(kept, 1, "the damaged file is kept aside");

        d.set_owner(&json!({"paused": []})).unwrap();
        assert!(d.owner().paused.is_empty());
        // A folder in the file's place: the save fails, and only the pause counts.
        std::fs::remove_file(paths.owner()).unwrap();
        std::fs::create_dir_all(paths.owner().join("x")).unwrap();
        assert!(d
            .set_owner(&json!({"paused": ["claude"], "shares": {"codex": {"5h": 90}}}))
            .is_err());
        assert_eq!(d.owner().paused, vec![Provider::Claude]);
        assert!(d.owner().shares.is_empty());
    }

    #[test]
    fn codex_429_prefers_retry_after_header_and_scrubs_raw_body() {
        let raw = br#"{"error":{"type":"usage_limit_reached","message":"org_secret_email@example.com hit limit","resets_in_seconds":300}}"#;
        let mut meta = Meta::from([("retry-after".into(), "45".into())]);
        let body = normalize_codex_429(&mut meta, raw, 1_000.0);
        assert_eq!(meta.get("retry-after").map(String::as_str), Some("45"));
        let text = String::from_utf8(body).unwrap();
        assert!(!text.contains("org_secret_email@example.com"));
        assert!(text.contains("usage_limit_reached"));

        // Invalid header falls back to bounded resets_in_seconds from the body.
        let mut bad_meta = Meta::from([("retry-after".into(), "not-a-number".into())]);
        let _ = normalize_codex_429(&mut bad_meta, raw, 1_000.0);
        assert_eq!(bad_meta.get("retry-after").map(String::as_str), Some("300"));

        // Invalid header and no valid body delay clears retry-after completely.
        let mut no_delay = Meta::from([("retry-after".into(), "-5".into())]);
        let _ = normalize_codex_429(&mut no_delay, br#"{"error":{"type":"other"}}"#, 1_000.0);
        assert!(!no_delay.contains_key("retry-after"));
    }

    /// Gateway-direct exports exactly one access token. Refresh tokens, ID tokens, API keys
    /// and the OAuth objects never reach the wire, whatever else the login file holds.
    #[test]
    fn hosted_token_exports_only_the_access_token() {
        let dir = tempfile::tempdir().unwrap();
        let l = logins(dir.path());
        let exp = config::now() as i64 + 3600;
        let id_token = jwt(json!({
            "email": "ada@example.invalid",
            "https://api.openai.com/auth": {"chatgpt_user_id": "user-canary", "chatgpt_plan_type": "plus"},
            "canary": "ID-TOKEN-CANARY"
        }));
        let access = jwt(json!({"exp": exp, "scope": "codex"}));
        std::fs::create_dir_all(dir.path().join("codex")).unwrap();
        std::fs::write(
            l.file(Provider::Codex),
            json!({"OPENAI_API_KEY": "sk-API-KEY-CANARY-0123456789",
                   "tokens": {"access_token": access, "id_token": id_token,
                              "refresh_token": "REFRESH-TOKEN-CANARY-codex", "account_id": "acct-1"}})
            .to_string(),
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("claude")).unwrap();
        std::fs::write(
            l.file(Provider::Claude),
            json!({"claudeAiOauth": {"accessToken": "sk-ant-oat01-access-claude",
                   "refreshToken": "REFRESH-TOKEN-CANARY-claude", "expiresAt": exp * 1000,
                   "scopes": ["user:inference"], "subscriptionType": "max"}})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            &l.claude_json,
            json!({"oauthAccount": {"emailAddress": "ada@example.invalid", "accountUuid": "uuid-1"}})
                .to_string(),
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("antigravity")).unwrap();
        std::fs::write(
            l.file(Provider::Antigravity),
            json!({"auth_method": "consumer", "id_token_email": "ada@example.invalid",
                   "id_token": "ID-TOKEN-CANARY-google",
                   "token": {"access_token": "ya29.access-antigravity",
                             "refresh_token": "REFRESH-TOKEN-CANARY-google",
                             "expiry": "2099-01-01T00:00:00Z"}})
            .to_string(),
        )
        .unwrap();
        for (p, want) in [
            (Provider::Codex, access.as_str()),
            (Provider::Claude, "sk-ant-oat01-access-claude"),
            (Provider::Antigravity, "ya29.access-antigravity"),
        ] {
            let (mut token, identity) = l.hosted_token(p, "https://relay.example").unwrap();
            assert_eq!(token.access_token, want, "{p:?}");
            assert!(token.expires_at > config::now() as i64, "{p:?}");
            assert_eq!(
                token.chatgpt_account_id.as_deref(),
                (p == Provider::Codex).then_some("acct-1")
            );
            // The identity binding is a digest, scoped to the gateway.
            assert_eq!(identity.len(), 64);
            assert_ne!(
                identity,
                l.hosted_token(p, "https://other.example").unwrap().1
            );
            token.challenge = "c".repeat(64);
            let msg = protocol::Control::HostedToken(token);
            msg.validate().unwrap();
            let wire = msg.encode();
            for canary in [
                "REFRESH-TOKEN-CANARY",
                "ID-TOKEN-CANARY",
                "API-KEY-CANARY",
                "refresh",
                "id_token",
                "ada@example.invalid",
                "user-canary",
                "subscriptionType",
            ] {
                assert!(!wire.contains(canary), "{canary} in {p:?} upload");
            }
        }
        // No identity or no expiry: no export at all.
        std::fs::write(
            l.file(Provider::Claude),
            json!({"claudeAiOauth": {"accessToken": "sk-ant-oat01-access-claude"}}).to_string(),
        )
        .unwrap();
        assert!(l
            .hosted_token(Provider::Claude, "https://relay.example")
            .is_none());
    }
}
