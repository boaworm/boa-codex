use std::collections::HashMap;
use std::process::Command;

use pretty_assertions::assert_eq;

use super::*;

const CHILD_MODE_ENV_VAR: &str = "CODEX_SHELL_ENVIRONMENT_SCRUBBER_TEST_MODE";
const TEST_NAME: &str =
    "shell_environment::tests::command_scrubber_removes_names_from_real_child_environment";

#[test]
fn tool_call_id_replaces_platform_equivalent_names() {
    let representable = format!("exec-雪-{}", "x".repeat(512));
    for (call_id, expected_call) in [
        (None, None),
        (Some(""), Some("")),
        (Some("invalid\0call"), None),
        (Some("current-call"), Some("current-call")),
        (Some(representable.as_str()), Some(representable.as_str())),
    ] {
        let mut env = HashMap::from([
            ("CODEX_TOOL_CALL_ID".to_string(), "stale-call".to_string()),
            (
                "Codex_Tool_Call_Id".to_string(),
                "mixed-case-call".to_string(),
            ),
            (
                "codex_tool_call_id".to_string(),
                "lowercase-call".to_string(),
            ),
            ("OTHER".to_string(), "unchanged".to_string()),
        ]);

        set_tool_call_id_env_var(&mut env, call_id);

        let mut expected = HashMap::from([("OTHER".to_string(), "unchanged".to_string())]);
        expected.extend([
            (
                "Codex_Tool_Call_Id".to_string(),
                "mixed-case-call".to_string(),
            ),
            (
                "codex_tool_call_id".to_string(),
                "lowercase-call".to_string(),
            ),
        ]);
        if let Some(expected_call) = expected_call {
            expected.insert("CODEX_TOOL_CALL_ID".to_string(), expected_call.to_string());
        }
        assert_eq!(env, expected, "call_id: {call_id:?}");
    }
}

#[test]
fn non_inheritable_environment_is_removed_after_policy_overrides() {
    let vars = [
        ("SAFE".to_string(), "inherited".to_string()),
        (
            "codex_guardian_decisions_api_key".into(),
            "synthetic-inherited-key".into(),
        ),
        ("node_repl_auth_token".into(), "inherited-token".into()),
        ("OPENAI_IDENTITY_TOKEN_SOURCE".into(), "spiffe".into()),
        ("openai_spiffe_audience".into(), "codex-test".into()),
        (
            "OpenAI_Spiffe_Id".into(),
            "spiffe://example.org/workload".into(),
        ),
        (
            "openai_federation_rule_id".to_string(),
            "inherited-rule".to_string(),
        ),
        (
            "OPENAI_WORKLOAD_IDENTITY_CONTEXT".to_string(),
            r#"{"instance_id":"box-one"}"#.to_string(),
        ),
        (
            "codex_exec_server_noise_auth_token".to_string(),
            "inherited-noise-token".to_string(),
        ),
    ];
    let policy = ShellEnvironmentPolicy {
        inherit: ShellEnvironmentPolicyInherit::All,
        ignore_default_excludes: true,
        r#set: HashMap::from([
            ("SAFE".to_string(), "override".to_string()),
            (
                "CODEX_GUARDIAN_DECISIONS_API_KEY".into(),
                "synthetic-override-key".into(),
            ),
            ("Node_Repl_Auth_Token".into(), "configured-token".into()),
            (
                "OpenAI_Identity_Token_File".to_string(),
                "/run/identity-token".to_string(),
            ),
            (
                "Codex_Exec_Server_Noise_Auth_Token".to_string(),
                "configured-noise-token".to_string(),
            ),
        ]),
        ..Default::default()
    };

    assert_eq!(
        populate_env(vars, &policy, /*thread_id*/ None),
        HashMap::from([("SAFE".to_string(), "override".to_string())])
    );
}

#[test]
fn command_scrubber_removes_names_from_real_child_environment() {
    if std::env::var_os(CHILD_MODE_ENV_VAR).is_none() {
        let output = Command::new(std::env::current_exe().expect("locate current test binary"))
            .args([TEST_NAME, "--exact", "--nocapture"])
            .env(CHILD_MODE_ENV_VAR, "1")
            .env(
                "Codex_Guardian_Decisions_Api_Key",
                "synthetic-inherited-key",
            )
            .env("Node_Repl_Auth_Token", "inherited-token")
            .env("OpenAI_Federation_Rule_Id", "inherited-rule")
            .env(
                "OpenAI_Workload_Identity_Context",
                r#"{"instance_id":"box-one"}"#,
            )
            .env(
                "Codex_Exec_Server_Noise_Auth_Token",
                "inherited-noise-token",
            )
            .output()
            .expect("run inherited-environment test process");
        assert!(
            output.status.success(),
            "child failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        return;
    }

    let mut command = environment_command();
    command
        .env("NODE_REPL_AUTH_TOKEN", "configured-token")
        .env("openai_identity_token_file", "/run/identity-token")
        .env(
            CODEX_EXEC_SERVER_NOISE_AUTH_TOKEN_ENV_VAR,
            "configured-noise-token",
        )
        .env("CODEX_GUARDIAN_DECISIONS_API_KEY", "synthetic-override-key")
        .env("SAFE", "value");
    scrub_non_inheritable_env_vars(&mut command);
    let output = command.output().expect("read child environment");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let restricted_names = stdout
        .lines()
        .filter_map(|line| line.split_once('=').map(|(name, _)| name))
        .filter(|name| is_non_inheritable_env_var(name))
        .collect::<Vec<_>>();
    assert_eq!(restricted_names, Vec::<&str>::new());
}

fn environment_command() -> Command {
    Command::new("env")
}

/// The names a credential can hide behind, and the value that hides by itself.
#[test]
fn default_exclude_hides_credentials_by_name_and_by_value() {
    let vars = [
        ("PGPASSWORD".to_string(), "postgres-password".to_string()),
        ("MYSQL_PWD".to_string(), "mysql-password".to_string()),
        ("LDAP_PASSWD".to_string(), "ldap-password".to_string()),
        ("SSH_PASSPHRASE".to_string(), "key-passphrase".to_string()),
        ("AZURE_DEVOPS_EXT_PAT".to_string(), "devops-pat".to_string()),
        ("GH_PAT_READ".to_string(), "read-only-pat".to_string()),
        ("GOOGLE_CREDENTIALS".to_string(), "service-account.json".to_string()),
        ("CREDENTIALS".to_string(), "plain-name".to_string()),
        ("DOCKER_AUTH_CONFIG".to_string(), "base64-docker-login".to_string()),
        ("GH200_AUTH".to_string(), "endpoint-token".to_string()),
        (
            "DATABASE_URL".to_string(),
            "postgres://alice:s3cret@db.internal/app".to_string(),
        ),
        (
            "APP_URI".to_string(),
            "https://bob:t0ken@api.internal/v1?x=1".to_string(),
        ),
        // Not credentials, and needed to build or run anything.
        ("PWD".to_string(), "/home/dev/project".to_string()),
        ("OLDPWD".to_string(), "/home/dev".to_string()),
        ("PATH".to_string(), "/usr/bin".to_string()),
        ("PATTERN".to_string(), "kept".to_string()),
        (
            "PATH_PREFIX".to_string(),
            "/usr/local".to_string(),
        ),
        (
            "REGISTRY_URL".to_string(),
            "https://registry.internal/v2".to_string(),
        ),
        ("EMAIL".to_string(), "dev@example.com".to_string()),
        ("SSH_AUTH_SOCK".to_string(), "/run/user/1000/vscode-ssh-auth-sock".to_string()),
    ];
    let policy = ShellEnvironmentPolicy {
        inherit: ShellEnvironmentPolicyInherit::All,
        ..Default::default()
    };

    let env = populate_env(vars, &policy, /*thread_id*/ None);

    let kept: Vec<&str> = env.keys().map(String::as_str).collect();
    let mut expected = vec![
        "PWD",
        "OLDPWD",
        "PATH",
        "PATTERN",
        "PATH_PREFIX",
        "REGISTRY_URL",
        "EMAIL",
        "SSH_AUTH_SOCK",
    ];
    expected.sort();
    let mut kept_sorted = kept.clone();
    kept_sorted.sort();
    assert_eq!(kept_sorted, expected, "kept: {kept:?}");
}

/// A user who asks for the whole environment gets the names back, but still not the names
/// that hold a token of Codex's own endpoint, which no policy restores.
#[test]
fn registered_token_variables_survive_no_policy_and_no_override() {
    const ENDPOINT_TOKEN: &str = "T14_REGISTERED_ENDPOINT_TOKEN";
    const ENDPOINT_HEADER: &str = "T14_REGISTERED_GATEWAY_HEADER";
    register_non_inheritable_env_vars([ENDPOINT_TOKEN, ENDPOINT_HEADER]);
    assert!(is_non_inheritable_env_var(ENDPOINT_TOKEN));
    assert!(is_non_inheritable_env_var(&ENDPOINT_TOKEN.to_lowercase()));

    let vars = [
        ("SAFE".to_string(), "inherited".to_string()),
        (ENDPOINT_TOKEN.to_string(), "secret-token".to_string()),
        (ENDPOINT_HEADER.to_string(), "gateway-token".to_string()),
    ];
    let policy = ShellEnvironmentPolicy {
        inherit: ShellEnvironmentPolicyInherit::All,
        ignore_default_excludes: true,
        r#set: HashMap::from([(
            ENDPOINT_TOKEN.to_string(),
            "configured-token".to_string(),
        )]),
        ..Default::default()
    };

    assert_eq!(
        populate_env(vars, &policy, /*thread_id*/ None),
        HashMap::from([("SAFE".to_string(), "inherited".to_string())])
    );
}

/// The value rule looks at the authority only: a `@` in a path or a query is not a user.
#[test]
fn only_a_url_with_userinfo_is_read_as_a_credential() {
    for (value, hidden) in [
        ("postgres://alice:s3cret@db.internal/app", true),
        ("postgres://alice@db.internal/app", true),
        ("https://user:pass@host", true),
        ("https://host/@alice", false),
        ("https://host/app?redirect=https://bob:pw@evil", false),
        ("https://host/a@b", false),
        ("alice:s3cret@db.internal", false),
        ("file:///home/dev/.ssh/id_ed25519", false),
        ("", false),
    ] {
        assert_eq!(
            value_is_url_with_userinfo(value),
            hidden,
            "value: {value:?}"
        );
    }
}
