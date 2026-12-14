//! Verify a failed transparent TCP namespace step says which call the host refused.

use super::APPARMOR_RESTRICT_UNPRIVILEGED_USERNS;
use super::apparmor_restricted_userns;
use super::namespace_step;
use super::step;
use pretty_assertions::assert_eq;
use std::io;

#[test]
fn a_named_step_keeps_the_error_kind_and_text() {
    let failed = step(
        "open /dev/net/tun",
        Err::<(), _>(io::Error::from_raw_os_error(libc::ENOENT)),
    )
    .err()
    .expect("the step should report a failure");
    assert_eq!(
        failed.to_string(),
        "open /dev/net/tun: No such file or directory (os error 2)"
    );
    assert_eq!(failed.kind(), io::ErrorKind::NotFound);
}

#[test]
fn a_nested_step_keeps_the_inner_step() {
    let inner = step(
        "ioctl(SIOCSIFADDR) for codextun",
        Err::<(), _>(io::Error::from_raw_os_error(libc::EPERM)),
    );
    let outer = step("bring the loopback interface up", inner)
        .err()
        .expect("the step should report a failure");
    assert_eq!(
        outer.to_string(),
        "bring the loopback interface up: ioctl(SIOCSIFADDR) for codextun: Operation not \
         permitted (os error 1)"
    );
}

#[test]
fn a_denied_namespace_step_names_the_apparmor_knob_only_when_it_is_on() {
    let unshare = "unshare(CLONE_NEWUSER | CLONE_NEWNET) a private user and network namespace";
    let message = namespace_step(
        unshare,
        Err::<(), _>(io::Error::from_raw_os_error(libc::EPERM)),
    )
    .err()
    .expect("the step should report a failure")
    .to_string();
    // The message the launcher and `codex sandbox --transparent-tcp` print for a
    // denied namespace, so a test log shows what a user reads.
    eprintln!("{message}");
    assert!(
        message.starts_with(&format!("{unshare}: Operation not permitted (os error 1)")),
        "{message}"
    );
    assert_eq!(
        message.contains(APPARMOR_RESTRICT_UNPRIVILEGED_USERNS),
        apparmor_restricted_userns(),
        "{message}"
    );
}

#[test]
fn only_a_denial_can_blame_the_apparmor_knob() {
    let uid_map = "write /proc/self/uid_map for the new user namespace";
    for errno in [libc::ENOENT, libc::EACCES, libc::ENOSYS, libc::EINVAL] {
        let message = namespace_step(uid_map, Err::<(), _>(io::Error::from_raw_os_error(errno)))
            .err()
            .expect("the step should report a failure")
            .to_string();
        assert!(message.starts_with(&format!("{uid_map}: ")), "{message}");
        assert!(
            !message.contains(APPARMOR_RESTRICT_UNPRIVILEGED_USERNS),
            "{message}"
        );
    }
}

#[test]
fn the_knob_restriction_is_read_from_the_running_kernel() {
    let knob = std::fs::read_to_string(APPARMOR_RESTRICT_UNPRIVILEGED_USERNS);
    assert_eq!(
        apparmor_restricted_userns(),
        knob.as_deref().is_ok_and(|value| value.trim() == "1"),
        "knob: {knob:?}"
    );
}
