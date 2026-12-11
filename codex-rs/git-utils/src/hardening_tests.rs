//! Tests for the single hardened Git constructor.
//!
//! The argv tests pin each override. The repository tests configure programs that
//! Git executes from repository configuration, run the host helpers, and assert that
//! none of them started.

use std::ffi::OsStr;
use std::ffi::OsString;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use pretty_assertions::assert_eq;
use tempfile::TempDir;

use super::GLOBAL_OPTION_WITH_VALUE;
use super::command_may_run_filters;
use super::diff_guard_flags;
use super::filter_blanking_overrides;
use super::filter_blanking_overrides_for_query;
use super::hardened_git_args;
use super::isolate_git_environment;
use super::parse_filter_drivers;
use super::blocking_filter_blanking_for_command;
use super::merge_driver_blanking_overrides;
use super::parse_merge_drivers;
use super::subcommand_index;
use crate::FsmonitorOverride;

/// Returns the assignments passed as `-c <key>=<value>` pairs, in argv order.
fn config_assignments(argv: &[OsString]) -> Vec<String> {
    let mut assignments = Vec::new();
    let mut pairs = argv.iter();
    while let Some(arg) = pairs.next() {
        if arg.as_os_str() == OsStr::new("-c") {
            let value = pairs
                .next()
                .unwrap_or_else(|| panic!("dangling -c in {argv:?}"));
            assignments.push(value.to_string_lossy().into_owned());
        }
    }
    assignments
}

fn rendered(argv: &[OsString]) -> Vec<String> {
    argv.iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn every_host_command_blanks_the_programs_repository_configuration_can_name() {
    let argv = hardened_git_args(&["rev-parse", "HEAD"], FsmonitorOverride::Disabled, &[]);
    let assignments = config_assignments(&argv);

    for expected in [
        "safe.bareRepository=explicit",
        if false {
            "core.hooksPath=NUL"
        } else {
            "core.hooksPath=/dev/null"
        },
        "core.fsmonitor=false",
        "core.sshCommand=",
        "gpg.program=",
        "credential.helper=",
        "protocol.ext.allow=never",
        "diff.external=",
        "core.pager=cat",
        "log.showSignature=false",
        "core.editor=true",
    ] {
        assert!(
            assignments.iter().any(|seen| seen == expected),
            "missing `{expected}` in {assignments:?}"
        );
    }
    assert_eq!(
        config_assignments(&hardened_git_args(
            &["status", "--porcelain"],
            FsmonitorOverride::BuiltIn,
            &[],
        ))
        .iter()
        .filter(|assignment| assignment.starts_with("core.fsmonitor="))
        .count(),
        1,
        "one fsmonitor override, and the built-in daemon when probed"
    );
}

#[test]
fn builtin_fsmonitor_override_is_preserved() {
    let assignments = config_assignments(&hardened_git_args(
        &["status", "--porcelain"],
        FsmonitorOverride::BuiltIn,
        &[],
    ));
    assert!(
        assignments.iter().any(|seen| seen == "core.fsmonitor=true"),
        "expected the built-in daemon override in {assignments:?}"
    );
}

#[test]
fn per_command_configuration_precedes_the_subcommand() {
    let argv = hardened_git_args(
        &["status", "--porcelain=v2"],
        FsmonitorOverride::Disabled,
        &[("filter.x.clean".to_string(), String::new())],
    );
    let rendered = rendered(&argv);
    let subcommand = rendered
        .iter()
        .position(|arg| arg == "status")
        .expect("subcommand");
    for (index, arg) in rendered.iter().enumerate() {
        if arg == "-c" {
            assert!(
                index < subcommand,
                "override after the subcommand: {rendered:?}"
            );
        }
    }
    assert!(
        rendered.contains(&"filter.x.clean=".to_string()),
        "filter override missing from {rendered:?}"
    );
}

#[test]
fn diff_guards_follow_the_subcommand_that_prints_diffs() {
    for subcommand in ["diff", "diff-files", "format-patch", "log", "show"] {
        let rendered = rendered(&hardened_git_args(
            &[subcommand, "--", "HEAD"],
            FsmonitorOverride::Disabled,
            &[],
        ));
        let position = rendered
            .iter()
            .position(|arg| arg == subcommand)
            .unwrap_or_else(|| panic!("subcommand missing from {rendered:?}"));
        assert_eq!(
            &rendered[position + 1..position + 3],
            ["--no-ext-diff", "--no-textconv"],
            "the guards must sit directly after `git {subcommand}`"
        );
        assert!(
            rendered[..position]
                .iter()
                .all(|arg| arg != "--no-ext-diff"),
            "Git rejects the guards before the subcommand: {rendered:?}"
        );
    }
}

#[test]
fn subcommands_that_reject_the_guards_receive_none() {
    for subcommand in ["status", "ls-files", "config", "add", "apply", "rev-parse"] {
        assert!(
            diff_guard_flags(OsStr::new(subcommand)).is_empty(),
            "`git {subcommand}` does not accept the diff guards"
        );
    }
    assert_eq!(
        diff_guard_flags(OsStr::new("log")),
        &["--no-ext-diff", "--no-textconv"]
    );
}

#[test]
fn only_object_and_reference_lookups_skip_the_filter_lookup() {
    for args in [
        vec!["rev-parse", "--show-toplevel"],
        vec!["config", "--null", "--get-regexp", r"^remote\."],
        vec!["for-each-ref", "refs/remotes"],
        vec!["merge-base", "HEAD", "origin/main"],
        vec!["ls-remote", "--get-url", "--", "origin"],
    ] {
        assert!(
            !command_may_run_filters(&args),
            "{args:?} reads no worktree contents"
        );
    }

    for args in [
        vec!["status", "--porcelain=v2"],
        vec!["add", "--", "f.txt"],
        vec!["apply", "--3way", "patch.diff"],
        vec!["diff", "HEAD"],
        vec!["log", "-n", "3"],
        // `read-tree -u` writes the worktree, so the plain form is not trusted either.
        vec!["read-tree", "--reset", "HEAD"],
        // An unlisted subcommand is hardened rather than trusted.
        vec!["some-future-command"],
    ] {
        assert!(command_may_run_filters(&args), "{args:?} may run a filter");
    }
}

#[test]
fn a_global_options_value_is_not_mistaken_for_the_subcommand() {
    assert!(GLOBAL_OPTION_WITH_VALUE.contains(&"--git-dir"));
    assert_eq!(
        subcommand_index(&["--git-dir", "/dev/null", "ls-remote"]),
        Some(2)
    );
    assert_eq!(subcommand_index(&["-c", "k=v", "diff", "HEAD"]), Some(2));
    // The value is not mistaken for the subcommand, so this stays a metadata lookup.
    assert!(!command_may_run_filters(&[
        "--git-dir",
        "/dev/null",
        "ls-remote",
        "--get-url"
    ]));
    assert!(!command_may_run_filters(&[
        "-c",
        "k=v",
        "rev-parse",
        "HEAD"
    ]));
}

#[test]
fn filter_driver_names_become_four_overrides_each() {
    let drivers = ["x".to_string(), "a.b".to_string()];
    let overrides = filter_blanking_overrides(&drivers);

    for driver in &drivers {
        for attribute in ["process", "clean", "smudge"] {
            let key = format!("filter.{driver}.{attribute}");
            assert!(
                overrides.contains(&(key.clone(), String::new())),
                "missing blank for {key} in {overrides:?}"
            );
        }
        assert!(
            overrides.contains(&(format!("filter.{driver}.required"), "false".to_string())),
            "a blanked driver must not be reported as required"
        );
    }
    assert_eq!(overrides.len(), 8);
}

#[test]
fn driver_query_parsing_sorts_deduplicates_and_skips_other_keys() {
    let stdout = b"filter.z.process\0filter.z.clean\0filter.a.b.smudge\0\
                   filter.q.required\0filter..clean\0diff.z.textconv\0";
    assert_eq!(
        parse_filter_drivers(stdout).expect("parse driver names"),
        // A driver named only by `required` counts, dotted names keep their dots, and
        // an unrelated `diff.` key is not a filter driver.
        vec!["a.b".to_string(), "q".to_string(), "z".to_string(),]
    );
    assert_eq!(
        parse_filter_drivers(b"").expect("no configured driver"),
        Vec::<String>::new()
    );
    assert!(
        parse_filter_drivers(&[0xff, 0xff]).is_none(),
        "invalid UTF-8"
    );
}

#[test]
fn an_unanswered_driver_query_yields_no_overrides() {
    // Git exits 1 with no output when no driver is configured: nothing to blank.
    assert_eq!(
        filter_blanking_overrides_for_query(Some(b"")),
        Some(Vec::new())
    );
    assert_eq!(
        filter_blanking_overrides_for_query(Some(b"filter.x.clean\0")),
        Some(filter_blanking_overrides(&["x".to_string()]))
    );

    // A query that never answered, or one that named a driver in bytes outside UTF-8 (a
    // quoted `[filter "<name>"]` subsection allows that), must not be guessed. The
    // worktree's own `.gitattributes` can still assign such a driver, because blanking
    // `attr.tree` and `core.attributesFile` only removes attribute files Git reads from
    // outside the worktree, so the caller has to skip the command instead.
    assert_eq!(filter_blanking_overrides_for_query(None), None);
    assert_eq!(
        filter_blanking_overrides_for_query(Some(&[0xff_u8, 0x00])),
        None
    );
}

#[test]
fn merge_driver_names_are_parsed_and_blanked_with_the_filters() {
    let stdout = b"merge.evil.driver\0merge.evil.name\0merge.conflictstyle\0\
                   merge.a.b.driver\0filter.x.clean\0merge..driver\0";
    assert_eq!(
        parse_merge_drivers(stdout).expect("parse merge driver names"),
        // Only `merge.<name>.driver` names a program; dotted names keep their dots.
        vec!["a.b".to_string(), "evil".to_string()]
    );
    assert_eq!(
        filter_blanking_overrides_for_query(Some(stdout)),
        Some(
            filter_blanking_overrides(&["x".to_string()])
                .into_iter()
                .chain(merge_driver_blanking_overrides(&[
                    "a.b".to_string(),
                    "evil".to_string()
                ]))
                .collect()
        )
    );
    assert!(parse_merge_drivers(&[0xff, 0x00]).is_none(), "invalid UTF-8");
}

/// `git apply --3way` runs the merge driver a path's `merge` attribute names. The
/// repository's own configuration and `.gitattributes` choose both, so the driver is
/// enumerated and blanked like a filter driver.
#[cfg(unix)]
#[test]
fn a_three_way_apply_starts_no_configured_merge_driver() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = TempDir::new().expect("create fixture");
    let repository = fixture.path().join("repository");
    let markers = fixture.path().join("markers");
    let driver = fixture.path().join("marker-merge");
    std::fs::create_dir(&repository).expect("create repository directory");
    std::fs::write(
        &driver,
        format!(
            "#!/bin/sh\nprintf 'marker-merge ' >> '{}'\nexit 1\n",
            markers.display()
        ),
    )
    .expect("write merge driver");
    std::fs::set_permissions(&driver, std::fs::Permissions::from_mode(0o755))
        .expect("make merge driver executable");

    git(&repository, &["init", "-q"]);
    std::fs::write(repository.join("f.txt"), "a\nb\nc\n").expect("write file");
    git(&repository, &["add", "f.txt"]);
    git(&repository, &["commit", "-q", "-m", "base"]);
    std::fs::write(repository.join("f.txt"), "a\nB1\nc\n").expect("change file");
    let patch = Command::new("git")
        .arg("diff")
        .current_dir(&repository)
        .output()
        .expect("make patch")
        .stdout;
    let patch_path = fixture.path().join("change.patch");
    std::fs::write(&patch_path, patch).expect("write patch");
    git(&repository, &["checkout", "-q", "--", "f.txt"]);
    std::fs::write(repository.join("f.txt"), "a\nB2\nc\n").expect("conflicting change");
    git(&repository, &["commit", "-q", "-am", "conflicting"]);
    git(
        &repository,
        &[
            "config",
            "merge.evil.driver",
            &format!("{} %A", driver.display()),
        ],
    );
    std::fs::write(repository.join(".gitattributes"), "* merge=evil\n").expect("attributes");

    let args = [
        "apply".to_string(),
        "--3way".to_string(),
        patch_path.display().to_string(),
    ];
    let run = |argv: &[OsString]| {
        let _ = Command::new("git")
            .args(argv)
            .current_dir(&repository)
            .output()
            .expect("run git apply");
        let ran = std::fs::read_to_string(&markers).unwrap_or_default();
        git(&repository, &["reset", "-q", "--hard"]);
        let _ = std::fs::remove_file(&markers);
        ran
    };

    // The fixture is live: without the overrides Git starts the driver.
    let plain: Vec<OsString> = args.iter().map(OsString::from).collect();
    assert!(run(&plain).contains("marker-merge"), "fixture did not start the driver");

    let overrides =
        blocking_filter_blanking_for_command(Path::new("git"), &repository, &args, None)
            .expect("drivers enumerated");
    let hardened = hardened_git_args(&args, FsmonitorOverride::Disabled, &overrides);
    assert_eq!(run(&hardened), "", "a configured merge driver started");
}

#[test]
fn child_git_processes_lose_inherited_repository_environment() {
    // Test-only name, so the process-wide write cannot disturb another test.
    unsafe { std::env::set_var("GIT_CODEX_TEST_SENTINEL", "from-parent") };

    let mut command = Command::new("git");
    isolate_git_environment(&mut command);
    let environment = command
        .get_envs()
        .map(|(name, value)| {
            (
                name.to_string_lossy().into_owned(),
                value.map(|value| value.to_string_lossy().into_owned()),
            )
        })
        .collect::<Vec<(String, Option<String>)>>();

    assert!(
        environment
            .iter()
            .any(|(name, value)| { name == "GIT_CODEX_TEST_SENTINEL" && value.is_none() }),
        "inherited Git variable survived: {environment:?}"
    );
    for (name, value) in [("GIT_OPTIONAL_LOCKS", "0"), ("GIT_TERMINAL_PROMPT", "0")] {
        assert!(
            environment.contains(&(name.to_string(), Some(value.to_string()))),
            "missing {name}={value} in {environment:?}"
        );
    }
}

/// Writes an executable that records that Git started it, and returns its path.
#[cfg(unix)]
fn marker_program(bin: &Path, name: &str, markers: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = bin.join(name);
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\nprintf '{name} ' >> '{}'\ncat\n",
            markers.display()
        ),
    )
    .unwrap_or_else(|_| panic!("write {name}"));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .unwrap_or_else(|_| panic!("make {name} executable"));
    path
}

#[cfg(unix)]
fn git(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=Hardening Test",
            "-c",
            "user.email=hardening@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A repository whose configuration names a program for every helper Codex's own Git
/// calls could reach: clean, smudge, and process filters; a textconv and two external
/// diff drivers; `core.sshCommand`; and `gpg.program`.
#[cfg(unix)]
struct ProgramRepository {
    _fixture: TempDir,
    repository: PathBuf,
    markers: PathBuf,
}

#[cfg(unix)]
impl ProgramRepository {
    fn new() -> Self {
        let fixture = TempDir::new().expect("create fixture");
        let repository = fixture.path().join("repository");
        let bin = fixture.path().join("bin");
        let markers = fixture.path().join("markers");
        std::fs::create_dir(&repository).expect("create repository directory");
        std::fs::create_dir(&bin).expect("create program directory");
        gix::init(&repository).expect("initialize repository");

        std::fs::write(repository.join("tracked.txt"), "one\n").expect("write tracked file");
        git(&repository, &["add", "tracked.txt"]);
        git(&repository, &["commit", "-m", "baseline"]);

        let configured_program = |name: &str| marker_program(&bin, name, &markers);
        let filter = configured_program("marker-filter").display().to_string();
        let programs = [
            ("filter.x.process", filter.clone()),
            ("filter.x.clean", filter.clone()),
            ("filter.x.smudge", filter.clone()),
            (
                "diff.my.textconv",
                configured_program("marker-textconv").display().to_string(),
            ),
            (
                "diff.ext.command",
                configured_program("marker-extdiff").display().to_string(),
            ),
            (
                "diff.external",
                configured_program("marker-external").display().to_string(),
            ),
            (
                "core.sshCommand",
                configured_program("marker-ssh").display().to_string(),
            ),
            (
                "gpg.program",
                configured_program("marker-gpg").display().to_string(),
            ),
        ];
        for (key, value) in &programs {
            git(&repository, &["config", key, &value]);
        }
        git(&repository, &["config", "log.showSignature", "true"]);

        std::fs::write(
            repository.join(".gitattributes"),
            "tracked.txt filter=x diff=my\n",
        )
        .expect("write attributes");
        git(&repository, &["add", ".gitattributes"]);
        git(&repository, &["commit", "-m", "select configured programs"]);
        // A remote lets the default-branch lookup reach for the transport, and this
        // repository names the program Git would run to do it.
        git(
            &repository,
            &[
                "remote",
                "add",
                "origin",
                "git@example.invalid:org/repo.git",
            ],
        );
        std::fs::write(repository.join("tracked.txt"), "one\ntwo\n").expect("dirty worktree");

        // The setup itself runs the configured clean filter, so the observation
        // window starts empty.
        let _ = std::fs::remove_file(&markers);

        Self {
            _fixture: fixture,
            repository,
            markers,
        }
    }

    fn ran(&self) -> String {
        std::fs::read_to_string(&self.markers).unwrap_or_default()
    }

    fn clear_markers(&self) {
        let _ = std::fs::remove_file(&self.markers);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn status_diff_log_and_staging_start_no_configured_program() {
    let fixture = ProgramRepository::new();
    let repository = &fixture.repository;

    // The fixture is live: without the overrides Git starts these programs.
    for args in [
        &["status", "--porcelain"][..],
        &["diff", "HEAD"][..],
        &["add", "--", "tracked.txt"][..],
    ] {
        let _ = Command::new("git")
            .args(["-c", "core.fsmonitor=false"])
            .args(args)
            .current_dir(repository)
            .output();
    }
    let control = fixture.ran();
    assert!(
        control.contains("marker-filter"),
        "the fixture's configured filter never ran, so this test proves nothing: \
         {control:?}"
    );
    fixture.clear_markers();

    let status = crate::get_worktree_status_in_repo(repository, repository)
        .await
        .expect("read worktree status");
    assert!(status.head_commit_hash.is_some(), "fixture has a commit");
    assert_eq!(fixture.ran(), "", "status started a configured program");

    let output = crate::info::run_git_command_with_timeout_from(
        Path::new("git"),
        &["diff", "HEAD"],
        repository,
        FsmonitorOverride::Disabled,
    )
    .await
    .expect("run git diff");
    assert!(
        output
            .status
            .code()
            .is_some_and(|code| code == 0 || code == 1),
        "hardened diff failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("+two"),
        "hardened diff lost its payload: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fixture.ran(), "", "diff started a configured program");

    let commits = crate::recent_commits(repository, /*limit*/ 5).await;
    assert_eq!(commits.len(), 2, "expected the fixture's two commits");
    assert_eq!(fixture.ran(), "", "log started a configured program");

    crate::stage_paths(
        repository,
        "diff --git a/tracked.txt b/tracked.txt\n--- a/tracked.txt\n+++ b/tracked.txt\n@@ -1 +1,2 @@\n one\n+two\n",
    )
    .expect("stage staged paths");
    assert_eq!(
        fixture.ran(),
        "",
        "staging started a configured clean filter"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn default_branch_lookup_never_contacts_the_remote() {
    let fixture = ProgramRepository::new();
    let repository = &fixture.repository;
    // The conventional branch is the only local answer, because the remote HEAD
    // symbolic ref is missing and asking the remote is no longer an option.
    let branch = git_line(repository, &["rev-parse", "--abbrev-ref", "HEAD"]);
    assert!(
        branch == "main" || branch == "master",
        "fixture branch: {branch}"
    );

    assert_eq!(
        crate::default_branch_name(repository).await,
        Some(branch),
        "the local branch is the answer Git can give without a remote"
    );
    assert_eq!(fixture.ran(), "", "a host lookup contacted the remote");
}

#[cfg(unix)]
fn git_line(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}
