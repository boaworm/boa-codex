//! Bubblewrap-based filesystem sandboxing for Linux.
//!
//! This module mirrors the semantics used by the macOS Seatbelt sandbox:
//! - the filesystem is read-only by default,
//! - explicit writable roots are layered on top, and
//! - sensitive subpaths such as `.git`, `.agents`, and `.codex` remain
//!   read-only even when their parent root is writable.
//!
//! Restricted execution also hides WSLg's duplicate distro root so it cannot
//! expose filesystem contents outside the policy's path masks. Explicit grants and
//! command paths using that alias are rejected before constructing mounts.
//!
//! The overall Linux sandbox is composed of:
//! - seccomp + `PR_SET_NO_NEW_PRIVS` applied in-process, and
//! - bubblewrap used to construct the filesystem view before exec.
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashSet;
use std::fs;
use std::fs::File;
use std::fs::Metadata;
use std::io;
use std::io::Seek;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::linux_run_main::synthetic_mount_registry_root;
use crate::proxy_lifecycle::move_fd_above_stdio;
use codex_protocol::cwd_confinement::is_git_read_only_name;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result;
use codex_protocol::permissions::FileSystemPolicyProjection;
use codex_protocol::permissions::is_protected_metadata_name;
use codex_protocol::protocol::FileSystemAccessMode;
use codex_protocol::protocol::FileSystemPath;
use codex_protocol::protocol::FileSystemSandboxPolicy;
use codex_protocol::protocol::FileSystemSpecialPath;
use codex_protocol::protocol::WritableRoot;
use codex_protocol::sandbox_gpu::SandboxGpu;
use codex_utils_absolute_path::AbsolutePathBuf;
use ignore::WalkState;
use ignore::overrides::OverrideBuilder;

/// Linux "platform defaults" that keep common system binaries and dynamic
/// libraries readable when a split filesystem policy requests `:minimal`.
///
/// These are intentionally system-level paths only (plus Nix store roots) so
/// `include_platform_defaults` does not silently widen access to user data.
pub(super) const LINUX_PLATFORM_DEFAULT_READ_ROOTS: &[&str] = &[
    "/bin",
    "/sbin",
    "/usr",
    "/etc",
    "/lib",
    "/lib64",
    "/nix/store",
    "/run/current-system/sw",
];

const MAX_UNREADABLE_GLOB_MATCHES: usize = 8192;
pub(crate) const WSL_INTEROP_DIR: &str = "/run/WSL";
pub(crate) const WSLG_DISTRO_ROOT: &str = "/mnt/wslg/distro";
/// The folder OpenSSH's own `/etc/ssh/ssh_config` pulls in with `Include`. See
/// [`append_ssh_config_dropin_copies`].
pub(crate) const SSH_CONFIG_DROPIN_DIR: &str = "/etc/ssh/ssh_config.d";
/// A drop-in larger than this is not copied: ssh configuration is a few lines, and the copy is
/// held in memory for the launch.
const MAX_SSH_CONFIG_DROPIN_BYTES: u64 = 1024 * 1024;

/// Options that control how bubblewrap is invoked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BwrapOptions {
    /// Whether to mount a fresh `/proc`; disabled by `--no-proc` or mount fallback.
    pub mount_proc: bool,
    /// Explicitly reuse the caller's PID namespace instead of creating one.
    pub inherit_pid_namespace: bool,
    /// How networking should be configured inside the bubblewrap sandbox.
    pub network_mode: BwrapNetworkMode,
    /// Hide the WSL Windows interop socket from commands with restricted filesystem access.
    pub mask_wsl_interop: bool,
    /// Whether the host exposes WSLg's duplicate distro root, which must be hidden
    /// when constructing a restricted filesystem view.
    pub mask_wslg_distro: bool,
    /// Optional maximum depth for expanding unreadable glob patterns.
    ///
    /// Keep this uncapped by default so existing nested deny-read matches are
    /// masked before the sandboxed command starts.
    pub glob_scan_max_depth: Option<usize>,
    /// GPU families the user allowed for this command, in any order: the argv
    /// they produce does not depend on the order they were named in. Empty (the
    /// default) passes no GPU device into the sandbox.
    pub gpu_families: Vec<SandboxGpu>,
    /// Root the host's GPU paths are read from: `/` for a real command, and a
    /// fake host tree for tests that have no `/dev` of their own. Only ever
    /// joined with names Codex owns, never taken from configuration.
    pub gpu_host_root: PathBuf,
    /// The sandbox helper's own executable, when this sandbox re-enters it after
    /// bubblewrap. The Linux helper runs its inner stage by exec-ing itself inside
    /// the sandbox, so a restricted-read root built from `--tmpfs /` must leave this
    /// file visible or bubblewrap cannot start the command at all.
    pub helper_executable: Option<PathBuf>,
    /// The ssh drop-in folder whose `*.conf` files are mounted as copies the sandbox user owns
    /// (see [`append_ssh_config_dropin_copies`]): [`SSH_CONFIG_DROPIN_DIR`] for a real command,
    /// which sets it explicitly. `None`, the default, mounts no copies, so an argv built in a test
    /// does not depend on the ssh configuration of the machine running it.
    pub ssh_config_dropin_dir: Option<PathBuf>,
}

impl Default for BwrapOptions {
    fn default() -> Self {
        Self {
            mount_proc: true,
            inherit_pid_namespace: false,
            network_mode: BwrapNetworkMode::FullAccess,
            mask_wsl_interop: false,
            mask_wslg_distro: false,
            glob_scan_max_depth: None,
            gpu_families: Vec::new(),
            gpu_host_root: PathBuf::from("/"),
            helper_executable: None,
            ssh_config_dropin_dir: None,
        }
    }
}

/// Network policy modes for bubblewrap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum BwrapNetworkMode {
    /// Keep access to the host network namespace.
    #[default]
    FullAccess,
    /// Remove access to the host network namespace.
    Isolated,
    /// Intended proxy-only mode.
    ///
    /// Bubblewrap enforces this by unsharing the network namespace. The
    /// proxy-routing bridge is established by the helper process after startup.
    ProxyOnly,
    /// The transparent TCP setup already isolated this command's network namespace.
    PreparedProxy,
}

impl BwrapNetworkMode {
    fn should_unshare_network(self) -> bool {
        matches!(self, Self::Isolated | Self::ProxyOnly)
    }
}

/// Fixed device nodes the `nvidia` family passes, as names inside `/dev`.
const NVIDIA_DEV_NODES: &[&str] = &[
    "nvidiactl",
    "nvidia-uvm",
    "nvidia-uvm-tools",
    "nvidia-modeset",
];

/// Directories the `nvidia` family passes: per-instance capability mounts.
const NVIDIA_DEV_DIRS: &[&str] = &["nvidia-caps"];

/// Directories the `dri` family passes: `card*`, `renderD*` and `by-path`.
const DRI_DEV_DIRS: &[&str] = &["dri"];

/// Files the NVIDIA userspace driver reads before it opens a device node.
const NVIDIA_READ_PATHS: &[&str] = &["/proc/driver/nvidia", "/sys/bus/pci", "/sys/devices"];

/// Files the DRM/KMS userspace driver reads before it opens a device node.
/// `/sys/bus/pci` holds the device links that resolve into `/sys/devices`, so
/// both are needed to open a card.
const DRI_READ_PATHS: &[&str] = &[
    "/sys/class/drm",
    "/sys/dev/char",
    "/sys/devices",
    "/sys/bus/pci",
];

/// bwrap flags that pass the requested GPU families' device nodes into `/dev`.
///
/// Each family adds only the nodes it owns that this host actually has, in a
/// fixed order, and nothing else from `/dev`. Mount these after `--dev /dev`,
/// which replaces the whole device tree with its minimal nodes.
fn gpu_device_args(options: &BwrapOptions) -> Vec<String> {
    let mut args = Vec::new();
    for (host_node, node) in gpu_dev_nodes(options) {
        // `-try` keeps a node that disappeared between the listing and the
        // mount from failing the command; the driver simply cannot use it.
        args.push("--dev-bind-try".to_string());
        args.push(host_node);
        args.push(node);
    }
    args
}

/// Host path and sandbox path of every device node the requested families own.
///
/// The names are Codex's own pattern, never a path from configuration: a family
/// is a fixed set of devices, and `/dev/nvidia<digits>` is read from the host's
/// `/dev` because the count depends on the machine.
fn gpu_dev_nodes(options: &BwrapOptions) -> Vec<(String, String)> {
    let dev_dir = options.gpu_host_root.join("dev");
    let entries = read_dir_names(&dev_dir);
    let mut nodes: Vec<(String, String)> = Vec::new();
    // The argv is the same whatever order the families were named in, so a run
    // that asks the same thing twice mounts the same way.
    let mut families = options.gpu_families.clone();
    families.sort_unstable();
    families.dedup();
    // The host path is the one bubblewrap reads; the sandbox path is always
    // `/dev/<name>`, so a fake host root still mounts at the real device path.
    let push_node = |nodes: &mut Vec<(String, String)>, name: &str| {
        nodes.push((path_to_string(&dev_dir.join(name)), format!("/dev/{name}")));
    };
    for family in &families {
        let (names, dirs): (&[&str], &[&str]) = match family {
            SandboxGpu::Nvidia => (NVIDIA_DEV_NODES, NVIDIA_DEV_DIRS),
            SandboxGpu::Dri => (&[], DRI_DEV_DIRS),
            // Metal is macOS Seatbelt's; it names no Linux device node. The
            // config loader drops it here, so this is a second line of defence.
            SandboxGpu::Metal => (&[], &[]),
        };
        for name in names {
            if entries.contains(*name) && !is_dir_entry(&dev_dir, name) {
                push_node(&mut nodes, name);
            }
        }
        if *family == SandboxGpu::Nvidia {
            // One node per GPU, numbered by the driver: /dev/nvidia0, /dev/nvidia1...
            let mut indices: Vec<u32> = entries
                .iter()
                .filter_map(|name| name.strip_prefix("nvidia"))
                .filter_map(|suffix| suffix.parse::<u32>().ok())
                .collect();
            indices.sort_unstable();
            for index in indices {
                let name = format!("nvidia{index}");
                if !is_dir_entry(&dev_dir, &name) {
                    push_node(&mut nodes, &name);
                }
            }
        }
        for name in dirs {
            if is_dir_entry(&dev_dir, name) {
                push_node(&mut nodes, name);
            }
        }
    }
    nodes
}

/// bwrap flags that make the GPU driver files readable under `--tmpfs /`.
///
/// A restricted-read policy starts from an empty root, so a sandboxed command
/// that was given a GPU still has to read the driver's own `/sys` and `/proc`
/// files before it can open a node. Only read-only binds, only for a family the
/// user asked for, and only paths this host has.
fn gpu_read_only_args(options: &BwrapOptions) -> Vec<String> {
    let mut paths: BTreeSet<&str> = BTreeSet::new();
    let mut wants_nvidia_modules = false;
    for family in &options.gpu_families {
        match family {
            SandboxGpu::Nvidia => {
                paths.extend(NVIDIA_READ_PATHS);
                wants_nvidia_modules = true;
            }
            SandboxGpu::Dri => paths.extend(DRI_READ_PATHS),
            SandboxGpu::Metal => {}
        }
    }
    let mut args = Vec::new();
    for path in paths {
        // A fresh procfs carries `/proc/driver/nvidia` with it, and mounting it
        // first would only be hidden again by `--proc /proc`.
        if options.mount_proc && path.starts_with("/proc/") {
            continue;
        }
        if !options
            .gpu_host_root
            .join(path.trim_start_matches('/'))
            .exists()
        {
            continue;
        }
        args.push("--ro-bind".to_string());
        args.push(path_to_string(
            &options.gpu_host_root.join(path.trim_start_matches('/')),
        ));
        args.push(path.to_string());
    }
    if wants_nvidia_modules {
        // Module parameters, one directory per loaded module (nvidia, nvidia-uvm,
        // nvidia-drm, ...). The driver reads these to match its own build.
        for name in read_dir_names(&options.gpu_host_root.join("sys/module")) {
            if !name.starts_with("nvidia") {
                continue;
            }
            let path = format!("/sys/module/{name}");
            args.push("--ro-bind".to_string());
            args.push(path_to_string(
                &options.gpu_host_root.join("sys").join("module").join(&name),
            ));
            args.push(path);
        }
    }
    args
}

/// Basenames of one directory, empty when it cannot be read.
fn read_dir_names(dir: &Path) -> BTreeSet<String> {
    match fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => BTreeSet::new(),
    }
}

fn is_dir_entry(dir: &Path, name: &str) -> bool {
    fs::metadata(dir.join(name)).is_ok_and(|metadata| metadata.is_dir())
}

#[derive(Debug)]
pub(crate) struct BwrapArgs {
    pub args: Vec<String>,
    pub preserved_files: Vec<File>,
    pub synthetic_mount_targets: Vec<SyntheticMountTarget>,
    /// Read-only binds of a protected metadata name whose source was only seen while the
    /// arguments were built. [`refresh_reread_mount_sources`] re-reads them just before
    /// bubblewrap starts, while the caller holds the synthetic mount registry lock.
    pub reread_mount_sources: Vec<RereadMountSource>,
}

/// A `--ro-bind <path> <path>` mount of a protected metadata name that existed while the
/// bubblewrap arguments were built.
///
/// The name can be gone by the time bubblewrap mounts it: the mount target of a protected name
/// that was missing is an empty directory, and the sandbox that created it removes that directory
/// again once its own command exits. Bubblewrap stops on a missing bind source with "Can't find
/// source path", which fails the session, so every such source is read again before the exec.
#[derive(Debug)]
pub(crate) struct RereadMountSource {
    /// The protected metadata path that was bound read-only.
    pub path: PathBuf,
    /// The path sits inside a writable root, so a source that is gone must still carry the
    /// read-only empty-directory mount the builder uses for a name that never existed: without a
    /// mount at the name the sandboxed command could create it again.
    pub mask_when_missing: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileIdentity {
    dev: u64,
    ino: u64,
}

impl FileIdentity {
    fn from_metadata(metadata: &Metadata) -> Self {
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyntheticMountTargetKind {
    EmptyFile,
    EmptyDirectory,
    /// boa-codex: a missing file that Codex creates itself with these contents before
    /// bubblewrap runs, instead of letting bubblewrap create it empty. The host sees the file
    /// while the sandbox runs, and for some names an empty one is not harmless: git stops on
    /// an empty `.git/commondir`.
    FileWithContents(&'static [u8]),
    /// boa-codex: a host path this sandbox binds read-only instead of creating. Nothing is
    /// removed afterwards: the registration only records that the path is mounted, so the mount
    /// target cleanup of another sandbox leaves it alone while ours starts and runs.
    ReadOnlyBind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SyntheticMountTarget {
    path: PathBuf,
    kind: SyntheticMountTargetKind,
    // If an empty metadata path was already present, remember its inode so
    // cleanup does not delete a real pre-existing file or directory.
    pre_existing_path: Option<FileIdentity>,
}

impl SyntheticMountTarget {
    pub(crate) fn missing(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            kind: SyntheticMountTargetKind::EmptyFile,
            pre_existing_path: None,
        }
    }

    pub(crate) fn missing_with_contents(path: &Path, contents: &'static [u8]) -> Self {
        Self {
            path: path.to_path_buf(),
            kind: SyntheticMountTargetKind::FileWithContents(contents),
            pre_existing_path: None,
        }
    }

    pub(crate) fn missing_empty_directory(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            kind: SyntheticMountTargetKind::EmptyDirectory,
            pre_existing_path: None,
        }
    }

    pub(crate) fn existing_empty_file(path: &Path, metadata: &Metadata) -> Self {
        Self {
            path: path.to_path_buf(),
            kind: SyntheticMountTargetKind::EmptyFile,
            pre_existing_path: Some(FileIdentity::from_metadata(metadata)),
        }
    }

    fn existing_empty_directory(path: &Path, metadata: &Metadata) -> Self {
        Self {
            path: path.to_path_buf(),
            kind: SyntheticMountTargetKind::EmptyDirectory,
            pre_existing_path: Some(FileIdentity::from_metadata(metadata)),
        }
    }

    /// boa-codex: hold a host directory that this sandbox mounts read-only without creating it.
    /// See [`SyntheticMountTargetKind::ReadOnlyBind`].
    pub(crate) fn read_only_bind(path: &Path, metadata: &Metadata) -> Self {
        Self {
            path: path.to_path_buf(),
            kind: SyntheticMountTargetKind::ReadOnlyBind,
            pre_existing_path: Some(FileIdentity::from_metadata(metadata)),
        }
    }

    pub(crate) fn preserves_pre_existing_path(&self) -> bool {
        self.pre_existing_path.is_some()
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn kind(&self) -> SyntheticMountTargetKind {
        self.kind
    }

    pub(crate) fn should_remove_after_bwrap(&self, metadata: &Metadata) -> bool {
        match self.kind {
            SyntheticMountTargetKind::EmptyFile => {
                if !metadata.file_type().is_file() || metadata.len() != 0 {
                    return false;
                }
            }
            SyntheticMountTargetKind::EmptyDirectory => {
                if !metadata.file_type().is_dir() {
                    return false;
                }
            }
            SyntheticMountTargetKind::FileWithContents(contents) => {
                if !metadata.file_type().is_file() || metadata.len() != contents.len() as u64 {
                    return false;
                }
            }
            // The path belongs to somebody else and only carries our mount: cleanup must leave
            // it alone, and registering it only keeps other sandboxes from removing it too early.
            SyntheticMountTargetKind::ReadOnlyBind => return false,
        }

        match self.pre_existing_path {
            Some(pre_existing_path) => pre_existing_path != FileIdentity::from_metadata(metadata),
            None => true,
        }
    }
}

/// Wrap a command with bubblewrap so the filesystem is read-only by default,
/// with explicit writable roots and read-only subpaths layered afterward.
///
/// When the policy grants full disk write access and full network access, this
/// returns `command` unchanged so we avoid unnecessary sandboxing overhead.
/// If network isolation is requested, we still wrap with bubblewrap so network
/// namespace restrictions apply while preserving full filesystem access.
pub(crate) fn create_bwrap_command_args(
    command: Vec<String>,
    file_system_sandbox_policy: &FileSystemSandboxPolicy,
    sandbox_policy_cwd: &Path,
    command_cwd: &Path,
    options: BwrapOptions,
) -> Result<BwrapArgs> {
    // Full disk write normally skips bwrap, but unreadable glob patterns still
    // need concrete bwrap masks for the matches expanded below.
    if file_system_sandbox_policy.has_full_disk_write_access()
        && file_system_sandbox_policy
            .get_unreadable_globs_with_cwd(sandbox_policy_cwd)
            .is_empty()
    {
        return if options.network_mode == BwrapNetworkMode::FullAccess {
            Ok(BwrapArgs {
                args: command,
                preserved_files: Vec::new(),
                synthetic_mount_targets: Vec::new(),
                reread_mount_sources: Vec::new(),
            })
        } else {
            Ok(create_bwrap_flags_full_filesystem(command, options))
        };
    }

    create_bwrap_flags(
        command,
        file_system_sandbox_policy,
        sandbox_policy_cwd,
        command_cwd,
        options,
    )
}

fn create_bwrap_flags_full_filesystem(command: Vec<String>, options: BwrapOptions) -> BwrapArgs {
    let mut args = vec![
        "--new-session".to_string(),
        "--die-with-parent".to_string(),
        "--bind".to_string(),
        "/".to_string(),
        "/".to_string(),
        // Preserve nodev on the root bind while exposing only standard devices.
        "--dev".to_string(),
        "/dev".to_string(),
    ];
    // A GPU the user asked for is passed through right after the minimal device
    // tree, which `--dev` replaces. Nothing else from `/dev` goes in, and the
    // root bind already leaves the driver's own files readable.
    args.extend(gpu_device_args(&options));
    args.extend([
        // Restore shared memory without exposing other host devices.
        "--bind-try".to_string(),
        "/dev/shm".to_string(),
        "/dev/shm".to_string(),
        // Always enter a fresh user namespace so root inside a container does
        // not need ambient CAP_SYS_ADMIN to create the remaining namespaces.
        "--unshare-user".to_string(),
        "--unshare-ipc".to_string(),
    ]);
    if !options.inherit_pid_namespace {
        args.push("--unshare-pid".to_string());
    }
    if options.network_mode.should_unshare_network() {
        args.push("--unshare-net".to_string());
    }
    if options.mount_proc {
        args.push("--proc".to_string());
        args.push("/proc".to_string());
    }
    let mut bwrap_args = BwrapArgs {
        args,
        preserved_files: Vec::new(),
        synthetic_mount_targets: Vec::new(),
        reread_mount_sources: Vec::new(),
    };
    if let Some(dropin_dir) = options.ssh_config_dropin_dir.as_deref() {
        append_ssh_config_dropin_copies(
            &mut bwrap_args,
            dropin_dir,
            /*mounted_view_roots*/ None,
            /*unreadable_roots*/ &[],
        );
    }
    bwrap_args.args.push("--cap-drop".to_string());
    bwrap_args.args.push("ALL".to_string());
    bwrap_args.args.push("--".to_string());
    bwrap_args.args.extend(command);
    bwrap_args
}

/// Build the bubblewrap flags (everything after `argv[0]`).
fn create_bwrap_flags(
    command: Vec<String>,
    file_system_sandbox_policy: &FileSystemSandboxPolicy,
    sandbox_policy_cwd: &Path,
    command_cwd: &Path,
    options: BwrapOptions,
) -> Result<BwrapArgs> {
    if options.mask_wslg_distro {
        let granted_paths = file_system_sandbox_policy.entries.iter().flat_map(|entry| {
            FileSystemSandboxPolicy::restricted(vec![entry.clone()])
                .get_readable_roots_with_cwd(sandbox_policy_cwd)
        });
        let executable = command
            .first()
            .filter(|executable| executable.contains('/'))
            .map(|executable| AbsolutePathBuf::resolve_path_against_base(executable, command_cwd));
        for path in granted_paths
            .map(AbsolutePathBuf::into_path_buf)
            .chain([sandbox_policy_cwd.to_path_buf(), command_cwd.to_path_buf()])
            .chain(executable.map(AbsolutePathBuf::into_path_buf))
        {
            crate::wslg::ensure_supported_path(&path)?;
        }
    }
    let BwrapArgs {
        args: filesystem_args,
        preserved_files,
        synthetic_mount_targets,
        reread_mount_sources,
    } = create_filesystem_args(
        file_system_sandbox_policy,
        sandbox_policy_cwd,
        options.clone(),
    )?;
    let normalized_command_cwd = normalize_command_cwd_for_bwrap(command_cwd);
    let mut args = Vec::new();
    args.push("--new-session".to_string());
    args.push("--die-with-parent".to_string());
    args.extend(filesystem_args);
    if options.mask_wsl_interop {
        // WSL's Windows-process bridge uses Unix sockets under /run/WSL.
        // Mask them after all filesystem binds so network access cannot bypass
        // the Linux filesystem policy by launching an unrestricted Windows process.
        args.push("--tmpfs".to_string());
        args.push(WSL_INTEROP_DIR.to_string());
    }
    if (options.mask_wsl_interop || options.mask_wslg_distro) && !options.mount_proc {
        // Without a fresh procfs, the root bind retains the host procfs.
        // Hide it so host process roots cannot restore the masked WSL views.
        args.push("--tmpfs".to_string());
        args.push("/proc".to_string());
    }
    // Request a user namespace explicitly rather than relying on bubblewrap's
    // auto-enable behavior, which is skipped when the caller runs as uid 0.
    // This also blocks host procfs root/cwd/fd links through ptrace permission
    // checks, including when a container requires retaining the host procfs.
    args.push("--unshare-user".to_string());
    if !options.inherit_pid_namespace {
        args.push("--unshare-pid".to_string());
    }
    args.push("--unshare-ipc".to_string());
    if options.network_mode.should_unshare_network() {
        args.push("--unshare-net".to_string());
    }
    // Mount a fresh /proc unless the caller explicitly disables it.
    if options.mount_proc {
        args.push("--proc".to_string());
        args.push("/proc".to_string());
    }
    if normalized_command_cwd.as_path() != command_cwd {
        // Bubblewrap otherwise inherits the helper's logical cwd, which can be
        // a symlink alias that disappears once the sandbox only mounts
        // canonical roots. Enter the canonical command cwd explicitly so
        // relative paths stay aligned with the mounted filesystem view.
        args.push("--chdir".to_string());
        args.push(path_to_string(normalized_command_cwd.as_path()));
    }
    args.push("--cap-drop".to_string());
    args.push("ALL".to_string());
    args.push("--".to_string());
    args.extend(command);
    Ok(BwrapArgs {
        args,
        preserved_files,
        synthetic_mount_targets,
        reread_mount_sources,
    })
}

/// Build the bubblewrap filesystem mounts for a given filesystem policy.
///
/// The mount order is important:
/// 1. Full-read policies, and restricted policies that explicitly read `/`,
///    use `--ro-bind / /`; other restricted-read policies start from
///    `--tmpfs /` and layer scoped `--ro-bind` mounts.
/// 2. `--dev /dev` mounts a minimal writable `/dev` with standard device nodes
///    (including `/dev/urandom`) even under a read-only root.
/// 3. Unreadable ancestors of writable roots are masked before their child
///    mounts are rebound so nested writable carveouts can be reopened safely.
/// 4. `--bind <root> <root>` re-enables writes for allowed roots, including
///    writable subpaths under `/dev` (for example, `/dev/shm`). Binding `/`
///    recreates the minimal `/dev` before applying any carveouts below it.
/// 5. `--ro-bind <subpath> <subpath>` re-applies read-only protections under
///    those writable roots so protected subpaths win.
/// 6. Nested unreadable carveouts under a writable root are masked after that
///    root is bound, and unrelated unreadable roots are masked afterward.
fn create_filesystem_args(
    file_system_sandbox_policy: &FileSystemSandboxPolicy,
    cwd: &Path,
    options: BwrapOptions,
) -> Result<BwrapArgs> {
    let daemon_directory = codex_uds::prepare_shared_daemon_socket_directory()?;
    let daemon_directories = crate::daemon_mounts::daemon_socket_mask_paths(
        &daemon_directory,
        options
            .mask_wslg_distro
            .then_some(Path::new(WSLG_DISTRO_ROOT)),
    )?;
    let resolved = file_system_sandbox_policy
        .resolve_for_enforcement(cwd, FileSystemPolicyProjection::LinuxMounts)?;
    // Bubblewrap requires bind mount targets to exist. Skip missing writable
    // roots so mixed-platform configs can keep harmless paths for other
    // environments without breaking Linux command startup.
    let mut writable_roots = resolved.writable_roots;
    writable_roots.retain(|writable_root| writable_root.root.as_path().exists());
    if writable_roots.is_empty()
        && resolved.has_full_disk_write_access
        && !resolved.unreadable_globs.is_empty()
    {
        writable_roots.push(WritableRoot {
            root: AbsolutePathBuf::from_absolute_path("/")?,
            read_only_subpaths: Vec::new(),
            protected_metadata_names: Vec::new(),
        });
    }
    let missing_auto_metadata_read_only_project_root_subpaths: HashSet<PathBuf> =
        file_system_sandbox_policy
            .entries
            .iter()
            .filter(|entry| entry.access == FileSystemAccessMode::Read)
            .filter_map(|entry| {
                let subpath = match &entry.path {
                    FileSystemPath::Special {
                        value:
                            FileSystemSpecialPath::ProjectRoots {
                                subpath: Some(subpath),
                            },
                    } => subpath,
                    _ => return None,
                };
                // Automatic repo-metadata read masks are skipped here so the
                // metadata handling below can apply the root-scoped
                // protection consistently for `.git`, `.agents`, and `.codex`.
                // User-authored `read` rules for other subpaths and `none`
                // rules should keep their normal bwrap behavior, which can mask
                // the first missing component to prevent creation under writable
                // roots.
                let project_subpath = Path::new(subpath);
                if project_subpath != Path::new(".git")
                    && project_subpath != Path::new(".agents")
                    && project_subpath != Path::new(".codex")
                {
                    return None;
                }
                let resolved = AbsolutePathBuf::resolve_path_against_base(subpath, cwd);
                (!resolved.as_path().exists()).then(|| resolved.into_path_buf())
            })
            .collect();
    let mut unreadable_roots = resolved
        .unreadable_roots
        .into_iter()
        .map(AbsolutePathBuf::into_path_buf)
        .collect::<Vec<_>>();
    // Bubblewrap can only mask concrete paths. Expand unreadable glob patterns
    // to the existing matches we can see before constructing the mount overlay;
    // core tool helpers still evaluate the original patterns directly at read time.
    unreadable_roots.extend(
        expand_unreadable_globs(
            &resolved.unreadable_globs,
            cwd,
            options.glob_scan_max_depth.or(resolved.glob_scan_max_depth),
        )?
        .into_iter()
        .map(AbsolutePathBuf::into_path_buf),
    );
    unreadable_roots.sort();
    unreadable_roots.dedup();

    // Binds of `.git`, `.agents`, `.codex` and `.aws` are decided from a stat done here. Keep
    // the paths so the source can be read again just before bubblewrap starts.
    let mut reread_mount_sources: Vec<RereadMountSource> = Vec::new();
    // The parts of the file system the sandbox view can see: filled in only for a view built
    // from `--tmpfs /`, and `None` for one that shows the whole file system. A deny mask is a
    // mount, so it can only be placed where the view has a destination; see
    // `masked_path_reaches_the_sandbox_view`.
    let mut mounted_view_roots: Option<Vec<PathBuf>> = None;
    let mut args = if resolved.has_full_disk_read_access {
        // Read-only root, then mount a minimal device tree.
        // In bubblewrap (`bubblewrap.c`, `SETUP_MOUNT_DEV`), `--dev /dev`
        // creates the standard minimal nodes: null, zero, full, random,
        // urandom, and tty. `/dev` must be mounted before writable roots so
        // explicit `/dev/*` writable binds remain visible.
        vec![
            "--ro-bind".to_string(),
            "/".to_string(),
            "/".to_string(),
            "--dev".to_string(),
            "/dev".to_string(),
        ]
    } else {
        // Start from an empty filesystem and add only the approved readable
        // roots plus a minimal `/dev`.
        let mut args = vec![
            "--tmpfs".to_string(),
            "/".to_string(),
            "--dev".to_string(),
            "/dev".to_string(),
        ];

        let mut readable_roots: BTreeSet<PathBuf> = resolved
            .readable_roots
            .into_iter()
            .map(PathBuf::from)
            .collect();
        if resolved.include_platform_defaults {
            readable_roots.extend(
                LINUX_PLATFORM_DEFAULT_READ_ROOTS
                    .iter()
                    .map(|path| PathBuf::from(*path))
                    .filter(|path| path.exists()),
            );
            if options.inherit_pid_namespace {
                // Reuse the caller's procfs, including its submount masks. Bind it
                // with the other read roots so explicit deny rules still win.
                readable_roots.insert(PathBuf::from("/proc"));
            }
        }

        // A restricted policy can still explicitly request `/`, which is
        // the broad read baseline. Explicit unreadable carveouts are
        // re-applied later.
        if readable_roots.iter().any(|root| root == Path::new("/")) {
            args = vec![
                "--ro-bind".to_string(),
                "/".to_string(),
                "/".to_string(),
                "--dev".to_string(),
                "/dev".to_string(),
            ];
        } else {
            let mut mounted_read_roots: Vec<PathBuf> = Vec::new();
            for root in readable_roots {
                if !root.exists() {
                    continue;
                }
                let containing_writable_root = writable_roots
                    .iter()
                    .filter(|writable_root| root.starts_with(writable_root.root.as_path()))
                    .max_by_key(|writable_root| path_depth(writable_root.root.as_path()));
                let Some(mount_root) = readable_root_mount_root(
                    root,
                    containing_writable_root.map(|writable_root| writable_root.root.as_path()),
                ) else {
                    continue;
                };
                // A read grant whose source is gone is not mounted at all, as it is when the path
                // was already missing here - except for a name a writable root protects, where
                // losing the mount may not hand the name back to the command inside the sandbox.
                let protects_the_name =
                    writable_root_protects_metadata_name(containing_writable_root, &mount_root);
                if let Some(source) = reread_for_metadata_path(&mount_root, protects_the_name) {
                    push_reread_mount_source(&mut reread_mount_sources, source);
                }
                args.push("--ro-bind".to_string());
                args.push(path_to_string(&mount_root));
                args.push(path_to_string(&mount_root));
                append_daemon_socket_masks(&mut args, &mount_root, &daemon_directories)?;
                mounted_read_roots.push(mount_root);
            }
            // The inner seccomp stage re-enters this helper inside the sandbox, so its
            // executable has to survive the empty root built above.
            if let Some(helper_executable) = options.helper_executable.as_deref() {
                append_sandbox_helper_executable_args(
                    &mut args,
                    helper_executable,
                    &mounted_read_roots,
                    &writable_roots,
                );
            }
            mounted_view_roots = Some(mounted_read_roots);
        }

        args
    };
    // The device nodes for a GPU the user asked for go straight after the
    // `--dev /dev` every branch above mounts, and before the writable binds
    // below, so nothing here can hide them again.
    args.extend(gpu_device_args(&options));
    if args.first().map(String::as_str) == Some("--tmpfs") {
        // A restricted-read root also hides the files the userspace drivers read
        // before they open a node. Read-only binds, requested family only.
        args.extend(gpu_read_only_args(&options));
    }
    if args[0] == "--ro-bind" {
        append_daemon_socket_masks(&mut args, Path::new("/"), &daemon_directories)?;
    }
    let mut bwrap_args = BwrapArgs {
        args,
        preserved_files: Vec::new(),
        synthetic_mount_targets: Vec::new(),
        reread_mount_sources,
    };
    let mut allowed_write_paths = Vec::with_capacity(writable_roots.len());
    for writable_root in &writable_roots {
        let root = writable_root.root.as_path();
        allowed_write_paths.push(root.to_path_buf());
        if let Some(target) = canonical_target_if_symlinked_path(root) {
            allowed_write_paths.push(target);
        }
    }
    let unreadable_paths: HashSet<PathBuf> = unreadable_roots.iter().cloned().collect();
    let mut sorted_writable_roots = writable_roots;
    sorted_writable_roots.sort_by_key(|writable_root| path_depth(writable_root.root.as_path()));
    let binds_file_system_root = sorted_writable_roots
        .iter()
        .any(|writable_root| writable_root.root.as_path() == Path::new("/"));
    // Mask only the unreadable ancestors that sit outside every writable root.
    // Unreadable paths nested under a broader writable root are applied after
    // that broader root is bound, then reopened by any deeper writable child.
    let mut unreadable_ancestors_of_writable_roots: Vec<PathBuf> = unreadable_roots
        .iter()
        .filter(|path| {
            let unreadable_root = path.as_path();
            !allowed_write_paths
                .iter()
                .any(|root| unreadable_root.starts_with(root))
                && allowed_write_paths
                    .iter()
                    .any(|root| root.starts_with(unreadable_root))
        })
        .cloned()
        .collect();
    unreadable_ancestors_of_writable_roots.sort_by_key(|path| path_depth(path));

    for unreadable_root in &unreadable_ancestors_of_writable_roots {
        append_unreadable_root_args(&mut bwrap_args, unreadable_root, &allowed_write_paths)?;
    }

    for writable_root in &sorted_writable_roots {
        let root = writable_root.root.as_path();
        let symlink_target = canonical_target_if_symlinked_path(root);
        // If a denied ancestor was already masked, recreate any missing mount
        // target parents before binding the narrower writable descendant.
        if let Some(masking_root) = unreadable_roots
            .iter()
            .map(PathBuf::as_path)
            .filter(|unreadable_root| root.starts_with(unreadable_root))
            .max_by_key(|unreadable_root| path_depth(unreadable_root))
        {
            append_mount_target_parent_dir_args(&mut bwrap_args.args, root, masking_root);
        }

        let mount_root = symlink_target.as_deref().unwrap_or(root);
        // Rebinding a root alias would also undo masks already applied to `/`.
        // The physical root is already writable; only the alias's carveouts remain.
        let redundant_root_alias =
            binds_file_system_root && root != Path::new("/") && mount_root == Path::new("/");
        if !redundant_root_alias {
            bwrap_args.args.push("--bind".to_string());
            bwrap_args.args.push(path_to_string(mount_root));
            bwrap_args.args.push(path_to_string(mount_root));
            if mount_root == Path::new("/") {
                // The root bind shadows the earlier device tree and applies nodev.
                // Recreate only standard devices before applying explicit deny masks.
                bwrap_args
                    .args
                    .extend(["--dev".to_string(), "/dev".to_string()]);
                // The root bind hid the requested GPU nodes; put them back before
                // the deny masks and writable carveouts below are applied.
                bwrap_args.args.extend(gpu_device_args(&options));
                bwrap_args.args.extend([
                    "--bind-try".to_string(),
                    "/dev/shm".to_string(),
                    "/dev/shm".to_string(),
                ]);
            }
            append_daemon_socket_masks(&mut bwrap_args.args, mount_root, &daemon_directories)?;
        }

        let mut read_only_subpaths: Vec<PathBuf> = writable_root
            .read_only_subpaths
            .iter()
            .map(|path| path.as_path().to_path_buf())
            .filter(|path| !unreadable_paths.contains(path))
            .filter(|path| !missing_auto_metadata_read_only_project_root_subpaths.contains(path))
            .collect();
        // Remember which mounts belong to a deeper writable root without dropping
        // their paths: every path must still be remapped and validated below.
        let mut deferred_read_only_subpaths: Vec<PathBuf> = read_only_subpaths
            .iter()
            .filter(|path| {
                sorted_writable_roots.iter().any(|nested_root| {
                    let nested_path = nested_root.root.as_path();
                    nested_path != root
                        && nested_path.starts_with(root)
                        && path.starts_with(nested_path)
                        && nested_root
                            .read_only_subpaths
                            .iter()
                            .any(|nested_subpath| nested_subpath.as_path() == path.as_path())
                })
            })
            .cloned()
            .collect();
        let protected_metadata_names = &writable_root.protected_metadata_names;
        append_metadata_path_masks_for_writable_root(
            &mut read_only_subpaths,
            root,
            protected_metadata_names,
        );
        if let Some(target) = &symlink_target {
            read_only_subpaths = remap_paths_for_symlink_target(read_only_subpaths, root, target);
            deferred_read_only_subpaths =
                remap_paths_for_symlink_target(deferred_read_only_subpaths, root, target);
        }
        read_only_subpaths.sort_by_key(|path| path_depth(path));
        for subpath in read_only_subpaths {
            if let Some(symlink) =
                first_writable_symlink_component_in_path(&subpath, &allowed_write_paths)
            {
                /*
                 * A read-only carveout under a writable symlink cannot be made reliable
                 * with bwrap path arguments. Binding the symlink's current target would
                 * only protect a startup-time snapshot; the sandboxed process could
                 * replace the writable symlink before it reads through the logical path.
                 */
                return Err(CodexErr::Fatal(format!(
                    "cannot enforce sandbox read-only path {} because it crosses writable symlink {}",
                    subpath.display(),
                    symlink.display()
                )));
            }
            // Defer only the mount, after the same validation as an immediate mount.
            if deferred_read_only_subpaths.contains(&subpath) {
                continue;
            }
            append_read_only_subpath_args(
                &mut bwrap_args,
                &subpath,
                &allowed_write_paths,
                &daemon_directories,
            )?;
        }
        // Protect the registry only where a writable bind exposes it. Apply
        // this before deny masks so a denied parent stays hidden, rather than
        // trying to recreate the registry beneath an already read-only tmpfs.
        let registry_root = synthetic_mount_registry_root();
        let registry_mount = if registry_root.starts_with(mount_root) {
            Some(registry_root.as_path())
        } else if mount_root.starts_with(&registry_root) {
            Some(mount_root)
        } else {
            None
        };
        if let Some(registry_mount) = registry_mount {
            fs::create_dir_all(&registry_root)?;
            bwrap_args.args.push("--ro-bind".to_string());
            bwrap_args.args.push(path_to_string(registry_mount));
            bwrap_args.args.push(path_to_string(registry_mount));
            append_daemon_socket_masks(&mut bwrap_args.args, registry_mount, &daemon_directories)?;
        }
        let mut nested_unreadable_roots: Vec<PathBuf> = unreadable_roots
            .iter()
            .filter(|path| path.starts_with(root))
            .cloned()
            .collect();
        if let Some(target) = &symlink_target {
            nested_unreadable_roots =
                remap_paths_for_symlink_target(nested_unreadable_roots, root, target);
        }
        nested_unreadable_roots.sort_by_key(|path| path_depth(path));
        for unreadable_root in nested_unreadable_roots {
            append_unreadable_root_args(&mut bwrap_args, &unreadable_root, &allowed_write_paths)?;
        }
    }

    // What a restricted view can see: the read roots mounted above, the writable roots bound
    // above, and the device tree every view gets. `None` is the view that shows the whole
    // file system, where no denied name is out of reach.
    let mounted_view_roots = mounted_view_roots.map(|mut roots| {
        roots.extend(allowed_write_paths.iter().cloned());
        roots.push(PathBuf::from("/dev"));
        roots
    });
    let mut rootless_unreadable_roots: Vec<PathBuf> = unreadable_roots
        .iter()
        // Only names the view can actually hold a mount on; the rest are already hidden by
        // the empty root, and mounting on them would stop bubblewrap before the command runs.
        .filter(|path| masked_path_reaches_the_sandbox_view(path, mounted_view_roots.as_deref()))
        .filter(|path| {
            let unreadable_root = path.as_path();
            !allowed_write_paths
                .iter()
                .any(|root| unreadable_root.starts_with(root) || root.starts_with(unreadable_root))
        })
        .cloned()
        .collect();
    rootless_unreadable_roots.sort_by_key(|path| path_depth(path));
    for unreadable_root in rootless_unreadable_roots {
        append_unreadable_root_args(&mut bwrap_args, &unreadable_root, &allowed_write_paths)?;
    }

    if options.mask_wslg_distro
        && !unreadable_roots.iter().any(|denied| {
            let distro = Path::new(WSLG_DISTRO_ROOT);
            distro.starts_with(denied)
                && !allowed_write_paths.iter().any(|root| {
                    root.starts_with(denied)
                        && (distro.starts_with(root) || root.starts_with(distro))
                })
        })
    {
        // Use the expanded masks, including symlink targets from deny globs.
        // An already hidden ancestor cannot accommodate a new child mount.
        // Otherwise apply this after every grant to exclude the duplicate view.
        bwrap_args.args.extend([
            "--perms".to_string(),
            "000".to_string(),
            "--tmpfs".to_string(),
            WSLG_DISTRO_ROOT.to_string(),
            "--remount-ro".to_string(),
            WSLG_DISTRO_ROOT.to_string(),
        ]);
    }

    if let Some(dropin_dir) = options.ssh_config_dropin_dir.as_deref() {
        append_ssh_config_dropin_copies(
            &mut bwrap_args,
            dropin_dir,
            mounted_view_roots.as_deref(),
            &unreadable_roots,
        );
    }

    Ok(bwrap_args)
}

fn append_metadata_path_masks_for_writable_root(
    read_only_subpaths: &mut Vec<PathBuf>,
    root: &Path,
    protected_metadata_names: &[String],
) {
    // boa-codex: a granted file or socket (for example `/run/docker.sock`) has no children.
    // Protecting `<socket>/.git` made bubblewrap try to create a directory under it and
    // fail every command in the session.
    if !root.is_dir() {
        return;
    }
    for name in protected_metadata_names {
        let path = root.join(name);
        if !read_only_subpaths.iter().any(|subpath| subpath == &path) {
            read_only_subpaths.push(path);
        }
    }
}

// Mask immediately after every bind that exposes the directory, before policy
// deny masks can hide its parent. Use the mount destination for read-root aliases.
fn append_daemon_socket_masks(
    args: &mut Vec<String>,
    mount_root: &Path,
    daemon_directories: &BTreeSet<PathBuf>,
) -> Result<()> {
    let source = fs::canonicalize(mount_root)?;
    for daemon_directory in daemon_directories {
        if source.starts_with(daemon_directory) {
            return Err(CodexErr::Fatal(
                "app-server socket directory cannot be a sandbox mount root".to_string(),
            ));
        }
        if let Ok(relative) = daemon_directory.strip_prefix(&source) {
            let destination = mount_root.join(relative);
            // A lossy conversion could mask a different path and expose the socket.
            let destination = destination
                .to_str()
                .ok_or_else(|| {
                    CodexErr::Fatal("app-server socket mask path must be valid UTF-8".to_string())
                })?
                .to_string();
            args.extend([
                "--perms".to_string(),
                "000".to_string(),
                "--tmpfs".to_string(),
                destination.clone(),
                "--remount-ro".to_string(),
                destination,
            ]);
        }
    }
    Ok(())
}

/// Snapshot deny-glob matches and their canonical targets for bubblewrap masks.
/// Glob overrides are relative to each pattern's static search root.
pub fn expand_unreadable_globs(
    patterns: &[String],
    cwd: &Path,
    max_depth: Option<usize>,
) -> Result<Vec<AbsolutePathBuf>> {
    if patterns.is_empty() || max_depth == Some(0) {
        return Ok(Vec::new());
    }

    // Group each pattern by the static path prefix before its first glob
    // metacharacter. That keeps scans narrow, avoids searching from `/`, and
    // lets one walk handle all patterns under the same root.
    let mut patterns_by_search_root: BTreeMap<AbsolutePathBuf, Vec<String>> = BTreeMap::new();
    for pattern in patterns {
        let Some((search_root, glob)) = split_glob_pattern(pattern, cwd) else {
            return Err(CodexErr::Fatal(format!(
                "unreadable glob `{pattern}` cannot be safely expanded; use a pattern with a non-root directory prefix"
            )));
        };
        // Follow symlink roots, but never discard a deny because inspecting its
        // search root failed. Only absent or non-directory roots have no matches.
        match fs::metadata(search_root.as_path()) {
            Ok(metadata) if metadata.is_dir() => {
                patterns_by_search_root
                    .entry(search_root)
                    .or_default()
                    .push(glob);
            }
            Ok(_) => {}
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(err) => {
                return Err(CodexErr::Fatal(format!(
                    "failed to inspect unreadable glob search root {}: {err}",
                    search_root.display()
                )));
            }
        }
    }

    // Record both the logical match and any canonical symlink target. The bwrap
    // overlay needs the resolved target to prevent a readable symlink path from
    // bypassing an unreadable glob match.
    let mut expanded_paths = BTreeSet::new();
    for (search_root, globs) in patterns_by_search_root {
        let paths = glob_files(search_root.as_path(), &globs, max_depth)?;
        for path in paths {
            if let Some(target) = canonical_target_if_symlinked_path(path.as_path()) {
                expanded_paths.insert(AbsolutePathBuf::from_absolute_path_checked(target)?);
            }
            expanded_paths.insert(path);
            if expanded_paths.len() > MAX_UNREADABLE_GLOB_MATCHES {
                return Err(CodexErr::Fatal(format!(
                    "unreadable glob expansion for {} matched more than {MAX_UNREADABLE_GLOB_MATCHES} paths",
                    search_root.display()
                )));
            }
        }
    }

    Ok(expanded_paths.into_iter().collect())
}

fn split_glob_pattern(pattern: &str, cwd: &Path) -> Option<(AbsolutePathBuf, String)> {
    // Resolve relative patterns once, then split at the first glob
    // metacharacter. The prefix becomes the search root and the suffix stays as
    // the file glob. Root-level glob scans are intentionally skipped because
    // they are too broad for startup-time sandbox construction.
    let absolute_pattern = AbsolutePathBuf::resolve_path_against_base(pattern, cwd);
    let pattern = absolute_pattern.to_string_lossy();
    let first_glob_index = pattern
        .char_indices()
        .find_map(|(index, ch)| matches!(ch, '*' | '?' | '[' | ']').then_some(index))?;
    let static_prefix = &pattern[..first_glob_index];
    if static_prefix.is_empty() || static_prefix == "/" {
        return None;
    }
    let search_root_end = if static_prefix.ends_with('/') {
        static_prefix.len() - 1
    } else {
        static_prefix.rfind('/').unwrap_or(0)
    };
    let search_root = if search_root_end == 0 {
        PathBuf::from("/")
    } else {
        PathBuf::from(&pattern[..search_root_end])
    };
    let search_root = AbsolutePathBuf::from_absolute_path_checked(search_root).ok()?;
    let glob = pattern[search_root_end + 1..].to_string();
    (!glob.is_empty()).then_some((search_root, glob))
}

fn glob_files(
    search_root: &Path,
    globs: &[String],
    max_depth: Option<usize>,
) -> Result<Vec<AbsolutePathBuf>> {
    let mut builder = OverrideBuilder::new(search_root);
    builder.allow_unclosed_class(/*yes*/ true);
    for glob in globs {
        // Anchor to the scan root; this also keeps leading `#` and `!` literal.
        let mut glob = format!("/{glob}");
        if glob.ends_with(' ') && !glob.ends_with("\\ ") {
            glob.insert(glob.len() - 1, '\\');
        }
        builder.add(&glob).map_err(|err| {
            CodexErr::Fatal(format!(
                "unreadable glob pattern is invalid for {}: {err}",
                search_root.display()
            ))
        })?;
    }
    let overrides = builder.build().map_err(|err| {
        CodexErr::Fatal(format!(
            "unreadable glob matcher failed for {}: {err}",
            search_root.display()
        ))
    })?;

    let paths = Mutex::new(Ok(Vec::new()));
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(12);
    // Include hidden and ignored files, and follow explicit symlink roots.
    // Skip child symlinks and only return regular files.
    let mut walker = ignore::WalkBuilder::new(search_root);
    walker
        .standard_filters(/*yes*/ false)
        .follow_links(/*yes*/ false)
        .max_depth(max_depth)
        .overrides(overrides)
        .threads(threads);
    let visit = |entry: std::result::Result<ignore::DirEntry, ignore::Error>| {
        let path = match entry {
            Ok(entry) => {
                if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                    return WalkState::Continue;
                }
                AbsolutePathBuf::from_absolute_path_checked(entry.into_path())
                    .map_err(CodexErr::from)
            }
            Err(err) => Err(CodexErr::Fatal(format!(
                "failed to enumerate unreadable glob paths under {}: {err}",
                search_root.display()
            ))),
        };
        let Ok(mut paths) = paths.lock() else {
            return WalkState::Quit;
        };
        match path {
            Ok(path) => {
                if let Ok(paths) = &mut *paths {
                    paths.push(path);
                }
            }
            Err(err) => {
                *paths = Err(err);
                return WalkState::Quit;
            }
        }
        WalkState::Continue
    };
    // Like rg, use the serial walk on one CPU: depth-boundary errors differ.
    if threads == 1 {
        for entry in walker.build() {
            if visit(entry) == WalkState::Quit {
                break;
            }
        }
    } else {
        walker.build_parallel().run(|| Box::new(&visit));
    }
    paths
        .into_inner()
        .map_err(|_| CodexErr::Fatal("unreadable glob scan result mutex poisoned".to_string()))?
}

fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

fn path_depth(path: &Path) -> usize {
    path.components().count()
}

/// The location a readable root is bound at, or `None` when nothing is bound for it.
///
/// Writable roots are rebound by real target below, and a restricted-read bootstrap mount
/// under one follows them to the same location. Plain read-only roots stay logical, because
/// callers may execute those paths inside bwrap, such as Bazel runfiles helper binaries.
///
/// boa-codex: inside a writable root that rule hands over whatever the name opens, and a
/// readable root there can be a symlink the command made (`keys -> ~/.ssh`) or one a cloned
/// repository shipped (`.agents -> /`). The folder behind the name is not what the policy or
/// the prompt named, and the command can repoint the link at any time from the folder it may
/// write, so such a root is bound nowhere: reading through the link finds nothing mounted
/// where it opens. The real location is granted by its own entry, approved under its own name.
///
/// Only a link *below* the writable root counts: one in the writable root's own path (a
/// project opened through `~/proj -> /data/proj`) was chosen by the user, not by a command,
/// and the writable root itself is rebound at its real target the same way.
fn readable_root_mount_root(root: PathBuf, writable_root: Option<&Path>) -> Option<PathBuf> {
    let Some(writable_root) = writable_root else {
        return Some(root);
    };
    if symlink_below(&root, writable_root) {
        return None;
    }
    Some(canonical_target_if_symlinked_path(&root).unwrap_or(root))
}

/// Whether a component of `path` strictly below `base` is a symlink.
fn symlink_below(path: &Path, base: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(base) else {
        return false;
    };
    let mut current = base.to_path_buf();
    for component in relative.components() {
        current.push(component);
        if std::fs::symlink_metadata(&current)
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            return true;
        }
    }
    false
}

fn canonical_target_if_symlinked_path(path: &Path) -> Option<PathBuf> {
    // Return the fully resolved target only when some path component is a
    // symlink. Callers use this to bind/mask the real filesystem location while
    // leaving ordinary paths in their logical form.
    let mut current = PathBuf::new();
    for component in path.components() {
        use std::path::Component;
        match component {
            Component::RootDir => {
                current.push(Path::new("/"));
                continue;
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                current.pop();
                continue;
            }
            Component::Normal(part) => current.push(part),
            Component::Prefix(_) => continue,
        }

        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(_) => return None,
        };
        if metadata.file_type().is_symlink() {
            let target = fs::canonicalize(path).ok()?;
            if target.as_path() == path {
                return None;
            }
            return Some(target);
        }
    }
    None
}

fn remap_paths_for_symlink_target(paths: Vec<PathBuf>, root: &Path, target: &Path) -> Vec<PathBuf> {
    paths
        .into_iter()
        .map(|path| {
            if let Ok(relative) = path.strip_prefix(root) {
                target.join(relative)
            } else {
                path
            }
        })
        .collect()
}

fn normalize_command_cwd_for_bwrap(command_cwd: &Path) -> PathBuf {
    command_cwd
        .canonicalize()
        .unwrap_or_else(|_| command_cwd.to_path_buf())
}

fn append_mount_target_parent_dir_args(args: &mut Vec<String>, mount_target: &Path, anchor: &Path) {
    let mount_target_dir = if mount_target.is_dir() {
        mount_target
    } else if let Some(parent) = mount_target.parent() {
        parent
    } else {
        return;
    };
    let mut mount_target_dirs: Vec<PathBuf> = mount_target_dir
        .ancestors()
        .take_while(|path| *path != anchor)
        .map(Path::to_path_buf)
        .collect();
    mount_target_dirs.reverse();
    for mount_target_dir in mount_target_dirs {
        args.push("--dir".to_string());
        args.push(path_to_string(&mount_target_dir));
    }
}

/// Keep the sandbox helper's own executable readable inside a restricted-read sandbox.
///
/// The Linux helper sandboxes a command in two stages: bubblewrap first, then it execs
/// *itself* again inside that sandbox to apply seccomp and run the command. A policy that
/// does not read `/` starts from `--tmpfs /` and mounts only the approved roots, so when the
/// helper lives outside every one of them - a `codex` in `~/.local/bin`, a test binary in the
/// cargo target dir, the executable a `--sandbox-state-json` caller names - the inner stage
/// dies with `bwrap: execvp <exe>: No such file or directory` and the command never starts.
///
/// Only the executable itself is bound, read-only, and only when no mounted root already
/// covers it: nothing else becomes visible, an executable inside a writable root keeps the
/// write access it had (and is not re-bound read-only), and a deny rule above it still wins,
/// because unreadable roots are masked after the read roots.
fn append_sandbox_helper_executable_args(
    args: &mut Vec<String>,
    helper_executable: &Path,
    mounted_read_roots: &[PathBuf],
    writable_roots: &[WritableRoot],
) {
    if !helper_executable.is_file() {
        return;
    }
    let already_mounted = mounted_read_roots
        .iter()
        .any(|root| helper_executable.starts_with(root))
        || writable_roots
            .iter()
            .any(|root| helper_executable.starts_with(root.root.as_path()));
    if already_mounted {
        return;
    }
    // The bind target has to exist, and under `--tmpfs /` nothing of the executable's own
    // folder chain does until the folders below it are created here.
    append_mount_target_parent_dir_args(args, helper_executable, Path::new("/"));
    args.push("--ro-bind".to_string());
    args.push(path_to_string(helper_executable));
    args.push(path_to_string(helper_executable));
}

/// boa-codex: every `ssh` in the sandbox stopped with
/// `Bad owner or permissions on /etc/ssh/ssh_config.d/20-systemd-ssh-proxy.conf`.
///
/// The sandbox is a user namespace that maps one user, the one running Codex, so a file owned
/// by root shows up inside as owned by the overflow user (`nobody`). OpenSSH reads
/// `/etc/ssh/ssh_config`, which on Debian, Ubuntu and Gentoo says
/// `Include /etc/ssh/ssh_config.d/*.conf`, and it refuses to run on an included file that is
/// owned by neither root nor the caller - before it looks at which host it was asked for, so
/// what the file says never matters.
///
/// Each drop-in is mounted over itself (a symlinked one over the file it opens) as a copy made
/// here, from the same bytes: inside the
/// sandbox the copy belongs to the caller and is not writable by group or others, which is
/// what ssh asks for, and ssh reads exactly the settings it reads on the host. Nothing on the
/// host changes. A drop-in the policy denies, one outside the sandbox view, and one that cannot
/// be read are left as they are.
fn append_ssh_config_dropin_copies(
    bwrap_args: &mut BwrapArgs,
    dropin_dir: &Path,
    mounted_view_roots: Option<&[PathBuf]>,
    unreadable_roots: &[PathBuf],
) {
    let Ok(entries) = fs::read_dir(dropin_dir) else {
        return;
    };
    let mut names: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        // The glob ssh includes; nothing else in the folder is read by ssh.
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "conf")
        })
        .collect();
    names.sort();
    let mut mounted: Vec<PathBuf> = Vec::new();
    for path in names {
        // A symlinked drop-in (the systemd one is) is mounted where it opens, never on the
        // link: bubblewrap creates a mount target before it moves into the new root, so an
        // absolute link such as `20-systemd-ssh-proxy.conf -> /usr/lib/systemd/...` resolves
        // against bubblewrap's own setup root, where nothing is, and the launch fails with
        // `Can't create file at ...: No such file or directory`. ssh follows the link inside
        // the sandbox and reads the copy at its target.
        let location = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if mounted.contains(&location) {
            continue;
        }
        let denied = unreadable_roots
            .iter()
            .any(|root| path.starts_with(root) || location.starts_with(root));
        if denied || !masked_path_reaches_the_sandbox_view(&path, mounted_view_roots) {
            continue;
        }
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        if !metadata.is_file() || metadata.len() > MAX_SSH_CONFIG_DROPIN_BYTES {
            continue;
        }
        let Ok(contents) = fs::read(&path) else {
            continue;
        };
        bwrap_args.args.push("--perms".to_string());
        bwrap_args.args.push("644".to_string());
        if append_bind_data_args(bwrap_args, &location, &contents).is_err() {
            // The copy could not be made: take the `--perms` back, so it does not change the
            // mount after it, and leave this drop-in as the host has it.
            bwrap_args.args.truncate(bwrap_args.args.len() - 2);
            continue;
        }
        mounted.push(location);
    }
}

/// Append mounts for a read-only path after writable-symlink validation.
fn append_read_only_subpath_args(
    bwrap_args: &mut BwrapArgs,
    subpath: &Path,
    allowed_write_paths: &[PathBuf],
    daemon_directories: &BTreeSet<PathBuf>,
) -> Result<()> {
    // boa-codex: `.git/commondir` names the folder git reads its configuration, hooks, refs
    // and objects from, which is why the confinement holds it read-only like `config`. git
    // stops with `failed to read <path>` on a `commondir` that is empty or unreadable, so the
    // empty file that masks the other missing names would break every git command in the
    // sandbox; `.` is read as the git directory itself, which is what a repository without a
    // `commondir` means. Only where the file itself is the missing part: when a folder above it
    // is missing, the mask for that folder is both simpler and stricter.
    if is_maskable_git_commondir(subpath)
        && is_within_allowed_write_paths(subpath, allowed_write_paths)
        && is_absent_or_empty_file(subpath)
        && mount_reaches_the_view(&bwrap_args.args, subpath)
    {
        append_bind_data_args(bwrap_args, subpath, GIT_COMMONDIR_SELF)?;
        match subpath.symlink_metadata() {
            Ok(metadata) if metadata.is_file() => {
                bwrap_args
                    .synthetic_mount_targets
                    .push(SyntheticMountTarget::existing_empty_file(
                        subpath, &metadata,
                    ))
            }
            // The host sees the mount target while the sandbox runs: created with `.`, git
            // outside the sandbox keeps working, where an empty one would stop it.
            _ => bwrap_args.synthetic_mount_targets.push(
                SyntheticMountTarget::missing_with_contents(subpath, GIT_COMMONDIR_SELF),
            ),
        }
        return Ok(());
    }

    if let Some(metadata) = transient_empty_metadata_path(subpath)
        && is_within_allowed_write_paths(subpath, allowed_write_paths)
    {
        // Another concurrent bwrap setup can leave an empty mount target at
        // a missing metadata path. Treat it like the missing case instead of
        // binding that transient host path as the stable source.
        match metadata {
            EmptyProtectedMetadataPath::File(metadata) => {
                append_existing_empty_file_bind_data_args(bwrap_args, subpath, &metadata)?;
            }
            EmptyProtectedMetadataPath::Directory(metadata) => {
                append_existing_empty_directory_args(bwrap_args, subpath, &metadata);
            }
        }
        return Ok(());
    }

    if !subpath.exists() {
        if let Some(first_missing_component) = find_first_non_existent_component(subpath)
            && is_within_allowed_write_paths(&first_missing_component, allowed_write_paths)
            // A read-only folder cannot take the destination this mask needs, and a confined
            // command cannot create the name there either: mounting it would stop bubblewrap
            // before the command starts, for nothing.
            && mount_reaches_the_view(&bwrap_args.args, &first_missing_component)
        {
            append_missing_read_only_subpath_args(bwrap_args, &first_missing_component)?;
        }
        return Ok(());
    }

    if is_within_allowed_write_paths(subpath, allowed_write_paths) {
        // The bind reads a host path that the sandboxed command's own root can write to, so
        // somebody can remove it before bubblewrap gets to it. Record it for the last read.
        if let Some(source) = reread_for_metadata_path(subpath, /*mask_when_missing*/ true) {
            push_reread_mount_source(&mut bwrap_args.reread_mount_sources, source);
        }
        bwrap_args.args.push("--ro-bind".to_string());
        bwrap_args.args.push(path_to_string(subpath));
        bwrap_args.args.push(path_to_string(subpath));
        append_daemon_socket_masks(&mut bwrap_args.args, subpath, daemon_directories)?;
    }
    Ok(())
}

fn append_empty_file_bind_data_args(bwrap_args: &mut BwrapArgs, path: &Path) -> Result<()> {
    // Bubblewrap consumes and closes the descriptor for each bind-data mount.
    let null_file = File::open("/dev/null")?;
    let null_fd = null_file.as_raw_fd().to_string();
    bwrap_args.preserved_files.push(null_file);
    bwrap_args.args.push("--ro-bind-data".to_string());
    bwrap_args.args.push(null_fd);
    bwrap_args.args.push(path_to_string(path));
    Ok(())
}

/// `.git/commondir`, and the content that stands in for one that is missing or empty: the git
/// directory itself. See [`append_read_only_subpath_args`].
const GIT_COMMONDIR_NAME: &str = "commondir";
/// With its newline: git takes only the newline off, and the git remote broker refuses a
/// `commondir` that is not exactly one path and one newline (see
/// `codex_protocol::cwd_confinement::git_reads_these_directories`). The host sees this file
/// while a confined command runs, so a broker run at the same time reads it too.
const GIT_COMMONDIR_SELF: &[u8] = b".\n";

/// Whether `path` is a `.git/commondir` that can be masked at all: the name that says which folder
/// git reads its configuration, hooks, refs and objects from, inside a git directory that is
/// there. See [`GIT_COMMONDIR_NAME`] and [`GIT_COMMONDIR_SELF`].
fn is_maskable_git_commondir(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name == GIT_COMMONDIR_NAME)
        && path.parent().is_some_and(|parent| parent.is_dir())
}

/// Whether `path` is absent, or an empty regular file: what a protected name that is not there
/// yet looks like, and what a concurrent sandbox run can leave behind.
fn is_absent_or_empty_file(path: &Path) -> bool {
    match path.symlink_metadata() {
        Ok(metadata) => metadata.is_file() && metadata.len() == 0,
        Err(err) if err.kind() == io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

/// Bind `contents` read-only onto `path`, from an anonymous in-memory file. Bubblewrap reads
/// the descriptor and closes it, so it is kept for the duration of the launch.
fn append_bind_data_args(bwrap_args: &mut BwrapArgs, path: &Path, contents: &[u8]) -> Result<()> {
    let fd = rustix::fs::memfd_create("codex-bind-data", rustix::fs::MemfdFlags::CLOEXEC)
        .map_err(io::Error::from)?;
    let mut file = File::from(move_fd_above_stdio(fd)?);
    file.write_all(contents)?;
    file.rewind()?;
    bwrap_args.args.push("--ro-bind-data".to_string());
    bwrap_args.args.push(file.as_raw_fd().to_string());
    bwrap_args.args.push(path_to_string(path));
    bwrap_args.preserved_files.push(file);
    Ok(())
}

fn append_empty_directory_args(bwrap_args: &mut BwrapArgs, path: &Path) {
    bwrap_args.args.push("--perms".to_string());
    bwrap_args.args.push("555".to_string());
    bwrap_args.args.push("--tmpfs".to_string());
    bwrap_args.args.push(path_to_string(path));
    bwrap_args.args.push("--remount-ro".to_string());
    bwrap_args.args.push(path_to_string(path));
}

fn append_missing_read_only_subpath_args(bwrap_args: &mut BwrapArgs, path: &Path) -> Result<()> {
    // A `commondir` that is gone when bubblewrap mounts it is the same name that never existed,
    // and its stand-in is the one git can read: the git directory itself, not the empty file.
    if is_maskable_git_commondir(path) {
        append_bind_data_args(bwrap_args, path, GIT_COMMONDIR_SELF)?;
        bwrap_args
            .synthetic_mount_targets
            .push(SyntheticMountTarget::missing_with_contents(
                path,
                GIT_COMMONDIR_SELF,
            ));
        return Ok(());
    }
    if path.file_name().is_some_and(is_protected_metadata_name) {
        append_empty_directory_args(bwrap_args, path);
        bwrap_args
            .synthetic_mount_targets
            .push(SyntheticMountTarget::missing_empty_directory(path));
        return Ok(());
    }

    append_missing_empty_file_bind_data_args(bwrap_args, path)
}

fn append_missing_empty_file_bind_data_args(bwrap_args: &mut BwrapArgs, path: &Path) -> Result<()> {
    append_empty_file_bind_data_args(bwrap_args, path)?;
    bwrap_args
        .synthetic_mount_targets
        .push(SyntheticMountTarget::missing(path));
    Ok(())
}

fn append_existing_empty_file_bind_data_args(
    bwrap_args: &mut BwrapArgs,
    path: &Path,
    metadata: &Metadata,
) -> Result<()> {
    append_empty_file_bind_data_args(bwrap_args, path)?;
    bwrap_args
        .synthetic_mount_targets
        .push(SyntheticMountTarget::existing_empty_file(path, metadata));
    Ok(())
}

fn append_existing_empty_directory_args(
    bwrap_args: &mut BwrapArgs,
    path: &Path,
    metadata: &Metadata,
) {
    append_empty_directory_args(bwrap_args, path);
    bwrap_args
        .synthetic_mount_targets
        .push(SyntheticMountTarget::existing_empty_directory(
            path, metadata,
        ));
}

/// Read the recorded mount sources again and rewrite the arguments for the ones that are gone.
///
/// A protected metadata name such as `.agents` is bound read-only when it is there and masked
/// with a read-only empty directory when it is not, and both choices come from a stat done while
/// the arguments are built. Bubblewrap cannot re-decide: on a missing bind source it stops with
/// "Can't find source path" and the session never starts. The name is a mount target of its own
/// once a sandbox mounted over it, and the sandbox that created an empty one removes it again
/// when its command exits, so a source that was there a moment ago can be gone by the time
/// bubblewrap mounts it.
///
/// Call this with the synthetic mount registry lock held, together with the registrations it
/// adds: an empty `.agents` can only be removed while nobody holds it. A source that is still
/// there is held for as long as bubblewrap runs; a source that is gone becomes exactly the mount
/// the builder would have built for a name that never existed, so a command still cannot create
/// or write the name inside a writable root - where the view can hold that mount. Where it
/// cannot, the folder was read-only for the command inside from the start and the bind is
/// dropped, which is [`mount_reaches_the_view`] rather than a new decision.
pub(crate) fn refresh_reread_mount_sources(bwrap_args: &mut BwrapArgs) -> Result<()> {
    for source in std::mem::take(&mut bwrap_args.reread_mount_sources) {
        let already_mounted = bwrap_args
            .synthetic_mount_targets
            .iter()
            .any(|target| target.path() == source.path.as_path());
        if let Ok(metadata) = fs::metadata(&source.path) {
            if !already_mounted {
                bwrap_args
                    .synthetic_mount_targets
                    .push(SyntheticMountTarget::read_only_bind(
                        &source.path,
                        &metadata,
                    ));
            }
            continue;
        }
        let mounts = read_only_bind_positions(&bwrap_args.args, &source.path);
        let Some(&last_mount) = mounts.last() else {
            continue;
        };
        // Only the mount that has to keep the "cannot create this name" guarantee is replaced.
        // A plain read grant of a path that is gone is not mounted at all, exactly as when the
        // path was already missing while the arguments were built, and a missing component above
        // the name is the writable root itself going away, which no mount at the name can fix.
        //
        // The stand-in is a mount too, and it sits where the bind sat, so the plan that runs up to
        // that point is the one that has to be able to hold it. Where it cannot, the gone bind is
        // dropped and the name stays as missing as the host has it - which is what a folder that
        // the view made read-only promised all along.
        let stands_in = source.mask_when_missing
            && find_first_non_existent_component(&source.path).as_deref()
                == Some(source.path.as_path())
            && mount_reaches_the_view(&bwrap_args.args[..last_mount], &source.path);
        let mut stand_in = BwrapArgs {
            args: Vec::new(),
            preserved_files: Vec::new(),
            synthetic_mount_targets: Vec::new(),
            reread_mount_sources: Vec::new(),
        };
        if stands_in {
            append_missing_read_only_subpath_args(&mut stand_in, &source.path)?;
        }
        let BwrapArgs {
            args,
            preserved_files,
            synthetic_mount_targets,
            ..
        } = stand_in;
        replace_read_only_binds(&mut bwrap_args.args, &mounts, &args);
        // A stand-in mounted from a descriptor has to keep the file behind it open for as long
        // as bubblewrap runs, or the number in the arguments points at nothing.
        bwrap_args.preserved_files.extend(preserved_files);
        bwrap_args
            .synthetic_mount_targets
            .extend(synthetic_mount_targets);
    }
    Ok(())
}

/// Start of every `--ro-bind <path> <path>` mount of `path` in the bubblewrap arguments.
fn read_only_bind_positions(args: &[String], path: &Path) -> Vec<usize> {
    let path = path_to_string(path);
    (0..args.len())
        .filter(|start| {
            args[*start] == "--ro-bind"
                && args.get(start + 1).map(String::as_str) == Some(path.as_str())
                && args.get(start + 2).map(String::as_str) == Some(path.as_str())
        })
        .collect()
}

/// Remove the `--ro-bind` mounts at `mounts` and put `stand_in` where the last one sat.
///
/// One policy can mount the same name twice: a read grant of `<root>/.agents` and the protected
/// name of the writable root that holds it are decided apart, with the writable bind of the root
/// in between. Only the last mount is what the sandbox sees, so the stand-in goes there; any other
/// mount of the gone source that stays behind stops bubblewrap with "Can't find source path".
fn replace_read_only_binds(args: &mut Vec<String>, mounts: &[usize], stand_in: &[String]) {
    let Some(&last) = mounts.last() else {
        return;
    };
    let mut kept = Vec::with_capacity(args.len());
    let mut start = 0_usize;
    for &mount in mounts {
        kept.extend_from_slice(&args[start..mount]);
        if mount == last {
            kept.extend_from_slice(stand_in);
        }
        start = mount + 3;
    }
    kept.extend_from_slice(&args[start..]);
    *args = kept;
}

/// Remember a read-only bind of a name the policy keeps out of the command's reach, so its source
/// is read again before bubblewrap starts.
///
/// The workspace metadata names and the names `cwd_confinement::GIT_READ_ONLY` protects inside a
/// git directory are each mounted on their own, and a mask for one that is missing puts its
/// stand-in on the host for the length of that command. A second sandbox can therefore see the
/// name while it builds its arguments and lose it before bubblewrap mounts it, which leaves
/// bubblewrap at "Can't get type of source" and the session never starts. Ordinary paths are not
/// remembered: only for these names does a mount that comes and goes say something about what the
/// sandbox may do with the name.
fn reread_for_metadata_path(path: &Path, mask_when_missing: bool) -> Option<RereadMountSource> {
    path.file_name()
        .filter(|name| is_protected_metadata_name(name) || is_git_read_only_name(name))
        .map(|_| RereadMountSource {
            path: path.to_path_buf(),
            mask_when_missing,
        })
}

/// Record a mount source once per path, keeping the stricter promise when two grants cover it.
///
/// A read grant of `<root>/.agents` and the protected name of the writable root that holds it are
/// decided apart, so the same name can be recorded twice. A name under a writable root must stay
/// impossible to create whatever else the policy says about it.
fn push_reread_mount_source(sources: &mut Vec<RereadMountSource>, source: RereadMountSource) {
    if let Some(existing) = sources
        .iter_mut()
        .find(|existing| existing.path == source.path)
    {
        existing.mask_when_missing |= source.mask_when_missing;
        return;
    }
    sources.push(source);
}

/// Whether `mount_root` is a metadata name that `writable_root` keeps out of reach of the command.
///
/// The workspace metadata names are protected one level under a writable root, and only while no
/// rule writes them: that is the set the writable root masks by itself, and the set whose mount
/// must survive the loss of its source. Anything else is a plain read grant, a mount that may go
/// away and that must not gain a mask the policy never asked for.
fn writable_root_protects_metadata_name(
    writable_root: Option<&WritableRoot>,
    mount_root: &Path,
) -> bool {
    let Some(name) = mount_root
        .file_name()
        .filter(|name| is_protected_metadata_name(name))
    else {
        return false;
    };
    let Some(writable_root) = writable_root else {
        return false;
    };
    let Ok(relative) = mount_root.strip_prefix(writable_root.root.as_path()) else {
        return false;
    };
    relative.components().count() == 1
        && writable_root
            .protected_metadata_names
            .iter()
            .any(|protected| Path::new(protected.as_str()) == Path::new(name))
}

/// Can bubblewrap create a new name inside `folder`, with the mounts planned so far?
///
/// The answer is in the order of the arguments. The mount that last touched `folder` - or a
/// folder above it, which shadows everything mounted below it earlier - is what the command
/// inside sees at that place, and only a mount the plan left writable can hold a new name. A
/// mount for a name that is not there yet has to create its destination before it can mount, so
/// a read-only folder stops bubblewrap with `Can't mkdir <name>: Read-only file system` and the
/// command never starts. The same read-only folder means the command inside cannot create the
/// name either, so a mount there would hide nothing and protect nothing, and the plan is better
/// off without it.
///
/// This reads the plan back from the arguments it has been given, rather than from a list kept
/// beside it, so it cannot fall behind a mount added elsewhere. `--dir` creates a folder and
/// `--perms` belongs to the mount after it, and neither changes what the view can write to.
fn folder_can_hold_a_new_name(bwrap_args: &[String], folder: &Path) -> bool {
    // With nothing mounted over it the folder is part of the base the view was built on, and a
    // plan that mounts nothing at all is the plan that binds the host file system into it.
    let mut writable = true;
    let mut index = 0;
    while index < bwrap_args.len() {
        let (destination, mounted_writable, next_index) = match bwrap_args[index].as_str() {
            "--ro-bind" | "--ro-bind-data" => (bwrap_args.get(index + 2), false, index + 3),
            "--bind" | "--bind-try" | "--dev-bind-try" => {
                (bwrap_args.get(index + 2), true, index + 3)
            }
            "--tmpfs" | "--dev" | "--proc" => (bwrap_args.get(index + 1), true, index + 2),
            "--remount-ro" => (bwrap_args.get(index + 1), false, index + 2),
            "--dir" | "--perms" => (None, true, index + 2),
            // Everything after the separator is the command, not the mount plan.
            "--" => break,
            // Any other flag: only a mount destination can change the answer, and the flags
            // above are every one this builder emits. An unknown flag's own arguments are read
            // as plain words, which is what they are here.
            _ => (None, true, index + 1),
        };
        if let Some(destination) = destination
            && folder.starts_with(Path::new(destination.as_str()))
        {
            writable = mounted_writable;
        }
        index = next_index;
    }
    writable
}

/// Can a mount for `path` be placed at all, with the mounts planned so far?
///
/// A name that is there already has a destination: the folder that holds it was mounted from the
/// host, and mounting on an existing name asks nothing more of that folder. A name that is not
/// there has to be created first, which only a folder the view left writable can do - see
/// [`folder_can_hold_a_new_name`].
fn mount_reaches_the_view(bwrap_args: &[String], path: &Path) -> bool {
    path.exists()
        || path
            .parent()
            .is_some_and(|folder| folder_can_hold_a_new_name(bwrap_args, folder))
}

/// Is there a destination in the sandbox view for a deny mask on `path`?
///
/// A deny mask is a mount, and bubblewrap mounts only on a destination that exists inside the
/// new root. A restricted-read view is built from `--tmpfs /` and knows nothing but the roots
/// mounted into it, so a denied name outside every one of them has no destination at all:
/// bubblewrap stops with `Can't mount tmpfs on <path>: No such file or directory` and the
/// command never starts. Dropping the mask hides nothing - the bytes were never in the view -
/// and the name cannot be created on the host from inside, because what the command would
/// write sits in the empty root.
///
/// A mount destination is the location a path opens, not its name: masking a symlinked
/// directory mounts on whatever the link points at. The confinement denies both names (see
/// `codex_protocol::cwd_confinement::secret_denial_locations`), so a `sessions` folder
/// symlinked out of the Codex home used to put an unreachable mask in every confined command
/// of the session, which killed them all.
fn masked_path_reaches_the_sandbox_view(
    path: &Path,
    mounted_view_roots: Option<&[PathBuf]>,
) -> bool {
    let Some(mounted_view_roots) = mounted_view_roots else {
        return true;
    };
    let is_in_the_view = |candidate: &Path| {
        mounted_view_roots
            .iter()
            .any(|root| candidate.starts_with(root.as_path()))
    };
    // Both halves have to be there: bubblewrap mounts at `<new root>/<name>`, and the kernel
    // resolves that name through every symlink in it before it mounts.
    if !is_in_the_view(path) {
        return false;
    }
    match canonical_target_if_symlinked_path(path) {
        Some(target) => is_in_the_view(&target),
        // Not a name that opens somewhere else: the name is the location.
        None => true,
    }
}

fn append_unreadable_root_args(
    bwrap_args: &mut BwrapArgs,
    unreadable_root: &Path,
    allowed_write_paths: &[PathBuf],
) -> Result<()> {
    if let Some(symlink) =
        first_writable_symlink_component_in_path(unreadable_root, allowed_write_paths)
    {
        /*
         * Deny-read masks must fail closed when the protected path crosses a
         * symlink that remains writable to the sandboxed process. Resolving and
         * masking the symlink's current target is a TOCTTOU snapshot: bwrap would
         * protect the old target while the logical path could later point
         * somewhere else.
         */
        return Err(CodexErr::Fatal(format!(
            "cannot enforce sandbox deny-read path {} because it crosses writable symlink {}",
            unreadable_root.display(),
            symlink.display()
        )));
    }

    if !unreadable_root.exists() {
        if let Some(first_missing_component) = find_first_non_existent_component(unreadable_root)
            && is_within_allowed_write_paths(&first_missing_component, allowed_write_paths)
            // boa-codex: a denied name that is not there and sits in a folder the view holds
            // read-only has nothing to hide and cannot be created from inside, and bubblewrap
            // cannot create the mask's destination there either. Started from the home folder,
            // `~/.codex` is the project's read-only `.codex`, and a missing `~/.codex/.env`
            // stopped every session with `Can't create file at ...: Read-only file system`.
            && mount_reaches_the_view(&bwrap_args.args, &first_missing_component)
        {
            append_missing_empty_file_bind_data_args(bwrap_args, &first_missing_component)?;
        }
        return Ok(());
    }

    append_existing_unreadable_path_args(bwrap_args, unreadable_root, allowed_write_paths)
}

fn append_existing_unreadable_path_args(
    bwrap_args: &mut BwrapArgs,
    unreadable_root: &Path,
    allowed_write_paths: &[PathBuf],
) -> Result<()> {
    if unreadable_root.is_dir() {
        let mut writable_descendants: Vec<&Path> = allowed_write_paths
            .iter()
            .map(PathBuf::as_path)
            .filter(|path| *path != unreadable_root && path.starts_with(unreadable_root))
            .collect();
        bwrap_args.args.push("--perms".to_string());
        // Execute-only perms let the process traverse into explicitly
        // re-opened writable descendants while still hiding the denied
        // directory contents. Plain denied directories with no writable child
        // mounts stay at `000`.
        bwrap_args.args.push(if writable_descendants.is_empty() {
            "000".to_string()
        } else {
            "111".to_string()
        });
        bwrap_args.args.push("--tmpfs".to_string());
        bwrap_args.args.push(path_to_string(unreadable_root));
        // Recreate any writable descendants inside the tmpfs before remounting
        // the denied parent read-only. Otherwise bubblewrap cannot mkdir the
        // nested mount targets after the parent has been frozen.
        writable_descendants.sort_by_key(|path| path_depth(path));
        for writable_descendant in writable_descendants {
            append_mount_target_parent_dir_args(
                &mut bwrap_args.args,
                writable_descendant,
                unreadable_root,
            );
        }
        bwrap_args.args.push("--remount-ro".to_string());
        bwrap_args.args.push(path_to_string(unreadable_root));
        return Ok(());
    }

    bwrap_args.args.push("--perms".to_string());
    bwrap_args.args.push("000".to_string());
    append_empty_file_bind_data_args(bwrap_args, unreadable_root)
}

/// Returns true when `path` is under any allowed writable root.
fn is_within_allowed_write_paths(path: &Path, allowed_write_paths: &[PathBuf]) -> bool {
    allowed_write_paths
        .iter()
        .any(|root| path.starts_with(root))
}

enum EmptyProtectedMetadataPath {
    File(Metadata),
    Directory(Metadata),
}

fn transient_empty_metadata_path(path: &Path) -> Option<EmptyProtectedMetadataPath> {
    if !path.file_name().is_some_and(is_protected_metadata_name) {
        return None;
    }

    let metadata = fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_file() && metadata.len() == 0 {
        return Some(EmptyProtectedMetadataPath::File(metadata));
    }

    if metadata.file_type().is_dir() && directory_is_empty(path) {
        return Some(EmptyProtectedMetadataPath::Directory(metadata));
    }

    None
}

fn directory_is_empty(path: &Path) -> bool {
    let Ok(mut entries) = fs::read_dir(path) else {
        return false;
    };
    entries.next().is_none()
}

fn first_writable_symlink_component_in_path(
    target_path: &Path,
    allowed_write_paths: &[PathBuf],
) -> Option<PathBuf> {
    /*
     * Walk the logical path and report the first symlink component that lives
     * under a writable root. These symlinks are mutable from inside the sandbox,
     * so any mount or mask based on their resolved target would be racing a path
     * the sandboxed process can change.
     */
    let mut current = PathBuf::new();

    for component in target_path.components() {
        use std::path::Component;
        match component {
            Component::RootDir => {
                current.push(Path::new("/"));
                continue;
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                current.pop();
                continue;
            }
            Component::Normal(part) => current.push(part),
            Component::Prefix(_) => continue,
        }

        let metadata = match std::fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(_) => break,
        };

        if metadata.file_type().is_symlink()
            && is_within_allowed_write_paths(&current, allowed_write_paths)
        {
            return Some(current);
        }
    }

    None
}

/// Find the first missing path component while walking `target_path`.
///
/// Mounting `/dev/null` on the first missing component prevents the sandboxed
/// process from creating the protected path hierarchy.
///
/// boa-codex: returns `None` when the missing component sits under something that is not a
/// directory (a granted socket such as `/run/docker.sock`, or a file). Nothing can be
/// created there, so there is nothing to mask, and bubblewrap cannot create a mount point
/// under it: it failed every command with "Can't mkdir parents for /run/docker.sock/.agents".
fn find_first_non_existent_component(target_path: &Path) -> Option<PathBuf> {
    let mut current = PathBuf::new();

    for component in target_path.components() {
        use std::path::Component;
        match component {
            Component::RootDir => {
                current.push(Path::new("/"));
                continue;
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                current.pop();
                continue;
            }
            Component::Normal(part) => current.push(part),
            Component::Prefix(_) => continue,
        }

        if !current.exists() {
            if current.parent().is_some_and(|parent| !parent.is_dir()) {
                return None;
            }
            return Some(current);
        }
    }

    None
}

#[cfg(test)]
#[path = "bwrap_wslg_tests.rs"]
mod wslg_tests;

#[cfg(test)]
#[path = "bwrap_tests.rs"]
mod tests;
