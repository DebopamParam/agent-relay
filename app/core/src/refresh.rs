//! Login renewal (spike a). Codex and Claude Code renew their own logins when they run, so
//! when a shared login is within 5 minutes of its expiry the app runs the agent's own CLI,
//! in place, in the person's own config dir:
//!
//! - Codex: `codex mcp list` with `CODEX_HOME` set to that dir;
//! - Claude Code: `claude -p /status` with `CLAUDE_CONFIG_DIR` set to that dir (left unset
//!   for the default `~/.claude` when the person has not set it: see [`claude_config_dir`]).
//!
//! The command runs from an empty directory with stdin closed and a 60 s limit. Success is
//! the expiry in the file moving later, not the exit code. If it did not move, the device
//! tells the gateway (`renew_failed` in `status`, shown as "login could not be renewed") and
//! tries that login again after 1, 5, 15 and then every 30 minutes, or as soon as its file
//! changes: a failure while the network was down must not end sharing for good.
//!
//! Never on a copy of the login: renewing a copy logs the real one out. The app never
//! writes the credential files; only the agent's own CLI does.

use crate::donor::{Donor, Logins};
use provider::Provider;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

/// Renew when the login expires within this many seconds.
pub const WINDOW_SECONDS: f64 = 300.0;
/// Longest a renewal command may run.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// How often the expiries are looked at.
pub const CHECK: Duration = Duration::from_secs(30);

/// Seconds until the next try after the first, second, third and any later failure.
const RETRY: [f64; 4] = [60.0, 300.0, 900.0, 1800.0];

/// The CLIs to run, from `RELAY_CODEX_BIN` and `RELAY_CLAUDE_BIN` or the PATH.
#[derive(Clone, Debug)]
pub struct Commands {
    pub codex: PathBuf,
    pub claude: PathBuf,
    pub antigravity: PathBuf,
}

impl Commands {
    pub fn from_env() -> Commands {
        let get = |var: &str, name: &str| {
            std::env::var_os(var)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(name))
        };
        Commands {
            codex: get("RELAY_CODEX_BIN", "codex"),
            claude: get("RELAY_CLAUDE_BIN", "claude"),
            antigravity: get("RELAY_AGY_BIN", "agy"),
        }
    }
}

/// What one look at a login found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    /// Not near its expiry, or no expiry known.
    Fine,
    /// Renewed: the expiry moved later.
    Renewed,
    /// Tried, and the expiry did not move.
    Failed,
    /// Failed before at this same expiry: not tried again yet.
    Skipped,
}

/// The failed renewals of one login, at one expiry.
struct Failure {
    expiry: f64,
    attempts: usize,
    next_try: f64,
    /// The provider had refused the token, so it is renewed whatever its expiry says.
    rejected: bool,
}

/// Renews logins near their expiry, one at a time.
pub struct Renewer {
    pub logins: Logins,
    pub commands: Commands,
    failed: HashMap<Provider, Failure>,
    claude_implicit: Option<bool>,
}

impl Renewer {
    pub fn new(logins: Logins, commands: Commands) -> Renewer {
        Renewer {
            logins,
            commands,
            failed: HashMap::new(),
            claude_implicit: None,
        }
    }

    /// The logins whose renewal failed and that have not changed since.
    pub fn failed(&self) -> Vec<Provider> {
        Provider::ALL
            .iter()
            .copied()
            .filter(|p| self.failed.contains_key(p))
            .collect()
    }

    /// Looks at one login and renews it if it is near its expiry.
    pub async fn check(&mut self, provider: Provider, now: f64) -> Outcome {
        self.check_login(provider, now, false).await
    }

    async fn check_login(&mut self, provider: Provider, now: f64, mut rejected: bool) -> Outcome {
        let Some(before) = self.logins.expiry(provider) else {
            self.failed.remove(&provider);
            return Outcome::Fine;
        };
        let mut attempts = 0;
        if let Some(failure) = self.failed.get(&provider) {
            if failure.expiry == before {
                if now < failure.next_try {
                    return Outcome::Skipped;
                }
                attempts = failure.attempts;
                rejected |= failure.rejected;
            } else {
                self.failed.remove(&provider); // the file changed: the person or the agent renewed it
            }
        }
        // ACP refreshes expired access tokens, so checking an unexpired Antigravity
        // login would mark it as failed before the CLI has a reason to renew it.
        if (provider == Provider::Antigravity && before > now)
            || (!rejected && provider != Provider::Antigravity && before - now > WINDOW_SECONDS)
        {
            return Outcome::Fine;
        }
        crate::say(&format!(
            "the {} login {}; renewing it with the agent's own CLI",
            provider.name(),
            if rejected {
                "was refused by the provider"
            } else {
                "expires soon"
            }
        ));
        self.run(provider).await;
        match self.logins.expiry(provider) {
            Some(after) if after > before => {
                self.failed.remove(&provider);
                crate::say(&format!("✓ the {} login was renewed", provider.name()));
                Outcome::Renewed
            }
            _ => {
                let wait = RETRY[attempts.min(RETRY.len() - 1)];
                crate::say(&format!(
                    "✗ the {} login could not be renewed. Trying again in {:.0} min; or open {} once on this device.",
                    provider.name(),
                    wait / 60.0,
                    provider.name()
                ));
                self.failed.insert(
                    provider,
                    Failure {
                        expiry: before,
                        attempts: attempts + 1,
                        next_try: now + wait,
                        rejected,
                    },
                );
                Outcome::Failed
            }
        }
    }

    /// Runs the CLI in place. Its exit code does not matter; the file does.
    async fn run(&self, provider: Provider) {
        let Ok(empty) = tempdir() else {
            return;
        };
        if provider == Provider::Antigravity {
            self.refresh_antigravity(&empty).await;
            let _ = std::fs::remove_dir_all(&empty);
            crate::keychain::forget_reads();
            return;
        }
        let mut cmd = match provider {
            Provider::Antigravity => unreachable!("handled by ACP renewal"),
            Provider::Codex => {
                let mut c =
                    crate::launch::command_for(&crate::launch::resolve_fresh(&self.commands.codex));
                c.args(["mcp", "list"])
                    .env("CODEX_HOME", &self.logins.codex_home);
                c
            }
            Provider::Claude => {
                let mut c = crate::launch::command_for(&crate::launch::resolve_fresh(
                    &self.commands.claude,
                ));
                c.args(["-p", "/status"]);
                let config = match self.claude_implicit {
                    Some(implicit) => (!implicit).then(|| self.logins.claude_dir.clone()),
                    None => claude_config_dir(
                        &self.logins.claude_dir,
                        std::env::var_os("CLAUDE_CONFIG_DIR"),
                        Some(crate::config::home_dir().into_os_string()),
                    ),
                };
                match config {
                    Some(dir) => c.env("CLAUDE_CONFIG_DIR", dir),
                    None => c.env_remove("CLAUDE_CONFIG_DIR"),
                };
                c
            }
        };
        cmd.current_dir(&empty)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(crate::windows::NO_WINDOW);
        if let Ok(mut child) = cmd.spawn() {
            if tokio::time::timeout(COMMAND_TIMEOUT, child.wait())
                .await
                .is_err()
            {
                // Windows: the agent's `.cmd` shim runs node as its own child; end both.
                #[cfg(windows)]
                if let Some(pid) = child.id() {
                    crate::windows::kill_tree(pid);
                }
                let _ = child.kill().await;
            }
        }
        let _ = std::fs::remove_dir_all(&empty);
        crate::keychain::forget_reads(); // the CLI may have renewed the keychain's copy
    }
    async fn refresh_antigravity(&self, cwd: &std::path::Path) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let dir = &self.logins.antigravity_dir;
        let Some((parent, subdir)) = dir.parent().zip(dir.file_name()) else {
            return;
        };
        let mut command = tokio::process::Command::new(crate::antigravity::resolve_cli(
            &self.commands.antigravity,
        ));
        command
            .args(["acp", "--disable-telemetry", "--gemini-dir"])
            .arg(parent)
            .arg("--app-data-dir")
            .arg(subdir)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for (var, _) in crate::antigravity::gateway_env("", "") {
            command.env_remove(var);
        }
        for var in crate::antigravity::UNSET {
            command.env_remove(var);
        }
        if self.logins.file(Provider::Antigravity).is_file() {
            command.env(crate::antigravity::FORCE_FILE_STORAGE_ENV, "1");
        } else {
            command.env_remove(crate::antigravity::FORCE_FILE_STORAGE_ENV);
        }
        #[cfg(windows)]
        command.creation_flags(crate::windows::NO_WINDOW);
        let Ok(mut child) = command.spawn() else {
            return;
        };
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return;
        };
        let mut stdout = BufReader::new(stdout);
        let _ = tokio::time::timeout(COMMAND_TIMEOUT, async {
            let init = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}}"#;
            let list = br#"{"jsonrpc":"2.0","id":2,"method":"session/list","params":{}}"#;
            for (id, request) in [(1, init.as_slice()), (2, list.as_slice())] {
                stdin.write_all(request).await?;
                stdin.write_all(b"\n").await?;
                loop {
                    let mut line = String::new();
                    if stdout.read_line(&mut line).await? == 0 {
                        return Ok::<_, std::io::Error>(());
                    }
                    if serde_json::from_str::<serde_json::Value>(&line).is_ok_and(|v| v["id"].as_u64() == Some(id)) {
                        break;
                    }
                }
            }
            Ok(())
        }).await;
        #[cfg(windows)]
        if let Some(pid) = child.id() {
            crate::windows::kill_tree(pid);
        }
        let _ = child.kill().await;
    }
}

/// The `CLAUDE_CONFIG_DIR` to run Claude Code with: none for the default `~/.claude` when the
/// person's environment does not set it. On macOS Claude Code names its keychain item after
/// that variable (`Claude Code-credentials` without it, with a suffix when it is set, even to
/// `~/.claude`), so setting it there would make the CLI look for a login that is not there.
fn claude_config_dir(
    dir: &std::path::Path,
    env: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let set = env.is_some_and(|v| !v.is_empty());
    let default = home.map(|h| PathBuf::from(h).join(".claude"));
    (set || default.as_deref() != Some(dir)).then(|| dir.to_path_buf())
}

fn tempdir() -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("relay-renew-{}", protocol::token_hex(8)));
    crate::config::make_dir(&dir)?;
    Ok(dir)
}

/// The sharing process's renewal loop.
pub async fn watch(donor: Arc<Donor>) {
    let mut renewer = Renewer::new(donor.logins.clone(), Commands::from_env());
    renewer.claude_implicit = donor.folder.as_ref().map(|f| f.implicit_claude);
    loop {
        for &p in &donor.providers {
            if (p == Provider::Antigravity && !donor.shares_antigravity()) || donor.is_duplicate(p)
            {
                continue;
            }
            if renewer
                .check_login(p, crate::config::now(), donor.take_rejection(p))
                .await
                == Outcome::Renewed
            {
                donor.login_renewed(p);
            }
        }
        donor.set_renew_failed(renewer.failed());
        tokio::select! {
            _ = tokio::time::sleep(CHECK) => {}
            _ = donor.refresh_wake.notified() => {}
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn claude_runs_with_the_persons_own_config_dir() {
        let home = Some(std::ffi::OsString::from("/Users/sam"));
        let default = std::path::Path::new("/Users/sam/.claude");
        let other = std::path::Path::new("/Users/sam/.claude-work");
        // The default dir, as the person runs claude: no variable, the unsuffixed item.
        assert_eq!(claude_config_dir(default, None, home.clone()), None);
        assert_eq!(
            claude_config_dir(default, Some("".into()), home.clone()),
            None
        );
        // Set by the person (even to the default), or another dir: passed on as it is.
        assert_eq!(
            claude_config_dir(default, Some("/Users/sam/.claude".into()), home.clone()),
            Some(default.to_path_buf())
        );
        assert_eq!(
            claude_config_dir(other, Some("/Users/sam/.claude-work".into()), home.clone()),
            Some(other.to_path_buf())
        );
        assert_eq!(
            claude_config_dir(other, None, home),
            Some(other.to_path_buf())
        );
    }

    fn script(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn claude_file(dir: &std::path::Path, expires_ms: f64) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join(".credentials.json"),
            json!({"claudeAiOauth": {"accessToken": "sk-ant-oat-test-123", "expiresAt": expires_ms}})
                .to_string(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn antigravity_renews_the_original_profile_after_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("antigravity-acp");
        std::fs::create_dir(&profile).unwrap();
        std::fs::write(profile.join("antigravity-oauth-token"),
            br#"{"auth_method":"consumer","token":{"access_token":"fixture","expiry":"2026-01-01T00:00:00Z"}}"#).unwrap();
        let agy = script(
            dir.path(),
            "agy-fixture",
            r#"
[ "$1" = acp ] && [ "$2" = --disable-telemetry ] && [ "$3" = --gemini-dir ] && [ "$5" = --app-data-dir ] || exit 3
[ "$AGY_CLI_FORCE_FILE_TOKEN_STORAGE" = 1 ] || exit 4
read -r line
case "$line" in *initialize*) ;; *) exit 6 ;; esac
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{}}'
read -r line
case "$line" in *session/list*) ;; *) exit 7 ;; esac
printf '%s\n' '{"auth_method":"consumer","token":{"access_token":"renewed","expiry":"2099-01-01T00:00:00Z"}}' >"$4/$6/antigravity-oauth-token"
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{}}'
"#,
        );
        let logins = Logins {
            codex_home: dir.path().join("unused-codex"),
            claude_dir: dir.path().join("unused-claude"),
            claude_json: dir.path().join("unused.json"),
            antigravity_dir: profile,
            items: None,
        };
        let expires = logins.expiry(Provider::Antigravity).unwrap();
        let mut renewer = Renewer::new(
            logins.clone(),
            Commands {
                antigravity: agy,
                codex: PathBuf::new(),
                claude: PathBuf::new(),
            },
        );
        assert_eq!(
            renewer.check(Provider::Antigravity, expires - 60.0).await,
            Outcome::Fine
        );
        assert_eq!(
            renewer.check(Provider::Antigravity, expires).await,
            Outcome::Renewed
        );
        assert!(logins.expiry(Provider::Antigravity).unwrap() > expires);
    }

    /// Fake CLIs in a throwaway home: one renews (rewrites the file with a later expiry, as
    /// the real CLI would), one does nothing. The real logins are never touched.
    #[tokio::test]
    async fn renews_in_place_and_reports_a_failure_once() {
        let dir = tempfile::tempdir().unwrap();
        let claude_dir = dir.path().join("claude-home");
        let now = crate::config::now();
        claude_file(&claude_dir, (now + 60.0) * 1000.0);
        let later = (now + 7200.0) * 1000.0;
        // The fake checks it runs in the given dir, from an empty cwd, with stdin closed.
        let renew = script(
            dir.path(),
            "claude-renews",
            &format!(
                r#"[ "$1" = "-p" ] && [ "$2" = "/status" ] || exit 3
[ -z "$(ls -A .)" ] || exit 4
read x && exit 5
printf '{{"claudeAiOauth":{{"accessToken":"sk-ant-oat-test-456","expiresAt":{later}}}}}' > "$CLAUDE_CONFIG_DIR/.credentials.json""#
            ),
        );
        let stuck = script(dir.path(), "claude-stuck", "exit 0");
        let logins = Logins {
            antigravity_dir: Default::default(),
            codex_home: dir.path().join("codex-home"),
            claude_dir: claude_dir.clone(),
            claude_json: claude_dir.join(".claude.json"),
            items: None,
        };

        let mut r = Renewer::new(
            logins.clone(),
            Commands {
                antigravity: dir.path().join("none"),
                codex: dir.path().join("none"),
                claude: renew,
            },
        );
        assert_eq!(r.check(Provider::Codex, now).await, Outcome::Fine);
        assert_eq!(r.check(Provider::Claude, now).await, Outcome::Renewed);
        assert_eq!(logins.expiry(Provider::Claude), Some(later / 1000.0));
        assert_eq!(r.check(Provider::Claude, now).await, Outcome::Fine);

        claude_file(&claude_dir, (now + 60.0) * 1000.0);
        let mut r = Renewer::new(
            logins.clone(),
            Commands {
                antigravity: dir.path().join("none"),
                codex: dir.path().join("none"),
                claude: stuck,
            },
        );
        assert_eq!(r.check(Provider::Claude, now).await, Outcome::Failed);
        assert_eq!(r.failed(), vec![Provider::Claude]);
        // No tight loop: the same expiry waits 1, 5, 15, then 30 minutes between tries...
        let mut at = now;
        for minutes in [1.0, 5.0, 15.0, 30.0, 30.0] {
            assert_eq!(
                r.check(Provider::Claude, at + minutes * 60.0 - 1.0).await,
                Outcome::Skipped
            );
            at += minutes * 60.0;
            assert_eq!(r.check(Provider::Claude, at).await, Outcome::Failed);
            assert_eq!(r.failed(), vec![Provider::Claude]);
        }
        // ...and the next one can succeed on the same expiry, once the cause is gone.
        r.commands.claude = dir.path().join("claude-renews");
        assert_eq!(
            r.check(Provider::Claude, at + 1800.0).await,
            Outcome::Renewed
        );
        assert!(r.failed().is_empty());
        claude_file(&claude_dir, (now + 60.0) * 1000.0);
        r.commands.claude = dir.path().join("claude-stuck");
        assert_eq!(r.check(Provider::Claude, now).await, Outcome::Failed);
        // ...until the file changes.
        claude_file(&claude_dir, (now + 3600.0) * 1000.0);
        assert_eq!(r.check(Provider::Claude, now).await, Outcome::Fine);
        assert!(r.failed().is_empty());
    }
}
