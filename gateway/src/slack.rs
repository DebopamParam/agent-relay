//! Slack alerts (build plan M9): the gateway posts to one Slack channel, through the Slack
//! app's incoming webhook (`RELAY_SLACK_WEBHOOK`), or as the bot with `chat.postMessage`
//! (`RELAY_SLACK_BOT_TOKEN` and `RELAY_SLACK_CHANNEL`). The bot token, when set, also finds
//! people's member ids by name; with a webhook alone the admin enters member ids.
//!
//! - "Ask donors to come online": a person presses it in the app (or runs `relay ask-donors`),
//!   or the admin on the dashboard. The message names who asks and which agents have no free
//!   donor, and mentions the people who could share those agents and are not sharing them now.
//!   Computers that share and are not sharing get a `come_online` notice. A person may ask once
//!   in 12 hours (kept in the state file); the admin's own button only guards against double
//!   clicks. The admin can mute a person for 24 hours, 7 days, or until turned back on.
//! - "Login could not be renewed": when a device adds an agent to `renew_failed` and still lists
//!   it 10 minutes later, at most once per device and agent in 12 hours. The device gets a
//!   `login_not_renewed` notice.
//!
//! The admin sets a person's Slack user in the People view; the gateway finds their member id
//! with `users.list` and keeps the id and the name it found. Mentions are made from stored
//! member ids only, and every name in a message is escaped, so a device or person name cannot
//! ping a channel or carry a link. Messages hold names, agents and counts only.
//!
//! The token and the webhook URL are secrets: never logged, saved, shown or sent anywhere but
//! to Slack, and the error tracker drops them by value (`obs::init`). A Slack failure is logged with its error
//! code only and never holds up a request.

use crate::http::{api_error, json_body, json_ok, Req};
use crate::relay::{Inner, Relay};
use crate::ws::{Out, Outbox};
use axum::response::Response;
use protocol::messages::{Alerts, AskOutcome, NoticeKind};
use protocol::Control;
use provider::Provider;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// A person may ask donors to come online once in this long.
pub const COOLDOWN: f64 = 12.0 * 3600.0;
/// The admin's button: at most once a minute, against double clicks.
pub const ADMIN_GUARD: f64 = 60.0;
/// "Login could not be renewed": at most once per device and agent in this long.
pub const RENEW_EVERY: f64 = 12.0 * 3600.0;
/// "Login could not be renewed" waits this long and is posted only if the device still
/// reports it: the person's own Codex or Claude Code often renews the login a minute later.
pub const RENEW_GRACE: f64 = 600.0;
/// One socket may ask at most this often (a failed ask is not counted against the person).
pub const SOCKET_GUARD: f64 = 10.0;
/// Slack calls give up after this long.
const TIMEOUT: Duration = Duration::from_secs(10);
/// `users.list` pages read at most (200 members each).
const MAX_PAGES: usize = 50;
const SLACK_API: &str = "https://slack.com/api";

/// The bot's settings. No Debug: the token and webhook never reach a log line.
pub struct Bot {
    /// For `users.list`, and for `chat.postMessage` when there is no webhook.
    token: Option<String>,
    channel: Option<String>,
    /// Posts go here when set.
    webhook: Option<String>,
    api: String,
}

static BOT: OnceLock<Option<Bot>> = OnceLock::new();

/// Reads `RELAY_SLACK_WEBHOOK`, `RELAY_SLACK_BOT_TOKEN`, `RELAY_SLACK_CHANNEL` and (tests
/// only) `RELAY_SLACK_API`.
/// Call once at start, before `obs::init`. Logs whether Slack is on, never the values.
pub fn init() -> bool {
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    let bot = match parse(
        &var("RELAY_SLACK_BOT_TOKEN"),
        &var("RELAY_SLACK_CHANNEL"),
        &var("RELAY_SLACK_API"),
        &var("RELAY_SLACK_WEBHOOK"),
    ) {
        Ok(b) => b,
        Err(why) => {
            tracing::info!(event = "slack_config_invalid", why = why);
            None
        }
    };
    if let Some(b) = &bot {
        tracing::info!(
            event = "slack_enabled",
            webhook = b.webhook.is_some(),
            lookup = b.token.is_some()
        );
    }
    let _ = BOT.set(bot);
    enabled()
}

/// A test address: plain http on loopback.
fn local(url: &str) -> bool {
    ["http://127.0.0.1:", "http://localhost:"]
        .iter()
        .any(|l| url.starts_with(l))
}

/// The settings from their text: Ok(None) when nothing is set. Posting needs the webhook, or
/// the token and the channel; the token alone also looks names up.
pub fn parse(
    token: &str,
    channel: &str,
    api: &str,
    webhook: &str,
) -> Result<Option<Bot>, &'static str> {
    let (token, channel, api, webhook) = (token.trim(), channel.trim(), api.trim(), webhook.trim());
    if token.is_empty() && channel.is_empty() && webhook.is_empty() {
        return Ok(None);
    }
    if webhook.is_empty() && (token.is_empty() || channel.is_empty()) {
        return Err(
            "set RELAY_SLACK_WEBHOOK, or both RELAY_SLACK_BOT_TOKEN and RELAY_SLACK_CHANNEL",
        );
    }
    let token_ok = token.is_empty()
        || (token.starts_with("xox")
            && token.len() <= 256
            && token.bytes().all(|b| b.is_ascii_graphic()));
    if !token_ok {
        return Err("RELAY_SLACK_BOT_TOKEN is not a Slack token");
    }
    let channel_ok = channel.is_empty()
        || ((3..=32).contains(&channel.len())
            && channel
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()));
    if !channel_ok {
        return Err("RELAY_SLACK_CHANNEL is not a channel id");
    }
    let webhook_ok = webhook.is_empty()
        || ((webhook.starts_with("https://hooks.slack.com/services/") || local(webhook))
            && webhook.len() <= 512
            && webhook.bytes().all(|b| b.is_ascii_graphic()));
    if !webhook_ok {
        return Err("RELAY_SLACK_WEBHOOK is not a Slack incoming webhook URL");
    }
    let api = if api.is_empty() { SLACK_API } else { api };
    if !api.starts_with("https://") && !local(api) {
        return Err("RELAY_SLACK_API must be https (or a local test address)");
    }
    let some = |s: &str| (!s.is_empty()).then(|| s.to_string());
    Ok(Some(Bot {
        token: some(token),
        channel: some(channel),
        webhook: some(webhook),
        api: api.trim_end_matches('/').to_string(),
    }))
}

fn bot() -> Option<&'static Bot> {
    BOT.get().and_then(Option::as_ref)
}

/// Whether Slack is set up.
pub fn enabled() -> bool {
    bot().is_some()
}

/// The token and the webhook URL, for the error tracker to drop by value.
pub fn secrets() -> Vec<&'static str> {
    bot()
        .map(|b| {
            [&b.token, &b.webhook]
                .into_iter()
                .flatten()
                .map(String::as_str)
                .collect()
        })
        .unwrap_or_default()
}

/// Whether names can be looked up (the bot token is set).
fn can_look_up() -> bool {
    bot().is_some_and(|b| b.token.is_some())
}

// --- State ------------------------------------------------------------------------------

/// What the gateway keeps about one person's alerts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Person {
    /// The Slack member id the admin set (`U…`), and the name Slack gave for it.
    pub user_id: Option<String>,
    pub user_name: Option<String>,
    /// When the person last asked donors to come online.
    pub asked: Option<f64>,
    /// Muted by the admin: Some(Some(t)) until t, Some(None) until turned back on.
    pub muted: Option<Option<f64>>,
}

impl Person {
    fn is_empty(&self) -> bool {
        *self == Person::default()
    }
}

/// Everything Slack alerts keep in `state.json` (key `slack`). Never the token or channel.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Book {
    pub people: BTreeMap<String, Person>,
    /// The last "login could not be renewed" per `<device id>/<agent>`.
    pub renewed: BTreeMap<String, f64>,
    /// Highest app version already announced to Slack (so restarts never double-post).
    pub announced_release: Option<String>,
}

/// A mute the admin chose.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mute {
    Hours(f64),
    UntilOn,
    Off,
}

impl Mute {
    pub fn parse(s: &str) -> Option<Mute> {
        match s {
            "24h" => Some(Mute::Hours(24.0)),
            "7d" => Some(Mute::Hours(24.0 * 7.0)),
            "on" | "until_on" => Some(Mute::UntilOn),
            "off" => Some(Mute::Off),
            _ => None,
        }
    }
}

/// Why an ask does not go out, or Ok.
pub type Check = Result<(), Reply>;

/// The answer to an ask, as in `ask_donors_result`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    pub outcome: AskOutcome,
    pub retry_at: Option<i64>,
    pub muted_until: Option<i64>,
}

impl Reply {
    fn only(outcome: AskOutcome) -> Reply {
        Reply {
            outcome,
            retry_at: None,
            muted_until: None,
        }
    }

    pub fn to_control(self) -> Control {
        Control::AskDonorsResult {
            outcome: self.outcome,
            retry_at: self.retry_at,
            muted_until: self.muted_until,
        }
    }

    pub fn to_json(self) -> Value {
        json!({"outcome": self.outcome, "retry_at": self.retry_at, "muted_until": self.muted_until})
    }
}

impl Book {
    fn person(&self, name: &str) -> Option<&Person> {
        self.people.get(name)
    }

    /// Some(until) while the person is muted (None: until turned back on).
    pub fn muted(&self, name: &str, now: f64) -> Option<Option<i64>> {
        match self.person(name)?.muted? {
            None => Some(None),
            Some(t) if t > now => Some(Some(t.ceil() as i64)),
            Some(_) => None,
        }
    }

    /// When the person may ask again, while they may not yet.
    pub fn next_at(&self, name: &str, now: f64) -> Option<i64> {
        let at = self.person(name)?.asked? + COOLDOWN;
        (at > now).then(|| at.ceil() as i64)
    }

    /// The person's alerts as the app sees them.
    pub fn alerts(&self, name: &str, allowed: bool, slack: bool, now: f64) -> Alerts {
        let muted = self.muted(name, now);
        Alerts {
            slack,
            allowed,
            next_at: self.next_at(name, now),
            muted: muted.is_some(),
            muted_until: muted.flatten(),
        }
    }

    /// Whether a person's ask may go out now: Slack, role, mute, then the cooldown.
    pub fn check(&self, name: &str, allowed: bool, slack: bool, now: f64) -> Check {
        if !slack {
            return Err(Reply::only(AskOutcome::NotSetUp));
        }
        if !allowed {
            return Err(Reply::only(AskOutcome::NotAllowed));
        }
        if let Some(until) = self.muted(name, now) {
            return Err(Reply {
                outcome: AskOutcome::Muted,
                retry_at: None,
                muted_until: until,
            });
        }
        if let Some(at) = self.next_at(name, now) {
            return Err(Reply {
                outcome: AskOutcome::Cooldown,
                retry_at: Some(at),
                muted_until: None,
            });
        }
        Ok(())
    }

    /// Counts an ask now; returns the time it replaced (to put back if Slack fails).
    fn reserve(&mut self, name: &str, now: f64) -> Option<f64> {
        let p = self.people.entry(name.to_string()).or_default();
        p.asked.replace(now)
    }

    /// Slack did not take the message: the ask counted at `at` is undone.
    fn release(&mut self, name: &str, at: f64, before: Option<f64>) {
        if let Some(p) = self.people.get_mut(name) {
            if p.asked == Some(at) {
                p.asked = before;
            }
        }
        self.tidy();
    }

    pub fn set_mute(&mut self, name: &str, mute: Mute, now: f64) {
        let p = self.people.entry(name.to_string()).or_default();
        p.muted = match mute {
            Mute::Hours(h) => Some(Some(now + h * 3600.0)),
            Mute::UntilOn => Some(None),
            Mute::Off => None,
        };
        self.tidy();
    }

    pub fn set_user(&mut self, name: &str, user: Option<(String, String)>) {
        let p = self.people.entry(name.to_string()).or_default();
        (p.user_id, p.user_name) = match user {
            Some((id, n)) => (Some(id), Some(n)),
            None => (None, None),
        };
        self.tidy();
    }

    /// Whether "login could not be renewed" may go out for this device and agent now; if so,
    /// it is counted.
    pub fn renew_due(
        &mut self,
        device_id: &str,
        account: Option<&str>,
        provider: Provider,
        now: f64,
    ) -> bool {
        self.renewed.retain(|_, t| now - *t < RENEW_EVERY);
        let key = format!("{}/{}", account.unwrap_or(device_id), provider.as_str());
        if self.renewed.contains_key(&key) {
            return false;
        }
        self.renewed.insert(key, now);
        true
    }

    /// Drops what no longer means anything: old asks, ended mutes, empty people.
    pub fn prune(&mut self, now: f64) {
        for p in self.people.values_mut() {
            if p.asked.is_some_and(|t| now - t >= COOLDOWN) {
                p.asked = None;
            }
            if p.muted.is_some_and(|m| m.is_some_and(|t| t <= now)) {
                p.muted = None;
            }
        }
        self.renewed.retain(|_, t| now - *t < RENEW_EVERY);
        self.tidy();
    }

    fn tidy(&mut self) {
        self.people.retain(|_, p| !p.is_empty());
    }
}

/// The `slack` key of the state file.
pub fn load(v: Option<&Value>) -> Book {
    let mut book = Book::default();
    let Some(v) = v else {
        return book;
    };
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(String::from);
    if let Some(people) = v.get("people").and_then(Value::as_object) {
        for (name, p) in people {
            let muted = match p.get("muted") {
                Some(Value::Object(m)) => Some(m.get("until").and_then(Value::as_f64)),
                _ => None,
            };
            let user_id = text(p.get("user_id")).filter(|id| valid_member(id));
            let person = Person {
                user_name: user_id.as_ref().and(text(p.get("user_name"))),
                user_id,
                asked: p.get("asked").and_then(Value::as_f64),
                muted,
            };
            if !person.is_empty() {
                book.people.insert(name.clone(), person);
            }
        }
    }
    if let Some(r) = v.get("renewed").and_then(Value::as_object) {
        for (k, t) in r {
            if let Some(t) = t.as_f64() {
                book.renewed.insert(k.clone(), t);
            }
        }
    }
    book.announced_release = text(v.get("announced_release"))
        .map(|s| s.trim().trim_start_matches('v').to_string())
        .filter(|s| protocol::Version::parse(s).is_some());
    book
}

pub fn saved(book: &Book) -> Value {
    let people: Map<String, Value> = book
        .people
        .iter()
        .map(|(name, p)| {
            let mut m = Map::new();
            if let Some(id) = &p.user_id {
                m.insert("user_id".into(), json!(id));
                m.insert("user_name".into(), json!(p.user_name));
            }
            if let Some(t) = p.asked {
                m.insert("asked".into(), json!(t));
            }
            if let Some(until) = p.muted {
                m.insert("muted".into(), json!({ "until": until }));
            }
            (name.clone(), Value::Object(m))
        })
        .collect();
    let mut out = Map::new();
    out.insert("people".into(), Value::Object(people));
    out.insert("renewed".into(), json!(book.renewed));
    if let Some(v) = &book.announced_release {
        out.insert("announced_release".into(), json!(v));
    }
    Value::Object(out)
}

// --- Messages ---------------------------------------------------------------------------

/// Text for Slack: control characters dropped and `&`, `<`, `>` escaped, so a name cannot
/// mention anyone (`<!channel>`, `<@U…>`) or carry a link.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().filter(|c| !c.is_control()) {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
    out
}

/// A Slack member id: `U` or `W`, then capitals and digits.
pub fn valid_member(id: &str) -> bool {
    let b = id.as_bytes();
    (3..=32).contains(&b.len())
        && (b[0] == b'U' || b[0] == b'W')
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// `<@U…>` for each valid id, space separated.
fn mentions(ids: &[String]) -> String {
    ids.iter()
        .filter(|id| valid_member(id))
        .map(|id| format!("<@{id}>"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// "Claude" or "Codex", as people say it.
fn short(p: Provider) -> &'static str {
    match p {
        Provider::Claude => "Claude",
        Provider::Codex => "Codex",
        Provider::Antigravity => "Antigravity",
    }
}

fn agents_phrase(missing: &[Provider]) -> String {
    let names: Vec<&str> = missing.iter().map(|p| short(*p)).collect();
    match names.as_slice() {
        [] => String::new(),
        [one] => (*one).to_string(),
        [head @ .., last] => format!("{} or {last}", head.join(", ")),
    }
}

/// What the ask says, in plain text (for the apps' notice).
pub fn ask_plain(who: &str, missing: &[Provider]) -> String {
    if missing.is_empty() {
        format!("{who} asks donors to come online.")
    } else {
        format!(
            "{who} asks donors to come online: no {} donor is free right now.",
            agents_phrase(missing)
        )
    }
}

/// The Slack message of an ask.
pub fn ask_text(who: &str, missing: &[Provider], mention_ids: &[String]) -> String {
    let mut text = ask_plain(&escape(who), missing);
    let m = mentions(mention_ids);
    if !m.is_empty() {
        text.push(' ');
        text.push_str(&m);
    }
    text
}

/// The Slack message of a login that could not be renewed: the owner (mentioned when linked),
/// the agent and the computer.
pub fn renew_text(
    computer: &str,
    person: &str,
    p: Provider,
    mention_id: Option<&str>,
    account: Option<&str>,
) -> String {
    let who = match mention_id.filter(|m| valid_member(m)) {
        Some(m) => format!("<@{m}>"),
        None => escape(person),
    };
    let account = account
        .filter(|label| !label.is_empty())
        .map_or_else(String::new, |label| format!(" ({})", escape(label)));
    format!(
        "{who}, Agent Relay could not renew your {} login{account} on {}, so it is not shared for now. Open {} once on that computer to sign in again.",
        short(p),
        escape(computer),
        p.name()
    )
}

fn renew_notice(p: Provider) -> String {
    format!(
        "The {} login on this computer could not be renewed. Open {} once on this computer to sign in again.",
        short(p),
        p.name()
    )
}

/// One outdated device for [`update_text`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutdatedDevice {
    pub person: String,
    pub mention_id: Option<String>,
    pub device: String,
    pub version: Option<String>,
    pub os: Option<String>,
}

/// Friendly OS name from a device's `os` string (e.g. `macos-aarch64` → `macOS`).
pub fn os_label(os: &str) -> String {
    let lower = os.trim().to_ascii_lowercase();
    if lower.starts_with("macos") || lower.starts_with("darwin") {
        "macOS".into()
    } else if lower.starts_with("linux") {
        "Linux".into()
    } else if lower.starts_with("windows") {
        "Windows".into()
    } else {
        escape(os.trim())
    }
}

/// Concise bullet lines extracted from release notes, safely escaped for Slack.
fn note_bullets(notes: Option<&str>) -> Vec<String> {
    let Some(raw) = notes else {
        return Vec::new();
    };
    raw.lines()
        .map(str::trim)
        .map(|l| {
            l.strip_prefix("- ")
                .or_else(|| l.strip_prefix("• "))
                .or_else(|| l.strip_prefix("* "))
                .unwrap_or(l)
                .trim()
        })
        .filter(|l| !l.is_empty())
        .take(8)
        .map(|l| {
            let clipped: String = l.chars().take(240).collect();
            format!("• {}", escape(&clipped))
        })
        .collect()
}

/// The Slack message announcing a new release and/or reminding outdated devices to update to `target`.
pub fn update_text(
    target: &protocol::Version,
    notes: Option<&str>,
    entries: &[OutdatedDevice],
    public_url: &str,
) -> String {
    let mut person_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for e in entries {
        *person_counts.entry(e.person.as_str()).or_default() += 1;
    }
    let bullets = note_bullets(notes);
    let mut lines = Vec::with_capacity(entries.len() + bullets.len() + 6);
    if entries.is_empty() {
        lines.push(format!("Agent Relay *{target}* is out."));
    } else if bullets.is_empty() {
        lines.push(format!(
            "Agent Relay *{target}* is out — please update your app:"
        ));
    } else {
        lines.push(format!(
            "Agent Relay *{target}* is out — please update your app."
        ));
    }
    if !bullets.is_empty() {
        lines.push(String::new());
        lines.push("*What's new:*".into());
        lines.extend(bullets);
    }
    if !entries.is_empty() {
        if notes.is_some_and(|n| !n.trim().is_empty()) {
            lines.push(String::new());
            lines.push("*Needs update:*".into());
        }
        for e in entries {
            let who = match e.mention_id.as_deref().filter(|m| valid_member(m)) {
                Some(m) => format!("<@{m}>"),
                None => escape(&e.person),
            };
            let mut details = Vec::new();
            if let Some(v) = e
                .version
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                details.push(format!("`{}`", escape(v).replace('`', "")));
            } else {
                details.push("unknown version".into());
            }
            if let Some(os) = e.os.as_deref().map(os_label).filter(|s| !s.is_empty()) {
                details.push(os);
            }
            if person_counts.get(e.person.as_str()).copied().unwrap_or(0) > 1
                && !e.device.trim().is_empty()
            {
                details.push(escape(&e.device));
            }
            lines.push(format!("• {who} ({})", details.join(", ")));
        }
    }
    let dl = public_url.trim_end_matches('/');
    lines.push(String::new());
    if dl.is_empty() {
        lines.push(format!(
            "Open Agent Relay → *Settings* → *Check for updates / Update to {target}*."
        ));
    } else {
        lines.push(format!(
            "Open Agent Relay → *Settings* → *Check for updates / Update to {target}*, or download the latest build from {dl}/get/app"
        ));
    }
    lines.join("\n")
}

fn update_notice(target: &protocol::Version) -> String {
    format!(
        "Agent Relay {target} is available. Open Settings to update to {target} and keep using the relay."
    )
}

// --- The pool, for an ask ----------------------------------------------------------------

/// Agents no donor can take a request for right now (none online, free and within its share).
/// Only considers agents at least one donor in the pool is configured to share.
fn missing(inner: &Inner, t: f64) -> Vec<Provider> {
    let pool = &inner.pool;
    Provider::ALL
        .into_iter()
        .filter(|p| {
            pool.donors.iter().any(|d| d.shares.contains_key(p))
                && !pool
                    .donors
                    .iter()
                    .any(|d| d.eligible(&pool.cfg, *p, t) && d.free_slots() > 0)
        })
        .collect()
}

/// Whether a device is sharing this agent right now: its app takes jobs, and neither the
/// admin nor the owner paused it.
fn sharing_now(inner: &Inner, device: &crate::devices::AppDevice, p: Provider, t: f64) -> bool {
    let Some(base) = device.donor_id.as_deref() else {
        return false;
    };
    let online = inner
        .conns
        .values()
        .any(|c| c.device_id == device.id && c.share);
    inner.pool.donors.iter().any(|d| {
        (d.id == base || d.account_of.as_deref() == Some(base))
            && d.shares.contains_key(&p)
            && !d.paused
            && !d.owner_paused(p)
            && d.available(p, t)
            && (d.hosted.contains_key(&p)
                || (online && d.logins.as_ref().is_some_and(|l| l.contains(&p))))
    })
}

/// The Slack ids to mention: people (not the asker) with a computer that may share one of
/// `agents` and none sharing it now.
fn ask_mentions(inner: &Inner, asker: Option<&str>, agents: &[Provider], t: f64) -> Vec<String> {
    let mut out = Vec::new();
    for (name, p) in &inner.v2.slack.people {
        if Some(name.as_str()) == asker {
            continue;
        }
        let Some(id) = p.user_id.as_ref().filter(|id| valid_member(id)) else {
            continue;
        };
        let devices: Vec<_> = inner
            .v2
            .devices
            .iter()
            .filter(|d| &d.person == name && d.donor_id.is_some())
            .collect();
        let could = agents.iter().any(|a| {
            let may = devices.iter().any(|d| {
                d.donor_id
                    .as_deref()
                    .and_then(|x| inner.pool.donor(x))
                    .is_some_and(|x| x.shares.contains_key(a))
            });
            may && !devices.iter().any(|d| sharing_now(inner, d, *a, t))
        });
        if could && !out.contains(id) {
            out.push(id.clone());
        }
    }
    out
}

/// Sockets of computers that share and are not sharing now (not the asker's own).
fn idle_sharers(inner: &Inner, asker: Option<&str>) -> Vec<Outbox> {
    let idle: BTreeSet<&str> = inner
        .v2
        .devices
        .iter()
        .filter(|d| d.donor_id.is_some() && Some(d.person.as_str()) != asker)
        .filter(|d| !inner.conns.values().any(|c| c.device_id == d.id && c.share))
        .map(|d| d.id.as_str())
        .collect();
    inner
        .conns
        .values()
        .filter(|c| idle.contains(c.device_id.as_str()))
        .map(|c| c.out.clone())
        .collect()
}

/// The computer's name as the admin typed it (its donor's or consumer's), else its own.
fn device_label(inner: &Inner, d: &crate::devices::AppDevice) -> String {
    d.donor_id
        .as_deref()
        .and_then(|id| inner.pool.donor(id).map(|x| x.name.clone()))
        .or_else(|| {
            d.consumer_id
                .as_deref()
                .and_then(|id| inner.pool.consumer(id).map(|x| x.name.clone()))
        })
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| d.name.clone())
}

/// A device's alerts for its `welcome`.
pub fn alerts_for(inner: &Inner, device: &crate::devices::AppDevice, now: f64) -> Alerts {
    inner
        .v2
        .slack
        .alerts(&device.person, device.consumer_id.is_some(), enabled(), now)
}

/// Every open socket of the person's computers gets a fresh `welcome` (their alerts changed).
fn rewelcome_person(inner: &mut Inner, person: &str) {
    let ids: Vec<String> = inner
        .v2
        .devices
        .iter()
        .filter(|d| d.person == person)
        .map(|d| d.id.clone())
        .collect();
    for id in ids {
        crate::ws::rewelcome(inner, &id);
    }
}

fn notice(outs: &[Outbox], kind: NoticeKind, text: &str) {
    let msg = Control::Notice {
        kind,
        text: text.chars().take(protocol::messages::MAX_NOTICE).collect(),
    }
    .encode();
    for out in outs {
        let _ = out.try_send(Out::Text(msg.clone()));
    }
}

// --- Asking -----------------------------------------------------------------------------

/// Who pressed "Ask donors to come online".
pub enum Asker {
    Device(String),
    Admin,
}

/// An ask: checked, counted, posted. Slack failing undoes the count.
pub async fn ask(relay: &Arc<Relay>, asker: Asker) -> Reply {
    let t = crate::now();
    let (bot, text, plain, outs, undo, device) = {
        let mut guard = relay.lock();
        let inner = &mut *guard;
        let (who, person, undo, device) = match &asker {
            Asker::Device(id) => {
                let Some(d) = inner.v2.device(id).cloned() else {
                    return Reply::only(AskOutcome::NotAllowed);
                };
                let allowed = d.consumer_id.is_some();
                if let Err(r) = inner.v2.slack.check(&d.person, allowed, enabled(), t) {
                    return r;
                }
                inner.v2.slack.prune(t);
                let before = inner.v2.slack.reserve(&d.person, t);
                relay.save(inner);
                let who = if d.person.is_empty() {
                    device_label(inner, &d)
                } else {
                    d.person.clone()
                };
                (who, Some(d.person.clone()), Some(before), Some(d.id))
            }
            Asker::Admin => {
                if !enabled() {
                    return Reply::only(AskOutcome::NotSetUp);
                }
                if let Some(at) = inner.slack_admin_at.filter(|at| t - at < ADMIN_GUARD) {
                    return Reply {
                        outcome: AskOutcome::Cooldown,
                        retry_at: Some((at + ADMIN_GUARD).ceil() as i64),
                        muted_until: None,
                    };
                }
                inner.slack_admin_at = Some(t);
                ("The relay admin".to_string(), None, None, None)
            }
        };
        let Some(bot) = bot() else {
            return Reply::only(AskOutcome::NotSetUp);
        };
        let gone = missing(inner, t);
        let agents = if gone.is_empty() {
            Provider::ALL.to_vec()
        } else {
            gone.clone()
        };
        let ids = ask_mentions(inner, person.as_deref(), &agents, t);
        let text = ask_text(&who, &gone, &ids);
        let plain = format!(
            "{} Turn sharing on in Agent Relay if you can.",
            ask_plain(&who, &gone)
        );
        let outs = idle_sharers(inner, person.as_deref());
        (bot, text, plain, outs, person.zip(undo), device)
    };
    let by = if device.is_some() { "person" } else { "admin" };
    match post(bot, &text).await {
        Ok(()) => {
            notice(&outs, NoticeKind::ComeOnline, &plain);
            tracing::info!(
                event = "slack_sent",
                kind = "ask_donors",
                by = by,
                device = device.as_deref().unwrap_or(""),
                notices = outs.len()
            );
            if let Some((person, _)) = &undo {
                rewelcome_person(&mut relay.lock(), person);
            }
            relay.mark_dirty();
            Reply::only(AskOutcome::Sent)
        }
        Err(code) => {
            tracing::info!(
                event = "slack_failed",
                kind = "ask_donors",
                by = by,
                device = device.as_deref().unwrap_or(""),
                error = code.as_str()
            );
            let mut inner = relay.lock();
            match undo {
                Some((person, before)) => {
                    inner.v2.slack.release(&person, t, before);
                    relay.save(&inner);
                }
                None => {
                    if inner.slack_admin_at == Some(t) {
                        inner.slack_admin_at = None;
                    }
                }
            }
            Reply::only(AskOutcome::Failed)
        }
    }
}

/// A device's `renew_failed` gained these agents. After [`RENEW_GRACE`] (`RELAY_SLACK_RENEW_GRACE`
/// seconds in tests), the ones it still lists get [`login_not_renewed`].
pub fn login_not_renewed_later(
    relay: Arc<Relay>,
    device_id: String,
    gained: Vec<(Option<String>, Provider)>,
) {
    let grace = std::env::var("RELAY_SLACK_RENEW_GRACE")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(RENEW_GRACE);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs_f64(grace)).await;
        login_not_renewed(&relay, &device_id, gained);
    });
}

/// For each account still reporting the failure, send a notice and a rate-limited Slack message.
fn login_not_renewed(relay: &Arc<Relay>, device_id: &str, gained: Vec<(Option<String>, Provider)>) {
    let t = crate::now();
    let mut posts = Vec::new();
    {
        let mut guard = relay.lock();
        let inner = &mut *guard;
        let Some(d) = inner.v2.device(device_id).cloned() else {
            return;
        };
        let Some(base) = &d.donor_id else {
            return;
        };
        let sharing = inner
            .conns
            .values()
            .any(|c| c.device_id == device_id && c.share);
        let outs: Vec<Outbox> = inner
            .conns
            .values()
            .filter(|c| c.device_id == device_id)
            .map(|c| c.out.clone())
            .collect();
        let mention = inner
            .v2
            .slack
            .people
            .get(&d.person)
            .and_then(|p| p.user_id.as_deref());
        let mention = mention.map(str::to_owned);
        for (key, p) in gained {
            let account = d.accounts.iter().find(|a| a.key == key && a.provider == p);
            let failed = match key {
                None => d.renew_failed.contains(&p),
                Some(_) => sharing && account.is_some_and(|a| a.renew_failed),
            };
            let donor_id = account
                .filter(|a| a.key.is_some())
                .map(|a| a.donor_id(base));
            if !failed
                || !inner
                    .v2
                    .slack
                    .renew_due(device_id, donor_id.as_deref(), p, t)
            {
                continue;
            }
            let label = account.map(|a| a.email.as_deref().unwrap_or(&a.folder));
            notice(&outs, NoticeKind::LoginNotRenewed, &renew_notice(p));
            posts.push((
                p,
                renew_text(&d.name, &d.person, p, mention.as_deref(), label),
            ));
        }
        if posts.is_empty() {
            return;
        }
        relay.save(inner);
    }
    let Some(bot) = bot() else {
        return;
    };
    let device = device_id.to_string();
    tokio::spawn(async move {
        for (p, text) in posts {
            match post(bot, &text).await {
                Ok(()) => tracing::info!(
                    event = "slack_sent",
                    kind = "login_not_renewed",
                    device = device.as_str(),
                    provider = p.as_str()
                ),
                Err(code) => tracing::info!(
                    event = "slack_failed",
                    kind = "login_not_renewed",
                    device = device.as_str(),
                    provider = p.as_str(),
                    error = code.as_str()
                ),
            }
        }
    });
}

// --- Slack's API --------------------------------------------------------------------------

/// One Web API call, off the async threads. Err is a short code for the log: Slack's own
/// `error` (letters and underscores only), `http_<status>`, `transport` or `bad_answer`.
async fn call(
    bot: &'static Bot,
    method: &'static str,
    query: String,
    body: Option<Value>,
) -> Result<Value, String> {
    let task = tokio::task::spawn_blocking(move || {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .build();
        let agent = ureq::Agent::new_with_config(config);
        let url = format!("{}/{method}{query}", bot.api);
        let Some(token) = &bot.token else {
            return Err("no_token".to_string());
        };
        let auth = format!("Bearer {token}");
        let sent = match body {
            Some(b) => agent
                .post(&url)
                .header("authorization", &auth)
                .header("content-type", "application/json; charset=utf-8")
                .send(b.to_string()),
            None => agent.get(&url).header("authorization", &auth).call(),
        };
        let mut resp = match sent {
            Ok(r) => r,
            Err(ureq::Error::StatusCode(code)) => return Err(format!("http_{code}")),
            Err(_) => return Err("transport".to_string()),
        };
        let text = resp
            .body_mut()
            .read_to_string()
            .map_err(|_| "bad_answer".to_string())?;
        let v: Value = serde_json::from_str(&text).map_err(|_| "bad_answer".to_string())?;
        if v.get("ok").and_then(Value::as_bool) == Some(true) {
            Ok(v)
        } else {
            let code: String = v
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("not_ok")
                .chars()
                .filter(|c| c.is_ascii_lowercase() || *c == '_')
                .take(64)
                .collect();
            Err(code)
        }
    });
    task.await.unwrap_or_else(|_| Err("transport".to_string()))
}

/// One message: to the webhook when there is one, else `chat.postMessage` to the channel.
async fn post(bot: &'static Bot, text: &str) -> Result<(), String> {
    if let Some(hook) = &bot.webhook {
        let body = json!({"text": text, "unfurl_links": false, "unfurl_media": false}).to_string();
        let task = tokio::task::spawn_blocking(move || {
            let config = ureq::Agent::config_builder()
                .timeout_global(Some(TIMEOUT))
                .build();
            let agent = ureq::Agent::new_with_config(config);
            match agent
                .post(hook.as_str())
                .header("content-type", "application/json; charset=utf-8")
                .send(body)
            {
                Ok(_) => Ok(()),
                Err(ureq::Error::StatusCode(code)) => Err(format!("http_{code}")),
                Err(_) => Err("transport".to_string()),
            }
        });
        return task.await.unwrap_or_else(|_| Err("transport".to_string()));
    }
    let body =
        json!({"channel": bot.channel, "text": text, "unfurl_links": false, "unfurl_media": false});
    call(bot, "chat.postMessage", String::new(), Some(body))
        .await
        .map(|_| ())
}

/// Why a Slack user could not be set.
#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    NotFound,
    Ambiguous(usize),
    Slack(String),
}

/// The member a name means: `name`, `profile.display_name` or `profile.real_name`, any case,
/// with or without `@`. Deleted members and bots are skipped. Returns (id, name to show).
pub fn find_member(members: &[Value], wanted: &str) -> Result<(String, String), Lookup> {
    let wanted = wanted.trim().trim_start_matches('@').trim().to_lowercase();
    let mut found: Vec<(String, String)> = Vec::new();
    for m in members {
        let text = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or("").trim().to_string();
        let skip = m.get("deleted").and_then(Value::as_bool).unwrap_or(false)
            || m.get("is_bot").and_then(Value::as_bool).unwrap_or(false);
        let id = text(m.get("id"));
        if skip || !valid_member(&id) || id == "USLACKBOT" {
            continue;
        }
        let profile = m.get("profile");
        let name = text(m.get("name"));
        let display = text(profile.and_then(|p| p.get("display_name")));
        let real = text(profile.and_then(|p| p.get("real_name")));
        let hit = [&name, &display, &real]
            .iter()
            .any(|n| !n.is_empty() && n.to_lowercase() == wanted);
        if hit && !found.iter().any(|(i, _)| *i == id) {
            let shown = [display, real, name]
                .into_iter()
                .find(|n| !n.is_empty())
                .unwrap_or_default();
            found.push((id, shown));
        }
    }
    match found.len() {
        0 => Err(Lookup::NotFound),
        1 => Ok(found.remove(0)),
        n => Err(Lookup::Ambiguous(n)),
    }
}

/// A member id as is, or a name found with `users.list` (every page).
async fn resolve(bot: &'static Bot, wanted: &str) -> Result<(String, String), Lookup> {
    let raw = wanted.trim().trim_start_matches('@');
    if valid_member(raw) {
        return Ok((raw.to_string(), raw.to_string()));
    }
    let mut members = Vec::new();
    let mut cursor = String::new();
    for _ in 0..MAX_PAGES {
        let query = if cursor.is_empty() {
            "?limit=200".to_string()
        } else {
            format!("?limit=200&cursor={}", form_encode(&cursor))
        };
        let page = call(bot, "users.list", query, None)
            .await
            .map_err(Lookup::Slack)?;
        if let Some(list) = page.get("members").and_then(Value::as_array) {
            members.extend(list.iter().cloned());
        }
        cursor = page
            .pointer("/response_metadata/next_cursor")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if cursor.is_empty() {
            break;
        }
    }
    find_member(&members, wanted)
}

/// Percent-encodes a query value (Slack's cursors end in `=`).
fn form_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

// --- Dashboard ------------------------------------------------------------------------------

/// The `slack` part of `/api/state`'s `v2`: whether Slack is set up (never its settings),
/// the admin's next press, and each person's Slack user, cooldown and mute.
pub fn snapshot(inner: &Inner, t: f64) -> Value {
    let book = &inner.v2.slack;
    let people: Map<String, Value> = book
        .people
        .iter()
        .map(|(name, p)| {
            let muted = book.muted(name, t);
            (
                name.clone(),
                json!({
                    "user_id": p.user_id, "user_name": p.user_name,
                    "next_at": book.next_at(name, t),
                    "muted": muted.is_some(), "muted_until": muted.flatten(),
                }),
            )
        })
        .collect();
    let admin_next_at = inner
        .slack_admin_at
        .map(|at| at + ADMIN_GUARD)
        .filter(|at| *at > t)
        .map(|at| at.ceil() as i64);
    let update_next_at = inner
        .slack_update_at
        .map(|at| at + ADMIN_GUARD)
        .filter(|at| *at > t)
        .map(|at| at.ceil() as i64);
    json!({
        "enabled": enabled(),
        "admin_next_at": admin_next_at,
        "update_next_at": update_next_at,
        "people": people,
    })
}

fn person_known(inner: &Inner, name: &str) -> bool {
    inner.v2.devices.iter().any(|d| d.person == name)
        || inner.v2.invites.iter().any(|i| i.person == name)
}

fn person_of(data: &Map<String, Value>) -> String {
    data.get("person")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn person_view(inner: &Inner, name: &str) -> Value {
    let t = crate::now();
    let snap = snapshot(inner, t);
    let p = snap["people"].get(name).cloned().unwrap_or_else(|| {
        json!({"user_id": null, "user_name": null, "next_at": null, "muted": false, "muted_until": null})
    });
    json!({"person": name, "slack": p})
}

/// `POST /api/slack/ask`: the admin's "Ask donors to come online".
pub async fn admin_ask(relay: Arc<Relay>, mut req: Req) -> Response {
    if let Err(r) = json_body(&mut req).await {
        return r;
    }
    let reply = ask(&relay, Asker::Admin).await;
    let code = match reply.outcome {
        AskOutcome::Sent => 200,
        AskOutcome::Cooldown => 429,
        AskOutcome::NotSetUp => 409,
        _ => 502,
    };
    json_ok(code, reply.to_json())
}

/// Outdated devices below `target`, their connected sockets, and distinct mention count.
fn collect_outdated(
    inner: &Inner,
    target: &protocol::Version,
) -> (Vec<OutdatedDevice>, Vec<Outbox>, usize) {
    let mut entries: Vec<(String, OutdatedDevice)> = inner
        .v2
        .devices
        .iter()
        .filter(|d| {
            d.version
                .as_deref()
                .and_then(protocol::Version::parse)
                .is_none_or(|v| v < *target)
        })
        .map(|d| {
            let mention_id = inner
                .v2
                .slack
                .people
                .get(&d.person)
                .and_then(|p| p.user_id.clone())
                .filter(|id| valid_member(id));
            (
                d.id.clone(),
                OutdatedDevice {
                    person: d.person.clone(),
                    mention_id,
                    device: device_label(inner, d),
                    version: d.version.clone(),
                    os: d.os.clone(),
                },
            )
        })
        .collect();
    entries.sort_by(|a, b| {
        a.1.person
            .to_ascii_lowercase()
            .cmp(&b.1.person.to_ascii_lowercase())
            .then_with(|| a.1.device.cmp(&b.1.device))
            .then_with(|| a.0.cmp(&b.0))
    });
    let outdated_ids: BTreeSet<String> = entries.iter().map(|(id, _)| id.clone()).collect();
    let outs: Vec<Outbox> = inner
        .conns
        .values()
        .filter(|c| outdated_ids.contains(&c.device_id))
        .map(|c| c.out.clone())
        .collect();
    let entries: Vec<OutdatedDevice> = entries.into_iter().map(|(_, e)| e).collect();
    let mentions_count = entries
        .iter()
        .filter_map(|e| e.mention_id.as_deref())
        .collect::<BTreeSet<_>>()
        .len();
    (entries, outs, mentions_count)
}

fn env_secs(name: &str, default: f64, min: f64) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= min)
        .unwrap_or(default)
}

fn release_mtime(dir: &std::path::Path) -> Option<f64> {
    std::fs::metadata(dir.join("latest.json"))
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs_f64())
}

fn mark_announced(inner: &mut Inner, version: &protocol::Version) {
    let keep = inner
        .v2
        .slack
        .announced_release
        .as_deref()
        .and_then(protocol::Version::parse)
        .is_some_and(|prev| prev >= *version);
    if !keep {
        inner.v2.slack.announced_release = Some(version.to_string());
    }
}

/// Watches `<RELAY_DATA>/releases/latest.json` and posts a concise Slack release announcement
/// once a newly uploaded version settles (default: 45 s unchanged so multi-platform uploads
/// announce once). Persists `announced_release` in `state.json` so restarts never double-post.
pub async fn release_watcher(relay: Arc<Relay>) {
    let poll = Duration::from_secs_f64(env_secs("RELAY_SLACK_RELEASE_POLL", 15.0, 0.05));
    let settle = env_secs("RELAY_SLACK_RELEASE_SETTLE", 45.0, 0.0);
    let stale = env_secs("RELAY_SLACK_RELEASE_STALE", 600.0, 0.0);
    let mut seen: Option<(protocol::Version, u64, f64)> = None;
    let mut retry_after = 0.0_f64;
    let mut tick = tokio::time::interval(poll);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let Some(bot) = bot() else {
            continue;
        };
        let dir = crate::releases::dir(&relay);
        let Some(release) = crate::releases::Release::load(&dir) else {
            seen = None;
            continue;
        };
        let Some(mtime) = release_mtime(&dir) else {
            continue;
        };
        let now = crate::now();
        let should_announce = {
            let mut inner = relay.lock();
            let announced = inner
                .v2
                .slack
                .announced_release
                .as_deref()
                .and_then(protocol::Version::parse);
            if announced.as_ref().is_some_and(|a| release.version <= *a) {
                false
            } else if announced.is_none() && now - mtime > stale {
                // First run after upgrading an existing gateway: seed the already-deployed
                // release silently so old releases are never re-announced.
                inner.v2.slack.announced_release = Some(release.version.to_string());
                relay.save(&inner);
                tracing::info!(
                    event = "slack_release_seeded",
                    version = release.version.to_string().as_str()
                );
                false
            } else {
                true
            }
        };
        if !should_announce {
            seen = None;
            continue;
        }
        let stamp = mtime.floor() as u64;
        let ready_at = match &seen {
            Some((v, s, observed)) if *v == release.version && *s == stamp => *observed + settle,
            _ => {
                seen = Some((release.version.clone(), stamp, now));
                now + settle
            }
        };
        if now < ready_at || now < retry_after {
            continue;
        }
        let (entries, outs, mentions_count, text, plain) = {
            let inner = relay.lock();
            let (entries, outs, mentions_count) = collect_outdated(&inner, &release.version);
            let notes = (!release.notes.trim().is_empty()).then_some(release.notes.as_str());
            let text = update_text(&release.version, notes, &entries, &relay.public_url);
            let plain = update_notice(&release.version);
            (entries, outs, mentions_count, text, plain)
        };
        match post(bot, &text).await {
            Ok(()) => {
                notice(&outs, NoticeKind::UpdateAvailable, &plain);
                {
                    let mut inner = relay.lock();
                    mark_announced(&mut inner, &release.version);
                    relay.save(&inner);
                }
                tracing::info!(
                    event = "slack_sent",
                    kind = "release_announced",
                    version = release.version.to_string().as_str(),
                    devices = entries.len(),
                    mentions = mentions_count,
                    notices = outs.len()
                );
                relay.mark_dirty();
                seen = None;
                retry_after = 0.0;
            }
            Err(code) => {
                tracing::info!(
                    event = "slack_failed",
                    kind = "release_announced",
                    version = release.version.to_string().as_str(),
                    error = code.as_str()
                );
                retry_after = now + 300.0;
            }
        }
    }
}

/// `POST /api/slack/update`: notifies everyone running an older version than `version` (default:
/// the latest uploaded release, else `min_version`, else the newest version seen on any device)
/// on Slack with mentions, and sends an in-app `update_available` notice to connected outdated
/// devices.
pub async fn admin_update(relay: Arc<Relay>, mut req: Req) -> Response {
    let data = match json_body(&mut req).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let explicit = match data.get("version") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => {
            match protocol::Version::parse(s.trim().trim_start_matches('v')) {
                Some(v) => Some(v),
                None => return api_error(400, "Not a version (major.minor.patch)", "relay_error"),
            }
        }
        Some(_) => return api_error(400, "Not a version (major.minor.patch)", "relay_error"),
    };
    let Some(bot) = bot() else {
        return json_ok(409, json!({"outcome": "not_set_up"}));
    };
    let release = crate::releases::Release::load(&crate::releases::dir(&relay));
    let t = crate::now();
    let (target, entries, text, plain, outs, mentions_count) = {
        let mut inner = relay.lock();
        let target = explicit
            .or_else(|| release.as_ref().map(|r| r.version.clone()))
            .or_else(|| inner.v2.min_version.as_ref().map(|m| m.min.clone()))
            .or_else(|| {
                inner
                    .v2
                    .devices
                    .iter()
                    .filter_map(|d| d.version.as_deref().and_then(protocol::Version::parse))
                    .max()
            });
        let Some(target) = target else {
            return api_error(
                400,
                "No target version is known yet. Upload a release or pass a version.",
                "relay_error",
            );
        };
        let (entries, outs, mentions_count) = collect_outdated(&inner, &target);
        if entries.is_empty() {
            return json_ok(
                200,
                json!({"outcome": "up_to_date", "version": target.to_string(), "devices": 0, "mentions": 0}),
            );
        }
        if let Some(at) = inner.slack_update_at.filter(|at| t - at < ADMIN_GUARD) {
            return json_ok(
                429,
                json!({"outcome": "cooldown", "retry_at": (at + ADMIN_GUARD).ceil() as i64}),
            );
        }
        inner.slack_update_at = Some(t);
        let notes = release
            .as_ref()
            .filter(|r| r.version == target && !r.notes.trim().is_empty())
            .map(|r| r.notes.as_str());
        let text = update_text(&target, notes, &entries, &relay.public_url);
        let plain = update_notice(&target);
        (target, entries, text, plain, outs, mentions_count)
    };
    match post(bot, &text).await {
        Ok(()) => {
            notice(&outs, NoticeKind::UpdateAvailable, &plain);
            if release.as_ref().is_some_and(|r| target >= r.version) {
                let mut inner = relay.lock();
                mark_announced(&mut inner, &target);
                relay.save(&inner);
            }
            tracing::info!(
                event = "slack_sent",
                kind = "update_reminder",
                version = target.to_string().as_str(),
                devices = entries.len(),
                mentions = mentions_count,
                notices = outs.len()
            );
            relay.mark_dirty();
            json_ok(
                200,
                json!({
                    "outcome": "sent",
                    "version": target.to_string(),
                    "devices": entries.len(),
                    "mentions": mentions_count,
                    "notices": outs.len(),
                }),
            )
        }
        Err(code) => {
            tracing::info!(
                event = "slack_failed",
                kind = "update_reminder",
                error = code.as_str()
            );
            let mut inner = relay.lock();
            if inner.slack_update_at == Some(t) {
                inner.slack_update_at = None;
            }
            json_ok(502, json!({"outcome": "failed"}))
        }
    }
}

/// `POST /api/slack/mute`: `{"person": "Ana", "mute": "24h" | "7d" | "on" | "off"}`.
pub async fn set_mute(relay: Arc<Relay>, mut req: Req) -> Response {
    let data = match json_body(&mut req).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let name = person_of(&data);
    let Some(mute) = data
        .get("mute")
        .and_then(Value::as_str)
        .and_then(Mute::parse)
    else {
        return api_error(400, "mute is 24h, 7d, on or off", "relay_error");
    };
    let view = {
        let mut inner = relay.lock();
        if !person_known(&inner, &name) {
            return api_error(404, "No such person", "relay_error");
        }
        inner.v2.slack.set_mute(&name, mute, crate::now());
        relay.save(&inner);
        rewelcome_person(&mut inner, &name);
        person_view(&inner, &name)
    };
    relay.mark_dirty();
    tracing::info!(event = "slack_mute", muted = mute != Mute::Off);
    json_ok(200, view)
}

/// `POST /api/slack/user`: `{"person": "Ana", "user": "ana"}` sets the person's Slack user
/// (a name Slack knows, or a member id); `""` or null clears it.
pub async fn set_user(relay: Arc<Relay>, mut req: Req) -> Response {
    let data = match json_body(&mut req).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let name = person_of(&data);
    let wanted = data
        .get("user")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if !person_known(&relay.lock(), &name) {
        return api_error(404, "No such person", "relay_error");
    }
    if wanted.chars().count() > 80 || wanted.chars().any(char::is_control) {
        return api_error(400, "That is not a Slack name", "relay_error");
    }
    let user = if wanted.is_empty() {
        None
    } else {
        let raw = wanted.trim_start_matches('@');
        let found = match bot() {
            Some(bot) if can_look_up() => resolve(bot, &wanted).await,
            _ if valid_member(raw) => Ok((raw.to_string(), raw.to_string())),
            _ => {
                return api_error(
                    409,
                    "This gateway has no Slack bot token, so names cannot be looked up. Enter a member id (U…), or set RELAY_SLACK_BOT_TOKEN.",
                    "relay_error",
                )
            }
        };
        match found {
            Ok(u) => Some(u),
            Err(Lookup::NotFound) => {
                return api_error(
                    404,
                    "Nobody in the Slack workspace has that name. Check the spelling, or enter their member id (U…).",
                    "relay_error",
                )
            }
            Err(Lookup::Ambiguous(n)) => {
                let message = format!(
                    "{n} people in the Slack workspace have that name. Enter their user name or member id (U…) instead."
                );
                return api_error(409, &message, "relay_error");
            }
            Err(Lookup::Slack(code)) => {
                tracing::info!(event = "slack_failed", kind = "users_list", error = code.as_str());
                let message = format!("Slack did not answer the lookup ({code}). The bot needs the users:read scope.");
                return api_error(502, &message, "relay_error");
            }
        }
    };
    let view = {
        let mut inner = relay.lock();
        inner.v2.slack.set_user(&name, user);
        relay.save(&inner);
        person_view(&inner, &name)
    };
    relay.mark_dirty();
    tracing::info!(event = "slack_user_set", set = !wanted.is_empty());
    json_ok(200, view)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: f64 = 1_793_500_000.0;

    #[test]
    fn settings_need_both_values_and_keep_to_https() {
        assert!(parse("", "", "", "").unwrap().is_none());
        assert!(parse("xoxb-1-2-abc", "", "", "").is_err());
        assert!(parse("nope", "C0123ABC", "", "").is_err());
        assert!(parse("xoxb-1-2-abc", "#general", "", "").is_err());
        assert!(parse(
            "xoxb-1-2-abc",
            "C0123ABC",
            "http://slack.example.com/api",
            ""
        )
        .is_err());
        let b = parse("xoxb-1-2-abc", "C0123ABC", "", "").unwrap().unwrap();
        assert_eq!(b.api, SLACK_API);
        assert!(b.webhook.is_none());
        let b = parse("xoxb-1-2-abc", "C0123ABC", "http://127.0.0.1:9/api/", "")
            .unwrap()
            .unwrap();
        assert_eq!(b.api, "http://127.0.0.1:9/api");
    }

    #[test]
    fn a_webhook_posts_alone_or_with_the_token_for_lookups() {
        let hook = "https://hooks.slack.com/services/T0A/B0B/abc123";
        let b = parse("", "", "", hook).unwrap().unwrap();
        assert_eq!(b.webhook.as_deref(), Some(hook));
        assert!(b.token.is_none() && b.channel.is_none());
        let b = parse("xoxb-1-2-abc", "", "", hook).unwrap().unwrap();
        assert!(b.token.is_some() && b.webhook.is_some());
        assert!(parse("", "", "", "https://example.com/services/x").is_err());
        assert!(parse("", "", "", "http://hooks.slack.com/services/x").is_err());
        assert!(parse("", "", "", "http://127.0.0.1:9/hook").is_ok());
        assert!(parse("bad", "", "", hook).is_err());
    }

    #[test]
    fn a_person_asks_once_in_twelve_hours() {
        let mut b = Book::default();
        assert_eq!(b.check("Ana", true, true, T), Ok(()));
        assert_eq!(b.reserve("Ana", T), None);
        let r = b.check("Ana", true, true, T + 60.0).unwrap_err();
        assert_eq!(r.outcome, AskOutcome::Cooldown);
        assert_eq!(r.retry_at, Some((T + COOLDOWN) as i64));
        assert_eq!(b.alerts("Ana", true, true, T + 60.0).next_at, r.retry_at);
        // Just before and after the twelve hours.
        assert!(b.check("Ana", true, true, T + COOLDOWN - 1.0).is_err());
        assert_eq!(b.check("Ana", true, true, T + COOLDOWN), Ok(()));
        // Someone else is not held back.
        assert_eq!(b.check("Bo", true, true, T + 60.0), Ok(()));
        // A failed post gives the ask back; a later ask is not undone by an older failure.
        b.release("Ana", T, None);
        assert_eq!(b.check("Ana", true, true, T + 60.0), Ok(()));
        b.reserve("Ana", T + 60.0);
        b.release("Ana", T, None);
        assert!(b.check("Ana", true, true, T + 120.0).is_err());
    }

    #[test]
    fn slack_role_and_mute_come_before_the_cooldown() {
        let mut b = Book::default();
        b.reserve("Ana", T);
        let outcome = |r: Check| r.unwrap_err().outcome;
        assert_eq!(
            outcome(b.check("Ana", true, false, T)),
            AskOutcome::NotSetUp
        );
        assert_eq!(
            outcome(b.check("Ana", false, true, T)),
            AskOutcome::NotAllowed
        );
        b.set_mute("Ana", Mute::Hours(24.0), T);
        let r = b.check("Ana", true, true, T + 10.0).unwrap_err();
        assert_eq!(
            (r.outcome, r.muted_until),
            (AskOutcome::Muted, Some((T + 86400.0) as i64))
        );
    }

    #[test]
    fn mutes_end_by_themselves_or_when_turned_off() {
        let mut b = Book::default();
        b.set_mute("Ana", Mute::parse("24h").unwrap(), T);
        assert_eq!(b.muted("Ana", T + 3600.0), Some(Some((T + 86400.0) as i64)));
        assert_eq!(b.muted("Ana", T + 86400.0), None);
        assert_eq!(b.check("Ana", true, true, T + 86400.0), Ok(()));
        b.set_mute("Ana", Mute::parse("7d").unwrap(), T);
        assert!(b.muted("Ana", T + 6.0 * 86400.0).is_some());
        assert!(b.muted("Ana", T + 7.0 * 86400.0).is_none());
        b.set_mute("Ana", Mute::parse("on").unwrap(), T);
        assert_eq!(b.muted("Ana", T + 400.0 * 86400.0), Some(None));
        let a = b.alerts("Ana", true, true, T);
        assert!(a.muted && a.muted_until.is_none());
        b.set_mute("Ana", Mute::Off, T);
        assert_eq!(b.muted("Ana", T), None);
        assert!(b.people.is_empty(), "nothing left to keep");
        assert_eq!(Mute::parse("forever"), None);
    }

    #[test]
    fn login_messages_go_once_per_device_and_agent_in_twelve_hours() {
        let mut b = Book::default();
        assert!(b.renew_due("app_1", None, Provider::Claude, T));
        assert!(!b.renew_due("app_1", None, Provider::Claude, T + 3600.0));
        assert!(b.renew_due("app_1", None, Provider::Codex, T + 3600.0));
        assert!(b.renew_due("app_1", Some("work"), Provider::Claude, T));
        assert!(!b.renew_due("app_1", Some("work"), Provider::Claude, T + 1.0));
        assert!(b.renew_due("app_2", None, Provider::Claude, T + 3600.0));
        assert!(!b.renew_due("app_1", None, Provider::Claude, T + RENEW_EVERY - 1.0));
        assert!(b.renew_due("app_1", None, Provider::Claude, T + RENEW_EVERY));
    }

    #[test]
    fn the_book_round_trips_through_the_state_file() {
        let mut b = Book::default();
        b.reserve("Ana", T);
        b.set_mute("Ana", Mute::UntilOn, T);
        b.set_mute("Bo", Mute::Hours(24.0), T);
        b.set_user("Bo", Some(("U0123ABCD".into(), "bo".into())));
        b.renew_due("app_1", None, Provider::Claude, T);
        let text = saved(&b).to_string();
        let again = load(Some(&serde_json::from_str(&text).unwrap()));
        assert_eq!(again, b);
        // A stored id that is not a member id is dropped on load.
        let bad = json!({"people": {"Cy": {"user_id": "<!channel>", "user_name": "x"}}});
        assert!(load(Some(&bad)).people.is_empty());
        // Old asks and ended mutes go.
        b.prune(T + COOLDOWN + 86400.0);
        assert_eq!(b.people["Ana"].asked, None);
        assert_eq!(b.people["Ana"].muted, Some(None));
        assert!(!b.people.contains_key("Bo") || b.people["Bo"].user_id.is_some());
        assert!(b.renewed.is_empty());
    }

    #[test]
    fn names_are_escaped_and_mentions_come_from_member_ids_only() {
        assert_eq!(
            escape("<!channel> & <https://x.example|y>\n"),
            "&lt;!channel&gt; &amp; &lt;https://x.example|y&gt;"
        );
        let text = ask_text(
            "Ana <!here>",
            &[Provider::Claude],
            &["U0123ABCD".into(), "<!channel>".into(), "u1".into()],
        );
        assert_eq!(
            text,
            "Ana &lt;!here&gt; asks donors to come online: no Claude donor is free right now. <@U0123ABCD>"
        );
        assert_eq!(
            ask_text("Ana", &[Provider::Claude, Provider::Codex], &[]),
            "Ana asks donors to come online: no Claude or Codex donor is free right now."
        );
        assert_eq!(ask_text("Ana", &[], &[]), "Ana asks donors to come online.");
        assert_eq!(
            renew_text("Desk <b>", "Bo", Provider::Codex, Some("W0ABC"), None),
            "<@W0ABC>, Agent Relay could not renew your Codex login on Desk &lt;b&gt;, so it is not shared for now. Open Codex once on that computer to sign in again."
        );
        assert_eq!(
            renew_text("Mac", "Bo <x>", Provider::Claude, Some("<!channel>"), None),
            "Bo &lt;x&gt;, Agent Relay could not renew your Claude login on Mac, so it is not shared for now. Open Claude Code once on that computer to sign in again."
        );
        assert!(
            renew_text("Desk", "Ada", Provider::Codex, None, Some("work <folder>"))
                .contains("Codex login (work &lt;folder&gt;)")
        );
        assert!(valid_member("U0123ABCD") && valid_member("W0AB"));
        assert!(!valid_member("U1") && !valid_member("C0123ABC") && !valid_member("U01ab"));
    }

    #[test]
    fn members_are_found_by_name_display_name_or_real_name() {
        let members = vec![
            json!({"id": "U01", "name": "ana", "profile": {"display_name": "Ana", "real_name": "Ana Lima"}}),
            json!({"id": "U02", "name": "bo", "profile": {"display_name": "", "real_name": "Bo Chen"}}),
            json!({"id": "U03", "name": "sam.k", "profile": {"display_name": "Sam", "real_name": "Sam K"}}),
            json!({"id": "U04", "name": "sam.r", "profile": {"display_name": "Sam", "real_name": "Sam R"}}),
            json!({"id": "U05", "name": "old", "deleted": true, "profile": {}}),
            json!({"id": "U06", "name": "helper", "is_bot": true, "profile": {}}),
        ];
        assert_eq!(
            find_member(&members, "@ANA"),
            Ok(("U01".into(), "Ana".into()))
        );
        assert_eq!(
            find_member(&members, "ana lima"),
            Ok(("U01".into(), "Ana".into()))
        );
        assert_eq!(
            find_member(&members, "bo chen"),
            Ok(("U02".into(), "Bo Chen".into()))
        );
        assert_eq!(find_member(&members, "sam"), Err(Lookup::Ambiguous(2)));
        assert_eq!(
            find_member(&members, "sam.r"),
            Ok(("U04".into(), "Sam".into()))
        );
        assert_eq!(find_member(&members, "old"), Err(Lookup::NotFound));
        assert_eq!(find_member(&members, "helper"), Err(Lookup::NotFound));
        assert_eq!(form_encode("dXNlcjpVMDY="), "dXNlcjpVMDY%3D");
    }

    #[test]
    fn update_reminder_formats_mentions_os_labels_and_escapes_names() {
        assert_eq!(os_label("macos-aarch64"), "macOS");
        assert_eq!(os_label("linux-x86_64"), "Linux");
        assert_eq!(os_label("windows-x86_64"), "Windows");
        assert_eq!(os_label("freebsd <!here>"), "freebsd &lt;!here&gt;");

        let target = protocol::Version::parse("0.1.9").unwrap();
        let text = update_text(
            &target,
            Some("- Fixed Antigravity models & efforts\n- Added `relay agy` <!channel>"),
            &[
                OutdatedDevice {
                    person: "Om".into(),
                    mention_id: Some("U08FRJMSSLF".into()),
                    device: "MacBook".into(),
                    version: Some("0.1.7".into()),
                    os: Some("macos-aarch64".into()),
                },
                OutdatedDevice {
                    person: "Eve <!channel>".into(),
                    mention_id: Some("<!everyone>".into()),
                    device: "Desk <b>".into(),
                    version: None,
                    os: Some("linux-x86_64".into()),
                },
            ],
            "https://relay.example.com/",
        );
        assert!(text.contains("Agent Relay *0.1.9* is out"), "{text}");
        assert!(text.contains("*What's new:*"), "{text}");
        assert!(
            text.contains("• Fixed Antigravity models &amp; efforts"),
            "{text}"
        );
        assert!(
            text.contains("• Added `relay agy` &lt;!channel&gt;"),
            "{text}"
        );
        assert!(text.contains("*Needs update:*"), "{text}");
        assert!(text.contains("• <@U08FRJMSSLF> (`0.1.7`, macOS)"), "{text}");
        assert!(
            text.contains("• Eve &lt;!channel&gt; (unknown version, Linux)"),
            "{text}"
        );
        assert!(!text.contains("<!everyone>") && !text.contains("<!channel>"));
        assert!(text.contains("https://relay.example.com/get/app"), "{text}");

        // Release announcement when nobody is behind still shows version + notes.
        let solo = update_text(
            &target,
            Some("- Cleaner updates"),
            &[],
            "https://relay.example.com",
        );
        assert!(solo.contains("Agent Relay *0.1.9* is out."), "{solo}");
        assert!(solo.contains("• Cleaner updates"), "{solo}");
        assert!(!solo.contains("*Needs update:*"), "{solo}");

        // announced_release round-trips through state.json.
        let book = Book {
            announced_release: Some("0.1.10".into()),
            ..Default::default()
        };
        let rt = load(Some(&saved(&book)));
        assert_eq!(rt.announced_release.as_deref(), Some("0.1.10"));
    }
}
