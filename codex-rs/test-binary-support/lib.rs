use std::path::Path;
use std::path::PathBuf;

use codex_arg0::Arg0DispatchPaths;
use codex_arg0::Arg0PathEntryGuard;
use codex_arg0::arg0_dispatch;
use tempfile::TempDir;

/// Parent directory for the throwaway `CODEX_HOME` that holds the arg0 PATH aliases.
///
/// The release build of `codex-arg0` refuses to install its helper binaries below the
/// system temp dir, so a home created directly in the system temp dir aborts the test
/// binary there. Prefer a directory next to the running test binary (the cargo target
/// dir, always writable for a `cargo test` run) and fall back to the system temp dir
/// when that is unavailable, which keeps debug and non-cargo runs as they were.
fn alias_home_root() -> PathBuf {
    // Test binaries live in `<target>/<profile>/deps/<binary>`; the target dir sits two
    // levels above `deps`.
    let target_dir = std::env::current_exe().ok().and_then(|exe| {
        exe.parent()
            .and_then(|deps| deps.parent())
            .and_then(|profile| profile.parent())
            .map(PathBuf::from)
    });
    if let Some(target_dir) = target_dir {
        let root = target_dir.join("codex-test-homes");
        if std::fs::create_dir_all(&root).is_ok() {
            return root;
        }
    }

    std::env::temp_dir()
}

pub struct TestBinaryDispatchGuard {
    _codex_home: TempDir,
    arg0: Arg0PathEntryGuard,
    _previous_codex_home: Option<std::ffi::OsString>,
}

impl TestBinaryDispatchGuard {
    pub fn paths(&self) -> &Arg0DispatchPaths {
        self.arg0.paths()
    }
}

pub enum TestBinaryDispatchMode {
    DispatchArg0Only,
    Skip,
    InstallAliases,
}

pub fn configure_test_binary_dispatch<F>(
    codex_home_prefix: &str,
    classify: F,
) -> Option<TestBinaryDispatchGuard>
where
    F: FnOnce(&str, Option<&str>) -> TestBinaryDispatchMode,
{
    let mut args = std::env::args_os();
    let argv0 = args.next().unwrap_or_default();
    let exe_name = Path::new(&argv0)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    let argv1 = args.next();
    match classify(exe_name, argv1.as_deref().and_then(|arg| arg.to_str())) {
        TestBinaryDispatchMode::DispatchArg0Only => {
            let _ = arg0_dispatch();
            None
        }
        TestBinaryDispatchMode::Skip => None,
        TestBinaryDispatchMode::InstallAliases => {
            let codex_home = match tempfile::Builder::new()
                .prefix(codex_home_prefix)
                .tempdir_in(alias_home_root())
            {
                Ok(codex_home) => codex_home,
                Err(error) => panic!("failed to create test CODEX_HOME: {error}"),
            };
            let previous_codex_home = std::env::var_os("CODEX_HOME");
            // Safety: this runs from a test ctor before test threads begin.
            unsafe {
                std::env::set_var("CODEX_HOME", codex_home.path());
            }

            let arg0 = match arg0_dispatch() {
                Some(arg0) => arg0,
                None => panic!("failed to configure arg0 dispatch aliases for test binary"),
            };
            match previous_codex_home.as_ref() {
                Some(value) => unsafe {
                    std::env::set_var("CODEX_HOME", value);
                },
                None => unsafe {
                    std::env::remove_var("CODEX_HOME");
                },
            }

            Some(TestBinaryDispatchGuard {
                _codex_home: codex_home,
                arg0,
                _previous_codex_home: previous_codex_home,
            })
        }
    }
}
