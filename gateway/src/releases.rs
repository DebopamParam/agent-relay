//! App downloads and updates (M5): the builds `app/release.sh` writes into the releases
//! folder (`<RELAY_DATA>/releases`, or `RELAY_RELEASES`), served as they are.
//!
//! The folder holds the installers, their updater signatures, and `latest.json`:
//!
//! ```json
//! {"version": "0.2.0", "notes": "…", "pub_date": "2026-11-23T10:00:00Z",
//!  "platforms": {"linux-aarch64-appimage": {"url": "agent-relay_0.2.0_aarch64.AppImage",
//!                                           "signature": "<base64 minisign signature>"}},
//!  "downloads": [{"os": "linux", "arch": "aarch64", "kind": "deb",
//!                 "file": "agent-relay_0.2.0_arm64.deb", "size": 10403840, "sha256": "…"}]}
//! ```
//!
//! The gateway signs nothing and holds no key: the signatures come from the build machine,
//! and the app checks them against the public key built into it. A gateway that serves a
//! wrong file or manifest can stop updates, never install one (S5 in docs/SECURITY.md).

use crate::http::{json_ok, not_found, send_json};
use crate::relay::Relay;
use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::Response;
use protocol::Version;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// The releases folder.
pub fn dir(relay: &Relay) -> PathBuf {
    std::env::var_os("RELAY_RELEASES")
        .map(PathBuf::from)
        .unwrap_or_else(|| relay.state_path.with_file_name("releases"))
}

/// A file name the folder may serve: no path, nothing hidden, printable.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('.')
        && !name.contains(['/', '\\'])
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-+ ".contains(c))
}

/// One platform entry of the updater manifest.
#[derive(Clone, Debug, PartialEq)]
pub struct Platform {
    pub key: String,
    pub file: String,
    pub signature: String,
}

/// One installer a person can download.
#[derive(Clone, Debug, PartialEq)]
pub struct Download {
    pub os: String,
    pub arch: String,
    pub kind: String,
    pub file: String,
    pub size: u64,
    pub sha256: String,
}

/// `latest.json`, checked.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: Version,
    pub notes: String,
    pub pub_date: Option<String>,
    pub platforms: Vec<Platform>,
    pub downloads: Vec<Download>,
}

fn text(v: Option<&Value>, max: usize) -> String {
    v.and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(max)
        .collect()
}

impl Release {
    /// Reads `latest.json` in `dir`. None when there is none or it does not check: a version,
    /// plain file names that exist in the folder, and a signature for every platform.
    pub fn load(dir: &Path) -> Option<Release> {
        let raw = std::fs::read(dir.join("latest.json")).ok()?;
        let data: Value = serde_json::from_slice(&raw).ok()?;
        let version = Version::parse(data.get("version")?.as_str()?.trim_start_matches('v'))?;
        let exists = |f: &str| plain_name(f) && dir.join(f).is_file();
        let mut platforms = Vec::new();
        for (key, p) in data
            .get("platforms")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            let file = text(p.get("url"), 200);
            let signature = text(p.get("signature"), 4096);
            let key_ok = !key.is_empty()
                && key.len() <= 64
                && key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            if key_ok && exists(&file) && !signature.trim().is_empty() {
                platforms.push(Platform {
                    key: key.clone(),
                    file,
                    signature: signature.trim().to_string(),
                });
            }
        }
        let mut downloads = Vec::new();
        for d in data
            .get("downloads")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let file = text(d.get("file"), 200);
            if !exists(&file) {
                continue;
            }
            downloads.push(Download {
                os: text(d.get("os"), 16),
                arch: text(d.get("arch"), 16),
                kind: text(d.get("kind"), 16),
                size: d.get("size").and_then(Value::as_u64).unwrap_or(0),
                sha256: text(d.get("sha256"), 64),
                file,
            });
        }
        Some(Release {
            version,
            notes: text(data.get("notes"), 2000),
            pub_date: data
                .get("pub_date")
                .and_then(Value::as_str)
                .map(|s| text(Some(&json!(s)), 40)),
            platforms,
            downloads,
        })
    }

    fn url(public_url: &str, file: &str) -> String {
        let mut enc = String::new();
        for b in file.bytes() {
            if b.is_ascii_alphanumeric() || b"._-".contains(&b) {
                enc.push(b as char);
            } else {
                enc.push_str(&format!("%{b:02X}"));
            }
        }
        format!("{public_url}/get/app/{enc}")
    }

    /// Whether the folder serves `file`.
    pub fn lists(&self, file: &str) -> bool {
        self.platforms.iter().any(|p| p.file == file)
            || self.downloads.iter().any(|d| d.file == file)
    }

    /// `/get/app/latest.json`: Tauri's static manifest with absolute addresses, plus the
    /// download list for the invite page.
    pub fn manifest(&self, public_url: &str) -> Value {
        let platforms: Map<String, Value> = self
            .platforms
            .iter()
            .map(|p| {
                (
                    p.key.clone(),
                    json!({"url": Release::url(public_url, &p.file), "signature": p.signature}),
                )
            })
            .collect();
        let downloads: Vec<Value> = self
            .downloads
            .iter()
            .map(|d| {
                json!({"os": d.os, "arch": d.arch, "kind": d.kind, "file": d.file, "size": d.size,
                       "sha256": d.sha256, "url": Release::url(public_url, &d.file)})
            })
            .collect();
        json!({"version": self.version.to_string(), "notes": self.notes, "pub_date": self.pub_date,
               "platforms": platforms, "downloads": downloads})
    }

    /// The updater's answer for one app: the entry for `{target}-{arch}-{bundle}`, else
    /// `{target}-{arch}`, when this release is newer than `current`. None: no update (204).
    pub fn update_for(
        &self,
        public_url: &str,
        target: &str,
        arch: &str,
        bundle: Option<&str>,
        current: &Version,
    ) -> Option<Value> {
        if &self.version <= current {
            return None;
        }
        let mut keys = Vec::new();
        if let Some(b) = bundle.filter(|b| !b.is_empty() && *b != "unknown") {
            keys.push(format!("{target}-{arch}-{b}"));
        }
        keys.push(format!("{target}-{arch}"));
        let p = keys
            .iter()
            .find_map(|k| self.platforms.iter().find(|p| &p.key == k))?;
        Some(json!({
            "version": self.version.to_string(), "notes": self.notes, "pub_date": self.pub_date,
            "url": Release::url(public_url, &p.file), "signature": p.signature,
        }))
    }

    /// `v2.release` of `/api/state`.
    pub fn summary(&self) -> Value {
        let platforms: Vec<&str> = self.platforms.iter().map(|p| p.key.as_str()).collect();
        let downloads: Vec<Value> = self
            .downloads
            .iter()
            .map(|d| json!({"os": d.os, "arch": d.arch, "kind": d.kind, "file": d.file, "size": d.size}))
            .collect();
        json!({"version": self.version.to_string(), "pub_date": self.pub_date,
               "platforms": platforms, "downloads": downloads})
    }
}

/// `GET /get/app/...` and `GET /v2/update/...`; None when the path is neither.
pub async fn get(relay: &Relay, path: &str, query: &str) -> Option<Response> {
    if let Some(rest) = path.strip_prefix("/v2/update/") {
        return Some(update(relay, rest, query));
    }
    let name = path.strip_prefix("/get/app/")?;
    let dir = dir(relay);
    let release = Release::load(&dir);
    if name == "latest.json" {
        return Some(match release {
            Some(r) => json_ok(200, r.manifest(&relay.public_url)),
            None => not_found(),
        });
    }
    let name = percent_decode(name)?;
    match release {
        Some(r) if plain_name(&name) && r.lists(&name) => {
            Some(send_download(&dir.join(&name)).await)
        }
        _ => Some(not_found()),
    }
}

/// `GET /v2/update/{target}/{arch}/{current_version}?bundle={bundle_type}`.
fn update(relay: &Relay, rest: &str, query: &str) -> Response {
    let parts: Vec<&str> = rest.split('/').collect();
    let [target, arch, current] = parts[..] else {
        return not_found();
    };
    let short = |s: &str| {
        !s.is_empty() && s.len() <= 32 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let current = percent_decode(current).unwrap_or_default();
    let Some(current) = Version::parse(current.trim_start_matches('v')) else {
        return not_found();
    };
    if !short(target) || !short(arch) {
        return not_found();
    }
    let bundle = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("bundle="))
        .filter(|b| short(b));
    let answer = Release::load(&dir(relay))
        .and_then(|r| r.update_for(&relay.public_url, target, arch, bundle, &current));
    match answer {
        Some(v) => json_ok(200, v),
        None => send_json(204, None, &[]),
    }
}

fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// An installer, streamed from disk (an AppImage is about 90 MB).
async fn send_download(path: &Path) -> Response {
    let Ok(file) = tokio::fs::File::open(path).await else {
        return not_found();
    };
    let len = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let kind = if name.ends_with(".deb") {
        "application/vnd.debian.binary-package"
    } else {
        "application/octet-stream"
    };
    let stream = futures_util::stream::unfold(file, |mut file| async move {
        use tokio::io::AsyncReadExt as _;
        let mut buf = vec![0u8; 256 * 1024];
        match file.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(bytes::Bytes::from(buf)), file))
            }
            Err(e) => Some((Err(e), file)),
        }
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, kind)
        .header(header::CONTENT_LENGTH, len)
        .header(header::CACHE_CONTROL, "no-cache")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", name.replace('"', "")),
        )
        .header("x-content-type-options", "nosniff")
        .body(Body::from_stream(stream))
        .expect("valid response")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("agent-relay_0.2.0_aarch64.AppImage"),
            b"\x7fELF new",
        )
        .unwrap();
        std::fs::write(dir.path().join("agent-relay_0.2.0_arm64.deb"), b"!<arch>").unwrap();
        std::fs::write(
            dir.path().join("latest.json"),
            json!({
                "version": "0.2.0", "notes": "Fixes", "pub_date": "2026-11-23T10:00:00Z",
                "platforms": {
                    "linux-aarch64-appimage": {"url": "agent-relay_0.2.0_aarch64.AppImage", "signature": "c2ln"},
                    "linux-aarch64-deb": {"url": "agent-relay_0.2.0_arm64.deb", "signature": "ZGVi"},
                    "linux-aarch64": {"url": "agent-relay_0.2.0_aarch64.AppImage", "signature": "c2ln"},
                    "linux-x86_64": {"url": "missing.AppImage", "signature": "eA=="},
                    "linux-aarch64-rpm": {"url": "../state.json", "signature": "eA=="},
                    "darwin-aarch64": {"url": "agent-relay_0.2.0_arm64.deb", "signature": ""}
                },
                "downloads": [
                    {"os": "linux", "arch": "aarch64", "kind": "deb", "file": "agent-relay_0.2.0_arm64.deb", "size": 7},
                    {"os": "linux", "arch": "aarch64", "kind": "appimage", "file": "/etc/passwd"}
                ]
            })
            .to_string(),
        )
        .unwrap();
        dir
    }

    #[test]
    fn only_files_in_the_folder_with_signatures_are_offered() {
        let dir = folder();
        let r = Release::load(dir.path()).unwrap();
        let keys: Vec<&str> = r.platforms.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "linux-aarch64",
                "linux-aarch64-appimage",
                "linux-aarch64-deb"
            ]
        );
        assert_eq!(r.downloads.len(), 1);
        assert!(r.lists("agent-relay_0.2.0_arm64.deb"));
        assert!(!r.lists("latest.json"));
        assert!(!r.lists("/etc/passwd"));
    }

    #[test]
    fn the_updater_gets_its_bundle_or_nothing() {
        let dir = folder();
        let r = Release::load(dir.path()).unwrap();
        let url = "https://relay.example";
        let v010 = Version::parse("0.1.0").unwrap();
        let deb = r
            .update_for(url, "linux", "aarch64", Some("deb"), &v010)
            .unwrap();
        assert_eq!(
            deb["url"],
            "https://relay.example/get/app/agent-relay_0.2.0_arm64.deb"
        );
        assert_eq!(deb["signature"], "ZGVi");
        assert_eq!(deb["version"], "0.2.0");
        let other = r
            .update_for(url, "linux", "aarch64", Some("unknown"), &v010)
            .unwrap();
        assert_eq!(other["signature"], "c2ln");
        // Not newer, or no build for this computer: no update.
        let v020 = Version::parse("0.2.0").unwrap();
        assert!(r
            .update_for(url, "linux", "aarch64", Some("deb"), &v020)
            .is_none());
        assert!(r
            .update_for(url, "windows", "x86_64", None, &v010)
            .is_none());
        assert!(r.update_for(url, "linux", "x86_64", None, &v010).is_none());
    }

    /// What `app/release.sh --windows` writes: the NSIS installer is both the download and the
    /// updater's file, under `windows-x86_64-nsis` and `windows-x86_64`.
    #[test]
    fn windows_gets_its_installer() {
        let dir = tempfile::tempdir().unwrap();
        let exe = "agent-relay_0.2.0_x64-setup.exe";
        std::fs::write(dir.path().join(exe), b"MZ new").unwrap();
        std::fs::write(
            dir.path().join("latest.json"),
            json!({
                "version": "0.2.0", "notes": "", "pub_date": "2026-11-23T10:00:00Z",
                "platforms": {
                    "windows-x86_64-nsis": {"url": exe, "signature": "bnNpcw=="},
                    "windows-x86_64": {"url": exe, "signature": "bnNpcw=="}
                },
                "downloads": [{"os": "windows", "arch": "x86_64", "kind": "nsis", "file": exe, "size": 6}]
            })
            .to_string(),
        )
        .unwrap();
        let r = Release::load(dir.path()).unwrap();
        assert!(r.lists(exe));
        assert_eq!(r.downloads[0].kind, "nsis");
        let url = "https://relay.example";
        let v010 = Version::parse("0.1.0").unwrap();
        for bundle in [Some("nsis"), None, Some("msi")] {
            let up = r
                .update_for(url, "windows", "x86_64", bundle, &v010)
                .unwrap();
            assert_eq!(
                up["url"],
                format!("https://relay.example/get/app/{exe}"),
                "{bundle:?}"
            );
            assert_eq!(up["signature"], "bnNpcw==");
        }
        let v020 = Version::parse("0.2.0").unwrap();
        assert!(r
            .update_for(url, "windows", "x86_64", Some("nsis"), &v020)
            .is_none());
        assert!(r
            .update_for(url, "windows", "aarch64", Some("nsis"), &v010)
            .is_none());
    }

    #[test]
    fn names_with_spaces_become_addresses() {
        assert_eq!(
            Release::url("https://r.example", "Agent Relay_0.2.0.deb"),
            "https://r.example/get/app/Agent%20Relay_0.2.0.deb"
        );
        assert_eq!(
            percent_decode("Agent%20Relay").as_deref(),
            Some("Agent Relay")
        );
        assert!(!plain_name("../x"));
        assert!(!plain_name(".hidden"));
    }
}
