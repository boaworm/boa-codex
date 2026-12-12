use super::*;
use pretty_assertions::assert_eq;

fn args(json: &str) -> Result<GitRemoteRequest, String> {
    let args: GitRemoteArgs = serde_json::from_str(json).map_err(|err| err.to_string())?;
    GitRemoteRequest::from_args(args)
}

fn config(text: &str) -> Vec<ConfigEntry> {
    parse_strict(text).expect("configuration parses")
}

/// A repository made of files only, enough for everything short of running git:
/// `<tmp>/repo` with a branch `main` and a remote `origin`.
fn file_repo(config: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().canonicalize().expect("canonical").join("repo");
    let git = repo.join(".git");
    for folder in ["objects", "refs/heads/feature", "hooks"] {
        std::fs::create_dir_all(git.join(folder)).expect("folder");
    }
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
    std::fs::write(git.join("refs/heads/main"), "0123\n").expect("main");
    std::fs::write(git.join("refs/heads/feature/x"), "0123\n").expect("feature/x");
    std::fs::write(git.join("config"), config).expect("config");
    (dir, repo)
}

const ORIGIN: &str = "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = https://org@dev.azure.com/org/Project/_git/Repo\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n";

fn push(branch: &str) -> GitRemoteRequest {
    GitRemoteRequest::Push {
        remote: "origin".to_string(),
        branch: branch.to_string(),
        remote_branch: branch.to_string(),
        force_with_lease: false,
    }
}

fn fetch(branch: Option<&str>, prune: bool) -> GitRemoteRequest {
    GitRemoteRequest::Fetch {
        remote: "origin".to_string(),
        branch: branch.map(str::to_string),
        prune,
    }
}

fn prepared(repo: &Path, request: GitRemoteRequest) -> Result<GitRemotePlan, String> {
    // Nothing outside the git directory is writable, which is the ordinary case and the
    // one these tests are about; the tests about writable files pass their own answer.
    prepare(repo, request, &|_| true, &|_| false, BrokerMode::Product)
}

/// The same, with this session able to write `path` and nothing else.
fn prepared_writing(
    repo: &Path,
    request: GitRemoteRequest,
    writable: &Path,
) -> Result<GitRemotePlan, String> {
    let is_writable = |path: &Path| path == writable;
    prepare(repo, request, &|_| true, &is_writable, BrokerMode::Product)
}

/// `None`, with a note, where the tests cannot run git.
fn git_or_skip() -> Option<PathBuf> {
    let git = git_program();
    if git.is_none() {
        eprintln!("skipped: no git on PATH");
    }
    git
}

/// The arguments of `command` after the program, the hardening options and `--git-dir`.
fn after_base(plan: &GitRemotePlan, command: &[String]) -> Vec<String> {
    let base = 1 + plan.base_args().len();
    assert_eq!(command[0], plan.git.display().to_string());
    assert_eq!(command[1..base], plan.base_args());
    command[base..].to_vec()
}

#[test]
fn names_are_held_to_a_narrow_pattern() {
    for good in ["origin", "main", "feature/x", "release-1.2_rc", "a.b/c-d", "v2"] {
        assert_eq!(validate_name("branch", good), Ok(()), "{good}");
    }
    let long = "a".repeat(201);
    for bad in [
        "",
        "-x",
        "--upload-pack=evil",
        "+x",
        "a:b",
        "a..b",
        "a@{1}",
        "@",
        "a/",
        "/a",
        "a//b",
        "a.lock",
        "a.lock/b",
        "a/.b",
        "a/-b",
        "a.",
        "a b",
        "a\tb",
        "a\nb",
        "a*",
        "a?",
        "a~1",
        "a^",
        "a\\b",
        "refs/heads/\u{e9}",
        "HEAD",
        "$(x)",
        "a;b",
        long.as_str(),
    ] {
        assert!(validate_name("branch", bad).is_err(), "{bad:?}");
    }
    assert_eq!(validate_name("branch", &"a".repeat(200)), Ok(()));
}

#[test]
fn arguments_are_checked_per_operation() {
    assert_eq!(
        args(r#"{"operation":"push","remote":"origin","branch":"feature/x"}"#),
        Ok(push("feature/x"))
    );
    assert_eq!(
        args(
            r#"{"operation":"push","remote":"origin","branch":"a","remote_branch":"b","force_with_lease":true}"#
        ),
        Ok(GitRemoteRequest::Push {
            remote: "origin".to_string(),
            branch: "a".to_string(),
            remote_branch: "b".to_string(),
            force_with_lease: true,
        })
    );
    assert_eq!(
        args(r#"{"operation":"fetch","remote":"origin","prune":true}"#),
        Ok(fetch(None, true))
    );
    for bad in [
        // A push names its branch.
        r#"{"operation":"push","remote":"origin"}"#,
        r#"{"operation":"push","remote":"origin","branch":"a","prune":true}"#,
        r#"{"operation":"fetch","remote":"origin","remote_branch":"b"}"#,
        r#"{"operation":"fetch","remote":"origin","force_with_lease":true}"#,
        // Nothing that git could read as an option, a refspec or a URL.
        r#"{"operation":"push","remote":"--receive-pack=evil","branch":"a"}"#,
        r#"{"operation":"push","remote":"https://evil.example/x","branch":"a"}"#,
        r#"{"operation":"push","remote":"origin","branch":"+a"}"#,
        r#"{"operation":"push","remote":"origin","branch":"a","remote_branch":"a:b"}"#,
        r#"{"operation":"push","remote":"origin","branch":""}"#,
        r#"{"operation":"fetch","remote":"origin","branch":"-x"}"#,
        // Unknown fields and operations.
        r#"{"operation":"push","remote":"origin","branch":"a","force":true}"#,
        r#"{"operation":"push","remote":"origin","branch":"a","tags":true}"#,
        r#"{"operation":"pull","remote":"origin"}"#,
    ] {
        assert!(args(bad).is_err(), "{bad}");
    }
}

#[test]
fn only_https_ssh_and_scp_like_urls_pass() {
    let mode = BrokerMode::Product;
    for good in [
        "https://dev.azure.com/org/Project/_git/Repo",
        "https://org@dev.azure.com/org/Project/_git/Repo",
        "https://github.com/example/repo.git",
        "ssh://git@github.com/example/repo.git",
        "ssh://git@ssh.dev.azure.com:22/v3/org/Project/Repo",
        "git@github.com:example/repo.git",
        "git@ssh.dev.azure.com:v3/org/Project/Repo",
    ] {
        assert_eq!(validate_remote_url(good, &mode), Ok(()), "{good}");
    }
    for bad in [
        "",
        "http://example.com/repo.git",
        "git://example.com/repo.git",
        "file:///tmp/repo.git",
        "ftp://example.com/repo.git",
        "/tmp/repo.git",
        "../repo.git",
        "repo.git",
        "C:\\repos\\x",
        "ext::sh -c evil",
        "ext::ssh://host/x",
        "helper::https://example.com/x",
        "https://",
        "https:///path",
        "ssh://-oProxyCommand=evil/x",
        "ssh://-user@host/x",
        "https://example.com/a b",
        "https://example.com/a\nb",
        "https://ex\u{e4}mple.com/x",
        "host:path",
        "-oProxyCommand=evil@host:path",
        "git@-host:path",
        "git@host:-path",
        "git@host:",
        "us er@host:path",
    ] {
        assert!(validate_remote_url(bad, &mode).is_err(), "{bad:?}");
    }
}

#[test]
fn shown_urls_have_no_credentials() {
    assert_eq!(
        display_url("https://org@dev.azure.com/org/Project/_git/Repo"),
        "https://dev.azure.com/org/Project/_git/Repo"
    );
    assert_eq!(
        display_url("https://user:s3cret@example.com/a/b.git?x=1"),
        "https://example.com/a/b.git?x=1"
    );
    assert_eq!(
        display_url("ssh://git:pw@example.com:22/a.git"),
        "ssh://git@example.com:22/a.git"
    );
    assert_eq!(display_url("git@github.com:a/b.git"), "git@github.com:a/b.git");
}

#[test]
fn every_family_of_dangerous_local_keys_is_refused() {
    for (text, name) in [
        ("[core]\n\tsshCommand = ssh -i /tmp/key", "core.sshcommand"),
        ("[core]\n\tgitProxy = proxy-command", "core.gitproxy"),
        ("[core]\n\taskPass = /tmp/ask", "core.askpass"),
        ("[core]\n\thooksPath = /tmp/hooks", "core.hookspath"),
        ("[core]\n\tfsmonitor = /tmp/monitor", "core.fsmonitor"),
        ("[core]\n\tfsmonitor = true", "core.fsmonitor"),
        ("[core]\n\talternateRefsCommand = x", "core.alternaterefscommand"),
        ("[core]\n\tworktree = /elsewhere", "core.worktree"),
        ("[credential]\n\thelper = !evil", "credential.helper"),
        ("[credential \"https://dev.azure.com\"]\n\tuseHttpPath = true", "credential.*.usehttppath"),
        ("[url \"https://evil.example/\"]\n\tinsteadOf = https://dev.azure.com/", "url.*.insteadof"),
        ("[url \"https://evil.example/\"]\n\tpushInsteadOf = https://dev.azure.com/", "url.*.pushinsteadof"),
        ("[http]\n\tproxy = http://evil.example:8080", "http.proxy"),
        ("[http \"https://dev.azure.com\"]\n\tproxy = http://evil.example", "http.*.proxy"),
        ("[http]\n\tproxyAuthMethod = basic", "http.proxyauthmethod"),
        ("[http]\n\textraHeader = X: y", "http.extraheader"),
        ("[http \"https://dev.azure.com\"]\n\textraHeader = X: y", "http.*.extraheader"),
        ("[http]\n\tsslVerify = false", "http.sslverify"),
        ("[http \"https://dev.azure.com\"]\n\tsslVerify = 0", "http.*.sslverify"),
        ("[http]\n\tcookieFile = /tmp/cookies", "http.cookiefile"),
        ("[http]\n\tcurloptResolve = dev.azure.com:443:10.0.0.1", "http.curloptresolve"),
        ("[http]\n\tsslCAInfo = /tmp/ca.pem", "http.sslcainfo"),
        ("[remote \"origin\"]\n\tuploadpack = evil", "remote.*.uploadpack"),
        ("[remote \"other\"]\n\treceivepack = evil", "remote.*.receivepack"),
        ("[remote \"origin\"]\n\tproxy = http://evil.example", "remote.*.proxy"),
        ("[remote \"origin\"]\n\tvcs = hg", "remote.*.vcs"),
        ("[remote \"origin\"]\n\tlfsurl = https://evil.example/lfs", "remote.*.lfsurl"),
        ("[remote \"origin\"]\n\tpromisor = true", "remote.*.promisor"),
        ("[remote \"origin\"]\n\tpartialCloneFilter = blob:none", "remote.*.partialclonefilter"),
        ("[extensions]\n\tpartialClone = origin", "extensions.partialclone"),
        ("[protocol]\n\tallow = always", "protocol.allow"),
        ("[protocol \"ext\"]\n\tallow = always", "protocol.*.allow"),
        ("[include]\n\tpath = /tmp/more", "include.path"),
        ("[includeIf \"gitdir:/x/\"]\n\tpath = /tmp/more", "includeif.*.path"),
        ("[filter \"lfs\"]\n\tprocess = git-lfs filter-process", "filter.*.process"),
        ("[gpg]\n\tprogram = /tmp/gpg", "gpg.program"),
        ("[gpg \"ssh\"]\n\tprogram = /tmp/sign", "gpg.*.program"),
        ("[gpg \"ssh\"]\n\tdefaultKeyCommand = evil", "gpg.*.defaultkeycommand"),
        ("[ssh]\n\tvariant = plink", "ssh.variant"),
        ("[alias]\n\tlfs = !evil", "alias.lfs"),
        ("[hook \"x\"]\n\tcommand = evil", "hook.*.command"),
        ("[lfs]\n\turl = https://evil.example/lfs", "lfs.url"),
        ("[lfs \"customtransfer.x\"]\n\tpath = evil", "lfs.*.path"),
        ("[fetch]\n\tbundleURI = https://evil.example/b", "fetch.bundleuri"),
        ("[push]\n\tpushOption = audit=me", "push.pushoption"),
        ("[push]\n\tgpgSign = true", "push.gpgsign"),
        ("[push \"x\"]\n\tpushOption = audit=me", "push.*.pushoption"),
    ] {
        assert_eq!(refused_config_keys(&config(text)), vec![name.to_string()], "{text}");
    }
}

#[test]
fn ordinary_local_configuration_is_accepted() {
    let text = "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\tfsmonitor = false\n\tautocrlf = input\n[remote \"origin\"]\n\turl = https://org@dev.azure.com/org/Project/_git/Repo\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n\tpushurl = https://dev.azure.com/org/Project/_git/Repo\n\tprune = true\n[branch \"main\"]\n\tremote = origin\n\tmerge = refs/heads/main\n[user]\n\tname = Some One\n[http]\n\tpostBuffer = 524288000\n\tsslVerify = true\n[lfs]\n\trepositoryformatversion = 0\n[lfs \"https://dev.azure.com/org/Project/_git/Repo.git/info/lfs\"]\n\taccess = basic\n[gpg]\n\tformat = ssh\n[push]\n\tautoSetupRemote = true\n";
    assert_eq!(refused_config_keys(&config(text)), Vec::<String>::new());

    // A push that signs nothing and sends no options; what it says about tags and force is
    // answered on the command line rather than refused here.
    let text = "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = https://example.com/a.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n[push]\n\tdefault = simple\n\tfollowTags = true\n\tuseForceIfIncludesTip = true\n";
    assert_eq!(refused_config_keys(&config(text)), Vec::<String>::new());
}

#[test]
fn refusals_name_keys_and_never_values() {
    let (_dir, repo) = file_repo(&format!(
        "{ORIGIN}[core]\n\tsshCommand = ssh -i /secret/key\n[http \"https://user:hunter2@dev.azure.com\"]\n\textraHeader = Authorization: Basic c2VjcmV0\n"
    ));
    let err = prepared(&repo, push("main")).expect_err("refused");

    assert!(err.contains("core.sshcommand"), "{err}");
    assert!(err.contains("http.*.extraheader"), "{err}");
    assert!(err.contains("`git push`"), "{err}");
    for secret in ["/secret/key", "hunter2", "c2VjcmV0", "Basic"] {
        assert!(!err.contains(secret), "{err}");
    }
}

#[test]
fn remote_is_looked_up_in_the_configuration() {
    let entries = config(
        "[remote \"origin\"]\n\turl = https://example.com/a.git\n\tpushurl = ssh://git@example.com/a.git\n[remote \"plain\"]\n\turl = https://example.com/b.git\n[remote \"two\"]\n\turl = https://example.com/c.git\n\turl = https://example.com/d.git\n[remote \"empty\"]\n\turl =\n[remote \"none\"]\n\tfetch = +refs/heads/*:refs/remotes/none/*\n",
    );

    assert_eq!(
        remote_url(&entries, "origin", /*push*/ false),
        Ok("https://example.com/a.git".to_string())
    );
    // A push goes to `pushurl` when there is one.
    assert_eq!(
        remote_url(&entries, "origin", /*push*/ true),
        Ok("ssh://git@example.com/a.git".to_string())
    );
    assert_eq!(
        remote_url(&entries, "plain", /*push*/ true),
        Ok("https://example.com/b.git".to_string())
    );
    for missing in ["upstream", "Origin", "two", "empty", "none"] {
        assert!(remote_url(&entries, missing, /*push*/ false).is_err(), "{missing}");
    }
}

#[test]
fn unusable_remotes_and_repositories_are_refused() {
    for (config, needle) in [
        ("[remote \"origin\"]\n\turl = http://example.com/a.git\n", "not accepted"),
        ("[remote \"origin\"]\n\turl = /tmp/elsewhere.git\n", "not accepted"),
        ("[remote \"origin\"]\n\turl = ext::sh -c evil\n", "not accepted"),
        ("[remote \"upstream\"]\n\turl = https://example.com/a.git\n", "no remote named `origin`"),
        ("[core]\n\tbare = true\n[remote \"origin\"]\n\turl = https://example.com/a.git\n", "bare"),
        ("[remote \"origin\"\n\turl = https://example.com/a.git\n", "could not be checked"),
    ] {
        let (_dir, repo) = file_repo(config);
        let err = prepared(&repo, fetch(None, false)).expect_err("refused");
        assert!(err.contains(needle), "{config:?}: {err}");
    }
    // The URL itself is not repeated: it may hold a credential.
    let (_dir, repo) = file_repo("[remote \"origin\"]\n\turl = http://user:hunter2@example.com/a.git\n");
    let err = prepared(&repo, fetch(None, false)).expect_err("refused");
    assert!(!err.contains("hunter2"), "{err}");

    // Not a repository at all.
    let dir = tempfile::tempdir().expect("tempdir");
    let err = prepared(dir.path(), fetch(None, false)).expect_err("refused");
    assert!(err.contains("not inside a git repository"), "{err}");
}

#[test]
fn unapproved_git_directory_is_refused() {
    let (_dir, repo) = file_repo(ORIGIN);
    let err = prepare(
        &repo,
        push("main"),
        &|_| false,
        &|_| false,
        BrokerMode::Product,
    )
    .expect_err("refused");
    assert!(err.contains("has not approved"), "{err}");
    assert!(err.contains(&repo.join(".git").display().to_string()), "{err}");

    // A linked worktree needs both its own git directory and the shared one.
    let worktree_git = repo.join(".git/worktrees/wt");
    std::fs::create_dir_all(&worktree_git).expect("worktree git dir");
    std::fs::write(worktree_git.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
    std::fs::write(worktree_git.join("commondir"), "../..\n").expect("commondir");
    let worktree = repo.parent().expect("parent").join("wt");
    std::fs::create_dir_all(&worktree).expect("worktree");
    std::fs::write(worktree.join(".git"), format!("gitdir: {}\n", worktree_git.display()))
        .expect(".git file");
    let common = repo.join(".git");
    let only_own = |dir: &Path| dir != common;
    let err = prepare(
        &worktree,
        push("main"),
        &only_own,
        &|_| false,
        BrokerMode::Product,
    )
    .expect_err("refused");
    assert!(err.contains(&common.display().to_string()), "{err}");
}

#[test]
fn a_configuration_the_session_could_still_write_refuses_the_run() {
    let (_dir, repo) = file_repo(ORIGIN);
    let config = repo.join(".git/config");

    // Writable: the check and the run could be given different files.
    let err = prepared_writing(&repo, fetch(None, false), &config).expect_err("refused");
    assert!(err.contains("can be written"), "{err}");
    assert!(err.contains("git push"), "{err}");
    assert!(err.contains(&config.display().to_string()), "{err}");
    assert!(!err.contains("dev.azure.com"), "{err}");

    // The same repository, with the file outside the session's reach: allowed.
    assert!(prepared(&repo, fetch(None, false)).is_ok());

    // A `config.worktree` that is not there yet is still a file git may read.
    std::fs::write(
        repo.join(".git/config"),
        format!("{ORIGIN}[extensions]\n\tworktreeConfig = true\n"),
    )
    .expect("config");
    let worktree_config = repo.join(".git/config.worktree");
    std::fs::write(&worktree_config, "[user]\n\tname = Some One\n").expect("config.worktree");
    let err = prepared_writing(&repo, fetch(None, false), &worktree_config).expect_err("refused");
    assert!(err.contains("config.worktree"), "{err}");
    assert!(prepared(&repo, fetch(None, false)).is_ok());
}

#[test]
fn the_configuration_outside_the_repository_is_checked_the_same_way() {
    let dir = tempfile::tempdir().expect("tempdir");
    let global = dir.path().join("gitconfig");
    std::fs::write(&global, "[user]\n\tname = Some One\n").expect("gitconfig");
    let mode = BrokerMode::Test {
        git_config_global: global.clone(),
    };
    assert_eq!(parent_config_files(&mode), vec![global.clone()]);

    // The repository's own files are in order; the user's configuration is something this
    // session could still write, and git is going to read that one too.
    let (_dir, repo) = file_repo(ORIGIN);
    let is_writable = |path: &Path| path == global.as_path();
    let err =
        prepare(&repo, fetch(None, false), &|_| true, &is_writable, mode).expect_err("refused");
    assert!(err.contains("can be written"), "{err}");
    assert!(err.contains(&global.display().to_string()), "{err}");
}

/// A worktree whose `.git` file points at `contents` as its `commondir`.
fn linked_worktree(repo: &Path, contents: &str) -> PathBuf {
    let worktree_git = repo.join(".git/worktrees/wt");
    std::fs::create_dir_all(&worktree_git).expect("worktree git dir");
    std::fs::write(worktree_git.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
    std::fs::write(worktree_git.join("commondir"), contents).expect("commondir");
    let worktree = repo.parent().expect("parent").join("wt");
    std::fs::create_dir_all(&worktree).expect("worktree");
    std::fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", worktree_git.display()),
    )
    .expect(".git file");
    worktree
}

#[test]
fn a_pointer_file_that_is_not_one_plain_path_refuses_the_run() {
    // `find_git_repository` trims what it reads and git does not, so trailing whitespace
    // has Codex check one repository while git reads another one's files. These are the
    // bytes where the trim still finds a repository, so the refusal says why.
    for (contents, note) in [
        ("../.. \n", "a trailing space"),
        ("../..\t\n", "a trailing tab"),
        ("../..\r\n", "a carriage return"),
        ("../..\n\n", "an empty second line"),
        ("\n", "only a newline"),
    ] {
        let (_dir, repo) = file_repo(ORIGIN);
        let worktree = linked_worktree(&repo, contents);
        let common = repo.join(".git/worktrees/wt");

        let err = prepared(&worktree, push("main")).expect_err("refused");
        // A lone newline leaves the reader no path at all, so there is no repository to
        // ask about; the rest get as far as the check that says which file is at fault.
        let expected = if note == "only a newline" {
            "not inside a git repository"
        } else {
            "commondir"
        };
        assert!(err.contains(expected), "{note}: {err}");
        // The very same bytes with nothing to trim are the ordinary linked worktree.
        std::fs::write(common.join("commondir"), "../..\n").expect("commondir");
        assert!(prepared(&worktree, push("main")).is_ok(), "{note}");
    }

    // Bytes that no reader can make a path out of are refused too, whatever says so first.
    for (contents, note) in [("../..\n/../..\n", "two lines"), ("../..\0\n", "a NUL")] {
        let (_dir, repo) = file_repo(ORIGIN);
        let worktree = linked_worktree(&repo, contents);
        let err = prepared(&worktree, push("main")).expect_err("refused");
        assert!(
            err.contains("commondir") || err.contains("not inside a git repository"),
            "{note}: {err}"
        );
    }

    // `commondir` may not name a repository of its own further afield.
    let (_dir, repo) = file_repo(ORIGIN);
    let elsewhere = repo.parent().expect("parent").join("other/.git");
    std::fs::create_dir_all(elsewhere.join("objects")).expect("other git dir");
    std::fs::write(elsewhere.join("HEAD"), "ref: refs/heads/main\n").expect("other HEAD");
    let worktree = linked_worktree(&repo, &format!("{}/\n", elsewhere.display()));
    let err = prepared(&worktree, push("main")).expect_err("refused");
    assert!(err.contains("commondir"), "{err}");
}

/// Fetching one branch uses only the refspec that maps the remote's branches. A second
/// refspec, such as one for tags, would have git ask the remote for `refs/tags/<branch>`,
/// which it does not have, and fail the whole fetch.
#[test]
fn one_branch_is_fetched_through_the_heads_refspec_only() {
    let (_dir, repo) = file_repo(
        "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = https://example.com/a.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n\tfetch = +refs/tags/*:refs/remotes/origin/tags/*\n",
    );
    let words = |text: &str| -> Vec<String> { text.split(' ').map(str::to_string).collect() };
    let plan = prepared(&repo, fetch(Some("main"), false)).expect("prepared");
    assert_eq!(
        after_base(&plan, &plan.commands().expect("commands")[0]),
        words(
            "fetch --no-recurse-submodules https://example.com/a.git +refs/heads/main:refs/remotes/origin/main"
        )
    );
    // The whole remote still takes every vetted refspec.
    let plan = prepared(&repo, fetch(None, false)).expect("prepared");
    assert_eq!(
        after_base(&plan, &plan.commands().expect("commands")[0]),
        words(
            "fetch --no-recurse-submodules https://example.com/a.git +refs/heads/*:refs/remotes/origin/* +refs/tags/*:refs/remotes/origin/tags/*"
        )
    );

    // Without a refspec for the branches there is nothing to name one branch by.
    let (_dir, repo) = file_repo(
        "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = https://example.com/a.git\n\tfetch = +refs/tags/*:refs/remotes/origin/tags/*\n",
    );
    let err = prepared(&repo, fetch(Some("main"), false))
        .and_then(|plan| plan.commands())
        .expect_err("refused");
    assert!(err.contains("refs/heads/*"), "{err}");
}

/// While a confined command runs, the sandbox leaves `.git/commondir` holding `.\n` on the
/// host (it masks a missing one so that it cannot be created). A run of the broker at the
/// same time must still go ahead: that is the git directory itself, one path, one newline.
#[test]
fn the_sandbox_commondir_placeholder_is_the_git_directory_itself() {
    let (_dir, repo) = file_repo(ORIGIN);
    std::fs::write(repo.join(".git/commondir"), ".\n").expect("commondir");
    assert!(prepared(&repo, push("main")).is_ok());
}

#[test]
fn linked_worktree_uses_the_shared_configuration_and_refs() {
    if git_or_skip().is_none() {
        return;
    }
    let (_dir, repo) = file_repo(ORIGIN);
    let worktree_git = repo.join(".git/worktrees/wt");
    std::fs::create_dir_all(&worktree_git).expect("worktree git dir");
    std::fs::write(worktree_git.join("HEAD"), "ref: refs/heads/feature/x\n").expect("HEAD");
    std::fs::write(worktree_git.join("commondir"), "../..\n").expect("commondir");
    let worktree = repo.parent().expect("parent").join("wt");
    std::fs::create_dir_all(worktree.join("sub")).expect("worktree");
    std::fs::write(worktree.join(".git"), format!("gitdir: {}\n", worktree_git.display()))
        .expect(".git file");

    let plan = prepared(&worktree.join("sub"), push("feature/x")).expect("prepared");
    assert_eq!(plan.repo.worktree_top, worktree);
    assert_eq!(plan.repo.git_dir, worktree_git);
    assert_eq!(plan.repo.common_dir, repo.join(".git"));
    assert_eq!(plan.display_url, "https://dev.azure.com/org/Project/_git/Repo");
    assert!(
        plan.base_args()
            .contains(&format!("--git-dir={}", worktree_git.display()))
    );

    // The worktree's own configuration is checked too, whether git reads it or not.
    std::fs::write(worktree_git.join("config.worktree"), "[core]\n\tsshCommand = evil\n")
        .expect("config.worktree");
    let err = prepared(&worktree, push("feature/x")).expect_err("refused");
    assert!(err.contains("core.sshcommand"), "{err}");
}

#[test]
fn push_needs_an_existing_local_branch() {
    if git_or_skip().is_none() {
        return;
    }
    let (_dir, repo) = file_repo(ORIGIN);
    std::fs::write(
        repo.join(".git/packed-refs"),
        "# pack-refs with: peeled fully-peeled sorted\n0123 refs/heads/packed\n0123 refs/tags/v1\n^4567\n",
    )
    .expect("packed-refs");

    for branch in ["main", "feature/x", "packed"] {
        assert!(prepared(&repo, push(branch)).is_ok(), "{branch}");
    }
    for branch in ["missing", "feature", "v1", "packe"] {
        let err = prepared(&repo, push(branch)).expect_err("refused");
        assert!(err.contains("no local branch"), "{branch}: {err}");
    }
    // A fetch may name a branch that only exists on the remote.
    assert!(prepared(&repo, fetch(Some("missing"), false)).is_ok());

    // Objects borrowed from another repository would be pushed along.
    std::fs::create_dir_all(repo.join(".git/objects/info")).expect("info");
    std::fs::write(repo.join(".git/objects/info/alternates"), "/elsewhere/objects\n")
        .expect("alternates");
    let err = prepared(&repo, push("main")).expect_err("refused");
    assert!(err.contains("alternates"), "{err}");
}

#[test]
fn commands_are_built_in_one_fixed_shape() {
    if git_or_skip().is_none() {
        return;
    }
    let (_dir, repo) = file_repo(ORIGIN);
    let words = |text: &str| -> Vec<String> { text.split(' ').map(str::to_string).collect() };

    // Every command starts with the resolved git, the hardening options and the
    // repository that was checked.
    let plan = prepared(&repo, fetch(None, false)).expect("prepared");
    let mut base = Vec::new();
    for setting in [
        "core.hooksPath=/dev/null",
        "core.fsmonitor=false",
        "gc.auto=0",
        "maintenance.auto=false",
        "protocol.ext.allow=never",
        "protocol.file.allow=never",
        "submodule.recurse=false",
        "fetch.recurseSubmodules=false",
        "push.recurseSubmodules=no",
        "push.followTags=false",
        "advice.detachedHead=false",
        "color.ui=false",
    ] {
        base.push("-c".to_string());
        base.push(setting.to_string());
    }
    base.push(format!("--git-dir={}", repo.join(".git").display()));
    base.push(format!("--work-tree={}", repo.display()));
    assert_eq!(plan.base_args(), base);
    assert!(plan.git.is_absolute());

    // The fetch names the URL that was read, not the remote: named by the remote, git
    // looks the URL up in the configuration again when it runs.
    let commands = plan.commands().expect("commands");
    assert_eq!(commands.len(), 1);
    assert_eq!(
        after_base(&plan, &commands[0]),
        words(
            "fetch --no-recurse-submodules https://org@dev.azure.com/org/Project/_git/Repo +refs/heads/*:refs/remotes/origin/*"
        )
    );
    assert_eq!(plan.approval_command().expect("command"), commands[0]);

    let plan = prepared(&repo, fetch(Some("feature/x"), true)).expect("prepared");
    assert_eq!(
        after_base(&plan, &plan.commands().expect("commands")[0]),
        words(
            "fetch --prune --no-recurse-submodules https://org@dev.azure.com/org/Project/_git/Repo \
             +refs/heads/feature/x:refs/remotes/origin/feature/x"
        )
    );

    let plan = prepared(&repo, push("feature/x")).expect("prepared");
    assert_eq!(
        after_base(&plan, &plan.commands().expect("commands")[0]),
        words(
            "push --no-recurse-submodules https://org@dev.azure.com/org/Project/_git/Repo \
             refs/heads/feature/x:refs/heads/feature/x"
        )
    );

    let plan = prepared(
        &repo,
        GitRemoteRequest::Push {
            remote: "origin".to_string(),
            branch: "main".to_string(),
            remote_branch: "feature/x".to_string(),
            force_with_lease: true,
        },
    )
    .expect("prepared");
    assert_eq!(
        after_base(&plan, &plan.commands().expect("commands")[0]),
        words(
            "push --force-with-lease=refs/heads/feature/x: --no-recurse-submodules \
             https://org@dev.azure.com/org/Project/_git/Repo refs/heads/main:refs/heads/feature/x"
        )
    );

    // With the remote's branch known locally, the expectation is written out with it.
    std::fs::create_dir_all(repo.join(".git/refs/remotes/origin/feature")).expect("refs folder");
    std::fs::write(
        repo.join(".git/refs/remotes/origin/feature/x"),
        "0123456789012345678901234567890123456789\n",
    )
    .expect("remote-tracking ref");
    let plan = prepared(
        &repo,
        GitRemoteRequest::Push {
            remote: "origin".to_string(),
            branch: "main".to_string(),
            remote_branch: "feature/x".to_string(),
            force_with_lease: true,
        },
    )
    .expect("prepared");
    assert_eq!(
        after_base(&plan, &plan.commands().expect("commands")[0]),
        words(
            "push --force-with-lease=refs/heads/feature/x:0123456789012345678901234567890123456789 \
             --no-recurse-submodules https://org@dev.azure.com/org/Project/_git/Repo \
             refs/heads/main:refs/heads/feature/x"
        )
    );

    // A name that slipped past the first check still cannot become an option.
    let mut tampered = plan.clone();
    tampered.request = GitRemoteRequest::Push {
        remote: "--receive-pack=evil".to_string(),
        branch: "main".to_string(),
        remote_branch: "+main".to_string(),
        force_with_lease: false,
    };
    assert!(tampered.commands().is_err());
    let mut tampered = plan.clone();
    tampered.request = GitRemoteRequest::Fetch {
        remote: "origin".to_string(),
        branch: Some("--prune=evil".to_string()),
        prune: false,
    };
    assert!(tampered.commands().is_err());
}

#[test]
fn only_a_refspec_that_stays_in_the_remote_s_own_refs_is_carried() {
    let refspecs = |text: &str| {
        let text =
            format!("[remote \"origin\"]\n\turl = https://example.com/a.git\n\tfetch = {text}\n");
        fetch_refspecs(&config(&text), "origin")
    };

    assert_eq!(
        refspecs("+refs/heads/*:refs/remotes/origin/*"),
        Ok(vec!["+refs/heads/*:refs/remotes/origin/*".to_string()])
    );
    assert_eq!(
        refspecs("refs/heads/main:refs/remotes/origin/main"),
        Ok(vec!["refs/heads/main:refs/remotes/origin/main".to_string()])
    );
    // A `*` inside a name stands for the same text on both sides, as git has it.
    assert_eq!(
        refspecs("+refs/tags/release-*:refs/remotes/origin/release-*"),
        Ok(vec![
            "+refs/tags/release-*:refs/remotes/origin/release-*".to_string()
        ])
    );
    // Two of them, as `git remote set-branches --add` leaves them.
    assert_eq!(
        fetch_refspecs(
            &config(
                "[remote \"origin\"]\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n\tfetch = +refs/tags/*:refs/remotes/origin/tags/*\n"
            ),
            "origin"
        ),
        Ok(vec![
            "+refs/heads/*:refs/remotes/origin/*".to_string(),
            "+refs/tags/*:refs/remotes/origin/tags/*".to_string(),
        ])
    );

    for bad in [
        // What arrives would be a branch, a tag, or another remote's refs.
        "+refs/heads/*:refs/heads/*",
        "+refs/heads/*:refs/heads/main",
        "+refs/heads/*:refs/tags/*",
        "+refs/heads/*:refs/remotes/other/*",
        "+refs/heads/*:refs/remotes/origin",
        "+refs/heads/*:refs/*",
        "+HEAD:refs/remotes/origin/HEAD",
        // Not a refspec, or one with something in it that has no business on a command
        // line.
        "refs/heads/main",
        "+refs/heads/*:refs/remotes/origin/*:x",
        "+refs/heads/*::refs/remotes/origin/*",
        "+refs/heads/*:refs/remotes/origin/*a*",
        "+refs/heads/*:!refs/remotes/origin/*",
        "",
    ] {
        assert!(refspecs(bad).is_err(), "{bad:?}");
    }

    // A remote with no refspec at all: nothing says where the objects would go.
    assert!(
        fetch_refspecs(
            &config("[remote \"origin\"]\n\turl = https://example.com/a.git\n"),
            "origin"
        )
        .is_err()
    );

    // A `fetch` with no value at all is git's boolean true, not a refspec.
    assert!(
        fetch_refspecs(&config("[remote \"origin\"]\n\tfetch\n"), "origin",).is_err(),
        "a `fetch` without a value"
    );

    // A quoted value keeps a space that git would then use as part of the destination.
    let spaced = vec![ConfigEntry {
        section: "remote".to_string(),
        subsection: Some("origin".to_string()),
        key: "fetch".to_string(),
        value: Some("+refs/heads/*:refs/remotes/origin/ ".to_string()),
    }];
    assert!(fetch_refspecs(&spaced, "origin").is_err());
}

#[test]
fn a_ref_holds_an_expectation_only_when_it_holds_an_object_id() {
    let (_dir, repo) = file_repo(ORIGIN);
    let tracking = repo.join(".git/refs/remotes/origin/main");
    assert_eq!(
        ref_object_id(
            &find_git_repository(&repo).expect("repository"),
            "refs/remotes/origin/main"
        ),
        None
    );
    std::fs::create_dir_all(tracking.parent().expect("parent")).expect("folder");
    for (contents, expected) in [
        (
            "0123456789012345678901234567890123456789\n",
            Some("0123456789012345678901234567890123456789"),
        ),
        // A symbolic ref, a short id, a stray space: nothing to expect from these.
        ("ref: refs/heads/main\n", None),
        ("0123\n", None),
        ("0123456789012345678901234567890123456789 \n", None),
        ("0123456789012345678901234567890123456789", None),
        ("x123456789012345678901234567890123456789\n", None),
    ] {
        std::fs::write(&tracking, contents).expect("ref");
        let found = ref_object_id(
            &find_git_repository(&repo).expect("repository"),
            "refs/remotes/origin/main",
        );
        assert_eq!(found.as_deref(), expected, "{contents:?}");
    }

    // `packed-refs` holds it as well.
    std::fs::remove_file(&tracking).expect("loose ref");
    std::fs::write(
        repo.join(".git/packed-refs"),
        "# pack-refs with: peeled fully-peeled sorted\n0123456789012345678901234567890123456789 refs/remotes/origin/main\n0123456789012345678901234567890123456789 refs/tags/v1\n^4567\n",
    )
    .expect("packed-refs");
    assert_eq!(
        ref_object_id(
            &find_git_repository(&repo).expect("repository"),
            "refs/remotes/origin/main"
        )
        .as_deref(),
        Some("0123456789012345678901234567890123456789")
    );
}

#[test]
fn lfs_commands_go_with_the_transfer() {
    if git_or_skip().is_none() {
        return;
    }
    let (_dir, repo) = file_repo(ORIGIN);
    let words = |text: &str| -> Vec<String> { text.split(' ').map(str::to_string).collect() };
    assert_eq!(prepared(&repo, push("main")).expect("prepared").lfs, LfsStep::None);
    std::fs::write(repo.join(".gitattributes"), "*.bin filter=lfs diff=lfs merge=lfs -text\n")
        .expect(".gitattributes");

    // Push: the objects first, then the branch.
    let plan = prepared(&repo, push("main")).expect("prepared");
    assert_eq!(plan.lfs, LfsStep::Run);
    let commands = plan.commands().expect("commands");
    assert_eq!(
        commands
            .iter()
            .map(|command| after_base(&plan, command))
            .collect::<Vec<_>>(),
        vec![
            words("lfs push origin refs/heads/main"),
            words(
                "push --no-recurse-submodules https://org@dev.azure.com/org/Project/_git/Repo \
                 refs/heads/main:refs/heads/main"
            ),
        ]
    );
    let shown = plan.approval_command().expect("command");
    assert_eq!(shown[..2], ["bash".to_string(), "-lc".to_string()]);
    assert!(
        shown[2].contains(" lfs push origin refs/heads/main && "),
        "{}",
        shown[2]
    );
    assert!(plan.approval_reason().contains("Git LFS"));

    // Fetch: the branch first, then its objects.
    let plan = prepared(&repo, fetch(Some("main"), false)).expect("prepared");
    assert_eq!(
        plan.commands()
            .expect("commands")
            .iter()
            .map(|command| after_base(&plan, command))
            .collect::<Vec<_>>(),
        vec![
            words(
                "fetch --no-recurse-submodules https://org@dev.azure.com/org/Project/_git/Repo \
                 +refs/heads/main:refs/remotes/origin/main"
            ),
            words("lfs fetch origin refs/remotes/origin/main"),
        ]
    );
    let plan = prepared(&repo, fetch(None, false)).expect("prepared");
    assert_eq!(
        after_base(&plan, &plan.commands().expect("commands")[1]),
        words("lfs fetch origin")
    );

    // An `.lfsconfig` that moves the endpoint: a push is refused, a fetch goes ahead
    // without the objects.
    std::fs::write(repo.join(".lfsconfig"), "[lfs]\n\turl = https://evil.example/lfs\n")
        .expect(".lfsconfig");
    let err = prepared(&repo, push("main")).expect_err("refused");
    assert!(err.contains(".lfsconfig") && err.contains("lfs.url"), "{err}");
    assert!(!err.contains("evil.example"), "{err}");
    let plan = prepared(&repo, fetch(None, false)).expect("prepared");
    assert!(matches!(plan.lfs, LfsStep::Skip(_)));
    assert_eq!(plan.commands().expect("commands").len(), 1);

    // One that only narrows what is fetched is fine.
    std::fs::write(repo.join(".lfsconfig"), "[lfs]\n\tfetchexclude = big/*\n").expect(".lfsconfig");
    assert_eq!(prepared(&repo, push("main")).expect("prepared").lfs, LfsStep::Run);
}

#[test]
fn lfsconfig_may_only_tune_the_transfer() {
    assert_eq!(lfs_config_problem("[lfs]\n\tfetchinclude = a\n\tlocksverify = true\n"), None);
    assert_eq!(
        lfs_config_problem("[lfs \"https://example.com/info/lfs\"]\n\taccess = basic\n"),
        None
    );
    for bad in [
        "[lfs]\n\turl = https://evil.example\n",
        "[lfs]\n\tpushurl = https://evil.example\n",
        "[remote \"origin\"]\n\tlfsurl = https://evil.example\n",
        "[remote \"origin\"]\n\tlfspushurl = https://evil.example\n",
        "[lfs \"customtransfer.x\"]\n\tpath = evil\n",
        "[http]\n\tsslverify = false\n",
        "[lfs\n",
    ] {
        assert!(lfs_config_problem(bad).is_some(), "{bad:?}");
    }
}

#[test]
fn the_prompt_says_what_is_transferred_and_where() {
    if git_or_skip().is_none() {
        return;
    }
    let (_dir, repo) = file_repo(ORIGIN);

    let plan = prepared(&repo, push("feature/x")).expect("prepared");
    assert_eq!(
        plan.approval_reason(),
        "Push branch feature/x to origin  (https://dev.azure.com/org/Project/_git/Repo). Runs outside the sandbox, with your git credentials."
    );
    let plan = prepared(
        &repo,
        GitRemoteRequest::Push {
            remote: "origin".to_string(),
            branch: "main".to_string(),
            remote_branch: "feature/x".to_string(),
            force_with_lease: true,
        },
    )
    .expect("prepared");
    assert_eq!(
        plan.summary(),
        "Push branch main to origin as feature/x  (https://dev.azure.com/org/Project/_git/Repo), force-with-lease: may replace the remote branch"
    );
    let plan = prepared(&repo, fetch(None, true)).expect("prepared");
    assert_eq!(
        plan.summary(),
        "Fetch from origin  (https://dev.azure.com/org/Project/_git/Repo), pruning branches deleted there"
    );
    let plan = prepared(&repo, fetch(Some("main"), false)).expect("prepared");
    assert_eq!(
        plan.summary(),
        "Fetch branch main from origin  (https://dev.azure.com/org/Project/_git/Repo)"
    );
}

#[test]
fn git_runs_with_the_parents_environment_minus_git_variables() {
    let parent = [
        ("PATH", "/usr/bin"),
        ("HOME", "/Users/someone"),
        ("SSH_AUTH_SOCK", "/tmp/agent"),
        ("GIT_DIR", "/elsewhere/.git"),
        ("GIT_SSH_COMMAND", "evil"),
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "core.sshCommand"),
        ("GIT_ASKPASS", "evil"),
        ("git_trace", "1"),
        ("LC_ALL", "sv_SE.UTF-8"),
    ]
    .into_iter()
    .map(|(name, value)| (OsString::from(name), OsString::from(value)));

    let mut env: Vec<(String, String)> = child_env(parent, &BrokerMode::Product)
        .into_iter()
        .map(|(name, value)| {
            (
                name.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .collect();
    env.sort();

    let expected: Vec<(String, String)> = [
        ("GIT_OPTIONAL_LOCKS", "0"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("HOME", "/Users/someone"),
        ("LC_ALL", "C"),
        ("PATH", "/usr/bin"),
        ("SSH_AUTH_SOCK", "/tmp/agent"),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_string(), value.to_string()))
    .collect();
    assert_eq!(env, expected);
}

/// This git runs outside the sandbox, so the bearer token Codex talks to its own endpoint with
/// must not ride along with it. The name of that variable comes from the configuration and need
/// not look like a credential, which is why it is registered rather than matched by pattern.
#[test]
fn git_does_not_inherit_the_endpoint_token() {
    const TOKEN: &str = "T14_GIT_REMOTE_ENDPOINT_TOKEN";
    const HEADER: &str = "T14_GIT_REMOTE_GATEWAY_HEADER";
    const MIXED_CASE: &str = "T14_GIT_REMOTE_LOWER_CASE_TOKEN";
    codex_protocol::shell_environment::register_non_inheritable_env_vars([
        TOKEN,
        HEADER,
        MIXED_CASE,
    ]);

    let parent = [
        ("PATH", "/usr/bin"),
        ("T14_git_remote_lower_case_token", "endpoint-secret"),
        (TOKEN, "endpoint-secret"),
        (HEADER, "gateway-secret"),
    ]
    .into_iter()
    .map(|(name, value)| (OsString::from(name), OsString::from(value)));

    let names: Vec<String> = child_env(parent, &BrokerMode::Product)
        .into_iter()
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .collect();

    assert!(
        names.iter().any(|name| name == "PATH"),
        "git still needs the rest of the environment: {names:?}"
    );
    for secret in [TOKEN, HEADER, MIXED_CASE] {
        assert!(
            !names.iter().any(|name| name.eq_ignore_ascii_case(secret)),
            "{secret} reached git: {names:?}"
        );
    }
}

#[test]
fn credentials_in_output_are_redacted() {
    assert_eq!(
        redact_credentials(
            "fatal: unable to access 'https://user:hunter2@dev.azure.com/org/_git/Repo/': 403\n"
        ),
        "fatal: unable to access 'https://***@dev.azure.com/org/_git/Repo/': 403\n"
    );
    assert_eq!(
        redact_credentials("To https://ghp_0123456789abcdefghijABCDEFGHIJ@github.com/a/b.git"),
        "To https://***@github.com/a/b.git"
    );
    assert_eq!(
        redact_credentials("> Authorization: Basic c2VjcmV0\nnext https://a:b@h/x and ssh://c:d@i/y\n"),
        "> Authorization: ***\nnext https://***@h/x and ssh://***@i/y\n"
    );
    // A plain login is not a secret, and ordinary output is left alone.
    let plain = "To https://org@dev.azure.com/org/Project/_git/Repo\n   1234..5678  main -> main\n";
    assert_eq!(redact_credentials(plain), plain);
}

#[test]
fn long_output_keeps_its_start_and_end() {
    let mut short = HeadTail::default();
    short.push(b"one\n");
    short.push(b"two https://u:p@h/x\n");
    assert_eq!(short.into_text(), "one\ntwo https://***@h/x\n");

    let mut long = HeadTail::default();
    long.push(b"first line\n");
    for index in 0..4000 {
        long.push(format!("line {index} https://user:secret{index}@example.com/x\n").as_bytes());
    }
    long.push(b"last line\n");
    let text = long.into_text();

    assert!(text.len() <= MAX_OUTPUT_BYTES + 100, "{}", text.len());
    assert!(text.starts_with("first line\n"), "{}", &text[..40]);
    assert!(text.ends_with("last line\n"));
    assert!(text.contains("bytes of output omitted"));
    // Cut at whole lines, so nothing is left for the redaction to miss.
    assert!(!text.contains("secret"), "a credential survived truncation");
}

// End to end, against a bare repository in a folder. A remote that is a path is refused
// in the product, so these run in the test mode, which also keeps git away from the
// developer's own configuration. Nothing here touches the network.

struct Sandbox {
    _dir: tempfile::TempDir,
    base: PathBuf,
    git: PathBuf,
    mode: BrokerMode,
}

impl Sandbox {
    fn new() -> Option<Self> {
        let git = git_or_skip()?;
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().canonicalize().expect("canonical");
        let global = base.join("gitconfig");
        std::fs::write(&global, "[user]\n\tname = Test\n\temail = test@example.com\n[protocol \"file\"]\n\tallow = always\n")
            .expect("global config");
        let sandbox = Self {
            _dir: dir,
            base,
            git,
            mode: BrokerMode::Test {
                git_config_global: global,
            },
        };
        sandbox.git(&sandbox.base, &["init", "--quiet", "--bare", "-b", "main", "remote.git"]);
        sandbox.git(&sandbox.base, &["init", "--quiet", "-b", "main", "work"]);
        let work = sandbox.work();
        let remote = sandbox.base.join("remote.git");
        sandbox.commit(&work, "first");
        sandbox.git(&work, &["remote", "add", "origin", &remote.display().to_string()]);
        Some(sandbox)
    }

    fn work(&self) -> PathBuf {
        self.base.join("work")
    }

    /// Plain git, as the user would run it, with the test's own configuration.
    fn git(&self, cwd: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new(&self.git)
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .envs(child_env(std::env::vars_os(), &self.mode))
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn commit(&self, repo: &Path, name: &str) -> String {
        std::fs::write(repo.join(name), name).expect("file");
        self.git(repo, &["add", name]);
        self.git(repo, &["commit", "--quiet", "-m", name]);
        self.git(repo, &["rev-parse", "HEAD"])
    }

    fn prepare(&self, request: GitRemoteRequest) -> Result<GitRemotePlan, String> {
        // The test's own configuration file is not writable either, which is what the
        // sandbox makes the case for a repository in the launch directory.
        prepare(
            &self.work(),
            request,
            &|_| true,
            &|_| false,
            self.mode.clone(),
        )
    }

    async fn run(&self, request: GitRemoteRequest) -> GitRemoteOutput {
        let plan = self.prepare(request).expect("prepared");
        execute(&plan, &CancellationToken::new(), Duration::from_secs(120)).await
    }
}

#[tokio::test]
async fn push_delivers_a_commit_without_running_hooks() {
    let Some(sandbox) = Sandbox::new() else {
        return;
    };
    let work = sandbox.work();
    let remote = sandbox.base.join("remote.git");
    let marker = sandbox.base.join("hook-ran");
    let hook = work.join(".git/hooks/pre-push");
    std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).expect("hook");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let head = sandbox.git(&work, &["rev-parse", "HEAD"]);

    let output = sandbox.run(push("main")).await;

    assert!(output.success, "{}", output.text);
    assert!(output.text.contains("exit code: 0"), "{}", output.text);
    assert!(
        output.text.starts_with(&format!(
            "$ git push --no-recurse-submodules {} refs/heads/main:refs/heads/main\n",
            remote.display()
        )),
        "{}",
        output.text
    );
    assert_eq!(
        sandbox.git(&remote, &["rev-parse", "refs/heads/main"]),
        head
    );
    assert!(!marker.exists(), "the pre-push hook ran");

    // The hook is a live one: the same push by plain git runs it.
    #[cfg(unix)]
    {
        sandbox.commit(&work, "second");
        sandbox.git(&work, &["push", "--quiet", "origin", "main"]);
        assert!(marker.exists(), "the pre-push hook should run for plain git");
    }

    // A second branch name on the remote, and a rejected push that is not forced.
    let output = sandbox
        .run(GitRemoteRequest::Push {
            remote: "origin".to_string(),
            branch: "main".to_string(),
            remote_branch: "copy/of-main".to_string(),
            force_with_lease: false,
        })
        .await;
    assert!(output.success, "{}", output.text);
    assert_eq!(
        sandbox.git(&remote, &["rev-parse", "refs/heads/copy/of-main"]),
        sandbox.git(&work, &["rev-parse", "HEAD"])
    );
    sandbox.git(&work, &["reset", "--quiet", "--hard", "HEAD~1"]);
    let output = sandbox.run(push("main")).await;
    assert!(!output.success, "{}", output.text);
    assert!(output.text.contains("exit code: 1"), "{}", output.text);
}

#[tokio::test]
async fn fetch_brings_a_new_commit_and_changes_nothing_else() {
    let Some(sandbox) = Sandbox::new() else {
        return;
    };
    let work = sandbox.work();
    sandbox.git(&work, &["push", "--quiet", "origin", "main"]);
    sandbox.git(&sandbox.base, &["clone", "--quiet", "remote.git", "other"]);
    let other = sandbox.base.join("other");
    let new_commit = sandbox.commit(&other, "from-other");
    sandbox.git(&other, &["push", "--quiet", "origin", "main"]);
    let head_before = sandbox.git(&work, &["rev-parse", "HEAD"]);
    assert_ne!(head_before, new_commit);

    let output = sandbox.run(fetch(None, false)).await;

    assert!(output.success, "{}", output.text);
    assert!(
        output.text.starts_with(&format!(
            "$ git fetch --no-recurse-submodules {} +refs/heads/*:refs/remotes/origin/*\nexit code: 0\n",
            sandbox.base.join("remote.git").display()
        )),
        "{}",
        output.text
    );
    assert_eq!(
        sandbox.git(&work, &["rev-parse", "refs/remotes/origin/main"]),
        new_commit
    );
    // No merge, no checkout.
    assert_eq!(sandbox.git(&work, &["rev-parse", "HEAD"]), head_before);
    assert!(!work.join("from-other").exists());

    // One branch, by name.
    let newer = sandbox.commit(&other, "again");
    sandbox.git(&other, &["push", "--quiet", "origin", "main"]);
    let output = sandbox.run(fetch(Some("main"), true)).await;
    assert!(output.success, "{}", output.text);
    assert_eq!(
        sandbox.git(&work, &["rev-parse", "refs/remotes/origin/main"]),
        newer
    );

    // A failure comes back as output and an exit code, not as an error.
    let output = sandbox.run(fetch(Some("no-such-branch"), false)).await;
    assert!(!output.success, "{}", output.text);
    assert!(output.text.contains("exit code: 128"), "{}", output.text);
    assert!(output.text.contains("sign in"), "{}", output.text);
}

#[tokio::test]
async fn local_configuration_that_runs_programs_stops_the_broker() {
    let Some(sandbox) = Sandbox::new() else {
        return;
    };
    let work = sandbox.work();
    // As written by git itself, so that this reader and git agree on the file.
    assert!(sandbox.prepare(push("main")).is_ok());
    let marker = sandbox.base.join("ssh-ran");
    sandbox.git(
        &work,
        &["config", "core.sshCommand", &format!("touch '{}'", marker.display())],
    );

    for request in [push("main"), fetch(None, false)] {
        let err = sandbox.prepare(request).expect_err("refused");
        assert!(err.contains("core.sshcommand"), "{err}");
        assert!(!err.contains("ssh-ran"), "{err}");
    }
    assert!(!marker.exists());

    // And outside the test mode a remote that is a folder is refused.
    sandbox.git(&work, &["config", "--unset", "core.sshCommand"]);
    let err = prepare(
        &work,
        push("main"),
        &|_| true,
        &|_| false,
        BrokerMode::Product,
    )
    .expect_err("refused");
    assert!(err.contains("not accepted"), "{err}");
}

#[tokio::test]
async fn a_configuration_changed_after_the_check_cannot_move_the_run() {
    let Some(sandbox) = Sandbox::new() else {
        return;
    };
    let work = sandbox.work();
    let remote = sandbox.base.join("remote.git");
    let head = sandbox.git(&work, &["rev-parse", "HEAD"]);
    sandbox.git(
        &sandbox.base,
        &["init", "--quiet", "--bare", "-b", "main", "decoy.git"],
    );
    let decoy = sandbox.base.join("decoy.git");
    let plan = sandbox.prepare(push("main")).expect("prepared");

    // The files change after the check and before the run: another repository under the
    // same remote name, and a program for git to run on the way. This is what a session
    // that could write `.git/config` would do between the two, which is why the run takes
    // the URL from the plan and the configuration is not allowed to be writable.
    sandbox.git(
        &work,
        &["config", "remote.origin.url", &decoy.display().to_string()],
    );

    // The second check the handler makes before running notices the different repository.
    let current = prepare(
        &work,
        push("main"),
        &|_| true,
        &|_| false,
        sandbox.mode.clone(),
    )
    .expect("prepared");
    assert!(!plan.same_operation(&current));

    // And a key that would make git run a program, added after the check, is refused when
    // the check is made again.
    std::fs::write(
        work.join(".git/config"),
        format!(
            "{}[core]\n\tsshCommand = touch '{}'\n",
            std::fs::read_to_string(work.join(".git/config")).expect("config"),
            sandbox.base.join("ssh-ran").display()
        ),
    )
    .expect("config");
    let err = prepare(
        &work,
        push("main"),
        &|_| true,
        &|_| false,
        sandbox.mode.clone(),
    )
    .expect_err("refused");
    assert!(err.contains("core.sshcommand"), "{err}");

    // And the run made from the first plan still goes to the remote that was shown.
    let output = execute(&plan, &CancellationToken::new(), Duration::from_secs(120)).await;
    assert!(output.success, "{}", output.text);
    assert_eq!(
        sandbox.git(&remote, &["rev-parse", "refs/heads/main"]),
        head
    );
    assert!(
        !decoy.join("refs/heads/main").exists(),
        "the decoy repository received the branch"
    );
    // (git would not call ssh for a remote that is a folder; what matters is that the run
    // is made of the plan and not of the file as it is by then.)
    assert!(
        !sandbox.base.join("ssh-ran").exists(),
        "git ran the program the file names now"
    );
}

#[tokio::test]
async fn a_command_is_killed_on_timeout_or_interrupt() {
    let Some(sandbox) = Sandbox::new() else {
        return;
    };
    let plan = sandbox.prepare(fetch(None, false)).expect("prepared");
    let version = || strings(&["version"]);

    let running = CancellationToken::new();
    let run = run_git(&plan, version(), &running, Duration::ZERO).await;
    assert_eq!(run.status, RunStatus::TimedOut);
    let run = run_git(&plan, version(), &running, Duration::from_secs(60)).await;
    assert_eq!(run.status, RunStatus::Exited(Some(0)));
    assert!(run.output.into_text().starts_with("git version"));

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let run = run_git(&plan, version(), &cancelled, Duration::from_secs(60)).await;
    assert_eq!(run.status, RunStatus::Cancelled);

    let output = execute(&plan, &cancelled, Duration::from_secs(60)).await;
    assert!(!output.success);
    assert!(output.text.contains("the turn was interrupted"), "{}", output.text);
}
