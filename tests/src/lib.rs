//! The black-box harness of Agent Relay: stand-in providers ([`standin`]), a plain HTTP
//! client and server ([`http`]), and what the end-to-end and fan-out tests share: throwaway
//! folders, child processes that end with the test, the release binaries, and a list of
//! named checks.
//!
//! Nothing here reads or writes a real login: every child gets its own throwaway `HOME`, and
//! the variables that point a CLI at a login or a provider are dropped from its environment.

pub mod http;
pub mod standin;

use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The repository root.
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Seconds since the Unix epoch.
pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Polls `f` every 200 ms until it holds or `seconds` pass.
pub fn wait_for(seconds: f64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    loop {
        if f() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

// --- Folders ------------------------------------------------------------------------------

/// A throwaway folder under the system's temporary folder, removed when dropped (also when
/// the test fails), unless `RELAY_KEEP_TMP` is set.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(prefix: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("{prefix}{}", &standin::hex_id()[..10]));
        std::fs::create_dir_all(&dir).expect("temporary folder");
        Scratch(dir)
    }

    pub fn join(&self, part: impl AsRef<Path>) -> PathBuf {
        self.0.join(part)
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if std::env::var_os("RELAY_KEEP_TMP").is_some() {
            eprintln!("kept {}", self.0.display());
        } else {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// Writes `text`, creating the folders on the way.
pub fn write(path: impl AsRef<Path>, text: impl AsRef<[u8]>) {
    let path = path.as_ref();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).expect("folder");
    }
    std::fs::write(path, text).expect("write");
}

/// A file's text, or "".
pub fn read(path: impl AsRef<Path>) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// A file's JSON, or null.
pub fn read_json(path: impl AsRef<Path>) -> Value {
    serde_json::from_str(&read(path)).unwrap_or(Value::Null)
}

// --- Processes ----------------------------------------------------------------------------

/// The environment every child starts from: this process's, less anything that points a CLI
/// at a login, a provider, an app home or a gateway, and with `HOME` set to `home`.
pub fn clean_env(home: &Path) -> Vec<(String, String)> {
    const DROP: [&str; 7] = [
        "CLAUDE",
        "ANTHROPIC_",
        "CODEX_",
        "OPENAI_",
        "RELAY_",
        "AGENT_RELAY_",
        "XDG_",
    ];
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| !DROP.iter().any(|p| k.starts_with(p)) && k != "HOME")
        .collect();
    env.push(("HOME".into(), home.display().to_string()));
    env
}

/// `base` with `extra` laid over it.
pub fn with(base: &[(String, String)], extra: &[(&str, String)]) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = base
        .iter()
        .filter(|(k, _)| !extra.iter().any(|(e, _)| e == k))
        .cloned()
        .collect();
    env.extend(extra.iter().map(|(k, v)| (k.to_string(), v.clone())));
    env
}

/// A command with exactly `env`.
pub fn command(
    program: impl AsRef<std::ffi::OsStr>,
    args: &[&str],
    env: &[(String, String)],
) -> Command {
    let mut c = Command::new(program);
    c.args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)));
    c
}

/// Child processes that end with the test.
#[derive(Default)]
pub struct Procs(Mutex<Vec<Child>>);

impl Procs {
    /// Starts `cmd` with its output in `log` (or nowhere); returns its index.
    pub fn spawn(&self, mut cmd: Command, log: Option<&Path>) -> usize {
        let out = || match log {
            Some(p) => std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
                .map(Stdio::from)
                .unwrap_or_else(|_| Stdio::null()),
            None => Stdio::null(),
        };
        cmd.stdin(Stdio::null()).stdout(out()).stderr(out());
        let child = cmd.spawn().expect("start a process");
        let mut all = self.0.lock().unwrap();
        all.push(child);
        all.len() - 1
    }

    /// Stops the process at `index` and waits for it.
    pub fn stop(&self, index: usize) {
        let mut all = self.0.lock().unwrap();
        let _ = all[index].kill();
        let _ = all[index].wait();
    }

    /// Its exit code, once it has ended by itself.
    pub fn exited(&self, index: usize) -> Option<i32> {
        let mut all = self.0.lock().unwrap();
        all[index]
            .try_wait()
            .ok()
            .flatten()
            .map(|s| s.code().unwrap_or(-1))
    }
}

impl Drop for Procs {
    fn drop(&mut self) {
        let mut all = self.0.lock().unwrap();
        for c in all.iter_mut() {
            let _ = c.kill();
        }
        for c in all.iter_mut() {
            let _ = c.wait();
        }
    }
}

/// What a finished command did.
#[derive(Debug, Default)]
pub struct Output {
    /// -1 when it was stopped at the time limit or could not start.
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.code == 0
    }

    /// The ends of both streams, for a failed check.
    pub fn tail(&self) -> String {
        let end = |s: &str, n: usize| {
            let mut i = s.len().saturating_sub(n);
            while !s.is_char_boundary(i) {
                i += 1;
            }
            s[i..].to_string()
        };
        format!("{} | {}", end(&self.stdout, 600), end(&self.stderr, 1500))
    }
}

/// Runs `cmd` to its end with no input, stopping it after `seconds`.
pub fn run(mut cmd: Command, seconds: u64) -> Output {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let Ok(mut child) = cmd.spawn() else {
        return Output {
            code: -1,
            ..Output::default()
        };
    };
    let pipe = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut s = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut s);
            }
            String::from_utf8_lossy(&s).into_owned()
        })
    };
    let out = pipe(child.stdout.take().map(|s| Box::new(s) as _));
    let err = pipe(child.stderr.take().map(|s| Box::new(s) as _));
    let end = Instant::now() + Duration::from_secs(seconds);
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(-1),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break -1;
            }
        }
    };
    Output {
        code,
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
    }
}

/// Whether `program` is on the `PATH`.
pub fn which(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

// --- The binaries under test --------------------------------------------------------------

/// `relay-gateway` and `relay`: `RELAY_GATEWAY_BIN` and `RELAY_BIN` when set, otherwise the
/// release builds in `target/release`, built (or brought up to date) first.
pub fn binaries() -> (PathBuf, PathBuf) {
    let given = |name: &str| std::env::var_os(name).map(PathBuf::from);
    if let (Some(g), Some(r)) = (given("RELAY_GATEWAY_BIN"), given("RELAY_BIN")) {
        return (g, r);
    }
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root().join("target"));
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let built = Command::new(cargo)
        .current_dir(root())
        .args([
            "build",
            "--release",
            "--locked",
            "-p",
            "relay-gateway",
            "-p",
            "relay-core",
        ])
        .status()
        .is_ok_and(|s| s.success());
    assert!(
        built,
        "cargo build --release of relay-gateway and relay failed"
    );
    let release = target.join("release");
    (
        given("RELAY_GATEWAY_BIN").unwrap_or_else(|| release.join("relay-gateway")),
        given("RELAY_BIN").unwrap_or_else(|| release.join("relay")),
    )
}

// --- Checks -------------------------------------------------------------------------------

/// Named checks, printed as they run; [`Checks::finish`] fails the test if any failed.
#[derive(Default)]
pub struct Checks(Mutex<Vec<(String, bool)>>);

impl Checks {
    pub fn check(&self, name: &str, ok: bool, detail: impl std::fmt::Debug) {
        let mut line = format!("{} {name}", if ok { "PASS" } else { "FAIL" });
        if !ok {
            let detail = format!("{detail:?}");
            if detail != "()" && !detail.is_empty() {
                line.push_str(&format!("  ({})", &detail[..detail.len().min(3000)]));
            }
        }
        println!("{line}");
        self.0.lock().unwrap().push((name.to_string(), ok));
    }

    /// `check` with no detail.
    pub fn ok(&self, name: &str, ok: bool) {
        self.check(name, ok, ());
    }

    pub fn finish(&self) {
        let all = self.0.lock().unwrap();
        let failed: Vec<&str> = all
            .iter()
            .filter(|(_, ok)| !ok)
            .map(|(n, _)| n.as_str())
            .collect();
        println!("\n{}/{} checks passed", all.len() - failed.len(), all.len());
        assert!(failed.is_empty(), "failed checks: {failed:#?}");
    }
}
