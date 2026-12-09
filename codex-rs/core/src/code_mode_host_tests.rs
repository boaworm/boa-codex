//! Exercises the process-owned gRPC transport's handling of a missing host.

use codex_code_mode::CodeModeSessionProvider;

use super::ProcessOwnedGrpcCodeModeSessionProvider;

#[test]
fn unavailable_host_keeps_a_bounded_utf8_path_suffix() {
    let executable = "codex-code-mode-host-does-not-exist";
    for directory in ["missing-directory/", "🦀"] {
        let path = format!("{}{executable}", directory.repeat(512));
        let provider = ProcessOwnedGrpcCodeModeSessionProvider::with_host_program(path.into());
        let error = provider.availability().expect_err("missing host");
        let displayed = error
            .strip_prefix("failed to spawn code-mode host ")
            .and_then(|message| message.strip_suffix(": host executable was not found"))
            .expect("missing-host diagnostic includes its path");
        assert!(displayed.starts_with("..."));
        assert!(displayed.ends_with(executable));
        assert!(displayed.len() <= 512);
    }
}
