//! Lets an integration test binary stand in for the Codex executable.
//!
//! Local sandboxed file and process operations re-execute the configured Codex executable in
//! a hidden helper mode. The constructor below routes those re-executions before the test
//! harness parses its arguments.

#![allow(dead_code)]

use std::path::PathBuf;

#[cfg(unix)]
use codex_exec_server::CODEX_ARG0_EXEC_HELPER_ARG1;
use codex_exec_server::CODEX_FS_HELPER_ARG1;
use codex_sandboxing::linux::CODEX_LINUX_SANDBOX_ARG0;
use codex_test_binary_support::TestBinaryDispatchGuard;
use codex_test_binary_support::TestBinaryDispatchMode;
use codex_test_binary_support::configure_test_binary_dispatch;
use ctor::ctor;

/// Makes the test binary exit successfully while a descendant keeps its stdout open.
///
/// The descendant writes its output once the path in the next argument exists.
pub(crate) const DELAYED_OUTPUT_AFTER_EXIT_PARENT_ARG: &str =
    "--codex-exec-server-test-delayed-output-after-exit-parent";

// This runs before any test, so the test binary can dispatch helper modes by argv.
#[ctor]
pub static TEST_BINARY_DISPATCH_GUARD: Option<TestBinaryDispatchGuard> = {
    run_delayed_output_parent_if_requested();
    configure_test_binary_dispatch("codex-exec-server-tests", |exe_name, argv1| {
        #[cfg(unix)]
        if argv1 == Some(CODEX_ARG0_EXEC_HELPER_ARG1) {
            return TestBinaryDispatchMode::DispatchArg0Only;
        }
        if argv1 == Some(CODEX_FS_HELPER_ARG1) {
            return TestBinaryDispatchMode::DispatchArg0Only;
        }
        if exe_name == CODEX_LINUX_SANDBOX_ARG0 {
            return TestBinaryDispatchMode::DispatchArg0Only;
        }
        TestBinaryDispatchMode::InstallAliases
    })
};

/// Returns the executable and Linux sandbox alias that local helpers should re-execute.
pub(crate) fn current_test_binary_helper_paths() -> anyhow::Result<(PathBuf, Option<PathBuf>)> {
    let paths = TEST_BINARY_DISPATCH_GUARD
        .as_ref()
        .map(TestBinaryDispatchGuard::paths);
    let codex_exe = match paths.and_then(|paths| paths.codex_self_exe.clone()) {
        Some(codex_exe) => codex_exe,
        None => std::env::current_exe()?,
    };
    let codex_linux_sandbox_exe = paths.and_then(|paths| paths.codex_linux_sandbox_exe.clone());
    Ok((codex_exe, codex_linux_sandbox_exe))
}

fn run_delayed_output_parent_if_requested() {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(DELAYED_OUTPUT_AFTER_EXIT_PARENT_ARG)) {
        return;
    }
    let Some(release_path) = args.next() else {
        eprintln!("delayed output helper needs a release path");
        std::process::exit(2);
    };
    // The descendant inherits stdout and outlives this process.
    let descendant = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(
            "while [ ! -e \"$0\" ]; do /bin/sleep 0.05; done; printf 'late output after exit\\n'",
        )
        .arg(release_path)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    match descendant {
        Ok(_) => std::process::exit(0),
        Err(error) => {
            eprintln!("failed to start delayed output descendant: {error}");
            std::process::exit(1);
        }
    }
}
