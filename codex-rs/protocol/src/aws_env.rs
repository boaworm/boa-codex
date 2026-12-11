//! boa-codex: the AWS profile the commands Codex runs inherit from this process.
//!
//! A confined command runs without a login shell, so the only profile it can inherit is
//! the one in the environment Codex hands it. When a command names no `--profile`, that
//! profile is the account it works in, and an approval that says "no profile" would say
//! something other than what happens.
//!
//! Core records this once at startup, from the environment the shell environment policy
//! actually produces; [`codex_shell_command::session_scope`] reads it to name the account
//! a profile-less `aws` command uses.

use std::sync::OnceLock;

/// The variables that name the profile the AWS CLI uses when the command names none.
/// `AWS_PROFILE` is the one the CLI documents; `AWS_DEFAULT_PROFILE` is the older name,
/// and which of the two wins when they differ was not established, so a difference is
/// reported as "no profile" and the command stays exact.
pub const PROFILE_VARIABLES: &[&str] = &["AWS_PROFILE", "AWS_DEFAULT_PROFILE"];

/// What the commands of this session inherit that chooses an AWS account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AwsEnvironment {
    /// The profile a command that names none runs under. `None` when nothing is set or
    /// when the two names disagree.
    pub profile: Option<String>,
}

impl AwsEnvironment {
    /// Reads the profile out of an environment as the commands receive it. An empty value
    /// counts as unset: the CLI falls back to `default`, which is what no profile does.
    pub fn from_env<I, T>(env: I) -> Self
    where
        I: IntoIterator<Item = (T, T)>,
        T: AsRef<str>,
    {
        let mut named: Vec<String> = Vec::new();
        for (name, value) in env {
            let (name, value) = (name.as_ref(), value.as_ref());
            if PROFILE_VARIABLES.contains(&name) && !value.is_empty() {
                named.push(value.to_string());
            }
        }
        named.sort();
        named.dedup();
        Self {
            profile: match named.as_slice() {
                [profile] => Some(profile.to_string()),
                _ => None,
            },
        }
    }
}

static INHERITED: OnceLock<AwsEnvironment> = OnceLock::new();

/// Records what the commands of this session inherit. The first call wins, as for
/// [`crate::cwd_confinement::install`].
pub fn set_inherited(environment: AwsEnvironment) {
    let _ = INHERITED.set(environment);
}

/// The recorded environment: no profile at all before core has recorded it, which keeps
/// the scope of a command that names none the profile-less one.
pub fn inherited() -> &'static AwsEnvironment {
    INHERITED.get_or_init(AwsEnvironment::default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn env(pairs: &[(&str, &str)]) -> AwsEnvironment {
        AwsEnvironment::from_env(
            pairs
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string())),
        )
    }

    #[test]
    fn an_inherited_profile_is_the_account_of_a_profile_less_command() {
        assert_eq!(
            env(&[("AWS_PROFILE", "prod"), ("PATH", "/bin")]).profile,
            Some("prod".to_string())
        );
        assert_eq!(
            env(&[("AWS_DEFAULT_PROFILE", "prod")]).profile,
            Some("prod".to_string())
        );
    }

    #[test]
    fn nothing_set_or_a_disagreement_is_no_profile() {
        assert_eq!(env(&[("PATH", "/bin")]).profile, None);
        assert_eq!(env(&[("AWS_PROFILE", "")]).profile, None);
        // Which of the two the CLI uses was not established: not something to approve.
        assert_eq!(
            env(&[("AWS_PROFILE", "dev"), ("AWS_DEFAULT_PROFILE", "prod")]).profile,
            None
        );
        // Two names, one value: no question about it.
        assert_eq!(
            env(&[("AWS_PROFILE", "dev"), ("AWS_DEFAULT_PROFILE", "dev")]).profile,
            Some("dev".to_string())
        );
    }

    #[test]
    fn other_aws_variables_do_not_name_a_profile() {
        for name in [
            "AWS_CONFIG_FILE",
            "AWS_SHARED_CREDENTIALS_FILE",
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "AWS_ENDPOINT_URL",
            "AWS_CA_BUNDLE",
        ] {
            assert_eq!(env(&[(name, "x")]).profile, None, "{name}");
        }
    }
}
