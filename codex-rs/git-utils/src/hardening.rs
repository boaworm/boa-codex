//! The single hardened constructor for Git processes that Codex starts itself.
//!
//! Repository configuration names programs that Git executes: clean, smudge, and
//! process filters, external diff drivers and textconv helpers, `core.sshCommand`,
//! `gpg.program`, credential helpers, and the `ext::` transport. Codex's own lookups
//! (turn metadata, status, diff, log, patch staging) read a repository selected by a
//! clone or by the model, so every host Git call carries the overrides built here.
//!
//! Two entries build a command: [`hardened_git_args`] for the argument list and
//! [`isolate_git_environment`] for the environment. Commands that can execute a
//! filter driver also enumerate the configured drivers with [`FILTER_DRIVER_QUERY`],
//! [`parse_filter_drivers`], and [`filter_blanking_overrides`].
//!
//! Overrides are per-command, so no persistent Git setting changes, and command-line
//! configuration wins over repository and user configuration for these keys.

use std::ffi::OsStr;
use std::ffi::OsString;
use std::path::Path;

use codex_protocol::shell_environment::scrub_non_inheritable_env_vars;

use crate::FsmonitorOverride;

const DISABLED_HOOKS_PATH: &str = if false { "NUL" } else { "/dev/null" };
const SAFE_BARE_REPOSITORY_KEY: &str = "safe.bareRepository";
const SAFE_BARE_REPOSITORY_VALUE: &str = "explicit";

/// Queries the names of every configured filter driver and merge driver.
///
/// Drivers from a higher configuration scope count too, because a repository's
/// `.gitattributes` can assign one: that is how a cloned repository reaches a
/// user-level helper such as `git lfs clean`. Merge drivers (`merge.<name>.driver`) are
/// programs too: `git apply --3way` runs the one a path's `merge` attribute names
/// (checked against Git 2.43).
pub const FILTER_DRIVER_QUERY: [&str; 5] = [
    "config",
    "--null",
    "--name-only",
    "--get-regexp",
    r"^(filter|merge)\.",
];

/// Driver attributes that name a program.
const FILTER_PROGRAM_ATTRIBUTES: [&str; 3] = ["process", "clean", "smudge"];

/// Configuration attributes that identify a driver. `required` names no program, but
/// a driver that a repository declares is blanked along with the others.
const FILTER_DRIVER_ATTRIBUTES: [&str; 4] = ["process", "clean", "smudge", "required"];

/// Subcommands that cannot make Git read or write worktree contents.
///
/// Anything else counts as a worktree command, so an unlisted subcommand is hardened
/// rather than left able to run a configured filter driver.
const METADATA_ONLY_COMMANDS: [&str; 14] = [
    "cat-file",
    "commit-tree",
    "config",
    "describe",
    "for-each-ref",
    "init",
    "ls-remote",
    "merge-base",
    "mktree",
    "name-rev",
    "remote",
    "rev-list",
    "rev-parse",
    "write-tree",
];

/// Subcommands that print diffs, and therefore accept the external-diff and
/// textconv guards. Other subcommands reject these options, so the guards go only
/// here, and after the subcommand where Git accepts them.
const DIFF_OUTPUT_COMMANDS: [&str; 7] = [
    "diff",
    "diff-files",
    "diff-index",
    "diff-tree",
    "format-patch",
    "log",
    "show",
];

/// Global options that consume the following argument, so that argument is not
/// mistaken for the subcommand. Callers pass `--git-dir` and per-command `-c`.
const GLOBAL_OPTION_WITH_VALUE: [&str; 3] = ["-C", "-c", "--git-dir"];

/// Git configuration carried by every host Git command, as `(key, value)` pairs.
///
/// An empty value resets a key: `core.sshCommand` and `gpg.program` fall back to the
/// default binaries, and `credential.helper=` clears the configured helper list.
/// `diff.external=` is blanked as a backstop for subcommands that never consult it;
/// [`DIFF_OUTPUT_COMMANDS`] rely on the argv guards instead, because Git treats an
/// empty external-diff command as a fatal error.
pub fn hardened_git_config_overrides(fsmonitor: FsmonitorOverride) -> Vec<(String, String)> {
    Vec::from([
        // Reject repositories discovered implicitly rather than selected explicitly.
        (
            SAFE_BARE_REPOSITORY_KEY.to_string(),
            SAFE_BARE_REPOSITORY_VALUE.to_string(),
        ),
        // Hooks and filesystem monitors are repository-selected programs. Preserve
        // the built-in daemon only when Git reports the value as boolean true.
        (
            "core.hooksPath".to_string(),
            DISABLED_HOOKS_PATH.to_string(),
        ),
        (
            "core.fsmonitor".to_string(),
            fsmonitor_override_value(fsmonitor),
        ),
        // Transport and signing helpers must not come from the repository: host
        // calls do not contact a remote, and the reviewed remote tools keep their
        // own configuration.
        ("core.sshCommand".to_string(), String::new()),
        ("gpg.program".to_string(), String::new()),
        ("credential.helper".to_string(), String::new()),
        ("protocol.ext.allow".to_string(), "never".to_string()),
        // Diff and log helpers.
        ("diff.external".to_string(), String::new()),
        ("core.pager".to_string(), "cat".to_string()),
        ("log.showSignature".to_string(), "false".to_string()),
        // Editor, for a subcommand that would otherwise open one without input.
        ("core.editor".to_string(), "true".to_string()),
    ])
}

fn fsmonitor_override_value(fsmonitor: FsmonitorOverride) -> String {
    // `git_config_arg` returns the whole `core.fsmonitor=<value>` override.
    fsmonitor
        .git_config_arg()
        .split_once('=')
        .map_or_else(String::new, |(_, value)| value.to_string())
}

/// Builds argv for one hardened Git command: per-command configuration first, then
/// `args` with diff guards inserted after the subcommand.
pub fn hardened_git_args(
    args: &[impl AsRef<OsStr>],
    fsmonitor: FsmonitorOverride,
    filter_overrides: &[(String, String)],
) -> Vec<OsString> {
    let mut overrides = hardened_git_config_overrides(fsmonitor);
    overrides.extend_from_slice(filter_overrides);

    let mut argv: Vec<OsString> = Vec::with_capacity(args.len() + overrides.len() * 2 + 2);
    for (key, value) in overrides {
        argv.push(OsString::from("-c"));
        let mut assignment = OsString::from(key);
        assignment.push("=");
        assignment.push(value);
        argv.push(assignment);
    }

    let subcommand = subcommand_index(args);
    for (index, arg) in args.iter().enumerate() {
        let arg = arg.as_ref();
        argv.push(arg.to_os_string());
        if Some(index) == subcommand {
            argv.extend(diff_guard_flags(arg).iter().map(OsString::from));
        }
    }
    argv
}

/// Returns `true` when Git may read or write worktree contents for `args`.
pub fn command_may_run_filters(args: &[impl AsRef<OsStr>]) -> bool {
    !subcommand(args)
        .is_some_and(|subcommand| METADATA_ONLY_COMMANDS.contains(&subcommand.as_str()))
}

/// String argv twin of [`hardened_git_args`] for callers whose command type stores
/// argv as `String`s, such as the TUI's app-server-backed workspace commands.
///
/// Every element the constructor builds is UTF-8: `String` configuration pairs and
/// ASCII flags. The lossy fallback exists only because arguments in general can be
/// non-UTF-8; callers pass `&[&str]` here, so no argument is rewritten.
pub fn hardened_git_string_args(
    args: &[&str],
    fsmonitor: FsmonitorOverride,
    filter_overrides: &[(String, String)],
) -> Vec<String> {
    hardened_git_args(args, fsmonitor, filter_overrides)
        .into_iter()
        .map(|arg| {
            arg.into_string()
                .unwrap_or_else(|arg| arg.to_string_lossy().into_owned())
        })
        .collect()
}

/// Options that keep configured external-diff and textconv drivers from running.
pub fn diff_guard_flags(subcommand: &OsStr) -> &'static [&'static str] {
    if DIFF_OUTPUT_COMMANDS.contains(&subcommand.to_string_lossy().as_ref()) {
        &["--no-ext-diff", "--no-textconv"]
    } else {
        &[]
    }
}

/// Maps a [`FILTER_DRIVER_QUERY`] result to overrides that blank the drivers it named.
///
/// `Some(empty)` means Git answered and reported no configured driver. `None` means Git
/// did not answer the query, or named a driver in bytes that are not UTF-8, which a
/// quoted `[filter "<name>"]` subsection can produce. The caller must then not run the
/// worktree command: an unenumerated driver can still be assigned by the repository's
/// own `.gitattributes`, and [`attribute_blanking_overrides`] does not cover
/// per-directory attribute files (checked against Git 2.43).
pub fn filter_blanking_overrides_for_query(
    query_stdout: Option<&[u8]>,
) -> Option<Vec<(String, String)>> {
    let stdout = query_stdout?;
    let mut overrides = filter_blanking_overrides(&parse_filter_drivers(stdout)?);
    overrides.extend(merge_driver_blanking_overrides(&parse_merge_drivers(stdout)?));
    Some(overrides)
}

/// Returns configuration that removes the attribute sources a repository uses to
/// assign a filter driver or diff driver to a path.
///
/// This is a second layer for commands whose configured drivers cannot be enumerated
/// per call, such as the managed-worktree checkout and the TUI's commit-range probes.
/// It removes the system and global attribute files and any attribute tree override;
/// it does not remove a `.gitattributes` checked out in the worktree, so a command that
/// can read the worktree must still enumerate the drivers and refuse to run when the
/// enumeration fails.
pub fn attribute_blanking_overrides() -> Vec<(String, String)> {
    Vec::from([
        ("attr.tree".to_string(), String::new()),
        ("core.attributesFile".to_string(), String::new()),
    ])
}

/// Parses NUL-separated `filter.<driver>.<attribute>` key names into driver names.
pub fn parse_filter_drivers(output: &[u8]) -> Option<Vec<String>> {
    let names = std::str::from_utf8(output).ok()?;
    let mut drivers: Vec<String> = names
        .split('\0')
        .filter_map(|name| {
            let (driver, attribute) = name.strip_prefix("filter.")?.rsplit_once('.')?;
            (!driver.is_empty() && FILTER_DRIVER_ATTRIBUTES.contains(&attribute))
                .then(|| driver.to_string())
        })
        .collect();
    drivers.sort();
    drivers.dedup();
    Some(drivers)
}

/// Parses NUL-separated `merge.<driver>.driver` key names into merge driver names. Other
/// `merge.` keys (`merge.conflictStyle`, `merge.<driver>.name`) name no program.
pub fn parse_merge_drivers(output: &[u8]) -> Option<Vec<String>> {
    let names = std::str::from_utf8(output).ok()?;
    let mut drivers: Vec<String> = names
        .split('\0')
        .filter_map(|name| {
            let driver = name.strip_prefix("merge.")?.strip_suffix(".driver")?;
            (!driver.is_empty()).then(|| driver.to_string())
        })
        .collect();
    drivers.sort();
    drivers.dedup();
    Some(drivers)
}

/// Returns configuration that neutralises each named merge driver. An empty driver
/// command is one Git cannot start, so the path is left as a plain conflict instead.
pub fn merge_driver_blanking_overrides(drivers: &[String]) -> Vec<(String, String)> {
    drivers
        .iter()
        .map(|driver| (format!("merge.{driver}.driver"), String::new()))
        .collect()
}

/// Returns configuration that neutralises each named filter driver.
pub fn filter_blanking_overrides(drivers: &[String]) -> Vec<(String, String)> {
    drivers
        .iter()
        .flat_map(|driver| {
            FILTER_PROGRAM_ATTRIBUTES
                .iter()
                .map(move |attribute| (format!("filter.{driver}.{attribute}"), String::new()))
                .chain(std::iter::once((
                    format!("filter.{driver}.required"),
                    "false".to_string(),
                )))
        })
        .collect()
}

/// Runs [`FILTER_DRIVER_QUERY`] with the same per-command configuration every host
/// call carries, and returns stdout only when Git answered the query.
///
/// Git exits `1` for a repository with no configured driver, which is an answer.
///
/// `env` is the repository selection the caller will hand to the real command, so the
/// query reads the configuration of that repository rather than the one `cwd` implies.
pub fn blocking_filter_driver_query(
    git: &Path,
    cwd: &Path,
    env: Option<&[(OsString, OsString)]>,
) -> Option<Vec<u8>> {
    let argv = hardened_git_args(&FILTER_DRIVER_QUERY, FsmonitorOverride::Disabled, &[]);
    let mut command = std::process::Command::new(git);
    isolate_git_environment(&mut command);
    if let Some(environment) = env {
        for (key, value) in environment {
            command.env(key, value);
        }
    }
    command.current_dir(cwd).args(&argv);
    scrub_non_inheritable_env_vars(&mut command);
    match command.output() {
        Ok(output) if output.status.code() == Some(0) || output.status.code() == Some(1) => {
            Some(output.stdout)
        }
        _ => None,
    }
}

/// Removes repository-selected Git environment from one child process.
///
/// Git wrappers export worktree state (`GIT_DIR`, `GIT_INDEX_FILE`), configuration
/// injection (`GIT_CONFIG*`), the ssh program, the pager, the external-diff helper,
/// and the path Git uses for its own subcommands. A session started inside a
/// repository must not hand any of that to a Git child. A caller that needs its own
/// repository selection applies its environment after this.
///
/// Also pins the two variables Codex always wants: no optional index locks, and no
/// interactive credential prompt that could stall a background lookup.
pub fn isolate_git_environment(command: &mut std::process::Command) {
    for (name, _) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(name);
        }
    }
    command.env("GIT_OPTIONAL_LOCKS", "0");
    command.env("GIT_TERMINAL_PROMPT", "0");
}

/// Blocking twin of the asynchronous driver lookup in [`crate::info`]: returns the
/// overrides that blank the drivers Git could execute for `args`.
///
/// `Some(empty)` means no blanking is needed; `None` means the drivers could not be
/// enumerated, so a command that can reach the worktree must not run.
pub fn blocking_filter_blanking_for_command(
    git: &Path,
    cwd: &Path,
    args: &[impl AsRef<OsStr>],
    env: Option<&[(OsString, OsString)]>,
) -> Option<Vec<(String, String)>> {
    if !command_may_run_filters(args) {
        return Some(Vec::new());
    }

    filter_blanking_overrides_for_query(blocking_filter_driver_query(git, cwd, env).as_deref())
}

/// Index of the subcommand argument, skipping per-command configuration and other
/// global options.
fn subcommand_index(args: &[impl AsRef<OsStr>]) -> Option<usize> {
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_ref();
        if GLOBAL_OPTION_WITH_VALUE.contains(&arg.to_string_lossy().as_ref()) {
            index += 2;
            continue;
        }
        if arg.as_encoded_bytes().starts_with(b"-") {
            index += 1;
            continue;
        }
        return Some(index);
    }
    None
}

fn subcommand(args: &[impl AsRef<OsStr>]) -> Option<String> {
    subcommand_index(args).map(|index| args[index].as_ref().to_string_lossy().into_owned())
}

#[cfg(test)]
#[path = "hardening_tests.rs"]
mod tests;
