//! The JSON control messages of the v2 WebSocket (text frames), and the `POST /v2/join` bodies.
//!
//! Every message has a `type`. Unknown fields are ignored, so a newer app can add some without
//! breaking an older gateway; unknown types and anything over the caps are refused. Nothing in
//! a message is trusted: [`Control::decode`] checks sizes and character sets, and the gateway
//! still runs its full policy on every request.

use crate::frame::{RequestId, MAX_BODY};
use provider::{Meta, Provider};
use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;

/// Largest control message, in bytes.
pub const MAX_CONTROL: usize = 64 * 1024;
/// Most slots a donor may claim.
pub const MAX_SLOTS: u32 = 64;
/// Most headers on a `req` or `job`.
pub const MAX_HEADERS: usize = 32;
/// Longest header value (as the gateway's header cleaning).
pub const MAX_HEADER_VALUE: usize = 2048;
/// Most `res_head` meta entries.
pub const MAX_META: usize = 64;
/// Longest short text field: ids, names, OS, reasons.
pub const MAX_SHORT: usize = 128;
/// Longest path or query.
pub const MAX_PATH: usize = 256;
/// Longest notice text.
pub const MAX_NOTICE: usize = 1000;
/// Longest owner settings, serialized (as `X-Donor-Owner`).
pub const MAX_OWNER: usize = 2048;
/// Largest log upload (`POST /v2/logs`), all chunks together.
pub const MAX_LOG_UPLOAD: u64 = 50 * 1024 * 1024;
/// Largest chunk of a log upload: well under Cloudflare's 100 MB body limit.
pub const MAX_LOG_CHUNK: u64 = 8 * 1024 * 1024;
/// Most donors per agent in a `pool` view.
pub const MAX_POOL_DONORS: usize = 100;

/// What a person may do in the pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Shares their own logins (donor).
    Shares,
    /// Uses the pool (consumer).
    Uses,
}

/// Tokens of a finished request, as `UsageScanner::tokens`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input: u64,
    pub cached: u64,
    pub output: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    UpdateAvailable,
    ShareChanged,
    LoginNotRenewed,
    ComeOnline,
}

/// The person's Slack alerts (M9), in `welcome` from gateways that send them. An app shows
/// "Ask donors to come online" only when this is present.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alerts {
    /// The gateway has Slack set up.
    #[serde(default)]
    pub slack: bool,
    /// This device may ask (it uses the pool).
    #[serde(default)]
    pub allowed: bool,
    /// The person asked recently: the next ask is possible from this Unix time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_at: Option<i64>,
    /// The admin paused the person's alerts.
    #[serde(default)]
    pub muted: bool,
    /// Until when (Unix time); None while `muted` means until the admin turns them back on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted_until: Option<i64>,
}

/// How an `ask_donors` ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskOutcome {
    /// Posted to Slack; donors' apps got a `come_online` notice.
    Sent,
    /// The person asked in the last 12 hours: `retry_at`.
    Cooldown,
    /// The admin paused the person's alerts: `muted_until`, or until turned back on.
    Muted,
    /// The gateway has no Slack.
    NotSetUp,
    /// The device does not use the pool.
    NotAllowed,
    /// Slack did not take the message; nothing counted, try again later.
    Failed,
}

/// One window of a donor, or of the pool, in a `pool` view. Percent of an account: a donor's
/// whole account is 100. For the pool the numbers are summed over the donors that can take
/// requests now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PoolWindow {
    /// The share (the lower of the admin's and the owner's).
    pub share: f64,
    /// What is left of the share in this window.
    pub left: f64,
    /// When the window resets (Unix time); None when not known yet, and for the pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<i64>,
}

/// The 5-hour and the weekly window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PoolWindows {
    #[serde(rename = "5h")]
    pub five_hour: PoolWindow,
    pub week: PoolWindow,
}

/// One donor online, in a `pool` view: names, a state and percentages only.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PoolDonor {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hosted: bool,
    /// The person's name.
    pub name: String,
    /// The device's name.
    #[serde(default)]
    pub device: String,
    /// `ready`, `busy`, `exhausted` (its share is used), `ceiling` (its account is nearly used
    /// up), `limited` (until `until`), `paused`, `owner_off` (its owner shares 0%),
    /// `unavailable` (a login problem); an app shows an unknown one as it is.
    pub state: String,
    /// With `limited`: until when (Unix time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
    /// This account belongs to the viewing device, whose requests never use it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mine: bool,
    pub windows: PoolWindows,
}

/// One agent in a `pool` view.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PoolAgent {
    /// `claude` or `codex` (a string, so a newer agent does not break an older app).
    pub agent: String,
    /// What is left for this device: the sum over the donors that can take requests now,
    /// excluding all accounts on the viewing device.
    pub pool: PoolWindows,
    /// The donors online that share this agent, by name.
    pub donors: Vec<PoolDonor>,
}

/// One of the person's budget limits: weighted tokens (hour, day) or requests (parallel).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolLimit {
    pub limit: i64,
    pub used: i64,
}

/// This device's own consumer budget, when it uses the pool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolBudget {
    pub hour: PoolLimit,
    pub day: PoolLimit,
    pub parallel: PoolLimit,
}

/// The read-only pool summary of `pool` (see docs/API.md).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PoolView {
    pub agents: Vec<PoolAgent>,
    /// This device's budget; None when it does not use the pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<PoolBudget>,
    /// The dashboard's main view: an allowlisted subset of `/api/state` in its shape, with
    /// aliases for ids (see docs/API.md). An app shows what it knows of it.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub board: serde_json::Value,
}

impl PoolView {
    fn validate(&self) -> Result<(), MessageError> {
        let name = |s: &str| s.chars().count() <= MAX_SHORT && !s.chars().any(char::is_control);
        let pct = |w: &PoolWindow| w.share.is_finite() && w.left.is_finite();
        check(self.agents.len() <= Provider::ALL.len() + 2, "agents")?;
        check(self.board.is_null() || self.board.is_object(), "board")?;
        for a in &self.agents {
            check(short(&a.agent, MAX_SHORT), "agent")?;
            check(a.donors.len() <= MAX_POOL_DONORS, "donors")?;
            check(pct(&a.pool.five_hour) && pct(&a.pool.week), "pool")?;
            for d in &a.donors {
                check(name(&d.name) && name(&d.device), "name")?;
                check(short(&d.state, MAX_SHORT), "state")?;
                check(pct(&d.windows.five_hour) && pct(&d.windows.week), "windows")?;
            }
        }
        Ok(())
    }
}

/// Maximum number of additional logins a device can register.
pub const MAX_ACCOUNTS: usize = 16;

/// One login advertised by a sharing app. A missing key describes a legacy default login.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountStatus {
    pub key: Option<String>,
    pub provider: Provider,
    pub available: bool,
    pub owner: serde_json::Value,
    pub renew_failed: bool,
    pub folder: String,
    pub email: Option<String>,
    /// Presence advertises passive Codex polling, even before the first successful reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_usage: Option<CodexUsageReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity_usage: Option<provider::antigravity::AntigravityShareReading>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CodexUsageReport {
    pub reading: Option<provider::CodexUsageReading>,
}

/// Advertised only on gateways that accept access-only leases.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedAccess {
    pub version: u8,
    pub providers: Vec<Provider>,
    pub max_offline_seconds: u32,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostedOffer {
    pub provider: Provider,
    pub account: Option<String>,
    /// SHA-256 of the random, grant-specific remote control key.
    pub grant: String,
    /// Random app nonce changed whenever the credential rotates.
    pub generation: String,
    pub max_offline_seconds: u32,
    pub stop_at: f64,
}

/// The sole credential-bearing message. No generic login, metadata or headers.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostedToken {
    pub challenge: String,
    pub access_token: String,
    pub expires_at: i64,
    pub chatgpt_account_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostedOwner {
    pub paused: bool,
    pub five_hour: f64,
    pub week: f64,
}
impl HostedOwner {
    pub fn valid(&self) -> bool {
        [self.five_hour, self.week]
            .iter()
            .all(|x| (0.0..=100.0).contains(x))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HostedState {
    pub grant: String,
    pub state: String,
    pub until: Option<i64>,
    pub revision: u64,
    pub owner: HostedOwner,
}

/// One control message.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Control {
    HostedOffer(HostedOffer),
    HostedChallenge {
        grant: String,
        generation: String,
        challenge: String,
    },
    HostedToken(HostedToken),
    HostedRefresh {
        grant: String,
        generation: String,
        rejected: bool,
    },
    HostedState(HostedState),
    HostedOwner {
        grant: String,
        revision: u64,
        owner: HostedOwner,
    },
    HostedRevoke {
        grant: String,
    },
    /// gw → app on connect: a fresh nonce (base64, 32 bytes), the server time, the minimum
    /// version and when it applies (None: never; `i64::MIN`: now).
    Challenge {
        nonce: String,
        time: i64,
        min_version: Option<String>,
        deadline: Option<i64>,
    },
    /// app → gw: who it is, signed over the challenge (see `handshake`).
    Hello {
        device_id: String,
        version: String,
        os: String,
        time: i64,
        signature: String,
    },
    /// gw → app: the person, roles, admin shares and policy; `warning` when the app is below
    /// a minimum that applies later.
    Welcome {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hosted_access: Option<HostedAccess>,
        person: String,
        roles: Vec<Role>,
        #[serde(default)]
        shares: serde_json::Value,
        #[serde(default)]
        policy: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        warning: Option<String>,
        /// The gateway takes `error_report`s (it has an error tracker configured).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        errors: bool,
        /// The person's Slack alerts; None from gateways before M9. A new `welcome` follows
        /// every change.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alerts: Option<Alerts>,
        /// Providers the gateway supports (e.g. `["codex", "claude", "antigravity"]`).
        /// Omitted by gateways before 0.1.6, which support `codex` and `claude` only.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        providers: Vec<String>,
    },
    /// gw → app: the socket closes.
    Refused {
        reason: String,
    },
    /// gw → app: then close code 4426.
    UpgradeRequired {
        min_version: String,
    },
    /// app → gw every 5 s and on change: logins, slots, the owner's settings, version.
    /// `share` is true only on the one socket of a device that takes jobs (`relay share`);
    /// other sockets of the device (a `relay claude` next to it) leave the donor alone.
    /// `renew_failed` lists logins whose expiry did not move after a renewal was tried.
    /// `pool` says the app takes `pool` messages (older apps close on an unknown type).
    Status {
        logins: Vec<Provider>,
        slots: u32,
        #[serde(default)]
        owner: serde_json::Value,
        version: String,
        #[serde(default)]
        share: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        renew_failed: Vec<Provider>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pool: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        accounts: Vec<AccountStatus>,
    },
    /// app (relay account) → gw, then `body_len` bytes of binary frames.
    Req {
        id: RequestId,
        provider: Provider,
        path: String,
        #[serde(default)]
        query: String,
        headers: Vec<(String, String)>,
        body_len: u64,
        /// The trace id the local proxy made ([`crate::new_request_id`]); the gateway uses it
        /// for the request unless it is malformed or already in use.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rid: Option<String>,
    },
    /// gw → app (sharing), then the re-encoded body as binary frames.
    Job {
        id: RequestId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        provider: Provider,
        path: String,
        headers: Vec<(String, String)>,
        body_len: u64,
        /// The request's trace id, for the donor's log.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rid: Option<String>,
    },
    /// donor → gw → consumer: upstream status and quota meta (with `relay-reason`).
    ResHead {
        id: RequestId,
        status: u16,
        meta: Meta,
    },
    /// donor → gw → consumer: the stream is complete.
    ResEnd {
        id: RequestId,
        usage: Usage,
        first_byte_ms: Option<u64>,
    },
    /// donor → gw → consumer: the provider stream broke.
    ResAbort {
        id: RequestId,
        reason: String,
    },
    /// Either way: drop the request.
    Cancel {
        id: RequestId,
        reason: String,
    },
    /// Receiver → sender of a response stream: `bytes` more of the request's window are free
    /// (see [`crate::frame::WINDOW`]). Sent as the receiver passes data on, never ahead of it.
    Ack {
        id: RequestId,
        bytes: u64,
    },
    /// gw → app (sharing), after each `status`: the gateway's view of the device's donor, as
    /// the v1 heartbeat's `donor`, for the owner's page on the device.
    DonorView {
        view: serde_json::Value,
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        accounts: std::collections::BTreeMap<String, serde_json::Value>,
    },
    /// gw → app.
    Notice {
        kind: NoticeKind,
        text: String,
    },
    /// gw → app: upload logs to `POST /v2/logs` with `token` (good for one upload, 15
    /// minutes), only after a person or admin pressed "Send logs".
    LogsRequest {
        upload_id: String,
        #[serde(default)]
        token: String,
    },
    /// app → gw: the person pressed "Send logs"; the gateway answers with `logs_request`.
    LogsOffer {},
    /// app → gw: one error event (Sentry's event JSON), already scrubbed on the device. The
    /// gateway scrubs it again and forwards it to its error tracker, if it has one.
    ErrorReport {
        event: serde_json::Value,
    },
    /// app → gw: the person pressed "Ask donors to come online". Sent only when `welcome`
    /// carried `alerts`; the gateway answers with `ask_donors_result`.
    AskDonors {},
    /// gw → app: how the `ask_donors` ended. `retry_at` with `cooldown`, `muted_until` with
    /// `muted` (None: until the admin turns alerts back on).
    AskDonorsResult {
        outcome: AskOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_at: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        muted_until: Option<i64>,
    },
    /// gw → app, only to apps whose `status` carried `pool`: the read-only pool summary when
    /// the admin shows the pool in the apps, sent on change (checked every few seconds);
    /// without `view` when the admin turned it off.
    Pool {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<PoolView>,
    },
}

/// Debug shows the type and request id only: headers, meta and signatures stay out of logs.
impl fmt::Debug for Control {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.request_id() {
            Some(id) => write!(f, "Control::{}({id})", self.kind()),
            None => write!(f, "Control::{}", self.kind()),
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum MessageError {
    #[error("control message of {0} bytes is over the limit")]
    TooLarge(usize),
    /// serde's message can quote input, so only the position is kept.
    #[error("malformed control message at line {0} column {1}")]
    Malformed(usize, usize),
    #[error("field {0} is out of bounds")]
    Bounds(&'static str),
}

fn short(s: &str, max: usize) -> bool {
    s.len() <= max && s.bytes().all(|b| (0x20..0x7f).contains(&b))
}

fn valid_grant(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn account_key(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn check(ok: bool, field: &'static str) -> Result<(), MessageError> {
    if ok {
        Ok(())
    } else {
        Err(MessageError::Bounds(field))
    }
}

fn check_headers(headers: &[(String, String)]) -> Result<(), MessageError> {
    check(headers.len() <= MAX_HEADERS, "headers")?;
    for (k, v) in headers {
        let name = !k.is_empty()
            && k.len() <= 64
            && k.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
        check(name, "headers")?;
        check(short(v, MAX_HEADER_VALUE), "headers")?;
    }
    Ok(())
}

impl Control {
    /// The `type` value.
    pub fn kind(&self) -> &'static str {
        match self {
            Control::HostedOffer(_) => "hosted_offer",
            Control::HostedChallenge { .. } => "hosted_challenge",
            Control::HostedToken(_) => "hosted_token",
            Control::HostedRefresh { .. } => "hosted_refresh",
            Control::HostedState(_) => "hosted_state",
            Control::HostedOwner { .. } => "hosted_owner",
            Control::HostedRevoke { .. } => "hosted_revoke",
            Control::Challenge { .. } => "challenge",
            Control::Hello { .. } => "hello",
            Control::Welcome { .. } => "welcome",
            Control::Refused { .. } => "refused",
            Control::UpgradeRequired { .. } => "upgrade_required",
            Control::Status { .. } => "status",
            Control::Req { .. } => "req",
            Control::Job { .. } => "job",
            Control::ResHead { .. } => "res_head",
            Control::ResEnd { .. } => "res_end",
            Control::ResAbort { .. } => "res_abort",
            Control::Cancel { .. } => "cancel",
            Control::Ack { .. } => "ack",
            Control::DonorView { .. } => "donor_view",
            Control::Notice { .. } => "notice",
            Control::LogsRequest { .. } => "logs_request",
            Control::LogsOffer {} => "logs_offer",
            Control::ErrorReport { .. } => "error_report",
            Control::AskDonors {} => "ask_donors",
            Control::AskDonorsResult { .. } => "ask_donors_result",
            Control::Pool { .. } => "pool",
        }
    }

    pub fn request_id(&self) -> Option<RequestId> {
        match self {
            Control::Req { id, .. }
            | Control::Job { id, .. }
            | Control::ResHead { id, .. }
            | Control::ResEnd { id, .. }
            | Control::ResAbort { id, .. }
            | Control::Cancel { id, .. }
            | Control::Ack { id, .. } => Some(*id),
            _ => None,
        }
    }

    /// The caps every received message must meet.
    pub fn validate(&self) -> Result<(), MessageError> {
        match self {
            Control::HostedOffer(o) => check(
                o.account.as_deref().is_none_or(account_key)
                    && account_key(&o.generation)
                    && valid_grant(&o.grant)
                    && o.max_offline_seconds > 0
                    && (0.0..=100.0).contains(&o.stop_at),
                "hosted_offer",
            ),
            Control::HostedToken(upload) => check(
                valid_grant(&upload.challenge)
                    && (1..=16384).contains(&upload.access_token.len())
                    && upload
                        .access_token
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b))
                    && upload.chatgpt_account_id.as_deref().is_none_or(|s| {
                        !s.is_empty()
                            && s.len() <= MAX_SHORT
                            && s.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                    }),
                "hosted_token",
            ),
            Control::HostedOwner { grant, owner, .. } => {
                check(valid_grant(grant) && owner.valid(), "hosted_owner")
            }
            Control::HostedRevoke { grant } => check(valid_grant(grant), "grant"),
            Control::HostedState(v) => check(
                valid_grant(&v.grant) && short(&v.state, MAX_SHORT) && v.owner.valid(),
                "hosted_state",
            ),
            Control::HostedChallenge {
                grant,
                generation,
                challenge,
            } => check(
                valid_grant(grant) && account_key(generation) && valid_grant(challenge),
                "hosted_challenge",
            ),
            Control::HostedRefresh {
                grant, generation, ..
            } => check(
                valid_grant(grant) && account_key(generation),
                "hosted_refresh",
            ),
            Control::Challenge {
                nonce, min_version, ..
            } => {
                check(nonce.len() <= 64, "nonce")?;
                check(
                    min_version
                        .as_deref()
                        .is_none_or(|v| short(v, crate::version::MAX_VERSION_LEN)),
                    "min_version",
                )
            }
            Control::Hello {
                device_id,
                version,
                os,
                signature,
                ..
            } => {
                check(
                    !device_id.is_empty() && short(device_id, MAX_SHORT),
                    "device_id",
                )?;
                check(short(version, crate::version::MAX_VERSION_LEN), "version")?;
                check(short(os, MAX_SHORT), "os")?;
                check(signature.len() <= 128, "signature")
            }
            Control::Welcome {
                person,
                roles,
                warning,
                providers,
                ..
            } => {
                check(short(person, MAX_SHORT), "person")?;
                check(roles.len() <= 2, "roles")?;
                check(
                    providers.len() <= 16 && providers.iter().all(|p| short(p, MAX_SHORT)),
                    "providers",
                )?;
                check(
                    warning.as_deref().is_none_or(|w| w.len() <= MAX_NOTICE),
                    "warning",
                )
            }
            Control::Refused { reason }
            | Control::ResAbort { reason, .. }
            | Control::Cancel { reason, .. } => check(short(reason, MAX_SHORT), "reason"),
            Control::UpgradeRequired { min_version } => check(
                short(min_version, crate::version::MAX_VERSION_LEN),
                "min_version",
            ),
            Control::Status {
                logins,
                slots,
                owner,
                version,
                renew_failed,
                accounts,
                ..
            } => {
                check(logins.len() <= Provider::ALL.len(), "logins")?;
                check(renew_failed.len() <= Provider::ALL.len(), "renew_failed")?;
                check((1..=MAX_SLOTS).contains(slots), "slots")?;
                let mut keys = std::collections::HashSet::new();
                let mut defaults = std::collections::HashSet::new();
                check(
                    accounts.len() <= MAX_ACCOUNTS + Provider::ALL.len(),
                    "accounts",
                )?;
                for a in accounts {
                    check(
                        match a.key.as_deref() {
                            Some(key) => account_key(key) && keys.insert(key),
                            None => defaults.insert(a.provider),
                        } && a.folder.len() <= MAX_SHORT
                            && !a.folder.contains(['/', '\\'])
                            && !a.folder.chars().any(char::is_control)
                            && a.email.as_deref().is_none_or(|e| {
                                e.len() <= 254
                                    && e.contains('@')
                                    && !e.chars().any(|c| c.is_control() || c.is_whitespace())
                            })
                            && (a.owner.is_null() || a.owner.to_string().len() <= MAX_OWNER)
                            && a.codex_usage.as_ref().is_none_or(|usage| {
                                a.provider == Provider::Codex
                                    && usage.reading.as_ref().is_none_or(|r| r.valid())
                            })
                            && a.antigravity_usage.as_ref().is_none_or(|usage| {
                                a.provider == Provider::Antigravity && usage.valid()
                            }),
                        "accounts",
                    )?;
                }
                check(keys.len() <= MAX_ACCOUNTS, "accounts")?;
                check(
                    owner.is_null() || owner.to_string().len() <= MAX_OWNER,
                    "owner",
                )?;
                check(short(version, crate::version::MAX_VERSION_LEN), "version")
            }
            Control::Req {
                path,
                query,
                headers,
                body_len,
                rid,
                ..
            } => {
                check(rid.as_deref().is_none_or(crate::valid_request_id), "rid")?;
                check(
                    short(path, MAX_PATH) && path.starts_with('/') && !path.contains('?'),
                    "path",
                )?;
                check(short(query, MAX_PATH), "query")?;
                check(*body_len <= MAX_BODY as u64, "body_len")?;
                check_headers(headers)
            }
            Control::Job {
                path,
                headers,
                body_len,
                rid,
                account,
                ..
            } => {
                check(account.as_deref().is_none_or(account_key), "account")?;
                check(rid.as_deref().is_none_or(crate::valid_request_id), "rid")?;
                check(short(path, MAX_PATH) && path.starts_with('/'), "path")?;
                check(*body_len <= MAX_BODY as u64, "body_len")?;
                check_headers(headers)
            }
            Control::ResHead { status, meta, .. } => {
                check((100..=599).contains(status), "status")?;
                check(meta.len() <= MAX_META, "meta")?;
                check(
                    meta.iter()
                        .all(|(k, v)| short(k, MAX_SHORT) && short(v, MAX_HEADER_VALUE)),
                    "meta",
                )
            }
            Control::ResEnd { .. } | Control::DonorView { .. } => Ok(()),
            Control::Ack { bytes, .. } => {
                check((1..=crate::frame::WINDOW).contains(bytes), "bytes")
            }
            Control::Notice { text, .. } => check(text.len() <= MAX_NOTICE, "text"),
            Control::LogsRequest { upload_id, token } => {
                check(short(upload_id, MAX_SHORT), "upload_id")?;
                check(short(token, MAX_SHORT), "token")
            }
            Control::LogsOffer {} | Control::AskDonors {} | Control::AskDonorsResult { .. } => {
                Ok(())
            }
            Control::Pool { view } => view.as_ref().map_or(Ok(()), PoolView::validate),
            // The whole message is capped at MAX_CONTROL; the event must be an object.
            Control::ErrorReport { event } => check(event.is_object(), "event"),
        }
    }

    /// A received text frame: size cap, parse, then [`Control::validate`].
    pub fn decode(text: &str) -> Result<Control, MessageError> {
        if text.len() > MAX_CONTROL {
            return Err(MessageError::TooLarge(text.len()));
        }
        let msg: Control = serde_json::from_str(text)
            .map_err(|e| MessageError::Malformed(e.line(), e.column()))?;
        msg.validate()?;
        Ok(msg)
    }

    /// The text frame for this message.
    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("control messages always serialize")
    }
}

/// `POST /v2/join` request body.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct JoinRequest {
    /// The invite token from the link.
    pub invite: String,
    /// The new device key, base64.
    pub public_key: String,
    /// Ed25519 over `"relay-v2-join" ‖ sha256(invite) ‖ public key`, base64.
    pub proof: String,
    pub name: String,
}

impl fmt::Debug for JoinRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JoinRequest")
            .field("invite", &"[redacted]")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl JoinRequest {
    pub fn validate(&self) -> Result<(), MessageError> {
        check(
            !self.invite.is_empty() && short(&self.invite, MAX_SHORT),
            "invite",
        )?;
        check(self.public_key.len() <= 64, "public_key")?;
        check(self.proof.len() <= 128, "proof")?;
        check(
            !self.name.trim().is_empty()
                && self.name.chars().count() <= 64
                && !self.name.chars().any(char::is_control),
            "name",
        )
    }

    /// Checks the caps and the proof; returns the key to enroll.
    pub fn verify(&self) -> Result<ed25519_dalek::VerifyingKey, JoinError> {
        self.validate()?;
        Ok(crate::handshake::verify_join(
            &self.invite,
            &self.public_key,
            &self.proof,
        )?)
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum JoinError {
    #[error(transparent)]
    Message(#[from] MessageError),
    #[error(transparent)]
    Handshake(#[from] crate::handshake::HandshakeError),
}

/// `POST /v2/join` answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JoinResponse {
    pub device_id: String,
    pub person: String,
    pub roles: Vec<Role>,
    /// The donor on this person's machine, which their own requests never use.
    pub own_donor: Option<String>,
}
