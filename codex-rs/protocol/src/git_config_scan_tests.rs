use super::*;
use pretty_assertions::assert_eq;

const CLEAN: &str = r#"
# identity
[user]
	name = Some One
	email = someone@example.com
[core]
	editor = "code --wait" ; the editor
	autocrlf = input
[credential]
	helper = osxkeychain
[credential "https://dev.azure.com"]
	useHttpPath = true
[remote "origin"]
	url = https://github.com/example/repo.git
	pushurl = ssh://git@github.com/example/repo.git
[alias]
	lg = log --graph \
		--oneline
[url "git@github.com:"]
	insteadOf = https://github.com/
"#;

/// A home directory in a temporary folder, canonical so that paths compare equal.
fn home() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().canonicalize().expect("canonical").join("home");
    std::fs::create_dir_all(&home).expect("home");
    (dir, home)
}

fn locations(home: &Path) -> GitConfigLocations {
    GitConfigLocations {
        home: home.to_path_buf(),
        git_config_global: None,
        xdg_config_home: None,
    }
}

fn granted(roots: &GitConfigReadRoots) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = roots
        .granted
        .iter()
        .map(|path| path.as_path().to_path_buf())
        .collect();
    paths.sort();
    paths
}

#[test]
fn parser_reads_sections_keys_and_quoted_values() {
    let items = parse(CLEAN);
    let find = |section: &str, key: &str| {
        items
            .iter()
            .find(|item| item.section == section && item.key == key)
            .map(|item| item.value.as_str())
    };

    assert_eq!(find("user", "name"), Some("Some One"));
    assert_eq!(find("core", "editor"), Some("code --wait"));
    assert_eq!(find("credential", "helper"), Some("osxkeychain"));
    assert_eq!(find("credential", "usehttppath"), Some("true"));
    assert_eq!(find("alias", "lg"), Some("log --graph \t\t--oneline"));
    assert_eq!(find("url", "insteadof"), Some("https://github.com/"));
}

#[test]
fn parser_reads_a_key_on_the_header_line_and_bare_keys() {
    let items = parse("[Core] ExcludesFile = ~/.ignore # mine\n[commit]\n\tgpgsign\n");

    assert_eq!(
        items,
        vec![
            Item {
                section: "core".to_string(),
                key: "excludesfile".to_string(),
                value: "~/.ignore".to_string(),
            },
            Item {
                section: "commit".to_string(),
                key: "gpgsign".to_string(),
                value: String::new(),
            },
        ]
    );
}

#[test]
fn clean_config_has_no_secret() {
    assert_eq!(secret_rule(CLEAN), None);
}

#[test]
fn extraheader_is_a_secret() {
    let rule = secret_rule("[http \"https://dev.azure.com/\"]\n\textraHeader = AUTHORIZATION: x\n");

    assert_eq!(
        rule,
        Some("an `extraheader` key, which usually carries an authorization header")
    );
    assert!(secret_rule("[http]\n\textraheader = x\n").is_some());
}

#[test]
fn url_with_password_or_token_is_a_secret() {
    let rule = Some("a URL with a password or token in it");

    assert_eq!(
        secret_rule("[remote \"o\"]\n\turl = https://me:hunter2@example.com/r.git\n"),
        rule
    );
    // In a section header, and commented out.
    assert_eq!(
        secret_rule("[url \"https://me:hunter2@example.com/\"]\n\tinsteadOf = x:\n"),
        rule
    );
    assert_eq!(
        secret_rule("# url = https://me:hunter2@example.com/r.git\n"),
        rule
    );
    // A token on its own, 20 characters or more.
    assert_eq!(
        secret_rule("[remote \"o\"]\n\turl = https://ghp_0123456789abcdefghij@github.com/r\n"),
        rule
    );
}

#[test]
fn url_with_a_plain_user_name_is_not_a_secret() {
    assert_eq!(
        secret_rule("[remote \"o\"]\n\turl = ssh://git@github.com/r.git\n"),
        None
    );
    assert_eq!(
        secret_rule("[remote \"o\"]\n\turl = https://someone@dev.azure.com/org/_git/r\n"),
        None
    );
    assert_eq!(
        secret_rule("[remote \"o\"]\n\turl = git@github.com:example/repo.git\n"),
        None
    );
    // An empty password is none.
    assert_eq!(
        secret_rule("[remote \"o\"]\n\turl = https://me:@example.com/r\n"),
        None
    );
}

#[test]
fn credential_helper_store_is_a_secret() {
    let rule = Some("`credential.helper = store`, which keeps passwords in a plain file");

    assert_eq!(secret_rule("[credential]\n\thelper = store\n"), rule);
    assert_eq!(
        secret_rule("[credential \"https://example.com\"]\n\thelper = store --file ~/.creds\n"),
        rule
    );
    assert_eq!(secret_rule("[credential]\n\thelper = \"store\"\n"), rule);
    // Another helper, and `store` outside `[credential]`.
    assert_eq!(secret_rule("[credential]\n\thelper = osxkeychain\n"), None);
    assert_eq!(secret_rule("[other]\n\thelper = store\n"), None);
}

#[test]
fn keys_named_like_a_secret_are_secrets() {
    let rule = Some("a key named like a password, token or secret");

    assert_eq!(secret_rule("[github]\n\ttoken = abc\n"), rule);
    assert_eq!(secret_rule("[sendemail]\n\tsmtpPassword = abc\n"), rule);
    assert_eq!(secret_rule("[my]\n\tclientSecret = abc\n"), rule);
    assert_eq!(secret_rule("[my]\n\tOAUTH_TOKEN\n"), rule);
    // The word in a value or a comment is not a key.
    assert_eq!(secret_rule("[alias]\n\tx = !echo token # password\n"), None);
}

#[test]
fn clean_config_is_granted() {
    let (_dir, home) = home();
    std::fs::write(home.join(".gitconfig"), CLEAN).expect("config");

    let roots = git_config_read_roots(&locations(&home));

    assert_eq!(granted(&roots), vec![home.join(".gitconfig")]);
    assert_eq!(roots.blocked, Vec::new());
}

#[test]
fn config_with_a_secret_is_blocked_and_named_with_its_rule() {
    let (_dir, home) = home();
    std::fs::write(
        home.join(".gitconfig"),
        "[core]\n\texcludesFile = ~/.ignore\n[http]\n\textraheader = AUTHORIZATION: basic abc\n",
    )
    .expect("config");
    std::fs::write(home.join(".ignore"), "target\n").expect("ignore");

    let roots = git_config_read_roots(&locations(&home));

    // Nothing a blocked file points to is followed.
    assert_eq!(granted(&roots), Vec::<PathBuf>::new());
    assert_eq!(
        roots.blocked,
        vec![BlockedGitConfig {
            path: home.join(".gitconfig"),
            rule: "an `extraheader` key, which usually carries an authorization header",
        }]
    );
}

#[test]
fn excludes_attributes_and_includes_are_followed() {
    let (_dir, home) = home();
    std::fs::create_dir_all(home.join("dotfiles")).expect("dotfiles");
    std::fs::write(
        home.join(".gitconfig"),
        "[core]\n\texcludesFile = ~/.gitignore_global\n\tattributesFile = ~/dotfiles/attributes\n\
         [include]\n\tpath = dotfiles/work.gitconfig\n\
         [includeIf \"gitdir:~/work/\"]\n\tpath = ~/dotfiles/conditional.gitconfig\n",
    )
    .expect("config");
    std::fs::write(home.join(".gitignore_global"), ".DS_Store\n").expect("ignore");
    std::fs::write(home.join("dotfiles/attributes"), "*.rs diff=rust\n").expect("attributes");
    std::fs::write(
        home.join("dotfiles/work.gitconfig"),
        "[user]\n\temail = work@example.com\n[include]\n\tpath = nested.gitconfig\n",
    )
    .expect("included");
    std::fs::write(home.join("dotfiles/nested.gitconfig"), "[a]\n\tb = c\n").expect("nested");
    std::fs::write(home.join("dotfiles/conditional.gitconfig"), "[a]\n\tb = c\n")
        .expect("conditional");

    let roots = git_config_read_roots(&locations(&home));

    // Not the conditional include, and not what the included file includes.
    assert_eq!(
        granted(&roots),
        vec![
            home.join(".gitconfig"),
            home.join(".gitignore_global"),
            home.join("dotfiles/attributes"),
            home.join("dotfiles/work.gitconfig"),
        ]
    );
    assert_eq!(roots.blocked, Vec::new());
}

#[test]
fn included_config_with_a_secret_is_blocked_on_its_own() {
    let (_dir, home) = home();
    std::fs::write(
        home.join(".gitconfig"),
        "[include]\n\tpath = ~/.gitconfig.local\n",
    )
    .expect("config");
    std::fs::write(home.join(".gitconfig.local"), "[github]\n\ttoken = abc\n").expect("local");

    let roots = git_config_read_roots(&locations(&home));

    assert_eq!(granted(&roots), vec![home.join(".gitconfig")]);
    assert_eq!(
        roots.blocked,
        vec![BlockedGitConfig {
            path: home.join(".gitconfig.local"),
            rule: "a key named like a password, token or secret",
        }]
    );
}

#[test]
fn xdg_config_and_its_ignore_and_attributes_are_granted() {
    let (_dir, home) = home();
    std::fs::create_dir_all(home.join(".config/git")).expect("xdg");
    std::fs::write(home.join(".config/git/config"), CLEAN).expect("config");
    std::fs::write(home.join(".config/git/ignore"), "target\n").expect("ignore");
    std::fs::write(home.join(".config/git/attributes"), "").expect("attributes");

    let roots = git_config_read_roots(&locations(&home));

    assert_eq!(
        granted(&roots),
        vec![
            home.join(".config/git/attributes"),
            home.join(".config/git/config"),
            home.join(".config/git/ignore"),
        ]
    );
}

#[test]
fn git_config_global_replaces_the_file_in_home() {
    let (_dir, home) = home();
    std::fs::write(home.join(".gitconfig"), CLEAN).expect("config");
    std::fs::write(home.join("other.gitconfig"), CLEAN).expect("other");
    let locations = GitConfigLocations {
        git_config_global: Some(home.join("other.gitconfig")),
        ..locations(&home)
    };

    let roots = git_config_read_roots(&locations);

    assert_eq!(granted(&roots), vec![home.join("other.gitconfig")]);
}

#[test]
fn paths_outside_home_are_ignored() {
    let (dir, home) = home();
    let outside = dir.path().canonicalize().expect("canonical").join("outside");
    std::fs::create_dir_all(&outside).expect("outside");
    std::fs::write(outside.join("gitconfig"), CLEAN).expect("config");
    std::fs::write(outside.join("ignore"), "target\n").expect("ignore");

    // Named directly.
    let direct = GitConfigLocations {
        git_config_global: Some(outside.join("gitconfig")),
        ..locations(&home)
    };
    assert_eq!(
        git_config_read_roots(&direct),
        GitConfigReadRoots::default()
    );

    // Named by a clean configuration in home, and reached through a link in home.
    std::fs::write(
        home.join(".gitconfig"),
        format!(
            "[core]\n\texcludesFile = {}\n\tattributesFile = ~/linked\n[include]\n\tpath = {}\n",
            outside.join("ignore").display(),
            outside.join("gitconfig").display()
        ),
    )
    .expect("config");
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.join("ignore"), home.join("linked")).expect("link");

    let roots = git_config_read_roots(&locations(&home));

    assert_eq!(granted(&roots), vec![home.join(".gitconfig")]);
    assert_eq!(roots.blocked, Vec::new());
}

#[test]
fn missing_files_and_folders_are_not_granted() {
    let (_dir, home) = home();
    std::fs::create_dir_all(home.join(".gitconfig")).expect("a folder, not a file");

    assert_eq!(
        git_config_read_roots(&locations(&home)),
        GitConfigReadRoots::default()
    );
}

// boa-codex: the strict reader the git remote broker decides from.

fn entry(section: &str, subsection: Option<&str>, key: &str, value: Option<&str>) -> ConfigEntry {
    ConfigEntry {
        section: section.to_string(),
        subsection: subsection.map(str::to_string),
        key: key.to_string(),
        value: value.map(str::to_string),
    }
}

#[test]
fn strict_reader_reads_sections_keys_and_values() {
    let entries = parse_strict(
        "\u{feff}# comment\r\n[Core]\r\n\tbare = false ; trailing\n\tSshCommand = \"ssh -i  key\" -v\n\tflag\n[remote \"Origin\"] url = https://example.com/a\\\n/b.git\n[branch.Main]\n\tremote=origin\n[http \"https://a\\\\b\\\"c\"]\n\tx = a\\tb\\\\\n",
    )
    .expect("parses");

    assert_eq!(
        entries,
        vec![
            entry("core", None, "bare", Some("false")),
            entry("core", None, "sshcommand", Some("ssh -i  key -v")),
            entry("core", None, "flag", None),
            entry("remote", Some("Origin"), "url", Some("https://example.com/a/b.git")),
            entry("branch", Some("main"), "remote", Some("origin")),
            entry("http", Some("https://a\\b\"c"), "x", Some("a\tb\\")),
        ]
    );
}

#[test]
fn strict_reader_sees_what_git_sees_after_a_backslash() {
    // A comment does not continue on the next line, whatever it ends in.
    assert_eq!(
        parse_strict("[core]\n# harmless \\\nsshCommand = evil\n").expect("parses"),
        vec![entry("core", None, "sshcommand", Some("evil"))]
    );
    // An escaped backslash at the end of a value does not continue it either.
    assert_eq!(
        parse_strict("[core]\neditor = a\\\\\nsshCommand = evil\n").expect("parses"),
        vec![
            entry("core", None, "editor", Some("a\\")),
            entry("core", None, "sshcommand", Some("evil")),
        ]
    );
    // A real continuation is part of the value, also inside a trailing comment.
    assert_eq!(
        parse_strict("[core]\neditor = a \\\n  b # c \\\nsshCommand = evil\n").expect("parses"),
        vec![
            entry("core", None, "editor", Some("a   b")),
            entry("core", None, "sshcommand", Some("evil")),
        ]
    );
}

#[test]
fn strict_reader_gives_up_on_what_git_rejects() {
    for bad in [
        "key = before any section\n",
        "[core\nbare = true\n",
        "[core \"unterminated]\n",
        "[core \"a\"] [x\n",
        "[co re]\n",
        "[core]\n\tkey value\n",
        "[core]\n\tkey = \"open\n",
        "[core]\n\tkey = bad\\escape\n",
        "[core]\n\t=value\n",
        "[a.b \"c\"]\n",
        "[]\n",
        "[core]\n\tkey = a\0b\n",
    ] {
        assert!(parse_strict(bad).is_err(), "should be rejected: {bad:?}");
    }
}

#[test]
fn booleans_are_read_as_git_reads_them() {
    let value = |value: Option<&str>| entry("core", None, "bare", value).as_bool();
    assert_eq!(value(None), Some(true));
    assert_eq!(value(Some("Yes")), Some(true));
    assert_eq!(value(Some("1")), Some(true));
    assert_eq!(value(Some("off")), Some(false));
    assert_eq!(value(Some("0")), Some(false));
    assert_eq!(value(Some("")), Some(false));
    assert_eq!(value(Some("/usr/bin/hook")), None);
}
