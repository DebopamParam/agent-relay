//! Log uploads from devices (build plan M6). A device's full log leaves it only after its
//! person pressed "Send logs" in the app (`logs_offer`) or the admin pressed it on the
//! device's row (`POST /api/devices/<id>/logs`). Either way the gateway sends the app a
//! `logs_request` with a one-use token, good for 15 minutes, and the app posts its zip to
//! `POST /v2/logs` in chunks of at most 8 MiB (50 MiB in all), under Cloudflare's 100 MB body
//! limit. Uploads are kept in `$RELAY_DATA/logs` (mode 600) for the admin to download from
//! the dashboard, and deleted after 30 days.

use crate::http::{api_error, json_ok, read_body, send_json, Req};
use crate::relay::{Inner, Relay};
use axum::body::Body;
use axum::response::Response;
use protocol::messages::{MAX_LOG_CHUNK, MAX_LOG_UPLOAD};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Uploads are deleted after this many days.
pub const KEEP_DAYS: f64 = 30.0;
/// A token is good for this long after it was issued.
pub const TOKEN_SECONDS: f64 = 900.0;
/// A device may ask for a token this often.
pub const OFFER_SECONDS: f64 = 30.0;

/// One upload the admin can download.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Upload {
    pub id: String,
    pub device_id: String,
    pub device: String,
    pub person: String,
    /// "admin" or "person": who pressed Send logs.
    pub by: String,
    pub at: f64,
    pub bytes: u64,
}

/// A token issued and not used up yet.
struct Grant {
    upload_id: String,
    device_id: String,
    by: &'static str,
    expires: f64,
    received: u64,
    total: Option<u64>,
    /// A chunk is being written: a second one at the same time is refused.
    busy: bool,
}

/// What the gateway keeps about log uploads.
pub struct Uploads {
    pub dir: PathBuf,
    /// Finished uploads, newest first.
    pub list: Vec<Upload>,
    /// By the token's sha256.
    grants: HashMap<String, Grant>,
    /// When each device last got a token.
    offered: HashMap<String, f64>,
}

impl Uploads {
    /// Reads the finished uploads in `dir` (their `.json` files).
    pub fn load(dir: PathBuf) -> Uploads {
        let mut list: Vec<Upload> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| std::fs::read(e.path()).ok())
            .filter_map(|b| serde_json::from_slice::<Upload>(&b).ok())
            .filter(|u| valid_id(&u.id))
            .collect();
        list.sort_by(|a, b| b.at.total_cmp(&a.at));
        Uploads {
            dir,
            list,
            grants: HashMap::new(),
            offered: HashMap::new(),
        }
    }

    fn zip_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.zip"))
    }

    fn part_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.part"))
    }

    /// The uploads in `/api/state` (`v2.logs`).
    pub fn public(&self) -> Value {
        Value::Array(
            self.list
                .iter()
                .map(|u| {
                    json!({"id": u.id, "device_id": u.device_id, "device": u.device,
                           "person": u.person, "by": u.by, "at": u.at, "bytes": u.bytes,
                           "url": format!("/api/logs/{}", u.id)})
                })
                .collect(),
        )
    }

    /// Whether a token is out for the device (asked and not uploaded yet).
    pub fn pending(&self, device_id: &str, t: f64) -> bool {
        self.grants
            .values()
            .any(|g| g.device_id == device_id && g.expires > t)
    }

    /// A new token for one upload from `device_id`; any older token of the device lapses.
    /// Returns (upload id, token).
    pub fn grant(&mut self, device_id: &str, by: &'static str, t: f64) -> (String, String) {
        let old: Vec<String> = self
            .grants
            .iter()
            .filter(|(_, g)| g.device_id == device_id)
            .map(|(k, _)| k.clone())
            .collect();
        for k in old {
            if let Some(g) = self.grants.remove(&k) {
                let _ = std::fs::remove_file(self.part_path(&g.upload_id));
            }
        }
        let upload_id = format!("logs_{}", protocol::token_hex(6));
        let token = format!("lgt_{}", protocol::token_urlsafe(32));
        self.grants.insert(
            policy::request::digest(&token),
            Grant {
                upload_id: upload_id.clone(),
                device_id: device_id.to_string(),
                by,
                expires: t + TOKEN_SECONDS,
                received: 0,
                total: None,
                busy: false,
            },
        );
        (upload_id, token)
    }

    /// Whether the device may ask for a token now (`logs_offer`).
    pub fn may_offer(&self, device_id: &str, t: f64) -> bool {
        self.offered
            .get(device_id)
            .is_none_or(|at| t - at >= OFFER_SECONDS)
    }

    /// Drops expired tokens and uploads older than [`KEEP_DAYS`]. Returns whether the list
    /// changed.
    pub fn sweep(&mut self, t: f64) -> bool {
        let expired: Vec<String> = self
            .grants
            .iter()
            .filter(|(_, g)| g.expires <= t && !g.busy)
            .map(|(k, _)| k.clone())
            .collect();
        for k in expired {
            if let Some(g) = self.grants.remove(&k) {
                let _ = std::fs::remove_file(self.part_path(&g.upload_id));
            }
        }
        self.offered.retain(|_, at| t - *at < OFFER_SECONDS);
        let before = self.list.len();
        let cutoff = t - KEEP_DAYS * 86400.0;
        let (old, keep): (Vec<Upload>, Vec<Upload>) = std::mem::take(&mut self.list)
            .into_iter()
            .partition(|u| u.at < cutoff);
        self.list = keep;
        for u in &old {
            let _ = std::fs::remove_file(self.zip_path(&u.id));
            let _ = std::fs::remove_file(self.dir.join(format!("{}.json", u.id)));
            tracing::info!(event = "logs_expired", upload = u.id.as_str());
        }
        before != self.list.len()
    }

    /// Removes one upload (the admin deleted it). False when there is none.
    pub fn remove(&mut self, id: &str) -> bool {
        let Some(i) = self.list.iter().position(|u| u.id == id) else {
            return false;
        };
        self.list.remove(i);
        let _ = std::fs::remove_file(self.zip_path(id));
        let _ = std::fs::remove_file(self.dir.join(format!("{id}.json")));
        true
    }
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix("logs_")
        .is_some_and(|h| h.len() == 12 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The socket to send a `logs_request` on: the device's sharing socket, else its first.
fn conn_for(inner: &Inner, device_id: &str) -> Option<crate::ws::Outbox> {
    let mut conns: Vec<(&u64, &crate::ws::Conn)> = inner
        .conns
        .iter()
        .filter(|(_, c)| c.device_id == device_id)
        .collect();
    conns.sort_by_key(|(id, c)| (!c.share, **id));
    conns.first().map(|(_, c)| c.out.clone())
}

/// `logs_request` text for a new token.
fn request_text(inner: &mut Inner, device_id: &str, by: &'static str) -> (String, String) {
    let (upload_id, token) = inner.logs.grant(device_id, by, crate::now());
    let msg = protocol::Control::LogsRequest {
        upload_id: upload_id.clone(),
        token,
    };
    (upload_id, msg.encode())
}

/// `POST /api/devices/<id>/logs`: the admin asks a device for its log.
pub async fn ask(relay: Arc<Relay>, device_id: &str) -> Response {
    let sent = {
        let mut inner = relay.lock();
        if inner.v2.device(device_id).is_none() {
            return api_error(404, "Not found", "relay_error");
        }
        let Some(out) = conn_for(&inner, device_id) else {
            return api_error(
                409,
                "This computer is offline. Ask again once the app is running.",
                "relay_error",
            );
        };
        let (upload_id, text) = request_text(&mut inner, device_id, "admin");
        out.try_send(crate::ws::Out::Text(text))
            .is_ok()
            .then_some(upload_id)
    };
    match sent {
        Some(upload_id) => {
            tracing::info!(
                event = "logs_requested",
                device = device_id,
                upload = upload_id.as_str(),
                by = "admin"
            );
            relay.mark_dirty();
            json_ok(202, json!({"upload_id": upload_id}))
        }
        None => api_error(
            503,
            "The computer's connection is busy. Try again.",
            "relay_error",
        ),
    }
}

/// `logs_offer` on a device's socket: the person pressed Send logs. The answer is a
/// `logs_request` on the same socket, or nothing when asked again within 30 s.
pub fn offer(relay: &Relay, device_id: &str, out: &crate::ws::Outbox) {
    let t = crate::now();
    let text = {
        let mut inner = relay.lock();
        if !inner.logs.may_offer(device_id, t) {
            None
        } else {
            inner.logs.offered.insert(device_id.to_string(), t);
            Some(request_text(&mut inner, device_id, "person"))
        }
    };
    match text {
        Some((upload_id, text)) => {
            tracing::info!(
                event = "logs_requested",
                device = device_id,
                upload = upload_id.as_str(),
                by = "person"
            );
            let _ = out.try_send(crate::ws::Out::Text(text));
            relay.mark_dirty();
        }
        None => tracing::info!(event = "logs_offer_ignored", device = device_id),
    }
}

fn header_u64(req: &Req, name: &str) -> Option<u64> {
    req.header(name).trim().parse().ok()
}

/// `POST /v2/logs`: one chunk of an upload. `Authorization: Bearer lgt_…`, `X-Relay-Offset`
/// (bytes already sent), `X-Relay-Total` (the whole zip), the chunk as the body.
pub async fn upload(relay: Arc<Relay>, mut req: Req) -> Response {
    let token = req.header("authorization");
    let Some(token) = token
        .strip_prefix("Bearer ")
        .filter(|t| t.starts_with("lgt_"))
    else {
        return api_error(401, "Upload token required", "relay_error");
    };
    let sha = policy::request::digest(token);
    let (Some(offset), Some(total)) = (
        header_u64(&req, "x-relay-offset"),
        header_u64(&req, "x-relay-total"),
    ) else {
        return api_error(
            400,
            "X-Relay-Offset and X-Relay-Total required",
            "relay_error",
        );
    };
    if total == 0 || total > MAX_LOG_UPLOAD {
        return api_error(413, "Logs too large", "relay_error");
    }
    let t = crate::now();
    let (upload_id, part) = {
        let mut inner = relay.lock();
        let dir = inner.logs.dir.clone();
        let Some(g) = inner.logs.grants.get_mut(&sha).filter(|g| g.expires > t) else {
            return api_error(401, "Upload token unknown or expired", "relay_error");
        };
        if g.busy {
            return api_error(
                409,
                "Another chunk of this upload is in progress",
                "relay_error",
            );
        }
        if g.total.is_some_and(|x| x != total) || offset != g.received {
            return json_ok(409, json!({"error": "offset", "received": g.received}));
        }
        g.busy = true;
        g.total = Some(total);
        (
            g.upload_id.clone(),
            dir.join(format!("{}.part", g.upload_id)),
        )
    };
    let limit = MAX_LOG_CHUNK.min(total - offset) as usize;
    let body = read_body(&mut req, limit).await;
    let written = match &body {
        Some(b) if !b.is_empty() => append(&part, offset, b).await.map(|_| b.len() as u64),
        _ => Err(std::io::Error::other("bad chunk")),
    };
    let mut inner = relay.lock();
    let Some(g) = inner.logs.grants.get_mut(&sha) else {
        return api_error(401, "Upload token unknown or expired", "relay_error");
    };
    g.busy = false;
    let Ok(n) = written else {
        let code = if body.is_none() { 413 } else { 400 };
        return api_error(code, "Chunk too large or unreadable", "relay_error");
    };
    g.received += n;
    let received = g.received;
    if received < total {
        return json_ok(200, json!({"received": received, "done": false}));
    }
    let g = inner.logs.grants.remove(&sha).expect("found above");
    let zip = inner.logs.zip_path(&upload_id);
    let device = inner.v2.device(&g.device_id).cloned();
    let ok_zip = std::fs::read(&part)
        .map(|b| b.starts_with(b"PK\x03\x04"))
        .unwrap_or(false);
    if !ok_zip || std::fs::rename(&part, &zip).is_err() {
        let _ = std::fs::remove_file(&part);
        return api_error(400, "Logs must be a zip file", "relay_error");
    }
    let up = Upload {
        id: upload_id.clone(),
        device_id: g.device_id.clone(),
        device: device.as_ref().map(|d| d.name.clone()).unwrap_or_default(),
        person: device
            .as_ref()
            .map(|d| d.person.clone())
            .unwrap_or_default(),
        by: g.by.into(),
        at: provider::py_round(t, 3),
        bytes: total,
    };
    let meta = serde_json::to_vec(&up).unwrap_or_default();
    let _ = crate::store::write(&inner.logs.dir.join(format!("{upload_id}.json")), &meta);
    inner.logs.list.insert(0, up);
    drop(inner);
    tracing::info!(
        event = "logs_uploaded",
        upload = upload_id.as_str(),
        device = g.device_id.as_str(),
        bytes = total
    );
    relay.mark_dirty();
    json_ok(
        200,
        json!({"received": received, "done": true, "upload_id": upload_id}),
    )
}

/// Writes a chunk at `offset` of the partial file (created mode 600 at offset 0, in a
/// folder of mode 700).
async fn append(path: &Path, offset: u64, data: &[u8]) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt as _;
    if let Some(dir) = path.parent() {
        let mut b = tokio::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        b.mode(0o700);
        b.create(dir).await?;
    }
    let mut opts = tokio::fs::OpenOptions::new();
    #[cfg(unix)]
    opts.mode(0o600);
    if offset == 0 {
        opts.create(true).truncate(true).write(true);
    } else {
        opts.append(true);
    }
    let mut f = opts.open(path).await?;
    if f.metadata().await?.len() != offset {
        return Err(std::io::Error::other("offset"));
    }
    f.write_all(data).await?;
    f.flush().await
}

/// `GET /api/logs/<id>`: the zip, for the admin.
pub fn download(relay: &Relay, id: &str) -> Response {
    let (path, name) = {
        let inner = relay.lock();
        let Some(u) = inner.logs.list.iter().find(|u| u.id == id) else {
            return api_error(404, "Not found", "relay_error");
        };
        let device: String = u
            .device
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .take(40)
            .collect();
        (
            inner.logs.zip_path(id),
            format!("agent-relay-logs-{device}-{id}.zip"),
        )
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return api_error(404, "Not found", "relay_error");
    };
    Response::builder()
        .status(200)
        .header("content-type", "application/zip")
        .header("content-length", bytes.len())
        .header(
            "content-disposition",
            format!("attachment; filename=\"{name}\""),
        )
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff")
        .body(Body::from(bytes))
        .expect("valid response")
}

/// `DELETE /api/logs/<id>`.
pub fn delete(relay: &Relay, id: &str) -> Response {
    let gone = relay.lock().logs.remove(id);
    if !gone {
        return api_error(404, "Not found", "relay_error");
    }
    tracing::info!(event = "logs_deleted", upload = id);
    relay.mark_dirty();
    send_json(204, None, &[])
}

/// Sweeps expired tokens and old uploads every hour.
pub async fn sweeper(relay: Arc<Relay>) {
    loop {
        let changed = relay.lock().logs.sweep(crate::now());
        if changed {
            relay.mark_dirty();
        }
        tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_lapse_and_old_uploads_go() {
        let dir = std::env::temp_dir().join(format!("relay-logs-{}", protocol::token_hex(4)));
        std::fs::create_dir_all(&dir).unwrap();
        let mut u = Uploads::load(dir.clone());
        let (id, token) = u.grant("dev_1", "admin", 1000.0);
        assert!(valid_id(&id) && token.starts_with("lgt_"));
        assert!(u.pending("dev_1", 1000.0));
        assert!(
            u.may_offer("dev_1", 1010.0),
            "the admin's ask does not count"
        );
        u.offered.insert("dev_1".into(), 1000.0);
        assert!(!u.may_offer("dev_1", 1010.0));
        assert!(u.may_offer("dev_1", 1031.0));
        // A second token replaces the first.
        let (_, token2) = u.grant("dev_1", "person", 1001.0);
        assert!(!u.grants.contains_key(&policy::request::digest(&token)));
        assert!(u.grants.contains_key(&policy::request::digest(&token2)));
        u.sweep(1001.0 + TOKEN_SECONDS + 1.0);
        assert!(!u.pending("dev_1", 1001.0));
        let old = Upload {
            id: "logs_0123456789ab".into(),
            device_id: "dev_1".into(),
            device: "Desk".into(),
            person: "Ada".into(),
            by: "admin".into(),
            at: 0.0,
            bytes: 4,
        };
        std::fs::write(dir.join("logs_0123456789ab.zip"), b"PK\x03\x04").unwrap();
        std::fs::write(
            dir.join("logs_0123456789ab.json"),
            serde_json::to_vec(&old).unwrap(),
        )
        .unwrap();
        let mut u = Uploads::load(dir.clone());
        assert_eq!(u.list.len(), 1);
        assert!(u.sweep(KEEP_DAYS * 86400.0 + 1.0));
        assert!(u.list.is_empty());
        assert!(!dir.join("logs_0123456789ab.zip").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
