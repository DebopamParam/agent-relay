use super::*;
use crate::link::Event;
use crate::proxy::fail;
use axum::{body::Body, response::Response};
use bytes::Bytes;
use mesh::{read, write};
use policy::request::{prefix_chain, vet_request, Mark};
use protocol::messages::Usage;
use std::io;

/// The most a request may carry through a circle.
pub(crate) const BODY: usize = 4 * 1024 * 1024;
pub(crate) const TOO_LARGE: &str = "Circle requests are limited to 4 MiB";
const CHUNK: usize = protocol::frame::MAX_CHUNK;

#[derive(Serialize, Deserialize)]
pub(super) struct Head {
    pub provider: Provider,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub len: usize,
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub(super) enum Reply {
    Upload,
    Refused(u16),
    Busy,
    Limited,
    Stream { sse: bool },
}

fn policy_config() -> policy::Config {
    policy::Config {
        max_output_tokens: 8192,
        codex_clients: std::env::var("RELAY_CODEX_CLIENTS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
        ..Default::default()
    }
}

impl Node {
    pub(super) async fn serve(
        &self,
        conn: &Connection,
        tx: &mut SendStream,
        rx: &mut RecvStream,
    ) -> Result<()> {
        let head: Head = timeout(IO, read(rx)).await.map_err(failed)??;
        // Permission and the signal that it was withdrawn, taken together.
        let gate = {
            let st = self.lock();
            let peer = st.record.peers.get(&conn.remote_id());
            peer.filter(|p| p.approved && p.may_consume && st.current(conn))
                .and_then(|_| st.runtime.live.get(&conn.remote_id()))
                .map(|l| l.serving.subscribe())
        };
        let Some(mut gate) = gate else {
            crate::say(&format!(
                "■ circle refused {} from peer {} (not approved to use quota)",
                head.provider.name(),
                &conn.remote_id().to_string()[..8]
            ));
            return write(tx, &Reply::Refused(403)).await;
        };
        let stopped = tokio::select! {
            done = self.serve_allowed(conn, tx, rx, head) => return done,
            _ = gate.changed() => "permission withdrawn",
            _ = self.cancelled() => STOPPED,
        };
        let _ = tx.reset(code::REVOKED.into());
        Err(stopped.into())
    }

    async fn serve_allowed(
        &self,
        conn: &Connection,
        tx: &mut SendStream,
        rx: &mut RecvStream,
        head: Head,
    ) -> Result<()> {
        if head.len > BODY {
            crate::say(&format!(
                "■ circle refused {} ({} bytes exceeds limit)",
                head.provider.name(),
                head.len
            ));
            return write(tx, &Reply::Refused(413)).await;
        }
        let Ok(permit) = self.uploads.try_acquire() else {
            return write(tx, &Reply::Busy).await;
        };
        write(tx, &Reply::Upload).await?;
        let raw = timeout(IO, rx.read_to_end(head.len))
            .await
            .map_err(failed)?
            .map_err(failed)?;
        if raw.len() != head.len {
            return write(tx, &Reply::Refused(400)).await;
        }
        let p = head.provider;
        let vetted = match vet_request(&policy_config(), p, &head.path, &head.headers, &raw) {
            Ok(v) => v,
            Err(e) => {
                crate::say(&format!(
                    "■ circle donor rejected {} request by policy ({})",
                    p.name(),
                    e.code
                ));
                return write(tx, &Reply::Refused(e.code)).await;
            }
        };
        drop(raw);
        drop(permit);
        // Every attempt sends the same bytes: only what an attempt needs is kept, and shared.
        let headers = vetted.headers;
        let body = Bytes::from(vetted.body);
        let cost = admission::cost(p, &head.path, body.len());
        let mut tried: Vec<String> = Vec::new();
        let mut saw_limited = false;
        'attempt: for _ in 0..8 {
            let Ok(mut reservation) = self.reserve_account(conn, p, cost, &tried) else {
                return write(
                    tx,
                    if saw_limited {
                        &Reply::Limited
                    } else {
                        &Reply::Busy
                    },
                )
                .await;
            };
            let donor = reservation.donor.clone();
            let account_id = reservation.account_id.clone();
            let (out, mut events) = tokio::sync::mpsc::channel(4);
            let job = donor.serve_circle(p, &head.path, &headers, body.clone(), out);
            tokio::pin!(job);
            let stopped = tx.stopped();
            tokio::pin!(stopped);
            let drain = tokio::time::sleep(Duration::from_secs(2));
            tokio::pin!(drain);
            let mut scanner = provider::UsageScanner::new(p);
            let mut sse = false;
            let mut peer_stopped = false;
            let mut ended = false;
            loop {
                let event = tokio::select! {
                    _ = &mut stopped, if !peer_stopped => {
                        if sse && scanner.finished() {
                            peer_stopped = true;
                            drain.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(2));
                            continue;
                        }
                        return Err(failed(()));
                    }
                    _ = &mut drain, if peer_stopped => {
                        let (input, cached, output) = scanner.tokens();
                        return reservation.settle(
                            Usage {
                                input: input.max(0) as u64,
                                cached: cached.max(0) as u64,
                                output: output.max(0) as u64,
                            },
                            None,
                            "ok",
                        );
                    }
                    _ = &mut job, if !ended => { ended = true; continue; },
                    event = events.recv() => event,
                };
                match event {
                    Some(Event::Head { status, meta }) => {
                        if status == 429 {
                            let delay = meta
                                .get("retry-after")
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(60);
                            reservation.settle(Usage::default(), Some(delay), "429")?;
                            saw_limited = true;
                            tried.push(account_id);
                            continue 'attempt;
                        }
                        if status != 200 {
                            let safe = matches!(
                                policy::donor_fault(status, &meta),
                                Some(
                                    policy::DonorFault::Paused
                                        | policy::DonorFault::LoginRejected
                                        | policy::DonorFault::LoginUnavailable
                                )
                            );
                            let label = format!("http_{status}");
                            let _ = if meta.contains_key(crate::donor::UNSPENT) {
                                reservation.release(&label)
                            } else {
                                reservation.settle(Usage::default(), None, &label)
                            };
                            if safe {
                                tried.push(account_id);
                                continue 'attempt;
                            }
                            return write(tx, &Reply::Refused(status)).await;
                        }
                        sse = provider::streams(
                            p,
                            &head.path,
                            meta.get("content-type").map(String::as_str).unwrap_or(""),
                        );
                        write(tx, &Reply::Stream { sse }).await?;
                    }
                    Some(Event::Data(data)) => {
                        if sse {
                            scanner.feed(&data);
                        }
                        if !peer_stopped {
                            let wrote = tx
                                .write_all(&(data.len() as u32).to_be_bytes())
                                .await
                                .is_ok()
                                && tx.write_all(&data).await.is_ok();
                            if !wrote {
                                if sse && scanner.finished() {
                                    peer_stopped = true;
                                    drain.as_mut().reset(
                                        tokio::time::Instant::now() + Duration::from_secs(2),
                                    );
                                } else {
                                    return Err(failed(()));
                                }
                            }
                        }
                    }
                    Some(Event::End(usage)) => {
                        reservation.settle(usage, None, "ok")?;
                        if !peer_stopped {
                            tx.write_all(&[0; 4]).await.map_err(failed)?;
                        }
                        return Ok(());
                    }
                    _ if peer_stopped && sse && scanner.finished() => {
                        let (input, cached, output) = scanner.tokens();
                        return reservation.settle(
                            Usage {
                                input: input.max(0) as u64,
                                cached: cached.max(0) as u64,
                                output: output.max(0) as u64,
                            },
                            None,
                            "ok",
                        );
                    }
                    _ => return Err(failed(())),
                }
            }
        }
        write(
            tx,
            if saw_limited {
                &Reply::Limited
            } else {
                &Reply::Busy
            },
        )
        .await
    }
}

#[derive(Default)]
pub(super) struct Routes {
    pins: HashMap<String, (EndpointId, Instant)>,
    cache: HashMap<(EndpointId, Mark), Instant>,
    bench: HashMap<(EndpointId, Provider), Instant>,
    active: HashMap<EndpointId, usize>,
}
struct Placement {
    node: Arc<Node>,
    id: EndpointId,
    /// Changes when the person withdraws "may receive prompts" for this friend.
    gate: watch::Receiver<u64>,
}
impl Placement {
    /// Ends when this request may no longer run: the circle stopped or the friend may no
    /// longer see its prompts.
    async fn withdrawn(&mut self) {
        tokio::select! {
            _ = self.gate.changed() => {}
            _ = self.node.cancelled() => {}
        }
    }
}
impl Drop for Placement {
    fn drop(&mut self) {
        let mut st = self.node.lock();
        let active = &mut st.runtime.routes.active;
        if let Some(n) = active.get_mut(&self.id) {
            *n -= 1;
            if *n == 0 {
                active.remove(&self.id);
            }
        }
    }
}
impl Node {
    fn candidates(
        &self,
        p: Provider,
        session: &str,
        marks: &[(Mark, f64)],
        size: f64,
    ) -> Vec<EndpointId> {
        let mut st = self.lock();
        let State {
            record, runtime, ..
        } = &mut *st;
        let routes = &mut runtime.routes;
        let ttl = Duration::from_secs(300);
        routes.cache.retain(|_, at| at.elapsed() < ttl);
        routes.pins.retain(|_, (_, at)| at.elapsed() < ttl);
        routes
            .bench
            .retain(|_, at| at.elapsed() < Duration::from_secs(5));
        let mut ids: Vec<_> = record
            .peers
            .iter()
            .filter_map(|(&id, peer)| {
                let live = runtime.live.get(&id)?;
                (peer.approved
                    && peer.may_receive_prompts
                    && live.remote_approved
                    && live.at.elapsed() < IO
                    && live.offers.contains(&p)
                    && live.conn.close_reason().is_none()
                    && !routes.bench.contains_key(&(id, p)))
                .then_some(id)
            })
            .collect();
        ids.sort_by_key(|&id| {
            let cached = marks
                .iter()
                .rev()
                .find(|(m, _)| routes.cache.contains_key(&(id, *m)))
                .map_or(0., |(_, n)| *n);
            policy::routing::peer_score(
                routes.pins.get(session).is_some_and(|(pin, _)| *pin == id),
                size,
                cached,
                routes.active.get(&id).copied().unwrap_or(0),
            )
        });
        ids
    }

    pub(crate) async fn dispatch(
        self: &Arc<Self>,
        provider: Provider,
        path: String,
        headers: Vec<(String, String)>,
        body: Bytes,
    ) -> Response {
        if body.len() > BODY {
            return fail(413, TOO_LARGE);
        }
        if headers
            .iter()
            .any(|(k, v)| k == "x-relay-check" && v == "client")
        {
            return if policy::client_allowed(&policy_config(), provider, &headers) {
                Response::new(Body::empty())
            } else {
                fail(403, "This route only serves approved clients")
            };
        }
        let vetted = match vet_request(&policy_config(), provider, &path, &headers, &body) {
            Ok(v) => v,
            Err(e) => {
                crate::say(&format!(
                    "■ circle local {} request rejected by policy ({})",
                    provider.name(),
                    e.code
                ));
                return fail(e.code, "Circle request rejected by policy");
            }
        };
        let session = policy::session_key("circle", provider, &headers, Some(&vetted.parsed));
        let marks = prefix_chain(provider, Some(&vetted.parsed));
        let head = Head {
            provider,
            path,
            headers: vetted.headers,
            len: vetted.body.len(),
        };
        let upload = vetted.body;
        drop(vetted.parsed);
        drop(body);
        // A launcher may have started the endpoint just before the first request.
        let ids = loop {
            let ids = self.candidates(provider, &session, &marks, head.len as f64 / 4.);
            if !ids.is_empty()
                || self.started.elapsed() >= IO
                || !self
                    .lock()
                    .record
                    .peers
                    .values()
                    .any(|p| p.approved && p.may_receive_prompts)
            {
                break ids;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                _ = self.cancelled() => return fail(503, STOPPED),
            }
        };
        for id in ids {
            let (conn, gate) = {
                let mut st = self.lock();
                if !st
                    .record
                    .peers
                    .get(&id)
                    .is_some_and(|p| p.approved && p.may_receive_prompts)
                {
                    continue;
                }
                let Some(live) = st.runtime.live.get(&id) else {
                    continue;
                };
                let conn = live.conn.clone();
                let gate = live.using.subscribe();
                *st.runtime.routes.active.entry(id).or_default() += 1;
                (conn, gate)
            };
            let mut placement = Placement {
                node: self.clone(),
                id,
                gate,
            };
            // The donor cannot dispatch until the upload ends. Retry a lost
            // connection only before that point, or on an explicit refusal.
            let Ok(Ok((mut tx, mut rx, reply))) = timeout(IO, async {
                let (mut tx, mut rx) = conn.open_bi().await.map_err(failed)?;
                write(&mut tx, &head).await?;
                let reply = read::<Reply>(&mut rx).await?;
                Ok::<_, String>((tx, rx, reply))
            })
            .await
            else {
                continue;
            };
            let uploaded = reply == Reply::Upload;
            let reply = if uploaded {
                if !self.lock().current(&conn) {
                    continue;
                }
                let Ok(Ok(())) = timeout(IO, tx.write_all(&upload)).await else {
                    let _ = tx.reset(1u32.into());
                    continue;
                };
                if tx.finish().is_err() {
                    return fail(502, "Circle upload interrupted");
                }
                let reply = tokio::select! {
                    reply = timeout(Duration::from_secs(120), read(&mut rx)) => reply.ok(),
                    _ = placement.withdrawn() => None,
                };
                match reply {
                    Some(Ok(reply)) => reply,
                    _ => return fail(502, "Circle request interrupted after upload"),
                }
            } else {
                reply
            };
            match reply {
                Reply::Busy => continue,
                Reply::Limited => {
                    self.lock()
                        .runtime
                        .routes
                        .bench
                        .insert((id, provider), Instant::now());
                    continue;
                }
                Reply::Stream { sse } if uploaded => {
                    let mut st = self.lock();
                    let routes = &mut st.runtime.routes;
                    if routes.pins.len() >= 1024 {
                        routes.pins.clear();
                    }
                    routes.pins.insert(session, (id, Instant::now()));
                    if routes.cache.len() >= 8192 {
                        routes.cache.clear();
                    }
                    for (mark, _) in marks.iter().rev().take(256) {
                        routes.cache.insert((id, *mark), Instant::now());
                    }
                    return stream(rx, placement, sse);
                }
                Reply::Refused(code) if (400..=599).contains(&code) => {
                    crate::say(&format!(
                        "■ circle friend declined {} request ({code})",
                        provider.name()
                    ));
                    return fail(code, "Friend declined the request");
                }
                _ => return fail(502, "Invalid circle response"),
            }
        }
        let offering_but_prompts_off = {
            let st = self.lock();
            st.record.peers.iter().any(|(id, peer)| {
                peer.approved
                    && !peer.may_receive_prompts
                    && st.runtime.live.get(id).is_some_and(|l| {
                        l.remote_approved
                            && l.at.elapsed() < IO
                            && l.conn.close_reason().is_none()
                            && l.offers.contains(&provider)
                    })
            })
        };
        let msg = if offering_but_prompts_off {
            format!(
                "Friends are offering {}, but 'Use Pool' is off in Agent Relay -> Circle -> Member settings",
                provider.name()
            )
        } else {
            format!(
                "No approved friend has capacity for {} right now",
                provider.name()
            )
        };
        crate::say(&format!("■ circle 503: {msg}"));
        let mut resp = fail(503, &msg);
        resp.headers_mut().insert(
            axum::http::header::HeaderName::from_static("x-should-retry"),
            axum::http::HeaderValue::from_static("false"),
        );
        resp
    }
}

fn stream(rx: RecvStream, placement: Placement, sse: bool) -> Response {
    let chunks =
        futures_util::stream::try_unfold((rx, placement), |(mut rx, mut placement)| async move {
            let next = timeout(Duration::from_secs(120), async {
                let n = mesh::length(&mut rx, CHUNK).await?;
                if n == 0 {
                    return Ok(None);
                }
                let mut buf = vec![0; n];
                rx.read_exact(&mut buf).await.map_err(failed)?;
                Ok::<_, String>(Some(Bytes::from(buf)))
            });
            let next = tokio::select! {
                next = next => next.map_err(io::Error::other)?.map_err(io::Error::other)?,
                _ = placement.withdrawn() => return Err(io::Error::other(STOPPED)),
            };
            Ok::<_, io::Error>(next.map(|data| (data, (rx, placement))))
        });
    Response::builder()
        .header(
            "content-type",
            if sse {
                "text/event-stream"
            } else {
                "application/json"
            },
        )
        .body(Body::from_stream(chunks))
        .expect("static response headers")
}

#[cfg(test)]
impl Routes {
    pub(super) fn pin_for_test(&mut self, id: EndpointId) {
        let key = policy::session_key("circle", Provider::Claude, &[] as &[(&str, &str)], None);
        self.pins.insert(key, (id, Instant::now()));
    }
}
