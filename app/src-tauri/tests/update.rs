//! Updates end to end, below the window: a relay-gateway in this process serves a releases
//! folder as `app/release.sh` writes it, and Tauri's updater plugin, set up as the app sets it
//! up (`requireSignedVersion`), checks and installs from it through `agent_relay::update`.
//!
//! The signatures are minisign's, made here with throwaway keys, in the format the Tauri CLI
//! writes (`version:` in the trusted comment). The install target is a stand-in AppImage file
//! on Linux, and on macOS a stand-in `Agent Relay.app` that a `.app.tar.gz` replaces. On
//! Windows the update is an NSIS installer that the plugin runs before it exits the process,
//! so there the test stops after the download and its signature check, and writes the file
//! in the installer's place.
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

/// The installed app this test updates, and the file the updater is pointed at: an AppImage
/// file on Linux; on macOS the app bundle and its executable inside.
#[cfg(not(target_os = "macos"))]
fn install_app(dir: &Path, text: &str) -> (PathBuf, PathBuf) {
    let installed = dir.join("Agent Relay.AppImage");
    std::fs::write(&installed, payload(dir, text)).unwrap();
    (installed.clone(), installed)
}

#[cfg(target_os = "macos")]
fn install_app(dir: &Path, text: &str) -> (PathBuf, PathBuf) {
    let installed = dir.join("Applications").join("Agent Relay.app");
    stage_bundle(&installed, text);
    let exe = installed.join("Contents/MacOS/agent-relay");
    (installed, exe)
}

#[cfg(target_os = "macos")]
fn stage_bundle(app: &Path, text: &str) {
    let _ = std::fs::remove_dir_all(app);
    std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
    std::fs::write(app.join("Contents/MacOS/agent-relay"), appimage(text)).unwrap();
    std::fs::write(
        app.join("Contents/Info.plist"),
        format!("<plist>{text}</plist>"),
    )
    .unwrap();
}

/// What the installed app holds now, to compare.
fn installed_text(installed: &Path) -> Vec<u8> {
    if installed.is_dir() {
        std::fs::read(installed.join("Contents/MacOS/agent-relay")).unwrap()
    } else {
        std::fs::read(installed).unwrap()
    }
}

/// The bytes of an update: an AppImage, or on macOS `Agent Relay.app` as a `.tar.gz` (as
/// app/build-macos.sh makes it, with Apple's tar).
#[cfg(not(target_os = "macos"))]
fn payload(_dir: &Path, text: &str) -> Vec<u8> {
    appimage(text)
}

#[cfg(target_os = "macos")]
fn payload(dir: &Path, text: &str) -> Vec<u8> {
    let stage = dir.join(format!("stage-{}", text.replace(' ', "-")));
    stage_bundle(&stage.join("Agent Relay.app"), text);
    let out = dir.join(format!("{}.tar.gz", text.replace(' ', "-")));
    let ok = std::process::Command::new("/usr/bin/tar")
        .env("COPYFILE_DISABLE", "1")
        .arg("-C")
        .arg(&stage)
        .arg("-czf")
        .arg(&out)
        .arg("Agent Relay.app")
        .status()
        .unwrap();
    assert!(ok.success());
    std::fs::read(out).unwrap()
}

/// Checks, downloads and installs as `update::install` does. On Windows the install step
/// would run the installer and exit this process: the downloaded (and so verified) bytes are
/// written over the stand-in instead.
async fn apply(
    app: &tauri::AppHandle<MockRuntime>,
    gw: &str,
    exe: Option<&Path>,
) -> Result<Option<String>, String> {
    if !cfg!(windows) {
        return update::install(app, gw, exe).await;
    }
    let Some(u) = update::check(app, gw, exe).await? else {
        return Ok(None);
    };
    let bytes = u
        .download(|_, _| {}, || {})
        .await
        .map_err(update::explain)?;
    std::fs::write(exe.unwrap(), bytes).unwrap();
    Ok(Some(u.version))
}

/// Writes a release into the folder: the update file, and `latest.json` with `signature`.
fn release(dir: &Path, version: &str, bytes: &[u8], signature: &str) {
    let arch = std::env::consts::ARCH;
    let (file, keys, os, kind) = if cfg!(target_os = "macos") {
        let file = format!("agent-relay_{version}_universal.app.tar.gz");
        (
            file,
            [format!("darwin-{arch}-app"), format!("darwin-{arch}")],
            "macos",
            "app",
        )
    } else if cfg!(windows) {
        let file = format!("agent-relay_{version}_x64-setup.exe");
        (
            file,
            [format!("windows-{arch}-nsis"), format!("windows-{arch}")],
            "windows",
            "nsis",
        )
    } else {
        let file = format!("agent-relay_{version}_{arch}.AppImage");
        (
            file,
            [format!("linux-{arch}-appimage"), format!("linux-{arch}")],
            "linux",
            "appimage",
        )
    };
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(&file), bytes).unwrap();
    let manifest: Value = json!({
        "version": version, "notes": "Test release", "pub_date": "2026-11-23T10:00:00Z",
        "platforms": {
            keys[0].clone(): {"url": file, "signature": signature},
            keys[1].clone(): {"url": file, "signature": signature},
        },
        "downloads": [{"os": os, "arch": arch, "kind": kind, "file": file, "size": bytes.len()}],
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
    let (installed, exe_path) = install_app(tmp.path(), "version 0.1.0");
    let old_text = installed_text(&installed);
    let old = payload(tmp.path(), "version 0.1.0");
    let exe = Some(exe_path.as_path());
    let install = || apply(&handle, &gw, exe);

    // No release on the gateway: nothing to do.
    assert_eq!(install().await, Ok(None));

    let new = payload(tmp.path(), "version 0.2.0");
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
            ours.sign(&payload(tmp.path(), "something else"), file, "0.2.0"),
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
            installed_text(&installed),
            old_text,
            "{what}: the app is unchanged"
        );
    }

    // The same version is no update.
    release(&releases, "0.1.0", &old, &ours.sign(&old, file, "0.1.0"));
    assert_eq!(install().await, Ok(None));

    // N+1, signed with the app's key: installed over the old file.
    release(&releases, "0.2.0", &new, &ours.sign(&new, file, "0.2.0"));
    assert_eq!(install().await, Ok(Some("0.2.0".into())));
    assert_eq!(installed_text(&installed), appimage("version 0.2.0"));

    // The window's state follows: an update offered, then none once the app is on it.
    let updates = update::Updates::new(true).with_exe(exe_path.clone());
    let v = updates.refresh(&handle, &gw).await;
    assert_eq!(v["available"], "0.2.0");
    assert!(v["error"].is_null());
}
