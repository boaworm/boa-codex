//! Exercise native name resolution and ordinary TCP through the two-stage Linux launcher.

use super::*;
use codex_linux_sandbox::USER_NAMESPACE_STEPS;
use codex_utils_cargo_bin::runfiles;
use pretty_assertions::assert_eq;
use socks5_protocol::CommandRequest;
use socks5_protocol::sync::FromIO;
use std::ffi::CString;
use std::io;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::fd::FromRawFd;
use std::os::fd::OwnedFd;
use std::os::fd::RawFd;
use std::os::unix::process::CommandExt;
use std::sync::OnceLock;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::io::BufReader;

/// What this host must allow before the transparent TCP launcher can run at all: the
/// private user and network namespace `tcp_namespace::create()` builds, and the TUN
/// device it attaches. Both are host capabilities rather than product behaviour, so
/// the tests skip with a printed reason when one is missing.
///
/// The namespace probe is a forked child that performs the steps the launcher's setup
/// stage performs before it opens `/dev/net/tun` — the `unshare(2)` call and the
/// `uid_map`, `setgroups` and `gid_map` writes that map this user's own IDs — and
/// exits before exec, so the test process itself keeps its own namespaces. It reports
/// the first step the host refused over a pipe and runs once per test process. All
/// four steps are probed because a host can allow one and refuse the next: Ubuntu
/// keeps `apparmor_restrict_unprivileged_userns` on, and there the `unshare(2)` call
/// is allowed while the `uid_map` write is refused with `EPERM`.
fn managed_tcp_skip_reason() -> Option<&'static str> {
    static REASON: OnceLock<Option<String>> = OnceLock::new();
    REASON
        .get_or_init(|| private_namespace_skip_reason().or_else(tun_device_skip_reason))
        .as_deref()
}

/// What the namespace probe child came back with.
#[derive(Debug)]
enum Probe {
    /// The child performed every step `create()` takes before the TUN device, so these
    /// tests can run.
    Allowed,
    /// The child was refused at one of the steps, named in the launcher's own words.
    Refused {
        step: &'static str,
        error: io::Error,
    },
    /// The probe itself could not answer, which says nothing about this host and so
    /// must not skip a test.
    Inconclusive { why: String },
}

fn private_namespace_skip_reason() -> Option<String> {
    // SAFETY: `geteuid` and `getegid` are fallible in name only.
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    match namespace_probe(&own_id_map(uid), &own_id_map(gid)) {
        Probe::Allowed => None,
        Probe::Refused { step, error } => Some(namespace_skip_reason(step, &error)),
        Probe::Inconclusive { why } => {
            eprintln!("transparent TCP namespace probe could not run: {why}");
            None
        }
    }
}

/// The ID map line `tcp_namespace::create()` writes for one of this process's own IDs.
fn own_id_map(id: u32) -> String {
    format!("{id} {id} 1\n")
}

/// The reason a skipped test prints for a namespace step the host refused: the step in
/// the launcher's own words, the errno that refused it, and the setting usually to
/// blame. The launcher reports the same refusal from `tcp_namespace::create()`.
fn namespace_skip_reason(step: &str, error: &io::Error) -> String {
    format!(
        "this host cannot create the private user and network namespace that transparent TCP \
         needs: {step}: {error}{}",
        codex_linux_sandbox::apparmor_userns_denial_hint(error).unwrap_or_default()
    )
}

/// Whether this kernel restricts unprivileged user-namespace creation right now. Read
/// here rather than through `apparmor_userns_denial_hint`, so a test compares the skip
/// reason against the host instead of against the code that produced it.
fn userns_restriction_is_on() -> bool {
    std::fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
        .is_ok_and(|value| value.trim() == "1")
}

/// The report a probe child writes when no step was refused, so the parent always gets
/// an answer and a silent child is never read as permission to run the tests.
const PROBE_OK: (u32, i32) = (u32::MAX, 0);

/// Ask a forked child to walk the namespace steps `create()` takes before it opens
/// `/dev/net/tun`, writing the map lines it would write, and report where this host
/// refused it. `uid_map` and `gid_map` are the lines to write, so a test can aim the
/// probe at one step with a line the kernel will not accept.
fn namespace_probe(uid_map: &str, gid_map: &str) -> Probe {
    // The writes that follow the `unshare(2)` call, in the order `create()` performs
    // them, each paired with the step that names it.
    let writes: [(&'static str, CString, Vec<u8>); 3] = [
        (
            USER_NAMESPACE_STEPS[1],
            cstring_path("/proc/self/uid_map"),
            uid_map.as_bytes().to_vec(),
        ),
        (
            USER_NAMESPACE_STEPS[2],
            cstring_path("/proc/self/setgroups"),
            b"deny".to_vec(),
        ),
        (
            USER_NAMESPACE_STEPS[3],
            cstring_path("/proc/self/gid_map"),
            gid_map.as_bytes().to_vec(),
        ),
    ];
    // The step names come from the launcher and the paths from here, so check they still
    // describe the same files: a probe must never report the wrong step after an edit.
    for (step, path, _) in &writes {
        let path = path.to_string_lossy();
        assert!(step.contains(&*path), "{step} does not name {path}");
    }
    let (report, reply) = match probe_pipe() {
        Ok(pipe) => pipe,
        Err(err) => {
            return Probe::Inconclusive {
                why: format!("could not create the probe report pipe: {err}"),
            };
        }
    };
    let reply_writer = reply.as_raw_fd();
    let mut command = std::process::Command::new("/bin/true");
    unsafe {
        // SAFETY: the child never returns from this closure, and every call it makes is
        // async-signal-safe, so it is sound in the fork of a multithreaded test process.
        command.pre_exec(move || probe_child_step(&writes, reply_writer));
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        // The child answers before it execs, so a spawn error is not a refused
        // namespace step: the probe itself never started.
        Err(err) => {
            return Probe::Inconclusive {
                why: format!("could not start the namespace probe child: {err}"),
            };
        }
    };
    // Reap the child before reading: its copy of the write end is what keeps the pipe
    // open, so the read that follows always ends, with the report or with EOF.
    let waited = child.wait();
    drop(command);
    drop(reply);
    match read_probe_report(report) {
        Ok(Some(PROBE_OK)) => Probe::Allowed,
        Ok(Some((step, errno))) => match USER_NAMESPACE_STEPS.get(step as usize) {
            Some(step) => Probe::Refused {
                step,
                error: io::Error::from_raw_os_error(errno),
            },
            None => Probe::Inconclusive {
                why: format!("the namespace probe child named unknown namespace step {step}"),
            },
        },
        Ok(None) => Probe::Inconclusive {
            why: format!(
                "the namespace probe child exited with {waited:?} without reporting a namespace \
                 step"
            ),
        },
        Err(err) => Probe::Inconclusive {
            why: format!("could not read the namespace probe child's report: {err}"),
        },
    }
}

/// A pipe for the probe child to answer its parent, close-on-exec so no other process
/// this suite starts can hold the write end open and stall the read.
fn probe_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds: [libc::c_int; 2] = [0; 2];
    // SAFETY: `pipe2` fills both entries before it returns.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both descriptors are open and owned by nothing else.
    unsafe { Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

/// The probe child's body: perform the namespace steps, name the one the host refused,
/// and leave without exec. Never returns to the caller.
fn probe_child_step(writes: &[(&'static str, CString, Vec<u8>)], report: RawFd) -> io::Result<()> {
    // SAFETY: `unshare(2)` takes only a flags value.
    if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) } != 0 {
        report_refused_step(report, 0);
        // SAFETY: `_exit(2)` does no cleanup and never returns.
        unsafe { libc::_exit(1) }
    }
    for (index, (_, path, contents)) in writes.iter().enumerate() {
        // SAFETY: `path` is NUL-terminated, and these are the launcher's own writes to
        // the kernel's own namespace files.
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_WRONLY) };
        if fd < 0 {
            let errno = last_errno();
            report_step(report, ((index + 1) as u32, errno));
            // SAFETY: `_exit(2)` does no cleanup and never returns.
            unsafe { libc::_exit(1) }
        }
        // SAFETY: `contents` has `contents.len()` readable bytes.
        let written = unsafe { libc::write(fd, contents.as_ptr().cast(), contents.len()) };
        let errno = last_errno();
        // SAFETY: `fd` came from the `open` above and is closed once.
        unsafe { libc::close(fd) };
        if written < 0 || written as usize != contents.len() {
            let errno = if written < 0 { errno } else { libc::EIO };
            report_step(report, ((index + 1) as u32, errno));
            // SAFETY: `_exit(2)` does no cleanup and never returns.
            unsafe { libc::_exit(1) }
        }
    }
    report_step(report, PROBE_OK);
    // SAFETY: `_exit(2)` does no cleanup and never returns.
    unsafe { libc::_exit(0) }
}

/// Report the step the child stopped at, with the errno the kernel left behind.
fn report_refused_step(report: RawFd, step: usize) {
    report_step(report, (step as u32, last_errno()))
}

/// Tell the parent how far the child got. Eight bytes, so the write is atomic and
/// cannot be lost to a torn read.
fn report_step(report: RawFd, outcome: (u32, i32)) {
    let (step, errno) = outcome;
    let mut bytes = [0u8; 8];
    bytes[..4].copy_from_slice(&step.to_le_bytes());
    bytes[4..].copy_from_slice(&errno.to_le_bytes());
    // SAFETY: `bytes` has eight readable bytes and `report` is an open pipe end.
    unsafe { libc::write(report, bytes.as_ptr().cast::<libc::c_void>(), bytes.len()) };
}

/// The errno of the call that just failed, without building an error object in a forked
/// child of a multithreaded process.
fn last_errno() -> i32 {
    // SAFETY: `__errno_location` returns this thread's own errno cell.
    unsafe { *libc::__errno_location() }
}

/// The step and errno the probe child reported, or `None` when it exited without
/// answering.
fn read_probe_report(report: OwnedFd) -> io::Result<Option<(u32, i32)>> {
    let mut pipe = std::fs::File::from(report);
    let mut bytes = [0u8; 8];
    let mut filled = 0;
    while filled < bytes.len() {
        match pipe.read(&mut bytes[filled..])? {
            0 => break,
            read => filled += read,
        }
    }
    if filled < bytes.len() {
        return Ok(None);
    }
    Ok(Some((
        u32::from_le_bytes(bytes[..4].try_into().expect("four bytes")),
        i32::from_le_bytes(bytes[4..].try_into().expect("four bytes")),
    )))
}

fn cstring_path(path: &str) -> CString {
    CString::new(path).unwrap_or_else(|err| panic!("{path} is not a usable path: {err}"))
}

/// Check what a skipped test prints for every step the host can refuse, without needing
/// a refusing host: each step name with the `EPERM` that host gives.
#[test]
fn the_namespace_skip_reason_names_the_setting_a_host_restricts() {
    let refused = io::Error::from_raw_os_error(libc::EPERM);
    for step in USER_NAMESPACE_STEPS {
        let reason = namespace_skip_reason(step, &refused);
        eprintln!("namespace skip reason on a refusing host: {reason}");
        assert!(reason.contains(step), "{reason}");
        assert!(
            reason.contains("Operation not permitted (os error 1)"),
            "{reason}"
        );
        assert_eq!(
            reason.contains("apparmor_restrict_unprivileged_userns"),
            userns_restriction_is_on(),
            "{reason}"
        );
    }
}

/// The probe has to name the step it was refused at, which is how the tests skip on the
/// Ubuntu host where `unshare(2)` is allowed and the `uid_map` write is not. Two hosts
/// answer a map line they cannot parse differently: one that allows the ID map write
/// rejects the line with `EINVAL`, and one that restricts unprivileged user namespaces
/// refuses the write itself with `EPERM`, before the kernel looks at the contents. Either
/// way the report names a step, so both are reported; only the first can be held to an
/// errno.
#[test]
fn the_namespace_probe_names_the_step_it_was_refused_at() {
    let (step, error) = match namespace_probe("not an ID map line\n", "not an ID map line\n") {
        Probe::Refused { step, error } => (step, error),
        probe => {
            eprintln!("namespace probe never reported a refused step: {probe:?}");
            return;
        }
    };
    let reason = namespace_skip_reason(step, &error);
    if step != USER_NAMESPACE_STEPS[1] {
        // The child never reached the unparseable `uid_map` line, because this host
        // refused the step it stopped at. Report the step it did refuse.
        eprintln!("namespace probe was refused at another step: {reason}");
        return;
    }
    if error.raw_os_error() == Some(libc::EPERM) {
        // This host refuses the ID map write itself and checks that before it parses the
        // line, so the malformed line was never read and says nothing about it. That is
        // the refusal these tests skip on, so report it like the refusals above and leave
        // the assertions about the line's contents to a host that allows the write.
        eprintln!("this host refuses the ID map write itself: {reason}");
        assert!(
            reason.contains("Operation not permitted (os error 1)"),
            "{reason}"
        );
        assert_eq!(
            reason.contains("apparmor_restrict_unprivileged_userns"),
            userns_restriction_is_on(),
            "{reason}"
        );
        return;
    }
    eprintln!("namespace skip reason for a refused ID map write: {reason}");
    assert!(
        reason.contains("write /proc/self/uid_map for the new user namespace: Invalid argument"),
        "{reason}"
    );
    assert_eq!(error.raw_os_error(), Some(libc::EINVAL), "{reason}");
    // A map line the kernel cannot parse is the child's own doing, so the reason must
    // not blame this host's AppArmor setting for it.
    assert!(
        !reason.contains("apparmor_restrict_unprivileged_userns"),
        "{reason}"
    );
}

/// The refusing host is expected to be refused with `EPERM` on the `uid_map` write, and
/// a kernel refuses an unprivileged process a map of somebody else's IDs the same way,
/// so this is as close as a permissive host can come to the one that restricts user
/// namespaces: it asks the probe child for a foreign ID range and prints the reason the
/// managed TCP tests would skip with.
#[test]
fn a_foreign_id_map_is_refused_at_the_step_that_names_it() {
    let probe = namespace_probe("0 0 4294967295\n", "0 0 4294967295\n");
    let Probe::Refused { step, error } = probe else {
        eprintln!("this host let an unprivileged process map foreign IDs: {probe:?}");
        return;
    };
    let reason = namespace_skip_reason(step, &error);
    eprintln!("managed TCP tests would skip with: {reason}");
    assert!(USER_NAMESPACE_STEPS.contains(&step), "{reason}");
    assert!(reason.contains(step), "{reason}");
    if error.raw_os_error() != Some(libc::EPERM) {
        return;
    }
    assert_eq!(
        reason.contains("apparmor_restrict_unprivileged_userns"),
        userns_restriction_is_on(),
        "{reason}"
    );
}

fn tun_device_skip_reason() -> Option<String> {
    // Container device policies can expose the node but deny opening it.
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/net/tun")
    {
        Ok(_) => None,
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
            ) || err.raw_os_error() == Some(libc::ENODEV) =>
        {
            Some(format!("/dev/net/tun is unavailable: {err}"))
        }
        Err(err) => panic!("failed to open /dev/net/tun: {err}"),
    }
}

#[tokio::test]
async fn transparent_tcp_rejects_incompatible_options_and_untrusted_proxy_ports() {
    let incompatible = "transparent TCP requires managed networking, bubblewrap, and procfs";
    let untrusted = "outside the managed sandbox context";
    let mut env = create_env_from_core_vars();
    strip_proxy_env(&mut env);
    env.insert("ALL_PROXY".into(), "socks5h://127.0.0.1:32101".into());
    for (context, extra, reason) in [
        (None, None, incompatible),
        (Some("{}"), Some("--use-legacy-landlock"), incompatible),
        (Some("{}"), Some("--inherit-pid-namespace"), untrusted),
        (Some("{}"), Some("--no-proc"), incompatible),
        (Some("{}"), None, untrusted),
        (Some(r#"{"loopbackPorts":[32102]}"#), None, untrusted),
    ] {
        let mut options = vec!["--transparent-tcp"];
        options.extend(extra);
        let output = linux_sandbox_command_with_options(
            &["true"],
            &PermissionProfile::read_only(),
            context,
            env.clone(),
            &options,
        )
        .output()
        .await
        .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(reason),
            "{output:?}"
        );
    }
}

#[test_case::test_case(&[], false; "isolated")]
#[test_case::test_case(&["--inherit-pid-namespace"], false; "inherited")]
#[test_case::test_case(&["--inherit-pid-namespace"], true; "inherited_relay_failure")]
#[tokio::test]
async fn managed_tcp_native_client_uses_attributed_socks_and_preserves_restrictions(
    pid_options: &[&str],
    kill_relay: bool,
) {
    if let Some(reason) = managed_tcp_skip_reason() {
        eprintln!("skipping managed TCP sandbox test: {reason}");
        return;
    }
    let mut env = create_env_from_core_vars();
    strip_proxy_env(&mut env);
    // Keep distro bwrap private to this child. Other tests exercise bundled discovery.
    // Stage outside the runfiles cwd, which the production launcher rejects for executables.
    let _bwrap_dir = if cfg!(target_arch = "x86_64") && option_env!("BAZEL_PACKAGE").is_some() {
        let bin = tempfile::tempdir().unwrap();
        let files = runfiles::Runfiles::create().expect("managed TCP test runfiles");
        let bwrap = runfiles::rlocation!(
            files,
            "managed_tcp_test_bubblewrap_noble_amd64/usr/bin/bwrap"
        )
        .expect("Ubuntu bubblewrap test fixture");
        codex_utils_cargo_bin::copy_executable(&bwrap, &bin.path().join("bwrap")).unwrap();
        let path = env.get("PATH").map(String::as_str).unwrap_or_default();
        env.insert("PATH".into(), format!("{path}:{}", bin.path().display()));
        Some(bin)
    } else {
        None
    };
    if let Some(reason) = managed_proxy_skip_reason_with_env(env.clone()).await {
        eprintln!("skipping managed TCP sandbox test: {reason}");
        return;
    }
    let proxy = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let proxy_addr = proxy.local_addr().unwrap();
    let host_only = TcpListener::bind((Ipv4Addr::new(127, 0, 0, 2), 0)).unwrap();
    let host_port = host_only.local_addr().unwrap().port().to_string();
    let read_only = NamedTempFile::new_in(std::env::current_dir().unwrap()).unwrap();
    env.insert("ALL_PROXY".into(), format!("socks5h://{proxy_addr}"));
    env.insert(
        PROXY_ATTRIBUTION_TOKEN_ENV_KEY.into(),
        "native-client".into(),
    );
    if !pid_options.is_empty() {
        let pid_namespace = std::fs::read_link("/proc/self/ns/pid").unwrap();
        env.insert(
            "CODEX_TEST_PID_NAMESPACE".into(),
            pid_namespace.display().to_string(),
        );
    }
    if kill_relay {
        env.insert("CODEX_TEST_RELAY_FAILURE".into(), "1".into());
    }
    let serve = |mut stdin: tokio::process::ChildStdin| async move {
        let mut kept = None;
        for (host, allow) in [
            ("pg.example:5432", true),
            ("pg.example:5432", true),
            ("[2001:db8::93]:5432", true),
            ("v6.example:5432", true),
            ("blocked.example:5432", false),
        ] {
            let (mut stream, _) = proxy.accept().await.unwrap();
            let mut preface = Vec::new();
            write_attribution_frame(&mut preface, "native-client").unwrap();
            preface.extend_from_slice(&[5, 1, 0]);
            let mut buf = vec![0; preface.len()];
            stream.read_exact(&mut buf).await.unwrap();
            assert_eq!(buf, preface);
            stream.write_all(&[5, 0]).await.unwrap();
            let mut expected = Vec::new();
            CommandRequest::connect(host.parse().unwrap())
                .write_to(&mut expected)
                .unwrap();
            let mut request = vec![0; expected.len()];
            stream.read_exact(&mut request).await.unwrap();
            assert_eq!(request, expected);
            if host == "pg.example:5432" {
                let Some(first) = kept.take() else {
                    stdin.write_all(b"open\n").await.unwrap();
                    kept = Some(stream);
                    continue;
                };
                stdin.write_all(b"close\n").await.unwrap();
                assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
                stream = first;
            }
            let status = if allow { 0 } else { 2 };
            stream
                .write_all(&[5, status, 0, 1, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
            if allow {
                let mut payload = [0; 4];
                stream.read_exact(&mut payload).await.unwrap();
                assert_eq!(&payload, b"ping");
                stream.write_all(b"pong\n").await.unwrap();
            }
        }
    };
    let script = r#"
        unset ALL_PROXY all_proxy
        if [ -n "${CODEX_TEST_PID_NAMESPACE:-}" ]; then
            test "$(readlink /proc/self/ns/pid)" = "$CODEX_TEST_PID_NAMESPACE"
        fi
        if command -v ip >/dev/null; then
            ip link show codextun >/dev/null
            if ip link set codextun down 2>/dev/null; then exit 15; fi
        fi
        exec 3<>/dev/tcp/pg.example/5432
        printf ping >&3
        read -r open
        exec 4<>/dev/tcp/pg.example/5432
        printf queued >&4
        read -r release
        exec 4>&-
        IFS= read -r reply <&3 && test "$reply" = pong || exit 11
        exec 3>&-
        exec 3<>/dev/tcp/2001:db8::93/5432
        printf ping >&3
        IFS= read -r reply <&3 && test "$reply" = pong || exit 11
        exec 3>&-
        # Force an AAAA lookup so IPv4 fallback cannot satisfy the hostname check.
        python3 - <<'PY'
import socket
with socket.socket(socket.AF_INET6, socket.SOCK_STREAM) as client:
    client.connect(("v6.example", 5432))
    client.sendall(b"ping")
    assert client.makefile("rb").readline() == b"pong\n"
PY
        if { exec 4<>/dev/tcp/blocked.example/5432; } 2>/dev/null; then
            if IFS= read -r -t 2 reply <&4; then exit 12; fi
        fi
        if (exec 5<>/dev/tcp/127.0.0.2/"$1") 2>/dev/null; then exit 13; fi
        if (exec 5>>"$2") 2>/dev/null; then exit 14; fi
        if [ -n "${CODEX_TEST_RELAY_FAILURE:-}" ]; then
            # Keep stdout open in both processes so the test only sees EOF
            # after cleanup reaches the whole process group.
            sleep 60 &
            printf '%s %s\n' "$PPID" "$!"
            wait
        fi
    "#;
    let mut options = vec!["--transparent-tcp"];
    options.extend_from_slice(pid_options);
    let mut command = linux_sandbox_command_with_options(
        &[
            "bash",
            "-ec",
            script,
            "probe",
            &host_port,
            read_only.path().to_str().unwrap(),
        ],
        &PermissionProfile::read_only(),
        Some(&format!(r#"{{"loopbackPorts":[{}]}}"#, proxy_addr.port())),
        env,
        &options,
    );
    let mut child = command
        .stdin(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let peer = tokio::spawn(serve(child.stdin.take().unwrap()));
    if kill_relay {
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        tokio::time::timeout(SANDBOX_TIMEOUT, stdout.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        let (supervisor, background) = line.trim().split_once(' ').expect("workload PIDs");
        let children_path = format!("/proc/{supervisor}/task/{supervisor}/children");
        let children = std::fs::read_to_string(children_path).expect("supervisor children");
        let background: libc::pid_t = background.parse().unwrap();
        let workload_group = unsafe { libc::getpgid(background) };
        assert!(workload_group > 0 && workload_group != background);
        let supervisor: libc::pid_t = supervisor.parse().unwrap();
        let relay = children
            .split_whitespace()
            .map(|pid| pid.parse::<libc::pid_t>().unwrap())
            .find(|&pid| pid != workload_group)
            .expect("relay sibling");
        assert_eq!(unsafe { libc::getpgid(relay) }, supervisor);
        assert_eq!(unsafe { libc::kill(relay, libc::SIGKILL) }, 0);
        let mut remaining = Vec::new();
        tokio::time::timeout(OPERATION_TIMEOUT, stdout.read_to_end(&mut remaining))
            .await
            .expect("relay failure should close stdout for both workload processes")
            .unwrap();
    }
    let output = tokio::time::timeout(SANDBOX_TIMEOUT, child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(if kill_relay { 128 + libc::SIGKILL } else { 0 }),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    if kill_relay {
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("transparent TCP relay exited before the command")
        );
    }
    tokio::time::timeout(OPERATION_TIMEOUT, peer)
        .await
        .unwrap()
        .unwrap();
}
