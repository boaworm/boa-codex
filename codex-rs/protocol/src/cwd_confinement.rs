//! boa-codex: keeps model-driven filesystem access inside the launch directory
//! until the user approves another path.
//!
//! The confinement is installed once per process, at startup, and narrows every
//! *baseline* permission profile, so `--yolo`, allow rules and profile switches
//! cannot widen it. Paths the user approves are session grants layered on top.
//! Commands never run unsandboxed while it is active. The
//! `allow_outside_reads` / `allow_outside_writes` features lift it.

use std::path::Path;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::sync::RwLock;

use codex_utils_absolute_path::AbsolutePathBuf;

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
const TOOLCHAIN_READ_ROOTS: &[&str] = &["/Library/Developer", "/opt/homebrew", "/usr/local"];
#[cfg(not(target_os = "macos"))]
const TOOLCHAIN_READ_ROOTS: &[&str] = &[];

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
const CODEX_HOME_SECRETS: &[&str] = &[
    "auth.json",
    ".env",
    ".credentials.json",
    "history.jsonl",
    "sessions",
    "archived_sessions",
];

/// Inside `.git`, what git executes or takes commands from: hooks, and the configuration
/// (`core.sshCommand`, `core.fsmonitor`, aliases, credential helpers, remote URLs). The
/// rest of `.git` is writable so that commands can commit; these two stay read-only, or
/// a command could plant code that runs outside the sandbox the next time the user, or an
/// approved `git fetch`, runs git here. Changing them asks, like any other protected path.
const GIT_READ_ONLY: &[&str] = &["config", "hooks"];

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
            allow_outside_reads,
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
    /// they refer to the confinement's own roots.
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
                TOOLCHAIN_READ_ROOTS
                    .iter()
                    .chain(RESOLVER_READ_ROOTS)
                    .filter_map(|path| AbsolutePathBuf::from_absolute_path(path).ok())
                    .filter(|path| path.as_path().exists())
                    .chain(existing_in_home(HOME_TOOLCHAIN_READ_ROOTS))
                    .chain(
                        cargo_home()
                            .filter(|path| path.exists())
                            .and_then(|path| AbsolutePathBuf::from_absolute_path(path).ok()),
                    )
                    .chain(self.runtime_read_roots.iter().cloned())
                    .chain(approved_parent_items().unwrap_or_default())
                    .map(|path| read(path)),
            );
            entries.extend(
                existing_in_cargo_home(CARGO_SECRET_FILES)
                    .into_iter()
                    .chain(self.runtime_read_roots.iter().flat_map(|root| {
                        CODEX_HOME_SECRETS
                            .iter()
                            .map(|name| root.join(name))
                            .filter(|path| path.as_path().exists())
                            .collect::<Vec<_>>()
                    }))
                    .map(|path| {
                        FileSystemSandboxEntry::new(path.into(), FileSystemAccessMode::Deny)
                    }),
            );
        }

        // Keep every denial, and the grants and read-only carveouts that lie
        // inside the roots, except the one on `.git`: the roots are fully
        // writable. All other grants are dropped.
        for entry in &policy.entries {
            let keep = entry.access == FileSystemAccessMode::Deny
                || matches!(
                    &entry.path,
                    FileSystemPath::Path { path }
                        if path.to_abs_path().is_ok_and(|path| {
                            self.contains(&path) && !self.is_git_dir(&path)
                        })
                );
            if keep && !entries.contains(entry) {
                entries.push(entry.clone());
            }
        }

        // The roots themselves get whatever the original policy gave them.
        for root in &self.roots {
            let writable = unrestricted
                || policy.can_write_local_path_with_cwd(root.as_path(), root.as_path());
            let readable =
                writable || policy.can_read_local_path_with_cwd(root.as_path(), root.as_path());
            let has_entry = entries.iter().any(|entry| {
                matches!(&entry.path, FileSystemPath::Path { path }
                    if path.to_abs_path().is_ok_and(|path| path == *root))
            });
            if readable && !has_entry {
                let access = if writable {
                    FileSystemAccessMode::Write
                } else {
                    FileSystemAccessMode::Read
                };
                entries.push(FileSystemSandboxEntry::new(root.clone().into(), access));
            }
            if writable {
                // Without an explicit entry the sandbox protects `.git` itself.
                entries.push(FileSystemSandboxEntry::new(
                    root.join(".git").into(),
                    FileSystemAccessMode::Write,
                ));
                entries.extend(
                    GIT_READ_ONLY
                        .iter()
                        .map(|name| root.join(".git").join(name))
                        .filter(|path| path.as_path().exists())
                        .map(read),
                );
            }
        }

        let mut confined = FileSystemSandboxPolicy::restricted(entries);
        confined.glob_scan_max_depth = policy.glob_scan_max_depth;
        confined
    }

    fn is_git_dir(&self, path: &AbsolutePathBuf) -> bool {
        self.roots.iter().any(|root| *path == root.join(".git"))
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
