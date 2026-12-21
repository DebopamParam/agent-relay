//! The one WebSocket of an app process to `/v2/ws` (build plan section 3). It carries the
//! device's sharing (jobs in, streams out) and its use of the pool (requests out, streams
//! in), multiplexed by request id.
//!
//! - Handshake: `challenge` → `hello` (Ed25519 over the nonce) → `welcome`. `refused`
//!   (close 4403), `upgrade_required` (4426) and a removed device (4401) stop the link: no
//!   reconnecting until the person acts.
//! - Any other close, an error, or 35 s without a message reconnects with backoff from 1 s
//!   doubling to 30 s, with jitter. Behind Cloudflare an idle socket is cut at about 100 s,
//!   so the app sends `status` every 5 s and a ping every 10 s.
//! - Flow control: a response stream may have `WINDOW` bytes unacknowledged. The consumer
//!   side acks as the local proxy passes data on; the donor side waits for the gateway's
//!   acks. A full window pauses that request only.
//! - When the socket drops, the gateway cancels this device's requests and requeues or ends
//!   its jobs, so the app does the same on its side: open requests end with an error and
//!   running jobs stop.

use crate::config::Device;
use crate::donor::Donor;
use crate::net::{self, Target};
use bytes::Bytes;
use futures_util::{SinkExt as _, StreamExt as _};
use protocol::frame::{self, MAX_FRAME};
use protocol::messages::{AccountStatus, Alerts, AskOutcome, NoticeKind, PoolView, Role, Usage};
use protocol::{close, handshake, Control, DeviceKey, RequestId};
use provider::{Meta, Provider};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Notify};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::Message;

/// `status` interval.
pub const STATUS: Duration = Duration::from_secs(5);
/// Client ping interval.
pub const PING: Duration = Duration::from_secs(10);
/// A socket that brought nothing for this long is taken for dead.
pub const IDLE: Duration = Duration::from_secs(35);
const HANDSHAKE: Duration = Duration::from_secs(10);
/// Longest a gateway may take to answer the WebSocket upgrade.
const UPGRADE_TIMEOUT: Duration = Duration::from_secs(15);
const OUTBOX: usize = 256;
/// Consumer acks are sent once this much is passed on, or when the stream's queue is empty.
pub const ACK_BATCH: u64 = 64 * 1024;

/// A socket's writer queue.
pub type Out = mpsc::Sender<Message>;

pub async fn send(out: &Out, msg: &Control) -> bool {
    out.send(Message::text(msg.encode())).await.is_ok()
}

/// Why the link stopped for good.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fatal {
    /// `refused`: unknown device, bad signature or clock skew.
    Refused(String),
    /// Below the gateway's minimum version.
    Upgrade(String),
    /// The admin removed the device.
    Revoked,
    /// This process ended the link ([`Link::shutdown`]).
    Stopped,
}

impl Fatal {
    pub fn message(&self) -> String {
        match self {
            Fatal::Refused(r) if r == "clock_skew" => {
                "The gateway refused this device: its clock is off by more than 5 minutes.".into()
            }
            Fatal::Refused(r) => format!(
                "The gateway refused this device ({r}). Ask the admin for a new invite and run relay join again."
            ),
            Fatal::Upgrade(min) => {
                format!("This app is too old for the gateway. Update relay to {min} or later.")
            }
            Fatal::Revoked => {
                "The admin removed this device from the relay. Ask for a new invite.".into()
            }
            Fatal::Stopped => "Stopped.".into(),
        }
    }
}

/// What the gateway said in `welcome`.
#[derive(Clone, Debug)]
pub struct Welcomed {
    pub hosted_access: Option<protocol::messages::HostedAccess>,
    pub person: String,
    pub roles: Vec<Role>,
    pub warning: Option<String>,
    /// The admin's shares for this device's donor, `{"claude": {"5h": 20, "week": 10}}`;
    /// null when the device does not share.
    pub shares: serde_json::Value,
    /// The gateway takes error reports (`error_report`).
    pub errors: bool,
    /// Slack alerts for this device's person; None from a gateway without them (do not send
    /// `ask_donors` then).
    pub alerts: Option<Alerts>,
    /// Providers the gateway advertised in `welcome`. Empty on gateways before 0.1.6.
    pub providers: Vec<String>,
}

/// The gateway's answer to `ask_donors`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskReply {
    pub outcome: AskOutcome,
    /// For `cooldown`: when the next ask is possible (Unix seconds).
    pub retry_at: Option<i64>,
    /// For `muted`: until when; None for "until the admin turns it back on".
    pub muted_until: Option<i64>,
}

/// A notice from the gateway the window shows (`come_online`, `login_not_renewed`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub kind: NoticeKind,
    pub text: String,
    /// When it came (Unix seconds).
    pub at: i64,
}

/// How many notices the link keeps for the window.
const NOTICES: usize = 5;

/// One response stream on the consumer side.
#[derive(Debug)]
pub enum Event {
    Head { status: u16, meta: Meta },
    Data(Bytes),
    End(Usage),
    Abort(String),
}

#[derive(Default)]
struct State {
    out: Option<Out>,
    welcome: Option<Welcomed>,
    fatal: Option<Fatal>,
    requests: HashMap<RequestId, mpsc::UnboundedSender<Event>>,
    /// Another app process of this device took over sharing (close 4409).
    replaced: bool,
    connects: u64,
    /// When the socket last came up or went down; None before the first try ended.
    since: Option<Instant>,
    /// [`Link::send_logs`] waiting for the upload's outcome.
    logs_waiter: Option<tokio::sync::oneshot::Sender<Result<String, String>>>,
    last_logs_sent: Option<Instant>,
    /// An upload is running.
    uploading: bool,
    /// [`Link::ask_donors`] waiting for `ask_donors_result`.
    ask_waiter: Option<tokio::sync::oneshot::Sender<AskReply>>,
    /// The latest notices worth showing in the window, oldest first.
    notices: std::collections::VecDeque<Notice>,
    /// The gateway's last `pool`: None before one came on this socket (or from a gateway
    /// without it), Some(None) while the admin does not show the pool.
    pool: Option<Option<PoolView>>,
}

pub struct Link {
    pub hosted: crate::hosted::Hosted,
    pub device: Device,
    key: DeviceKey,
    target: Target,
    pub version: String,
    state: Mutex<State>,
    /// A change worth a `status` now, or the end of the link.
    pub changed: Arc<Notify>,
    /// Set when the link connects, closes or stops.
    pub up: Notify,
    pub donor: Option<Arc<Donor>>,
    pub accounts: BTreeMap<String, Arc<Donor>>,
    quiet: bool,
    /// Set by [`Link::shutdown`].
    quit: tokio::sync::watch::Sender<bool>,
    /// Makes the zip "Send logs" uploads.
    log_source: Mutex<crate::logs::Source>,
}

#[derive(Debug)]
pub enum ReqError {
    /// The link stopped: the device cannot use the pool.
    Fatal(Fatal),
    /// Not connected within the wait.
    Offline,
    /// This device does not use the pool.
    NotUser,
    /// The connected gateway does not support this provider yet.
    Unsupported,
}

impl Link {
    pub fn new(device: Device, key: DeviceKey, donor: Option<Arc<Donor>>) -> Result<Link, String> {
        let target = Target::parse(&device.gateway)?;
        Ok(Link {
            hosted: donor
                .as_ref()
                .map(|d| crate::hosted::Hosted::load(&d.paths, &key))
                .unwrap_or_default(),
            device,
            key,
            target,
            version: crate::config::version(),
            state: Mutex::new(State::default()),
            changed: donor
                .as_ref()
                .map(|d| d.changed.clone())
                .unwrap_or_default(),
            up: Notify::new(),
            donor,
            accounts: BTreeMap::new(),
            quiet: std::env::var_os("RELAY_QUIET").is_some(),
            quit: tokio::sync::watch::channel(false).0,
            log_source: Mutex::new(Arc::new(crate::logs::bundle)),
        })
    }

    /// Sets what "Send logs" uploads (the desktop app adds its own files).
    pub fn set_log_source(&self, source: crate::logs::Source) {
        *self.log_source.lock().unwrap_or_else(|e| e.into_inner()) = source;
    }

    /// "Send logs", pressed by the person: asks the gateway for an upload token, uploads the
    /// zip, and returns the upload's id. Errors are for the person.
    pub async fn send_logs(self: &Arc<Self>) -> Result<String, String> {
        if !self.wait_up(Duration::from_secs(10)).await {
            return Err("Not connected to the relay gateway. Try again once connected.".into());
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let out = {
            let mut s = self.lock();
            if let Some(at) = s.last_logs_sent {
                let elapsed = at.elapsed();
                if elapsed < Duration::from_secs(30) {
                    let left = (Duration::from_secs(30) - elapsed).as_secs().max(1);
                    return Err(format!(
                        "Logs were just sent. Wait {left} seconds before sending again."
                    ));
                }
            }
            if s.logs_waiter.is_some() {
                return Err("Logs are already being sent.".into());
            }
            s.logs_waiter = Some(tx);
            s.out.clone()
        };
        let sent = match out {
            Some(out) => send(&out, &Control::LogsOffer {}).await,
            None => false,
        };
        if !sent {
            self.lock().logs_waiter = None;
            return Err("Not connected to the relay gateway. Try again once connected.".into());
        }
        match tokio::time::timeout(Duration::from_secs(20), rx).await {
            Ok(Ok(Ok(id))) => {
                self.lock().last_logs_sent = Some(Instant::now());
                Ok(id)
            }
            Ok(Ok(Err(e))) => Err(e),
            Ok(Err(_)) | Err(_) => {
                self.lock().logs_waiter = None;
                Err(
                    "The gateway did not accept a log upload right now (cooldown is 30 seconds). Try again shortly."
                        .into(),
                )
            }
        }
    }

    /// "Ask donors to come online", pressed by the person: asks the gateway to post to the
    /// relay's Slack channel, and returns its answer. Errors are for the person.
    pub async fn ask_donors(self: &Arc<Self>) -> Result<AskReply, String> {
        const OFFLINE: &str = "Not connected to the relay gateway. Try again once connected.";
        if !self.wait_up(Duration::from_secs(10)).await {
            return Err(OFFLINE.into());
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let out = {
            let mut s = self.lock();
            if !s.welcome.as_ref().is_some_and(|w| w.alerts.is_some()) {
                return Err("This relay gateway cannot post to Slack yet.".into());
            }
            if s.ask_waiter.is_some() {
                return Err("Already asking. Wait for the answer.".into());
            }
            s.ask_waiter = Some(tx);
            s.out.clone()
        };
        let sent = match out {
            Some(out) => send(&out, &Control::AskDonors {}).await,
            None => false,
        };
        if !sent {
            self.lock().ask_waiter = None;
            return Err(OFFLINE.into());
        }
        match tokio::time::timeout(Duration::from_secs(30), rx).await {
            Ok(Ok(r)) => Ok(r),
            Ok(Err(_)) | Err(_) => {
                self.lock().ask_waiter = None;
                Err("The gateway did not answer. Try again in a minute.".into())
            }
        }
    }

    /// The latest notices worth showing, oldest first.
    pub fn notices(&self) -> Vec<Notice> {
        self.lock().notices.iter().cloned().collect()
    }

    /// A notice from the gateway: on the terminal, and kept for the window if it asks the
    /// person to do something.
    fn notice(&self, kind: NoticeKind, text: String) {
        self.say(&text);
        if matches!(
            kind,
            NoticeKind::ComeOnline | NoticeKind::LoginNotRenewed | NoticeKind::UpdateAvailable
        ) {
            let mut s = self.lock();
            if s.notices.len() >= NOTICES {
                s.notices.pop_front();
            }
            s.notices.push_back(Notice {
                kind,
                text,
                at: crate::config::now() as i64,
            });
        }
    }

    /// `logs_request`: upload the zip with the token. Tells a waiting [`Link::send_logs`].
    fn upload_logs(self: &Arc<Self>, upload_id: String, token: String) {
        {
            let mut s = self.lock();
            if s.uploading {
                return;
            }
            s.uploading = true;
        }
        let me = self.clone();
        tokio::spawn(async move {
            let source = me
                .log_source
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let device = me.device.clone();
            let zip = tokio::task::spawn_blocking(move || source(&device))
                .await
                .unwrap_or_else(|_| Err("Cannot collect the logs.".into()));
            let result = match zip {
                Ok(zip) => crate::logs::upload(&me.target, &token, &zip)
                    .await
                    .map(|_| upload_id.clone()),
                Err(e) => Err(e),
            };
            match &result {
                Ok(id) => me.say(&format!("logs sent to the gateway ({id})")),
                Err(e) => me.say(&format!("! logs not sent: {e}")),
            }
            let waiter = {
                let mut s = me.lock();
                s.uploading = false;
                s.logs_waiter.take()
            };
            if let Some(w) = waiter {
                let _ = w.send(result);
            }
        });
    }

    /// Sends queued error reports, if the gateway takes them.
    async fn send_errors(&self, out: &Out) {
        if !self.lock().welcome.as_ref().is_some_and(|w| w.errors) || !crate::obs::pending() {
            return;
        }
        let mut events = crate::obs::take().into_iter();
        while let Some(event) = events.next() {
            if !send(
                out,
                &Control::ErrorReport {
                    event: event.clone(),
                },
            )
            .await
            {
                let mut rest = vec![event];
                rest.extend(events);
                crate::obs::requeue(rest);
                return;
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn fatal(&self) -> Option<Fatal> {
        self.lock().fatal.clone()
    }

    pub fn hosted_owner(
        &self,
        id: Option<&str>,
        change: impl Fn(&mut protocol::messages::HostedOwner),
    ) -> Result<(), String> {
        let messages = self.hosted.set_owner(id, change)?;
        for msg in messages {
            self.lock()
                .out
                .as_ref()
                .ok_or("Gateway offline. Use remote owner controls.")?
                .try_send(Message::text(msg.encode()))
                .map_err(|_| "Gateway busy. Try again.")?;
        }
        Ok(())
    }

    pub fn welcome(&self) -> Option<Welcomed> {
        self.lock().welcome.clone()
    }

    /// The read-only pool summary, while the admin shows the pool in the apps (see
    /// [`State::pool`]).
    pub fn pool(&self) -> Option<Option<PoolView>> {
        self.lock().pool.clone()
    }

    pub fn connected(&self) -> bool {
        let s = self.lock();
        s.out.is_some() && s.welcome.is_some()
    }

    /// How long the link has been without a welcomed socket: zero while connected, and
    /// counted from the first try that failed (or the last socket that closed).
    pub fn offline_for(&self) -> Duration {
        let s = self.lock();
        if s.out.is_some() && s.welcome.is_some() {
            return Duration::ZERO;
        }
        s.since.map(|t| t.elapsed()).unwrap_or(Duration::ZERO)
    }

    /// Ends the link: the socket closes normally, open requests end, jobs stop, and
    /// [`Link::run`] returns [`Fatal::Stopped`].
    pub fn shutdown(&self) {
        self.quit.send_replace(true);
    }

    fn quitting(&self) -> bool {
        *self.quit.borrow()
    }

    /// Resolves once [`Link::shutdown`] was called.
    async fn quit_called(&self) {
        let mut rx = self.quit.subscribe();
        let _ = rx.wait_for(|q| *q).await;
    }

    /// Whether another process of this device took over sharing (close 4409).
    pub fn replaced(&self) -> bool {
        self.lock().replaced
    }

    fn say(&self, text: &str) {
        if !self.quiet {
            crate::say(text);
        }
    }

    /// Waits until the link is up (true), stopped or the time is over (false).
    pub async fn wait_up(&self, within: Duration) -> bool {
        let end = Instant::now() + within;
        loop {
            let up = self.up.notified();
            tokio::pin!(up);
            up.as_mut().enable();
            if self.connected() {
                return true;
            }
            if self.fatal().is_some() {
                return false;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let _ = tokio::time::timeout(left, up).await;
        }
    }

    /// Runs the link until it stops for good. Reconnects on anything else.
    pub async fn run(self: Arc<Self>) -> Fatal {
        let mut backoff = 1.0f64;
        loop {
            let started = Instant::now();
            let code = if self.quitting() {
                Ok(None)
            } else {
                self.session().await
            };
            let welcomed = self.cleanup();
            if self.quitting() {
                self.lock().fatal = Some(Fatal::Stopped);
                self.up.notify_waiters();
                self.changed.notify_waiters();
                return Fatal::Stopped;
            }
            match code {
                Ok(Some(c)) if c == close::REFUSED => {
                    // A refusal without a `refused` message: as unknown device.
                    self.stop(Fatal::Refused("refused".into()));
                }
                Ok(Some(c)) if c == close::UPGRADE => {
                    self.stop(Fatal::Upgrade("a newer version".into()));
                }
                Ok(Some(c)) if c == close::REVOKED => self.stop(Fatal::Revoked),
                Ok(Some(c)) if c == close::REPLACED => {
                    self.lock().replaced = true;
                    self.say("another relay process on this device took over sharing; this one keeps using the pool only");
                }
                Ok(_) => self.say("connection to the gateway closed, reconnecting"),
                Err(e) => self.say(&format!("gateway unreachable ({e}), retrying")),
            }
            if let Some(f) = self.fatal() {
                self.up.notify_waiters();
                self.changed.notify_waiters();
                return f;
            }
            if welcomed && started.elapsed() > Duration::from_secs(30) {
                backoff = 1.0;
            }
            // Full jitter keeps a gateway restart from being met by every app at once.
            let wait = backoff * (0.5 + jitter() * 0.5);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs_f64(wait)) => {}
                _ = self.quit_called() => {}
            }
            backoff = (backoff * 2.0).min(30.0);
        }
    }

    fn stop(&self, fatal: Fatal) {
        self.say(&fatal.message());
        self.lock().fatal = Some(fatal);
    }

    /// The socket closed: open requests end, jobs stop. Returns whether it was welcomed.
    fn cleanup(&self) -> bool {
        let (requests, welcomed) = {
            let mut s = self.lock();
            s.out = None;
            s.pool = None;
            let welcomed = s.welcome.take().is_some();
            if welcomed || s.since.is_none() {
                s.since = Some(Instant::now());
            }
            (std::mem::take(&mut s.requests), welcomed)
        };
        for tx in requests.into_values() {
            let _ = tx.send(Event::Abort("connection to the gateway lost".into()));
        }
        for d in self.donor.iter().chain(self.accounts.values()) {
            d.drop_all();
        }
        self.up.notify_waiters();
        welcomed
    }

    fn ws_url(&self) -> String {
        format!(
            "{}://{}{}/v2/ws",
            if self.target.tls { "wss" } else { "ws" },
            self.target.authority(),
            self.target.path
        )
    }

    /// One connection: handshake, then the reader until it closes. Returns the close code.
    async fn session(self: &Arc<Self>) -> Result<Option<u16>, String> {
        let stream = net::connect(&self.target)
            .await
            .map_err(|e| e.kind().to_string())?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_FRAME))
            .max_frame_size(Some(MAX_FRAME));
        // A gateway (or a proxy in front of it) that takes the connection and never answers the
        // upgrade must not hold the link: without this it would neither connect nor retry.
        let (ws, _) = tokio::time::timeout(
            UPGRADE_TIMEOUT,
            tokio_tungstenite::client_async_with_config(self.ws_url(), stream, Some(config)),
        )
        .await
        .map_err(|_| "no answer to the upgrade".to_string())?
        .map_err(|e| short_error(&e.to_string()))?;
        let (mut sink, mut stream) = ws.split();

        // challenge → hello → welcome
        let challenge = match next_control(&mut stream).await {
            Ok(Ok(Ok(c))) => c,
            Ok(Err(code)) => return Ok(code),
            _ => return Err("no challenge".into()),
        };
        let Control::Challenge { nonce, .. } = challenge else {
            return Err("expected a challenge".into());
        };
        let nonce = handshake::parse_nonce(&nonce).map_err(|_| "bad challenge".to_string())?;
        let time = crate::config::now() as i64;
        let hello = Control::Hello {
            device_id: self.device.device_id.clone(),
            version: self.version.clone(),
            os: crate::config::os(),
            time,
            signature: self.key.sign_hello(&nonce, &self.device.device_id, time),
        };
        sink.send(Message::text(hello.encode()))
            .await
            .map_err(|_| "send failed".to_string())?;
        let welcome = loop {
            match next_control(&mut stream).await {
                Ok(Ok(Ok(Control::Welcome {
                    person,
                    roles,
                    warning,
                    shares,
                    errors,
                    alerts,
                    providers,
                    hosted_access,
                    ..
                }))) => {
                    break Welcomed {
                        person,
                        roles,
                        warning,
                        shares,
                        errors,
                        alerts,
                        providers,
                        hosted_access,
                    }
                }
                Ok(Ok(Ok(Control::Refused { reason }))) => {
                    self.stop(Fatal::Refused(reason));
                    return Ok(None);
                }
                Ok(Ok(Ok(Control::UpgradeRequired { min_version }))) => {
                    self.stop(Fatal::Upgrade(min_version));
                    return Ok(None);
                }
                Ok(Ok(Ok(Control::Notice { kind, text }))) => self.notice(kind, text),
                Ok(Err(code)) => return Ok(code),
                _ => return Err("no welcome".into()),
            }
        };
        if let Some(w) = &welcome.warning {
            self.say(w);
        }

        let (out, mut rx) = mpsc::channel::<Message>(OUTBOX);
        let connects = {
            let mut s = self.lock();
            s.out = Some(out.clone());
            s.welcome = Some(welcome);
            s.since = Some(Instant::now());
            s.connects += 1;
            s.connects
        };
        if connects > 1 {
            self.say("reconnected to the gateway");
        }
        self.up.notify_waiters();

        // Writer: the queue, a ping every 10 s.
        let writer = tokio::spawn(async move {
            let mut ping = tokio::time::interval(PING);
            ping.tick().await;
            loop {
                tokio::select! {
                    msg = rx.recv() => {
                        let Some(msg) = msg else { break };
                        let closing = matches!(msg, Message::Close(_));
                        if sink.send(msg).await.is_err() || closing {
                            break;
                        }
                    }
                    _ = ping.tick() => {
                        if sink.send(Message::Ping(Bytes::new())).await.is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = sink.close().await;
        });
        // Status: every 5 s and on change.
        let me = self.clone();
        let status_out = out.clone();
        let status = tokio::spawn(async move {
            loop {
                let msg = me.status();
                if !send(&status_out, &msg).await {
                    break;
                }
                if matches!(msg, Control::Status { share: true, .. }) {
                    me.hosted.status(&me, &status_out).await;
                }
                me.send_errors(&status_out).await;
                let changed = me.changed.notified();
                let _ = tokio::time::timeout(STATUS, changed).await;
            }
        });

        let mut code = None;
        loop {
            let next = tokio::select! {
                n = tokio::time::timeout(IDLE, stream.next()) => n,
                _ = self.quit_called() => {
                    let _ = out
                        .send(Message::Close(Some(CloseFrame {
                            code: CloseCode::Normal,
                            reason: "app stopped".into(),
                        })))
                        .await;
                    break;
                }
            };
            match next {
                Err(_) => {
                    self.say("the gateway went quiet, reconnecting");
                    break;
                }
                Ok(None) | Ok(Some(Err(_))) => break,
                Ok(Some(Ok(msg))) => match msg {
                    Message::Text(t) => match Control::decode(&t) {
                        Ok(c) => {
                            if !self.control(c, &out).await {
                                break;
                            }
                        }
                        Err(_) => {
                            let _ = out
                                .send(Message::Close(Some(CloseFrame {
                                    code: CloseCode::from(close::PROTOCOL),
                                    reason: "malformed message".into(),
                                })))
                                .await;
                            break;
                        }
                    },
                    Message::Binary(b) => self.binary(b, &out).await,
                    Message::Close(f) => {
                        code = close_code(f);
                        break;
                    }
                    _ => {}
                },
            }
        }
        status.abort();
        drop(out);
        self.lock().out = None;
        let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
        Ok(code)
    }

    fn supports_locked(st: &State, provider: Provider) -> bool {
        if provider != Provider::Antigravity {
            return true;
        }
        st.welcome.as_ref().is_some_and(|w| {
            w.providers.iter().any(|p| p == provider.as_str())
                || w.shares.get(provider.as_str()).is_some()
        })
    }

    /// Whether the connected gateway accepts requests for `provider`.
    pub fn supports(&self, provider: Provider) -> bool {
        Self::supports_locked(&self.lock(), provider)
    }

    /// The `status` for now.
    fn status(&self) -> Control {
        let (replaced, share_antigravity) = {
            let st = self.lock();
            (
                st.replaced,
                st.welcome
                    .as_ref()
                    .is_some_and(|w| w.shares.get(Provider::Antigravity.as_str()).is_some()),
            )
        };
        let include = |p: Provider| p != Provider::Antigravity || share_antigravity;
        let share = self.donor.is_some() && self.device.shares() && !replaced;
        let (mut logins, slots, owner, mut renew_failed) = match (&self.donor, share) {
            (Some(d), true) => d.report(),
            _ => (Vec::new(), 1, serde_json::Value::Null, Vec::new()),
        };
        logins.retain(|&p| include(p) && !self.hosted.has(p, None));
        renew_failed.retain(|&p| include(p));
        let mut accounts = Vec::new();
        if let Some(donor) = self.donor.as_ref().filter(|_| share) {
            let owner_paused = donor.owner().paused;
            for &p in &donor.providers {
                if !include(p) {
                    continue;
                }
                let folder = crate::login_finder::primary_folder(&donor.logins, p);
                accounts.push(account_status(
                    donor,
                    &folder,
                    None,
                    logins.contains(&p),
                    renew_failed.contains(&p),
                    serde_json::Value::Null,
                ));
            }
            for (key, account) in &self.accounts {
                let folder = account.folder.as_ref().expect("extra account");
                let p = folder.provider;
                if !include(p) {
                    continue;
                }
                let (logins, _, _, renew_failed) = account.report();
                let mut owner = account.owner();
                if owner_paused.contains(&p) && !owner.paused.contains(&p) {
                    owner.paused.push(p);
                }
                accounts.push(account_status(
                    account,
                    folder,
                    Some(key.clone()),
                    logins.contains(&p),
                    renew_failed.contains(&p),
                    owner.to_json(),
                ));
            }
        }
        for a in &mut accounts {
            if self.hosted.has(a.provider, a.key.as_deref()) {
                a.available = false;
                a.codex_usage = None;
                a.antigravity_usage = None;
            }
        }
        Control::Status {
            logins,
            slots,
            owner,
            version: self.version.clone(),
            share,
            renew_failed,
            pool: true,
            accounts,
        }
    }

    /// Handles one control message. False closes the socket.
    async fn control(self: &Arc<Self>, msg: Control, out: &Out) -> bool {
        match msg {
            Control::HostedState(_)
            | Control::HostedChallenge { .. }
            | Control::HostedRefresh { .. } => self.hosted.control(self, msg, out).await,
            Control::HostedToken(_)
            | Control::HostedOffer(_)
            | Control::HostedRevoke { .. }
            | Control::HostedOwner { .. } => return false,
            Control::ResHead { id, status, meta } => self.event(id, Event::Head { status, meta }),
            Control::ResEnd { id, usage, .. } => {
                self.event(id, Event::End(usage));
                self.lock().requests.remove(&id);
            }
            Control::ResAbort { id, reason } => {
                self.event(id, Event::Abort(reason));
                self.lock().requests.remove(&id);
            }
            Control::Cancel { id, reason } => {
                let tx = self.lock().requests.remove(&id);
                match tx {
                    Some(tx) => {
                        let _ = tx.send(Event::Abort(reason));
                    }
                    None => {
                        for d in self.donor.iter().chain(self.accounts.values()) {
                            d.cancel(id);
                        }
                    }
                }
            }
            Control::Job {
                id,
                account,
                provider,
                path,
                headers,
                body_len,
                rid,
            } => match account
                .as_ref()
                .map_or(self.donor.as_ref(), |key| self.accounts.get(key))
                .filter(|d| {
                    d.providers.contains(&provider)
                        && !self.hosted.has(provider, account.as_deref())
                }) {
                Some(d) => {
                    d.job(out.clone(), id, provider, path, headers, body_len, rid)
                        .await
                }
                None => {
                    send(
                        out,
                        &Control::Cancel {
                            id,
                            reason: "not sharing".into(),
                        },
                    )
                    .await;
                }
            },
            Control::Ack { id, bytes } => {
                for d in self.donor.iter().chain(self.accounts.values()) {
                    d.ack(id, bytes);
                }
            }
            Control::DonorView { view, accounts } => {
                if let Some(d) = &self.donor {
                    d.set_view(view);
                }
                for (key, view) in accounts {
                    if let Some(d) = self.accounts.get(&key) {
                        d.set_view(view);
                    }
                }
            }
            Control::Notice { kind, text } => self.notice(kind, text),
            Control::Pool { view } => self.lock().pool = Some(view),
            Control::UpgradeRequired { min_version } => {
                self.stop(Fatal::Upgrade(min_version));
                return false;
            }
            Control::Refused { reason } => {
                self.stop(Fatal::Refused(reason));
                return false;
            }
            Control::Welcome {
                person,
                roles,
                warning,
                shares,
                errors,
                alerts,
                providers,
                hosted_access,
                ..
            } => {
                self.lock().welcome = Some(Welcomed {
                    person,
                    roles,
                    warning,
                    shares,
                    errors,
                    alerts,
                    providers,
                    hosted_access,
                });
                self.changed.notify_one();
            }
            Control::AskDonorsResult {
                outcome,
                retry_at,
                muted_until,
            } => {
                let waiter = self.lock().ask_waiter.take();
                if let Some(w) = waiter {
                    let _ = w.send(AskReply {
                        outcome,
                        retry_at,
                        muted_until,
                    });
                }
            }
            Control::LogsRequest { upload_id, token } => {
                if token.starts_with("lgt_") {
                    self.upload_logs(upload_id, token);
                }
            }
            Control::Challenge { .. }
            | Control::Hello { .. }
            | Control::Status { .. }
            | Control::LogsOffer {}
            | Control::AskDonors {}
            | Control::ErrorReport { .. } => return false,
            Control::Req { .. } => return false,
        }
        true
    }

    fn event(&self, id: RequestId, event: Event) {
        let tx = self.lock().requests.get(&id).cloned();
        if let Some(tx) = tx {
            let _ = tx.send(event);
        }
    }

    async fn binary(&self, data: Bytes, out: &Out) {
        let Ok((id, chunk)) = frame::decode(&data) else {
            return;
        };
        let tx = self.lock().requests.get(&id).cloned();
        match tx {
            Some(tx) => {
                let _ = tx.send(Event::Data(data.slice(data.len() - chunk.len()..)));
            }
            None => {
                for d in self.donor.iter().chain(self.accounts.values()) {
                    d.frame(out.clone(), id, &data).await;
                }
            }
        }
    }

    // --- The device as a consumer ----------------------------------------------------

    /// Sends a request to the pool. The answer comes as events on the returned stream.
    pub async fn request(
        self: &Arc<Self>,
        provider: Provider,
        path: String,
        query: String,
        headers: Vec<(String, String)>,
        body: Bytes,
        rid: Option<String>,
    ) -> Result<Stream, ReqError> {
        if !self.device.uses() {
            return Err(ReqError::NotUser);
        }
        if !self.wait_up(Duration::from_secs(15)).await {
            return Err(match self.fatal() {
                Some(f) => ReqError::Fatal(f),
                None => ReqError::Offline,
            });
        }
        let id = RequestId::random();
        let (tx, rx) = mpsc::unbounded_channel();
        let out = {
            let mut s = self.lock();
            if !Self::supports_locked(&s, provider) {
                return Err(ReqError::Unsupported);
            }
            let Some(out) = s.out.clone() else {
                return Err(ReqError::Offline);
            };
            s.requests.insert(id, tx);
            out
        };
        let mut stream = Stream {
            link: self.clone(),
            id,
            rx,
            out: out.clone(),
            unacked: 0,
            done: false,
        };
        let req = Control::Req {
            id,
            provider,
            path,
            query,
            headers,
            body_len: body.len() as u64,
            rid,
        };
        let mut ok = send(&out, &req).await;
        for f in frame::split(id, &body) {
            if !ok {
                break;
            }
            ok = out.send(Message::Binary(Bytes::from(f))).await.is_ok();
        }
        if !ok {
            stream.done = true;
            self.lock().requests.remove(&id);
            return Err(ReqError::Offline);
        }
        Ok(stream)
    }
}

/// The consumer side of one request: its events, and the acks of what was passed on.
/// Dropped before the end, it cancels the request.
pub struct Stream {
    link: Arc<Link>,
    id: RequestId,
    rx: mpsc::UnboundedReceiver<Event>,
    out: Out,
    unacked: u64,
    done: bool,
}

impl Stream {
    pub fn id(&self) -> RequestId {
        self.id
    }

    /// The next event. Data passed on before this call is acknowledged first.
    pub async fn next(&mut self) -> Option<Event> {
        if self.unacked > 0 && (self.unacked >= ACK_BATCH || self.rx.is_empty()) {
            let bytes = std::mem::take(&mut self.unacked);
            let _ = self
                .out
                .send(Message::text(Control::Ack { id: self.id, bytes }.encode()))
                .await;
        }
        let event = self.rx.recv().await;
        match &event {
            Some(Event::Data(d)) => self.unacked += frame::cost(d.len()),
            Some(Event::End(_)) | Some(Event::Abort(_)) | None => self.done = true,
            Some(Event::Head { .. }) => {}
        }
        event
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.link.lock().requests.remove(&self.id);
        if !self.done {
            let msg = Control::Cancel {
                id: self.id,
                reason: "client_gone".into(),
            };
            let _ = self.out.try_send(Message::text(msg.encode()));
        }
    }
}

type WsRead = futures_util::stream::SplitStream<tokio_tungstenite::WebSocketStream<net::Stream>>;

/// The next control message during the handshake: Ok(decoded), Err(close code) when the
/// socket closed; the outer error is the timeout.
async fn next_control(
    stream: &mut WsRead,
) -> Result<Result<Result<Control, protocol::MessageError>, Option<u16>>, tokio::time::error::Elapsed>
{
    tokio::time::timeout(HANDSHAKE, async {
        loop {
            match stream.next().await {
                Some(Ok(Message::Text(t))) => return Ok(Control::decode(&t)),
                Some(Ok(Message::Close(f))) => return Err(close_code(f)),
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => return Err(None),
            }
        }
    })
    .await
}

fn close_code(frame: Option<CloseFrame>) -> Option<u16> {
    frame.map(|f| u16::from(f.code))
}

fn short_error(text: &str) -> String {
    text.chars().take(120).collect()
}

pub(crate) fn jitter() -> f64 {
    let mut b = [0u8; 2];
    let _ = getrandom(&mut b);
    f64::from(u16::from_le_bytes(b)) / 65535.0
}

fn getrandom(buf: &mut [u8]) -> bool {
    // A token is random bytes from the OS; two of them are enough jitter.
    let t = protocol::token_hex(buf.len());
    for (i, b) in buf.iter_mut().enumerate() {
        *b = u8::from_str_radix(&t[i * 2..i * 2 + 2], 16).unwrap_or(0);
    }
    true
}

fn account_status(
    donor: &Donor,
    folder: &crate::login_finder::Folder,
    key: Option<String>,
    available: bool,
    renew_failed: bool,
    owner: serde_json::Value,
) -> AccountStatus {
    AccountStatus {
        key,
        provider: folder.provider,
        available,
        owner,
        renew_failed,
        folder: folder.label(),
        email: donor
            .logins
            .identity(folder.provider)
            .email
            .filter(|e| e.len() <= 254),
        antigravity_usage: (folder.provider == Provider::Antigravity)
            .then(|| donor.antigravity_usage())
            .flatten()
            .map(|reading| provider::antigravity::AntigravityShareReading {
                read_at: reading.read_at,
                gemini: reading.quota.gemini(),
            }),
        codex_usage: (folder.provider == Provider::Codex && donor.codex_usage_target.is_some())
            .then(|| protocol::messages::CodexUsageReport {
                reading: donor.codex_usage(),
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Device, Paths};
    use crate::donor::{Donor, Logins, Settings};
    use protocol::DeviceKey;

    #[test]
    fn status_omits_antigravity_for_older_gateways_until_welcome_enables_it() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().join("relay"),
        };
        let agy_dir = dir.path().join("agy");
        std::fs::create_dir_all(&agy_dir).unwrap();
        std::fs::write(
            agy_dir.join("antigravity-oauth-token"),
            r#"{"auth_method":"consumer","token":{"access_token":"tok-1","expiry":"2099-01-01T00:00:00Z"}}"#,
        )
        .unwrap();
        let logins = Logins {
            codex_home: dir.path().join("codex"),
            claude_dir: dir.path().join("claude"),
            claude_json: dir.path().join(".claude.json"),
            antigravity_dir: agy_dir,
            items: None,
        };
        let donor = Arc::new(
            Donor::new(
                paths.clone(),
                "http://127.0.0.1:8787".into(),
                logins,
                Settings {
                    slots: 1,
                    stop_at: 100.0,
                },
            )
            .unwrap(),
        );
        let device = Device {
            gateway: "http://127.0.0.1:8787".into(),
            device_id: "dev_1".into(),
            person: "Ada".into(),
            roles: vec![Role::Shares],
            own_donor: None,
        };
        let link = Link::new(device, DeviceKey::generate(), Some(donor)).unwrap();

        // 0.1.5 gateway welcome: no `providers`, `shares` has only codex/claude.
        link.lock().welcome = Some(Welcomed {
            hosted_access: None,
            person: "Ada".into(),
            roles: vec![Role::Shares],
            warning: None,
            shares: serde_json::json!({"codex": {"5h": 20, "week": 20}}),
            errors: false,
            alerts: None,
            providers: vec![],
        });
        assert!(!link.supports(Provider::Antigravity));
        let encoded = link.status().encode();
        assert!(
            !encoded.contains("antigravity"),
            "0.1.5-compatible status must not emit antigravity: {encoded}"
        );

        // 0.1.6 gateway welcome with antigravity share enabled.
        link.lock().welcome = Some(Welcomed {
            hosted_access: None,
            person: "Ada".into(),
            roles: vec![Role::Shares],
            warning: None,
            shares: serde_json::json!({"antigravity": {"5h": 20, "week": 20}}),
            errors: false,
            alerts: None,
            providers: vec!["codex".into(), "claude".into(), "antigravity".into()],
        });
        assert!(link.supports(Provider::Antigravity));
        let encoded = link.status().encode();
        assert!(encoded.contains("\"antigravity\""), "{encoded}");
    }
}
