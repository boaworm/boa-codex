use super::*;
use pretty_assertions::assert_eq;

fn split(command: &str) -> Option<(String, String)> {
    split_leading_cd(command)
        .map(|(dir, rest)| (dir.to_string_lossy().into_owned(), rest.to_string()))
}

fn some(dir: &str, rest: &str) -> Option<(String, String)> {
    Some((dir.to_string(), rest.to_string()))
}

#[test]
fn a_literal_directory_is_split_off() {
    assert_eq!(
        split("cd codex-rs && cargo build"),
        some("codex-rs", "cargo build")
    );
    assert_eq!(split("  cd  a/b  &&  ls -l"), some("a/b", "ls -l"));
    assert_eq!(
        split("cd '/work/my dir' && make"),
        some("/work/my dir", "make")
    );
    assert_eq!(split("cd \"sub\" && make"), some("sub", "make"));
    assert_eq!(
        split("cd /abs/path && cargo build --release 2>&1 | tee log"),
        some("/abs/path", "cargo build --release 2>&1 | tee log")
    );
}

#[test]
fn anything_the_shell_would_interpret_is_left_alone() {
    for command in [
        "cd $HOME && ls",
        "cd ~/x && ls",
        "cd ~ && ls",
        "cd `pwd` && ls",
        "cd $(pwd) && ls",
        "cd a* && ls",
        "cd -P a && ls",
        "cd a; ls",
        "cd a || ls",
        "cd a & ls",
        "cd a &&& ls",
        "cd a && ",
        "cd && ls",
        "cd",
        "cdx a && ls",
        "echo cd a && ls",
    ] {
        assert_eq!(split(command), None, "{command}");
    }
}
