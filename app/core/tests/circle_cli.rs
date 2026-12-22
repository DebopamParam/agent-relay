//! End-to-end CLI smoke test for `relay circle name` / `my_name` in a throwaway home.
use serde_json::Value;
use std::process::Command;

fn run_relay(home: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_relay"))
        .args(args)
        .env("RELAY_APP_HOME", home)
        .output()
        .expect("run relay binary")
}

#[test]
fn circle_cli_unnamed_then_name_rename_and_multibyte_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();

    // 1. Create unnamed circle.
    let out = run_relay(home, &["circle", "create", "CLI Club", "--json"]);
    assert!(
        out.status.success(),
        "create failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let created: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(created["my_name"], "");
    assert_eq!(created["joined_name"], "");

    // 2. Set display name with `relay circle name`.
    let out = run_relay(home, &["circle", "name", "Sam", "--json"]);
    assert!(
        out.status.success(),
        "name failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let named: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(named["my_name"], "Sam");
    assert_eq!(named["joined_name"], "Sam");

    // 3. Rename via alias `my_name` and verify `joined_name` stays immutable.
    let out = run_relay(home, &["circle", "my_name", "Samuel", "--json"]);
    assert!(
        out.status.success(),
        "my_name alias failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let renamed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(renamed["my_name"], "Samuel");
    assert_eq!(renamed["joined_name"], "Sam");

    // 4. Human-readable output shows both current and joined_name.
    let out = run_relay(home, &["circle", "name", "Sammy"]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("Display name: Sammy (joined as \"Sam\")"),
        "unexpected stdout: {text}"
    );

    // 5. Multibyte boundaries: 22 CJK chars (66 UTF-8 bytes) and 40 CJK chars (120 bytes) pass;
    //    41 ASCII chars and 41 CJK chars are rejected on both `name` and `create --my-name`.
    let cjk22 = "王".repeat(22);
    let out = run_relay(home, &["circle", "name", &cjk22, "--json"]);
    assert!(
        out.status.success(),
        "22 CJK failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["my_name"],
        cjk22
    );

    let cjk40 = "王".repeat(40);
    let out = run_relay(home, &["circle", "name", &cjk40, "--json"]);
    assert!(
        out.status.success(),
        "40 CJK failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let ascii41 = "x".repeat(41);
    let out = run_relay(home, &["circle", "name", &ascii41, "--json"]);
    assert!(!out.status.success(), "41 ASCII should fail");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("40 characters"),
        "expected 40-char error: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let cjk41 = "王".repeat(41);
    let out = run_relay(home, &["circle", "name", &cjk41, "--json"]);
    assert!(!out.status.success(), "41 CJK should fail");

    let out = run_relay(
        home,
        &[
            "circle",
            "create",
            "Too Long",
            "--new",
            "--my-name",
            &ascii41,
            "--json",
        ],
    );
    assert!(
        !out.status.success(),
        "create with 41-char my-name should fail"
    );

    // 6. Clean leave.
    let out = run_relay(home, &["circle", "leave", "--json"]);
    assert!(out.status.success());
}
