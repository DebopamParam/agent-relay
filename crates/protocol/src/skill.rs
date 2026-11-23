//! The Agent Skill `agent-relay-account`, from `skills/agent-relay-account/` in the
//! repository. One source for both copies: `relay skill install` writes it into an agent's
//! skills folder, and the gateway serves it at `/get/skill` (and its references under it).
//! It teaches a coding agent to add the relay as a separate account in the person's app
//! with `relay account`. It holds no secret: no key, address or invite.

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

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
