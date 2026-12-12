//! boa-codex: access to a container runtime from confined commands, granted by the user
//! for one session through the `request_container_access` tool.
//!
//! Access to a container runtime is access to the whole machine: whoever can start a
//! container can mount any host path in it. That is why it is its own, explicit grant.
//!
//! - Linux: Docker's unix socket. The grant is an ordinary write permission on the socket
//!   path, recorded in the session like any other, because the Linux sandbox is set up in
//!   a helper process that only sees the permissions it is handed.
//! - macOS: Apple's `container`. It talks to a launchd service, not to a socket file, so
//!   the grant is a flag the seatbelt policy reads (the policy is built in this process).

use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

/// The launchd services Apple's `container` talks to all start with this: the API server
/// (`...apiserver`) and helpers such as `...core.container-core-images`, which `container
/// image list` needs.
pub const APPLE_CONTAINER_MACH_SERVICE_PREFIX: &str = "com.apple.container.";

static APPLE_CONTAINER_GRANTED: AtomicBool = AtomicBool::new(false);

/// Records that the user allowed confined commands to use Apple's `container` for the rest of
/// this session. Only the `request_container_access` tool calls this, after asking.
pub fn grant_apple_container() {
    APPLE_CONTAINER_GRANTED.store(true, Ordering::SeqCst);
}

/// Whether [`grant_apple_container`] has been called in this process.
pub fn apple_container_granted() -> bool {
    APPLE_CONTAINER_GRANTED.load(Ordering::SeqCst)
}

/// Takes the grant away again, for the start of a new conversation (`/clear`, `/new`) and
/// for a test. The answer was about one conversation: a process that goes on to start
/// another one must not carry it over, because the grant is the whole machine.
pub fn clear_apple_container_grant() {
    APPLE_CONTAINER_GRANTED.store(false, Ordering::SeqCst);
}

/// The runtime a session can ask for on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerRuntime {
    /// Apple's `container` command line tool (macOS).
    AppleContainer { binary: PathBuf },
    /// Docker (or a compatible engine) listening on this unix socket (Linux).
    Docker { socket: PathBuf },
}

/// Where Docker's socket may be, most specific first: the socket named by `DOCKER_HOST`
/// (`unix://` only), the rootless socket in the user's runtime directory, then the
/// system-wide ones.
pub fn docker_socket_candidates(
    docker_host: Option<&str>,
    xdg_runtime_dir: Option<&str>,
) -> Vec<PathBuf> {
    let mut found = Vec::new();
    if let Some(path) = docker_host.and_then(|host| host.strip_prefix("unix://"))
        && path.starts_with('/')
    {
        found.push(PathBuf::from(path));
    }
    if let Some(dir) = xdg_runtime_dir
        && dir.starts_with('/')
    {
        found.push(Path::new(dir).join("docker.sock"));
    }
    found.push(PathBuf::from("/var/run/docker.sock"));
    found.push(PathBuf::from("/run/docker.sock"));
    found
}

#[cfg(unix)]
fn is_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket())
}

#[cfg(not(unix))]
fn is_socket(_path: &Path) -> bool {
    false
}

/// The first of `candidates` that is a socket, with symlinks resolved so that the grant names
/// the real path (`/var/run` is a link to `/run` on most Linux systems).
pub fn first_docker_socket(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates
        .iter()
        .find(|path| is_socket(path))
        .map(|path| path.canonicalize().unwrap_or_else(|_| path.clone()))
}

/// Where `name` is installed, searching `path_var` and the usual Homebrew folders.
pub fn find_binary(name: &str, path_var: Option<&str>) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = path_var
        .map(|path| std::env::split_paths(path).collect())
        .unwrap_or_default();
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.into_iter()
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// The runtime this machine offers: Apple's `container` on macOS, Docker's socket on Linux.
/// `None` where there is neither, and on other systems.
pub fn detect() -> Option<ContainerRuntime> {
    if cfg!(target_os = "macos") {
        let path = std::env::var("PATH").ok();
        return find_binary("container", path.as_deref())
            .map(|binary| ContainerRuntime::AppleContainer { binary });
    }
    if cfg!(target_os = "linux") {
        let candidates = docker_socket_candidates(
            std::env::var("DOCKER_HOST").ok().as_deref(),
            std::env::var("XDG_RUNTIME_DIR").ok().as_deref(),
        );
        return first_docker_socket(&candidates).map(|socket| ContainerRuntime::Docker { socket });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_host_comes_first_then_the_rootless_then_the_system_sockets() {
        assert_eq!(
            docker_socket_candidates(Some("unix:///srv/d.sock"), Some("/run/user/1000")),
            vec![
                PathBuf::from("/srv/d.sock"),
                PathBuf::from("/run/user/1000/docker.sock"),
                PathBuf::from("/var/run/docker.sock"),
                PathBuf::from("/run/docker.sock"),
            ]
        );
    }

    #[test]
    fn a_docker_host_that_is_not_a_unix_socket_is_ignored() {
        for host in ["tcp://10.0.0.5:2375", "ssh://box", "unix://relative.sock", ""] {
            assert_eq!(
                docker_socket_candidates(Some(host), None),
                vec![
                    PathBuf::from("/var/run/docker.sock"),
                    PathBuf::from("/run/docker.sock")
                ],
                "{host}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_an_actual_socket_counts() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain");
        std::fs::write(&plain, "").unwrap();
        let socket = dir.path().join("docker.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        assert_eq!(
            first_docker_socket(&[dir.path().join("missing"), plain, socket.clone()]),
            Some(socket.canonicalize().unwrap())
        );
        assert_eq!(first_docker_socket(&[dir.path().join("missing")]), None);
    }

    #[test]
    fn a_binary_is_found_on_the_given_path() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("container");
        std::fs::write(&binary, "").unwrap();
        assert_eq!(
            find_binary("container", dir.path().to_str()),
            Some(binary)
        );
    }
}
