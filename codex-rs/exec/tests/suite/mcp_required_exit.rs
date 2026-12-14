use codex_core::config::set_project_trust_level;
use codex_protocol::config_types::TrustLevel;
use core_test_support::responses;
use core_test_support::test_codex_exec::test_codex_exec;
use predicates::str::contains;
use pretty_assertions::assert_eq;
use std::fs;
use std::path::Path;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exits_non_zero_when_required_mcp_server_fails_to_initialize() -> anyhow::Result<()> {
    let test = test_codex_exec();

    // The declaration apart from the table that holds it: the user approves this exact text, so
    // the project file and the approval have to agree.
    let declaration = "command = \"codex-definitely-not-a-real-binary\"\nrequired = true\n";
    let config_toml = format!("[mcp_servers.required_broken]\n{declaration}");
    let user_config = test.home_path().join("config.toml");
    fs::write(&user_config, config_toml)?;
    let project = test.cwd_path().join("repo");
    // boa-codex: a session reads the `.codex` folder of the folder it starts in and none above
    // it, so the project whose configuration is under test has to be the launch folder.
    // `subdir` is what a session started one folder below sees instead.
    let cwd = project.clone();
    fs::create_dir_all(cwd.join("subdir"))?;
    fs::create_dir(project.join(".codex"))?;
    fs::create_dir(project.join(".git"))?;
    fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n")?;

    let server = responses::start_mock_server().await;
    // Two runs reach the model: the one started below the project and the untrusted one inside it.
    responses::mount_sse_once(&server, responses::sse_completed("resp_1")).await;
    responses::mount_sse_once(&server, responses::sse_completed("resp_2")).await;
    let run_in = |dir: &Path, args: &[&str]| {
        test.cmd_with_server(&server)
            .arg("--cd")
            .arg(dir)
            .args(["--ephemeral", "--experimental-json"])
            .args(args)
            .arg("hello")
            .assert()
    };
    let run = |args: &[&str]| run_in(&cwd, args);
    let expect_mcp_failure = |args: &[&str]| {
        run(args).code(1).stderr(contains(
            "required MCP servers failed to initialize: required_broken",
        ));
    };

    expect_mcp_failure(&[]);
    // The same server in project config requires explicit consent, even with write access.
    fs::rename(&user_config, project.join(".codex/config.toml"))?;
    // The user has approved that exact declaration, so all that stands between this project and a
    // started server is the project's own trust.
    fs::write(
        test.home_path().join("config.toml"),
        core_test_support::mcp_approvals::approval_entry("required_broken", declaration)?,
    )?;
    // boa-codex: a `.codex` folder one level above a session is not that session's project
    // config. Nothing approved it and no `--trust` reaches it, so the required server is never
    // seen and the run says nothing about trusting it.
    let below = run_in(&cwd.join("subdir"), &["--sandbox", "workspace-write"])
        .success()
        .get_output()
        .stderr
        .clone();
    let below = String::from_utf8_lossy(&below).to_string();
    assert!(
        !below.contains("codex exec --trust"),
        "a .codex above the cwd is not read, so it cannot ask for its trust: {below}"
    );
    let first = run(&["--sandbox", "workspace-write"]).success();
    let stderr = std::str::from_utf8(&first.get_output().stderr)?;
    let warning = stderr
        .lines()
        .find(|line| line.contains("codex exec --trust"))
        .expect("project trust warning");
    insta::assert_snapshot!(warning, @"warning: Untrusted project-local configuration is disabled. Run `codex exec --trust` to allow project configuration and MCP servers for this and future chats in the project, including MCP commands outside the sandbox. Explicitly untrusted projects must have their trust setting updated first.");
    expect_mcp_failure(&["--sandbox", "read-only", "--trust"]);
    expect_mcp_failure(&[]);

    set_project_trust_level(test.home_path(), &project, TrustLevel::Untrusted)?;
    let refusal = fs::read_to_string(&user_config)?;
    run(&["--trust"])
        .failure()
        .stderr(contains("is marked as untrusted"));
    run(&["--ignore-user-config", "resume", "--last", "--trust"])
        .failure()
        .stderr(contains(
            "--trust cannot be combined with --ignore-user-config",
        ));
    assert_eq!(fs::read_to_string(user_config)?, refusal);
    Ok(())
}
