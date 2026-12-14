//! boa-codex: keeps model-driven filesystem access inside the launch directory
//! until the user approves another path.
//!
//! The confinement is installed once per process, at startup, and narrows every
//! *baseline* permission profile, so `--yolo`, allow rules and profile switches
//! cannot widen it. Paths the user approves are session grants layered on top.
//! *Model-driven* commands never run unsandboxed while it is active. The
//! `allow_outside_reads` / `allow_outside_writes` features lift it.
//!
//! What does not go through a model command does not go through the sandbox either: the
//! git calls Codex makes itself (repository discovery, branch and status for the prompt,
//! the baseline commit), the `git_remote` broker, MCP servers, hooks, the `!` commands the
//! user types, the programs that fetch a provider or gateway token, and the helper programs
//! named in the user's own configuration (`notify`, an MCP server's `http_headers_helper`).
//! Those run as the user, outside the sandbox, which is why a command must not be able to
//! write what those programs read: see [`GIT_READ_ONLY`] and the git entries in
//! [`CwdConfinement::confine`].

use std::path::Path;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::sync::RwLock;

use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;

use crate::models::AdditionalPermissionProfile;
use crate::models::FileSystemPermissions;
use crate::models::PermissionProfile;
use crate::permissions::FileSystemAccessMode;
use crate::permissions::FileSystemPath;
use crate::permissions::FileSystemSandboxEntry;
use crate::permissions::FileSystemSandboxKind;
use crate::permissions::FileSystemSandboxPolicy;
use crate::permissions::FileSystemSpecialPath;
use crate::permissions::NetworkSandboxPolicy;

/// Installed software that commands need to read in order to run at all, in
/// addition to the sandbox's own platform defaults. No user data lives here.
#[cfg(target_os = "macos")]
const TOOLCHAIN_READ_ROOTS: &[&str] = &["/Library/Developer"];
#[cfg(not(target_os = "macos"))]
const TOOLCHAIN_READ_ROOTS: &[&str] = &[];

/// Prefixes where a package manager installs software, and the only parts of them
/// that commands may read: the programs and the libraries they load. `var` and `etc`
/// in the same prefixes hold the data and configuration of the services those packages
/// install, which is not "installed software", so they stay outside the confinement
/// until the user approves one.
#[cfg(target_os = "macos")]
const TOOLCHAIN_PACKAGE_PREFIXES: &[&str] = &["/opt/homebrew", "/usr/local"];
#[cfg(target_os = "macos")]
const TOOLCHAIN_PACKAGE_DIRS: &[&str] = &[
    "bin",
    "sbin",
    "lib",
    "libexec",
    "opt",
    "Cellar",
    "share",
    "include",
    "Frameworks",
];
#[cfg(not(target_os = "macos"))]
const TOOLCHAIN_PACKAGE_PREFIXES: &[&str] = &[];
#[cfg(not(target_os = "macos"))]
const TOOLCHAIN_PACKAGE_DIRS: &[&str] = &[];

/// The read roots of [`TOOLCHAIN_READ_ROOTS`] and of every program folder of the
/// package prefixes, as path strings.
fn toolchain_read_roots() -> Vec<std::path::PathBuf> {
    TOOLCHAIN_READ_ROOTS
        .iter()
        .map(std::path::PathBuf::from)
        .chain(
            TOOLCHAIN_PACKAGE_PREFIXES
                .iter()
                .flat_map(|prefix| {
                    TOOLCHAIN_PACKAGE_DIRS
                        .iter()
                        .map(move |dir| format!("{prefix}/{dir}"))
                })
                .map(std::path::PathBuf::from),
        )
        .collect()
}

/// Where Linux keeps the resolver configuration that `/etc/resolv.conf` points to. The
/// sandbox shows `/etc` but not `/run`, so without these a command that is allowed the
/// network still cannot look up a name. Addresses of name servers only; no user data.
#[cfg(target_os = "linux")]
const RESOLVER_READ_ROOTS: &[&str] = &[
    "/run/systemd/resolve",
    "/run/NetworkManager",
    "/run/resolvconf",
    "/run/dnsmasq",
    "/var/run/systemd/resolve",
];
#[cfg(not(target_os = "linux"))]
const RESOLVER_READ_ROOTS: &[&str] = &[];

/// The Rust toolchains in the user's home, which building needs to read.
const HOME_TOOLCHAIN_READ_ROOTS: &[&str] = &[".rustup"];

/// Cargo's download caches, inside its home. Outside the launch directory they are not
/// writable by default: sources unpacked there are compiled, and their build scripts run,
/// by every later `cargo build` on this machine, outside any sandbox. An approved cargo
/// network command (`cargo fetch`, ...) gets them for that run, see
/// [`cargo_cache_write_roots`]; anything else has to ask.
const CARGO_CACHES: &[&str] = &["registry", "git"];

/// Registry tokens in cargo's home: hidden although the folder around them is readable.
const CARGO_SECRET_FILES: &[&str] = &["credentials.toml", "credentials"];

/// Where a Rust project started without `CARGO_HOME` keeps cargo's downloads: in the
/// launch directory, like `node_modules`, so that building never writes outside it.
const PROJECT_CARGO_HOME: &str = ".cargo-home";

/// Cargo's home as Codex was started: `$CARGO_HOME`, else `~/.cargo`. Commands read
/// cargo's programs and configuration from it.
fn cargo_home() -> Option<std::path::PathBuf> {
    std::env::var_os("CARGO_HOME")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".cargo"))
        })
}

/// Those of `names` that exist in cargo's home.
fn existing_in_cargo_home(names: &[&str]) -> Vec<AbsolutePathBuf> {
    let Some(cargo_home) = cargo_home() else {
        return Vec::new();
    };
    names
        .iter()
        .map(|name| cargo_home.join(name))
        .filter(|path| path.exists())
        .filter_map(|path| AbsolutePathBuf::from_absolute_path(path).ok())
        .collect()
}

/// Credentials, and what was said in other sessions, in Codex's own home: hidden although
/// the folder around them is readable. Codex reads these itself, outside the sandbox.
///
/// `shell_snapshots` is deliberately absent: the sandboxed shell sources its session's snapshot
/// before running the model's command, so the folder has to stay readable. What made it a
/// secret is kept out of the file instead - only the exports that the environment excludes
/// allow are written into it (see `shell_environment::DEFAULT_EXCLUDE_PATTERNS`) - and the file
/// is created owner-only.
const CODEX_HOME_SECRETS: &[&str] = &[
    "auth.json",
    ".env",
    ".credentials.json",
    "history.jsonl",
    "sessions",
    "archived_sessions",
    // Folders: the memories of other sessions, the logs, and the credentials that file storage
    // keeps (`secrets/gateway_oauth.json`, `secrets/*.age`). The databases live under
    // [`CODEX_HOME_DATABASES`].
    "memories",
    "memories_v2",
    "log",
    "secrets",
    // An installation id left by an older build (this one never creates it, cleanup 15).
    "installation_id",
];

/// Codex's own SQLite databases, by file name: another session's working directory, title,
/// branch, remote URL and first message, the model's log, memories and the queued user text.
/// Each one is denied together with the side files SQLite writes next to it.
///
/// Mirrors the file names in `state/src/sqlite.rs`; `codex-state` keeps them honest with
/// `runtime_db_names_are_denied_to_confined_commands`.
pub const CODEX_HOME_DATABASES: &[&str] = &[
    "logs_2.sqlite",
    "goals_1.sqlite",
    "memories_1.sqlite",
    "memories_v2_1.sqlite",
    "queue_1.sqlite",
    "state_5.sqlite",
    "thread_history_1.sqlite",
];

/// The paths one secret is hidden at: the name as it was built, and — when a symlink
/// in that name opens another location — the location it opens as well.
///
/// The sandbox denies the location a path opens; the checks that decide what a profile
/// already allows, and the prompt tags, match the name (`starts_with` on the home the
/// secret was built from). A denial written only one of the two ways is missed by the
/// other, and then `auth.json` is readable through the link while looking denied.
fn secret_denial_locations(path: AbsolutePathBuf) -> Vec<AbsolutePathBuf> {
    let mut paths = vec![path.clone()];
    if let Some(target) = codex_utils_absolute_path::symlinked_target(path.as_path())
        && let Ok(target) = AbsolutePathBuf::from_absolute_path(target)
        && !paths.contains(&target)
    {
        paths.push(target);
    }
    paths
}

/// The files SQLite writes next to a database: the write-ahead log and its index in WAL mode,
/// the rollback journal in delete mode (NFS). They hold the same rows as the database.
///
/// `codex-state` uses the same list when it makes a database it has just opened unreadable to
/// the rest of the machine.
pub const DATABASE_SIDE_FILE_SUFFIXES: &[&str] = &["-wal", "-shm", "-journal"];

/// The folders of a Codex home that hold Codex's own notes: one folder per project, plus the
/// second-generation layout.
///
/// Unlike the other secrets of the home, these are written by a confined command: the memory
/// consolidation session runs with the memory folder as its workspace root
/// (`memories/write/src/phase2.rs`), and it is the only thing that writes them.
const MEMORY_FOLDERS: &[&str] = &["memories", "memories_v2"];

/// Every entry of the Codex home at `root` that a confined command must not read.
///
/// Also what the startup sweep makes owner-only; see `core/src/private_home.rs`.
pub fn codex_home_secret_paths(root: &AbsolutePathBuf) -> Vec<AbsolutePathBuf> {
    let mut paths = CODEX_HOME_SECRETS
        .iter()
        .map(|name| root.join(name))
        .collect::<Vec<_>>();
    for name in CODEX_HOME_DATABASES {
        paths.push(root.join(name));
        for suffix in DATABASE_SIDE_FILE_SUFFIXES {
            paths.push(root.join(format!("{name}{suffix}")));
        }
    }
    paths
}

/// Inside `.git`, what git executes or takes commands from: hooks, and the configuration
/// (`core.sshCommand`, `core.fsmonitor`, aliases, credential helpers, remote URLs). The
/// rest of `.git` is writable so that commands can commit; these stay read-only, or
/// a command could plant code that runs outside the sandbox the next time the user, or an
/// approved `git fetch`, runs git here. Changing them asks, like any other protected path.
///
/// boa-codex: `config.worktree` is read like `config` once `extensions.worktreeConfig` is
/// set, so it is protected too. `commondir` and `gitdir` are protected with them because
/// they say *which folder* git reads its configuration, hooks, refs and objects from: a
/// command that could write `.git/commondir` copies `objects`, `refs` and `HEAD` to
/// `evil/`, writes a `[filter]` or a `core.hooksPath` into `evil/config`, and git then runs
/// what `evil` says, unsandboxed, in Codex's own git as well as in the user's and the IDE's.
/// All of them are protected whether or not they exist: a read-only entry on a missing path
/// keeps a command from creating it (a repository without a `hooks` folder would otherwise
/// get one planted).
const GIT_READ_ONLY: &[&str] = &["config", "config.worktree", "hooks", "commondir", "gitdir"];

/// Whether `name` is one of the files [`GIT_READ_ONLY`] keeps read-only inside a git directory.
///
/// Each of them gets a mount of its own, so a name a confined command must not create is a mount
/// target: when the source is gone by the time bubblewrap mounts it, the mount has to become the
/// mask that a name which never existed gets, rather than a bind bubblewrap stops on. See
/// `refresh_reread_mount_sources` in the Linux sandbox.
pub fn is_git_read_only_name(name: &std::ffi::OsStr) -> bool {
    GIT_READ_ONLY
        .iter()
        .any(|git_name| name == std::ffi::OsStr::new(git_name))
}

/// Cargo's download caches that exist, for a command that was approved to use them.
pub fn cargo_cache_write_roots() -> Vec<AbsolutePathBuf> {
    // With a cargo home in the launch directory, nothing is downloaded anywhere else.
    if active().is_some_and(|confinement| confinement.project_cargo_home().is_some()) {
        return Vec::new();
    }
    existing_in_cargo_home(CARGO_CACHES)
}

/// Those of `names` that exist in the user's home.
fn existing_in_home(names: &[&str]) -> Vec<AbsolutePathBuf> {
    let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
        return Vec::new();
    };
    names
        .iter()
        .map(|name| home.join(name))
        .filter(|path| path.exists())
        .filter_map(|path| AbsolutePathBuf::from_absolute_path(path).ok())
        .collect()
}

/// Read-only entries for what git executes or takes its paths from in the git directories
/// that `grants` make writable: [`GIT_READ_ONLY`] in each of them, as inside the launch
/// directory, plus the `.git` pointer files of the worktrees and submodules below a granted
/// folder (see [`worktree_pointer_files`]).
/// A write grant on a path outside the roots, such as the `.git` of a repository above the
/// launch directory, would otherwise let a command plant a hook that runs unsandboxed the
/// next time the user runs git there.
///
/// A grant counts when it is a git directory itself (named `.git`, or holding `HEAD` and
/// `objects`), a folder with a `.git` directory in it, or a folder with a `.git` pointer file.
/// The names of that git directory are protected whether
/// or not they exist yet; the git directories nested below it (`worktrees/*`, `modules/**`)
/// only where they exist, because their names are not known in advance. An explicit write
/// grant on exactly one of the paths wins: the user approved changing it. Repositories that
/// the granted git directory does not name (an unrelated clone deeper in the tree) are out of
/// scope.
pub fn git_read_only_entries(grants: &[FileSystemSandboxEntry]) -> Vec<FileSystemSandboxEntry> {
    let granted_path = |entry: &FileSystemSandboxEntry| match &entry.path {
        FileSystemPath::Path { path } if entry.access == FileSystemAccessMode::Write => {
            path.to_abs_path().ok()
        }
        _ => None,
    };
    let write_grants: Vec<AbsolutePathBuf> = grants.iter().filter_map(granted_path).collect();
    let mut entries = Vec::new();
    for grant in &write_grants {
        let dot_git = grant.join(".git");
        let paths = if looks_like_git_dir(grant.as_path()) {
            git_dir_read_only_paths(grant.as_path(), /*existing_only*/ false)
        } else if dot_git.as_path().is_dir() {
            let mut paths =
                git_dir_read_only_paths(dot_git.as_path(), /*existing_only*/ false);
            paths.extend(worktree_pointer_files(grant.as_path(), dot_git.as_path()));
            paths
        } else if is_dot_git_file(dot_git.as_path()) {
            // A pointer file says which git directory this folder is run against.
            vec![dot_git.as_path().to_path_buf()]
        } else {
            continue;
        };
        for path in paths {
            let Ok(path) = AbsolutePathBuf::from_absolute_path(path) else {
                continue;
            };
            // boa-codex: no `exists()` test, so that a missing one cannot be created.
            if write_grants.contains(&path) {
                continue;
            }
            let entry = read(path);
            if !entries.contains(&entry) {
                entries.push(entry);
            }
        }
    }
    entries
}

fn looks_like_git_dir(path: &Path) -> bool {
    path.is_dir()
        && (path.file_name().is_some_and(|name| name == ".git")
            || (path.join("HEAD").is_file() && path.join("objects").is_dir()))
}

/// Git directories inside `git_dir` whose names come from the repository rather than from a
/// fixed list: `worktrees/<name>` for a linked worktree and `modules/<name>` for a submodule,
/// including the worktrees and modules of those. Each is a git directory with its own
/// `config`, `hooks`, `commondir` and `gitdir`. Symlinks are not followed.
fn nested_git_dirs(git_dir: &Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![git_dir.join("modules"), git_dir.join("worktrees")];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path
                .symlink_metadata()
                .is_ok_and(|metadata| metadata.is_dir())
            {
                continue;
            }
            folders.push(path.join("modules"));
            folders.push(path.join("worktrees"));
            found.push(path);
        }
    }
    found.sort();
    found
}

/// What git executes or takes its paths from in the git directory `git_dir` and in the git
/// directories nested below it, see [`GIT_READ_ONLY`] and [`nested_git_dirs`].
///
/// With `existing_only`, a name is protected only where it is already there. That is used for
/// every git directory but the launch directory's own and the one a grant names: their names
/// are not known in advance, and a read-only entry on a missing `modules` or `worktrees`
/// folder would keep `git submodule update --init` and `git worktree add` from creating it.
fn git_dir_read_only_paths(git_dir: &Path, existing_only: bool) -> Vec<std::path::PathBuf> {
    let mut dirs = vec![(git_dir.to_path_buf(), existing_only)];
    dirs.extend(
        nested_git_dirs(git_dir)
            .into_iter()
            .map(|dir| (dir, /*existing_only*/ true)),
    );
    dirs.iter()
        .flat_map(|(dir, existing_only)| {
            let existing_only = *existing_only;
            GIT_READ_ONLY
                .iter()
                .map(move |name| dir.join(name))
                .filter(move |path| !existing_only || path.symlink_metadata().is_ok())
        })
        .collect()
}

/// A `.git` pointer file, as a linked worktree or a submodule has in its folder: a file named
/// `.git` that is a regular file, not a directory and not a symlink.
fn is_dot_git_file(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == ".git")
        && path
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_file())
}

/// The `.git` pointer files of the worktrees and submodules of the repository whose folder is
/// `top`, as named by the `gitdir` file of each git directory inside `git_dir`. git reads the
/// git directory they name when it is run in that folder, so rewriting one moves that folder's
/// `config` and `hooks` out of the protected set.
///
/// Only an existing regular file inside `top` is returned: the folder where a new worktree or
/// submodule will go has to stay creatable, and a git directory outside the confinement's
/// roots is not this confinement's to protect.
fn worktree_pointer_files(top: &Path, git_dir: &Path) -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    for dir in std::iter::once(git_dir.to_path_buf()).chain(nested_git_dirs(git_dir)) {
        // A linked worktree's git directory names its `.git` file in `gitdir`; a submodule's
        // has no `gitdir` and names its working folder in `core.worktree` instead.
        let target = linked_worktree_pointer(&dir).or_else(|| submodule_pointer(&dir));
        let Some(target) = target else {
            continue;
        };
        if !target.starts_with(top) || !is_dot_git_file(&target) {
            continue;
        }
        paths.push(target);
    }
    paths.sort();
    paths.dedup();
    paths
}

/// A small file of git's, read as text; `None` when it is missing, not a regular file, or
/// larger than any git writes.
fn read_small_git_file(path: &Path, limit: u64) -> Option<String> {
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() > limit {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// The `.git` file of the linked worktree whose git directory is `dir`, from its `gitdir`
/// file. A git directory's `gitdir` holds the bare path; a worktree's `.git` holds it after a
/// `gitdir:` prefix. Only an absolute path is followed: git writes the real one, and anything
/// else is a repository that made it up.
fn linked_worktree_pointer(dir: &Path) -> Option<std::path::PathBuf> {
    let contents = read_small_git_file(&dir.join("gitdir"), 4096)?;
    let first = contents.lines().next()?.trim();
    let target = Path::new(first.strip_prefix("gitdir:").unwrap_or(first).trim());
    target.is_absolute().then(|| target.to_path_buf())
}

/// The `.git` file of the submodule whose git directory is `dir`: git records the
/// submodule's folder as `core.worktree` in that git directory's `config`, relative to the git
/// directory (`worktree = ../../../sub`). Read line by line, not as full git config: a value
/// that this does not understand only means one pointer file less is protected.
fn submodule_pointer(dir: &Path) -> Option<std::path::PathBuf> {
    let contents = read_small_git_file(&dir.join("config"), 64 * 1024)?;
    let mut in_core = false;
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_core = line.eq_ignore_ascii_case("[core]");
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !in_core || !key.trim().eq_ignore_ascii_case("worktree") {
            continue;
        }
        let value = value.trim().trim_matches('"');
        let worktree = if Path::new(value).is_absolute() {
            std::path::PathBuf::from(value)
        } else {
            dir.join(value)
        };
        return Some(normalize_lexically(&worktree)?.join(".git"));
    }
    None
}

/// `path` with `.` and `..` resolved by text, without touching the file system (so without
/// following symlinks); `None` when `..` would climb above the root.
fn normalize_lexically(path: &Path) -> Option<std::path::PathBuf> {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    Some(out)
}

/// The read-only git paths of a writable launch directory `root`: what git executes in its own
/// `.git`, whether or not it exists (so that a command cannot create what it may not change),
/// the same names in every git directory nested below it, and the `.git` pointer files of its
/// worktrees and submodules. Where `.git` is a pointer file the file itself is protected and
/// there is nothing below it; where there is no `.git` at all nothing is added, so that
/// `git init` still works.
fn root_git_read_only_paths(root: &AbsolutePathBuf) -> Vec<AbsolutePathBuf> {
    let dot_git = root.join(".git");
    let paths = if dot_git.as_path().is_dir() {
        let mut paths = git_dir_read_only_paths(dot_git.as_path(), /*existing_only*/ false);
        paths.extend(worktree_pointer_files(root.as_path(), dot_git.as_path()));
        paths
    } else if is_dot_git_file(dot_git.as_path()) {
        vec![dot_git.as_path().to_path_buf()]
    } else {
        Vec::new()
    };
    paths
        .into_iter()
        .filter_map(|path| AbsolutePathBuf::from_absolute_path(path).ok())
        .collect()
}

/// A repository whose git directory lies outside the launch directory, so that git
/// cannot write it: Codex was started in a subfolder of the repository, or in a linked
/// worktree or submodule, whose `.git` is a file that points elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutsideGitDir {
    /// What git writes: the git directory and, for a linked worktree, the common
    /// directory it shares with the main one. One inside another is listed once.
    pub git_dirs: Vec<AbsolutePathBuf>,
    /// The top of the repository's files, when that is a folder above the launch
    /// directory. `None` when the launch directory is the top, or when the top holds the
    /// user's home, which is never offered for reading as a whole.
    pub worktree_root: Option<AbsolutePathBuf>,
}

/// The nearest `.git` at or above `root`, if its git directory is not `<root>/.git`:
/// a `.git` directory in a folder above, or a `.git` file (`gitdir: <path>`) in `root` or
/// above, resolved together with its `commondir`. Reads the file system in Codex itself.
pub fn find_outside_git_dir(root: &Path) -> Option<OutsideGitDir> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let holds_home = |path: &Path| home.as_deref().is_some_and(|home| home.starts_with(path));
    let (top, dot_git) = root
        .ancestors()
        .map(|dir| (dir, dir.join(".git")))
        .find(|(_, dot_git)| dot_git.symlink_metadata().is_ok())?;
    let metadata = dot_git.symlink_metadata().ok()?;
    let mut git_dirs = Vec::new();
    if metadata.is_dir() {
        if top == root {
            return None;
        }
        git_dirs.push(dot_git);
    } else if metadata.is_file() {
        let contents = std::fs::read_to_string(&dot_git).ok()?;
        let pointer = contents.lines().next()?.strip_prefix("gitdir:")?.trim();
        let git_dir = top.join(pointer).canonicalize().ok()?;
        if let Ok(common) = std::fs::read_to_string(git_dir.join("commondir"))
            && let Ok(common) = git_dir.join(common.trim()).canonicalize()
            && common.join("objects").is_dir()
        {
            git_dirs.push(common);
        }
        git_dirs.push(git_dir);
    } else {
        // A symlink: where it leads is the repository's choice, not the user's.
        return None;
    }
    // A git directory has a `HEAD`; anything else is not offered, whatever `.git` says.
    if !git_dirs
        .iter()
        .all(|dir| dir.is_dir() && dir.join("HEAD").is_file())
        || git_dirs.iter().any(|dir| holds_home(dir))
    {
        return None;
    }
    let git_dirs: Vec<AbsolutePathBuf> = git_dirs
        .iter()
        .filter(|dir| {
            !git_dirs
                .iter()
                .any(|other| other != *dir && dir.starts_with(other))
        })
        .filter_map(|dir| AbsolutePathBuf::from_absolute_path(dir).ok())
        .collect();
    let worktree_root = (top != root && !holds_home(top))
        .then(|| AbsolutePathBuf::from_absolute_path(top).ok())
        .flatten();
    (!git_dirs.is_empty()).then_some(OutsideGitDir {
        git_dirs,
        worktree_root,
    })
}

impl OutsideGitDir {
    /// What the user grants by saying yes: writing the git directories and, with
    /// `read_worktree`, reading the rest of the repository. [`git_read_only_entries`]
    /// keeps `config`, `config.worktree` and `hooks` read-only when the grant is applied.
    pub fn grant(&self, read_worktree: bool) -> Vec<FileSystemSandboxEntry> {
        self.git_dirs
            .iter()
            .map(|dir| FileSystemSandboxEntry::new(dir.clone().into(), FileSystemAccessMode::Write))
            .chain(
                self.worktree_root
                    .iter()
                    .filter(|_| read_worktree)
                    .map(|root| read(root.clone())),
            )
            .collect()
    }
}

/// boa-codex: a repository as the git remote broker sees it, found without running git.
/// All three paths are resolved (no symlinks left in them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRepository {
    /// The folder that holds `.git`: where git is run.
    pub worktree_top: std::path::PathBuf,
    /// The git directory: `<top>/.git`, or where a `.git` file points.
    pub git_dir: std::path::PathBuf,
    /// Where the configuration, refs and objects are. The same as `git_dir`, except in a
    /// linked worktree, whose git directory names the main one in `commondir`.
    pub common_dir: std::path::PathBuf,
}

/// The repository `start` is in: the nearest `.git` at or above it, as a directory or as
/// a file with a `gitdir:` pointer. Like [`find_outside_git_dir`] this reads the file
/// system in Codex itself, and a `.git` that is a symlink is not followed: where it leads
/// is the repository's choice. The search stops at the first `.git`; one that is not a
/// git directory gives `None` rather than a repository further up, which is not what the
/// folder claims to be in.
pub fn find_git_repository(start: &Path) -> Option<GitRepository> {
    // Resolved first, so that a symlink on the way up cannot stand in for a folder.
    let start = start.canonicalize().ok()?;
    let (top, dot_git) = start
        .ancestors()
        .map(|dir| (dir, dir.join(".git")))
        .find(|(_, dot_git)| dot_git.symlink_metadata().is_ok())?;
    let metadata = dot_git.symlink_metadata().ok()?;
    let git_dir = if metadata.is_dir() {
        dot_git
    } else if metadata.is_file() && metadata.len() <= 4096 {
        let contents = std::fs::read_to_string(&dot_git).ok()?;
        let pointer = contents.lines().next()?.strip_prefix("gitdir:")?.trim();
        top.join(pointer).canonicalize().ok()?
    } else {
        return None;
    };
    let common_dir = match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(common) => git_dir.join(common.trim()).canonicalize().ok()?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => git_dir.clone(),
        Err(_) => return None,
    };
    let is_git_dir = git_dir.is_dir()
        && git_dir.join("HEAD").is_file()
        && common_dir.is_dir()
        && common_dir.join("objects").is_dir();
    is_git_dir.then(|| GitRepository {
        worktree_top: top.to_path_buf(),
        git_dir,
        common_dir,
    })
}

/// One of the two files that tell git which directory to use, read the way git reads it:
/// one path and one newline, and nothing else. [`find_git_repository`] trims what it
/// reads, and git only takes the newline off, so a `commondir` holding `../evil ` would
/// have Codex check `evil/config` while git read `evil /config`. Content that is not one
/// plain path says nothing this program can act on.
fn read_pointer(path: &Path, what: &str) -> Result<Option<String>, String> {
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(format!(
                "the repository's `{what}` could not be read: {err}"
            ));
        }
    };
    // git follows a symlink here and reads whatever is on the other side, which this
    // check cannot see, so a name that is not a plain file of its own is refused.
    if !metadata.is_file() {
        return Err(format!(
            "the repository's `{what}` is not a regular file, so it is not known what git reads"
        ));
    }
    let contents = std::fs::read(path)
        .map_err(|err| format!("the repository's `{what}` could not be read: {err}"))?;
    let problem = format!("the repository's `{what}` does not hold one plain path");
    let text = String::from_utf8(contents).map_err(|_| problem.clone())?;
    let line = text.strip_suffix('\n').ok_or_else(|| problem.clone())?;
    let plain = !line.is_empty()
        && !line.starts_with([' ', '\t'])
        && !line.ends_with([' ', '\t'])
        // `char::is_control` covers the newline, the carriage return and the NUL, which
        // git would pass on to a path or treat as part of one.
        && !line.chars().any(char::is_control);
    plain.then_some(Some(line.to_string())).ok_or(problem)
}

/// Whether git uses exactly the directories `repo` names, as far as the two files that
/// name them go: the worktree's `.git`, where it is a file, and `commondir` inside the
/// git directory. Each must hold one path and one newline and nothing more (see
/// [`read_pointer`]), and the common directory must be the git directory itself or one of
/// the folders above it, so that it cannot name some other repository's configuration and
/// objects.
///
/// The git remote broker runs git outside the sandbox on this resolution and asks first.
pub fn git_reads_these_directories(repo: &GitRepository) -> Result<(), String> {
    let dot_git = repo.worktree_top.join(".git");
    // A `.git` folder names nothing: the git directory is the one that was found.
    if dot_git
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file())
    {
        let line = read_pointer(&dot_git, ".git")?
            .ok_or("the repository's `.git` file holds nothing, so git finds no repository")?;
        // `gitdir: <path>`; git takes the spaces after the colon, and only those.
        let pointer = line
            .trim_start_matches([' ', '\t'])
            .strip_prefix("gitdir:")
            .ok_or("the repository's `.git` file is not a `gitdir:` pointer")?
            .trim_start_matches([' ', '\t']);
        if pointer.is_empty() {
            return Err("the repository's `.git` file names no folder".to_string());
        }
        let named = repo
            .worktree_top
            .join(pointer)
            .canonicalize()
            .map_err(|_| "the `.git` file names a folder that is not there".to_string())?;
        if named != repo.git_dir {
            return Err(
                "the `.git` file does not name the git directory that was checked".to_string(),
            );
        }
    }
    if let Some(line) = read_pointer(&repo.git_dir.join("commondir"), "commondir")? {
        let named = repo.git_dir.join(&line).canonicalize().map_err(|_| {
            "the repository's `commondir` names a folder that is not there".to_string()
        })?;
        if named != repo.common_dir {
            return Err(
                "the repository's `commondir` does not name the git directory that was checked"
                    .to_string(),
            );
        }
        if !repo.git_dir.starts_with(&named) {
            return Err(
                "the repository's `commondir` names a folder that is neither the git directory \
                 nor one above it"
                    .to_string(),
            );
        }
    }
    Ok(())
}

/// What the user approved at startup, before there was a session to record it in: see
/// [`OutsideGitDir`]. Process-wide like [`APPROVED_PARENT_ITEMS`]; every session reads it
/// together with its own grants, so it is a session grant in all but storage.
static STARTUP_GRANTS: RwLock<Vec<FileSystemSandboxEntry>> = RwLock::new(Vec::new());

/// Replaces the startup grants. Only the interactive startup question calls this;
/// `codex exec` never asks and so never grants.
pub fn set_startup_grants(entries: Vec<FileSystemSandboxEntry>) {
    *STARTUP_GRANTS
        .write()
        .unwrap_or_else(PoisonError::into_inner) = entries;
}

/// Adds to the startup grants, keeping the ones already there. For answers the user gives
/// after startup, such as `/skills-claude`: they take effect from the next turn and last
/// for the session.
pub fn add_startup_grants(entries: Vec<FileSystemSandboxEntry>) {
    let mut grants = STARTUP_GRANTS
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    for entry in entries {
        if !grants.contains(&entry) {
            grants.push(entry);
        }
    }
}

/// The folder a "grant the whole folder" answer opens when a command asked for `path`:
/// the directory `path` is in. `None` when `path` is a directory itself, and when the
/// folder would be too wide to hand out on one answer: the home directory or anything
/// above it, or a folder directly below the root (`/tmp`, `/usr`).
pub fn folder_grant(path: &AbsolutePathBuf) -> Option<AbsolutePathBuf> {
    folder_grant_with_home(path, std::env::var_os("HOME").map(std::path::PathBuf::from))
}

fn folder_grant_with_home(
    path: &AbsolutePathBuf,
    home: Option<std::path::PathBuf>,
) -> Option<AbsolutePathBuf> {
    if path.as_path().is_dir() {
        return None;
    }
    let folder = path.as_path().parent()?;
    let depth = folder
        .components()
        .filter(|component| matches!(component, std::path::Component::Normal(_)))
        .count();
    let home_is_same_or_below = home.is_some_and(|home| home.starts_with(folder));
    if !is_narrow_folder(depth, home_is_same_or_below) {
        return None;
    }
    AbsolutePathBuf::from_absolute_path(folder).ok()
}

/// The limits of a "the whole folder" answer: at least two components deep, so that a
/// folder directly below the root is never handed out, and not the home directory or
/// anything above it.
fn is_narrow_folder(depth: usize, home_is_same_or_below: bool) -> bool {
    depth >= 2 && !home_is_same_or_below
}

/// [`folder_grant`] for a path that is only known lexically, such as the target of a patch
/// or a path in another executor: the folder `path` is in, or `None` when that folder is too
/// wide to hand out on one answer. Unlike [`folder_grant`] this never touches the
/// filesystem, so `path` may be a file that does not exist yet.
pub fn folder_grant_uri(path: &PathUri) -> Option<PathUri> {
    folder_grant_uri_with_home(path, std::env::var_os("HOME").map(std::path::PathBuf::from))
}

fn folder_grant_uri_with_home(
    path: &PathUri,
    home: Option<std::path::PathBuf>,
) -> Option<PathUri> {
    let folder = path.parent()?;
    let depth = folder.lexical_depth()?;
    let home_is_same_or_below = home
        .as_deref()
        .and_then(|home| PathUri::from_host_native_path(home).ok())
        .is_some_and(|home| home.starts_with(&folder));
    is_narrow_folder(depth, home_is_same_or_below).then_some(folder)
}

/// `permissions` with every path replaced by its [`folder_grant`]: what the user grants by
/// answering "the whole folder" to a request for these paths. `None` unless every entry
/// is a plain read or write of a path that has such a folder, so that the answer always
/// means the same thing for all of what was asked.
pub fn folder_grants(permissions: &FileSystemPermissions) -> Option<FileSystemPermissions> {
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    for entry in &permissions.entries {
        let FileSystemPath::Path { path } = &entry.path else {
            return None;
        };
        let folder = folder_grant(&path.to_abs_path().ok()?)?;
        let list = match entry.access {
            FileSystemAccessMode::Read => &mut reads,
            FileSystemAccessMode::Write => &mut writes,
            FileSystemAccessMode::Deny => return None,
        };
        if !list.contains(&folder) {
            list.push(folder);
        }
    }
    if reads.is_empty() && writes.is_empty() {
        return None;
    }
    Some(FileSystemPermissions::from_read_write_roots(
        (!reads.is_empty()).then_some(reads),
        (!writes.is_empty()).then_some(writes),
    ))
}

/// A read-only grant for `path`.
pub fn read_grant(path: AbsolutePathBuf) -> FileSystemSandboxEntry {
    read(path)
}

/// A write target too wide to put in front of the user: the root itself or a folder
/// directly below it (`/tmp`, `/usr`), the user's home or anything above it, or a folder
/// above the directories the session was launched with. Answering one of those opens every
/// file below it, which is why the "whole folder" answer is limited the same way (see
/// [`folder_grant`]) and why the offer made after a failed command is limited the same way
/// (`core/src/tools/outside_access.rs`).
///
/// The path is judged where it really is, and without case: `/users/<name>` is `$HOME` on
/// a file system that ignores case even when `$HOME` is spelled `/Users/<name>`, and a
/// folder named through a symbolic link is the folder it points at.
pub fn too_broad_write_target(path: &Path) -> bool {
    too_broad_write_target_with(
        path,
        std::env::var_os("HOME").map(std::path::PathBuf::from),
        &launch_directories(),
    )
}

/// [`too_broad_write_target`] with the home and the launch directories given, for callers
/// that have them and for tests, which must not read the environment of the test runner.
pub fn too_broad_write_target_with(
    path: &Path,
    home: Option<std::path::PathBuf>,
    roots: &[std::path::PathBuf],
) -> bool {
    // Where the text really points, so that no link and no spelling carries the request
    // out of the checks below.
    let Some(path) = resolve_as_far_as_it_exists(path) else {
        return true;
    };
    // `/`, and the folders directly below it, are one answer away from the whole machine.
    folders_below_root(&path) < 2
        || home.is_some_and(|home| is_ancestor_or_self(&path, Path::new(&home)))
        || roots
            .iter()
            .any(|root| is_ancestor_or_self(&path, root.as_path()))
}

/// The directories this process was launched with, as path values. Empty when nothing is
/// confined.
fn launch_directories() -> Vec<std::path::PathBuf> {
    active()
        .map(|confinement| {
            confinement
                .roots
                .iter()
                .map(|root| root.as_path().to_path_buf())
                .collect()
        })
        .unwrap_or_default()
}

/// `path` with every folder it names resolved to where it really is. The tail of a path
/// that does not exist yet keeps the name it was given, so the file a command was about to
/// write is still itself.
pub fn resolve_as_far_as_it_exists(path: &Path) -> Option<std::path::PathBuf> {
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        if let Ok(resolved) = current.canonicalize() {
            let mut resolved = resolved;
            for name in missing.iter().rev() {
                resolved.push(name);
            }
            return Some(resolved);
        }
        missing.push(current.file_name()?.to_owned());
        current = current.parent()?.to_path_buf();
    }
}

/// Whether `ancestor` is `path` itself or a folder above it, ignoring case: the file
/// system may be case-insensitive while `$HOME` was spelled by a person, and a comparison
/// that cared about case would let `/users/<name>` stand for someone's home directory.
pub fn is_ancestor_or_self(ancestor: &Path, path: &Path) -> bool {
    let ancestor = folder_names(ancestor);
    let path = folder_names(path);
    ancestor.len() <= path.len()
        && ancestor
            .iter()
            .zip(path.iter())
            .all(|(one, other)| one == other)
}

fn folder_names(path: &Path) -> Vec<String> {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy().to_lowercase())
        .collect()
}

/// The folders below the root in `path`.
pub fn folders_below_root(path: &Path) -> usize {
    path.components()
        .filter(|component| matches!(component, std::path::Component::Normal(_)))
        .count()
}

/// The startup grants as permissions to merge with a session's own, or `None` when
/// there are none or nothing is confined.
pub fn startup_grants() -> Option<AdditionalPermissionProfile> {
    active()?;
    let entries = STARTUP_GRANTS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    (!entries.is_empty()).then(|| AdditionalPermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries,
            glob_scan_max_depth: None,
        }),
        ..Default::default()
    })
}

static ACTIVE: OnceLock<CwdConfinement> = OnceLock::new();

/// `Some` once parent folders are gated; holds what the user agreed to load.
static APPROVED_PARENT_ITEMS: RwLock<Option<Vec<AbsolutePathBuf>>> = RwLock::new(None);

/// Starts gating `AGENTS.md` and `.codex` in parent folders, approving nothing.
pub fn gate_parent_items() {
    APPROVED_PARENT_ITEMS
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert_with(Vec::new);
}

/// Replaces the parent items the user agreed to load.
pub fn set_approved_parent_items(items: Vec<AbsolutePathBuf>) {
    *APPROVED_PARENT_ITEMS
        .write()
        .unwrap_or_else(PoisonError::into_inner) = Some(items);
}

/// The approved parent items, or `None` when parent folders are not gated.
pub fn approved_parent_items() -> Option<Vec<AbsolutePathBuf>> {
    APPROVED_PARENT_ITEMS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// The instruction file and `.codex` folder of every folder above `cwd`,
/// nearest first. Per folder only the first existing name in
/// `instruction_names` counts. Symlinks are ignored so that a repository cannot
/// use one to pull in a file from elsewhere. `codex_home` is not a parent item.
pub fn find_parent_items(
    cwd: &Path,
    codex_home: &Path,
    instruction_names: &[&str],
) -> Vec<AbsolutePathBuf> {
    let is_plain = |path: &Path, directory: bool| {
        path.symlink_metadata().is_ok_and(|metadata| {
            if directory {
                metadata.is_dir()
            } else {
                metadata.is_file()
            }
        })
    };
    let mut items = Vec::new();
    for dir in cwd.ancestors().skip(1) {
        let instructions = instruction_names
            .iter()
            .map(|name| dir.join(name))
            .find(|path| is_plain(path, /*directory*/ false));
        let dot_codex = Some(dir.join(".codex"))
            .filter(|path| path != codex_home && is_plain(path, /*directory*/ true));
        items.extend(
            instructions
                .into_iter()
                .chain(dot_codex)
                .filter_map(|path| AbsolutePathBuf::from_absolute_path(path).ok()),
        );
    }
    items
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CwdConfinement {
    /// Directories the session was launched with: the cwd and any `--add-dir`.
    roots: Vec<AbsolutePathBuf>,
    /// Codex's own files that sandboxed commands must be able to read.
    runtime_read_roots: Vec<AbsolutePathBuf>,
    /// Git's own configuration files that hold no secret, see `git_config_scan`, and the
    /// AWS CLI's configuration file, see `aws_config_scan`.
    git_config_read_roots: Vec<AbsolutePathBuf>,
    allow_outside_reads: bool,
}

impl CwdConfinement {
    /// Returns `None` when nothing is confined. Allowing outside writes also
    /// allows outside reads: the sandbox policy cannot express write-only access.
    pub fn new(
        roots: Vec<AbsolutePathBuf>,
        runtime_read_roots: Vec<AbsolutePathBuf>,
        allow_outside_reads: bool,
        allow_outside_writes: bool,
    ) -> Option<Self> {
        (!allow_outside_writes).then_some(Self {
            roots,
            runtime_read_roots,
            git_config_read_roots: Vec::new(),
            allow_outside_reads,
        })
    }

    /// Makes configuration files readable. `files` come from
    /// [`crate::git_config_scan::git_config_read_roots`] and
    /// [`crate::aws_config_scan::aws_config_read_root`], computed once at startup.
    pub fn with_git_config_read_roots(mut self, files: Vec<AbsolutePathBuf>) -> Self {
        self.git_config_read_roots = files;
        self
    }

    /// The directories the session was launched with: the cwd and any `--add-dir`.
    pub fn roots(&self) -> &[AbsolutePathBuf] {
        &self.roots
    }

    /// boa-codex: whether a command can be started in `cwd` at all: inside one of the
    /// roots, or anywhere once outside reads are allowed. Elsewhere the sandbox does not
    /// let the command read its own working directory, and it fails in ways that do not
    /// name the cause (`apply_patch`: "Failed to determine current directory"). A `cwd`
    /// that exists is judged by where it really is, so a symlink in a root that leads out
    /// of it does not count as inside.
    pub fn allows_cwd(&self, cwd: &AbsolutePathBuf) -> bool {
        if self.allow_outside_reads {
            return true;
        }
        let real = cwd.as_path().canonicalize();
        let cwd = real.as_deref().unwrap_or(cwd.as_path());
        self.roots.iter().any(|root| {
            cwd.starts_with(root.as_path())
                || root
                    .as_path()
                    .canonicalize()
                    .is_ok_and(|root| cwd.starts_with(root))
        })
    }

    /// A temporary directory commands can write to: `tmp` in the launch directory. The
    /// system's own (`/tmp`, `$TMPDIR`) is outside the confinement, and compilers and
    /// linkers need somewhere to put their scratch files.
    pub fn scratch_dir(&self) -> Option<std::path::PathBuf> {
        self.roots.first().map(|root| root.as_path().join("tmp"))
    }

    /// Where cargo keeps its downloads for this session when the user did not choose:
    /// `.cargo-home` in the launch directory, if that is a Rust project (a `Cargo.toml`
    /// in it or one folder down). `None` when `CARGO_HOME` was set at startup, which is
    /// how the user picks another place, the shared `~/.cargo` included.
    pub fn project_cargo_home(&self) -> Option<std::path::PathBuf> {
        if std::env::var_os("CARGO_HOME").is_some() {
            return None;
        }
        let root = self.roots.first()?.as_path();
        let is_rust_project = root.join("Cargo.toml").is_file()
            || std::fs::read_dir(root).is_ok_and(|entries| {
                entries
                    .flatten()
                    .any(|entry| entry.path().join("Cargo.toml").is_file())
            });
        is_rust_project.then(|| root.join(PROJECT_CARGO_HOME))
    }

    /// Narrows `profile` to this confinement. Applying it twice is harmless.
    ///
    /// `workspace_roots` binds symbolic `:workspace_roots` entries; `None` means
    /// they refer to the confinement's own roots. Whatever they are bound to, an entry
    /// that ends up outside the confinement's roots is dropped like any other grant
    /// there, so a workspace root outside the launch directory gets nothing.
    pub fn apply(
        &self,
        profile: &PermissionProfile,
        workspace_roots: Option<&[AbsolutePathBuf]>,
    ) -> PermissionProfile {
        // Commands have no network of their own; each one that needs it is
        // asked about and given it for that run only.
        let (policy, _) = profile.to_runtime_permissions();
        let policy = policy
            .materialize_project_roots_with_workspace_roots(workspace_roots.unwrap_or(&self.roots));
        PermissionProfile::from_runtime_permissions(
            &self.confine(&policy),
            NetworkSandboxPolicy::Restricted,
        )
    }

    fn confine(&self, policy: &FileSystemSandboxPolicy) -> FileSystemSandboxPolicy {
        let unrestricted = !matches!(policy.kind, FileSystemSandboxKind::Restricted);
        let mut entries = Vec::new();
        if self.allow_outside_reads {
            entries.push(special(FileSystemSpecialPath::Root));
        } else {
            entries.push(special(FileSystemSpecialPath::Minimal));
            entries.extend(
                toolchain_read_roots()
                    .into_iter()
                    .chain(RESOLVER_READ_ROOTS.iter().map(std::path::PathBuf::from))
                    .filter_map(|path| AbsolutePathBuf::from_absolute_path(path).ok())
                    .filter(|path| path.as_path().exists())
                    .chain(existing_in_home(HOME_TOOLCHAIN_READ_ROOTS))
                    .chain(
                        cargo_home()
                            .filter(|path| path.exists())
                            .and_then(|path| AbsolutePathBuf::from_absolute_path(path).ok()),
                    )
                    .chain(self.runtime_read_roots.iter().cloned())
                    .chain(self.git_config_read_roots.iter().cloned())
                    .chain(approved_parent_items().unwrap_or_default())
                    .map(|path| read(path)),
            );

        }
        // boa-codex: the secrets of the Codex home and of cargo's home are denied here, and
        // with `allow_outside_reads` on as well. That feature lifts the confinement - "stop
        // asking for reads" - it does not hand the credentials of this machine and the text of
        // the other sessions to the command. The denials are deeper than the read of `/`, and
        // the deepest entry wins.
        entries.extend(self.secret_denials());

        // What the original policy gave each root. boa-codex: decided before anything is
        // added, and the git entries of every root come last (below), so that applying
        // the confinement to its own result gives the same entries in the same order. A
        // session's profile is confined again when it is restored, and a restored profile
        // that differs from the saved one counts as a changed setting.
        let root_access: Vec<(&AbsolutePathBuf, bool, bool, bool)> = self
            .roots
            .iter()
            .map(|root| {
                let writable = unrestricted
                    || policy.can_write_local_path_with_cwd(root.as_path(), root.as_path());
                let readable = writable
                    || policy.can_read_local_path_with_cwd(root.as_path(), root.as_path());
                // boa-codex: a `.git` that is a pointer file (linked worktree, submodule)
                // says which git directory this folder is run against, so it gets a read-only
                // entry instead of the write entry below, which would let a command point the
                // folder at a git directory of its own. See [`root_git_read_only_paths`].
                let git_pointer = is_dot_git_file(root.join(".git").as_path());
                (root, readable, writable, git_pointer)
            })
            .collect();
        // What git executes in the `.git` of a writable root: read-only whether or not it
        // exists, so that a missing `hooks` or `config.worktree` cannot be created. Only in
        // a `.git` that is a directory: without one there is no repository to protect and
        // `git init` must be able to create it. A `.git` pointer file is protected as itself,
        // and so is every git directory nested below a directory (`worktrees/*`,
        // `modules/**`) and the pointer file of each of those worktrees and submodules.
        let git_read_only: Vec<FileSystemSandboxEntry> = root_access
            .iter()
            .filter(|(_, _, writable, _)| *writable)
            .flat_map(|(root, _, _, _)| root_git_read_only_paths(root))
            .map(|path| read(path))
            .collect();

        // Keep every denial, and the grants and read-only carveouts that lie
        // inside the roots, except the one on `.git`: the roots are fully
        // writable. All other grants are dropped. The read-only git entries are
        // added at the end.
        for entry in &policy.entries {
            let keep = entry.access == FileSystemAccessMode::Deny
                || (matches!(
                    &entry.path,
                    FileSystemPath::Path { path }
                        if path.to_abs_path().is_ok_and(|path| {
                            self.contains(&path) && !self.is_git_dir(&path)
                        })
                ) && !git_read_only.contains(entry));
            if keep && !entries.contains(entry) {
                entries.push(entry.clone());
            }
        }

        // The roots themselves get whatever the original policy gave them.
        for (root, readable, writable, _) in &root_access {
            let is_root_entry = |entry: &FileSystemSandboxEntry| {
                matches!(&entry.path, FileSystemPath::Path { path }
                    if path.to_abs_path().is_ok_and(|path| path == **root))
            };
            if *writable {
                // boa-codex: a read entry on the root itself comes from the read-only
                // carveouts above when the launch directory is one of them (Codex started
                // in its own home). It must not stand in for the write entry, or a profile
                // that may write the launch directory would be read-only there. Denials,
                // on the root or below it (the secrets of the Codex home), are kept.
                entries.retain(|entry| {
                    !(entry.access == FileSystemAccessMode::Read && is_root_entry(entry))
                });
            }
            let has_entry = entries.iter().any(is_root_entry);
            if *readable && !has_entry {
                let access = if *writable {
                    FileSystemAccessMode::Write
                } else {
                    FileSystemAccessMode::Read
                };
                entries.push(FileSystemSandboxEntry::new((*root).clone().into(), access));
            }
        }
        for (root, _, writable, git_pointer) in &root_access {
            if *writable && !git_pointer {
                // Without an explicit entry the sandbox protects `.git` itself.
                entries.push(FileSystemSandboxEntry::new(
                    root.join(".git").into(),
                    FileSystemAccessMode::Write,
                ));
            }
        }
        entries.extend(git_read_only);

        let mut confined = FileSystemSandboxPolicy::restricted(entries);
        confined.glob_scan_max_depth = policy.glob_scan_max_depth;
        confined
    }

    fn is_git_dir(&self, path: &AbsolutePathBuf) -> bool {
        self.roots.iter().any(|root| *path == root.join(".git"))
    }

    /// The entries that hide cargo's and Codex's credentials and the other sessions' text.
    ///
    /// They are denied whether or not they exist. `sessions` and `history.jsonl` appear with
    /// the first turn; were they denied only once they exist, the profile of a session would
    /// change after its first rollout is written, and a resumed session would not compare
    /// equal to the one that was saved. A runtime root that is a file (Codex's own executable)
    /// has nothing below it.
    fn secret_denials(&self) -> Vec<FileSystemSandboxEntry> {
        existing_in_cargo_home(CARGO_SECRET_FILES)
            .into_iter()
            .chain(
                self.runtime_read_roots
                    .iter()
                    .filter(|root| !root.as_path().is_file())
                    .flat_map(|root| codex_home_secret_paths(root))
                    // Codex's own consolidation session is rooted in the memory folder; the
                    // denials of the home must not lock it out of the folder it exists to
                    // write. Any other session still cannot read or write it.
                    .filter(|path| !self.is_own_memory_folder(path)),
            )
            // boa-codex (cleanup 09): also the location a symlink in the name opens.
            .flat_map(secret_denial_locations)
            .map(|path| FileSystemSandboxEntry::new(path.into(), FileSystemAccessMode::Deny))
            .collect()
    }

    /// Whether `path` is the memory folder of a Codex home that this confinement was installed
    /// for, and one of its roots is that folder or something inside it.
    ///
    /// Only Codex itself starts a session with a root inside its own home - the consolidation
    /// agent does (`agent_config.cwd = root; workspace_roots = vec![root]`) - and a root cannot
    /// come from a project config or from a command: the confinement is fixed at startup, and a
    /// folder granted later is a session grant, never a root. A person who starts Codex in the
    /// memory folder gets the same access, exactly as when they start it in their home.
    fn is_own_memory_folder(&self, path: &AbsolutePathBuf) -> bool {
        let name = path.as_path().file_name().and_then(|name| name.to_str());
        let is_memory_folder = MEMORY_FOLDERS.iter().any(|folder| name == Some(*folder));
        if !is_memory_folder {
            return false;
        }
        let inside_a_codex_home = self
            .runtime_read_roots
            .iter()
            .any(|home| path.as_path().parent() == Some(home.as_path()));
        let is_a_root = self.roots.iter().any(|root| {
            root.as_path() == path.as_path() || root.as_path().starts_with(path.as_path())
        });
        inside_a_codex_home && is_a_root
    }

    fn contains(&self, path: &AbsolutePathBuf) -> bool {
        self.roots
            .iter()
            .any(|root| path.as_path().starts_with(root.as_path()))
    }
}

fn special(value: FileSystemSpecialPath) -> FileSystemSandboxEntry {
    FileSystemSandboxEntry::new(
        FileSystemPath::Special { value },
        FileSystemAccessMode::Read,
    )
}

fn read(path: AbsolutePathBuf) -> FileSystemSandboxEntry {
    FileSystemSandboxEntry::new(path.into(), FileSystemAccessMode::Read)
}

/// Installs the process-wide confinement. The first call wins, so nothing that
/// runs later in the session can replace it.
pub fn install(confinement: CwdConfinement) {
    let _ = ACTIVE.set(confinement);
}

pub fn active() -> Option<&'static CwdConfinement> {
    ACTIVE.get()
}

/// Applies the installed confinement, if any, to `profile`.
pub fn confine_profile(
    profile: &PermissionProfile,
    workspace_roots: Option<&[AbsolutePathBuf]>,
) -> PermissionProfile {
    match active() {
        Some(confinement) => confinement.apply(profile, workspace_roots),
        None => profile.clone(),
    }
}

#[cfg(test)]
#[path = "cwd_confinement_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "cwd_confinement_full_access_tests.rs"]
mod full_access_tests;
