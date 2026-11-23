//! Updates end to end, below the window: a relay-gateway in this process serves a releases
//! folder as `app/release.sh` writes it, and Tauri's updater plugin, set up as the app sets it
//! up (`requireSignedVersion`), checks and installs from it through `agent_relay::update`.
//!
//! The signatures are minisign's, made here with throwaway keys, in the format the Tauri CLI
//! writes (`version:` in the trusted comment). The install target is a stand-in AppImage file.
//!
//! - version N updates to N+1 when it is signed with the app's key;
//! - an unsigned release is not offered, and a broken signature, another key, altered bytes
//!   and a signature made for another version are all refused, leaving the app as it was;
//! - the same version is no update.

use agent_relay::update;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::{json, Value};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::App;

const ADMIN: &str = "test-admin-token-0123456789";

/// A minisign key: the signing half stays in this test.
struct Key {
    sk: SigningKey,
    id: [u8; 8],
}

impl Key {
    fn new(seed: u8) -> Key {
        Key {
            sk: SigningKey::from_bytes(&[seed; 32]),
            id: [seed, 1, 2, 3, 4, 5, 6, 7],
        }
    }

    /// `plugins.updater.pubkey`: base64 of the minisign public key file.
    fn public(&self) -> String {
        let mut bin = b"Ed".to_vec();
        bin.extend_from_slice(&self.id);
        bin.extend_from_slice(self.sk.verifying_key().as_bytes());
        B64.encode(format!(
            "untrusted comment: minisign public key: test\n{}\n",
            B64.encode(bin)
        ))
    }

    /// The `.sig` contents the Tauri CLI writes, as `latest.json` carries it.
    fn sign(&self, data: &[u8], file: &str, version: &str) -> String {
        let sig = self.sk.sign(data).to_bytes();
        let trusted = format!("timestamp:1795411349\tfile:{file}\tversion:{version}");
        let global = self
            .sk
            .sign(&[sig.as_slice(), trusted.as_bytes()].concat())
            .to_bytes();
        let mut bin = b"Ed".to_vec();
        bin.extend_from_slice(&self.id);
        bin.extend_from_slice(&sig);
        B64.encode(format!(
            "untrusted comment: signature from tauri secret key\n{}\ntrusted comment: {trusted}\n{}\n",
            B64.encode(bin),
            B64.encode(global)
        ))
    }
}

/// An AppImage is an ELF file; the updater checks that much before replacing one.
fn appimage(text: &str) -> Vec<u8> {
    let mut b = b"\x7fELF\x02\x01\x01".to_vec();
    b.resize(64, 0);
    b.extend_from_slice(text.as_bytes());
    b
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("a free port")
}

/// A gateway on a free port, whose releases folder is `<data>/releases`.
async fn gateway(data: &Path) -> String {
    let port = free_port();
    let settings = relay_gateway::Settings {
        data_dir: data.to_path_buf(),
        admin_token: ADMIN.into(),
        port,
        bind: "127.0.0.1".into(),
        public_url: format!("http://127.0.0.1:{port}"),
        web: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../gateway/web"),
    };
    let relay = relay_gateway::open(&settings, policy::Config::default()).expect("gateway opens");
    let url = settings.public_url.clone();
    tokio::spawn(relay_gateway::serve(settings, relay));
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return url;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the gateway did not start");
}

/// The app as built with `key`'s public half, at version 0.1.0.
fn app(key: &Key) -> App<MockRuntime> {
    let mut ctx = mock_context(noop_assets());
    ctx.config_mut().plugins.0.insert(
        "updater".into(),
        json!({
            "pubkey": key.public(),
            "requireSignedVersion": true,
            // The test gateway is plain http on loopback; built apps keep https only.
            "dangerousInsecureTransportProtocol": true,
        }),
    );
    assert_eq!(ctx.package_info().version.to_string(), "0.1.0");
    mock_builder()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .build(ctx)
        .expect("the app builds")
}

/// Writes a release into the folder: the AppImage, and `latest.json` with `signature`.
fn release(dir: &Path, version: &str, bytes: &[u8], signature: &str) {
    let file = format!("agent-relay_{version}_{}.AppImage", std::env::consts::ARCH);
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(&file), bytes).unwrap();
    let arch = std::env::consts::ARCH;
    let manifest: Value = json!({
        "version": version, "notes": "Test release", "pub_date": "2026-11-23T10:00:00Z",
        "platforms": {
            format!("linux-{arch}-appimage"): {"url": file, "signature": signature},
            format!("linux-{arch}"): {"url": file, "signature": signature},
        },
        "downloads": [{"os": "linux", "arch": arch, "kind": "appimage", "file": file, "size": bytes.len()}],
    });
    std::fs::write(dir.join("latest.json"), manifest.to_string()).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signed_updates_install_and_everything_else_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let releases = tmp.path().join("data").join("releases");
    let gw = gateway(&tmp.path().join("data")).await;
    let ours = Key::new(7);
    let theirs = Key::new(9);
    let app = app(&ours);
    let handle = app.handle().clone();
    let installed = tmp.path().join("Agent Relay.AppImage");
    let old = appimage("version 0.1.0");
    std::fs::write(&installed, &old).unwrap();
    let exe = Some(installed.as_path());
    let install = || update::install(&handle, &gw, exe);

    // No release on the gateway: nothing to do.
    assert_eq!(install().await, Ok(None));

    let new = appimage("version 0.2.0");
    let file = "agent-relay_0.2.0.AppImage";

    // Unsigned: the gateway does not offer it at all.
    release(&releases, "0.2.0", &new, "");
    assert_eq!(
        update::check(&handle, &gw, exe).await.map(|u| u.is_some()),
        Ok(false)
    );

    // Signed, but wrongly: each is refused and the installed app is left as it was.
    let refusals = [
        ("a broken signature", B64.encode("not a signature")),
        ("another key", theirs.sign(&new, file, "0.2.0")),
        (
            "altered bytes",
            ours.sign(&appimage("something else"), file, "0.2.0"),
        ),
        (
            "a signature for another version",
            ours.sign(&new, file, "0.1.5"),
        ),
    ];
    for (what, signature) in refusals {
        release(&releases, "0.2.0", &new, &signature);
        let up = update::check(&handle, &gw, exe).await;
        assert!(
            matches!(&up, Ok(Some(u)) if u.version == "0.2.0"),
            "{what}: offered"
        );
        let got = install().await;
        let err = got.expect_err(what);
        assert!(err.contains("signature"), "{what}: {err}");
        assert_eq!(
            std::fs::read(&installed).unwrap(),
            old,
            "{what}: the app is unchanged"
        );
    }

    // The same version is no update.
    release(&releases, "0.1.0", &old, &ours.sign(&old, file, "0.1.0"));
    assert_eq!(install().await, Ok(None));

    // N+1, signed with the app's key: installed over the old file.
    release(&releases, "0.2.0", &new, &ours.sign(&new, file, "0.2.0"));
    assert_eq!(install().await, Ok(Some("0.2.0".into())));
    assert_eq!(std::fs::read(&installed).unwrap(), new);

    // The window's state follows: an update offered, then none once the app is on it.
    let updates = update::Updates::new(true).with_exe(installed.clone());
    let v = updates.refresh(&handle, &gw).await;
    assert_eq!(v["available"], "0.2.0");
    assert!(v["error"].is_null());
}
