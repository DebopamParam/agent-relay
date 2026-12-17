//! The macOS keychain, through Apple's own `/usr/bin/security` tool (docs/design/macos.md).
//!
//! Why the tool and not Security.framework in-process: a keychain item's access list names
//! the programs that may read it without asking. Claude Code writes its login with
//! `security add-generic-password`, so `/usr/bin/security` is on that item's list and reads
//! it without a prompt. Agent Relay is signed ad hoc (no Apple Developer ID), so its code
//! signature changes with every build: an "Always Allow" given to the app itself would be
//! asked again after every update. The tool's signature is Apple's and never changes, so
//! one "Always Allow" given to it (for an item another program made, such as Codex's
//! "Codex Auth") lasts. The device key is written by the tool too, so the app and the
//! `relay` command read it without a prompt.
//!
//! Secrets never go on a command line (other processes can read those): the tool reads its
//! command from stdin (`security -i`) when writing, and prints the secret on stdout when
//! reading. Nothing here logs a secret. Every call has a time limit, since a keychain prompt
//! waits for the person.
//!
//! `RELAY_KEYCHAIN_FILE` points every call at another keychain file instead of the login
//! keychain (tests only).

use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Apple's keychain tool.
pub const TOOL: &str = "/usr/bin/security";
/// Longest one call may take: long enough for a person to answer a keychain prompt.
pub const TIMEOUT: Duration = Duration::from_secs(90);

/// Why a keychain call gave nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// No such item.
    NotFound,
    /// The keychain said no: denied at the prompt, locked, no window session (an `ssh`
    /// login), or the tool is missing. The text is the tool's own one-line reason, which
    /// never holds the secret.
    Denied(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotFound => f.write_str("not in the keychain"),
            Error::Denied(why) => write!(f, "the keychain refused: {why}"),
        }
    }
}

/// One keychain: the person's default (login) keychain, or a file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keychain {
    pub file: Option<PathBuf>,
}

impl Keychain {
    /// The login keychain, or `RELAY_KEYCHAIN_FILE`.
    pub fn from_env() -> Keychain {
        Keychain {
            file: std::env::var_os("RELAY_KEYCHAIN_FILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
        }
    }

    /// The keychain file to name on the tool's command line, if any. A file that is not there
    /// is refused here: given one, `security` in a desktop session quietly uses the login
    /// keychain instead (seen on macOS 26), so a test's item would land in the person's.
    fn file_arg(&self) -> Result<Vec<String>, Error> {
        match &self.file {
            None => Ok(Vec::new()),
            Some(f) if !f.is_file() => Err(Error::Denied("the keychain file is missing".into())),
            Some(f) => Ok(vec![f.to_string_lossy().into_owned()]),
        }
    }

    /// Whether an item exists. Omitting `-w` and `-g` keeps its password out of the output.
    pub fn contains(&self, service: &str, account: Option<&str>) -> bool {
        let Ok(file) = self.file_arg() else {
            return false;
        };
        let mut args = vec!["find-generic-password".into(), "-s".into(), service.into()];
        if let Some(a) = account {
            args.extend(["-a".into(), a.into()]);
        }
        args.extend(file);
        run(&args, None).is_ok()
    }

    /// The secret of the generic password `service` (and `account`, when given).
    pub fn find(&self, service: &str, account: Option<&str>) -> Result<Vec<u8>, Error> {
        let mut args = vec![
            "find-generic-password".to_string(),
            "-s".into(),
            service.into(),
        ];
        if let Some(a) = account {
            args.extend(["-a".to_string(), a.to_string()]);
        }
        args.push("-w".into());
        args.extend(self.file_arg()?);
        let out = run(&args, None)?;
        Ok(printed_secret(&out))
    }

    /// Adds or replaces the generic password `service`/`account`.
    pub fn set(
        &self,
        service: &str,
        account: &str,
        label: &str,
        secret: &[u8],
    ) -> Result<(), Error> {
        let mut line = format!(
            "add-generic-password -U -s {} -a {} -l {} -X {}",
            quote(service),
            quote(account),
            quote(label),
            hex(secret)
        );
        for f in self.file_arg()? {
            line.push(' ');
            line.push_str(&quote(&f));
        }
        line.push('\n');
        run(&["-i".to_string()], Some(line.as_bytes())).map(|_| ())
    }

    /// Removes the generic password `service`/`account`. Gone already counts as done.
    pub fn delete(&self, service: &str, account: &str) -> Result<(), Error> {
        let mut args = vec![
            "delete-generic-password".to_string(),
            "-s".into(),
            service.into(),
            "-a".into(),
            account.into(),
        ];
        args.extend(self.file_arg()?);
        match run(&args, None) {
            Ok(_) | Err(Error::NotFound) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// Runs the tool with a time limit; stdout on success.
fn run(args: &[String], stdin: Option<&[u8]>) -> Result<Vec<u8>, Error> {
    let mut child = Command::new(TOOL)
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::Denied(format!("cannot run {TOOL}: {}", e.kind())))?;
    if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let _ = pipe.write_all(data);
    } // the pipe closes here: end of input ends `security -i`
      // Read both pipes off this thread so a full pipe cannot stall the tool.
    let mut so = child.stdout.take();
    let mut se = child.stderr.take();
    let out = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(p) = so.as_mut() {
            let _ = p.read_to_end(&mut b);
        }
        b
    });
    let err = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(p) = se.as_mut() {
            let _ = p.read_to_end(&mut b);
        }
        b
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() < TIMEOUT => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Denied("no answer at the keychain prompt".into()));
            }
        }
    };
    let stdout = out.join().unwrap_or_default();
    let stderr = err.join().unwrap_or_default();
    let reason = reason(&stderr);
    // `security -i` may exit 0 when its command failed; the error is on stderr.
    let interactive = args.first().map(String::as_str) == Some("-i");
    match status.code() {
        Some(0) if !interactive || stderr.is_empty() => Ok(stdout),
        Some(44) => Err(Error::NotFound),
        // errSecUserCanceled (-128): Deny at the prompt, which prints nothing.
        Some(128) => Err(Error::Denied("denied at the keychain prompt".into())),
        _ if reason.contains("could not be found") => Err(Error::NotFound),
        _ => Err(Error::Denied(reason)),
    }
}

/// The tool's error as one short line, without its "security: Sec...:" prefix.
fn reason(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let line = line.rsplit(": ").next().unwrap_or(line);
    let line: String = line.chars().filter(|c| !c.is_control()).take(160).collect();
    if line.is_empty() {
        "unknown keychain error".into()
    } else {
        line
    }
}

/// How long a read is remembered: a found secret or a missing item briefly (the app looks
/// every second, and a login renewal shows within this), a refusal for a minute (so a
/// person who pressed Deny is not asked again at once).
const REMEMBER_FOUND: Duration = Duration::from_secs(3);
const REMEMBER_REFUSED: Duration = Duration::from_secs(60);

type ReadKey = (Option<PathBuf>, String, Option<String>);
type Remembered = std::collections::HashMap<ReadKey, (Instant, Result<Vec<u8>, Error>)>;
struct Reads {
    done: Remembered,
    /// Reads waiting at a keychain prompt: other callers do not ask again meanwhile.
    asking: std::collections::HashSet<ReadKey>,
}
static READS: std::sync::Mutex<Option<Reads>> = std::sync::Mutex::new(None);

fn reads() -> std::sync::MutexGuard<'static, Option<Reads>> {
    READS.lock().unwrap_or_else(|e| e.into_inner())
}

impl Keychain {
    /// [`Keychain::find`], remembered for a moment: for the logins, which the app and the
    /// donor look at often. While one read waits at a prompt, others get `Denied` at once.
    pub fn find_cached(&self, service: &str, account: Option<&str>) -> Result<Vec<u8>, Error> {
        let key: ReadKey = (self.file.clone(), service.into(), account.map(String::from));
        {
            let mut guard = reads();
            let r = guard.get_or_insert_with(|| Reads {
                done: Default::default(),
                asking: Default::default(),
            });
            if let Some((at, got)) = r.done.get(&key) {
                let keep = match got {
                    Err(Error::Denied(_)) => REMEMBER_REFUSED,
                    _ => REMEMBER_FOUND,
                };
                if at.elapsed() < keep {
                    return got.clone();
                }
            }
            if !r.asking.insert(key.clone()) {
                return Err(Error::Denied(
                    "waiting for an answer at the keychain prompt".into(),
                ));
            }
        }
        let got = self.find(service, account);
        let mut guard = reads();
        if let Some(r) = guard.as_mut() {
            r.asking.remove(&key);
            r.done.insert(key, (Instant::now(), got.clone()));
        }
        got
    }
}

/// Forgets every remembered read, refusals included: after a login renewal, or when the
/// person asks to look again.
pub fn forget_reads() {
    if let Some(r) = reads().as_mut() {
        r.done.clear();
    }
}

/// What `find-generic-password -w` printed: the secret and a newline, or the secret as hex
/// when it has bytes the tool does not print as text.
pub fn printed_secret(out: &[u8]) -> Vec<u8> {
    let out = out.strip_suffix(b"\n").unwrap_or(out);
    out.to_vec()
}

/// `printed_secret` as JSON, whether the tool printed it as text or as hex.
pub fn json(secret: &[u8]) -> Option<serde_json::Value> {
    if let Ok(v) = serde_json::from_slice(secret) {
        return Some(v);
    }
    let decode_go_keyring = |text: &str| {
        let encoded = text.strip_prefix("go-keyring-base64:")?;
        use base64::Engine as _;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .ok()?;
        serde_json::from_slice(&decoded).ok()
    };
    let text = std::str::from_utf8(secret).ok()?.trim();
    if let Some(v) = decode_go_keyring(text) {
        return Some(v);
    }
    let raw = unhex(text)?;
    if let Ok(v) = serde_json::from_slice(&raw) {
        return Some(v);
    }
    decode_go_keyring(std::str::from_utf8(&raw).ok()?.trim())
}

pub fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || text.is_empty() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

/// One argument for `security -i`, which splits its line on spaces and honours double
/// quotes and backslashes.
fn quote(arg: &str) -> String {
    let mut s = String::from("\"");
    for c in arg.chars().filter(|c| !c.is_control()) {
        if c == '"' || c == '\\' {
            s.push('\\');
        }
        s.push(c);
    }
    s.push('"');
    s
}

/// The keychain item Claude Code keeps its login in, for a config dir: `Claude
/// Code-credentials` for the default one (no `CLAUDE_CONFIG_DIR`), else the same name with
/// `-` and the first 8 hex digits of the SHA-256 of the `CLAUDE_CONFIG_DIR` value.
/// `RELAY_CLAUDE_KEYCHAIN_SERVICE` overrides it (tests, with a test item).
pub fn claude_service(config_dir: Option<&std::ffi::OsStr>) -> String {
    if let Some(s) = std::env::var_os("RELAY_CLAUDE_KEYCHAIN_SERVICE").filter(|v| !v.is_empty()) {
        return s.to_string_lossy().into_owned();
    }
    claude_service_for(config_dir)
}

pub fn claude_service_for(config_dir: Option<&std::ffi::OsStr>) -> String {
    use sha2::Digest as _;
    match config_dir {
        None => "Claude Code-credentials".into(),
        Some(dir) => {
            let digest = sha2::Sha256::digest(dir.to_string_lossy().as_bytes());
            format!("Claude Code-credentials-{}", &hex(&digest)[..8])
        }
    }
}

/// The keychain item Codex keeps its login in when `cli_auth_credentials_store` is
/// `keyring` (or `auto` found a keychain): service `Codex Auth`, account `cli|` and the first
/// 16 hex digits of the SHA-256 of the canonical `CODEX_HOME`. `RELAY_CODEX_KEYCHAIN_SERVICE`
/// overrides the service (tests).
pub fn codex_item(codex_home: &std::path::Path) -> (String, String) {
    use sha2::Digest as _;
    let service = std::env::var_os("RELAY_CODEX_KEYCHAIN_SERVICE")
        .filter(|v| !v.is_empty())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Codex Auth".into());
    let canonical = codex_home
        .canonicalize()
        .unwrap_or_else(|_| codex_home.to_path_buf());
    let digest = sha2::Sha256::digest(canonical.to_string_lossy().as_bytes());
    (service, format!("cli|{}", &hex(&digest)[..16]))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A keychain file that is not there is never used: `security` would take the login
    /// keychain in its place.
    #[test]
    fn a_missing_keychain_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let kc = Keychain {
            file: Some(dir.path().join("missing.keychain-db")),
        };
        let refused = Err(Error::Denied("the keychain file is missing".into()));
        assert_eq!(
            kc.set("Agent Relay test", "a", "Agent Relay test", b"x"),
            refused
        );
        assert_eq!(kc.find("Agent Relay test", Some("a")).map(|_| ()), refused);
        assert_eq!(kc.delete("Agent Relay test", "a"), refused);
    }

    #[test]
    fn names_of_the_agents_items() {
        assert_eq!(claude_service_for(None), "Claude Code-credentials");
        let s = claude_service_for(Some(std::ffi::OsStr::new("/Users/a/.claude-work")));
        assert!(
            s.starts_with("Claude Code-credentials-") && s.len() == 32,
            "{s}"
        );
        let (svc, acct) = codex_item(std::path::Path::new("/nonexistent/codex-home"));
        assert_eq!(svc, "Codex Auth");
        assert!(acct.starts_with("cli|") && acct.len() == 20, "{acct}");
    }

    #[test]
    fn printed_secrets_and_hex() {
        assert_eq!(printed_secret(b"{\"a\":1}\n"), b"{\"a\":1}");
        assert_eq!(json(b"{\"a\":1}").unwrap()["a"], 1);
        assert_eq!(json(hex(b"{\"a\":2}").as_bytes()).unwrap()["a"], 2);
        assert!(json(b"zz").is_none());
        assert_eq!(unhex(&hex(&[0, 255, 16])).unwrap(), vec![0, 255, 16]);
        assert_eq!(quote("a \"b\" c\\"), "\"a \\\"b\\\" c\\\\\"");
        assert_eq!(reason(b"security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain.\n"),
                   "The specified item could not be found in the keychain.");
    }

    /// A keychain file of its own in a temporary folder, unlocked, deleted (and so taken off
    /// the search list `create-keychain` puts it on) when dropped. Never the login keychain.
    #[cfg(target_os = "macos")]
    pub struct Throwaway {
        pub kc: Keychain,
        _dir: tempfile::TempDir,
    }

    #[cfg(target_os = "macos")]
    impl Throwaway {
        pub fn new() -> Throwaway {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("relay-test.keychain-db");
            let f = file.to_string_lossy().to_string();
            let ok = Command::new(TOOL)
                .args(["create-keychain", "-p", "relay-test", &f])
                .status()
                .unwrap();
            assert!(ok.success());
            let _ = Command::new(TOOL)
                .args(["unlock-keychain", "-p", "relay-test", &f])
                .status();
            Throwaway {
                kc: Keychain { file: Some(file) },
                _dir: dir,
            }
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for Throwaway {
        fn drop(&mut self) {
            if let Some(f) = &self.kc.file {
                let _ = Command::new(TOOL).arg("delete-keychain").arg(f).status();
            }
        }
    }

    /// The real tool against a throwaway keychain file (never the login keychain): write,
    /// read back, replace, delete. macOS only.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_throwaway_keychain_round_trip() {
        let t = Throwaway::new();
        let kc = &t.kc;
        let svc = "Agent Relay test item";
        let acct = "/tmp/a home/with \"quotes\"";
        assert_eq!(kc.find(svc, Some(acct)), Err(Error::NotFound));
        kc.set(
            svc,
            acct,
            svc,
            b"{\"claudeAiOauth\":{\"accessToken\":\"x y\"}}",
        )
        .unwrap();
        let got = kc.find(svc, Some(acct)).unwrap();
        assert_eq!(json(&got).unwrap()["claudeAiOauth"]["accessToken"], "x y");
        kc.set(svc, acct, svc, b"second").unwrap();
        assert_eq!(kc.find(svc, None).unwrap(), b"second");
        assert_eq!(kc.find_cached(svc, None).unwrap(), b"second");
        kc.delete(svc, acct).unwrap();
        assert_eq!(
            kc.find_cached(svc, None).unwrap(),
            b"second",
            "remembered for a moment"
        );
        forget_reads();
        assert_eq!(kc.find_cached(svc, None), Err(Error::NotFound));
        assert_eq!(kc.find(svc, Some(acct)), Err(Error::NotFound));
        kc.delete(svc, acct).unwrap();
    }

    #[test]
    fn json_decodes_go_keyring_base64_plain_and_hex_wrapped() {
        use base64::Engine as _;
        let payload = br#"{"auth_method":"consumer","token":{"access_token":"tok-1"}}"#;
        let encoded = format!(
            "go-keyring-base64:{}",
            base64::engine::general_purpose::STANDARD.encode(payload)
        );
        assert_eq!(
            json(encoded.as_bytes()).unwrap()["token"]["access_token"],
            "tok-1"
        );
        let hex_wrapped = hex(format!("{encoded}\n").as_bytes());
        assert_eq!(
            json(hex_wrapped.as_bytes()).unwrap()["token"]["access_token"],
            "tok-1"
        );
    }
}
