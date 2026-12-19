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
struct Summary {
    approved: bool,
    offers: Vec<Provider>,
    address: EndpointAddr,
    #[serde(default)]
    claims: Vec<AccountClaim>,
}

impl Node {
    pub(super) async fn run(self: Arc<Self>) {
        let mut tasks = JoinSet::new();
        tasks.spawn(self.clone().check_logins());
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        let mut dialing: HashMap<EndpointId, tokio::task::AbortHandle> = HashMap::new();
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
                    for (&id, peer) in &st.record.peers {
                        if st.runtime.live.contains_key(&id) || dialing.contains_key(&id) { continue; }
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
            Hello::Connect => self.connected(conn, tx, rx).await,
        }
    }

    async fn dial(self: Arc<Self>, addr: EndpointAddr) {
        // Stagger simultaneous opens. Either end can repair a changed relay.
        if addr.id < self.endpoint.id() {
            tokio::time::sleep(Duration::from_millis(600)).await;
        }
        if self.lock().runtime.live.contains_key(&addr.id) {
            return;
        }
        let Ok(Ok(conn)) = timeout(IO, self.endpoint.connect(addr, ALPN)).await else {
            return;
        };
        let Ok(Ok((mut tx, rx))) = timeout(IO, conn.open_bi()).await else {
            return;
        };
        if write(&mut tx, &Hello::Connect).await.is_ok() {
            self.connected(conn, tx, rx).await;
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
                    st.record.revision,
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
                        let manual: Vec<_> = f
                            .shared_folders
                            .iter()
                            .chain(&f.added_folders)
                            .cloned()
                            .collect();
                        crate::login_finder::discover(&manual)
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

    async fn connected(self: Arc<Self>, conn: Connection, mut tx: SendStream, mut rx: RecvStream) {
        let id = conn.remote_id();
        {
            let mut st = self.lock();
            if !st.record.peers.contains_key(&id) || st.runtime.live.contains_key(&id) {
                conn.close(1u32.into(), b"unauthorized");
                return;
            }
            st.runtime.live.insert(
                id,
                Live {
                    conn: conn.clone(),
                    offers: vec![],
                    claims: vec![],
                    at: Instant::now(),
                    remote_approved: false,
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
        conn.close(0u32.into(), b"offline");
        let mut st = self.lock();
        if st.current(&conn) {
            st.runtime.live.remove(&id);
        }
    }

    async fn heartbeat(
        &self,
        conn: &Connection,
        tx: &mut SendStream,
        rx: &mut RecvStream,
    ) -> Result<()> {
        let id = conn.remote_id();
        loop {
            let summary = {
                let st = self.lock();
                let p = st.record.peers.get(&id).ok_or("revoked")?;
                Summary {
                    approved: p.approved,
                    offers: self.offers(&st, id),
                    address: self.address()?,
                    claims: self.local_claims(&st),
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
            let addr = self.checked_addr(remote.address)?;
            {
                let mut st = self.lock();
                if !st.current(conn) {
                    return Err(failed(()));
                }
                if st.record.peers[&id].addr != addr {
                    self.update(&mut st, |r| {
                        r.peers.get_mut(&id).ok_or("revoked")?.addr = addr;
                        Ok(())
                    })?;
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
