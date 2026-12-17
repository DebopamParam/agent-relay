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

    async fn check_logins(self: Arc<Self>) {
        loop {
            let providers = {
                let st = self.lock();
                if st
                    .record
                    .peers
                    .values()
                    .any(|p| p.approved && p.may_consume)
                {
                    st.record.providers.clone()
                } else {
                    Vec::new()
                }
            };
            let donor = self.donor.clone();
            let logins = tokio::task::spawn_blocking(move || {
                donor.reload_owner();
                let enabled = providers.contains(&Provider::Antigravity);
                donor.set_view(if enabled {
                    json!({"providers":{"antigravity":{}}})
                } else {
                    Value::Null
                });
                providers
                    .into_iter()
                    .filter(|&p| donor.circle_ready(p))
                    .collect()
            })
            .await
            .unwrap_or_default();
            self.lock().runtime.logins = logins;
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
                stream = conn.accept_bi(), if jobs.len() < 12 => {
                    let Ok((mut send, mut recv)) = stream else { break };
                    let node = self.clone();
                    let conn = conn.clone();
                    jobs.spawn(async move {
                        let stopped = send.stopped();
                        tokio::select! {
                            _ = stopped => {},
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
                }
            };
            let remote: Summary = timeout(IO, async {
                write(tx, &summary).await?;
                read(rx).await
            })
            .await
            .map_err(failed)??;
            if remote.address.id != id || remote.offers.len() > 3 {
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
