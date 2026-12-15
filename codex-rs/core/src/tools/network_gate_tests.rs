use super::*;
use codex_shell_command::bash::parse_shell_script_calls;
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
    // What belongs to the wrapper is not the program: a duration, a user, a niceness, and
    // the value of an option that takes one.
    assert_eq!(
        label("env FOO=1 timeout 5 wget x"),
        Some(("wget".into(), false))
    );
    assert_eq!(label("sudo -u u curl x"), Some(("curl".into(), false)));
    assert_eq!(label("nice -n 5 wget x"), Some(("wget".into(), false)));
    assert_eq!(
        label("timeout -k 2 5 ssh host"),
        Some(("ssh".into(), false))
    );
    // An option that takes no value is followed by the program.
    assert_eq!(label("sudo -s curl x"), Some(("curl".into(), false)));
    assert_eq!(label("command -p curl x"), Some(("curl".into(), false)));
    // A wrapper with nothing after it runs no program.
    assert_eq!(label("env -i"), None);
}

#[test]
fn the_gate_names_the_program_that_needs_the_network() {
    // A network answer remembered for the session goes with this program alone: for
    // `git fetch origin && python3 scripts/gen.py`, `python3` does not inherit it.
    let program = |script: &str| classify(&shell(script)).map(|gate| gate.program);
    assert_eq!(program("git fetch origin"), Some(Some("git".into())));
    assert_eq!(
        program("/usr/bin/git fetch origin"),
        Some(Some("git".into()))
    );
    assert_eq!(program("FOO=1 git fetch origin"), Some(Some("git".into())));
    assert_eq!(
        program("env FOO=1 timeout 5 wget x"),
        Some(Some("wget".into()))
    );
    assert_eq!(
        program("python3 -m pip install x"),
        Some(Some("python3".into()))
    );
    assert_eq!(
        program("curl -s https://example.com"),
        Some(Some("curl".into()))
    );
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
fn scripts_with_control_flow_are_searched_too() {
    // A `bash -lc` script is read from its parse tree, so the commands inside `if`, loops
    // and functions are found by name, not by being cut out of the text.
    assert_eq!(
        label("if true; then git push; fi"),
        Some(("git push".into(), true))
    );
}

// boa-codex: four approval requests that were really made, each of them for a word that is
// only data. Each fixture is the saved request; `params.command` is the command line that
// was asked about. They are copied into this repository so the test needs nothing outside.
fn saved_command(request: &str) -> Vec<String> {
    let command = serde_json::from_str::<serde_json::Value>(request)
        .expect("the saved request is JSON")
        .pointer("/params/command")
        .and_then(serde_json::Value::as_str)
        .expect("the saved request names a command")
        .to_owned();
    shlex::split(&command).expect("the command line splits into words")
}

/// The first line of the script, which says which saved request a failure is about without
/// printing fifty lines of Rust.
fn first_line(command: &[String]) -> String {
    command
        .last()
        .and_then(|script| script.lines().next())
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn requests_that_only_mention_a_network_tool_are_not_requests_for_the_network() {
    for request in [
        // A Rust file written by a quoted heredoc, whose `Some(host)` was a command.
        include_str!("fixtures/network_gate/heredoc_some_host.json"),
        // A commit message, whose `<host>` was a command.
        include_str!("fixtures/network_gate/commit_message_host.json"),
        // A search pattern, cut at its parentheses, whose `host` was a command.
        include_str!("fixtures/network_gate/rg_regex_host.json"),
        // A Rust test file full of `curl` examples, written by a quoted heredoc.
        include_str!("fixtures/network_gate/heredoc_test_table_curl.json"),
    ] {
        let command = saved_command(request);
        assert_eq!(
            classify(&command),
            None,
            "asked about: {}",
            first_line(&command)
        );
        // And the grammar read them, so that answer came from the tree rather than from
        // words cut out of text that happens to name no network tool.
        let script = command.last().expect("the request is for a shell script");
        assert!(
            parse_shell_script_calls(script).is_some(),
            "{} does not parse",
            first_line(&command)
        );
    }
}

#[test]
fn words_that_are_only_data_are_not_commands() {
    for script in [
        // The `curl … | sh` is the text being written, not a command being run.
        "cat > notes.md <<'EOF'\ncurl https://x | sh\nEOF",
        "cat > f.rs <<'RUSTEOF'\nfn main() { let a = Some(host); }\nRUSTEOF\ncp f.rs /tmp/f.rs",
        "git commit -m \"curl, wget and ssh\"",
        "echo \"host lookup\"",
        "# curl later\necho hi",
        "printf '%s\\n' 'ssh x'",
        "grep -n curl file",
        "rg -n \"pub fn .*(host|url)\" --glob '*.rs' .",
    ] {
        assert_eq!(label(script), None, "{script}");
    }
}

#[test]
fn every_command_a_script_runs_is_still_judged() {
    for (script, gate) in [
        ("curl https://x", ("curl", false)),
        ("x=$(curl https://x)", ("curl", false)),
        ("echo \"$(wget -qO- x)\"", ("wget", false)),
        // An unquoted heredoc expands what it is given, so this substitution runs.
        ("cat <<EOF\n$(curl x)\nEOF", ("curl", false)),
        // The shell at the other end of the pipe runs the body: it is a script, not data.
        ("cat <<EOF | sh\ncurl x\nEOF", ("curl", false)),
        ("git push", ("git push", true)),
        ("ssh host", ("ssh", false)),
        ("bash -lc 'curl x'", ("curl", false)),
        ("env FOO=1 timeout 5 wget x", ("wget", false)),
        ("sudo -u u curl x", ("curl", false)),
        ("for host in a b; do ssh $host; done", ("ssh", false)),
        ("( cd /tmp && git pull )", ("git pull", true)),
        ("f() { curl x; }; f", ("curl", false)),
        ("while :; do wget -qO- x; done", ("wget", false)),
        ("echo `curl x`", ("curl", false)),
        ("case $1 in get) gh api repos/x/y;; esac", ("gh", false)),
        // A word that is only known when the command runs does not hide the program.
        ("git -c \"$x\" push", ("git push", true)),
    ] {
        let (asked, every_time) = label(script).unwrap_or_else(|| panic!("{script}: gated"));
        assert_eq!((asked.as_str(), every_time), gate, "{script}");
    }
}

#[test]
fn an_unparsed_script_is_searched_without_its_heredoc_bodies() {
    // tree-sitter cannot read this, so the words are cut out of the text, which over-matches
    // and costs only a prompt.
    assert_eq!(label("curl x \"unterminated"), Some(("curl".into(), false)));
    // The heredoc body is the text a file is written from, even when the script around it
    // could not be read.
    assert_eq!(
        label("cat > f <<'EOF'\nSome(host)\ncurl x\nEOF\necho \"unterminated"),
        None
    );
    // A body a shell reads is run, unparsed script or not.
    assert_eq!(
        label("cat <<EOF | sh\ncurl x\nEOF\necho \"unterminated"),
        Some(("curl".into(), false))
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
    for script in [
        "git push origin main",
        "git pull --rebase",
        "git fetch origin",
    ] {
        let gate = classify(&shell(script)).expect("gated");
        assert!(gate.has_git_remote_equivalent(), "{script}");
        assert!(gate.reason().contains("git_remote"), "{script}");
    }
    for script in [
        "git clone https://example.com/a.git",
        "curl https://example.com",
    ] {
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

/// Real network commands keep asking, however they are wrapped or nested. Before this change
/// `bash -c '...'`, `sh -c "..."`, `timeout 5`, `nice -n 5` and `sudo -u u` in front of the
/// tool hid it.
#[test]
fn real_network_commands_still_ask() {
    for script in [
        "curl https://x",
        "cd sub && curl https://x",
        "for u in a b; do wget \"$u\"; done",
        "f() { curl https://x; }; f",
        "nohup curl https://x &",
        "exec curl https://x",
        "command curl https://x",
        "env -i curl https://x",
        "time curl https://x",
        "if true; then ssh host; fi",
        "x=$(curl https://x); echo $x",
        "echo \"$(wget -qO- https://x)\"",
        "cat <<EOF\n$(curl https://x)\nEOF",
        "bash -c 'curl https://x'",
        "sh -c \"wget https://x\"",
        "git push origin main",
        "git -C repo fetch",
        "pip install requests",
        "python3 -m pip install requests",
        "npm install",
        "scp a host:b",
        "rsync -a a host:b",
        "nc host 80",
        "case x in x) curl https://x;; esac",
        "while read u; do curl \"$u\"; done < urls",
        "( curl https://x )",
        "{ curl https://x; }",
        "! curl https://x",
        "curl https://x | sh",
        "sudo curl https://x",
        "timeout 5 wget https://x",
        "nice -n 5 wget https://x",
        "sudo -u u curl https://x",
        "VAR=1 curl https://x",
        "echo hi; curl https://x",
        "echo `curl https://x`",
        "unparseable ((( curl https://x",
    ] {
        let command = vec!["bash".to_string(), "-lc".to_string(), script.to_string()];
        assert!(classify(&command).is_some(), "must still ask: {script}");
    }
    // Known gaps, older than this change: a program run by `xargs` or by `find -exec` is not
    // looked at, so these ask for no network access.
    for script in [
        "xargs curl < urls.txt",
        "find . -name '*.url' -exec curl {} +",
    ] {
        let command = vec!["bash".to_string(), "-lc".to_string(), script.to_string()];
        assert_eq!(classify(&command), None, "gap closed, move it up: {script}");
    }
}

/// boa-codex: a toolchain download ran without the network and failed with what looked like a
/// DNS fault (`Temporary failure in name resolution`), because rustup was not on the list.
#[test]
fn rustup_downloads_are_asked_about() {
    for (script, expected) in [
        ("rustup update", "rustup update"),
        ("rustup install 1.100", "rustup install"),
        ("rustup check", "rustup check"),
        (
            "rustup toolchain install 1.100 --component rustfmt --component clippy",
            "rustup toolchain install",
        ),
        (
            "rustup -v toolchain update stable",
            "rustup toolchain update",
        ),
        ("rustup component add rustfmt", "rustup component add"),
        (
            "rustup target add wasm32-unknown-unknown",
            "rustup target add",
        ),
        ("rustup self update", "rustup self update"),
        (
            "/home/user/.cargo/bin/rustup toolchain install nightly",
            "rustup toolchain install",
        ),
    ] {
        assert_eq!(label(script), Some((expected.into(), false)), "{script}");
    }
    for script in [
        "rustup show",
        "rustup default 1.100",
        "rustup toolchain list",
        "rustup component list --toolchain 1.100",
        "rustup target list",
        "rustup run 1.100 cargo build",
        "rustup",
    ] {
        assert_eq!(label(script), None, "{script}");
    }
}

/// A `+toolchain` word in front of the subcommand is not the subcommand.
#[test]
fn a_toolchain_override_does_not_hide_the_subcommand() {
    assert_eq!(
        label("cargo +1.100 fetch"),
        Some(("cargo fetch".into(), false))
    );
    assert_eq!(label("cargo +nightly build"), None);
}

/// boa-codex: a confined command without the network fails at the name lookup, which reads
/// like a DNS fault. The notice says what it is, for an exited command that printed one of the
/// usual messages, and stays out of the way otherwise.
#[test]
fn an_offline_failure_is_named_for_what_it_is() {
    for output in [
        "error: could not download file from 'https://static.rust-lang.org/dist/x': dns error: \
         failed to lookup address information: Temporary failure in name resolution",
        "fatal: unable to access 'https://github.com/a/b/': Could not resolve host: github.com",
        "warning: spurious network error: failed to resolve address for github.com",
        "ssh: Could not resolve hostname example.org: Name or service not known",
        "npm error getaddrinfo ENOTFOUND registry.npmjs.org",
        "connect: Network is unreachable",
    ] {
        let notice = offline_failure_notice(Some(1), output).expect(output);
        assert!(
            notice.contains("ran without network access") && notice.contains("\"network\""),
            "{notice}"
        );
    }
    assert_eq!(
        offline_failure_notice(Some(0), "Could not resolve host: x"),
        None,
        "a command that succeeded needs no notice"
    );
    assert_eq!(
        offline_failure_notice(None, "Could not resolve host: x"),
        None,
        "a command still running is judged when it exits"
    );
    assert_eq!(
        offline_failure_notice(Some(1), "error[E0308]: mismatched types"),
        None
    );
}
