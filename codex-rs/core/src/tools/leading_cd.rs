//! boa-codex: `cd <dir> && <command>` becomes `<command>` run in `<dir>`.
//!
//! Models change directory with a `cd` in front of the command. That is the same as the
//! tool's `workdir`, but it turns a plain `cargo build` into a script that the approval
//! prompt can only remember word for word. Moving the directory out of the script keeps
//! the command plain, and the directory is part of what an approval covers.

use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

use codex_protocol::cwd_confinement;
use serde_json::Value;

use crate::session::turn_context::TurnEnvironment;

/// How many `cd a && cd b && ...` links are folded into the working directory.
const MAX_LINKS: usize = 4;

/// Returns the tool call arguments with a leading `cd` moved into `workdir`, or `None`
/// when there is nothing to move or the directory is not one Codex can vouch for.
pub(crate) fn rewrite_leading_cd(arguments: &str, environment: &TurnEnvironment) -> Option<String> {
    cwd_confinement::active()?;
    let launch_dir = environment.cwd().to_abs_path().ok()?;
    let mut arguments: Value = serde_json::from_str(arguments).ok()?;
    let object = arguments.as_object_mut()?;
    let mut command = object.get("cmd")?.as_str()?.to_string();
    let mut dir = match object.get("workdir").and_then(Value::as_str) {
        Some(workdir) if !workdir.is_empty() => launch_dir.as_path().join(workdir),
        _ => launch_dir.as_path().to_path_buf(),
    };

    let mut moved = false;
    for _ in 0..MAX_LINKS {
        let Some((target, rest)) = split_leading_cd(&command) else {
            break;
        };
        let next = dir.join(&target);
        if !is_inside(&next, launch_dir.as_path()) || !next.is_dir() {
            break;
        }
        dir = next;
        command = rest.to_string();
        moved = true;
    }
    if !moved {
        return None;
    }
    object.insert("cmd".to_string(), Value::String(command));
    object.insert(
        "workdir".to_string(),
        Value::String(dir.to_string_lossy().into_owned()),
    );
    serde_json::to_string(&arguments).ok()
}

/// Inside `root`, going down only: no `..` anywhere, so no lexical tricks.
fn is_inside(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
        && !path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
}

/// Splits `cd <literal path> && <rest>`. Anything the shell would expand or interpret
/// (variables, `~`, globs, substitutions, options) is left alone.
fn split_leading_cd(command: &str) -> Option<(PathBuf, &str)> {
    let rest = command.trim_start().strip_prefix("cd")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim_start();
    let (target, rest) = match rest.chars().next()? {
        quote @ ('\'' | '"') => {
            let inner = &rest[1..];
            let end = inner.find(quote)?;
            (&inner[..end], &inner[end + 1..])
        }
        _ => {
            let end = rest.find(char::is_whitespace)?;
            (&rest[..end], &rest[end..])
        }
    };
    const SPECIAL: &[char] = &[
        '$', '`', '~', '*', '?', '[', ']', '{', '}', '\\', ';', '&', '|', '<', '>', '(', ')', '!',
        '#', '\'', '"', '\n',
    ];
    if target.is_empty() || target.starts_with('-') || target.contains(SPECIAL) {
        return None;
    }
    let rest = rest.trim_start().strip_prefix("&&")?;
    // `&&&` and `&& &` are not an `&&` list.
    if rest.starts_with('&') {
        return None;
    }
    let rest = rest.trim_start();
    (!rest.is_empty()).then(|| (PathBuf::from(target), rest))
}

#[cfg(test)]
#[path = "leading_cd_tests.rs"]
mod tests;
