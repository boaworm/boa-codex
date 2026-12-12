use crate::config_types::EnvironmentVariablePattern;
use crate::config_types::ShellEnvironmentPolicy;
use crate::config_types::ShellEnvironmentPolicyInherit;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::sync::RwLock;

pub const CODEX_SESSION_ID_ENV_VAR: &str = "CODEX_SESSION_ID";
pub const CODEX_THREAD_ID_ENV_VAR: &str = "CODEX_THREAD_ID";
pub const CODEX_TOOL_CALL_ID_ENV_VAR: &str = "CODEX_TOOL_CALL_ID";
pub const CODEX_EXEC_SERVER_NOISE_AUTH_TOKEN_ENV_VAR: &str = "CODEX_EXEC_SERVER_NOISE_AUTH_TOKEN";
pub const OPENAI_FEDERATION_RULE_ID_ENV_VAR: &str = "OPENAI_FEDERATION_RULE_ID";
pub const OPENAI_IDENTITY_TOKEN_FILE_ENV_VAR: &str = "OPENAI_IDENTITY_TOKEN_FILE";
pub const OPENAI_IDENTITY_TOKEN_SOURCE_ENV_VAR: &str = "OPENAI_IDENTITY_TOKEN_SOURCE";
pub const OPENAI_SPIFFE_AUDIENCE_ENV_VAR: &str = "OPENAI_SPIFFE_AUDIENCE";
pub const OPENAI_SPIFFE_ID_ENV_VAR: &str = "OPENAI_SPIFFE_ID";
pub const SPIFFE_ENDPOINT_SOCKET_ENV_VAR: &str = "SPIFFE_ENDPOINT_SOCKET";
pub const OPENAI_WORKLOAD_IDENTITY_CONTEXT_ENV_VAR: &str = "OPENAI_WORKLOAD_IDENTITY_CONTEXT";

/// Environment variables that model-reachable child processes must not inherit.
pub const NON_INHERITABLE_ENV_VARS: &[&str] = &[
    CODEX_EXEC_SERVER_NOISE_AUTH_TOKEN_ENV_VAR,
    "NODE_REPL_AUTH_TOKEN",
    "CODEX_GUARDIAN_DECISIONS_API_KEY",
    OPENAI_FEDERATION_RULE_ID_ENV_VAR,
    OPENAI_IDENTITY_TOKEN_FILE_ENV_VAR,
    OPENAI_IDENTITY_TOKEN_SOURCE_ENV_VAR,
    OPENAI_SPIFFE_AUDIENCE_ENV_VAR,
    OPENAI_SPIFFE_ID_ENV_VAR,
    OPENAI_WORKLOAD_IDENTITY_CONTEXT_ENV_VAR,
];

pub fn is_non_inheritable_env_var(name: &str) -> bool {
    if NON_INHERITABLE_ENV_VARS
        .iter()
        .any(|restricted| restricted.eq_ignore_ascii_case(name))
    {
        return true;
    }
    let name = name.to_lowercase();
    registered_non_inheritable_env_vars()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&name)
}

/// Names registered at run time, lowercased so a child that re-exports a variable in another
/// case is hidden too.
fn registered_non_inheritable_env_vars() -> &'static RwLock<HashSet<String>> {
    static REGISTERED: OnceLock<RwLock<HashSet<String>>> = OnceLock::new();
    REGISTERED.get_or_init(|| RwLock::new(HashSet::new()))
}

/// boa-codex: add names to the set that no child process of this process may inherit, next to
/// the fixed list of [`NON_INHERITABLE_ENV_VARS`].
///
/// This exists for names that are only known once the configuration is loaded, above all the
/// environment variable of a model endpoint's token: `env_key` and the variables named in
/// `env_http_headers` are chosen by the user, and a name like `GH200_AUTH` need not look like a
/// credential to the patterns of [`populate_env`]. Registered names are filtered by every path
/// that builds a child environment: the shared policy builder, the shell snapshot, hooks,
/// `git_remote`, app-server `process/spawn`, exec-server, and [`scrub_non_inheritable_env_vars`].
///
/// The set only grows: a token variable stays secret for the life of the process, like the
/// provider registry it is fed from.
pub fn register_non_inheritable_env_vars(names: impl IntoIterator<Item = impl AsRef<str>>) {
    let mut registered = registered_non_inheritable_env_vars()
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    registered.extend(
        names
            .into_iter()
            .map(|name| name.as_ref().to_lowercase())
            .filter(|name| !name.is_empty()),
    );
}

pub fn set_tool_call_id_env_var(env: &mut HashMap<String, String>, tool_call_id: Option<&str>) {
    env.remove(CODEX_TOOL_CALL_ID_ENV_VAR);
    if let Some(tool_call_id) = tool_call_id.filter(|tool_call_id| !tool_call_id.contains('\0')) {
        env.insert(
            CODEX_TOOL_CALL_ID_ENV_VAR.to_string(),
            tool_call_id.to_string(),
        );
    }
}

/// Configures a child command to omit non-inheritable variables from the
/// process environment and explicit command overrides.
///
/// This prevents accidental propagation of Codex launch context; it is not a
/// filesystem security boundary for the referenced identity-token file.
pub fn scrub_non_inheritable_env_vars(command: &mut std::process::Command) {
    let configured_names = command
        .get_envs()
        .map(|(name, _)| name.to_os_string())
        .collect::<Vec<_>>();

    for name in NON_INHERITABLE_ENV_VARS {
        command.env_remove(name);
    }
    for name in std::env::vars_os()
        .map(|(name, _)| name)
        .chain(configured_names)
    {
        if name.to_str().is_some_and(is_non_inheritable_env_var) {
            command.env_remove(name);
        }
    }
}

/// Construct a shell environment from the supplied process environment and
/// shell-environment policy.
pub fn create_env(
    policy: &ShellEnvironmentPolicy,
    thread_id: Option<&str>,
) -> HashMap<String, String> {
    create_env_from_vars(std::env::vars(), policy, thread_id)
}

pub fn create_env_from_vars<I>(
    vars: I,
    policy: &ShellEnvironmentPolicy,
    thread_id: Option<&str>,
) -> HashMap<String, String>
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut env_map = populate_env(vars, policy, thread_id);

    if false {
        // This is a workaround to address the failures we are seeing in the
        // following tests when run via Bazel on Windows:
        //
        // ```
        // suite::shell_command::unicode_output::with_login
        // suite::shell_command::unicode_output::without_login
        // ```
        //
        // Currently, we can only reproduce these failures in CI, which makes
        // iteration times long, so we include this quick fix for now to unblock
        // getting the Windows Bazel build running.
        if !env_map.keys().any(|k| k.eq_ignore_ascii_case("PATHEXT")) {
            env_map.insert("PATHEXT".to_string(), ".COM;.EXE;.BAT;.CMD".to_string());
        }
    }
    env_map
}

pub fn populate_env<I>(
    vars: I,
    policy: &ShellEnvironmentPolicy,
    thread_id: Option<&str>,
) -> HashMap<String, String>
where
    I: IntoIterator<Item = (String, String)>,
{
    // Step 1 - determine the starting set of variables based on the
    // `inherit` strategy.
    let mut env_map: HashMap<String, String> = match policy.inherit {
        ShellEnvironmentPolicyInherit::All => vars.into_iter().collect(),
        ShellEnvironmentPolicyInherit::None => HashMap::new(),
        ShellEnvironmentPolicyInherit::Core => {
            let core_env_vars = UNIX_CORE_ENV_VARS;

            vars.into_iter()
                .filter(|(k, _)| {
                    core_env_vars
                        .iter()
                        .any(|allowed| allowed.eq_ignore_ascii_case(k))
                })
                .collect()
        }
    };

    let matches_any = |name: &str, patterns: &[EnvironmentVariablePattern]| -> bool {
        patterns.iter().any(|pattern| pattern.matches(name))
    };

    // Step 2 - Apply the default exclude if not disabled.
    if !policy.ignore_default_excludes {
        let default_excludes = DEFAULT_EXCLUDE_PATTERNS
            .iter()
            .map(|pattern| EnvironmentVariablePattern::new_case_insensitive(pattern))
            .collect::<Vec<_>>();
        env_map.retain(|name, value| {
            // A name on the allow list is kept even when its value looks like a credential:
            // it is a handle the command cannot use on its own, and excluding it breaks the
            // tool it belongs to.
            DEFAULT_EXCLUDE_ALLOW_LIST
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(name))
                || (!matches_any(name, &default_excludes) && !value_is_url_with_userinfo(value))
        });
    }

    // Step 3 - Apply custom excludes.
    if !policy.exclude.is_empty() {
        env_map.retain(|k, _| !matches_any(k, &policy.exclude));
    }

    // Step 4 - Apply user-provided overrides.
    for (key, val) in &policy.r#set {
        env_map.insert(key.clone(), val.clone());
    }

    // Step 5 - If include_only is non-empty, keep only the matching vars.
    if !policy.include_only.is_empty() {
        env_map.retain(|k, _| matches_any(k, &policy.include_only));
    }

    // Step 6 - Populate the thread ID environment variable when provided.
    if let Some(thread_id) = thread_id {
        env_map.insert(CODEX_THREAD_ID_ENV_VAR.to_string(), thread_id.to_string());
    }

    // Restricted launch context cannot be restored through user-provided shell
    // environment overrides.
    env_map.retain(|name, _| !is_non_inheritable_env_var(name));

    env_map
}

const UNIX_CORE_ENV_VARS: &[&str] = &[
    "PATH", "SHELL", "TMPDIR", "TEMP", "TMP", "HOME", "LANG", "LC_ALL", "LC_CTYPE", "LOGNAME",
    "USER",
];

/// boa-codex: variable names a model-driven command must not receive by default, whatever the
/// user's `inherit` says. A name is matched case-insensitively, so a credential does not slip
/// through by being spelled differently.
///
/// Beyond the historical `*KEY*`/`*SECRET*`/`*TOKEN*`: passwords (`PGPASSWORD`, `*_PASSWORD`),
/// `*PASSWD*`, `*_PWD` (`MYSQL_PWD`; plain `PWD`/`OLDPWD` are the working directory, not a
/// password), personal access tokens (`*_PAT`, `AZURE_DEVOPS_EXT_PAT`), `*CREDENTIAL*`,
/// `*AUTH*`, and any value that is a URL carrying a user and password.
const DEFAULT_EXCLUDE_PATTERNS: &[&str] = &[
    "*KEY*",
    "*SECRET*",
    "*TOKEN*",
    "*PASSWORD*",
    "*PASSWD*",
    "*PASSPHRASE*",
    "*_PWD",
    "*_PAT",
    "*_PAT_*",
    "*CREDENTIAL*",
    "*AUTH*",
];

/// Names that the default exclude lets through although they match one of the patterns above.
///
/// `SSH_AUTH_SOCK` is the handle of the user's own ssh agent rather than a secret: only a
/// process that can already reach the socket can use it, the socket itself lies outside the
/// launch directory, and without it ssh asks for a key passphrase that no sandboxed command
/// can type. A command that really needs the agent is one `ssh` command away from approval.
const DEFAULT_EXCLUDE_ALLOW_LIST: &[&str] = &["SSH_AUTH_SOCK"];

/// Whether `value` is a URL that carries a user, and usually a password, in front of its host:
/// `postgres://alice:s3cret@db.internal/app`. Such a value is a credential even when its name
/// says nothing (`DATABASE_URL`, `APP_URI`), and it is a complete one: user, host and database.
///
/// Deliberately text-only, so no URL parser decides what a "scheme" is for an arbitrary
/// variable: only the authority in front of the first `/`, `?` or `#` is looked at, and only
/// what precedes the last `@` of that authority.
fn value_is_url_with_userinfo(value: &str) -> bool {
    let Some(after_scheme) = value.find("://").map(|index| &value[index + 3..]) else {
        return false;
    };
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(after_scheme);
    match authority.rfind('@') {
        Some(at) => !authority[..at].is_empty(),
        None => false,
    }
}

#[cfg(test)]
#[path = "shell_environment_tests.rs"]
mod tests;

#[cfg(test)]
mod non_windows_tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn make_vars(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn core_inherit_preserves_non_windows_core_vars_case_insensitively() {
        let vars = make_vars(&[
            ("path", "/usr/bin"),
            ("home", "/home/codex"),
            ("TmpDir", "/tmp/custom"),
            ("OPENAI_API_KEY", "secret"),
        ]);

        let policy = ShellEnvironmentPolicy {
            inherit: ShellEnvironmentPolicyInherit::Core,
            ignore_default_excludes: true,
            ..Default::default()
        };

        let result = populate_env(vars, &policy, /*thread_id*/ None);
        let expected = HashMap::from([
            ("path".to_string(), "/usr/bin".to_string()),
            ("home".to_string(), "/home/codex".to_string()),
            ("TmpDir".to_string(), "/tmp/custom".to_string()),
        ]);

        assert_eq!(result, expected);
    }
}
