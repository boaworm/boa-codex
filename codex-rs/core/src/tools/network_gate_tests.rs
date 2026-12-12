use super::*;
use pretty_assertions::assert_eq;

fn shell(script: &str) -> Vec<String> {
    vec![
        "/bin/bash".to_string(),
        "-lc".to_string(),
        script.to_string(),
    ]
}

fn label(script: &str) -> Option<(String, bool)> {
    classify(&shell(script)).map(|gate| (gate.label, gate.every_time))
}

#[test]
fn push_and_pull_are_asked_every_time() {
    assert_eq!(
        label("git push origin main"),
        Some(("git push".into(), true))
    );
    assert_eq!(label("git pull --rebase"), Some(("git pull".into(), true)));
    assert_eq!(
        label("git -C sub --no-pager push"),
        Some(("git push".into(), true))
    );
    assert_eq!(
        label("/usr/bin/git -c user.name=x pull"),
        Some(("git pull".into(), true))
    );
}

#[test]
fn local_git_needs_no_network() {
    for script in [
        "git status",
        "git commit -am 'push the button'",
        "git log --oneline",
        "git branch -D old",
        "git reset --hard",
    ] {
        assert_eq!(label(script), None, "{script}");
    }
}

#[test]
fn fetching_may_be_remembered() {
    assert_eq!(label("git fetch"), Some(("git fetch".into(), false)));
    assert_eq!(
        label("git ls-remote origin"),
        Some(("git ls-remote".into(), false))
    );
    assert_eq!(
        label("git remote update"),
        Some(("git remote".into(), false))
    );
    assert_eq!(label("git remote -v"), None);
}

#[test]
fn aliases_are_judged_by_what_they_run() {
    assert_eq!(
        label("git -c alias.up=push up"),
        Some(("git push".into(), true))
    );
    assert_eq!(
        label("git -c 'alias.sync=!git push && true' sync"),
        Some(("git push".into(), true))
    );
}

#[test]
fn other_network_tools_may_be_remembered() {
    assert_eq!(
        label("curl -s https://example.com"),
        Some(("curl".into(), false))
    );
    assert_eq!(
        label("npm install left-pad"),
        Some(("npm install".into(), false))
    );
    assert_eq!(label("npm run build"), None);
    assert_eq!(
        label("python3 -m pip install x"),
        Some(("pip install".into(), false))
    );
    assert_eq!(label("cargo build"), None);
    assert_eq!(label("cargo fetch"), Some(("cargo fetch".into(), false)));
    assert_eq!(label("yarn"), Some(("yarn".into(), false)));
}

#[test]
fn wrappers_and_environment_do_not_hide_the_program() {
    assert_eq!(
        label("FOO=1 env -i sudo git push"),
        Some(("git push".into(), true))
    );
}

#[test]
fn the_gate_names_the_program_that_needs_the_network() {
    // A network answer remembered for the session goes with this program alone: for
    // `git fetch origin && python3 scripts/gen.py`, `python3` does not inherit it.
    let program = |script: &str| classify(&shell(script)).map(|gate| gate.program);
    assert_eq!(program("git fetch origin"), Some(Some("git".into())));
    assert_eq!(program("/usr/bin/git fetch origin"), Some(Some("git".into())));
    assert_eq!(program("FOO=1 git fetch origin"), Some(Some("git".into())));
    assert_eq!(program("python3 -m pip install x"), Some(Some("python3".into())));
    assert_eq!(program("curl -s https://example.com"), Some(Some("curl".into())));
    assert_eq!(program("npm install left-pad"), Some(Some("npm".into())));
    assert_eq!(
        program("git fetch origin && python3 scripts/gen.py"),
        Some(Some("git".into())),
        "the program the gate recognised, not the other tool of the line"
    );
    // A command with no gate names no program: the network was asked for the command line.
    assert_eq!(program("make test"), None);
}

#[test]
fn the_strictest_command_in_a_script_wins() {
    assert_eq!(
        label("curl https://example.com && git push"),
        Some(("git push".into(), true))
    );
    assert_eq!(
        label("echo $(curl https://example.com) | cat"),
        Some(("curl".into(), false))
    );
}

#[test]
fn unparsed_scripts_are_still_searched() {
    assert_eq!(
        label("if true; then git push; fi"),
        Some(("git push".into(), true))
    );
}

#[test]
fn lfs_and_submodules_are_judged_by_what_they_do() {
    assert_eq!(label("git lfs pull"), Some(("git lfs".into(), false)));
    assert_eq!(
        label("git lfs push origin main"),
        Some(("git lfs push".into(), true))
    );
    assert_eq!(
        label("git submodule update --init"),
        Some(("git submodule".into(), false))
    );
    assert_eq!(
        label("git submodule foreach 'git push'"),
        Some(("git push".into(), true))
    );
    assert_eq!(
        label("git submodule foreach ./sync.sh"),
        Some(("git submodule foreach".into(), true))
    );
    assert_eq!(
        label("git send-pack origin"),
        Some(("git send-pack".into(), true))
    );
}

// boa-codex: the prompt for a git transfer from the shell points at the broker.
#[test]
fn git_transfers_from_the_shell_mention_the_git_remote_tool() {
    for script in ["git push origin main", "git pull --rebase", "git fetch origin"] {
        let gate = classify(&shell(script)).expect("gated");
        assert!(gate.has_git_remote_equivalent(), "{script}");
        assert!(gate.reason().contains("git_remote"), "{script}");
    }
    for script in ["git clone https://example.com/a.git", "curl https://example.com"] {
        let gate = classify(&shell(script)).expect("gated");
        assert!(!gate.reason().contains("git_remote"), "{script}");
    }
}

// boa-codex: the prompt names the program the way the command does; the match stays on
// the program without its directory, so `./git push` is still a `git push`.
#[test]
fn a_program_named_with_a_path_is_shown_with_its_directory() {
    let gate = classify(&shell("./git push origin main")).expect("push is gated");
    assert_eq!((gate.label.as_str(), gate.every_time), ("git push", true));
    assert_eq!(gate.shown(), "./git push");
    assert!(
        gate.reason()
            .starts_with("Needs network access: ./git push. The git_remote tool"),
        "{}",
        gate.reason()
    );
    assert!(gate.has_git_remote_equivalent());

    let gate = classify(&shell("/usr/bin/curl https://example.com")).expect("curl is gated");
    assert_eq!((gate.label.as_str(), gate.every_time), ("curl", false));
    assert_eq!(gate.reason(), "Needs network access: /usr/bin/curl");

    // The wrapper's own directory is not the program's: `env` only runs what it is given.
    let gate = classify(&shell("/usr/bin/env git pull")).expect("pull is gated");
    assert_eq!(gate.shown(), "git pull", "{}", gate.reason());
}
