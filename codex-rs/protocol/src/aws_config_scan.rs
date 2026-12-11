//! boa-codex: the AWS CLI's configuration file is readable by default.
//!
//! `~/.aws/config` names the profiles: account ids, roles, regions and the SSO start URL.
//! Without it the CLI answers every command with "The config profile (x) could not be
//! found", which reads like a missing profile and not like a sandbox denial. The file is
//! made readable, and only that file: the credentials file, the SSO token cache and the
//! role credential cache next to it hold secrets and stay behind the usual question.
//!
//! The format allows keys in this file too, so it is checked once at startup and held
//! back when it has one; see [`aws_config_read_root`].

use std::path::Path;
use std::path::PathBuf;

use codex_utils_absolute_path::AbsolutePathBuf;

use crate::git_config_scan::has_credential_url;

/// Keys that put a credential into the configuration file.
const SECRET_KEYS: &[&str] = &["aws_secret_access_key", "aws_session_token"];

/// Words in a key name, or in a `credential_process` argument, that say the value next to
/// them is a credential rather than a profile setting.
const CREDENTIAL_WORDS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "credential",
    "authorization",
];

/// Standard keys whose names contain one of [`CREDENTIAL_WORDS`] but that only say where a
/// credential comes from: `credential_source = Ec2InstanceMetadata`.
const NOT_CREDENTIAL_KEYS: &[&str] = &["credential_source"];

/// A bare `credential_process` argument this long and this opaque is read as a credential.
const CREDENTIAL_WORD_LEN: usize = 20;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AwsConfigReadRoot {
    /// The file commands may read: as named, and what it resolves to when that differs.
    pub granted: Vec<AbsolutePathBuf>,
    /// The file, when it holds a secret and stays unreadable, and the key that says so.
    /// Never the value.
    pub blocked: Option<(PathBuf, &'static str)>,
}

/// The AWS configuration file to make readable: `aws_config_file` (`$AWS_CONFIG_FILE`)
/// when set, else `~/.aws/config`. Only a regular file that resolves inside `home`, and
/// not one that has an `aws_secret_access_key`, an `aws_session_token`, a key named like a
/// credential, a `credential_process` that is handed one, or a URL with one in it.
pub fn aws_config_read_root(home: &Path, aws_config_file: Option<PathBuf>) -> AwsConfigReadRoot {
    let mut root = AwsConfigReadRoot::default();
    let path = aws_config_file.unwrap_or_else(|| home.join(".aws").join("config"));
    let Ok(home) = home.canonicalize() else {
        return root;
    };
    if !path.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return root;
    }
    let Ok(canonical) = path.canonicalize() else {
        return root;
    };
    if !canonical.starts_with(&home) {
        return root;
    }
    let Ok(contents) = std::fs::read_to_string(&canonical) else {
        return root;
    };
    if let Some(key) = secret_key(&contents) {
        root.blocked = Some((path, key));
        return root;
    }
    let mut paths = vec![path.clone()];
    if canonical != path {
        paths.push(canonical);
    }
    root.granted = paths
        .into_iter()
        .filter_map(|path| AbsolutePathBuf::from_absolute_path(path).ok())
        .collect();
    root
}

/// The first key of `contents` that holds a credential, named by the rule it matches, and
/// never by its value. A key that only says where a credential is (`role_arn`,
/// `web_identity_token_file`, `sso_start_url`) is not a credential and stays readable.
fn secret_key(contents: &str) -> Option<&'static str> {
    // A start URL with a token in its userinfo is a credential, and one that is commented
    // out is still in the file: this looks at the whole text, comments included.
    if has_credential_url(contents) {
        return Some("a URL with a password or token in it");
    }
    contents.lines().find_map(|line| {
        let line = line.trim_start();
        if line.starts_with('#') || line.starts_with(';') || line.starts_with('[') {
            return None;
        }
        let (key, value) = line.split_once('=')?;
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        if let Some(secret) = SECRET_KEYS.iter().copied().find(|secret| key == *secret) {
            return Some(secret);
        }
        if key.ends_with("_process") {
            // The program it names runs with the model's arguments; what it is given is
            // what matters. A token or password among them is a credential in the file.
            return holds_a_credential_argument(value)
                .then_some("a `credential_process` with a credential in its arguments");
        }
        if key.contains("password") {
            return Some("a key with `password` in its name");
        }
        // Named like a credential and not a path to one: `sso_access_token`, `bearer_token`.
        if !key.ends_with("_file")
            && !key.ends_with("_url")
            && !NOT_CREDENTIAL_KEYS.contains(&key.as_str())
            && CREDENTIAL_WORDS.iter().any(|word| key.contains(*word))
        {
            return Some("a key named like a credential, not a profile setting");
        }
        None
    })
}

/// Whether the command line of a `credential_process` is given a credential to hand round:
/// an option whose name says token, secret or password with a value next to it, or a bare
/// argument too opaque to be a profile name (`aws-vault exec prod --json` stays as it is).
fn holds_a_credential_argument(command: &str) -> bool {
    let mut words = command.split_whitespace().skip(1).peekable();
    while let Some(word) = words.next() {
        let option = word.trim_start_matches('-');
        let (name, inline) = match option.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (option, None),
        };
        let named = CREDENTIAL_WORDS.iter().any(|word| name.contains(*word));
        if named {
            match inline {
                Some(value) if !value.is_empty() => return true,
                None if words.peek().is_some_and(|next| !next.starts_with('-')) => return true,
                _ => {}
            }
        }
        // No name to go by: an argument that is neither an option, a path, nor a profile
        // name. `AKIAIOSFODNN7EXAMPLE`, a JWT, a base64 blob.
        if inline.is_none()
            && !word.starts_with('-')
            && !word.contains('/')
            && word.len() >= CREDENTIAL_WORD_LEN
            && word.chars().any(|c| c.is_ascii_digit())
            && word
                .chars()
                .any(|c| c.is_ascii_uppercase() || matches!(c, '+' | '/' | '='))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn home_with_config(contents: &str) -> tempfile::TempDir {
        let home = tempfile::tempdir().expect("home");
        std::fs::create_dir(home.path().join(".aws")).expect("aws dir");
        std::fs::write(home.path().join(".aws/config"), contents).expect("config");
        home
    }

    #[test]
    fn a_plain_profile_file_is_readable() {
        let home = home_with_config(
            "[profile dev]\nsso_session = corp\nsso_account_id = 123456789012\n\
             sso_role_name = Admin\nregion = us-west-2\n# aws_secret_access_key = in a comment\n\
             [sso-session corp]\nsso_start_url = https://example.awsapps.com/start\n\
             sso_registration_scopes = sso:account:access\n",
        );
        let root = aws_config_read_root(home.path(), /*aws_config_file*/ None);
        assert_eq!(root.blocked, None);
        assert!(
            root.granted
                .iter()
                .any(|path| path.as_path().ends_with(".aws/config")),
            "{root:?}"
        );
    }

    #[test]
    fn a_file_with_a_key_in_it_is_held_back() {
        for (line, rule) in [
            ("aws_secret_access_key = abc", "aws_secret_access_key"),
            ("  AWS_SESSION_TOKEN=abc", "aws_session_token"),
            ("proxy_password = abc", "a key with `password` in its name"),
            (
                "sso_access_token = AAAAB3NzaC1",
                "a key named like a credential, not a profile setting",
            ),
            (
                "credential_process = /usr/bin/creds --token=abc123",
                "a `credential_process` with a credential in its arguments",
            ),
            (
                "credential_process = /usr/bin/creds --token abc123",
                "a `credential_process` with a credential in its arguments",
            ),
            (
                "credential_process = /usr/bin/creds -- AKIAIOSFODNN7EXAMPLE1234",
                "a `credential_process` with a credential in its arguments",
            ),
            (
                "sso_start_url = https://henrik:hunter2@example.awsapps.com/start",
                "a URL with a password or token in it",
            ),
        ] {
            let home = home_with_config(&format!("[default]\nregion = us-west-2\n{line}\n"));
            let root = aws_config_read_root(home.path(), /*aws_config_file*/ None);
            assert_eq!(root.granted, Vec::new(), "{line}");
            assert_eq!(
                root.blocked,
                Some((home.path().join(".aws/config"), rule)),
                "{line}"
            );
        }
    }

    #[test]
    fn a_profile_file_that_only_points_at_credentials_is_readable() {
        // Where a credential is, and what runs to fetch one, are not credentials.
        let home = home_with_config(
            "[profile dev]\nrole_arn = arn:aws:iam::123456789012:role/admin\n\
             source_profile = corp\nweb_identity_token_file = /var/run/secrets/token\n\
             credential_process = aws-vault exec dev --template json\n\
             sso_start_url = https://devops.awsapps.com/start\n\
             sso_registration_scopes = sso:account:access\n\
             [profile ec2]\nrole_arn = arn:aws:iam::123456789012:role/ec2\n\
             credential_source = Ec2InstanceMetadata\n",
        );
        let root = aws_config_read_root(home.path(), /*aws_config_file*/ None);
        assert_eq!(root.blocked, None, "{root:?}");
        assert!(!root.granted.is_empty());
    }

    #[test]
    fn only_a_regular_file_inside_the_home_counts() {
        let home = tempfile::tempdir().expect("home");
        assert_eq!(
            aws_config_read_root(home.path(), /*aws_config_file*/ None),
            AwsConfigReadRoot::default()
        );
        let elsewhere = tempfile::tempdir().expect("elsewhere");
        let outside = elsewhere.path().join("config");
        std::fs::write(&outside, "[default]\nregion = us-west-2\n").expect("config");
        assert_eq!(
            aws_config_read_root(home.path(), Some(outside)),
            AwsConfigReadRoot::default()
        );
        let named = home.path().join("my-aws-config");
        std::fs::write(&named, "[default]\nregion = us-west-2\n").expect("config");
        assert_eq!(
            aws_config_read_root(home.path(), Some(named.clone())).granted.len() >= 1,
            true
        );
    }
}
