//! Only this transport can answer a hosted job. Its ids are never registered
//! in the WebSocket response table.
use super::*;
use bytes::Bytes;
use policy::donor_side;
use policy::Headers as _;
use provider::{antigravity::AntigravityShareReading, Meta};
use tokio::sync::{mpsc::UnboundedSender, Semaphore};
use upstream::net;
use zeroize::Zeroize;

pub struct Attempt {
    pub(super) grant: String,
    id: String,
    task: tokio::task::AbortHandle,
}
impl Drop for Attempt {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Headers(Vec<(String, String)>);
impl Drop for Headers {
    fn drop(&mut self) {
        for (_, v) in &mut self.0 {
            v.zeroize();
        }
    }
}
fn auth(lease: &Lease, p: Provider) -> Headers {
    let mut headers = vec![(
        "Authorization".into(),
        format!("Bearer {}", lease.token.as_str()),
    )];
    if let Some(id) = &lease.account {
        headers.push(("ChatGPT-Account-ID".into(), id.clone()));
    }
    if p == Provider::Antigravity {
        headers.push(("User-Agent".into(), "antigravity/cli/1.5.21".into()));
        headers.push(("Content-Type".into(), "application/json".into()));
    }
    Headers(headers)
}

enum Reading {
    Codex(provider::CodexUsageReading),
    Google(Catalog),
}

pub(super) fn poll(relay: &Arc<Relay>, inner: &mut Inner, key: &str) {
    let g = &inner.v2.hosted[key];
    let p = g.provider;
    if p == Provider::Claude {
        return;
    }
    let target = inner.hosted.target(p, true);
    let Some(lease) = inner
        .hosted
        .slots
        .get_mut(key)
        .and_then(|s| s.lease.as_mut())
    else {
        return;
    };
    if Instant::now() < lease.next_poll {
        return;
    }
    lease.next_poll = Instant::now() + Duration::from_secs(provider::CODEX_USAGE_INTERVAL);
    let headers = auth(lease, p);
    // The lease's token belongs to one account, so its catalog may be reused.
    let cached = lease.catalog.as_deref().cloned();
    let id = lease.id.clone();
    let key = key.to_owned();
    let donor = g.donor.clone();
    let relay = relay.clone();
    lease.poll = Some(
        tokio::spawn(async move {
            let sample = tokio::time::timeout(Duration::from_secs(20), async {
                if p == Provider::Codex {
                    upstream::codex_usage(&target, &headers.0, crate::now())
                        .await
                        .map(|mut r| {
                            r.read_at = crate::now();
                            Reading::Codex(r)
                        })
                } else {
                    upstream::antigravity::catalog(&target, &headers.0, None, crate::now(), cached)
                        .await
                        .map(|mut c| {
                            c.reading.read_at = crate::now();
                            Reading::Google(c)
                        })
                }
            })
            .await
            .unwrap_or(Err(502));
            drop(headers);
            let inner = &mut *relay.lock();
            let Some(l) = inner
                .hosted
                .slots
                .get_mut(&key)
                .and_then(|s| s.lease.as_mut())
                .filter(|l| l.id == id && l.valid())
            else {
                return;
            };
            let Some(d) = inner.pool.donor_mut(&donor) else {
                return;
            };
            match sample {
                Ok(Reading::Codex(r)) => {
                    // Always mark the hosted lease fresh when the gateway's own poll succeeds,
                    // even if the donor's own clock was slightly ahead on an earlier WS report.
                    if d.note_codex_usage(r) {
                        d.quota.insert(p, r.quota);
                    }
                    let read_at = d
                        .codex_usage
                        .map_or(r.read_at, |existing| existing.read_at.max(r.read_at));
                    l.fresh = read_at + provider::CODEX_USAGE_FRESH_SECONDS;
                }
                Ok(Reading::Google(c)) => {
                    let share = AntigravityShareReading {
                        read_at: c.reading.read_at,
                        gemini: c.reading.quota.gemini(),
                    };
                    let _ = d.note_antigravity_usage(&share, crate::now());
                    if let Some(q) = share.gemini {
                        l.fresh = share.read_at + provider::antigravity::FRESH_SECONDS;
                        d.quota.insert(p, q);
                        l.catalog = Some(Arc::new(c));
                    } else {
                        l.fresh = 0.;
                    }
                }
                Err(401) => invalidate(inner, &key, true),
                Err(429) => {
                    inner.pool.bench(&donor, p, &Meta::new(), crate::now());
                }
                _ => {
                    // Transient upstream poll failure: retry soon rather than waiting 5 minutes.
                    l.next_poll = Instant::now() + Duration::from_secs(15);
                    return;
                }
            }
            apply(inner, &key);
            changed(&relay, inner, true);
        })
        .abort_handle(),
    );
}

pub(super) fn dispatch(relay: &Arc<Relay>, inner: &mut Inner) {
    let donors: Vec<_> = inner
        .pool
        .donors
        .iter()
        .filter(|d| !d.hosted.is_empty())
        .map(|d| d.id.clone())
        .collect();
    for donor in donors {
        while inner
            .pool
            .donor(&donor)
            .is_some_and(|d| d.active_jobs < d.slots)
        {
            let t = crate::now();
            let Some(job) = inner.pool.next_transport(&donor, t, true) else {
                break;
            };
            let Some(j) = inner.pool.job(&job) else { break };
            let (provider, path) = (j.provider, j.path.clone());
            let Some((grant, _)) = inner
                .v2
                .hosted
                .iter()
                .find(|(_, g)| !g.revoked && g.donor == donor && g.provider == provider)
            else {
                break;
            };
            let Some(lease) = inner.hosted.slots.get(grant).and_then(|s| s.lease.as_ref()) else {
                break;
            };
            let Some(live) = inner.live.get_mut(&job) else {
                break;
            };
            let id = protocol::token_hex(16);
            let call = Call {
                relay: relay.clone(),
                job: job.clone(),
                donor: donor.clone(),
                provider,
                path,
                grant: grant.clone(),
                lease: lease.id.clone(),
                id: id.clone(),
                body: live.body.clone(),
                headers: live.headers.clone(),
                wire: live.wire.clone(),
                credit: Arc::new(Semaphore::new(protocol::WINDOW as usize)),
            };
            inner.pool.claim(&donor, &job, t);
            live.direct = Some(Attempt {
                grant: grant.clone(),
                id,
                task: tokio::spawn(call.run()).abort_handle(),
            });
            relay.mark_dirty();
        }
    }
}
struct Call {
    relay: Arc<Relay>,
    job: String,
    donor: String,
    provider: Provider,
    path: String,
    grant: String,
    lease: String,
    id: String,
    body: Bytes,
    headers: Vec<(String, String)>,
    wire: UnboundedSender<Piece>,
    credit: Arc<Semaphore>,
}
impl Call {
    fn current(&self, inner: &Inner) -> bool {
        inner
            .live
            .get(&self.job)
            .and_then(|l| l.direct.as_ref())
            .is_some_and(|a| a.id == self.id)
    }

    fn prepare(&self) -> Option<(Target, Headers, Option<Arc<Catalog>>)> {
        let inner = self.relay.lock();
        let d = inner.pool.donor(&self.donor)?;
        let p = self.provider;
        let l = inner.hosted.slots.get(&self.grant)?.lease.as_ref()?;
        if l.id != self.lease
            || !l.valid()
            || !self.current(&inner)
            || d.paused
            || d.provider_state(&inner.pool.cfg, p, crate::now(), true) != policy::ProviderState::Ok
        {
            return None;
        }
        let login = auth(l, p);
        let headers = if p == Provider::Antigravity {
            login
        } else {
            Headers(donor_side::provider_headers(p, &self.headers, &login.0))
        };
        Some((inner.hosted.target(p, false), headers, l.catalog.clone()))
    }

    fn start(&self, status: u16, meta: Meta) -> bool {
        let inner = &mut *self.relay.lock();
        if !self.current(inner) {
            return false;
        }
        if status == 401
            && inner
                .hosted
                .slots
                .get(&self.grant)
                .and_then(|s| s.lease.as_ref())
                .is_some_and(|l| l.id == self.lease)
        {
            invalidate(inner, &self.grant, true);
            changed(&self.relay, inner, false);
            return false;
        }
        if !inner.pool.start(&self.donor, &self.job, status, meta) {
            return false;
        }
        inner.live[&self.job].started.notify_one();
        true
    }
    async fn data(&self, b: Bytes) -> Result<(), ()> {
        let mut offset = 0;
        while offset < b.len() {
            let end = (offset + protocol::frame::MAX_FRAME).min(b.len());
            let n = protocol::frame::cost(end - offset);
            let permit = self
                .credit
                .clone()
                .acquire_many_owned(n as u32)
                .await
                .map_err(|_| ())?;
            self.wire
                .send(Piece::Direct(b.slice(offset..end), permit))
                .map_err(|_| ())?;
            offset = end;
        }
        Ok(())
    }
    async fn run(self) {
        let Ok((mut resp, unary)) = self.request().await else {
            self.start(
                502,
                Meta::from([("relay-reason".into(), "unreachable".into())]),
            );
            return;
        };
        let mut meta = provider::meta_from_headers(
            self.provider,
            resp.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())),
        );
        // No arbitrary upstream header values or error text enter the relay.
        meta.retain(|k, v| {
            (k == "retry-after"
                || provider::quota_headers(self.provider)
                    .iter()
                    .any(|(_, h, _)| k == h))
                && v.parse::<f64>().is_ok_and(f64::is_finite)
        });
        let sse = resp
            .header("content-type")
            .is_some_and(|s| s.starts_with("text/event-stream"));
        meta.insert(
            "content-type".into(),
            if resp.status == 200 && sse {
                "text/event-stream"
            } else {
                "application/json"
            }
            .into(),
        );
        let mut status = resp.status;
        if status == 429 {
            meta.insert("relay-reason".into(), "upstream_limit".into());
            // Only a bounded delay survives: a valid header first, then Codex's body hint.
            let delay = match policy::relay::retry_after_seconds(&meta) {
                Some(delay) => Some(delay),
                None if self.provider == Provider::Codex => {
                    let raw = resp.read_limited(64 * 1024).await.unwrap_or_default();
                    upstream::codex_reset_delay(&raw, crate::now())
                }
                None => None,
            };
            match delay {
                Some(delay) => meta.insert("retry-after".into(), delay.to_string()),
                None => meta.remove("retry-after"),
            };
        } else if policy::routing::provider_failure(status, &meta) {
            // An outage says nothing about this login, even if it carries stale quota headers.
            meta.insert("relay-reason".into(), "upstream_error".into());
        }
        // A unary answer is read whole first, so a provider error inside an HTTP 200 is
        // answered as an outage instead of a success.
        let mut unary_body = None;
        if status == 200 && unary {
            let Ok(body) = self.unary(&mut resp).await else {
                self.start(
                    502,
                    Meta::from([("relay-reason".into(), "upstream_error".into())]),
                );
                let _ = self.wire.send(Piece::Abort);
                return;
            };
            let mut scanner = provider::UsageScanner::new(self.provider);
            scanner.parse_json(&body);
            if scanner.failed() {
                status = 502;
                meta.insert("relay-reason".into(), "upstream_error".into());
            } else {
                unary_body = Some(body);
            }
        }
        if !self.start(status, meta) {
            return;
        }
        let complete = if let Some(body) = unary_body {
            self.data(body).await.is_ok()
        } else if status != 200 {
            self.data(Bytes::from_static(
                br#"{"error":{"type":"api_error","message":"Provider refused the request"}}"#,
            ))
            .await
            .is_ok()
        } else {
            self.stream(&mut resp).await.is_ok()
        };
        let _ = self
            .wire
            .send(if complete { Piece::End } else { Piece::Abort });
    }
    async fn request(&self) -> Result<(net::Response, bool), ()> {
        let p = self.provider;
        donor_side::check_job(p, &self.path, false, false).map_err(|_| ())?;
        donor_side::check_body(p, &self.body).map_err(|_| ())?;
        let (target, headers, catalog) = self.prepare().ok_or(())?;
        let (path, body) = if p == Provider::Antigravity {
            catalog
                .ok_or(())?
                .request(
                    &self.path,
                    &self.body,
                    self.headers.header("x-relay-max-effort"),
                )
                .map_err(|_| ())?
        } else {
            (self.path.as_str(), self.body.clone())
        };
        let resp = net::request(&target, "POST", path, &headers.0, body)
            .await
            .map_err(|_| ())?;
        Ok((resp, path == "/v1internal:generateContent"))
    }
    async fn unary(&self, resp: &mut net::Response) -> Result<Bytes, ()> {
        let limit = provider::UsageScanner::LIMIT;
        let body = resp.read_limited(limit + 1).await.map_err(|_| ())?;
        if body.len() > limit {
            return Err(());
        }
        Ok(upstream::antigravity::unwrap(&body).map_err(|_| ())?.into())
    }
    async fn stream(&self, resp: &mut net::Response) -> Result<(), ()> {
        let mut decoder = upstream::antigravity::Stream::default();
        while let Some(chunk) = resp.chunk().await.map_err(|_| ())? {
            if self.provider == Provider::Antigravity {
                for event in decoder.feed(&chunk).map_err(|_| ())? {
                    self.data(event).await?;
                }
            } else {
                self.data(chunk).await?;
            }
        }
        if let Some(event) = decoder.finish().map_err(|_| ())? {
            self.data(event).await?;
        }
        Ok(())
    }
}
