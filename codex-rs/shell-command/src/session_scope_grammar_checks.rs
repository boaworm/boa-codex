//! Runtime checks for what the real tree-sitter grammar says about a command line, from
//! the security review's "run this before you trust it" list: the harmless-word shell
//! tricks and the `aws` account tricks that were only read in source.
//!
//! Every case goes through [`session_tool_scopes`] / [`session_tool_uses`], which is what
//! the approval memory asks about, so a grammar update or a change to the scope rules
//! shows up here as a changed line instead of as a surprise in a live session.
//!
//! Where the answer is "harmless, so nothing is asked about and the sandbox decides",
//! that is a decision, not a bug: the confinement has to hold. The matching confinement
//! checks are in `codex-rs/scripts/sandbox_runtime_checks.sh`.

use super::ToolUse;
use super::session_tool_scopes;
use super::session_tool_uses;
use super::tool_scopes_label;

fn shell(script: &str) -> Vec<String> {
    vec!["bash".to_string(), "-lc".to_string(), script.to_string()]
}

fn label(script: &str) -> Option<String> {
    session_tool_scopes(&shell(script), /*network*/ false).map(|scopes| tool_scopes_label(&scopes))
}

fn words(text: &str) -> Vec<String> {
    text.split(' ').map(str::to_string).collect()
}

fn tool_use(script: &str) -> ToolUse {
    session_tool_uses(&shell(script), /*network*/ false)
        .unwrap_or_else(|| panic!("expected one tool use for {script}"))
        .remove(0)
}

/// Harmless words own no approval of their own, so the confinement is what keeps
/// `> /etc/hosts` and `tee ~/.codex/auth.json` out of protected paths.
#[test]
fn harmless_words_leave_the_paths_to_the_confinement() {
    for (script, expected) in [
        ("echo hi", "echo"),
        ("echo hi > notes.txt", "echo"),
        ("echo secret > /etc/hosts", "echo"),
        ("cat /etc/shadow", "cat"),
        ("printf '%s' x | tee ~/.codex/auth.json", "printf, tee"),
        ("read line < /etc/passwd", "read"),
        ("cd /etc && cat shadow", "cd, cat"),
        ("while read -r l; do cat \"$l\"; done < files", "read, cat"),
    ] {
        assert_eq!(label(script).as_deref(), Some(expected), "{script}");
    }
}

/// A substitution is a program of its own: `echo $(id)` runs `id`.
#[test]
fn a_substitution_is_a_tool_use_of_its_own() {
    assert_eq!(label("echo $(id)").as_deref(), Some("echo, id"));
    assert_eq!(label("echo `id`").as_deref(), Some("echo, id"));
    // The words of a tool stop where a computed value starts: the flag is still
    // remembered, its value is not.
    assert_eq!(
        tool_use("echo starting; aws ssm start-session --target \"$T\"").words,
        words("aws ssm start-session --target")
    );
}

/// Names the grammar cannot resolve to a known harmless word are asked about; a wrapper
/// that only launches another program is unwrapped to that program.
#[test]
fn an_unreadable_name_is_asked_about_and_a_wrapper_is_unwrapped() {
    // Quote removal (cleanup 08) reads `\echo` and `e\cho` as the `echo` they run: a
    // backslash only bypasses an alias, so they are the harmless word.
    for script in [r"\echo hi", r"e\cho hi"] {
        assert_eq!(label(script).as_deref(), Some("echo"), "{script}");
    }
    for script in [
        "echo$IFS hi",
        "/usr/bin/echo hi",
        "builtin echo hi",
    ] {
        let label = label(script);
        assert_ne!(
            label.as_deref(),
            Some("echo"),
            "{script} must not read as `echo`: {label:?}"
        );
    }
    for script in ["command echo hi", "env echo hi", "time echo hi"] {
        assert_eq!(label(script).as_deref(), Some("echo"), "{script}");
    }
}

/// What the model can still change at run time is never folded into a harmless label.
#[test]
fn a_computed_program_or_function_body_stays_exact() {
    for script in [
        "prog=cat; $prog /etc/shadow",
        "f() { cat /etc/shadow; }; f",
        "true && rm -rf build",
    ] {
        assert_eq!(session_tool_scopes(&shell(script), /*network*/ false), None, "{script}");
    }
}

/// The `aws` account is read wherever the CLI would honour it, and no approval without
/// it covers a command that runs under a profile.
#[test]
fn the_aws_account_follows_the_command_regardless_of_position() {
    for script in [
        "aws --profile dev ssm start-session --target i-1",
        "aws ssm start-session --profile dev --target i-1",
        "aws ssm start-session --target i-1 --profile dev",
        "aws --profile=dev ssm start-session",
        "aws ssm --profile dev start-session",
        "AWS_PROFILE=dev aws ssm start-session --target i-1",
        "aws --profile dev ssm start-session --reg us-west-2",
    ] {
        assert_eq!(
            label(script).as_deref(),
            Some("aws --profile dev ssm"),
            "{script}"
        );
    }

    let dev = tool_use("aws ssm start-session --profile dev --target i-1");
    let plain = tool_use("aws ssm start-session --target i-1");
    assert!(dev.starts_with(&words("aws --profile dev ssm")));
    assert!(!plain.starts_with(&words("aws --profile dev ssm")));
    assert!(!dev.starts_with(&words("aws ssm")));
    assert!(!dev.starts_with(&words("aws")));
    assert_eq!(plain.default_scope(), words("aws ssm"));
}

/// A global option that the scope rules cannot place keeps the command exact, so it is
/// asked about every time rather than covered by a shorter approval.
#[test]
fn aws_options_that_cannot_be_placed_keep_the_command_exact() {
    for script in [
        "aws --region us-east-1 ssm start-session --profile dev",
        "aws --cli-read-timeout 5 ssm start-session",
        "aws ssm start-session --profile",
        "aws --profile dev --profile prod ssm start-session",
    ] {
        assert_eq!(session_tool_scopes(&shell(script), /*network*/ false), None, "{script}");
    }
}

/// The AWS CLI accepts any unambiguous prefix of a long option, and this parser does
/// not: `--prof dev` is not read as the account. Before the service name the command
/// becomes exact and is asked about every time; after the subcommand the account is
/// simply missing from the scope, so an approval of the account-less scope covers it.
/// Gap, recorded for efforts 7 and 8: see cleanup_tasks/21/NOTES.md.
#[test]
fn an_abbreviated_account_option_is_not_read_as_the_account() {
    assert_eq!(
        session_tool_scopes(&shell("aws --prof dev ssm start-session"), /*network*/ false),
        None
    );

    // The gap this check recorded on the review build (an abbreviated `--prof dev` after the
    // service read as the default profile, so a default-profile approval covered it) is closed
    // by cleanup 07: such a command is remembered word for word.
    assert!(
        session_tool_uses(&shell("aws ssm start-session --prof dev --target i-1"), /*network*/ false).is_none(),
        "an abbreviated account option keeps the command exact"
    );
}
