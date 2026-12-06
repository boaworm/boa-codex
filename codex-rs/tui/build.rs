//! boa-codex: the build label shown in the header and by `--version`, such as
//! `v16, 2026-12-06`: the number in the file `BOA_BUILD_NUMBER` at the top of the repository
//! (raised by one in every commit) and the date of the latest commit. Without the file the
//! label is `dev`. The environment variables `BOA_BUILD_NUMBER` and `BOA_BUILD_DATE`
//! override the two parts, for builds from a tarball.

use std::env;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn main() {
    let dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap_or_else(|| ".".into()));
    let number_file = dir.join("../../BOA_BUILD_NUMBER");
    let number = env::var("BOA_BUILD_NUMBER").ok().or_else(|| {
        std::fs::read_to_string(&number_file)
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    });
    let date = env::var("BOA_BUILD_DATE")
        .ok()
        .or_else(|| git(&dir, &["log", "-1", "--format=%cs"]));
    let label = match (number, date) {
        (Some(number), Some(date)) => format!("v{number}, {date}"),
        (Some(number), None) => format!("v{number}"),
        _ => "dev".to_string(),
    };
    println!("cargo:rustc-env=BOA_BUILD_LABEL={label}");
    println!("cargo:rerun-if-env-changed=BOA_BUILD_NUMBER");
    println!("cargo:rerun-if-env-changed=BOA_BUILD_DATE");
    println!("cargo:rerun-if-changed={}", number_file.display());
    // Every commit appends to the reflog, so this reruns the script when the date changes.
    if let Some(git_dir) = git(&dir, &["rev-parse", "--absolute-git-dir"]) {
        println!("cargo:rerun-if-changed={git_dir}/HEAD");
        println!("cargo:rerun-if-changed={git_dir}/logs/HEAD");
    }
}
