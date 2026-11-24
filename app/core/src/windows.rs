//! Windows: private files by access list, and the `relay` command on the person's PATH.
//!
//! No Win32 calls (the workspace forbids `unsafe`) and no new crate: the tools Windows ships
//! in `System32` do the work, called by their full path with arguments (never a shell line).
//!
//! - **Private files.** Where Linux and macOS use mode 700 and 600, a folder or file gets an
//!   access list of its own (`icacls /inheritance:r /grant:r`): the person (by SID, from
//!   `whoami /user`), SYSTEM and Administrators, as root can read a mode-600 file. Files
//!   made later in a folder treated so inherit it.
//! - **The `relay` command.** The app adds the folder that holds `relay.exe` to the person's
//!   own `Path` (`HKCU\Environment`), with no administrator, and tells running programs
//!   (Explorer, so new terminals) with a `WM_SETTINGCHANGE`. PowerShell does both, with .NET's
//!   registry API: the value as stored (`%USERPROFILE%` not expanded, its type kept), and as
//!   Unicode (`reg.exe` prints in the console's code page, which would garble a folder named
//!   in another script). The value comes back as base64 of UTF-8 and goes in through an
//!   environment variable of the PowerShell process; the scripts are fixed text.
//!
//! The text handling (what PowerShell and `whoami` print, a `Path` with an entry added or
//! removed) is plain functions, tested on every system.

use std::path::Path;

/// `S-1-5-21-…` from `whoami /user /fo csv /nh` (`"host\name","S-1-5-21-…"`).
pub fn parse_sid(out: &str) -> Option<String> {
    out.split(',')
        .map(|f| f.trim().trim_matches('"'))
        .find(|f| f.starts_with("S-1-") && f[4..].chars().all(|c| c.is_ascii_digit() || c == '-'))
        .map(String::from)
}

/// The access list entries for a private folder (`inherit`) or file: the person, SYSTEM and
/// Administrators, full control.
pub fn grants(sid: &str, inherit: bool) -> Vec<String> {
    let flags = if inherit { "(OI)(CI)F" } else { "F" };
    [sid, "S-1-5-18", "S-1-5-32-544"]
        .iter()
        .map(|s| format!("*{s}:{flags}"))
        .collect()
}

/// A `Path` value's entries, without empty ones.
fn entries(path: &str) -> impl Iterator<Item = &str> {
    path.split(';').filter(|e| !e.trim().is_empty())
}

fn same_dir(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.trim().trim_end_matches(['\\', '/']).to_lowercase();
    norm(a) == norm(b)
}

/// `path` with `dir` added at the end, or None when it is there already.
pub fn path_with(path: &str, dir: &str) -> Option<String> {
    if entries(path).any(|e| same_dir(e, dir)) {
        return None;
    }
    let mut out: Vec<&str> = entries(path).collect();
    out.push(dir);
    Some(out.join(";"))
}

/// `path` without `dir`, or None when it is not there.
pub fn path_without(path: &str, dir: &str) -> Option<String> {
    if !entries(path).any(|e| same_dir(e, dir)) {
        return None;
    }
    Some(
        entries(path)
            .filter(|e| !same_dir(e, dir))
            .collect::<Vec<_>>()
            .join(";"),
    )
}

/// Whether `path` lists `dir`.
pub fn path_has(path: &str, dir: &str) -> bool {
    entries(path).any(|e| same_dir(e, dir))
}

/// The registry type and value [`READ_PATH`] prints: `ExpandString` or `String` on one line,
/// the value as base64 of UTF-8 on the next. None: no `Path` value yet (or not a string).
pub fn parse_path_value(out: &str) -> Option<(String, String)> {
    use base64::Engine as _;
    let mut lines = out.lines().map(str::trim);
    let kind = lines.next()?;
    if kind != "ExpandString" && kind != "String" {
        return None;
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(lines.next().unwrap_or(""))
        .ok()?;
    Some((String::from_utf8(raw).ok()?, kind.to_string()))
}

/// Prints the person's `Path` for [`parse_path_value`]: its type, then its value as stored.
pub const READ_PATH: &str = "$k = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment'); \
    if ($k -and $k.GetValueNames() -contains 'Path') { $k.GetValueKind('Path').ToString(); \
    [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($k.GetValue('Path', '', 'DoNotExpandEnvironmentNames'))) }";

/// Sets the person's `Path` to `$env:AGENT_RELAY_PATH` with the type in
/// `$env:AGENT_RELAY_PATH_KIND`, then announces the change (`WM_SETTINGCHANGE`, which
/// `SetEnvironmentVariable` sends) by setting and clearing a variable of its own.
pub const WRITE_PATH: &str = "$k = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment'); \
    $k.SetValue('Path', $env:AGENT_RELAY_PATH, [Microsoft.Win32.RegistryValueKind]$env:AGENT_RELAY_PATH_KIND); $k.Close(); \
    [Environment]::SetEnvironmentVariable('AGENT_RELAY_PATH_CHANGED', '1', 'User'); \
    [Environment]::SetEnvironmentVariable('AGENT_RELAY_PATH_CHANGED', $null, 'User')";

#[cfg(windows)]
pub use sys::*;

#[cfg(windows)]
mod sys {
    use super::*;
    use std::io;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::sync::{Mutex, OnceLock};

    /// `CREATE_NO_WINDOW`: a console program started by the app (which has no console) would
    /// otherwise flash a window.
    pub const NO_WINDOW: u32 = 0x0800_0000;

    /// A program in `System32`, by its full path, started without a window.
    fn system32(exe: &str) -> Command {
        use std::os::windows::process::CommandExt as _;
        let root = std::env::var_os("SystemRoot")
            .filter(|r| !r.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let mut cmd = Command::new(root.join("System32").join(exe));
        cmd.creation_flags(NO_WINDOW);
        cmd
    }

    fn run(cmd: &mut Command) -> io::Result<String> {
        let out = cmd
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .output()?;
        if !out.status.success() {
            let why = String::from_utf8_lossy(&out.stderr);
            let why = if why.trim().is_empty() {
                String::from_utf8_lossy(&out.stdout).into_owned()
            } else {
                why.into_owned()
            };
            return Err(io::Error::other(why.trim().to_string()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// The person's SID, asked once.
    fn sid() -> io::Result<String> {
        static SID: OnceLock<Option<String>> = OnceLock::new();
        SID.get_or_init(|| {
            run(system32("whoami.exe").args(["/user", "/fo", "csv", "/nh"]))
                .ok()
                .and_then(|o| parse_sid(&o))
        })
        .clone()
        .ok_or_else(|| io::Error::other("cannot tell this account's SID (whoami)"))
    }

    /// Folders given a private access list in this process: what is made in them inherits it.
    static PRIVATE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// Whether `dir` is, or is inside, a folder this process made private.
    pub fn is_private(dir: &Path) -> bool {
        let done = PRIVATE.lock().unwrap_or_else(|e| e.into_inner());
        done.iter().any(|d| dir.starts_with(d))
    }

    /// Gives `path` an access list of its own: the person, SYSTEM and Administrators; for a
    /// folder, inherited by what is made in it (also what is in it now).
    pub fn restrict(path: &Path, folder: bool) -> io::Result<()> {
        let mut cmd = system32("icacls.exe");
        cmd.arg(path).args(["/inheritance:r", "/grant:r"]);
        cmd.args(grants(&sid()?, folder));
        cmd.arg("/Q");
        run(&mut cmd).map(|_| ()).map_err(|e| {
            io::Error::other(format!("cannot make {} private: {e}", path.display()))
        })?;
        if folder {
            PRIVATE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(path.to_path_buf());
        }
        Ok(())
    }

    /// Windows PowerShell with a fixed script.
    fn powershell(script: &str) -> Command {
        let mut cmd = system32(r"WindowsPowerShell\v1.0\powershell.exe");
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ]);
        cmd
    }

    /// The person's own `Path` as stored, and its registry type; None when it has none.
    pub fn user_path() -> io::Result<Option<(String, String)>> {
        Ok(parse_path_value(&run(&mut powershell(READ_PATH))?))
    }

    /// Stores `value` as the person's `Path` and tells running programs, so a terminal opened
    /// from now on sees it.
    fn set_user_path(value: &str, kind: &str) -> io::Result<()> {
        run(powershell(WRITE_PATH)
            .env("AGENT_RELAY_PATH", value)
            .env("AGENT_RELAY_PATH_KIND", kind))
        .map(|_| ())
    }

    /// Adds `dir` to the person's `Path`. Ok(false): it was there already.
    pub fn add_to_path(dir: &Path) -> io::Result<bool> {
        let dir = dir.to_string_lossy();
        let (old, kind) = user_path()?.unwrap_or_else(|| (String::new(), "ExpandString".into()));
        let Some(new) = path_with(&old, &dir) else {
            return Ok(false);
        };
        set_user_path(&new, &kind)?;
        Ok(true)
    }

    /// Removes `dir` from the person's `Path`. Ok(false): it was not there.
    pub fn remove_from_path(dir: &Path) -> io::Result<bool> {
        let dir = dir.to_string_lossy();
        let Some((old, kind)) = user_path()? else {
            return Ok(false);
        };
        let Some(new) = path_without(&old, &dir) else {
            return Ok(false);
        };
        set_user_path(&new, &kind)?;
        Ok(true)
    }

    /// Whether the person's `Path` lists `dir` (the registry, not this process's copy).
    pub fn on_user_path(dir: &Path) -> bool {
        matches!(user_path(), Ok(Some((p, _))) if path_has(&p, &dir.to_string_lossy()))
    }

    /// Ends `pid` and the programs it started (`taskkill /T /F`): an agent's `.cmd` shim
    /// runs `node` as a child, which `Child::kill` alone would leave running.
    pub fn kill_tree(pid: u32) {
        let _ = system32("taskkill.exe")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Whether `path` is in a folder whose access list this process already made private.
#[cfg(not(windows))]
pub fn is_private(_dir: &Path) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sid_comes_from_whoami() {
        assert_eq!(
            parse_sid("\"desk\\sam\",\"S-1-5-21-1004336348-1177238915-682003330-1001\"\r\n")
                .as_deref(),
            Some("S-1-5-21-1004336348-1177238915-682003330-1001")
        );
        assert_eq!(parse_sid("\"desk\\sam\",\"nope\""), None);
        assert_eq!(parse_sid(""), None);
        assert_eq!(
            grants("S-1-5-21-1", true),
            vec![
                "*S-1-5-21-1:(OI)(CI)F",
                "*S-1-5-18:(OI)(CI)F",
                "*S-1-5-32-544:(OI)(CI)F"
            ]
        );
        assert_eq!(grants("S-1-5-21-1", false)[0], "*S-1-5-21-1:F");
    }

    #[test]
    fn the_path_value_comes_from_powershell() {
        use base64::Engine as _;
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let value = r"%USERPROFILE%\AppData\Local\Microsoft\WindowsApps;C:\Users\José\bin";
        assert_eq!(
            parse_path_value(&format!("ExpandString\r\n{}\r\n", b64(value))),
            Some((value.into(), "ExpandString".into()))
        );
        assert_eq!(
            parse_path_value(&format!("String\n{}\n", b64(r"C:\a"))),
            Some((r"C:\a".into(), "String".into()))
        );
        assert_eq!(
            parse_path_value("ExpandString\r\n\r\n"),
            Some((String::new(), "ExpandString".into()))
        );
        // No Path value yet, or one that is not text: nothing to keep.
        assert_eq!(parse_path_value(""), None);
        assert_eq!(parse_path_value("Binary\r\nAAEC\r\n"), None);
        assert_eq!(parse_path_value("String\r\n%%%\r\n"), None);
    }

    #[test]
    fn a_path_entry_is_added_once_and_removed() {
        let bin = r"C:\Users\Sam\AppData\Local\Agent Relay\bin";
        assert_eq!(path_with("", bin).as_deref(), Some(bin));
        let p = path_with(r"C:\Tools;%USERPROFILE%\x;", bin).unwrap();
        assert_eq!(p, format!(r"C:\Tools;%USERPROFILE%\x;{bin}"));
        assert!(path_has(&p, bin));
        // Already there, in another case or with a trailing backslash: nothing to add.
        assert_eq!(path_with(&p, &bin.to_uppercase()), None);
        assert_eq!(path_with(&p, &format!("{bin}\\")), None);
        assert_eq!(
            path_without(&p, &format!("{bin}\\")).as_deref(),
            Some(r"C:\Tools;%USERPROFILE%\x")
        );
        assert_eq!(path_without(r"C:\Tools", bin), None);
        assert!(!path_has(
            r"C:\Tools;C:\Users\Sam\AppData\Local\Agent Relay",
            bin
        ));
    }
}
