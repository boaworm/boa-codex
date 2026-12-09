//! boa-codex: `/skills-claude`, best-effort use of skills written for Claude Code.
//!
//! Codex has its own skill folders and does not read `.claude`. This looks in
//! `~/.claude/skills` and `<project>/.claude/skills` only when the user asks and has said yes
//! to reading them, lists what is there, and lets the user pick one. Nothing is copied or
//! installed. The skill's own folder is made readable for the session and the composer gets a
//! line telling the model to read its `SKILL.md`, so the user sees what is sent.
//!
//! The files are read by Codex itself, and are not trusted: sizes are capped, folders that
//! are symbolic links are skipped (a link could lead anywhere), and names and descriptions are
//! cleaned before they are shown.

use std::path::Path;
use std::path::PathBuf;

const MAX_SKILLS: usize = 200;
const MAX_HEAD_BYTES: usize = 8 * 1024;
const MAX_DESCRIPTION_CHARS: usize = 160;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClaudeSkill {
    pub(crate) name: String,
    pub(crate) description: String,
    /// The skill's folder, with symbolic links resolved.
    pub(crate) dir: PathBuf,
}

/// Where Claude Code keeps skills: the user's, then the project's.
pub(crate) fn skill_roots(home: Option<&Path>, cwd: Option<&Path>) -> Vec<PathBuf> {
    home.into_iter()
        .map(|home| home.join(".claude").join("skills"))
        .chain(cwd.map(|cwd| cwd.join(".claude").join("skills")))
        .collect()
}

/// Every skill folder (a folder with a `SKILL.md`) directly under `roots`, sorted by name.
pub(crate) fn scan(roots: &[PathBuf]) -> Vec<ClaudeSkill> {
    let mut found = Vec::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            if found.len() >= MAX_SKILLS {
                break;
            }
            let path = entry.path();
            // A link, or anything that is not a plain folder, is skipped.
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !metadata.is_dir() {
                continue;
            }
            let skill_file = path.join("SKILL.md");
            match std::fs::symlink_metadata(&skill_file) {
                Ok(file) if file.is_file() => {}
                _ => continue,
            }
            let Ok(dir) = path.canonicalize() else {
                continue;
            };
            let head = read_head(&skill_file);
            let folder = entry.file_name().to_string_lossy().into_owned();
            let (name, description) = parse_frontmatter(&head);
            found.push(ClaudeSkill {
                name: clean(&name.unwrap_or(folder), 64),
                description: clean(&description.unwrap_or_default(), MAX_DESCRIPTION_CHARS),
                dir,
            });
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.dir.cmp(&b.dir)));
    found
}

fn read_head(path: &Path) -> String {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(path) else {
        return String::new();
    };
    let mut bytes = Vec::new();
    let _ = file.take(MAX_HEAD_BYTES as u64).read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `name` and `description` from a leading `---` block. Best effort: a value may be quoted,
/// or continued on indented lines (`description: >`), and only plain `key: value` lines are
/// understood.
pub(crate) fn parse_frontmatter(text: &str) -> (Option<String>, Option<String>) {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (None, None);
    }
    let mut name = None;
    let mut description: Option<String> = None;
    let mut in_description = false;
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        if in_description && (line.starts_with(' ') || line.starts_with('\t')) {
            if let Some(description) = description.as_mut() {
                description.push(' ');
                description.push_str(line.trim());
            }
            continue;
        }
        in_description = false;
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "name" => name = Some(unquote(value)),
            "description" => {
                in_description = true;
                description = Some(match value {
                    ">" | "|" | ">-" | "|-" => String::new(),
                    value => unquote(value),
                });
            }
            _ => {}
        }
    }
    (
        name.filter(|name| !name.is_empty()),
        description.map(|d| d.trim().to_string()).filter(|d| !d.is_empty()),
    )
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    for quote in ['"', '\''] {
        if let Some(inner) = value
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
        {
            return inner.to_string();
        }
    }
    value.to_string()
}

/// One line of printable text, at most `max` characters: file content is not trusted, and a
/// control character could redraw the screen.
fn clean(text: &str, max: usize) -> String {
    let one_line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let one_line = one_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        return one_line;
    }
    let mut cut: String = one_line.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// What goes into the composer when a skill is chosen. Names the folder, so the model reads
/// the skill itself with ordinary commands, and ends where the user types the task.
pub(crate) fn composer_text(skill: &ClaudeSkill) -> String {
    format!(
        "Use the Claude skill \"{}\": read {} first and follow it as well as you can \
         (it was written for Claude, so tool names may differ). My task: ",
        skill.name,
        skill.dir.join("SKILL.md").display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, file: &str, text: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(file), text).unwrap();
    }

    #[test]
    fn frontmatter_name_and_description_are_read() {
        assert_eq!(
            parse_frontmatter("---\nname: foo\ndescription: \"Does a thing\"\n---\nBody"),
            (Some("foo".to_string()), Some("Does a thing".to_string()))
        );
    }

    #[test]
    fn a_folded_description_is_joined() {
        let text = "---\nname: foo\ndescription: >\n  First part\n  second part\nother: x\n---\n";
        assert_eq!(
            parse_frontmatter(text),
            (Some("foo".to_string()), Some("First part second part".to_string()))
        );
    }

    #[test]
    fn no_frontmatter_gives_nothing() {
        assert_eq!(parse_frontmatter("# Title\nname: x\n"), (None, None));
    }

    #[test]
    fn scan_lists_skill_folders_and_skips_links_and_other_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("skills");
        write(&root.join("b-skill"), "SKILL.md", "---\nname: Bee\ndescription: B\n---\n");
        write(&root.join("a-skill"), "SKILL.md", "no frontmatter");
        write(&root.join("empty"), "README.md", "not a skill");
        std::fs::write(root.join("loose.md"), "").unwrap();
        #[cfg(unix)]
        {
            let elsewhere = tmp.path().join("elsewhere");
            write(&elsewhere, "SKILL.md", "---\nname: Linked\n---\n");
            std::os::unix::fs::symlink(&elsewhere, root.join("linked")).unwrap();
        }
        let found = scan(&[root, tmp.path().join("missing")]);
        let names: Vec<_> = found.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["Bee", "a-skill"]);
        assert_eq!(found[0].description, "B");
        assert_eq!(found[1].description, "");
    }

    #[test]
    fn text_from_files_is_one_clean_line() {
        assert_eq!(clean("a\u{1b}[2Jb\nc", 64), "a [2Jb c");
        assert_eq!(clean(&"x".repeat(300), 10).chars().count(), 10);
    }

    #[test]
    fn roots_are_the_users_then_the_projects() {
        assert_eq!(
            skill_roots(Some(Path::new("/h")), Some(Path::new("/p"))),
            vec![
                PathBuf::from("/h/.claude/skills"),
                PathBuf::from("/p/.claude/skills")
            ]
        );
    }

    #[test]
    fn composer_text_names_the_skill_file() {
        let skill = ClaudeSkill {
            name: "foo".to_string(),
            description: String::new(),
            dir: PathBuf::from("/h/.claude/skills/foo"),
        };
        assert!(composer_text(&skill).contains("/h/.claude/skills/foo/SKILL.md"));
    }
}
