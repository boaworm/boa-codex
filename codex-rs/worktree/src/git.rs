//! Runs isolated Git commands and decodes native filesystem paths.
//!
//! Commands are built by the single hardened constructor in `codex-git-utils`, so a
//! repository cannot name a program that these commands execute: hooks, filesystem
//! monitors, the transport, the signing program, and credential helpers all stay out.
//! Commands also remove inherited repository selectors and per-command Git config,
//! and select the repository from the supplied working directory.
//!
//! Filesystem monitoring is disabled uniformly, including Git's built-in daemon,
//! rather than probing support. These command-local overrides avoid running
//! repository-configured helpers without changing persistent Git settings.
//!
//! Working-tree operations also disable configured clean, smudge, and process filters,
//! and the attribute sources that assign a driver to a path.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use codex_git_utils::FILTER_DRIVER_QUERY;
use codex_git_utils::FsmonitorOverride;
use codex_git_utils::attribute_blanking_overrides;
use codex_git_utils::filter_blanking_overrides;
use codex_git_utils::git_config_override_env;
use codex_git_utils::hardened_git_config_overrides;
use codex_git_utils::isolate_git_environment;
use codex_git_utils::parse_filter_drivers;
use codex_protocol::shell_environment::scrub_non_inheritable_env_vars;

#[derive(Clone, Copy)]
pub(crate) enum GitOperation {
    Metadata,
    WorkingTree,
}

pub(crate) fn git_output(
    cwd: &Path,
    operation: GitOperation,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> Result<Output> {
    let mut command = base_git_command(cwd);
    if matches!(operation, GitOperation::WorkingTree) {
        let drivers = configured_filters(cwd)?
            .into_iter()
            .collect::<Vec<String>>();
        command.envs(git_config_override_env(filter_blanking_overrides(&drivers)));
    }
    let output = command.args(args).output().context("failed to start git")?;
    ensure_git_success(&output)?;
    Ok(output)
}

pub(crate) fn git_stdout<I, S>(cwd: &Path, args: I) -> Result<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = git_output(cwd, GitOperation::WorkingTree, args)?;
    let stdout = String::from_utf8(output.stdout).context("git output is not valid UTF-8")?;
    Ok(stdout.trim().to_owned())
}

pub(crate) fn git_path<I, S>(cwd: &Path, args: I) -> Result<PathBuf>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = git_output(cwd, GitOperation::Metadata, args)?;
    let bytes = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
    git_path_from_bytes(bytes)
}

pub(crate) fn git_path_from_bytes(bytes: &[u8]) -> Result<PathBuf> {
    if bytes.is_empty() {
        bail!("git returned an empty path");
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec())))
    }
    #[cfg(not(unix))]
    {
        Ok(PathBuf::from(
            std::str::from_utf8(bytes).context("git path is not valid UTF-8")?,
        ))
    }
}

/// Resolves the cached repository default without fetching or inheriting Git selectors.
/// Prefer a remote HEAD (origin first), then conventional main/master refs.
pub fn default_worktree_base(cwd: &Path) -> Result<String> {
    let output = git_output(
        cwd,
        GitOperation::Metadata,
        [
            "for-each-ref",
            "--format=%(refname) %(symref)",
            "refs/remotes",
            "refs/heads",
        ],
    )?;
    // Unrelated refs may contain non-UTF-8 bytes. Decode only the chosen base,
    // because CreateWorktree accepts a UTF-8 revision.
    let branches = output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter_map(|line| {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let separator = line.iter().position(|byte| *byte == b' ')?;
            Some((&line[..separator], &line[separator + 1..]))
        })
        .collect::<Vec<_>>();
    let base = branches
        .iter()
        .filter(|(name, target)| name.ends_with(b"/HEAD") && !target.is_empty())
        .min_by_key(|(name, _)| (!name.starts_with(b"refs/remotes/origin/"), *name))
        .map(|(_, target)| *target)
        .or_else(|| {
            [
                b"refs/remotes/origin/main".as_slice(),
                b"refs/remotes/origin/master".as_slice(),
                b"refs/heads/main".as_slice(),
                b"refs/heads/master".as_slice(),
            ]
            .into_iter()
            .find(|candidate| branches.iter().any(|(branch, _)| branch == candidate))
        })
        .context("Could not determine the project's default branch.")?;
    std::str::from_utf8(base)
        .context("The project's default branch is not valid UTF-8.")
        .map(str::to_owned)
}

fn base_git_command(cwd: &Path) -> Command {
    let mut command = Command::new("git");
    // Git wrappers export repository-local state to their children, so every inherited
    // Git variable goes and this repository is selected from cwd instead. The shared
    // helper also pins the two variables Codex always wants.
    isolate_git_environment(&mut command);
    // Repository configuration must not name an executable helper or a transport.
    // These command-local overrides leave persistent Git settings untouched.
    let overrides = hardened_git_config_overrides(FsmonitorOverride::Disabled)
        .into_iter()
        .chain(attribute_blanking_overrides());
    command.current_dir(cwd);
    for (key, value) in overrides {
        command.arg("-c").arg(format!("{key}={value}"));
    }
    command.env("GIT_LFS_SKIP_SMUDGE", "1");
    scrub_non_inheritable_env_vars(&mut command);
    command
}

/// Returns the filter drivers Git has configured, from every configuration scope.
///
/// A driver from a higher scope still runs when a repository's `.gitattributes`
/// assigns it, so the lookup is not limited to the repository's own configuration.
/// Git exits `1` when no driver is configured, which answers the question.
fn configured_filters(cwd: &Path) -> Result<BTreeSet<String>> {
    let output = base_git_command(cwd)
        .args(FILTER_DRIVER_QUERY)
        .output()
        .context("failed to inspect Git filter configuration")?;

    if !output.status.success() {
        if output.status.code() == Some(1) {
            return Ok(BTreeSet::new());
        }
        ensure_git_success(&output)?;
    }

    let drivers =
        parse_filter_drivers(&output.stdout).context("Git filter names are not valid UTF-8")?;
    Ok(drivers.into_iter().collect())
}

fn ensure_git_success(output: &Output) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    bail!("git command failed: {}", stderr.trim())
}

#[cfg(test)]
#[path = "git_tests.rs"]
mod tests;
