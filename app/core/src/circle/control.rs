use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine as _};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize)]
pub(super) struct Invite {
    pub name: String,
    pub circle: String,
    pub addr: EndpointAddr,
    expires: u64,
    nonce: String,
}

const BAD: &str = "Invalid, expired or already used circle invite";
const DOMAIN: &[u8] = b"agent-relay/circle/1/invite\0";
impl Invite {
    pub fn decode(code: &str) -> Result<Self> {
        if code.len() > 4096 {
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
        if !(now()..=now() + 600).contains(&invite.expires)
            || !valid_name(&invite.name)
            || invite.circle.len() > 80
        {
            return Err(BAD.into());
        }
        Ok(invite)
    }
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 64 && !name.chars().any(char::is_control)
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
        st.runtime.invitations.retain(|_, exp| *exp > now());
        if st.record.peers.len() + st.runtime.invitations.len() >= FRIENDS {
            return Err("All ten friend or pending invite spots are taken".into());
        }
        let expires = now() + 600;
        let invite = Invite {
            name: st.record.name.clone(),
            circle: st.record.circle.clone(),
            addr: self.address()?,
            expires,
            nonce: config::new_local_key(),
        };
        let msg = [DOMAIN, &serde_json::to_vec(&invite).map_err(failed)?].concat();
        let sig = self.endpoint.secret_key().sign(&msg);
        let code = format!(
            "circle1_{}",
            B64.encode([sig.to_bytes().as_slice(), &msg].concat())
        );
        st.runtime
            .invitations
            .insert(policy::request::digest(&code), invite.expires);
        let pending = st.runtime.invitations.len();
        Ok((code, expires, pending))
    }

    fn add(&self, conn: &Connection, addr: EndpointAddr, code: &str, incoming: bool) -> Result<()> {
        let addr = self.checked_addr(addr)?;
        let mut st = self.lock();
        if addr.id != conn.remote_id()
            || addr.id == self.endpoint.id()
            || st.record.peers.contains_key(&addr.id)
            || st.record.peers.len() >= FRIENDS
        {
            return Err("Already paired or circle full".into());
        }
        if incoming
            && st
                .runtime
                .invitations
                .remove(&policy::request::digest(code))
                .is_none_or(|expires| expires <= now())
        {
            return Err(BAD.into());
        }
        let phrase = phrase(conn, code)?;
        self.update(&mut st, |r| {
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
                },
            );
            Ok(())
        })
    }

    pub(super) async fn join(&self, code: &str) -> Result<()> {
        let invite = Invite::decode(code)?;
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
        self.add(&conn, addr, code, false)
    }

    pub(super) fn accept_pair(&self, conn: &Connection, addr: EndpointAddr, code: &str) -> bool {
        self.add(conn, addr, code, true).is_ok()
    }

    pub(super) fn view(&self) -> Value {
        let mut st = self.lock();
        let t = now();
        st.runtime.invitations.retain(|_, exp| *exp > t);
        let pending_invites = st.runtime.invitations.len();
        let next_invite_expires_at = st.runtime.invitations.values().copied().min();
        let offering_providers = self.offering_providers(&st);
        let peers: Vec<_> = st
            .record
            .peers
            .iter()
            .map(|(id, p)| {
                let live = st
                    .runtime
                    .live
                    .get(id)
                    .filter(|l| l.at.elapsed() < IO && l.conn.close_reason().is_none());
                let status = match live {
                    _ if !p.approved => "Verify phrase",
                    None => "Offline",
                    Some(l) if !l.remote_approved => "Awaiting friend",
                    Some(l) if l.offers.is_empty() => "Online · No free slots",
                    Some(l)
                        if l.conn
                            .paths()
                            .iter()
                            .any(|path| path.is_selected() && path.is_ip()) =>
                    {
                        "Ready · Direct"
                    }
                    Some(_) => "Ready · Encrypted relay",
                };
                let stats = st.record.ledger.peer_stats(*id);
                let active = st.runtime.active.get(id).copied().unwrap_or(0);
                let my_offers = self.offers(&st, *id);
                let my_offer_reason = self.offer_reason(&st, *id);
                json!({
                    "id": id,
                    "phrase": p.phrase,
                    "label": p.label,
                    "approved": p.approved,
                    "may_consume": p.may_consume,
                    "may_receive_prompts": p.may_receive_prompts,
                    "limits": p.limits,
                    "custom_limits": p.custom_limits,
                    "status": status,
                    "offers": live.map(|l| &l.offers),
                    "active": active,
                    "served": st.record.ledger.served(*id),
                    "served_5h": stats["five_hours"],
                    "served_week": stats["week"],
                    "served_requests_5h": stats["requests_5h"],
                    "served_requests_week": stats["requests_week"],
                    "last_active_at": stats["last_active_at"],
                    "by_provider": stats["by_provider"],
                    "my_offers": my_offers,
                    "my_offer_reason": my_offer_reason,
                })
            })
            .collect();

        // Build per-account live monitoring & controls list.
        let candidates = if st.runtime.candidates.is_empty() {
            Provider::ALL
                .into_iter()
                .map(|p| {
                    let folder = crate::login_finder::primary_folder(&self.donor.logins, p);
                    let found = self.donor.logins.has_credential_source(p);
                    let identity = self.donor.logins.finder_identity(p);
                    crate::login_finder::Candidate::synthetic(folder, identity, found)
                })
                .collect::<Vec<_>>()
        } else {
            st.runtime.candidates.clone()
        };

        let accounts: Vec<Value> = candidates
            .iter()
            .map(|c| {
                let p = c.folder.provider;
                let id = c.id();
                let cfg = st.record.account_cfg(&id, p, c.primary);
                let donor = self.donor_for(&id);
                let block = self.account_block(&st, &id, p, c.primary, donor.as_deref());
                let (state_str, reason) = if !cfg.enabled {
                    ("off", None)
                } else if st.record.paused {
                    ("paused", Some("Circle sharing is paused".to_string()))
                } else if let Some(b) = &block {
                    (b.state(), Some(b.describe(p, t)))
                } else {
                    ("sharing", None)
                };
                let bench_until = st.record.ledger.bench_until(&id, p);
                let active = st.runtime.active_by_account.get(&id).copied().unwrap_or(0);
                let (served_5h, served_week, requests_week) =
                    st.record.ledger.account_stats(&id, p);
                let quota = donor
                    .as_ref()
                    .map(|d| d.quota_snapshot(p))
                    .unwrap_or(Value::Null);
                let identity = donor
                    .as_ref()
                    .map(|d| d.logins.identity(p))
                    .unwrap_or_else(|| c.identity.clone());
                let expires = donor.as_ref().and_then(|d| d.logins.expiry(p));
                let renew_failed = donor.as_ref().is_some_and(|d| d.renew_failed(p));
                json!({
                    "id": id,
                    "provider": p,
                    "name": p.name(),
                    "primary": c.primary,
                    "folder": c.folder.label(),
                    "email": identity.email,
                    "plan": identity.plan,
                    "found": c.found || st.runtime.ready_accounts.iter().any(|r| r == &id),
                    "duplicates": c.duplicates,
                    "enabled": cfg.enabled,
                    "paused": cfg.paused,
                    "stop_at_5h": cfg.stop_at_5h,
                    "stop_at_week": cfg.stop_at_week,
                    "state": state_str,
                    "reason": reason,
                    "bench_until": bench_until,
                    "active": active,
                    "served_5h": served_5h,
                    "served_week": served_week,
                    "requests_week": requests_week,
                    "quota": quota,
                    "expires": expires,
                    "renew_failed": renew_failed,
                })
            })
            .collect();

        let mut usage = st.record.ledger.circle_stats();
        usage["active_slots"] = json!(st.runtime.active.values().sum::<u32>());
        let in_flight = st.runtime.in_flight.clone();
        let recent_activity: Vec<_> = st
            .runtime
            .recent_activity
            .iter()
            .take(30)
            .cloned()
            .collect();

        json!({
            "configured": true,
            "running": true,
            "name": st.record.name,
            "id": st.record.id,
            "peers": peers,
            "accounts": accounts,
            "limits": st.record.limits,
            "providers": st.record.providers,
            "offering_providers": offering_providers,
            "paused": st.record.paused,
            "revision": st.record.revision,
            "pending_invites": pending_invites,
            "next_invite_expires_at": next_invite_expires_at,
            "max_friends": FRIENDS,
            "ready_logins": st.runtime.logins,
            "usage": usage,
            "in_flight": in_flight,
            "recent_activity": recent_activity,
        })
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
                self.lock().runtime.invitations.clear();
            }
            "pause" => {
                let paused = args["paused"].as_bool().unwrap_or(true);
                let mut st = self.lock();
                self.update(&mut st, |r| {
                    r.paused = paused;
                    Ok(())
                })?;
            }
            "join" => timeout(IO * 2, self.join(args["code"].as_str().ok_or(BAD)?))
                .await
                .map_err(failed)??,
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
                if expected_rev.is_some_and(|rev| rev != st.record.revision) {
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
                self.update(&mut st, |r| {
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
                if expected_rev.is_some_and(|rev| rev != st.record.revision) {
                    return Err("Sharing settings changed elsewhere while you were editing. Reload the latest values or save again to overwrite.".into());
                }
                self.update(&mut st, |r| {
                    r.limits = limits;
                    r.providers = providers;
                    r.sync_primary_accounts_from_providers();
                    Ok(())
                })?;
            }
            op @ ("approve" | "revoke") => {
                let mut st = self.lock();
                if op == "approve" && expected_rev.is_some_and(|rev| rev != st.record.revision) {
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
                self.update(&mut st, |r| {
                    if op == "revoke" {
                        r.peers.remove(id);
                    } else {
                        let p = r.peers.get_mut(id).ok_or("Unknown friend")?;
                        if !p.approved && args["phrase"].as_str() != Some(&p.phrase) {
                            return Err("Compare all four words with your friend first".into());
                        }
                        if let Some(label) = args["label"].as_str() {
                            if !label.is_empty() && !valid_name(label) {
                                return Err("Choose a shorter name".into());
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
                }
                if let Some(live) = st.runtime.live.remove(id) {
                    live.conn.close(1u32.into(), b"permissions changed");
                }
            }
            _ => return Err("Unknown circle action".into()),
        }
        Ok(self.view())
    }
}

fn limits(args: &Value) -> Result<Limits> {
    let limits: Limits = serde_json::from_value(args["limits"].clone())
        .map_err(|_| "Enter token limits and slots")?;
    if limits.slots > 10 || limits.week > 1_000_000_000 || limits.five_hours > limits.week {
        return Err("Use 0–10 slots and a five-hour cap no higher than the weekly cap (up to 1 billion tokens)".into());
    }
    Ok(limits)
}
