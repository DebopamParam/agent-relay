use protocol::DeviceKey;
use relay_core::config::{self, Paths};
use serde_json::json;
use std::fs;
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn shares_an_active_claude_home_when_the_default_is_signed_out() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let work = home.join(".claude-work");
    fs::create_dir(&work).unwrap();
    let identity = json!({"oauthAccount": {"emailAddress": "ada@fixture"}}).to_string();
    fs::write(home.join(".claude.json"), &identity).unwrap();
    fs::write(work.join(".claude.json"), &identity).unwrap();
    fs::write(
        work.join(".credentials.json"),
        json!({"claudeAiOauth": {"accessToken": "fixture-login"}}).to_string(),
    )
    .unwrap();

    let paths = Paths {
        home: home.join("relay"),
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let device = json!({
        "gateway": format!("http://{}", listener.local_addr().unwrap()),
        "device_id": "desk", "person": "Ada", "roles": ["shares"]
    });
    config::private_write(&paths.device(), device.to_string().as_bytes()).unwrap();
    config::save_key(&paths.key(), &DeviceKey::generate()).unwrap();

    let log_path = home.join("output");
    let output = fs::File::create(&log_path).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_relay"))
        .args(["share", "--no-panel", "--claude-home"])
        .arg(&work)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("RELAY_APP_HOME", &paths.home)
        .env("RELAY_KEY_STORE", "file")
        .env("RELAY_KEYCHAIN_FILE", home.join("keychain"))
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_CONFIG_DIR")
        .stdout(output.try_clone().unwrap())
        .stderr(output)
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && child.try_wait().unwrap().is_none() {
        if fs::read_to_string(&log_path)
            .unwrap()
            .contains("sharing Claude Code")
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    child.wait().unwrap();
    let log = fs::read_to_string(log_path).unwrap();
    assert!(log.contains("sharing Claude Code"), "{log}");
}

#[cfg(unix)]
#[test]
fn agy_routes_through_the_relay_like_antigravity() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let cli = tmp.path().join("agy");
    let relay_home = tmp.path().join("relay");
    fs::write(&cli, "#!/bin/sh\necho local-bypass\nexit 0\n").unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();

    let agy_out = Command::new(env!("CARGO_BIN_EXE_relay"))
        .args(["agy", "--prompt", "hi"])
        .env("PATH", tmp.path())
        .env("RELAY_APP_HOME", &relay_home)
        .output()
        .unwrap();
    let antigravity_out = Command::new(env!("CARGO_BIN_EXE_relay"))
        .args(["antigravity", "--prompt", "hi"])
        .env("PATH", tmp.path())
        .env("RELAY_APP_HOME", &relay_home)
        .output()
        .unwrap();

    assert!(!agy_out.status.success());
    assert!(!String::from_utf8_lossy(&agy_out.stdout).contains("local-bypass"));
    assert_eq!(agy_out.status.code(), antigravity_out.status.code());
    assert_eq!(agy_out.stderr, antigravity_out.stderr);
}
