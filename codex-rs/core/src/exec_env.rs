pub use codex_apply_patch::CODEX_APPLY_PATCH_PRESERVE_LINE_ENDINGS_ENV_VAR;
use codex_protocol::SessionId;
use codex_protocol::ThreadId;
#[cfg(test)]
use codex_protocol::config_types::EnvironmentVariablePattern;
use codex_protocol::config_types::ShellEnvironmentPolicy;
use codex_protocol::models::ActivePermissionProfile;
use codex_protocol::shell_environment;
use std::collections::HashMap;

pub use codex_protocol::shell_environment::CODEX_SESSION_ID_ENV_VAR;
pub use codex_protocol::shell_environment::CODEX_THREAD_ID_ENV_VAR;
pub use codex_protocol::shell_environment::CODEX_TOOL_CALL_ID_ENV_VAR;
pub(crate) use codex_protocol::shell_environment::set_tool_call_id_env_var;

pub(crate) const CODEX_VERSION_ENV_VAR: &str = "CODEX_VERSION";

/// Informational name of the active permission profile. Child processes can
/// overwrite this value, so it must not be treated as proof of enforcement.
pub const CODEX_PERMISSION_PROFILE_ENV_VAR: &str = "CODEX_PERMISSION_PROFILE";

/// Construct an environment map based on the rules in the specified policy. The
/// resulting map can be passed directly to `Command::envs()` after calling
/// `env_clear()` to ensure no unintended variables are leaked to the spawned
/// process.
///
/// The derivation follows the algorithm documented in the struct-level comment
/// for [`ShellEnvironmentPolicy`].
///
/// `CODEX_THREAD_ID` is injected when a thread id is provided, even when
/// `include_only` is set.
pub fn create_env(
    policy: &ShellEnvironmentPolicy,
    thread_id: Option<ThreadId>,
) -> HashMap<String, String> {
    let thread_id = thread_id.map(|thread_id| thread_id.to_string());
    let mut env = shell_environment::create_env(policy, thread_id.as_deref());
    // boa-codex: the bearer token of a model endpoint is for Codex, never for the commands
    // the model runs, whatever the variable is called and whatever the policy says.
    for env_key in codex_model_provider_info::endpoint_token_vars() {
        env.remove(&env_key);
    }
    env
}

/// The AWS account a command that names no `--profile` works in: the profile in the
/// environment the policy hands a command, which is not this process's own — what the policy
/// drops names no account. Recorded at startup so an approval can name the account a command
/// really works in (`AWS_PROFILE` in the shell Codex was started from, for instance).
pub fn inherited_aws_environment<I, T>(
    policy: &ShellEnvironmentPolicy,
    vars: I,
) -> codex_protocol::aws_env::AwsEnvironment
where
    I: IntoIterator<Item = (T, T)>,
    T: AsRef<str>,
{
    let env = shell_environment::create_env_from_vars(
        vars.into_iter()
            .map(|(name, value)| (name.as_ref().to_string(), value.as_ref().to_string())),
        policy,
        /*thread_id*/ None,
    );
    codex_protocol::aws_env::AwsEnvironment::from_env(env)
}

/// Exposes the shared root-session identity and harness version to shell commands.
pub(crate) fn inject_session_env(env: &mut HashMap<String, String>, session_id: SessionId) {
    env.insert(CODEX_SESSION_ID_ENV_VAR.to_string(), session_id.to_string());
    if false {
        env.retain(|key, _| !key.eq_ignore_ascii_case(CODEX_VERSION_ENV_VAR));
    }
    env.insert(
        CODEX_VERSION_ENV_VAR.to_string(),
        env!("CARGO_PKG_VERSION").to_string(),
    );
}

/// boa-codex: on Linux the sandbox runs commands in a user namespace, where files owned by
/// root look like they belong to nobody, and ssh refuses a system config it does not think
/// root owns ("Bad owner or permissions on /etc/ssh/ssh_config.d/..."). Point git's ssh at
/// the user's own config instead, unless the user chose a command already.
pub(crate) fn inject_confined_ssh_env(env: &mut HashMap<String, String>) {
    if !cfg!(target_os = "linux")
        || codex_protocol::cwd_confinement::active().is_none()
        || env.contains_key("GIT_SSH_COMMAND")
        || env.contains_key("GIT_SSH")
    {
        return;
    }
    let config = env
        .get("HOME")
        .map(|home| std::path::Path::new(home).join(".ssh/config"))
        .filter(|path| path.is_file());
    let config = config.map_or_else(
        || "/dev/null".to_string(),
        |path| path.to_string_lossy().into_owned(),
    );
    env.insert(
        "GIT_SSH_COMMAND".to_string(),
        format!("ssh -F '{}'", config.replace('\'', "'\\''")),
    );
}

/// boa-codex: confined commands cannot write to `/tmp` or the user's `$TMPDIR`, so a build
/// that links (`cc` writes scratch files there) fails with "Read-only file system". Give
/// them `tmp` in the launch directory instead.
pub(crate) fn inject_confined_tmpdir(env: &mut HashMap<String, String>) {
    let Some(dir) = codex_protocol::cwd_confinement::active().and_then(|c| c.scratch_dir()) else {
        return;
    };
    if std::fs::create_dir_all(&dir).is_ok() {
        env.insert("TMPDIR".to_string(), dir.to_string_lossy().into_owned());
    }
}

/// boa-codex: cargo keeps what it downloads in one folder for the whole machine
/// (`~/.cargo`), outside the confinement, and every other Rust project builds from it. In
/// a Rust project started without `CARGO_HOME`, confined commands get a cargo home of
/// their own in the launch directory instead, so a build writes nothing outside it.
pub(crate) fn inject_confined_cargo_home(env: &mut HashMap<String, String>) {
    if env.contains_key("CARGO_HOME") {
        return;
    }
    let Some(dir) =
        codex_protocol::cwd_confinement::active().and_then(|c| c.project_cargo_home())
    else {
        return;
    };
    if std::fs::create_dir_all(&dir).is_ok() {
        env.insert("CARGO_HOME".to_string(), dir.to_string_lossy().into_owned());
    }
}

/// Injects the selected named permission profile into a shell tool's environment.
///
/// This is applied after the shell environment policy so the runtime-selected
/// profile wins over inherited or configured values.
pub(crate) fn inject_permission_profile_env(
    env: &mut HashMap<String, String>,
    active_permission_profile: Option<&ActivePermissionProfile>,
) {
    if false {
        env.retain(|key, _| !key.eq_ignore_ascii_case(CODEX_PERMISSION_PROFILE_ENV_VAR));
    } else {
        env.remove(CODEX_PERMISSION_PROFILE_ENV_VAR);
    }
    if let Some(active_permission_profile) = active_permission_profile {
        env.insert(
            CODEX_PERMISSION_PROFILE_ENV_VAR.to_string(),
            active_permission_profile.id.clone(),
        );
    }
}

/// Enables line-ending preservation for older standalone patch executables,
/// including those provided by remote executors. Override inherited values so
/// they cannot restore the legacy normalization behavior.
pub fn inject_apply_patch_env(env: &mut HashMap<String, String>) {
    env.retain(|key, _| !key.eq_ignore_ascii_case(CODEX_APPLY_PATCH_PRESERVE_LINE_ENDINGS_ENV_VAR));
    env.insert(
        CODEX_APPLY_PATCH_PRESERVE_LINE_ENDINGS_ENV_VAR.to_string(),
        "1".to_string(),
    );
}

#[cfg(test)]
fn populate_env<I>(
    vars: I,
    policy: &ShellEnvironmentPolicy,
    thread_id: Option<ThreadId>,
) -> HashMap<String, String>
where
    I: IntoIterator<Item = (String, String)>,
{
    let thread_id = thread_id.map(|thread_id| thread_id.to_string());
    shell_environment::populate_env(vars, policy, thread_id.as_deref())
}

#[cfg(test)]
#[path = "exec_env_tests.rs"]
mod tests;
