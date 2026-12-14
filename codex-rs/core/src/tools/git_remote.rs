//! boa-codex: the git remote broker. Codex itself runs the network half of git.
//!
//! Confined commands cannot reach the user's credential helper, keychain or ssh keys, so
//! a `git push` from the shell ends in a list of broad permission requests. Here the
//! parent process, which is the user's own and outside the sandbox, runs `git fetch` or
//! `git push` in one fixed shape. The model chooses the operation, the remote and the
//! branch, and nothing else: no credential and no extra permission enters the sandbox.
//!
//! Every string the model supplies is hostile input. None of them reaches git as an
//! option, a configuration value, an environment variable or a URL: names are checked
//! against a narrow pattern, and the URL is read from the repository's configuration.
//!
//! The repository's own configuration is the one input here that the user did not
//! write: it arrives with a clone, and a session that was allowed to change it could
//! have. Anything in it that makes git run a program or send the connection somewhere
//! else would run unsandboxed, with the user's credentials, so such a key refuses the
//! whole operation. The user's global and system configuration are trusted, they are
//! the user's own, and are left alone: that is where the credential helper lives.
//!
//! Checking that file and then running git is only worth something if nothing changes it
//! in between, and a session that can write a configuration file can race the check with a
//! background loop: a fetch answered "for the session" makes the next attempt run without
//! asking. So two things hold together what the check found. What can be pinned goes on
//! git's command line, where it wins over every file: the URL rather than the remote name,
//! the fetch refspec, the worktree whose `.lfsconfig` git-lfs reads, and the settings that
//! could otherwise start a program or move a push. What cannot be pinned without throwing
//! away the user's own settings - `core.sshCommand` and `credential.helper`, which live in
//! the global file - is covered by the other half: the operation is refused when a
//! configuration file git will read, in the git directories or the user's own, is writable
//! under the session's current permissions.

use std::collections::BTreeSet;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::time::Duration;

use codex_protocol::cwd_confinement::GitRepository;
use codex_protocol::cwd_confinement::find_git_repository;
use codex_protocol::cwd_confinement::git_reads_these_directories;
use codex_protocol::git_config_scan::ConfigEntry;
use codex_protocol::git_config_scan::parse_strict;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

pub(crate) const TOOL_NAME: &str = "git_remote";

/// How long one git command may run before its process group is killed.
pub(crate) const GIT_COMMAND_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How much of a command's output is kept: the first and the last half of this.
const MAX_OUTPUT_BYTES: usize = 16 * 1024;

/// Larger configuration files are not read, and the operation is refused.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

const MAX_NAME_LEN: usize = 200;

/// Passed before the subcommand on every run. Command-line configuration wins over
/// every file, so no hook, file-system monitor, background maintenance or submodule of
/// the repository runs, and no transport that executes a program is allowed.
///
/// These hold for every repository, so they also cover a key that appeared in the
/// configuration after it was checked: whatever the file says, this wins.
pub(crate) const HARDENING: &[&str] = &[
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "gc.auto=0",
    "maintenance.auto=false",
    "protocol.ext.allow=never",
    "protocol.file.allow=never",
    "submodule.recurse=false",
    "fetch.recurseSubmodules=false",
    "push.recurseSubmodules=no",
    // A push sends one branch and no tags, whatever the repository asks for.
    "push.followTags=false",
    "advice.detachedHead=false",
    "color.ui=false",
];

/// Whether the broker runs for a user or under test. The test variant exists only in
/// test builds: no setting, environment variable or argument can select it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BrokerMode {
    Product,
    /// Allows a remote that is a local path, and keeps git away from the developer's own
    /// configuration.
    #[cfg(test)]
    Test { git_config_global: PathBuf },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum GitRemoteOperation {
    Fetch,
    Push,
}

/// The tool's arguments as the model sends them. Unknown fields are an error.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GitRemoteArgs {
    pub(crate) operation: GitRemoteOperation,
    pub(crate) remote: String,
    #[serde(default)]
    pub(crate) branch: Option<String>,
    #[serde(default)]
    pub(crate) remote_branch: Option<String>,
    #[serde(default)]
    pub(crate) force_with_lease: Option<bool>,
    #[serde(default)]
    pub(crate) prune: Option<bool>,
}

/// A request whose names have been checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GitRemoteRequest {
    Fetch {
        remote: String,
        branch: Option<String>,
        prune: bool,
    },
    Push {
        remote: String,
        branch: String,
        remote_branch: String,
        force_with_lease: bool,
    },
}

impl GitRemoteRequest {
    pub(crate) fn from_args(args: GitRemoteArgs) -> Result<Self, String> {
        validate_name("remote", &args.remote)?;
        for (what, name) in [("branch", &args.branch), ("remote_branch", &args.remote_branch)] {
            if let Some(name) = name {
                validate_name(what, name)?;
            }
        }
        match args.operation {
            GitRemoteOperation::Fetch => {
                if args.remote_branch.is_some() || args.force_with_lease == Some(true) {
                    return Err(
                        "`remote_branch` and `force_with_lease` only apply to a push".to_string(),
                    );
                }
                Ok(Self::Fetch {
                    remote: args.remote,
                    branch: args.branch,
                    prune: args.prune.unwrap_or(false),
                })
            }
            GitRemoteOperation::Push => {
                if args.prune == Some(true) {
                    return Err("`prune` only applies to a fetch".to_string());
                }
                let Some(branch) = args.branch else {
                    return Err(
                        "a push needs `branch`: the local branch to push".to_string()
                    );
                };
                Ok(Self::Push {
                    remote: args.remote,
                    remote_branch: args.remote_branch.unwrap_or_else(|| branch.clone()),
                    branch,
                    force_with_lease: args.force_with_lease.unwrap_or(false),
                })
            }
        }
    }

    pub(crate) fn remote(&self) -> &str {
        match self {
            Self::Fetch { remote, .. } | Self::Push { remote, .. } => remote,
        }
    }

    pub(crate) fn is_push(&self) -> bool {
        matches!(self, Self::Push { .. })
    }
}

/// Checks a remote or branch name from the model. The pattern is narrower than what git
/// accepts (`git check-ref-format --branch`): ASCII letters, digits and `._/-` only. So a
/// name can never be read by git as an option (no leading `-`), as a refspec (`+`, `:`
/// and `*` are not in the alphabet) or as a revision expression (`@`, `^`, `~`).
pub(crate) fn validate_name(what: &str, name: &str) -> Result<(), String> {
    let problem = if name.is_empty() {
        Some("it is empty")
    } else if name.len() > MAX_NAME_LEN {
        Some("it is too long")
    } else if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-'))
    {
        Some("only ASCII letters, digits and `._/-` are accepted")
    } else if name.starts_with('-') {
        Some("it starts with `-`")
    } else if name.contains("..") {
        Some("it contains `..`")
    } else if name.ends_with('.') || name == "HEAD" {
        Some("git does not accept it as a branch name")
    } else if name.split('/').any(|part| {
        part.is_empty() || part.starts_with('.') || part.starts_with('-') || part.ends_with(".lock")
    }) {
        Some("a part between slashes is empty, starts with `.` or `-`, or ends in `.lock`")
    } else {
        None
    };
    match problem {
        Some(problem) => Err(format!("`{what}` is not an acceptable name: {problem}")),
        None => Ok(()),
    }
}

/// Checks the URL of a remote, as read from the repository's configuration. Only
/// `https://`, `ssh://` and the scp-like `user@host:path` pass: plain `http://`,
/// `git://`, `file://`, local paths and every transport helper (`ext::`, `name::url`)
/// are refused. The error does not repeat the URL, which may hold a credential.
pub(crate) fn validate_remote_url(url: &str, mode: &BrokerMode) -> Result<(), &'static str> {
    #[cfg(test)]
    if matches!(mode, BrokerMode::Test { .. }) && Path::new(url).is_absolute() {
        return Ok(());
    }
    let _ = mode;
    if !url.chars().all(|c| c.is_ascii_graphic()) {
        return Err("it has whitespace, control or non-ASCII characters");
    }
    if url.contains("::") {
        return Err("it names a transport helper (`::`)");
    }
    let host_is_safe = |host: &str| !host.is_empty() && !host.starts_with('-');
    for scheme in ["https://", "ssh://"] {
        if let Some(rest) = url.strip_prefix(scheme) {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
            let (user, host) = match authority.rsplit_once('@') {
                Some((user, host)) => (user, host),
                None => ("", authority),
            };
            return if host_is_safe(host) && !user.starts_with('-') {
                Ok(())
            } else {
                Err("it has no host, or one that starts with `-`")
            };
        }
    }
    if url.contains("://") {
        return Err("only https://, ssh:// and user@host:path are accepted");
    }
    // scp-like: `user@host:path`.
    let plain = |text: &str| {
        !text.is_empty()
            && !text.starts_with('-')
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    match url.split_once(':') {
        Some((login, path))
            if !path.is_empty()
                && !path.starts_with('-')
                && login
                    .split_once('@')
                    .is_some_and(|(user, host)| plain(user) && plain(host)) =>
        {
            Ok(())
        }
        _ => Err("only https://, ssh:// and user@host:path are accepted"),
    }
}

/// The URL as the approval prompt shows it: host and path, without the login of an
/// https URL and without a password anywhere.
pub(crate) fn display_url(url: &str) -> String {
    for (scheme, keep_user) in [("https://", false), ("ssh://", true)] {
        if let Some(rest) = url.strip_prefix(scheme) {
            let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            let (authority, path) = rest.split_at(end);
            let (user, host) = match authority.rsplit_once('@') {
                Some((user, host)) => (user.split(':').next().unwrap_or_default(), host),
                None => ("", authority),
            };
            return if keep_user && !user.is_empty() {
                format!("{scheme}{user}@{host}{path}")
            } else {
                format!("{scheme}{host}{path}")
            };
        }
    }
    url.to_string()
}

/// Keys of the `http` section that only tune the transfer.
const HTTP_ALLOWED: &[&str] = &[
    "postbuffer",
    "version",
    "lowspeedlimit",
    "lowspeedtime",
    "maxrequests",
    "minsessions",
];

/// Keys of the `lfs` section that neither run a program nor move the endpoint. Used for
/// the repository's configuration and for `.lfsconfig`.
const LFS_ALLOWED: &[&str] = &[
    "repositoryformatversion",
    "access",
    "locksverify",
    "fetchinclude",
    "fetchexclude",
    "allowincompletepush",
    "skipdownloaderrors",
];

/// The names of the keys in a repository's own configuration that make git (or git-lfs)
/// run a program or redirect the connection. Names only, never values, and a subsection
/// is shown as `*`: it can be a URL with a credential in it. Sorted, each once.
///
/// Sections are refused whole where a list of bad keys would have to keep up with git;
/// `http` and `lfs` are allow-lists for the same reason. When in doubt, refuse.
pub(crate) fn refused_config_keys(entries: &[ConfigEntry]) -> Vec<String> {
    let mut refused = BTreeSet::new();
    for entry in entries {
        let key = entry.key.as_str();
        let refuse = match entry.section.as_str() {
            "core" => {
                matches!(
                    key,
                    "sshcommand"
                        | "gitproxy"
                        | "askpass"
                        | "hookspath"
                        | "alternaterefscommand"
                        // Moves the files, and with them the `.lfsconfig` that git-lfs
                        // reads, to somewhere other than the one that was checked.
                        | "worktree"
                ) || (key == "fsmonitor" && entry.as_bool() != Some(false))
            }
            // Credential helpers, URL rewriting, files pulled in from elsewhere (which
            // could hold any of this), transports, filters, ssh, aliases (`git lfs` is not
            // built in, so `alias.lfs` could stand in for it), configured hooks, bundles.
            "credential" | "url" | "include" | "includeif" | "protocol" | "filter" | "ssh"
            | "alias" | "hook" | "bundle" => true,
            "http" => {
                !(HTTP_ALLOWED.contains(&key)
                    || (key == "sslverify" && entry.as_bool() == Some(true)))
            }
            "remote" => matches!(
                key,
                "uploadpack"
                    | "receivepack"
                    | "proxy"
                    | "proxyauthmethod"
                    | "vcs"
                    | "lfsurl"
                    | "lfspushurl"
                    // A lazy fetch pulls from a remote of the repository's choosing,
                    // during this run and without a word about it in the prompt.
                    | "promisor"
                    | "partialclonefilter"
            ),
            "gpg" => key.contains("program") || key.contains("command"),
            "lfs" => !LFS_ALLOWED.contains(&key),
            "fetch" | "transfer" => key == "bundleuri",
            // Push options go to the far end's hooks, and a signed push runs gpg or
            // ssh-keygen: neither is what the prompt promises.
            "push" => matches!(key, "pushoption" | "gpgsign"),
            // The other half of a partial clone: it makes git fetch from a promisor
            // remote on demand.
            "extensions" => key == "partialclone",
            _ => false,
        };
        if refuse {
            refused.insert(match entry.subsection {
                Some(_) => format!("{}.*.{key}", entry.section),
                None => format!("{}.{key}", entry.section),
            });
        }
    }
    refused.into_iter().collect()
}

/// Why git-lfs must not be run with this `.lfsconfig`, if it must not. The file is part
/// of the working tree, which the model writes: an `lfs.url` in it would send the
/// repository's objects to a server of the model's choosing.
pub(crate) fn lfs_config_problem(contents: &str) -> Option<String> {
    let Ok(entries) = parse_strict(contents) else {
        return Some("it could not be read".to_string());
    };
    let keys: BTreeSet<String> = entries
        .iter()
        .filter(|entry| !LFS_ALLOWED.contains(&entry.key.as_str()))
        .map(|entry| match entry.subsection {
            Some(_) => format!("{}.*.{}", entry.section, entry.key),
            None => format!("{}.{}", entry.section, entry.key),
        })
        .collect();
    (!keys.is_empty()).then(|| {
        format!(
            "it sets {}",
            keys.into_iter().collect::<Vec<_>>().join(", ")
        )
    })
}

/// A repository's own configuration, read without git.
#[derive(Debug, Default)]
pub(crate) struct LocalConfig {
    /// Every variable of every configuration file in the git directories, whether git
    /// reads the file or not: what is checked for refused keys.
    pub(crate) all: Vec<ConfigEntry>,
    /// The variables git uses: `config`, and `config.worktree` when the repository has
    /// `extensions.worktreeConfig`.
    pub(crate) effective: Vec<ConfigEntry>,
    /// Those files themselves. None of them may be writable while the broker runs: what
    /// was read here is what git is then made to use.
    pub(crate) paths: Vec<PathBuf>,
}

fn read_config_file(path: &Path) -> Result<Option<Vec<ConfigEntry>>, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("the repository's `{name}` could not be read: {err}")),
    };
    if !metadata.is_file() || metadata.len() > MAX_CONFIG_BYTES {
        return Err(format!(
            "the repository's `{name}` is not a regular file, or is too large to check"
        ));
    }
    let contents = std::fs::read_to_string(path)
        .map_err(|err| format!("the repository's `{name}` could not be read: {err}"))?;
    parse_strict(&contents)
        .map(Some)
        .map_err(|problem| format!("the repository's `{name}` could not be checked: it has {problem}"))
}

pub(crate) fn read_local_config(repo: &GitRepository) -> Result<LocalConfig, String> {
    let main_path = repo.common_dir.join("config");
    let Some(main) = read_config_file(&main_path)? else {
        return Err("the repository has no `config` file".to_string());
    };
    let worktree_config = main.iter().any(|entry| {
        entry.section == "extensions"
            && entry.key == "worktreeconfig"
            && entry.as_bool() == Some(true)
    });
    let linked = repo.git_dir != repo.common_dir;
    let mut config = LocalConfig {
        all: main.clone(),
        effective: main,
        paths: vec![main_path],
    };
    let mut others = vec![(repo.common_dir.join("config.worktree"), !linked)];
    if linked {
        others.push((repo.git_dir.join("config.worktree"), true));
        others.push((repo.git_dir.join("config"), false));
    }
    for (path, used_by_git) in others {
        if let Some(entries) = read_config_file(&path)? {
            config.paths.push(path.clone());
            if used_by_git && worktree_config {
                config.effective.extend(entries.iter().cloned());
            }
            config.all.extend(entries);
        }
    }
    Ok(config)
}

/// The URL of `remote` in `entries`: `pushurl` for a push when there is one. A remote
/// with several URLs is refused; git would push to all of them.
pub(crate) fn remote_url(
    entries: &[ConfigEntry],
    remote: &str,
    push: bool,
) -> Result<String, String> {
    let values = |key: &str| -> Vec<Option<&str>> {
        entries
            .iter()
            .filter(|entry| {
                entry.section == "remote"
                    && entry.subsection.as_deref() == Some(remote)
                    && entry.key == key
            })
            .map(|entry| entry.value.as_deref())
            .collect()
    };
    let urls = values("url");
    let push_urls = if push { values("pushurl") } else { Vec::new() };
    let chosen = if push_urls.is_empty() { &urls } else { &push_urls };
    match chosen.as_slice() {
        [] => Err(format!(
            "the repository's configuration has no remote named `{remote}` with a URL; git_remote only uses remotes that already exist"
        )),
        [Some(url)] if !url.is_empty() => Ok((*url).to_string()),
        [_] => Err(format!("remote `{remote}` has an empty URL")),
        _ => Err(format!(
            "remote `{remote}` has more than one URL; git_remote only handles one"
        )),
    }
}

/// Whether `refs/heads/<branch>` exists, as a loose ref or in `packed-refs`.
pub(crate) fn local_branch_exists(repo: &GitRepository, branch: &str) -> bool {
    if validate_name("branch", branch).is_err() {
        return false;
    }
    if repo.common_dir.join("refs/heads").join(branch).is_file() {
        return true;
    }
    let wanted = format!("refs/heads/{branch}");
    std::fs::read_to_string(repo.common_dir.join("packed-refs")).is_ok_and(|packed| {
        packed
            .lines()
            .filter(|line| !line.starts_with(['#', '^']))
            .any(|line| line.split_once(' ').is_some_and(|(_, name)| name == wanted))
    })
}

/// The object a ref names in the repository's own files, when it names one: a loose ref
/// holding an object id, or a line in `packed-refs`. Anything else - a symbolic ref, a
/// half-written line - is `None`, which means there is nothing here to expect.
pub(crate) fn ref_object_id(repo: &GitRepository, name: &str) -> Option<String> {
    let object_id = |text: &str| -> Option<String> {
        let hex = (text.len() == 40 || text.len() == 64)
            && text.bytes().all(|byte| byte.is_ascii_hexdigit());
        hex.then(|| text.to_string())
    };
    if validate_name("ref", name).is_err() {
        return None;
    }
    if let Ok(contents) = std::fs::read_to_string(repo.common_dir.join(name)) {
        return object_id(contents.strip_suffix('\n')?);
    }
    std::fs::read_to_string(repo.common_dir.join("packed-refs"))
        .ok()
        .and_then(|packed| {
            packed
                .lines()
                .filter(|line| !line.starts_with(['#', '^']))
                .find_map(|line| {
                    let (object, ref_name) = line.split_once(' ')?;
                    (ref_name == name).then(|| object_id(object))?
                })
        })
}

/// A part of a ref name as it goes on the command line: plain characters, no empty part,
/// and no `*` for a whole part of its own, because that is the trailing wildcard of a
/// refspec and is checked apart. A `*` inside a part, as in `release-*`, is carried as it
/// is and stands for the same text on both sides.
fn is_ref_name(name: &str) -> bool {
    name.starts_with("refs/")
        && name.split('/').all(|part| {
            !part.is_empty()
                && part != "*"
                && part != ".."
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '*'))
        })
}

/// The `remote.<n>.fetch` refspecs of `remote` in `entries`, vetted for the command line.
///
/// A refspec says where what arrives from the remote is written at home, and a
/// repository's configuration is not trusted, so one that writes outside
/// `refs/remotes/<remote>/` - into `refs/heads/*`, say - is refused: the model cannot
/// write the branches itself, and a fetch must not do it for it. The strings come back as
/// the file has them, because refspecs given on the command line take the place of the
/// configured ones: what is vetted here is what git uses, whatever the file says by then.
pub(crate) fn fetch_refspecs(entries: &[ConfigEntry], remote: &str) -> Result<Vec<String>, String> {
    let mut refspecs = Vec::new();
    for entry in entries {
        if entry.section != "remote"
            || entry.subsection.as_deref() != Some(remote)
            || entry.key != "fetch"
        {
            continue;
        }
        let problem =
            |reason: &str| format!("remote `{remote}` has a `fetch` refspec that {reason}");
        let spec = entry
            .value
            .as_deref()
            .ok_or_else(|| problem("has no value"))?;
        let (source, destination) = spec
            .strip_prefix('+')
            .unwrap_or(spec)
            .split_once(':')
            .ok_or_else(|| problem("is not `what:where`"))?;
        // git matches the `*` of one side against the other, so either both end in one or
        // neither does; a `*` anywhere else is not a refspec this tool will carry.
        if source.ends_with("/*") != destination.ends_with("/*") {
            return Err(problem("does not use `*` on both sides, or only on one"));
        }
        // Where what arrives may go: this remote's own corner of the repository, and never
        // the `refs/remotes/<remote>` folder itself.
        if !destination
            .strip_prefix(&format!("refs/remotes/{remote}/"))
            .is_some_and(|rest| !rest.is_empty())
        {
            return Err(problem(
                "writes somewhere other than its own `refs/remotes/`; a fetch may not move a branch",
            ));
        }
        let source = source.strip_suffix("/*").unwrap_or(source);
        let destination = destination.strip_suffix("/*").unwrap_or(destination);
        if !is_ref_name(source) || !is_ref_name(destination) {
            return Err(problem("is not made of plain ref names"));
        }
        refspecs.push(spec.to_string());
    }
    if refspecs.is_empty() {
        return Err(format!(
            "the repository's configuration has no `remote.{remote}.fetch`, so git_remote cannot say where what is fetched is written. A normal `git fetch` in the shell still works; it asks for approval."
        ));
    }
    Ok(refspecs)
}

/// The local ref that holds what `remote` had for `branch` the last time it was fetched,
/// from the vetted refspec that maps `refs/heads/*`. A lease looks there too, so the
/// expectation and the lookup are the same ref.
fn tracking_ref(refspecs: &[String], remote: &str, branch: &str) -> String {
    refspecs
        .iter()
        .find_map(|spec| {
            let (source, destination) = spec.strip_prefix('+').unwrap_or(spec).split_once(':')?;
            (source == "refs/heads/*").then(|| destination.replace('*', branch))
        })
        .unwrap_or_else(|| format!("refs/remotes/{remote}/{branch}"))
}

/// The configuration files outside the repository that the git to be run will read: the
/// user's global file, the XDG one, and the system file. [`child_env`] keeps `HOME` and
/// `XDG_CONFIG_HOME` and drops `GIT_CONFIG_*`, so these are the paths git will use rather
/// than the ones this process's environment names. They are the user's own and trusted -
/// unless this session can write one of them, which refuses the run just like a writable
/// file in the git directories does.
pub(crate) fn parent_config_files(mode: &BrokerMode) -> Vec<PathBuf> {
    let existing = |paths: Vec<PathBuf>| -> Vec<PathBuf> {
        paths.into_iter().filter(|path| path.is_file()).collect()
    };
    match mode {
        BrokerMode::Product => {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let config_home = std::env::var_os("XDG_CONFIG_HOME")
                .filter(|path| Path::new(path).is_absolute())
                .map(PathBuf::from)
                .or_else(|| home.as_deref().map(|home| home.join(".config")));
            let xdg = config_home.map(|dir| dir.join("git").join("config"));
            let mut paths = Vec::new();
            if let Some(home) = home {
                paths.push(home.join(".gitconfig"));
            }
            paths.extend(xdg);
            // `GIT_CONFIG_NOSYSTEM` does not reach the child, so git reads this one too.
            paths.push(PathBuf::from("/etc/gitconfig"));
            existing(paths)
        }
        #[cfg(test)]
        BrokerMode::Test { git_config_global } => existing(vec![git_config_global.clone()]),
    }
}

/// Whether the repository uses Git LFS: an `lfs` folder in a git directory, or
/// `filter=lfs` in the top `.gitattributes`.
pub(crate) fn uses_lfs(repo: &GitRepository) -> bool {
    repo.common_dir.join("lfs").is_dir()
        || repo.git_dir.join("lfs").is_dir()
        || std::fs::read_to_string(repo.worktree_top.join(".gitattributes"))
            .is_ok_and(|attributes| attributes.contains("filter=lfs"))
}

/// What happens to Git LFS objects. Hooks are off, so the LFS `pre-push` hook does not
/// run and the broker calls `git lfs` itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LfsStep {
    /// The repository does not use LFS.
    None,
    Run,
    /// A fetch goes ahead without its LFS objects, for this reason.
    Skip(String),
}

/// The git binary on the parent's own `PATH`, resolved once.
fn git_program() -> Option<PathBuf> {
    static GIT: OnceLock<Option<PathBuf>> = OnceLock::new();
    GIT.get_or_init(|| which::which("git").ok().filter(|path| path.is_absolute()))
        .clone()
}

/// A validated operation: what the user is asked about, and what is then run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitRemotePlan {
    pub(crate) request: GitRemoteRequest,
    pub(crate) repo: GitRepository,
    git: PathBuf,
    /// The URL as configured. It can hold a credential, so it is never shown, logged or
    /// returned; it is kept to notice a configuration that changed while the user was
    /// being asked.
    url: String,
    pub(crate) display_url: String,
    /// The `remote.<n>.fetch` refspecs that were vetted. They go on the command line in
    /// place of whatever the file holds by then, and one of them says which local ref
    /// holds the remote's branch.
    refspecs: Vec<String>,
    /// For `--force-with-lease`: the object the remote's branch was found to hold, read
    /// from the local ref while validating. `None` when the ref is not there at all,
    /// which the command then says must not be there. It is never left to git to decide
    /// what the lease expects, which without a value means a plain force.
    lease: Option<String>,
    pub(crate) lfs: LfsStep,
    mode: BrokerMode,
}

/// Validates `request` for the repository `cwd` is in, without running anything.
/// `git_dir_approved` says whether a git directory is one the session may use, and
/// `config_is_writable` whether the session could change a file under the permissions it
/// has now. Errors are written for the model.
pub(crate) fn prepare(
    cwd: &Path,
    request: GitRemoteRequest,
    git_dir_approved: &dyn Fn(&Path) -> bool,
    config_is_writable: &dyn Fn(&Path) -> bool,
    mode: BrokerMode,
) -> Result<GitRemotePlan, String> {
    const SHELL_FALLBACK: &str =
        "A normal `git push` or `git fetch` in the shell still works; it asks for approval.";
    let Some(repo) = find_git_repository(cwd) else {
        return Err(format!(
            "{} is not inside a git repository that git_remote can use (no valid `.git` at or above it).",
            cwd.display()
        ));
    };
    if let Some(dir) = [&repo.git_dir, &repo.common_dir]
        .into_iter()
        .find(|dir| !git_dir_approved(dir))
    {
        return Err(format!(
            "The git directory {} is outside the launch directory and the user has not approved writing to it, so git_remote will not use it. Ask for write access to it with a normal git command first.",
            dir.display()
        ));
    }
    // The two files that tell git which directories to use have to say what was read, to
    // the byte: git keeps the whitespace that this side trims, so `../evil ` would have
    // the configuration checked in `evil` and git reading `evil /config`.
    git_reads_these_directories(&repo)
        .map_err(|problem| format!("git_remote refused: {problem}. {SHELL_FALLBACK}"))?;
    let config = read_local_config(&repo)
        .map_err(|problem| format!("git_remote refused: {problem}. {SHELL_FALLBACK}"))?;
    let refused = refused_config_keys(&config.all);
    if !refused.is_empty() {
        return Err(format!(
            "git_remote refused: the repository's own git configuration has settings that make git run a program or redirect the connection, which is not safe outside the sandbox: {}. The user can remove them from the repository's configuration. {SHELL_FALLBACK}",
            refused.join(", ")
        ));
    }
    // Nothing that git is about to read may be something the session can still change: a
    // background loop in the sandbox would otherwise be free to swap a good file for a bad
    // one between this check and the run, and a fetch approved for the session asks twice
    // at most.
    let outside = parent_config_files(&mode);
    let changeable = config
        .paths
        .iter()
        .chain(&outside)
        .find(|path| config_is_writable(path));
    if let Some(path) = changeable {
        return Err(format!(
            "git_remote refused: {} can be written under this session's permissions, so it could change after the check and before git runs. {SHELL_FALLBACK}",
            path.display()
        ));
    }
    if config
        .effective
        .iter()
        .any(|entry| entry.section == "core" && entry.key == "bare" && entry.as_bool() != Some(false))
    {
        return Err("git_remote refused: the repository is bare.".to_string());
    }
    let remote = request.remote();
    let url = remote_url(&config.effective, remote, request.is_push())
        .map_err(|problem| format!("git_remote refused: {problem}."))?;
    validate_remote_url(&url, &mode).map_err(|problem| {
        format!("git_remote refused: the URL of remote `{remote}` is not accepted: {problem}. {SHELL_FALLBACK}")
    })?;
    // Read once, then given to git on the command line, where a refspec on it takes the
    // place of the configured ones: the file has no further say in where what arrives is
    // written.
    let refspecs = fetch_refspecs(&config.effective, remote)
        .map_err(|problem| format!("git_remote refused: {problem}. {SHELL_FALLBACK}"))?;
    if let GitRemoteRequest::Push { branch, .. } = &request {
        if !local_branch_exists(&repo, branch) {
            return Err(format!(
                "git_remote refused: there is no local branch `{branch}` (refs/heads/{branch})."
            ));
        }
        // Objects borrowed from another repository on this machine would be pushed too,
        // and the model can write this file.
        let alternates = repo.common_dir.join("objects/info/alternates");
        if alternates
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.len() > 0 || !metadata.is_file())
        {
            return Err(format!(
                "git_remote refused: the repository borrows objects from another one (objects/info/alternates). {SHELL_FALLBACK}"
            ));
        }
    }
    // What a forced push is to expect, read here rather than left to git: a lease without
    // a value is only tied to a remote-tracking ref that happens to be there, and where
    // there is none it forces.
    let lease = match &request {
        GitRemoteRequest::Push {
            remote,
            remote_branch,
            force_with_lease: true,
            ..
        } => ref_object_id(&repo, &tracking_ref(&refspecs, remote, remote_branch)),
        _ => None,
    };
    let lfs = if uses_lfs(&repo) {
        match working_lfs_config_problem(&repo) {
            None => LfsStep::Run,
            Some(problem) if request.is_push() => {
                return Err(format!(
                    "git_remote refused: the repository uses Git LFS and its `.lfsconfig` cannot be trusted outside the sandbox ({problem}). {SHELL_FALLBACK}"
                ));
            }
            Some(problem) => LfsStep::Skip(format!("`.lfsconfig`: {problem}")),
        }
    } else {
        LfsStep::None
    };
    let Some(git) = git_program() else {
        return Err("git_remote refused: no `git` was found on Codex's PATH.".to_string());
    };
    Ok(GitRemotePlan {
        display_url: display_url(&url),
        request,
        repo,
        git,
        url,
        refspecs,
        lease,
        lfs,
        mode,
    })
}

fn working_lfs_config_problem(repo: &GitRepository) -> Option<String> {
    let path = repo.worktree_top.join(".lfsconfig");
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some("it could not be read".to_string()),
    };
    if !metadata.is_file() || metadata.len() > MAX_CONFIG_BYTES {
        return Some("it is not a regular file, or is too large".to_string());
    }
    match std::fs::read_to_string(&path) {
        Ok(contents) => lfs_config_problem(&contents),
        Err(_) => Some("it could not be read".to_string()),
    }
}

fn strings(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_string()).collect()
}

/// A name on its way into an argument list. Names were checked when the request was
/// made; this checks again where it matters, so that no later change to this file can
/// hand git an option or a refspec operator.
fn operand(name: &str) -> Result<&str, String> {
    validate_name("name", name).map(|()| name)
}

impl GitRemotePlan {
    /// What goes between `git` and the subcommand on every run.
    fn base_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        for setting in HARDENING {
            args.push("-c".to_string());
            args.push((*setting).to_string());
        }
        #[cfg(test)]
        if matches!(self.mode, BrokerMode::Test { .. }) {
            // The tests push to a folder; nothing else lifts this.
            args.extend(strings(&["-c", "protocol.file.allow=always"]));
        }
        // Pinned: git must use the repository that was checked or fail, never search
        // for another one further up.
        args.push(format!("--git-dir={}", self.repo.git_dir.display()));
        // And the files that go with it. Naming the worktree too leaves nothing for
        // `core.worktree` (refused, but it could appear after the check) to move: the
        // `.lfsconfig` git-lfs reads is the one in these files that was checked.
        args.push(format!("--work-tree={}", self.repo.worktree_top.display()));
        args
    }

    /// The fetch or push itself, from the subcommand on.
    fn transfer_args(&self) -> Result<Vec<String>, String> {
        Ok(match &self.request {
            GitRemoteRequest::Fetch { branch, prune, .. } => {
                let mut args = strings(&["fetch"]);
                if *prune {
                    args.push("--prune".to_string());
                }
                args.push("--no-recurse-submodules".to_string());
                // The URL, not the name: named by the remote, git looks the URL up in the
                // configuration again when it runs, and `-c remote.<n>.url=` adds to what
                // is there instead of replacing it.
                args.push(self.url.clone());
                args.extend(self.pinned_refspecs(branch.as_deref())?);
                args
            }
            GitRemoteRequest::Push {
                branch,
                remote_branch,
                force_with_lease,
                ..
            } => {
                let (branch, remote_branch) = (operand(branch)?, operand(remote_branch)?);
                let mut args = strings(&["push"]);
                if *force_with_lease {
                    // With the expectation written out: the branch on the remote may be
                    // replaced only if it still holds this object, and after an empty
                    // colon it must not be there at all. A bare `--force-with-lease`
                    // protects a branch only when a remote-tracking ref for it happens to
                    // exist, and is a plain force where it does not.
                    args.push(format!(
                        "--force-with-lease=refs/heads/{remote_branch}:{}",
                        self.lease.clone().unwrap_or_default()
                    ));
                }
                args.push("--no-recurse-submodules".to_string());
                args.push(self.url.clone());
                args.push(format!("refs/heads/{branch}:refs/heads/{remote_branch}"));
                args
            }
        })
    }

    /// The refspecs for a fetch: the vetted ones, or the same ones narrowed to one
    /// branch. With a URL on the command line nothing narrows a refspec by itself, which
    /// is what the `*` of a configured one would have done, so the substitution of the
    /// branch for the `*` is done here and the result is checked again on the way out.
    fn pinned_refspecs(&self, branch: Option<&str>) -> Result<Vec<String>, String> {
        let Some(branch) = branch else {
            return Ok(self.refspecs.clone());
        };
        let branch = operand(branch)?;
        // Only the refspec that maps the remote's branches, as `git fetch <remote> <branch>`
        // would use: a second one (`+refs/pull/*/head:...`, `refs/tags/*:...`) would ask the
        // remote for a ref named after the branch that it does not have, and fail the fetch.
        let heads = self.refspecs.iter().find_map(|spec| {
            let (force, body) = match spec.strip_prefix('+') {
                Some(body) => ("+", body),
                None => ("", spec.as_str()),
            };
            let (source, destination) = body.split_once(':')?;
            let prefix = destination.strip_suffix('*')?;
            (source == "refs/heads/*" && prefix.ends_with('/'))
                .then(|| format!("{force}refs/heads/{branch}:{prefix}{branch}"))
        });
        heads.map(|spec| vec![spec]).ok_or_else(|| {
            format!(
                "git_remote refused: remote `{}` has no `refs/heads/*` fetch refspec, so one branch cannot be fetched by name. {}",
                self.request.remote(),
                "A normal `git fetch` in the shell still works; it asks for approval."
            )
        })
    }

    /// The `git lfs` command that goes with the transfer, from the subcommand on. The
    /// remote is named here rather than spelled out: git-lfs takes its endpoint from the
    /// remote's URL, and the ways to another URL are all closed - the configuration it
    /// reads has been checked and cannot be written, `lfs.url` and `remote.*.lfsurl` are
    /// refused, and the worktree whose `.lfsconfig` it reads is named on the command line.
    fn lfs_args(&self) -> Result<Vec<String>, String> {
        Ok(match &self.request {
            GitRemoteRequest::Fetch { remote, branch, .. } => {
                let mut args = strings(&["lfs", "fetch", operand(remote)?]);
                if let Some(branch) = branch {
                    args.push(format!(
                        "refs/remotes/{}/{}",
                        operand(remote)?,
                        operand(branch)?
                    ));
                }
                args
            }
            GitRemoteRequest::Push { remote, branch, .. } => {
                let mut args = strings(&["lfs", "push", operand(remote)?]);
                args.push(format!("refs/heads/{}", operand(branch)?));
                args
            }
        })
    }

    fn full(&self, args: Vec<String>) -> Vec<String> {
        let mut command = vec![self.git.display().to_string()];
        command.extend(self.base_args());
        command.extend(args);
        command
    }

    /// The commands that talk to the remote, each a complete argument list, in the
    /// order they run: for a push LFS objects go first, for a fetch they come after.
    pub(crate) fn commands(&self) -> Result<Vec<Vec<String>>, String> {
        let transfer = self.full(self.transfer_args()?);
        if self.lfs != LfsStep::Run {
            return Ok(vec![transfer]);
        }
        let lfs = self.full(self.lfs_args()?);
        Ok(if self.request.is_push() {
            vec![lfs, transfer]
        } else {
            vec![transfer, lfs]
        })
    }

    /// The commands as one command for the approval prompt, which shows one: the single
    /// argument list, or a script of the two. Nothing is run through a shell; the script
    /// form only exists to be read.
    pub(crate) fn approval_command(&self) -> Result<Vec<String>, String> {
        let mut commands = self.commands()?;
        if commands.len() == 1 {
            return Ok(commands.remove(0));
        }
        let lines = commands
            .iter()
            .map(|command| {
                shlex::try_join(command.iter().map(String::as_str))
                    .map_err(|err| format!("could not show the command: {err}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let separator = if self.request.is_push() { " && " } else { " ; " };
        Ok(vec![
            "bash".to_string(),
            "-lc".to_string(),
            lines.join(separator),
        ])
    }

    /// One line for a person: what is transferred, and where to.
    pub(crate) fn summary(&self) -> String {
        let url = &self.display_url;
        match &self.request {
            GitRemoteRequest::Fetch {
                remote,
                branch,
                prune,
            } => {
                let what = match branch {
                    Some(branch) => format!("Fetch branch {branch} from {remote}"),
                    None => format!("Fetch from {remote}"),
                };
                let prune = if *prune {
                    ", pruning branches deleted there"
                } else {
                    ""
                };
                format!("{what}  ({url}){prune}")
            }
            GitRemoteRequest::Push {
                remote,
                branch,
                remote_branch,
                force_with_lease,
            } => {
                let target = if remote_branch == branch {
                    String::new()
                } else {
                    format!(" as {remote_branch}")
                };
                let force = if *force_with_lease {
                    ", force-with-lease: may replace the remote branch"
                } else {
                    ""
                };
                format!("Push branch {branch} to {remote}{target}  ({url}){force}")
            }
        }
    }

    /// The reason line of the approval prompt.
    pub(crate) fn approval_reason(&self) -> String {
        let lfs = match &self.lfs {
            LfsStep::Run => " Git LFS objects are transferred too.",
            LfsStep::None | LfsStep::Skip(_) => "",
        };
        format!(
            "{}. Runs outside the sandbox, with your git credentials.{lfs}",
            self.summary()
        )
    }

    /// Whether `other`, prepared again after the user answered, is what they were shown.
    pub(crate) fn same_operation(&self, other: &Self) -> bool {
        self == other
    }
}

/// The parent's environment for git: everything but `GIT_*`, which could redirect git
/// (`GIT_DIR`, `GIT_SSH_COMMAND`, `GIT_CONFIG_*`, ...), plus settings that keep git
/// from waiting for a terminal. Never the environment of the turn, which the model
/// influences.
pub(crate) fn child_env(
    parent: impl Iterator<Item = (OsString, OsString)>,
    mode: &BrokerMode,
) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = parent
        .filter(|(name, _)| {
            let name = name.to_string_lossy().to_ascii_uppercase();
            // The token Codex talks to its own endpoint with is not git's business, and this
            // git runs outside the sandbox.
            !name.starts_with("GIT_")
                && name != "LC_ALL"
                && !codex_protocol::shell_environment::is_non_inheritable_env_var(&name)
        })
        .collect();
    for (name, value) in [
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_OPTIONAL_LOCKS", "0"),
        ("LC_ALL", "C"),
    ] {
        env.push((name.into(), value.into()));
    }
    match mode {
        BrokerMode::Product => {}
        #[cfg(test)]
        BrokerMode::Test { git_config_global } => {
            env.push(("GIT_CONFIG_GLOBAL".into(), git_config_global.into()));
            env.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
        }
    }
    env
}

/// Keeps the start and the end of a stream.
#[derive(Debug, Default)]
pub(crate) struct HeadTail {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    dropped: usize,
}

impl HeadTail {
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        let half = MAX_OUTPUT_BYTES / 2;
        let to_head = bytes.len().min(half - self.head.len());
        self.head.extend_from_slice(&bytes[..to_head]);
        self.tail.extend(&bytes[to_head..]);
        while self.tail.len() > half {
            self.tail.pop_front();
            self.dropped += 1;
        }
    }

    /// Everything, if nothing was dropped.
    fn complete(&self) -> Option<Vec<u8>> {
        (self.dropped == 0).then(|| self.head.iter().chain(&self.tail).copied().collect())
    }

    /// The output as text, with credentials redacted. Where the middle was dropped, both
    /// parts are cut back to whole lines first, so that no URL is left half in view with
    /// its credential out of the redaction's reach.
    pub(crate) fn into_text(self) -> String {
        if let Some(all) = self.complete() {
            return redact_credentials(&String::from_utf8_lossy(&all));
        }
        let head = String::from_utf8_lossy(&self.head).into_owned();
        let tail = String::from_utf8_lossy(&Vec::from(self.tail)).into_owned();
        let head = head.rfind('\n').map_or("", |end| &head[..end]);
        let tail = tail.find('\n').map_or("", |start| &tail[start + 1..]);
        format!(
            "{}\n[... about {} bytes of output omitted ...]\n{}",
            redact_credentials(head),
            self.dropped,
            redact_credentials(tail)
        )
    }
}

/// Replaces what looks like a credential in `text`: the login of a URL when it has a
/// password (`scheme://user:secret@`) or is long enough to be a token, and the value of
/// an `Authorization` header.
pub(crate) fn redact_credentials(text: &str) -> String {
    const TOKEN_LEN: usize = 20;
    let mut redacted = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let lower = line.to_ascii_lowercase();
        let line = match lower.find("authorization:") {
            Some(position) => {
                let end = position + "authorization:".len();
                let newline = if line.ends_with('\n') { "\n" } else { "" };
                format!("{} ***{newline}", &line[..end])
            }
            None => line.to_string(),
        };
        let mut rest = line.as_str();
        while let Some(position) = rest.find("://") {
            let (before, after) = rest.split_at(position + 3);
            redacted.push_str(before);
            let end = after
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '/' | '"' | '\'' | '?' | '#' | '<' | '>')
                })
                .unwrap_or(after.len());
            let (authority, remainder) = after.split_at(end);
            match authority.rsplit_once('@') {
                Some((login, host)) if login.contains(':') || login.len() >= TOKEN_LEN => {
                    redacted.push_str("***@");
                    redacted.push_str(host);
                }
                _ => redacted.push_str(authority),
            }
            rest = remainder;
        }
        redacted.push_str(rest);
    }
    redacted
}

/// How one git command ended.
#[derive(Debug, PartialEq, Eq)]
enum RunStatus {
    Exited(Option<i32>),
    TimedOut,
    Cancelled,
    NotStarted(String),
}

struct Run {
    status: RunStatus,
    output: HeadTail,
}

impl Run {
    fn succeeded(&self) -> bool {
        self.status == RunStatus::Exited(Some(0))
    }
}

/// Runs git with `args` after the hardening options: in the parent, unsandboxed, in the
/// top of the worktree, with no terminal and no input, in a process group of its own
/// that is killed on timeout or when the turn is interrupted. A deadline that is already
/// spent when the command finishes is a timeout, never a success.
async fn run_git(
    plan: &GitRemotePlan,
    args: Vec<String>,
    cancel: &CancellationToken,
    timeout: Duration,
) -> Run {
    let not_started = |problem: String| Run {
        status: RunStatus::NotStarted(problem),
        output: HeadTail::default(),
    };
    let (mut reader, writer) = match std::io::pipe() {
        Ok(pipe) => pipe,
        Err(err) => return not_started(err.to_string()),
    };
    let stderr = match writer.try_clone() {
        Ok(stderr) => stderr,
        Err(err) => return not_started(err.to_string()),
    };
    let mut command = tokio::process::Command::new(&plan.git);
    command
        .args(plan.base_args())
        .args(args)
        .current_dir(&plan.repo.worktree_top)
        .env_clear()
        .envs(child_env(std::env::vars_os(), &plan.mode))
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(stderr)
        .kill_on_drop(true);
    // A session of its own: no controlling terminal for ssh or a credential helper to
    // prompt on behind the UI, and one process group to kill.
    #[cfg(unix)]
    unsafe {
        command.pre_exec(codex_utils_pty::process_group::detach_from_tty);
    }
    // The budget starts here, so a command that is already over it when it finishes
    // cannot be reported as one that ran inside it.
    let budget_started_at = tokio::time::Instant::now();
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => return not_started(err.to_string()),
    };
    // The command holds the write ends of the pipe; the reader sees the end only once
    // they are closed here too.
    drop(command);

    let captured = Arc::new(Mutex::new(HeadTail::default()));
    let reader_task = tokio::task::spawn_blocking({
        let captured = Arc::clone(&captured);
        move || {
            use std::io::Read;
            let mut buffer = [0u8; 8192];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => captured
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(&buffer[..read]),
                }
            }
        }
    });

    let status = tokio::select! {
        biased;
        _ = cancel.cancelled() => RunStatus::Cancelled,
        _ = tokio::time::sleep(timeout) => RunStatus::TimedOut,
        status = child.wait() => RunStatus::Exited(status.ok().and_then(|status| status.code())),
    };
    // The timer arms one poll after the deadline is set, so a command that was already
    // running when the budget ran out can be reaped before the timer branch is eligible.
    // The deadline wins that tie, which also covers a budget of zero: the command was
    // never allowed to run.
    let status = match status {
        RunStatus::Exited(_) if budget_started_at.elapsed() >= timeout => RunStatus::TimedOut,
        status => status,
    };
    if !matches!(status, RunStatus::Exited(_)) {
        if let Some(pid) = child.id() {
            let _ = codex_utils_pty::process_group::kill_process_group(pid);
        }
        let _ = child.kill().await;
    }
    // A helper that outlives git may keep the pipe open; do not wait for it.
    let _ = tokio::time::timeout(Duration::from_secs(2), reader_task).await;
    let output = std::mem::take(&mut *captured.lock().unwrap_or_else(PoisonError::into_inner));
    Run { status, output }
}

/// What the model gets back: the output of the commands, and nothing else.
#[derive(Debug)]
pub(crate) struct GitRemoteOutput {
    pub(crate) text: String,
    pub(crate) success: bool,
}

fn report(text: &mut String, args: &[String], run: Run) -> bool {
    let succeeded = run.succeeded();
    let status = match &run.status {
        RunStatus::Exited(Some(code)) => format!("exit code: {code}"),
        RunStatus::Exited(None) => "ended by a signal".to_string(),
        RunStatus::TimedOut => format!(
            "killed: it ran longer than {} minutes",
            GIT_COMMAND_TIMEOUT.as_secs() / 60
        ),
        RunStatus::Cancelled => "killed: the turn was interrupted".to_string(),
        RunStatus::NotStarted(problem) => format!("could not be started: {problem}"),
    };
    let output = run.output.into_text();
    text.push_str(&format!("$ git {}\n{status}\n", args.join(" ")));
    if !output.trim().is_empty() {
        text.push_str(output.trim_end());
        text.push('\n');
    }
    text.push('\n');
    succeeded
}

/// Why `git lfs` must not be run now, if it must not: git-lfs is missing, or a
/// `.lfsconfig` that git-lfs may read (the file, or the one in the index or in `HEAD`,
/// which it falls back to) moves the endpoint.
async fn lfs_problem(
    plan: &GitRemotePlan,
    cancel: &CancellationToken,
    timeout: Duration,
) -> Option<String> {
    if let Some(problem) = working_lfs_config_problem(&plan.repo) {
        return Some(format!("`.lfsconfig`: {problem}"));
    }
    for object in [":.lfsconfig", "HEAD:.lfsconfig"] {
        let args = strings(&["cat-file", "blob", object]);
        let run = run_git(plan, args, cancel, timeout).await;
        if !run.succeeded() {
            // Not there: the usual case.
            continue;
        }
        let problem = match run.output.complete().map(String::from_utf8) {
            Some(Ok(contents)) => lfs_config_problem(&contents),
            _ => Some("it could not be read".to_string()),
        };
        if let Some(problem) = problem {
            return Some(format!("`.lfsconfig` in {object}: {problem}"));
        }
    }
    let version = run_git(plan, strings(&["lfs", "version"]), cancel, timeout).await;
    (!version.succeeded()).then(|| "`git lfs` is not installed".to_string())
}

/// Runs an approved plan. Nothing happens after a successful transfer: no merge, no
/// checkout.
pub(crate) async fn execute(
    plan: &GitRemotePlan,
    cancel: &CancellationToken,
    timeout: Duration,
) -> GitRemoteOutput {
    let mut text = String::new();
    let (transfer_args, lfs_args) = match (plan.transfer_args(), plan.lfs_args()) {
        (Ok(transfer), Ok(lfs)) => (transfer, lfs),
        (Err(problem), _) | (_, Err(problem)) => {
            return GitRemoteOutput {
                text: format!("git_remote refused: {problem}"),
                success: false,
            };
        }
    };
    let mut lfs = plan.lfs.clone();
    if lfs == LfsStep::Run
        && let Some(problem) = lfs_problem(plan, cancel, timeout).await
    {
        if plan.request.is_push() {
            return GitRemoteOutput {
                text: format!(
                    "git_remote refused, nothing was pushed: the repository uses Git LFS, and {problem}. A normal `git push` in the shell still works; it asks for approval."
                ),
                success: false,
            };
        }
        lfs = LfsStep::Skip(problem);
    }

    let mut success = true;
    if plan.request.is_push() && lfs == LfsStep::Run {
        let run = run_git(plan, lfs_args.clone(), cancel, timeout).await;
        if !report(&mut text, &lfs_args, run) {
            text.push_str("Git LFS objects could not be pushed, so the branch was not pushed.\n");
            return GitRemoteOutput {
                text,
                success: false,
            };
        }
    }
    let run = run_git(plan, transfer_args.clone(), cancel, timeout).await;
    success &= report(&mut text, &transfer_args, run);
    if success && !plan.request.is_push() {
        match &lfs {
            LfsStep::Run => {
                let run = run_git(plan, lfs_args.clone(), cancel, timeout).await;
                if !report(&mut text, &lfs_args, run) {
                    text.push_str(
                        "The fetch itself succeeded; only the Git LFS objects were not fetched.\n",
                    );
                }
            }
            LfsStep::Skip(problem) => text.push_str(&format!(
                "Git LFS objects were not fetched: {problem}. `git lfs fetch` in the shell asks for approval.\n"
            )),
            LfsStep::None => {}
        }
    }
    if !success {
        text.push_str(
            "If git could not sign in: prompts are off here, so the user has to run the same git command once in their own terminal to sign in.\n",
        );
    }
    GitRemoteOutput { text, success }
}

#[cfg(test)]
#[path = "git_remote_tests.rs"]
mod tests;
