//! Opt-in gateway execution. Only Grant (owner policy and a control-key digest)
//! crosses the persistence boundary. A slot is a device's provider + folder key,
//! encoded by SharedAccount::donor_id and the provider for default logins.
use crate::{
    http::{api_error, json_body, json_ok, Req},
    relay::{Inner, Piece, Relay},
    ws::Out,
};
use axum::response::Response;
use policy::request::digest;
use protocol::{
    messages::{HostedAccess, HostedOffer, HostedOwner, HostedState, HostedToken},
    Control,
};
use provider::{Provider, Window};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
    time::{Duration, Instant},
};
use upstream::{antigravity::Catalog, net::Target};
use zeroize::Zeroizing;

mod execute;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Grant {
    device: String,
    donor: String,
    provider: Provider,
    owner: HostedOwner,
    revision: u64,
    revoked: bool,
    stop_at: f64,
    offline: u32,
}

struct Challenge {
    conn: u64,
    nonce: String,
    generation: String,
    deadline: Instant,
}

// Deliberately no Debug, Serialize or Clone. No bearer ever enters policy or a job.
struct Lease {
    token: Zeroizing<String>,
    account: Option<String>,
    generation: String,
    id: String,
    expiry: f64,
    expiry_clock: Instant,
    until: f64,
    deadline: Instant,
    fresh: f64,
    next_poll: Instant,
    poll: Option<tokio::task::AbortHandle>,
    catalog: Option<Arc<Catalog>>,
}
impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(task) = self.poll.take() {
            task.abort();
        }
    }
}
impl Lease {
    fn renew_presence(&mut self, offline: u32) {
        self.until = self.expiry.min(crate::now() + f64::from(offline));
        self.deadline = self
            .expiry_clock
            .min(Instant::now() + Duration::from_secs(offline.into()));
    }
    fn valid(&self) -> bool {
        crate::now() < self.until && Instant::now() < self.deadline
    }
}

#[derive(Default)]
struct Slot {
    challenge: Option<Challenge>,
    lease: Option<Lease>,
    rejected: Option<String>,
    generation: String,
    refresh_sent: Option<u64>,
    conn: Option<u64>,
    expired: bool,
}
#[derive(Default)]
pub struct Vault {
    pub access: Option<HostedAccess>,
    slots: HashMap<String, Slot>,
    standin: Option<Target>,
}

impl Vault {
    pub fn configure(&mut self, public_url: &str) -> Result<(), String> {
        if std::env::var("RELAY_HOSTED_ACCESS_TOKENS").as_deref() != Ok("1") {
            return Ok(());
        }
        let public = Target::parse(public_url)?;
        // The test transport is unavailable in release builds, and only accepts
        // literal loopback on both ends. Never honor app upstream overrides.
        #[cfg(debug_assertions)]
        if let Ok(url) = std::env::var("RELAY_HOSTED_TEST_UPSTREAM") {
            let t = Target::parse(&url)?;
            if !matches!(t.host.as_str(), "127.0.0.1" | "::1")
                || !matches!(public.host.as_str(), "127.0.0.1" | "::1")
            {
                return Err("Hosted test endpoints must be loopback".into());
            }
            self.standin = Some(t);
        }
        if !public.tls && self.standin.is_none() {
            return Err("Hosted access requires an HTTPS public URL".into());
        }
        let providers: Vec<_> = std::env::var("RELAY_HOSTED_PROVIDERS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(|p| Provider::parse(p).ok_or("Unknown hosted provider"))
            .collect::<Result<_, _>>()?;
        let max_offline_seconds = std::env::var("RELAY_HOSTED_MAX_OFFLINE_SECONDS")
            .unwrap_or_else(|_| "43200".into())
            .parse::<u32>()
            .ok()
            .filter(|s| *s > 0)
            .ok_or("Invalid hosted offline limit")?;
        if !providers.is_empty() {
            self.access = Some(HostedAccess {
                version: 1,
                providers,
                max_offline_seconds,
            });
        }
        Ok(())
    }
    fn target(&self, p: Provider, usage: bool) -> Target {
        if let Some(target) = &self.standin {
            let mut target = target.clone();
            if usage && p == Provider::Codex {
                target.path.push_str("/wham/usage");
            }
            return target;
        }
        Target::parse(match p {
            Provider::Codex if usage => upstream::CODEX_USAGE,
            Provider::Codex => "https://chatgpt.com/backend-api/codex",
            Provider::Claude => "https://api.anthropic.com",
            Provider::Antigravity => provider::antigravity::UPSTREAM,
        })
        .expect("fixed provider endpoint")
    }
}

fn state(inner: &Inner, key: &str) -> Option<HostedState> {
    let g = inner.v2.hosted.get(key)?;
    let slot = inner.hosted.slots.get(key);
    let lease = slot.and_then(|s| s.lease.as_ref());
    let status = if g.revoked {
        "revoked"
    } else if slot.is_some_and(|s| s.rejected.is_some()) {
        "login_rejected"
    } else if slot.is_some_and(|s| s.expired) {
        "token_expired"
    } else if let Some(l) = lease {
        if g.owner.paused {
            "paused"
        } else if l.fresh <= crate::now() {
            "quota_unavailable"
        } else if slot
            .and_then(|s| s.conn)
            .is_some_and(|id| inner.conns.get(&id).is_some_and(|c| c.share))
        {
            "active"
        } else {
            "active_offline"
        }
    } else {
        "awaiting_upload"
    };
    Some(HostedState {
        grant: key.into(),
        state: status.into(),
        until: lease.map(|l| l.until as i64),
        revision: g.revision,
        owner: g.owner.clone(),
    })
}

fn send(inner: &Inner, conn: u64, msg: Control) -> bool {
    inner
        .conns
        .get(&conn)
        .filter(|c| c.share)
        .is_some_and(|c| c.out.try_send(Out::Text(msg.encode())).is_ok())
}
fn report(inner: &Inner, key: &str, conn: u64) {
    if let Some(s) = state(inner, key) {
        send(inner, conn, Control::HostedState(s));
    }
}

fn apply(inner: &mut Inner, key: &str) {
    let Some(g) = inner.v2.hosted.get(key).filter(|g| !g.revoked) else {
        return;
    };
    let Some(d) = inner.pool.donor_mut(&g.donor) else {
        return;
    };
    let p = g.provider;
    let lease = inner.hosted.slots.get(key).and_then(|s| s.lease.as_ref());
    let (until, fresh) = lease.map_or((0., 0.), |l| (l.until, l.fresh));
    d.hosted.insert(p, (until, fresh, g.stop_at));
    if p == Provider::Codex {
        d.codex_polling = true;
    }
    d.owner.paused.retain(|v| *v != p);
    if g.owner.paused {
        d.owner.paused.push(p);
    }
    d.owner.shares.insert(
        p,
        BTreeMap::from([
            (Window::FiveHour, g.owner.five_hour),
            (Window::Week, g.owner.week),
        ]),
    );
}

// A normal status must not overwrite remote owner changes or authorize a local
// fallback. Missing accounts on a new sharing status mean sharing was stopped.
pub fn reconcile(inner: &mut Inner, device: &str) -> bool {
    let mut changed = false;
    for key in keys(inner, device) {
        let g = &inner.v2.hosted[&key];
        if !inner.v2.device(device).is_some_and(|d| {
            d.accounts.iter().any(|a| {
                a.provider == g.provider
                    && d.donor_id
                        .as_deref()
                        .is_some_and(|base| a.donor_id(base) == g.donor)
            })
        }) || !inner
            .pool
            .donor(&g.donor)
            .is_some_and(|d| d.shares.contains_key(&g.provider))
        {
            revoke(inner, &key);
            changed = true;
        } else {
            apply(inner, &key);
        }
    }
    changed
}
fn keys(inner: &Inner, device: &str) -> Vec<String> {
    inner
        .v2
        .hosted
        .iter()
        .filter(|(_, g)| g.device == device && !g.revoked)
        .map(|(k, _)| k.clone())
        .collect()
}
pub fn remove_device(inner: &mut Inner, device: &str) {
    for key in keys(inner, device) {
        revoke(inner, &key);
    }
    inner.v2.hosted.retain(|_, g| g.device != device);
}

fn cancel(inner: &mut Inner, key: &str) {
    for live in inner.live.values_mut() {
        if live.direct.as_ref().is_some_and(|a| a.grant == key) {
            live.direct.take();
            live.lost = true;
            live.started.notify_one();
            let _ = live.wire.send(Piece::Lost);
        }
    }
}
fn revoke(inner: &mut Inner, key: &str) {
    let Some(g) = inner.v2.hosted.get_mut(key) else {
        return;
    };
    if g.revoked {
        return;
    }
    g.revoked = true;
    g.revision += 1;
    if let Some(d) = inner.pool.donor_mut(&g.donor) {
        d.hosted.remove(&g.provider);
        if let Some(logins) = &mut d.logins {
            logins.retain(|p| *p != g.provider);
        }
    }
    cancel(inner, key);
    if let Some(slot) = inner.hosted.slots.remove(key) {
        if let Some(conn) = slot.conn {
            report(inner, key, conn);
        }
    }
}

fn refresh(inner: &mut Inner, key: &str) {
    let Some(slot) = inner.hosted.slots.get(key) else {
        return;
    };
    let Some(conn) = slot.conn.filter(|c| Some(*c) != slot.refresh_sent) else {
        return;
    };
    if send(
        inner,
        conn,
        Control::HostedRefresh {
            grant: key.into(),
            generation: slot.generation.clone(),
            rejected: slot.rejected.is_some(),
        },
    ) {
        inner.hosted.slots.get_mut(key).unwrap().refresh_sent = Some(conn);
    }
}

fn invalidate(inner: &mut Inner, key: &str, rejected: bool) {
    let Some(slot) = inner.hosted.slots.get_mut(key) else {
        return;
    };
    if let Some(l) = slot.lease.take() {
        if rejected {
            slot.rejected = Some(digest(&l.token));
            slot.refresh_sent = None;
        }
        slot.expired = !rejected;
    }
    let conn = slot.conn;
    cancel(inner, key);
    apply(inner, key);
    refresh(inner, key);
    if let Some(c) = conn {
        report(inner, key, c);
    }
}

fn offer(inner: &mut Inner, conn: u64, device: &str, o: HostedOffer) -> Option<bool> {
    let access = inner.hosted.access.as_ref()?.clone();
    let p = o.provider;
    if !access.providers.contains(&p) {
        return None;
    }
    let dev = inner.v2.device(device)?;
    let a = dev
        .accounts
        .iter()
        .find(|a| a.provider == p && a.key == o.account)?;
    let donor = a.donor_id(dev.donor_id.as_deref()?);
    let d = inner.pool.donor(&donor)?;
    if !d.shares.contains_key(&p) || !inner.conns.get(&conn)?.dispatches(&donor) {
        return None;
    }
    let key = o.grant;
    let new = !inner.v2.hosted.contains_key(&key);
    if new {
        // No silent replacement of another grant, including after a restart.
        if inner
            .v2
            .hosted
            .values()
            .any(|g| !g.revoked && g.donor == donor && g.provider == p)
        {
            return None;
        }
        let owner = HostedOwner {
            paused: d.owner_paused(p),
            five_hour: d.share(p, Window::FiveHour),
            week: d.share(p, Window::Week),
        };
        inner.v2.hosted.insert(
            key.clone(),
            Grant {
                device: device.into(),
                donor: donor.clone(),
                provider: p,
                owner,
                revision: 1,
                revoked: false,
                offline: o.max_offline_seconds.min(access.max_offline_seconds),
                stop_at: o.stop_at,
            },
        );
    }
    let g = &inner.v2.hosted[&key];
    if g.device != device || g.donor != donor || g.provider != p {
        return None;
    }
    if g.revoked {
        report(inner, &key, conn);
        return Some(false);
    }
    let offline = g
        .offline
        .min(access.max_offline_seconds)
        .min(o.max_offline_seconds);
    let slot = inner.hosted.slots.entry(key.clone()).or_default();
    slot.conn = Some(conn);
    if let Some(l) = slot
        .lease
        .as_mut()
        .filter(|l| l.generation == o.generation && l.valid())
    {
        l.renew_presence(offline);
    } else if (slot.rejected.is_some() || slot.expired) && slot.generation == o.generation {
        refresh(inner, &key);
    } else {
        let nonce = protocol::token_hex(32);
        slot.challenge = Some(Challenge {
            conn,
            nonce: nonce.clone(),
            generation: o.generation.clone(),
            deadline: Instant::now() + Duration::from_secs(30),
        });
        send(
            inner,
            conn,
            Control::HostedChallenge {
                grant: key.clone(),
                generation: o.generation,
                challenge: nonce,
            },
        );
    }
    apply(inner, &key);
    report(inner, &key, conn);
    Some(new)
}

fn upload(inner: &mut Inner, conn: u64, device: &str, u: HostedToken) -> Option<()> {
    let token = Zeroizing::new(u.access_token);
    let (key, slot) = inner.hosted.slots.iter_mut().find(|(_, s)| {
        s.challenge
            .as_ref()
            .is_some_and(|c| c.conn == conn && c.nonce == u.challenge)
    })?;
    let key = key.clone();
    let challenge = slot.challenge.take()?;
    let g = inner.v2.hosted.get(&key)?;
    let access = inner.hosted.access.as_ref()?;
    if g.revoked
        || g.device != device
        || !access.providers.contains(&g.provider)
        || challenge.deadline <= Instant::now()
        || !inner.conns.get(&conn)?.dispatches(&g.donor)
        || !inner.pool.donor(&g.donor)?.shares.contains_key(&g.provider)
        || (g.provider != Provider::Codex && u.chatgpt_account_id.is_some())
    {
        return None;
    }
    let now = crate::now();
    let expiry = u.expires_at as f64 - 60.;
    slot.generation = challenge.generation.clone();
    if slot.rejected.as_deref() == Some(&digest(&token))
        || expiry <= now
        || expiry > now + 366. * 86400.
    {
        slot.expired = expiry <= now;
        refresh(inner, &key);
        report(inner, &key, conn);
        return Some(());
    }
    let clock = Instant::now();
    let mut lease = Lease {
        token,
        account: u.chatgpt_account_id,
        generation: challenge.generation,
        id: protocol::token_hex(16),
        expiry,
        expiry_clock: clock + Duration::from_secs_f64(expiry - now),
        until: 0.,
        deadline: clock,
        fresh: if g.provider == Provider::Claude {
            expiry
        } else {
            0.
        },
        next_poll: clock,
        poll: None,
        catalog: None,
    };
    lease.renew_presence(g.offline.min(access.max_offline_seconds));
    slot.lease = Some(lease);
    slot.refresh_sent = None;
    slot.rejected = None;
    slot.expired = false;
    inner.pool.donor_mut(&g.donor)?.faults.remove(&g.provider);
    apply(inner, &key);
    report(inner, &key, conn);
    Some(())
}

fn update(inner: &mut Inner, key: &str, revision: u64, owner: HostedOwner) -> bool {
    let Some(g) = inner.v2.hosted.get_mut(key) else {
        return false;
    };
    if g.revoked || g.revision != revision || !owner.valid() {
        return false;
    }
    g.owner = owner;
    g.revision += 1;
    apply(inner, key);
    true
}

fn changed(relay: &Relay, inner: &mut Inner, save: bool) {
    let now = crate::now();
    let devices = crate::donor::reconcile_duplicates(inner, now);
    crate::ws::push_donor_views(inner, &devices, now);
    if save {
        relay.save(inner);
    }
    relay.mark_dirty();
    relay.notify_all();
}

pub fn control(relay: &Relay, conn: u64, device: &str, msg: Control) -> Result<(), &'static str> {
    let inner = &mut *relay.lock();
    if !inner
        .conns
        .get(&conn)
        .is_some_and(|c| c.share && c.device_id == device)
    {
        return Err("not sharing");
    }
    let save = match msg {
        Control::HostedOffer(o) => offer(inner, conn, device, o).ok_or("invalid hosted offer")?,
        Control::HostedToken(u) => {
            upload(inner, conn, device, u).ok_or("invalid hosted challenge")?;
            false
        }
        Control::HostedRevoke { ref grant } | Control::HostedOwner { ref grant, .. } => {
            if !inner
                .v2
                .hosted
                .get(grant)
                .is_some_and(|g| g.device == device)
            {
                return Err("invalid grant");
            }
            let key = grant.clone();
            let save = if let Control::HostedOwner {
                revision, owner, ..
            } = msg
            {
                update(inner, &key, revision, owner)
            } else {
                revoke(inner, &key);
                true
            };
            report(inner, &key, conn);
            save
        }
        _ => return Err("unexpected message"),
    };
    changed(relay, inner, save);
    Ok(())
}

/// The remote owner capability grants access to one slot only. It is never an
/// admin session, cannot upload anything, and is never accepted in the URL.
pub async fn owner(relay: Arc<Relay>, mut req: Req) -> Response {
    let header = req.header("authorization");
    let Some(secret) = header
        .strip_prefix("Bearer ")
        .filter(|s| s.starts_with("hown_"))
    else {
        return api_error(401, "Owner key required", "relay_error");
    };
    let key = digest(secret);
    let data = match json_body(&mut req).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    let inner = &mut *relay.lock();
    if !inner.v2.hosted.contains_key(&key) {
        return api_error(403, "Unknown owner key", "relay_error");
    }
    match data.get("action").and_then(|v| v.as_str()) {
        Some("state") => {}
        Some("revoke") => {
            revoke(inner, &key);
            changed(&relay, inner, true);
        }
        Some("update") => {
            let Some(owner) = data
                .get("owner")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
            else {
                return api_error(400, "Invalid owner settings", "relay_error");
            };
            if !update(
                inner,
                &key,
                data.get("revision")
                    .and_then(|v| v.as_u64())
                    .unwrap_or_default(),
                owner,
            ) {
                return json_ok(409, json!(state(inner, &key)));
            }
            changed(&relay, inner, true);
            if let Some(c) = inner.hosted.slots.get(&key).and_then(|s| s.conn) {
                report(inner, &key, c);
            }
        }
        _ => return api_error(400, "Invalid action", "relay_error"),
    }
    json_ok(200, json!(state(inner, &key)))
}

pub use execute::Attempt;
pub async fn run(relay: Arc<Relay>) {
    loop {
        let notified = relay.changed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        {
            let inner = &mut *relay.lock();
            let keys: Vec<_> = inner.hosted.slots.keys().cloned().collect();
            for key in keys {
                let Some(lease) = inner.hosted.slots[&key].lease.as_ref() else {
                    continue;
                };
                if !lease.valid() {
                    invalidate(inner, &key, false);
                    changed(&relay, inner, false);
                    continue;
                }
                if lease.expiry - crate::now() <= 240. {
                    refresh(inner, &key);
                }
                execute::poll(&relay, inner, &key);
            }
            execute::dispatch(&relay, inner);
        }
        let _ = tokio::time::timeout(Duration::from_secs(1), notified).await;
    }
}
