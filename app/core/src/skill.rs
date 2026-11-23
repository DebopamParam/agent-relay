//! The Agent Skill `agent-relay-account`, from `skills/agent-relay-account/` in the
//! repository, built into the app and `relay`. They keep a copy in the app's own folder
//! (`<app home>/skills/agent-relay-account/`), refreshed to this version on start, and the
//! prompt the person gives their coding agent names that path. Nothing is written into an
//! agent's folders, and the gateway does not serve it. It teaches a coding agent to add the
//! relay as a separate account in the person's app with `relay account`; it holds no
//! secret: no key, address or invite.

use crate::config::Paths;
use std::path::{Path, PathBuf};

/// The skill's name, and its folder's.
pub const NAME: &str = "agent-relay-account";

/// Every file of the skill, `SKILL.md` first, by its path inside the skill's folder.
pub const FILES: &[(&str, &str)] = &[
    (
        "SKILL.md",
        include_str!("../../../skills/agent-relay-account/SKILL.md"),
    ),
    (
        "references/t3code.md",
        include_str!("../../../skills/agent-relay-account/references/t3code.md"),
    ),
    (
        "references/herdr.md",
        include_str!("../../../skills/agent-relay-account/references/herdr.md"),
    ),
    (
        "references/conductor.md",
        include_str!("../../../skills/agent-relay-account/references/conductor.md"),
    ),
    (
        "references/zed.md",
        include_str!("../../../skills/agent-relay-account/references/zed.md"),
    ),
    (
        "references/vscode.md",
        include_str!("../../../skills/agent-relay-account/references/vscode.md"),
    ),
    (
        "references/shell.md",
        include_str!("../../../skills/agent-relay-account/references/shell.md"),
    ),
];

/// A file of the skill by its path (`SKILL.md`, `references/t3code.md`).
pub fn file(path: &str) -> Option<&'static str> {
    FILES.iter().find(|(p, _)| *p == path).map(|(_, t)| *t)
}

/// The skill's folder in the app's home.
pub fn dir(paths: &Paths) -> PathBuf {
    paths.home.join("skills").join(NAME)
}

/// Makes the copy in the app's home match this version: writes each file that differs and
/// removes files of an older version from the skill's own folder, nothing outside it.
/// Returns the folder.
pub fn ensure(paths: &Paths) -> std::io::Result<PathBuf> {
    let dir = dir(paths);
    for (rel, text) in FILES {
        let path = dir.join(rel);
        if std::fs::read(&path).ok().as_deref() == Some(text.as_bytes()) {
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, text)?;
    }
    for old in files_in(&dir) {
        if !FILES.iter().any(|(rel, _)| Path::new(rel) == old) {
            std::fs::remove_file(dir.join(old))?;
        }
    }
    Ok(dir)
}

/// Every file under `dir`, relative to it.
fn files_in(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(rel) = p.strip_prefix(dir) {
                out.push(rel.to_path_buf());
            }
        }
    }
    out
}

/// The whole skill as one text, for an agent that cannot read files: `SKILL.md`, then each
/// reference under its path.
pub fn text() -> String {
    let mut out = FILES[0].1.trim_end().to_string();
    out.push_str("\n\nThe references above follow, each under its path.\n");
    for (rel, body) in &FILES[1..] {
        out.push_str(&format!("\n===== {rel} =====\n\n{}\n", body.trim_end()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_copy_in_the_app_home_matches_this_version_and_stays_in_its_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: tmp.path().join("app"),
        };
        let skills = paths.home.join("skills");
        std::fs::create_dir_all(skills.join("other")).unwrap();
        std::fs::write(skills.join("other/SKILL.md"), "keep").unwrap();
        let got = ensure(&paths).unwrap();
        assert_eq!(got, dir(&paths));
        for (rel, text) in FILES {
            assert_eq!(std::fs::read_to_string(got.join(rel)).unwrap(), *text);
        }
        // An older version: a changed file and one this version no longer has.
        std::fs::write(got.join("SKILL.md"), "old").unwrap();
        std::fs::write(got.join("references/gone.md"), "old").unwrap();
        ensure(&paths).unwrap();
        assert_eq!(
            std::fs::read_to_string(got.join("SKILL.md")).unwrap(),
            FILES[0].1
        );
        assert!(!got.join("references/gone.md").exists());
        assert_eq!(
            std::fs::read_to_string(skills.join("other/SKILL.md")).unwrap(),
            "keep"
        );
        let t = text();
        assert!(t.starts_with("---\nname: agent-relay-account\n"));
        assert!(FILES[1..]
            .iter()
            .all(|(rel, _)| t.contains(&format!("===== {rel} ====="))));
    }

    /// Every file in the skill's folder is embedded, and nothing else.
    #[test]
    fn every_file_is_embedded() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../skills")
            .join(NAME);
        let mut on_disk = Vec::new();
        let mut stack = vec![dir.clone()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    let rel = p
                        .strip_prefix(&dir)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    on_disk.push(rel);
                }
            }
        }
        on_disk.sort();
        let mut listed: Vec<String> = FILES.iter().map(|(p, _)| p.to_string()).collect();
        listed.sort();
        assert_eq!(on_disk, listed);
    }

    /// Agent Skills format: frontmatter with this name and a description, and every
    /// reference the skill names exists.
    #[test]
    fn the_skill_is_well_formed() {
        let skill = file("SKILL.md").unwrap();
        let front = skill
            .strip_prefix("---\n")
            .and_then(|s| s.split_once("\n---\n"))
            .map(|(f, _)| f)
            .expect("frontmatter");
        assert!(front.lines().any(|l| l == format!("name: {NAME}")));
        let desc = front
            .lines()
            .find_map(|l| l.strip_prefix("description: "))
            .expect("description");
        assert!(!desc.is_empty() && desc.len() <= 1024);
        for (path, _) in &FILES[1..] {
            assert!(
                skill.contains(&format!("`{path}`")),
                "{path} is not named in SKILL.md"
            );
        }
    }
}
