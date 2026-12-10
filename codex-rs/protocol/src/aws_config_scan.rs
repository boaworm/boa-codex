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

/// Keys that put a credential into the configuration file.
const SECRET_KEYS: &[&str] = &["aws_secret_access_key", "aws_session_token"];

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
/// not one that has an `aws_secret_access_key`, an `aws_session_token` or a key with
/// `password` in its name.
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

/// The first key of `contents` that holds a credential, by name.
fn secret_key(contents: &str) -> Option<&'static str> {
    contents.lines().find_map(|line| {
        let line = line.trim_start();
        if line.starts_with('#') || line.starts_with(';') || line.starts_with('[') {
            return None;
        }
        let key = line.split_once('=')?.0.trim().to_ascii_lowercase();
        SECRET_KEYS
            .iter()
            .copied()
            .find(|secret| key == *secret)
            .or_else(|| key.contains("password").then_some("a key with `password` in its name"))
    })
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
