//! Consent belongs to a login, a device and a gateway. The only credential
//! exported is read by Logins::hosted_token after a matching challenge.
use crate::{
    config::{self, Device},
    donor::Donor,
    link::{send, Link, Out},
};
use policy::request::digest;
use protocol::{
    messages::{HostedAccess, HostedOffer, HostedOwner, HostedState, HostedToken},
    Control, DeviceKey,
};
use provider::Provider;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Consent {
    version: u8,
    gateway: String,
    device: String,
    pub provider: Provider,
    pub account: Option<String>,
    identity: String,
    nonce: String,
    seconds: u32,
    #[serde(default)]
    pub pending: bool,
}

/// Saved recovery record when this computer disconnects locally while a Gateway-direct hosted
/// grant has not yet been confirmed wiped by the gateway. Keeps the self-contained remote owner
/// control link so the owner can pause or wipe the token once the gateway is reachable again,
/// without keeping the gateway device key or blocking local leave.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PendingRevocation {
    pub id: String,
    pub gateway: String,
    pub provider: Provider,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub owner_link: String,
    pub created_at: u64,
    pub expires_at: u64,
}

impl Consent {
    pub fn pending_revocation(
        &self,
        id: &str,
        d: &Device,
        key: &DeviceKey,
        until: Option<u64>,
    ) -> Option<PendingRevocation> {
        let now = config::now() as u64;
        let owner_link = self.owner_link(d, key)?;
        let expires_at = until.unwrap_or_else(|| now.saturating_add(u64::from(self.seconds)));
        Some(PendingRevocation {
            id: id.to_string(),
            gateway: self.gateway.clone(),
            provider: self.provider,
            account: self.account.clone(),
            owner_link,
            created_at: now,
            expires_at,
        })
    }

    pub fn new(
        device: &Device,
        donor: &Donor,
        provider: Provider,
        account: Option<String>,
        access: &HostedAccess,
    ) -> Result<Self, String> {
        if !device.gateway.starts_with("https://")
            || !access.providers.contains(&provider)
            || access.version != 1
            || access.max_offline_seconds == 0
        {
            return Err("This gateway does not support secure hosting for that login.".into());
        }
        let (token, identity) = donor
            .logins
            .hosted_token(provider, &device.gateway)
            .ok_or("Sign in with an identifiable account and a known expiry first.")?;
        if token.expires_at <= config::now() as i64 + 60 {
            return Err("Renew this login first.".into());
        }
        Ok(Self {
            version: 1,
            gateway: device.gateway.clone(),
            device: device.device_id.clone(),
            provider,
            account,
            identity,
            nonce: protocol::token_hex(32),
            seconds: access.max_offline_seconds,
            pending: false,
        })
    }
    fn matches(&self, d: &Device) -> bool {
        self.version == 1
            && self.gateway == d.gateway
            && d.gateway.starts_with("https://")
            && self.device == d.device_id
    }
    pub fn owner_link(&self, d: &Device, key: &DeviceKey) -> Option<String> {
        self.matches(d)
            .then(|| format!("{}/owner#{}", d.gateway, key.hosted_owner_key(&self.nonce)))
    }
}

#[derive(Default)]
struct Runtime {
    fingerprint: String,
    generation: String,
    state: Option<HostedState>,
    stopping: bool,
}

pub struct Login {
    consent: Consent,
    grant: String,
    runtime: Mutex<Runtime>,
}
impl Login {
    fn lock(&self) -> std::sync::MutexGuard<'_, Runtime> {
        self.runtime.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn state(&self) -> Option<HostedState> {
        self.lock().state.clone()
    }
    fn donor<'a>(&self, link: &'a Link) -> Option<&'a Arc<Donor>> {
        let c = &self.consent;
        c.account
            .as_ref()
            .map_or(link.donor.as_ref(), |k| link.accounts.get(k))
            .filter(|d| d.providers.contains(&c.provider))
    }
    fn read(&self, link: &Link) -> Option<HostedToken> {
        let c = &self.consent;
        let (token, identity) = self
            .donor(link)?
            .logins
            .hosted_token(c.provider, &c.gateway)?;
        (identity == c.identity).then_some(token)
    }
    fn message(&self, link: &Link) -> Option<Control> {
        let c = &self.consent;
        let welcome = link.welcome()?;
        let access = welcome.hosted_access?;
        if !c.matches(&link.device) || access.version != 1 {
            return None;
        }
        let mut rt = self.lock();
        if rt.state.as_ref().is_some_and(|s| s.state == "revoked") {
            return None;
        }
        let grant = self.grant.clone();
        if c.pending || rt.stopping {
            return Some(Control::HostedRevoke { grant });
        }
        if !access.providers.contains(&c.provider)
            || welcome.shares.get(c.provider.as_str()).is_none()
        {
            return None;
        }
        let Some(token) = self.read(link) else {
            rt.stopping = true;
            return Some(Control::HostedRevoke { grant });
        };
        let fp = digest(&token.access_token);
        if rt.fingerprint != fp {
            rt.fingerprint = fp;
            rt.generation = protocol::token_hex(16);
        }
        Some(Control::HostedOffer(HostedOffer {
            provider: c.provider,
            account: c.account.clone(),
            grant,
            generation: rt.generation.clone(),
            max_offline_seconds: c.seconds,
            stop_at: self.donor(link)?.settings.stop_at,
        }))
    }
    fn upload(&self, link: &Link, generation: &str, challenge: String) -> Option<Control> {
        let rt = self.lock();
        if self.consent.pending
            || rt.stopping
            || !self.consent.matches(&link.device)
            || rt.generation != generation
            || rt.state.as_ref().is_some_and(|s| s.state == "revoked")
        {
            return None;
        }
        let w = link.welcome()?;
        if !w
            .hosted_access
            .is_some_and(|a| a.version == 1 && a.providers.contains(&self.consent.provider))
            || w.shares.get(self.consent.provider.as_str()).is_none()
        {
            return None;
        }
        let mut token = self.read(link)?;
        if digest(&token.access_token) != rt.fingerprint {
            return None;
        }
        token.challenge = challenge;
        let msg = Control::HostedToken(token);
        msg.validate().ok()?;
        Some(msg)
    }
}

#[derive(Default)]
pub struct Hosted(BTreeMap<String, Login>);
impl Hosted {
    pub fn load(paths: &config::Paths, key: &DeviceKey) -> Self {
        let f: crate::engine::AppFile =
            config::read_json(&paths.home.join("app.json")).unwrap_or_default();
        let gid = config::active_gateway_id(paths).unwrap_or_else(|| "default".into());
        Self(
            f.gw_hosted(&gid)
                .clone()
                .into_iter()
                .map(|(id, c)| {
                    let grant = digest(&key.hosted_owner_key(&c.nonce));
                    (
                        id,
                        Login {
                            grant,
                            consent: c,
                            runtime: Mutex::default(),
                        },
                    )
                })
                .collect(),
        )
    }
    pub fn has(&self, p: Provider, account: Option<&str>) -> bool {
        self.0
            .values()
            .any(|l| l.consent.provider == p && l.consent.account.as_deref() == account)
    }
    pub fn state(&self, id: &str) -> Option<HostedState> {
        self.0.get(id)?.state()
    }
    pub async fn status(&self, link: &Link, out: &Out) {
        for login in self.0.values() {
            if let Some(msg) = login.message(link) {
                send(out, &msg).await;
            }
        }
    }
    pub fn stop(&self, id: &str) {
        if let Some(l) = self.0.get(id) {
            l.lock().stopping = true;
        }
    }
    pub fn set_owner(
        &self,
        id: Option<&str>,
        change: impl Fn(&mut HostedOwner),
    ) -> Result<Vec<Control>, String> {
        let mut out = Vec::new();
        for (name, login) in &self.0 {
            if id.is_some_and(|id| id != name) {
                continue;
            }
            let mut state = login
                .state()
                .ok_or("Wait for the gateway to confirm hosting first.")?;
            if state.state == "revoked" {
                continue;
            }
            change(&mut state.owner);
            out.push(Control::HostedOwner {
                grant: login.grant.clone(),
                revision: state.revision,
                owner: state.owner,
            });
        }
        Ok(out)
    }
    pub async fn control(&self, link: &Link, msg: Control, out: &Out) {
        let find = |grant: &str| self.0.values().find(|l| l.grant == grant);
        match msg {
            Control::HostedState(s) => {
                if let Some(login) = find(&s.grant) {
                    let mut rt = login.lock();
                    if rt
                        .state
                        .as_ref()
                        .is_none_or(|previous| previous.revision <= s.revision)
                    {
                        rt.state = Some(s);
                    }
                }
            }
            Control::HostedChallenge {
                grant,
                generation,
                challenge,
            } => {
                if let Some(msg) = find(&grant).and_then(|l| l.upload(link, &generation, challenge))
                {
                    send(out, &msg).await;
                }
            }
            Control::HostedRefresh {
                grant,
                generation,
                rejected,
            } => {
                if let Some(l) = find(&grant) {
                    let rt = l.lock();
                    if rt.stopping || l.consent.pending || rt.generation != generation {
                        return;
                    }
                    if let Some(d) = l.donor(link) {
                        if l.read(link)
                            .is_some_and(|t| digest(&t.access_token) == rt.fingerprint)
                        {
                            d.request_refresh(l.consent.provider, rejected);
                        } else {
                            link.changed.notify_one();
                        }
                    }
                }
            }
            _ => {}
        }
    }
}
