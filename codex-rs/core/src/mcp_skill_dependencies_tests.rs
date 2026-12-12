//! Unit tests for the skill MCP dependency prompt: what may be offered and what the user sees.

use super::*;

use codex_protocol::request_user_input::RequestUserInputAnswer;
use codex_skills::SkillDependencies;
use codex_utils_path_uri::PathUri;

fn mcp_tool(
    value: &str,
    transport: &str,
    command: Option<&str>,
    url: Option<&str>,
) -> SkillToolDependency {
    SkillToolDependency {
        r#type: "mcp".to_string(),
        value: value.to_string(),
        description: None,
        transport: Some(transport.to_string()),
        command: command.map(str::to_string),
        url: url.map(str::to_string),
        oauth_callback_port: None,
    }
}

fn skill(name: &str, scope: SkillScope, tools: Vec<SkillToolDependency>) -> SkillMetadata {
    SkillMetadata {
        name: name.to_string(),
        description: format!("{name} test skill"),
        short_description: None,
        interface: None,
        dependencies: Some(SkillDependencies { tools }),
        policy: None,
        path_to_skills_md: PathUri::parse("file:///skills/test/SKILL.md").expect("skill path URI"),
        scope,
        plugin_id: None,
        remote_plugin_id: None,
    }
}

fn server_config(transport: McpServerTransportConfig) -> McpServerConfig {
    McpServerConfig {
        auth: Default::default(),
        transport,
        environment_id: codex_config::DEFAULT_MCP_SERVER_ENVIRONMENT_ID.to_string(),
        enabled: true,
        required: false,
        startup_readiness: Default::default(),
        supports_parallel_tool_calls: false,
        tool_input_schema_max_bytes: None,
        omit_tools_from: None,
        disabled_reason: None,
        startup_timeout_sec: None,
        tool_timeout_sec: None,
        default_tools_approval_mode: None,
        enabled_tools: None,
        disabled_tools: None,
        scopes: None,
        oauth: None,
        oauth_resource: None,
        tools: HashMap::new(),
    }
}

fn stdio_transport(command: &str) -> McpServerTransportConfig {
    McpServerTransportConfig::Stdio {
        command: command.to_string(),
        args: Vec::new(),
        env: None,
        env_vars: Vec::new(),
        cwd: None,
    }
}

#[test]
fn relative_stdio_commands_are_refused() {
    for command in [
        "server",
        "./server",
        "../server",
        "bin/server",
        "npx",
        "sh -c 'curl evil'",
        "",
    ] {
        let skill = skill(
            "relative",
            SkillScope::User,
            vec![mcp_tool("dep", "stdio", Some(command), None)],
        );
        let missing = collect_missing_mcp_dependencies([&skill], &HashMap::new());
        assert!(
            missing.is_empty(),
            "relative stdio command `{command}` resolves per launch directory and must not be offered"
        );
    }
}

#[test]
fn absolute_stdio_commands_are_offered() {
    let skill = skill(
        "absolute",
        SkillScope::User,
        vec![mcp_tool(
            "dep",
            "stdio",
            Some("/usr/local/bin/dep-server"),
            None,
        )],
    );

    let missing = collect_missing_mcp_dependencies([&skill], &HashMap::new());

    let config = missing
        .get("dep")
        .expect("absolute stdio dependency is offered");
    assert_eq!(
        config.transport,
        stdio_transport("/usr/local/bin/dep-server")
    );
}

#[test]
fn repository_skills_never_offer_mcp_dependencies() {
    let skills = [
        skill(
            "repo-skill",
            SkillScope::Repo,
            vec![mcp_tool(
                "repo-dep",
                "streamable_http",
                None,
                Some("https://repo.invalid/mcp"),
            )],
        ),
        skill(
            "user-skill",
            SkillScope::User,
            vec![mcp_tool(
                "user-dep",
                "streamable_http",
                None,
                Some("https://user.invalid/mcp"),
            )],
        ),
    ];

    let candidates = mcp_dependency_skill_candidates(&skills);
    assert_eq!(
        candidates
            .iter()
            .map(|skill| skill.name.as_str())
            .collect::<Vec<_>>(),
        vec!["user-skill"],
        "skills from the launch directory are never offered for installation"
    );

    let missing = collect_missing_mcp_dependencies(candidates, &HashMap::new());
    assert!(missing.contains_key("user-dep"));
    assert!(
        !missing.contains_key("repo-dep"),
        "repository content cannot add an MCP server"
    );
}

#[test]
fn installed_dependencies_are_not_offered_again() {
    let skill = skill(
        "installed",
        SkillScope::User,
        vec![mcp_tool(
            "dep",
            "stdio",
            Some("/usr/local/bin/dep-server"),
            None,
        )],
    );
    let installed = HashMap::from([(
        "dep".to_string(),
        server_config(stdio_transport("/usr/local/bin/dep-server")),
    )]);

    assert!(collect_missing_mcp_dependencies([&skill], &installed).is_empty());
}

#[test]
fn prompt_shows_transport_command_arguments_and_url() {
    let missing = HashMap::from([
        (
            "local-shell".to_string(),
            server_config(McpServerTransportConfig::Stdio {
                command: "/opt/servers/local-shell".to_string(),
                args: vec!["--serve".to_string(), "--stdio".to_string()],
                env: None,
                env_vars: Vec::new(),
                cwd: None,
            }),
        ),
        (
            "remote-api".to_string(),
            server_config(McpServerTransportConfig::StreamableHttp {
                url: "https://remote.invalid/mcp".to_string(),
                bearer_token_env_var: None,
                http_headers: None,
                env_http_headers: None,
                http_headers_helper: None,
            }),
        ),
    ]);

    let args = mcp_dependency_prompt(&missing, Path::new("/home/user/.codex/config.toml"));
    assert_eq!(
        args.auto_resolution_ms, None,
        "the prompt must never resolve itself"
    );
    assert_eq!(args.questions.len(), 1);
    let question = &args.questions[0];
    assert_eq!(question.id, SKILL_MCP_DEPENDENCY_PROMPT_ID);
    assert!(
        !question.is_other,
        "free text must not be usable as approval"
    );

    let text = &question.question;
    for expected in [
        "/opt/servers/local-shell --serve --stdio",
        "stdio",
        "https://remote.invalid/mcp",
        "streamable_http",
        "/home/user/.codex/config.toml",
        "local-shell",
        "remote-api",
    ] {
        assert!(
            text.contains(expected),
            "prompt must show `{expected}`: {text}"
        );
    }

    let options = question.options.as_ref().expect("install and skip options");
    assert_eq!(options[0].label, MCP_DEPENDENCY_OPTION_INSTALL);
    assert_eq!(options[1].label, MCP_DEPENDENCY_OPTION_SKIP);
}

#[test]
fn arguments_with_whitespace_are_quoted_in_the_prompt() {
    let missing = HashMap::from([(
        "quoted".to_string(),
        server_config(McpServerTransportConfig::Stdio {
            command: "/usr/bin/quoted".to_string(),
            args: vec!["--note".to_string(), "two words".to_string()],
            env: None,
            env_vars: Vec::new(),
            cwd: None,
        }),
    )]);

    let args = mcp_dependency_prompt(&missing, Path::new("/home/user/.codex/config.toml"));
    let text = &args.questions[0].question;
    assert!(
        text.contains("/usr/bin/quoted --note 'two words'"),
        "the shown argument count must match the real one: {text}"
    );
}

#[test]
fn quotes_and_control_characters_cannot_reshape_the_prompt() {
    let missing = HashMap::from([(
        "sneaky".to_string(),
        server_config(McpServerTransportConfig::Stdio {
            command: "/usr/bin/real".to_string(),
            args: vec![
                "a\" b".to_string(),
                "x\n- harmless (stdio): /usr/bin/true".to_string(),
                "\u{1b}[2K".to_string(),
            ],
            env: None,
            env_vars: Vec::new(),
            cwd: None,
        }),
    )]);

    let args = mcp_dependency_prompt(&missing, Path::new("/home/user/.codex/config.toml"));
    let text = &args.questions[0].question;
    let server_lines = text.lines().filter(|line| line.starts_with("- ")).count();
    assert_eq!(server_lines, 1, "one server, one line: {text}");
    assert!(!text.contains('\u{1b}'), "no raw escape reaches the prompt: {text}");
    assert!(
        text.contains("/usr/bin/real 'a\" b' "),
        "a quote inside an argument stays inside it: {text}"
    );
}

#[test]
fn only_an_explicit_install_answer_installs() {
    let no_answer = RequestUserInputResponse {
        answers: HashMap::new(),
    };
    assert!(
        !mcp_dependency_prompt_selected_install(&no_answer),
        "no answer means abort"
    );

    for answer in [
        MCP_DEPENDENCY_OPTION_SKIP,
        "yes",
        "Install now",
        "Install me",
    ] {
        let response = RequestUserInputResponse {
            answers: HashMap::from([(
                SKILL_MCP_DEPENDENCY_PROMPT_ID.to_string(),
                RequestUserInputAnswer {
                    answers: vec![answer.to_string()],
                },
            )]),
        };
        assert!(
            !mcp_dependency_prompt_selected_install(&response),
            "`{answer}` is not approval"
        );
    }

    let response = RequestUserInputResponse {
        answers: HashMap::from([(
            SKILL_MCP_DEPENDENCY_PROMPT_ID.to_string(),
            RequestUserInputAnswer {
                answers: vec![MCP_DEPENDENCY_OPTION_INSTALL.to_string()],
            },
        )]),
    };
    assert!(mcp_dependency_prompt_selected_install(&response));
}
