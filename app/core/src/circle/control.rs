use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize)]
pub(super) struct Invite {
    pub name: String,
    pub circle: String,
    pub addr: EndpointAddr,
    pub expires: u64,
    nonce: String,
    /// The circle's signed admin documents, from v0.2.6. Kept as sent: one that does not read
    /// must not spoil the invitation. See [`admin::of_invite`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub governance: Option<Value>,
}

const MAX_CODE: usize = 4096;
/// The life of an invitation, and how far two computers' clocks may be apart about it.
const INVITE: u64 = 600;
const SKEW: u64 = 120;
/// The highest weekly cap, in tokens.
pub(super) const MAX_CAP: u64 = 1_000_000_000;
const BAD: &str = "Invalid, expired or already used circle invite";
const DOMAIN: &[u8] = b"agent-relay/circle/1/invite\0";
impl Invite {
    pub fn decode(code: &str) -> Result<Self> {
        if code.len() > MAX_CODE {
            return Err(BAD.into());
        }
        let data = B64
            .decode(code.strip_prefix("circle1_").ok_or(BAD)?)
            .map_err(|_| BAD)?;
        let (sig, msg) = data.split_at_checked(64).ok_or(BAD)?;
        let invite: Invite =
            serde_json::from_slice(msg.strip_prefix(DOMAIN).ok_or(BAD)?).map_err(|_| BAD)?;
        invite
            .addr
            .id
            .verify(
                msg,
                &iroh::Signature::from_bytes(sig.try_into().map_err(|_| BAD)?),
            )
            .map_err(|_| BAD)?;
        // The inviter's own clock decides, when the invite is used. This one may be a little off.
        let t = now();
        if !(t.saturating_sub(SKEW)..=t + INVITE + SKEW).contains(&invite.expires)
            || admin::clean_name(&invite.name).is_empty()
            || invite.circle.len() > 80
        {
            return Err(BAD.into());
        }
        Ok(invite)
    }
}

pub(super) const MAX_CIRCLE_NAME_CHARS: usize = 64;
pub(super) const MAX_PERSON_NAME_CHARS: usize = 40;

pub(super) fn valid_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= MAX_CIRCLE_NAME_CHARS
        && trimmed.len() <= 256
        && !name.chars().any(char::is_control)
}

pub(super) fn valid_person_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= MAX_PERSON_NAME_CHARS
        && trimmed.len() <= 160
        && !name.chars().any(char::is_control)
}

// Four independent bytes from this TLS handshake, bound to the exact signed invitation.
// The phrase is a comparison aid only. It never authenticates a connection.
fn phrase(conn: &Connection, code: &str) -> Result<String> {
    let mut bytes = [0; 4];
    conn.export_keying_material(
        &mut bytes,
        b"EXPORTER-agent-relay-circle-v1",
        &Sha256::digest(code),
    )
    .map_err(failed)?;
    let words: Vec<_> = include_str!("words.txt").split_whitespace().collect();
    Ok(bytes.map(|b| words[b as usize]).join(" "))
}

impl Node {
    pub(super) fn address(&self) -> Result<EndpointAddr> {
        self.checked_addr(self.endpoint.addr())
    }

    // Never dial an arbitrary URL supplied by an invitation. No public address publisher.
    pub(super) fn checked_addr(&self, addr: EndpointAddr) -> Result<EndpointAddr> {
        let mut safe = EndpointAddr::new(addr.id);
        if self.loopback {
            for ip in addr.ip_addrs().filter(|a| a.ip().is_loopback()) {
                safe = safe.with_ip_addr(*ip);
            }
        } else {
            let relays = RelayMode::Default.relay_map();
            for url in addr.relay_urls().filter(|u| relays.contains(u)) {
                safe = safe.with_relay_url(url.clone());
            }
        }
        if safe.is_empty() {
            return Err("Waiting for an iroh relay. Check your connection and try again.".into());
        }
        Ok(safe)
    }

    #[cfg(test)]
    pub(super) async fn invite(&self) -> Result<String> {
        self.invite_with_meta().await.map(|(code, _, _)| code)
    }

    pub(super) async fn invite_with_meta(&self) -> Result<(String, u64, usize)> {
        if !self.loopback {
            let _ = timeout(IO, self.endpoint.online()).await;
        }
        let mut st = self.lock();
        if !st.standing.may_invite(&st.record.id) {
            return Err("This circle asks only its admins to invite people.".into());
        }
        st.runtime.invitations.retain(|_, exp| *exp > now());
        if st.record.peers.len() + st.runtime.invitations.len() >= FRIENDS {
            return Err("All ten friend or pending invite spots are taken".into());
        }
        let expires = now() + INVITE;
        // Only documents that prove who the admins are.
        let mut governance =
            Some(st.record.governance.clone()).filter(|g| !g.is_empty() && st.standing.trusted());
        let mut invite = Invite {
            name: st.record.name.clone(),
            circle: st.record.circle.clone(),
            addr: self.address()?,
            expires,
            nonce: config::new_local_key(),
            governance: None,
        };
        // An invite that is too long goes without the policy, then without any of it. The
        // rest arrives once the two are paired.
        let code = loop {
            invite.governance = match &governance {
                Some(g) => Some(serde_json::to_value(g).map_err(failed)?),
                None => None,
            };
            let msg = [DOMAIN, &serde_json::to_vec(&invite).map_err(failed)?].concat();
            let sig = self.endpoint.secret_key().sign(&msg);
            let code = format!(
                "circle1_{}",
                B64.encode([sig.to_bytes().as_slice(), &msg].concat())
            );
            if code.len() <= MAX_CODE || governance.is_none() {
                break code;
            }
            governance = governance
                .filter(|g| g.policy.is_some())
                .map(|g| admin::Governance { policy: None, ..g });
        };
        st.runtime
            .invitations
            .insert(policy::request::digest(&code), invite.expires);
        let pending = st.runtime.invitations.len();
        Ok((code, expires, pending))
    }

    fn add(&self, conn: &Connection, addr: EndpointAddr, code: &str, incoming: bool) -> Result<()> {
        let addr = self.checked_addr(addr)?;
        let id = addr.id;
        let mut st = self.lock();
        // Pairing may be tried again until the four words are compared, and starts over with a
        // friend whose device removed this one.
        let again = match st.record.peers.get(&id) {
            Some(p) if p.approved && !p.revoked_by_remote => {
                return Err("Already paired or circle full".into())
            }
            known => known.is_some(),
        };
        if id != conn.remote_id()
            || id == self.endpoint.id()
            || (!again && st.record.peers.len() >= FRIENDS)
        {
            return Err("Already paired or circle full".into());
        }
        if incoming {
            let digest = policy::request::digest(code);
            let t = now();
            st.runtime.spent.retain(|_, (_, expires)| *expires > t);
            // An invite is for one device. That device may use it again after an attempt that
            // was cut off; every attempt makes new words, and nothing is approved without them.
            let expires = match st.runtime.invitations.remove(&digest) {
                Some(expires) => Some(expires).filter(|e| *e > t),
                None => {
                    let used = st.runtime.spent.get(&digest);
                    used.filter(|(by, _)| *by == id).map(|(_, e)| *e)
                }
            };
            let expires = expires.ok_or(BAD)?;
            st.runtime.spent.insert(digest, (id, expires));
        }
        let phrase = phrase(conn, code)?;
        self.update_settings(&mut st, |r| {
            r.peers.insert(
                addr.id,
                Peer {
                    addr,
                    phrase,
                    label: String::new(),
                    approved: false,
                    may_consume: false,
                    may_receive_prompts: false,
                    limits: Limits::default(),
                    custom_limits: false,
                    remote_name: None,
                    joined_name: None,
                    revoked_by_remote: false,
                },
            );
            Ok(())
        })
    }

    #[cfg(test)]
    pub(super) async fn join(&self, code: &str) -> Result<()> {
        self.join_with(code, &Value::Null).await
    }

    async fn join_with(&self, code: &str, args: &Value) -> Result<()> {
        let invite = Invite::decode(code)?;
        may_join(&invite, args)?;
        let governance = admin::of_invite(&invite).0;
        if self.lock().record.circle != invite.circle {
            return Err("This invite belongs to another circle".into());
        }
        let addr = self.checked_addr(invite.addr)?;
        if !self.loopback {
            let _ = timeout(IO, self.endpoint.online()).await;
        }
        let conn = self
            .endpoint
            .connect(addr.clone(), ALPN)
            .await
            .map_err(|_| {
                "Could not reach the friend who sent this invite. Make sure their Agent Relay app is open and running."
                    .to_string()
            })?;
        let (mut tx, mut rx) = conn.open_bi().await.map_err(failed)?;
        mesh::write(
            &mut tx,
            &mesh::Hello::Pair {
                code: code.into(),
                addr: self.address()?,
            },
        )
        .await?;
        if !mesh::read::<bool>(&mut rx).await? {
            return Err(BAD.into());
        }
        self.add(&conn, addr, code, false)?;
        let mut st = self.lock();
        let _ = self.take_governance(&mut st, governance);
        let (pool, member) = (
            args["apply_policy_pool"].as_bool(),
            args["apply_policy_member"].as_bool(),
        );
        if let Some((policy, _)) = st.standing.policy.clone() {
            // The person who was asked about the caps has seen the policy.
            if pool.is_some() || member.is_some() {
                let seen = st.standing.version;
                let pool = pool == Some(true) && policy.pool.is_some();
                let member = member == Some(true) && policy.member.is_some();
                self.update_settings(&mut st, |r| {
                    r.apply(&policy, pool, member)?;
                    r.policy_ack = seen;
                    Ok(())
                })?;
            }
        }
        Ok(())
    }

    pub(super) fn accept_pair(&self, conn: &Connection, addr: EndpointAddr, code: &str) -> bool {
        self.add(conn, addr, code, true).is_ok()
    }

    pub(super) fn view(&self) -> Value {
        /// What the page needs of a friend.
        struct Friend {
            id: EndpointId,
            peer: Peer,
            live: Option<(Connection, bool, Vec<Provider>)>,
            active: u32,
            spent: admission::Spent,
            offers: Vec<Provider>,
            reason: Option<String>,
        }
        /// What the page needs of an account.
        struct Account {
            id: String,
            provider: Provider,
            primary: bool,
            cfg: AccountShare,
            donor: Option<Arc<Donor>>,
            state: &'static str,
            reason: Option<String>,
            ready: bool,
            bench_until: Option<u64>,
            active: u32,
            spent: admission::Spent,
        }

        // Requests, heartbeats and settings wait for this lock, so under it the page only
        // takes what it needs. Logins are read and the answer is built after it.
        let mut guard = self.lock();
        let t = now();
        guard.runtime.invitations.retain(|_, exp| *exp > t);
        let st = &*guard;
        let spent = st.record.ledger.totals();
        let mut checked = admission::Accounts::new(self, st);
        let ready = if st.record.paused {
            Vec::new()
        } else {
            checked.ready()
        };
        let friends: Vec<Friend> = st
            .record
            .peers
            .iter()
            .map(|(id, peer)| {
                let offers = admission::offers_of(&st.record, *id, &ready, &spent);
                let reason = self.offer_reason(st, *id, &offers, &mut checked, &spent);
                let live = st.runtime.live.get(id).filter(|l| l.fresh());
                Friend {
                    id: *id,
                    peer: peer.clone(),
                    live: live.map(|l| (l.conn.clone(), l.remote_approved, l.offers.clone())),
                    active: st.runtime.active.get(id).copied().unwrap_or(0),
                    spent: spent.peer(id),
                    offers,
                    reason,
                }
            })
            .collect();
        let found = st.runtime.candidates.clone();
        let ids: Vec<(String, Provider, bool)> = if found.is_empty() {
            Provider::ALL
                .into_iter()
                .map(|p| (p.as_str().to_string(), p, true))
                .collect()
        } else {
            found
                .iter()
                .map(|c| (c.id(), c.folder.provider, c.primary))
                .collect()
        };
        let accounts: Vec<Account> = ids
            .into_iter()
            .map(|(id, p, primary)| {
                let cfg = st.record.account_cfg(&id, p, primary);
                let (donor, block) = checked.check(&id, p, primary);
                let (state, reason) = if !cfg.enabled {
                    ("off", None)
                } else if st.record.paused {
                    ("paused", Some("Circle sharing is paused".to_string()))
                } else if let Some(b) = block {
                    (b.state(), Some(b.describe(p, t)))
                } else {
                    ("sharing", None)
                };
                Account {
                    donor: donor.clone(),
                    state,
                    reason,
                    ready: st.runtime.ready_accounts.contains(&id),
                    bench_until: st.record.ledger.bench_until(&id, p),
                    active: st.runtime.active_by_account.get(&id).copied().unwrap_or(0),
                    spent: spent.account(&id),
                    id,
                    provider: p,
                    primary,
                    cfg,
                }
            })
            .collect();
        let mut usage = spent.circle.to_json();
        usage["active_slots"] = json!(st.runtime.active.values().sum::<u32>());
        let standing = st.standing.clone();
        let admin_fields = self.admin_fields(st);
        let in_flight = st.runtime.in_flight.clone();
        let recent: Vec<_> = st
            .runtime
            .recent_activity
            .iter()
            .take(30)
            .cloned()
            .collect();
        let joined_name = if st.record.joined_name.is_empty() {
            st.record.my_name.clone()
        } else {
            st.record.joined_name.clone()
        };
        let mut out = json!({
            "configured": true,
            "running": true,
            "name": st.record.name,
            "id": st.record.id,
            "my_name": st.record.my_name,
            "joined_name": joined_name,
            "limits": st.record.limits,
            "providers": st.record.providers,
            "offering_providers": ready,
            "paused": st.record.paused,
            "revision": st.record.settings_revision,
            "pending_invites": st.runtime.invitations.len(),
            "next_invite_expires_at": st.runtime.invitations.values().min(),
            "max_friends": FRIENDS,
            "ready_logins": st.runtime.logins,
        });
        drop(spent);
        drop(guard);

        let peers: Vec<Value> = friends
            .iter()
            .map(|f| {
                let p = &f.peer;
                let status = match &f.live {
                    _ if !p.approved => "Verify phrase",
                    None => "Offline",
                    Some((_, false, _)) => "Awaiting friend",
                    Some((_, _, offers)) if offers.is_empty() => "Online · Not sharing",
                    Some((conn, _, _))
                        if conn
                            .paths()
                            .iter()
                            .any(|path| path.is_selected() && path.is_ip()) =>
                    {
                        "Ready · Direct"
                    }
                    Some(_) => "Ready · Encrypted relay",
                };
                let mut out = json!({
                    "id": f.id,
                    "phrase": p.phrase,
                    "label": p.label,
                    "approved": p.approved,
                    "may_consume": p.may_consume,
                    "may_receive_prompts": p.may_receive_prompts,
                    "limits": p.limits,
                    "custom_limits": p.custom_limits,
                    "status": status,
                    "offers": f.live.as_ref().map(|(_, _, offers)| offers),
                    "active": f.active,
                    "served": f.spent.week,
                    "served_5h": f.spent.five_hours,
                    "served_week": f.spent.week,
                    "served_requests_5h": f.spent.requests_5h,
                    "served_requests_week": f.spent.requests_week,
                    "last_active_at": f.spent.last_at,
                    "by_provider": f.spent.by_provider(),
                    "my_offers": f.offers,
                    "my_offer_reason": f.reason,
                });
                admin::peer_fields(&standing, &f.id, p, &mut out);
                out
            })
            .collect();

        // Per-account live monitoring & controls list. Before the first look for logins it is
        // the primary login of each agent, read here.
        let accounts: Vec<Value> = accounts
            .into_iter()
            .enumerate()
            .map(|(i, a)| {
                let p = a.provider;
                let first_look;
                let c = match found.get(i) {
                    Some(c) => c,
                    None => {
                        let logins = &self.donor.logins;
                        first_look = crate::login_finder::Candidate::synthetic(
                            crate::login_finder::primary_folder(logins, p),
                            logins.finder_identity(p),
                            logins.has_credential_source(p),
                        );
                        &first_look
                    }
                };
                let donor = a.donor.as_deref();
                let identity = donor.map_or_else(|| c.identity.clone(), |d| d.logins.identity(p));
                json!({
                    "id": a.id,
                    "provider": p,
                    "name": p.name(),
                    "primary": a.primary,
                    "folder": c.folder.label(),
                    "email": identity.email,
                    "plan": identity.plan,
                    "found": c.found || a.ready,
                    "duplicates": c.duplicates,
                    "enabled": a.cfg.enabled,
                    "paused": a.cfg.paused,
                    "stop_at_5h": a.cfg.stop_at_5h,
                    "stop_at_week": a.cfg.stop_at_week,
                    "state": a.state,
                    "reason": a.reason,
                    "bench_until": a.bench_until,
                    "active": a.active,
                    "served_5h": a.spent.five_hours,
                    "served_week": a.spent.week,
                    "requests_week": a.spent.requests_week,
                    "quota": donor.map_or(Value::Null, |d| d.quota_snapshot(p)),
                    "expires": donor.and_then(|d| d.logins.expiry(p)),
                    "renew_failed": donor.is_some_and(|d| d.renew_failed(p)),
                })
            })
            .collect();

        out["peers"] = peers.into();
        out["accounts"] = accounts.into();
        out["usage"] = usage;
        out["in_flight"] = json!(in_flight);
        out["recent_activity"] = json!(recent);
        service::extend(&mut out, admin_fields);
        out
    }

    pub(super) async fn action(&self, args: &Value) -> Result<Value> {
        let expected_rev = args["expected_revision"].as_u64();
        match args["op"].as_str().unwrap_or("") {
            "peers" => {}
            "invite" => {
                let (code, expires_at, pending_invites) = self.invite_with_meta().await?;
                return Ok(json!({
                    "code": code,
                    "expires_at": expires_at,
                    "pending_invites": pending_invites,
                }));
            }
            "clear_invites" => {
                let mut st = self.lock();
                st.runtime.invitations.clear();
                st.runtime.spent.clear();
            }
            op if op.starts_with("policy_") || op.starts_with("admin_") => {
                self.admin_action(op, args)?;
            }
            "my_name" => {
                let raw = args["my_name"]
                    .as_str()
                    .ok_or("Enter a short name (up to 40 characters)")?
                    .trim();
                let cleaned = admin::clean_person_name(raw);
                if cleaned.is_empty() {
                    return Err("Enter a short name (up to 40 characters)".into());
                }
                let mut st = self.lock();
                self.update(&mut st, |r| {
                    if r.joined_name.is_empty() {
                        r.joined_name = if r.my_name.is_empty() {
                            cleaned.clone()
                        } else {
                            r.my_name.clone()
                        };
                    }
                    r.my_name = cleaned.clone();
                    Ok(())
                })?;
            }
            "pause" => {
                let paused = args["paused"].as_bool().unwrap_or(true);
                let mut st = self.lock();
                self.update_settings(&mut st, |r| {
                    r.paused = paused;
                    Ok(())
                })?;
            }
            "join" => {
                let code = args["code"].as_str().ok_or(BAD)?;
                timeout(IO * 2, self.join_with(code, args))
                    .await
                    .map_err(failed)??
            }
            "account" => {
                let id = args["id"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 64)
                    .ok_or("Select an account")?;
                let provider = args["provider"]
                    .as_str()
                    .and_then(Provider::parse)
                    .ok_or("Select a valid agent")?;
                let primary = id == provider.as_str();
                let parse_stop = |field: &str, fallback: f64| -> Result<f64> {
                    match args.get(field) {
                        None | Some(Value::Null) => Ok(fallback),
                        Some(v) => {
                            let n = v
                                .as_f64()
                                .filter(|x| x.is_finite() && (5.0..=100.0).contains(x))
                                .ok_or("Stop-at percentage must be between 5% and 100%")?;
                            Ok(n.round())
                        }
                    }
                };
                let mut st = self.lock();
                if expected_rev.is_some_and(|rev| rev != st.record.settings_revision) {
                    return Err("Account sharing settings changed elsewhere while you were editing. Reload and try again.".into());
                }
                let prev = st.record.account_cfg(id, provider, primary);
                let next_cfg = AccountShare {
                    provider,
                    enabled: args["enabled"].as_bool().unwrap_or(prev.enabled),
                    paused: args["paused"].as_bool().unwrap_or(prev.paused),
                    stop_at_5h: parse_stop("stop_at_5h", prev.stop_at_5h)?,
                    stop_at_week: parse_stop("stop_at_week", prev.stop_at_week)?,
                };
                self.update_settings(&mut st, |r| {
                    r.accounts.insert(id.to_string(), next_cfg);
                    r.sync_providers_from_accounts();
                    Ok(())
                })?;
            }
            "limits" => {
                let providers: Vec<Provider> = serde_json::from_value(args["providers"].clone())
                    .map_err(|_| "Select providers")?;
                let limits = limits(args)?;
                let mut st = self.lock();
                if expected_rev.is_some_and(|rev| rev != st.record.settings_revision) {
                    return Err("Sharing settings changed elsewhere while you were editing. Reload the latest values or save again to overwrite.".into());
                }
                self.update_settings(&mut st, |r| {
                    r.limits = limits;
                    r.providers = providers;
                    r.sync_primary_accounts_from_providers();
                    Ok(())
                })?;
            }
            op @ ("approve" | "revoke") => {
                let mut st = self.lock();
                if op == "approve"
                    && expected_rev.is_some_and(|rev| rev != st.record.settings_revision)
                {
                    return Err("Friend settings changed elsewhere while you were editing. Reload the latest values or save again to overwrite.".into());
                }
                let prefix = args["id"]
                    .as_str()
                    .filter(|s| s.len() >= 8)
                    .ok_or("Supply at least eight characters of the friend ID")?;
                let ids: Vec<_> = st
                    .record
                    .peers
                    .keys()
                    .filter(|id| id.to_string().starts_with(prefix))
                    .copied()
                    .collect();
                let [id] = ids.as_slice() else {
                    return Err("Unknown or ambiguous friend".into());
                };
                let allowed = |st: &State| {
                    let p = st.record.peers.get(id);
                    p.map_or((false, false), |p| (p.may_consume, p.may_receive_prompts))
                };
                let before = allowed(&st);
                self.update_settings(&mut st, |r| {
                    if op == "revoke" {
                        r.peers.remove(id);
                    } else {
                        let p = r.peers.get_mut(id).ok_or("Unknown friend")?;
                        if !p.approved && args["phrase"].as_str() != Some(&p.phrase) {
                            return Err("Compare all four words with your friend first".into());
                        }
                        if let Some(label) = args["label"].as_str() {
                            if !label.is_empty() && !valid_person_name(label) {
                                return Err("Enter a short name (up to 40 characters)".into());
                            }
                            p.label = label.into();
                        }
                        p.approved = true;
                        p.may_consume = args["may_consume"].as_bool().unwrap_or(false);
                        p.may_receive_prompts =
                            args["may_receive_prompts"].as_bool().unwrap_or(false);
                        match args["custom_limits"].as_bool() {
                            Some(false) => {
                                p.custom_limits = false;
                            }
                            Some(true) => {
                                p.custom_limits = true;
                                if !args["limits"].is_null() {
                                    p.limits = limits(args)?;
                                }
                            }
                            None => {
                                if !args["limits"].is_null() {
                                    p.limits = limits(args)?;
                                    p.custom_limits = true;
                                }
                            }
                        }
                    }
                    Ok(())
                })?;
                if op == "revoke" {
                    st.runtime.invitations.clear();
                    st.runtime.spent.clear();
                    st.runtime.exchange.remove(id);
                    if let Some(live) = st.runtime.live.remove(id) {
                        live.conn.close(code::REVOKED.into(), b"revoked");
                    }
                } else if let Some(live) = st.runtime.live.get(id) {
                    // Only what the person just withdrew ends. A new name or cap, or a permission
                    // they gave, reaches the friend with the next heartbeat and no request.
                    let after = allowed(&st);
                    for (was, is, gate) in [
                        (before.0, after.0, &live.serving),
                        (before.1, after.1, &live.using),
                    ] {
                        if was && !is {
                            gate.send_modify(|n| *n += 1);
                        }
                    }
                }
            }
            _ => return Err("Unknown circle action".into()),
        }
        Ok(self.view())
    }
}

/// Refuses an invitation from someone the circle's own admins ask not to invite, unless the
/// person decided to join anyway.
pub(super) fn may_join(invite: &Invite, args: &Value) -> Result<()> {
    let (_, standing, _) = admin::of_invite(invite);
    if !standing.may_invite(&invite.addr.id) && args["allow_non_admin_invite"] != true {
        return Err("This circle asks only its admins to invite people, and the person who sent this invite is not one of them. Ask an admin for an invite, or confirm that you want to join anyway.".into());
    }
    Ok(())
}

pub(super) fn limits(args: &Value) -> Result<Limits> {
    let limits: Limits =
        serde_json::from_value(args["limits"].clone()).map_err(|_| "Enter token limits")?;
    if limits.week > MAX_CAP || limits.five_hours > limits.week {
        return Err(
            "Use a five-hour cap no higher than the weekly cap (up to 1 billion tokens)".into(),
        );
    }
    Ok(limits)
}
