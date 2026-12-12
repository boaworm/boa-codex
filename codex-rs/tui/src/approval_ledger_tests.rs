use super::*;
use pretty_assertions::assert_eq;

fn command(words: &[&str]) -> Vec<String> {
    words.iter().map(ToString::to_string).collect()
}

fn shell(script: &str) -> Vec<String> {
    command(&["bash", "-lc", script])
}

#[test]
fn plain_commands_are_remembered_as_program_and_subcommand() {
    assert_eq!(scope_of(&shell("cargo build --release")), "cargo build");
    assert_eq!(scope_of(&command(&["ls", "-l", "src"])), "ls");
    // A program named with a path is remembered, and said, with its directory.
    assert_eq!(
        scope_of(&shell("/usr/bin/git status")),
        "/usr/bin/git status"
    );
}

#[test]
fn scripts_are_remembered_as_the_tools_they_run() {
    assert_eq!(
        scope_of(&shell("cargo build 2>&1 | sed -n 1p")),
        "cargo build, sed"
    );
    assert_eq!(
        session_scope_label(&shell("cargo build && cargo test")),
        Some("cargo build, cargo test".to_string())
    );
    assert_eq!(
        scope_label(&shell(
            "cd ~/AWS && ~/AWS/aws_env/bin/python -c 'print(1)' && aws ssm send-command | head -3"
        )),
        "[~/AWS/aws_env/bin/python, aws ssm]"
    );
    // Too many tools to show; still remembered as tools, and said so.
    let many = "alpha-tool-one x && bravo-tool-two x && charlie-tool-three x && delta-tool-four x";
    assert_eq!(scope_label(&shell(many)), "the tools in this command");
    // A script that cannot be read for certain is remembered word for word.
    let script = "$TOOL build 2>&1 | tee build.log";
    assert_eq!(scope_of(&shell(script)), script);
    assert_eq!(session_scope_label(&shell(script)), None);
    // A program that sends or fetches whatever it is pointed at is remembered exactly.
    assert_eq!(
        scope_of(&command(&["curl", "-s", "https://example.com"])),
        "curl -s https://example.com"
    );
}

#[test]
fn a_refusal_is_found_again_for_the_same_command_and_directory_only() {
    let thread_id = ThreadId::new();
    remember(command_entry(
        thread_id,
        &shell("cargo build --release"),
        "/work/codex-rs",
        Verdict::Rejected,
    ));

    assert_eq!(
        lookup_command(thread_id, &shell("cargo build"), "/work/codex-rs"),
        Some(Verdict::Rejected)
    );
    assert_eq!(
        lookup_command(thread_id, &shell("cargo build"), "/work"),
        None
    );
    assert_eq!(
        lookup_command(thread_id, &shell("cargo test"), "/work/codex-rs"),
        None
    );
    assert_eq!(
        lookup_command(ThreadId::new(), &shell("cargo build"), "/work/codex-rs"),
        None,
        "another session starts without it"
    );
}

#[test]
fn the_list_is_alphabetical_and_belongs_to_one_thread() {
    let thread_id = ThreadId::new();
    for (words, cwd, verdict) in [
        (&["npm", "install"][..], "/work", Verdict::Approved),
        (&["cargo", "build"][..], "/work/b", Verdict::Rejected),
        (&["cargo", "build"][..], "/work/a", Verdict::Approved),
    ] {
        remember(command_entry(thread_id, &command(words), cwd, verdict));
    }
    remember(command_entry(
        ThreadId::new(),
        &command(&["aaa"]),
        "/",
        Verdict::Approved,
    ));

    let titles: Vec<String> = entries(thread_id).iter().map(Entry::title).collect();
    assert_eq!(
        titles,
        vec![
            "[cargo build] in /work/a",
            "[cargo build] in /work/b",
            "[npm install] in /work",
        ]
    );
}

#[test]
fn only_a_refusal_can_be_taken_back() {
    let thread_id = ThreadId::new();
    let approved = command_entry(thread_id, &command(&["curl"]), "/work", Verdict::Approved);
    let rejected = command_entry(thread_id, &command(&["wget"]), "/work", Verdict::Rejected);
    remember(approved.clone());
    remember(rejected.clone());

    assert_eq!(remove(&approved), false);
    assert_eq!(remove(&rejected), true);
    assert_eq!(
        entries(thread_id),
        vec![approved],
        "the approval stays: the core holds it until /clear"
    );
}

#[test]
fn deciding_again_replaces_the_earlier_answer() {
    let thread_id = ThreadId::new();
    remember(command_entry(
        thread_id,
        &command(&["curl"]),
        "/w",
        Verdict::Rejected,
    ));
    remember(command_entry(
        thread_id,
        &command(&["curl"]),
        "/w",
        Verdict::Approved,
    ));

    assert_eq!(
        lookup_command(thread_id, &command(&["curl"]), "/w"),
        Some(Verdict::Approved)
    );
    assert_eq!(entries(thread_id).len(), 1);
}

#[test]
fn destructive_commands_are_remembered_with_their_operands() {
    assert_eq!(scope_of(&shell("rm -fR tmp")), "rm -fR tmp");
    assert_eq!(scope_label(&shell("rm -fR tmp")), "[rm -fR tmp]");

    let thread_id = ThreadId::new();
    remember(command_entry(
        thread_id,
        &shell("rm -fR tmp"),
        "/work",
        Verdict::Approved,
    ));
    assert_eq!(
        lookup_command(thread_id, &shell("rm -fR tmp"), "/work"),
        Some(Verdict::Approved)
    );
    assert_eq!(
        lookup_command(thread_id, &shell("rm -fR foo"), "/work"),
        None
    );
}

#[test]
fn long_commands_are_not_spelled_out_in_the_prompt() {
    let script = format!("rm -r tmp {} && true", "--features x ".repeat(8));
    assert_eq!(scope_label(&shell(&script)), "this exact command");
}

#[test]
fn an_approval_is_remembered_per_tool_at_the_chosen_depth() {
    let words = |text: &str| -> Vec<String> { text.split(' ').map(str::to_string).collect() };
    let scopes = |entries: Vec<Entry>| -> Vec<String> {
        entries
            .into_iter()
            .map(|entry| match entry.subject {
                Subject::Command { scope, .. } => scope,
                Subject::Path(path) => path,
            })
            .collect()
    };
    let thread_id = ThreadId::new();
    let script = shell("aws ssm list-commands --profile dev | sed -n 1p");

    assert_eq!(
        scopes(approved_entries(thread_id, &script, "/w", /*prefixes*/ None)),
        vec!["aws --profile dev ssm", "sed"]
    );
    assert_eq!(
        scopes(approved_entries(
            thread_id,
            &script,
            "/w",
            Some(&[words("aws --profile dev ssm list-commands")])
        )),
        vec!["aws --profile dev ssm list-commands", "sed"]
    );
    assert_eq!(
        scopes(approved_entries(thread_id, &script, "/w", Some(&[]))),
        vec!["aws ssm list-commands --profile dev | sed -n 1p"]
    );

    // What is remembered is left out of the next prompt for the same directory.
    let pending = |command: &[String], cwd: &str| -> Vec<String> {
        tools_to_approve(thread_id, command, cwd)
            .expect("tools")
            .iter()
            .map(|tool_use| tool_use.default_scope().join(" "))
            .collect()
    };
    assert_eq!(pending(&script, "/w"), vec!["aws --profile dev ssm", "sed"]);
    for entry in approved_entries(thread_id, &script, "/w", Some(&[words("aws --profile dev")])) {
        remember(entry);
    }
    let next = shell("aws s3 ls --profile dev | sed -n 1p | sort -u");
    assert_eq!(pending(&next, "/w"), vec!["sort"]);
    assert_eq!(
        pending(&next, "/elsewhere"),
        vec!["aws --profile dev s3", "sed", "sort"]
    );
    // Another profile is not covered by what was approved for `dev`.
    assert_eq!(
        pending(&shell("aws s3 ls --profile prod | sed -n 1p"), "/w"),
        vec!["aws --profile prod s3"]
    );
    // Everything looks covered, but there is a prompt: all of it is offered again.
    assert_eq!(
        pending(&shell("aws s3 ls --profile dev"), "/w"),
        vec!["aws --profile dev s3"]
    );
}
