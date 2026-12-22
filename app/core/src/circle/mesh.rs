//! One bidirectional control stream per authenticated pair, and one bidirectional
//! stream per job. A lost control stream tears down all work on that connection.
use super::*;
use tokio::task::JoinSet;

const FRAME: usize = 64 * 1024;

pub(super) async fn write<T: Serialize>(tx: &mut SendStream, value: &T) -> Result<()> {
    let data = serde_json::to_vec(value).map_err(failed)?;
    if data.len() > FRAME {
        return Err(failed(()));
    }
    tx.write_all(&(data.len() as u32).to_be_bytes())
        .await
        .map_err(failed)?;
    tx.write_all(&data).await.map_err(failed)
}
pub(super) async fn length(rx: &mut RecvStream, max: usize) -> Result<usize> {
    let mut buf = [0; 4];
    rx.read_exact(&mut buf).await.map_err(failed)?;
    let n = u32::from_be_bytes(buf) as usize;
    if n > max {
        return Err(failed(()));
    }
    Ok(n)
}
pub(super) async fn read<T: serde::de::DeserializeOwned>(rx: &mut RecvStream) -> Result<T> {
    let mut buf = vec![0; length(rx, FRAME).await?];
    rx.read_exact(&mut buf).await.map_err(failed)?;
    serde_json::from_slice(&buf).map_err(failed)
}

#[derive(Serialize, Deserialize)]
pub(super) enum Hello {
    Pair { code: String, addr: EndpointAddr },
    Connect,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Summary {
    approved: bool,
    offers: Vec<Provider>,
    address: EndpointAddr,
    #[serde(default)]
    claims: Vec<AccountClaim>,
    // From v0.2.6, to approved friends only. Older apps ignore these. The documents are kept
    // as sent, so that one that does not read cannot end the connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) name: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) joined_name: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) gov_have: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) governance: Option<Value>,
}

/// How long a connection may say nothing before a new one from the same friend replaces it.
/// A heartbeat comes every two seconds.
const SILENT: Duration = Duration::from_secs(8);

/// The wait before calling a friend again: 2 s, doubled for each call that failed, at most a
/// minute, and spread so that a circle does not call all at once.
fn redial(failures: u32) -> Duration {
    let base = 2f64.powi(failures.clamp(1, 6) as i32).min(60.0);
    Duration::from_secs_f64((base * (0.75 + crate::link::jitter() * 0.5)).min(60.0))
}

impl Node {
    pub(super) async fn run(self: Arc<Self>) {
        let mut tasks = JoinSet::new();
        tasks.spawn(self.clone().check_logins());
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        let mut dialing: HashMap<EndpointId, tokio::task::AbortHandle> = HashMap::new();
        let mut waiting: HashMap<EndpointId, (u32, Instant)> = HashMap::new();
        loop {
            tokio::select! {
                Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
                incoming = self.endpoint.accept() => {
                    let Some(incoming) = incoming else { break };
                    if tasks.len() >= 32 {
                        incoming.refuse();
                    } else {
                        tasks.spawn(self.clone().accept(incoming));
                    }
                }
                _ = tick.tick() => {
                    dialing.retain(|_, handle| !handle.is_finished());
                    let st = self.lock();
                    waiting.retain(|id, _| st.record.peers.contains_key(id));
                    for (&id, peer) in &st.record.peers {
                        if st.runtime.live.contains_key(&id) {
                            waiting.remove(&id);
                            continue;
                        }
                        let (failures, next) = waiting.get(&id).copied().unwrap_or((0, Instant::now()));
                        // A friend whose device removed this one is not called: it calls, or
                        // the two pair again.
                        if dialing.contains_key(&id) || peer.revoked_by_remote || next > Instant::now() {
                            continue;
                        }
                        let failures = failures.saturating_add(1);
                        waiting.insert(id, (failures, Instant::now() + redial(failures)));
                        dialing.insert(id, tasks.spawn(self.clone().dial(peer.addr.clone())));
                    }
                }
            }
        }
    }

    async fn accept(self: Arc<Self>, incoming: iroh::endpoint::Incoming) {
        let handshake = async {
            let conn = incoming.await.map_err(failed)?;
            let (tx, mut rx) = conn.accept_bi().await.map_err(failed)?;
            let hello = read(&mut rx).await?;
            Ok::<_, String>((conn, tx, rx, hello))
        };
        let Ok(Ok((conn, mut tx, rx, hello))) = timeout(IO, handshake).await else {
            return;
        };
        match hello {
            Hello::Pair { code, addr } => {
                let ok = self.accept_pair(&conn, addr, &code);
                let _ = write(&mut tx, &ok).await;
                let _ = tx.finish();
                let _ = timeout(IO, tx.stopped()).await;
            }
            Hello::Connect => self.connected(conn, tx, rx, true).await,
        }
    }

    async fn dial(self: Arc<Self>, addr: EndpointAddr) {
        // Stagger simultaneous opens. Either end can repair a changed relay.
        if addr.id < self.endpoint.id() {
            tokio::time::sleep(Duration::from_millis(600)).await;
        }
        // Connected or removed in the meantime.
        let id = addr.id;
        let wanted = || {
            let st = self.lock();
            st.record.peers.contains_key(&id) && !st.runtime.live.contains_key(&id)
        };
        if !wanted() {
            return;
        }
        let Ok(Ok(conn)) = timeout(IO, self.endpoint.connect(addr, ALPN)).await else {
            return;
        };
        if !wanted() {
            conn.close(code::DUPLICATE.into(), b"duplicate");
            return;
        }
        let Ok(Ok((mut tx, rx))) = timeout(IO, conn.open_bi()).await else {
            return;
        };
        if write(&mut tx, &Hello::Connect).await.is_ok() {
            self.connected(conn, tx, rx, false).await;
        }
    }

    fn synthetic_candidates(&self) -> Vec<crate::login_finder::Candidate> {
        let mut out: Vec<_> = Provider::ALL
            .into_iter()
            .map(|p| {
                let folder = crate::login_finder::primary_folder(&self.donor.logins, p);
                let found = self.donor.logins.has_credential_source(p);
                let identity = self.donor.logins.finder_identity(p);
                crate::login_finder::Candidate::synthetic(folder, identity, found)
            })
            .collect();
        let extras = self.extra_donors.lock().unwrap_or_else(|e| e.into_inner());
        for entry in extras.values() {
            let p = entry.folder.provider;
            let found = entry.donor.logins.has_credential_source(p);
            let identity = entry.donor.logins.finder_identity(p);
            let mut c =
                crate::login_finder::Candidate::synthetic(entry.folder.clone(), identity, found);
            c.primary = false;
            out.push(c);
        }
        out
    }

    async fn check_logins(self: Arc<Self>) {
        let mut last_scan: Option<Instant> = None;
        let mut last_rev: Option<u64> = None;
        loop {
            let (record_snapshot, rev, cached_candidates) = {
                let st = self.lock();
                (
                    st.record.clone(),
                    st.record.settings_revision,
                    st.runtime.candidates.clone(),
                )
            };

            let rescan = last_scan.is_none_or(|t| t.elapsed() >= Duration::from_secs(6))
                || last_rev != Some(rev)
                || cached_candidates.is_empty();
            let candidates = if rescan {
                last_scan = Some(Instant::now());
                last_rev = Some(rev);
                if self.loopback {
                    self.synthetic_candidates()
                } else {
                    let base = self.base.clone();
                    tokio::task::spawn_blocking(move || {
                        let f: crate::engine::AppFile =
                            config::read_json(&base.home.join("app.json")).unwrap_or_default();
                        crate::login_finder::discover(&f.folders())
                    })
                    .await
                    .unwrap_or(cached_candidates)
                }
            } else {
                cached_candidates
            };

            // Reconcile extra non-primary donors (only spawn watchers for explicitly enabled accounts).
            if !self.loopback {
                let keep_fresh =
                    config::read_json::<crate::engine::AppFile>(&self.base.home.join("app.json"))
                        .map(|f| f.keep_fresh)
                        .unwrap_or(true);
                let mut desired_extra: HashMap<String, crate::login_finder::Folder> =
                    HashMap::new();
                for c in &candidates {
                    if c.primary {
                        continue;
                    }
                    let id = c.id();
                    let cfg = record_snapshot.account_cfg(&id, c.folder.provider, false);
                    if cfg.enabled {
                        desired_extra.insert(id, c.folder.clone());
                    }
                }
                let mut extras = self.extra_donors.lock().unwrap_or_else(|e| e.into_inner());
                extras.retain(|id, entry| {
                    desired_extra
                        .get(id)
                        .is_some_and(|folder| folder == &entry.folder)
                });
                for (id, folder) in desired_extra {
                    if extras.contains_key(&id) {
                        continue;
                    }
                    if let Ok(donor) = Donor::new_account(
                        self.base.clone(),
                        String::new(),
                        folder.clone(),
                        Settings {
                            slots: 64,
                            stop_at: 85.0,
                        },
                    ) {
                        let donor = Arc::new(donor);
                        let mut tasks = JoinSet::new();
                        match folder.provider {
                            Provider::Codex => {
                                if let Some(target) = donor.codex_usage_target.clone() {
                                    tasks.spawn(crate::codex_usage::watch(donor.clone(), target));
                                }
                            }
                            Provider::Antigravity => {
                                tasks.spawn(crate::antigravity::watch(donor.clone()));
                            }
                            Provider::Claude => {}
                        }
                        if keep_fresh {
                            tasks.spawn(crate::refresh::watch(donor.clone()));
                        }
                        extras.insert(
                            id,
                            ExtraAccount {
                                donor,
                                folder,
                                _tasks: tasks,
                            },
                        );
                    }
                }
            }

            // Build the check list: (account_id, provider, primary, donor, stop_at_5h, stop_at_week)
            let mut to_check: Vec<(String, Provider, bool, Arc<Donor>, f64, f64)> = Vec::new();
            let mut primary_agy_enabled = false;
            for p in Provider::ALL {
                let id = p.as_str().to_string();
                let cfg = record_snapshot.account_cfg(&id, p, true);
                if cfg.enabled {
                    if p == Provider::Antigravity {
                        primary_agy_enabled = true;
                    }
                    to_check.push((
                        id,
                        p,
                        true,
                        self.donor.clone(),
                        cfg.stop_at_5h,
                        cfg.stop_at_week,
                    ));
                }
            }
            {
                let extras = self.extra_donors.lock().unwrap_or_else(|e| e.into_inner());
                for (id, entry) in extras.iter() {
                    let p = entry.folder.provider;
                    let cfg = record_snapshot.account_cfg(id, p, false);
                    if cfg.enabled {
                        to_check.push((
                            id.clone(),
                            p,
                            false,
                            entry.donor.clone(),
                            cfg.stop_at_5h,
                            cfg.stop_at_week,
                        ));
                    }
                }
            }

            let primary_donor = self.donor.clone();
            let check_inputs: Vec<_> = to_check
                .iter()
                .map(|(id, p, _, d, s5, sw)| (id.clone(), *p, d.clone(), *s5, *sw))
                .collect();
            let (ready_accounts, ready_providers) = tokio::task::spawn_blocking(move || {
                let mut accts = Vec::new();
                let mut provs = Vec::new();
                for (id, p, donor, s5, sw) in check_inputs {
                    if donor.circle_ready_at(p, s5, sw) {
                        accts.push(id);
                        if !provs.contains(&p) {
                            provs.push(p);
                        }
                    }
                }
                (accts, provs)
            })
            .await
            .unwrap_or_default();

            let mut primary_providers_view = serde_json::Map::new();
            let mut extra_views: Vec<(Arc<Donor>, Provider, bool)> = Vec::new();
            {
                let mut st = self.lock();
                st.runtime.candidates = candidates;
                st.runtime.ready_accounts = ready_accounts.clone();
                st.runtime.logins = ready_providers;

                // Track when each actively enabled, unpaused, ready account started sharing
                // (in memory only, matching Gateway's `sharing_since` arbitration).
                let t_now = now();
                let mut active_ids = std::collections::HashSet::new();
                if !st.record.paused {
                    for (id, p, primary, _, _, _) in &to_check {
                        let cfg = st.record.account_cfg(id, *p, *primary);
                        if cfg.enabled
                            && !cfg.paused
                            && st.runtime.ready_accounts.iter().any(|r| r == id)
                        {
                            active_ids.insert(id.clone());
                            st.runtime.sharing_since.entry(id.clone()).or_insert(t_now);
                        }
                    }
                }
                st.runtime
                    .sharing_since
                    .retain(|id, _| active_ids.contains(id));

                // Propagate duplicate state to Donor views so shadowed accounts pause background
                // quota polling (`codex_usage` / `antigravity`) and token refresh (`refresh`).
                for (id, p, primary, donor, _, _) in &to_check {
                    let is_dup = self
                        .duplicate_winner(&st, id, *p, *primary, Some(donor))
                        .is_some();
                    if *primary {
                        if is_dup {
                            primary_providers_view
                                .insert(p.as_str().into(), json!({"state": "duplicate"}));
                        } else if *p == Provider::Antigravity && primary_agy_enabled {
                            primary_providers_view.insert("antigravity".into(), json!({}));
                        }
                    } else {
                        extra_views.push((donor.clone(), *p, is_dup));
                    }
                }
            }
            primary_donor.set_view(if primary_providers_view.is_empty() {
                Value::Null
            } else {
                json!({"providers": primary_providers_view})
            });
            for (donor, p, is_dup) in extra_views {
                if is_dup {
                    donor.set_view(json!({"providers": { p.as_str(): {"state": "duplicate"} }}));
                } else if p == Provider::Antigravity {
                    donor.set_view(json!({"providers": {"antigravity": {}}}));
                } else {
                    donor.set_view(Value::Null);
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    async fn connected(
        self: Arc<Self>,
        conn: Connection,
        mut tx: SendStream,
        mut rx: RecvStream,
        incoming: bool,
    ) {
        let id = conn.remote_id();
        {
            let mut st = self.lock();
            let Some(peer) = st.record.peers.get(&id) else {
                conn.close(code::REVOKED.into(), b"unauthorized");
                return;
            };
            let back = peer.revoked_by_remote;
            if let Some(old) = st.runtime.live.get(&id) {
                if old.conn.close_reason().is_none() && old.at.elapsed() < SILENT {
                    conn.close(code::DUPLICATE.into(), b"duplicate");
                    return;
                }
                // The friend is calling from a new connection while the old one says nothing:
                // it restarted or changed networks. Both ends prove their key, so the new one
                // is as good.
                old.conn.close(code::DUPLICATE.into(), b"replaced");
            }
            if incoming && back {
                let _ = self.update(&mut st, |r| {
                    if let Some(p) = r.peers.get_mut(&id) {
                        p.revoked_by_remote = false;
                    }
                    Ok(())
                });
            }
            st.runtime.live.insert(
                id,
                Live {
                    conn: conn.clone(),
                    offers: vec![],
                    claims: vec![],
                    at: Instant::now(),
                    remote_approved: false,
                    serving: watch::channel(0).0,
                    using: watch::channel(0).0,
                },
            );
        }
        let mut jobs = JoinSet::new();
        let control = self.heartbeat(&conn, &mut tx, &mut rx);
        tokio::pin!(control);
        loop {
            tokio::select! {
                _ = &mut control => break,
                _ = conn.closed() => break,
                Some(_) = jobs.join_next(), if !jobs.is_empty() => {},
                stream = conn.accept_bi(), if jobs.len() < 64 => {
                    let Ok((mut send, mut recv)) = stream else { break };
                    let node = self.clone();
                    let conn = conn.clone();
                    jobs.spawn(async move {
                        tokio::select! {
                            _ = conn.closed() => {},
                            _ = timeout(Duration::from_secs(900), node.serve(&conn, &mut send, &mut recv)) => {},
                        }
                    });
                }
            }
        }
        // Why the other side closed, before this side adds its own reason.
        let removed = matches!(
            conn.close_reason(),
            Some(iroh::endpoint::ConnectionError::ApplicationClosed(c))
                if c.error_code == code::REVOKED.into()
        );
        conn.close(code::OFFLINE.into(), b"offline");
        let mut st = self.lock();
        if st.current(&conn) {
            st.runtime.live.remove(&id);
        }
        let known = st.record.peers.get(&id);
        if removed && known.is_some_and(|p| !p.revoked_by_remote) {
            crate::say(&format!(
                "○ circle: friend {} no longer has this device",
                &id.to_string()[..8]
            ));
            let _ = self.update(&mut st, |r| {
                if let Some(p) = r.peers.get_mut(&id) {
                    p.revoked_by_remote = true;
                }
                Ok(())
            });
        }
    }

    /// This device's address, or the last one it had. Waits a little when there was never one.
    async fn last_address(&self) -> Result<EndpointAddr> {
        for _ in 0..20 {
            let known = {
                let current = self.address();
                let mut st = self.lock();
                if let Ok(address) = current {
                    st.runtime.address = Some(address);
                }
                st.runtime.address.clone()
            };
            if let Some(address) = known {
                return Ok(address);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        self.address()
    }

    async fn heartbeat(
        &self,
        conn: &Connection,
        tx: &mut SendStream,
        rx: &mut RecvStream,
    ) -> Result<()> {
        let id = conn.remote_id();
        loop {
            // A relay that is away for a moment is no reason to drop a working connection.
            let address = self.last_address().await?;
            let summary = {
                let mut st = self.lock();
                let approved = st.record.peers.get(&id).ok_or("revoked")?.approved;
                let mutual =
                    approved && st.runtime.live.get(&id).is_some_and(|l| l.remote_approved);
                // Before the four words are compared, a friend learns nothing but an address.
                let (gov_have, governance) = if approved {
                    self.governance_for(&mut st, id)
                } else {
                    (None, None)
                };
                Summary {
                    approved,
                    offers: self.offers(&st, id),
                    address,
                    claims: if approved {
                        self.local_claims(&st)
                    } else {
                        vec![]
                    },
                    name: (mutual && !st.record.my_name.is_empty())
                        .then(|| json!(st.record.my_name)),
                    joined_name: (mutual
                        && !st.record.joined_name.is_empty()
                        && st.record.joined_name != st.record.my_name)
                        .then(|| json!(st.record.joined_name)),
                    gov_have,
                    governance,
                }
            };
            let remote: Summary = timeout(IO, async {
                write(tx, &summary).await?;
                read(rx).await
            })
            .await
            .map_err(failed)??;
            if remote.address.id != id
                || remote.offers.len() > 3
                || remote.claims.len() > 24
                || remote.claims.iter().any(|c| c.tag.len() > 64)
            {
                return Err(failed(()));
            }
            // An address this device cannot use changes nothing: the last good one stays.
            let addr = self.checked_addr(remote.address).ok();
            let name = remote.name.as_ref().and_then(Value::as_str);
            let name = name.map(admin::clean_person_name).filter(|n| !n.is_empty());
            let remote_joined = remote.joined_name.as_ref().and_then(Value::as_str);
            let remote_joined = remote_joined
                .map(admin::clean_person_name)
                .filter(|n| !n.is_empty());
            {
                let mut st = self.lock();
                if !st.current(conn) {
                    return Err(failed(()));
                }
                let peer = st.record.peers.get(&id).ok_or("revoked")?;
                let approved = peer.approved;
                let mutual = approved && remote.approved;
                let addr = addr.filter(|a| peer.addr != *a);
                let new_name = name.filter(|n| mutual && peer.remote_name.as_ref() != Some(n));
                // Latch the peer's original joined_name once and never overwrite it, so a later
                // rename always shows who they originally joined as. Prefer locally observed
                // history, then the peer's explicit joined_name over the mutable admin grant so
                // late joiners after a co-admin regrant still latch the founder's original name.
                let latch_joined = (mutual
                    && peer.joined_name.is_none()
                    && (new_name.is_some() || remote_joined.is_some()))
                .then(|| {
                    peer.remote_name
                        .clone()
                        .filter(|n| !n.is_empty())
                        .or(remote_joined)
                        .or_else(|| new_name.clone())
                        .or_else(|| {
                            (st.standing.root == Some(id) && !st.standing.root_name.is_empty())
                                .then(|| st.standing.root_name.clone())
                        })
                })
                .flatten();
                if addr.is_some() || new_name.is_some() || latch_joined.is_some() {
                    self.update(&mut st, |r| {
                        let peer = r.peers.get_mut(&id).ok_or("revoked")?;
                        if let Some(addr) = addr {
                            peer.addr = addr;
                        }
                        if peer.joined_name.is_none() {
                            if let Some(joined) = latch_joined {
                                peer.joined_name = Some(joined);
                            }
                        }
                        if new_name.is_some() {
                            peer.remote_name = new_name;
                        }
                        Ok(())
                    })?;
                }
                if approved {
                    let _ = self.governance_from(&mut st, id, remote.gov_have, remote.governance);
                }
                let live = st.runtime.live.get_mut(&id).ok_or("revoked")?;
                live.at = Instant::now();
                live.offers = remote.offers;
                live.claims = remote.claims;
                live.remote_approved = remote.approved;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}
impl State {
    pub(super) fn current(&self, conn: &Connection) -> bool {
        self.runtime
            .live
            .get(&conn.remote_id())
            .is_some_and(|l| l.conn.stable_id() == conn.stable_id())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_friend_that_is_away_is_called_less_and_less() {
        for (failures, low, high) in [
            (1, 1.5, 2.5),
            (3, 6.0, 10.0),
            (6, 45.0, 60.0),
            (99, 45.0, 60.0),
        ] {
            for _ in 0..50 {
                let wait = redial(failures).as_secs_f64();
                assert!((low..=high).contains(&wait), "{failures}: {wait}");
            }
        }
    }
}
