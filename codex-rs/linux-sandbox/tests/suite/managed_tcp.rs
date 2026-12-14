//! Exercise native name resolution and ordinary TCP through the two-stage Linux launcher.

use super::*;
use codex_utils_cargo_bin::runfiles;
use pretty_assertions::assert_eq;
use socks5_protocol::CommandRequest;
use socks5_protocol::sync::FromIO;
use std::io;
use std::os::unix::process::CommandExt;
use std::sync::OnceLock;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::io::BufReader;

/// What this host must allow before the transparent TCP launcher can run at all:
/// the private user and network namespace `tcp_namespace::create()` asks for, and
/// the TUN device it attaches. Both are host capabilities rather than product
/// behaviour, so the tests skip with a printed reason when one is missing.
///
/// The namespace probe is the same `unshare(2)` call the launcher's setup stage
/// makes, run in a forked child that reports the result and exits before exec, so
/// the test process itself keeps its own namespaces. It is probed once per test
/// process; a host that restricts unprivileged user namespaces (Ubuntu keeps
/// `apparmor_restrict_unprivileged_userns` on) refuses exactly that call.
/// A host that allowed the namespaces but refused the ID map writes that follow
/// would still run these tests, and the launcher names that step in its error.
fn managed_tcp_skip_reason() -> Option<&'static str> {
    static REASON: OnceLock<Option<String>> = OnceLock::new();
    REASON
        .get_or_init(|| private_namespace_skip_reason().or_else(tun_device_skip_reason))
        .as_deref()
}

fn private_namespace_skip_reason() -> Option<String> {
    let mut command = std::process::Command::new("/bin/true");
    unsafe {
        // SAFETY: the child calls `unshare(2)` and `_exit(2)`, both
        // async-signal-safe, and never returns to the inherited runtime. A
        // refused namespace reaches the parent as the spawn error, with its
        // errno, which is what `codex sandbox --transparent-tcp` would hit.
        command.pre_exec(|| {
            let flags = libc::CLONE_NEWUSER | libc::CLONE_NEWNET;
            if libc::unshare(flags) != 0 {
                return Err(io::Error::last_os_error());
            }
            libc::_exit(0);
        });
    }
    match command.spawn() {
        // The child answers before exec, so reaching this point already means
        // `unshare(2)` returned. A wait failure only says another reaper took the
        // child, which must not skip these tests on a host that allowed it.
        Ok(mut child) => match child.wait() {
            Ok(status) if status.success() => None,
            Ok(status) => Some(format!(
                "this host refused the private user and network namespace that transparent TCP \
                 needs: the namespace probe child exited with {status}"
            )),
            Err(err) => {
                eprintln!("transparent TCP namespace probe child could not be waited for: {err}");
                None
            }
        },
        Err(err) => Some(format!(
            "{}{}",
            namespace_unavailable_reason(&err),
            codex_linux_sandbox::apparmor_userns_denial_hint(&err).unwrap_or_default()
        )),
    }
}

/// The first half of the reason a refused namespace prints, kept apart so the
/// whole line can be checked without a host that refuses one.
fn namespace_unavailable_reason(error: &io::Error) -> String {
    format!(
        "this host cannot create the private user and network namespace that transparent TCP \
         needs: unshare(CLONE_NEWUSER | CLONE_NEWNET): {error}"
    )
}

/// Check the line a refusing host prints, without needing one. The launcher
/// reports the same refusal through `tcp_namespace::create()`.
#[test]
fn the_namespace_skip_reason_names_the_setting_a_host_restricts() {
    let refused = io::Error::from_raw_os_error(libc::EPERM);
    let reason = format!(
        "{}{}",
        namespace_unavailable_reason(&refused),
        codex_linux_sandbox::apparmor_userns_denial_hint(&refused).unwrap_or_default()
    );
    eprintln!("namespace skip reason on a refusing host: {reason}");
    assert!(
        reason.contains(
            "unshare(CLONE_NEWUSER | CLONE_NEWNET): Operation not permitted (os error 1)"
        ),
        "{reason}"
    );
    assert_eq!(
        reason.contains("apparmor_restrict_unprivileged_userns"),
        std::fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
            .is_ok_and(|value| value.trim() == "1"),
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
