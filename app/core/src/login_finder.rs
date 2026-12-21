//! Locate login homes using paths and display identity. No credentials leave this module.

use crate::config::{self, Paths};
use crate::donor::{Identity, Logins};
use protocol::messages::MAX_SHORT;
use provider::Provider;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub provider: Provider,
    pub path: PathBuf,
    /// Claude's normal home uses the unsuffixed Keychain item and ~/.claude.json.
    #[serde(default)]
    pub implicit_claude: bool,
}

impl Folder {
    pub fn manual(provider: Provider, text: &str) -> Option<Self> {
        let home = config::home_dir();
        let path = expand(&home, text)?;
        let mut folder = Self {
            provider,
            implicit_claude: provider == Provider::Claude && path == home.join(".claude"),
            path,
        };
        folder.normalize();
        Some(folder)
    }

    pub fn key(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(self.provider.as_str());
        hash.update([u8::from(self.implicit_claude)]);
        hash.update(self.path.as_os_str().as_encoded_bytes());
        crate::keychain::hex(&hash.finalize()[..16])
    }

    pub fn label(&self) -> String {
        self.path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .chars()
            .filter(|c| !c.is_control() && !matches!(c, '/' | '\\'))
            .take(MAX_SHORT / 4)
            .collect()
    }

    fn normalize(&mut self) {
        // Keep Claude's path spelling for the Keychain service and renewal. Its hash uses
        // CLAUDE_CONFIG_DIR verbatim. Canonical paths still deduplicate equivalent files.
        if self.provider == Provider::Codex || !cfg!(target_os = "macos") {
            if let Ok(path) = self.path.canonicalize() {
                self.path = path;
            }
        }
    }
}

#[derive(Clone)]
pub struct Candidate {
    pub folder: Folder,
    pub identity: Identity,
    pub primary: bool,
    pub found: bool,
    pub duplicates: usize,
    has_credentials: bool,
}

impl Candidate {
    pub fn id(&self) -> String {
        if self.primary {
            self.folder.provider.as_str().to_owned()
        } else {
            self.folder.key()
        }
    }

    pub(crate) fn synthetic(folder: Folder, identity: Identity, found: bool) -> Self {
        Self {
            folder,
            identity,
            primary: true,
            found,
            duplicates: 0,
            has_credentials: found,
        }
    }
}

fn env_name(p: Provider) -> &'static str {
    match p {
        Provider::Claude => "CLAUDE_CONFIG_DIR",
        Provider::Codex => "CODEX_HOME",
        Provider::Antigravity => "GEMINI_HOME",
    }
}

pub fn primary_folder(logins: &Logins, p: Provider) -> Folder {
    let mut folder = Folder {
        provider: p,
        path: match p {
            Provider::Codex => logins.codex_home.clone(),
            Provider::Antigravity => logins.antigravity_dir.clone(),
            Provider::Claude => logins.claude_dir.clone(),
        },
        implicit_claude: p == Provider::Claude
            && logins.claude_json == config::home_dir().join(".claude.json"),
    };
    folder.normalize();
    folder
}

pub fn discover(manual: &[Folder]) -> Vec<Candidate> {
    let vars = crate::launch::login_environment();
    let shell = &vars[1..];
    let scan = Scan::of(&config::home_dir());
    let logins = Logins::from_env();
    Provider::ALL
        .into_iter()
        .enumerate()
        .flat_map(|(i, p)| {
            scan.discover(
                primary_folder(&logins, p),
                shell.get(i).and_then(Option::as_deref),
                manual,
                cfg!(target_os = "macos"),
            )
        })
        .collect()
}

/// How long [`recent`] shows what it found.
const RECENT: Duration = Duration::from_secs(15);
/// App homes [`recent`] remembers. An app has one; more are a test run.
const HOMES: usize = 16;

#[derive(Clone, PartialEq, Eq)]
struct EnvKey {
    home: PathBuf,
    codex_home: PathBuf,
    claude_dir: PathBuf,
    claude_json: PathBuf,
    antigravity_dir: PathBuf,
}

fn env_key() -> EnvKey {
    let home = config::home_dir();
    let logins = Logins::from_env();
    EnvKey {
        home,
        codex_home: logins.codex_home,
        claude_dir: logins.claude_dir,
        claude_json: logins.claude_json,
        antigravity_dir: logins.antigravity_dir,
    }
}

struct Found {
    at: Instant,
    manual: Vec<Folder>,
    env: EnvKey,
    logins: Arc<[Candidate]>,
}

/// One app home's last look, locked for as long as someone looks.
type Slot = Arc<Mutex<Option<Found>>>;

fn slot(base: &Paths) -> Slot {
    static SLOTS: Mutex<BTreeMap<PathBuf, Slot>> = Mutex::new(BTreeMap::new());
    let mut slots = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    if slots.len() >= HOMES && !slots.contains_key(&base.home) {
        slots.clear();
    }
    slots.entry(base.home.clone()).or_default().clone()
}

/// [`discover`], at most every 15 s for one app home, environment and choice of folders, for
/// whoever only shows the logins: the window, the tray and the page of a stopped circle. Another
/// environment or choice of folders is looked at right away, and only one thread looks at a time.
pub(crate) fn recent(base: &Paths, manual: &[Folder]) -> Arc<[Candidate]> {
    recent_with_env(base, manual, env_key(), || discover(manual))
}

/// Fresh [`discover`] for operational decisions and settings writes, also refreshing [`recent`].
pub(crate) fn fresh(base: &Paths, manual: &[Folder]) -> Arc<[Candidate]> {
    let env = env_key();
    let logins: Arc<[Candidate]> = discover(manual).into();
    let slot = slot(base);
    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Found {
        at: Instant::now(),
        manual: manual.to_vec(),
        env,
        logins: logins.clone(),
    });
    logins
}

#[cfg(test)]
fn recent_with(
    base: &Paths,
    manual: &[Folder],
    look: impl FnOnce() -> Vec<Candidate>,
) -> Arc<[Candidate]> {
    recent_with_env(base, manual, env_key(), look)
}

fn recent_with_env(
    base: &Paths,
    manual: &[Folder],
    env: EnvKey,
    look: impl FnOnce() -> Vec<Candidate>,
) -> Arc<[Candidate]> {
    let slot = slot(base);
    let mut last = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = last.as_ref() {
        if found.at.elapsed() < RECENT && found.manual == manual && found.env == env {
            return found.logins.clone();
        }
    }
    let logins: Arc<[Candidate]> = look().into();
    *last = Some(Found {
        at: Instant::now(),
        manual: manual.to_vec(),
        env,
        logins: logins.clone(),
    });
    logins
}

/// Gives [`recent`] what a [`discover`] of these folders just found.
pub(crate) fn remember(base: &Paths, manual: &[Folder], logins: Vec<Candidate>) {
    let env = env_key();
    let slot = slot(base);
    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Found {
        at: Instant::now(),
        manual: manual.to_vec(),
        env,
        logins: logins.into(),
    });
}

fn expand(home: &Path, text: &str) -> Option<PathBuf> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    for prefix in ["~/", "$HOME/", "${HOME}/"] {
        if let Some(tail) = text.strip_prefix(prefix) {
            return Some(home.join(tail));
        }
    }
    let path = PathBuf::from(text);
    path.is_absolute().then_some(path)
}

/// Read literal assignments and aliases. Shell expressions, substitutions and wrappers
/// need the person's help. The files are never evaluated by this parser.
fn rc_paths<'a>(
    home: &'a Path,
    rc: &'a [String],
    p: Provider,
) -> impl Iterator<Item = PathBuf> + 'a {
    rc.iter().flat_map(move |text| {
        text.lines()
            .filter_map(|line| {
                let line = line.trim_start();
                let name = env_name(p);
                let assignment = format!("{name}=");
                let value = if let Some(export) = line.strip_prefix("export ") {
                    export.trim_start().strip_prefix(&assignment)?
                } else if line.starts_with("alias ") {
                    let (before, value) = line.split_once(&assignment)?;
                    if !before.ends_with([' ', '\'', '"']) {
                        return None;
                    }
                    value
                } else {
                    ["set -gx ", "set -x "]
                        .iter()
                        .find_map(|prefix| line.strip_prefix(prefix))?
                        .strip_prefix(name)?
                        .strip_prefix(char::is_whitespace)?
                        .trim_start()
                };
                let value = match value.as_bytes().first().copied()? {
                    quote @ (b'\'' | b'"') => value[1..].split(char::from(quote)).next()?,
                    _ => value.split([' ', '\t', '\'', '"', ';', '|', '&']).next()?,
                };
                if value.contains(['`', '\\']) || value.contains("$(") {
                    return None;
                }
                let path = expand(home, value)?;
                (!path.to_string_lossy().contains('$')).then_some(path)
            })
            .collect::<Vec<_>>()
    })
}

/// What every agent's search looks through, read once for all of them.
struct Scan {
    home: PathBuf,
    /// The shell start files, in the order they are looked at.
    rc: Vec<String>,
    /// What is in the home folder, by name.
    entries: Vec<(String, PathBuf)>,
}

impl Scan {
    fn of(home: &Path) -> Scan {
        let rc = [
            ".zshrc",
            ".bashrc",
            ".bash_profile",
            ".profile",
            ".config/fish/config.fish",
        ];
        Scan {
            rc: rc
                .iter()
                .filter_map(|rc| std::fs::read_to_string(home.join(rc)).ok())
                .collect(),
            entries: std::fs::read_dir(home)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
                .collect(),
            home: home.to_path_buf(),
        }
    }

    fn discover(
        &self,
        primary: Folder,
        shell: Option<&str>,
        manual: &[Folder],
        keychain: bool,
    ) -> Vec<Candidate> {
        let home = self.home.as_path();
        let provider = primary.provider;
        let implicit = match provider {
            Provider::Codex => ".codex",
            Provider::Antigravity => ".gemini/antigravity-cli",
            Provider::Claude => ".claude",
        };
        let explicit = |path| Folder {
            provider,
            path,
            implicit_claude: false,
        };
        let mut folders = vec![primary];
        folders.extend(manual.iter().filter(|f| f.provider == provider).cloned());
        folders.push(Folder {
            path: home.join(implicit),
            provider,
            implicit_claude: provider == Provider::Claude,
        });
        folders.extend(shell.and_then(|value| expand(home, value)).map(explicit));
        folders.extend(rc_paths(home, &self.rc, provider).map(explicit));
        let mut siblings: Vec<_> = self
            .entries
            .iter()
            .filter(|(name, path)| name.starts_with(implicit) && path.is_dir())
            .map(|(_, path)| path.clone())
            .collect();
        siblings.sort();
        folders.extend(siblings.into_iter().map(explicit));
        if provider == Provider::Antigravity {
            let mut t3_profiles: Vec<PathBuf> =
                std::fs::read_dir(home.join(".t3/userdata/providers/antigravity"))
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|entry| entry.path().join("antigravity-acp"))
                    .collect();
            t3_profiles.sort();
            folders.extend(t3_profiles.into_iter().map(explicit));
        }

        let mut seen = HashSet::new();
        let mut candidates: Vec<Candidate> = Vec::new();
        for (i, mut folder) in folders.into_iter().enumerate() {
            folder.normalize();
            let paths = Logins::for_folder(&folder, keychain);
            let has_credentials = paths.has_credential_source(provider);
            let found = has_credentials || paths.has_identity_marker(provider);
            let primary = i == 0;
            let manual = manual.contains(&folder);
            if !found && !primary && !manual {
                continue;
            }
            let canonical = folder
                .path
                .canonicalize()
                .unwrap_or_else(|_| folder.path.clone());
            if !seen.insert(canonical) {
                continue;
            }
            let identity = paths.finder_identity(provider);
            if let Some(other) = candidates.iter_mut().find(|c| {
                c.has_credentials == has_credentials && identity.same_account(&c.identity)
            }) {
                other.duplicates += 1;
                continue;
            }
            candidates.push(Candidate {
                folder,
                identity,
                primary,
                found,
                duplicates: 0,
                has_credentials,
            });
        }
        candidates
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn discover_in(
        home: &Path,
        primary: Folder,
        shell: Option<&str>,
        manual: &[Folder],
        keychain: bool,
    ) -> Vec<Candidate> {
        Scan::of(home).discover(primary, shell, manual, keychain)
    }

    #[test]
    fn a_recent_look_is_shared_until_the_folders_change() {
        let dir = tempfile::tempdir().unwrap();
        let base = Paths {
            home: dir.path().to_path_buf(),
        };
        let folder = |name: &str| Folder {
            provider: Provider::Codex,
            path: dir.path().join(name),
            implicit_claude: false,
        };
        let login = |name: &str| Candidate::synthetic(folder(name), Identity::default(), true);
        let looks = std::cell::Cell::new(0);
        let see = |manual: &[Folder]| {
            let found = recent_with(&base, manual, || {
                looks.set(looks.get() + 1);
                vec![login(&format!("look-{}", looks.get()))]
            });
            found[0].folder.label()
        };
        assert_eq!(see(&[]), "look-1");
        assert_eq!(
            see(&[]),
            "look-1",
            "the window, the tray and the circle share it"
        );
        assert_eq!(
            see(&[folder("added")]),
            "look-2",
            "another choice of folders"
        );
        remember(&base, &[], vec![login("just-added")]);
        assert_eq!(see(&[]), "just-added");
        // After 15 s it looks again.
        let slot = slot(&base);
        slot.lock().unwrap().as_mut().unwrap().at -= RECENT;
        assert_eq!(see(&[]), "look-3");
    }
    use serde_json::json;

    fn claude_marker(dir: &Path, email: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join(".claude.json"),
            json!({"oauthAccount": {"emailAddress": email, "planDisplayName": "Pro"}}).to_string(),
        )
        .unwrap();
    }

    #[test]
    fn finds_literal_paths_and_deduplicates_account_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let env = home.join("env");
        let sibling = home.join(".claude-work");
        let shell = home.join("from shell");
        let alias = home.join("from alias");
        let manual = home.join("manual");
        let default = home.join(".claude");
        std::fs::create_dir_all(home.join(".claude-cache")).unwrap();
        claude_marker(&env, "ada@example.invalid");
        claude_marker(&sibling, "ADA@example.invalid");
        claude_marker(&shell, "shell@example.invalid");
        claude_marker(&alias, "alias@example.invalid");
        claude_marker(&manual, "manual@example.invalid");
        claude_marker(home, "default@example.invalid");
        std::fs::write(
            home.join(".zshrc"),
            "alias work='CLAUDE_CONFIG_DIR=\"$HOME/from alias\" claude'\nexport CLAUDE_CONFIG_DIR=$(touch should-not-run)\n",
        )
        .unwrap();
        let folder = |path| Folder {
            provider: Provider::Claude,
            path,
            implicit_claude: false,
        };
        let found = discover_in(
            home,
            folder(env.clone()),
            shell.to_str(),
            &[folder(manual.clone())],
            false,
        );
        assert_eq!(
            found
                .iter()
                .map(|c| c.folder.path.as_path())
                .collect::<Vec<_>>(),
            [&env, &manual, &default, &shell, &alias]
        );
        assert!(found[0].primary);
        assert_eq!(found[0].duplicates, 1);
        assert_eq!(found[0].identity.plan.as_deref(), Some("Claude Pro"));
        assert!(!home.join("should-not-run").exists());
    }

    #[test]
    fn signed_out_defaults_do_not_hide_other_login_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let work = home.join(".claude-work");
        claude_marker(home, "ada@fixture");
        claude_marker(&work, "ada@fixture");
        std::fs::write(
            work.join(".credentials.json"),
            json!({"claudeAiOauth": {"accessToken": "fixture-login"}}).to_string(),
        )
        .unwrap();
        let primary = Folder {
            provider: Provider::Claude,
            path: home.join(".claude"),
            implicit_claude: true,
        };
        let found = discover_in(home, primary, None, &[], false);
        assert!(found.iter().any(|c| !c.primary && c.folder.path == work));
    }

    #[test]
    fn finds_codex_by_marker_even_when_it_has_no_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let primary = Folder {
            provider: Provider::Codex,
            path: home.join(".codex"),
            implicit_claude: false,
        };
        let extra = home.join(".codex-work");
        std::fs::create_dir_all(&extra).unwrap();
        std::fs::write(extra.join("auth.json"), "{}").unwrap();
        std::fs::write(home.join(".profile"), "export CODEX_HOME=~/other\n").unwrap();
        std::fs::create_dir_all(home.join("other")).unwrap();
        std::fs::write(home.join("other/auth.json"), "{}").unwrap();
        let found = discover_in(home, primary, None, &[], false);
        assert_eq!(found.len(), 3);
        assert!(!found[0].found);
        assert_eq!(found[2].folder.path, extra);
        assert!(found[2].identity.is_empty());
    }

    /// A Codex login as `codex login` writes it, for a seat of the ChatGPT workspace `workspace`.
    fn codex_login(dir: &Path, workspace: &str, user: Option<&str>, email: &str) {
        use base64::Engine as _;
        let b64 = |v: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v);
        let mut auth = json!({"chatgpt_plan_type": "team", "chatgpt_account_id": workspace});
        if let Some(user) = user {
            auth["chatgpt_user_id"] = json!(user);
        }
        let claims = json!({"email": email, "https://api.openai.com/auth": auth});
        let id_token = format!(
            "{}.{}.fixture",
            b64(b"{}"),
            b64(claims.to_string().as_bytes())
        );
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("auth.json"),
            json!({"tokens": {"id_token": id_token, "access_token": "fixture", "account_id": workspace}})
                .to_string(),
        )
        .unwrap();
    }

    #[test]
    fn two_seats_of_one_chatgpt_workspace_are_two_logins() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let primary = Folder {
            provider: Provider::Codex,
            path: home.join(".codex"),
            implicit_claude: false,
        };
        codex_login(&primary.path, "ws-team", Some("user-ada"), "ada@fixture");
        // A colleague's seat in the same workspace, with and without a user id in the token.
        codex_login(
            &home.join(".codex-colleague"),
            "ws-team",
            Some("user-bo"),
            "bo@fixture",
        );
        codex_login(&home.join(".codex-old"), "ws-team", None, "cy@fixture");
        // The same seat again, as a copy or a second home of one person.
        codex_login(
            &home.join(".codex-copy"),
            "ws-team",
            Some("user-ada"),
            "ada@fixture",
        );
        let found = discover_in(home, primary, None, &[], false);
        let names: Vec<_> = found.iter().map(|c| c.folder.label()).collect();
        assert_eq!(names, [".codex", ".codex-colleague", ".codex-old"]);
        assert_eq!(found[0].duplicates, 1);

        // Adding the colleague's folder by hand lists it rather than "already listed".
        let manual = Folder::manual(
            Provider::Codex,
            &home.join(".codex-colleague").to_string_lossy(),
        )
        .unwrap();
        let found = discover_in(
            home,
            found[0].folder.clone(),
            None,
            std::slice::from_ref(&manual),
            false,
        );
        assert!(found.iter().any(|c| c.folder == manual && !c.primary));
    }

    #[test]
    fn antigravity_t3_profile_deduplicates_matching_email_and_keeps_distinct_account() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let primary_dir = home.join(".gemini/antigravity-cli");
        let same_t3 = home.join(".t3/userdata/providers/antigravity/prof-a/antigravity-acp");
        let other_t3 = home.join(".t3/userdata/providers/antigravity/prof-b/antigravity-acp");
        for (dir, email) in [
            (&primary_dir, "Ada@Example.Invalid"),
            (&same_t3, "ada@example.invalid"),
            (&other_t3, "bob@example.invalid"),
        ] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(
                dir.join("antigravity-oauth-token"),
                json!({
                    "auth_method": "consumer",
                    "id_token_email": email,
                    "token": {"access_token": "tok", "expiry": "2099-01-01T00:00:00Z"}
                })
                .to_string(),
            )
            .unwrap();
        }
        let primary = Folder {
            provider: Provider::Antigravity,
            path: primary_dir,
            implicit_claude: false,
        };
        let manual_same = Folder {
            provider: Provider::Antigravity,
            path: same_t3,
            implicit_claude: false,
        };
        let found = discover_in(home, primary, None, &[manual_same], false);
        assert_eq!(found.len(), 2);
        assert!(found[0].primary);
        assert_eq!(found[0].duplicates, 1);
        assert!(!found[1].primary);
        assert_eq!(found[1].folder.path, other_t3);
    }

    #[test]
    fn recent_cache_invalidates_when_environment_roots_change() {
        let dir = tempfile::tempdir().unwrap();
        let base = Paths {
            home: dir.path().to_path_buf(),
        };
        let env_a = EnvKey {
            home: dir.path().join("home-a"),
            codex_home: dir.path().join("home-a/.codex"),
            claude_dir: dir.path().join("home-a/.claude"),
            claude_json: dir.path().join("home-a/.claude.json"),
            antigravity_dir: dir.path().join("home-a/.gemini/antigravity-cli"),
        };
        let mut env_b = env_a.clone();
        env_b.codex_home = dir.path().join("home-b/.codex");
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let look = || {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Vec::new()
        };
        let _ = recent_with_env(&base, &[], env_a.clone(), look);
        let _ = recent_with_env(&base, &[], env_a.clone(), look);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        let _ = recent_with_env(&base, &[], env_b, look);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }
}
