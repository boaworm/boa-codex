use super::*;
use pretty_assertions::assert_eq;

fn abs(path: &str) -> AbsolutePathBuf {
    AbsolutePathBuf::from_absolute_path(path).expect("absolute path")
}

fn confinement(allow_outside_reads: bool) -> CwdConfinement {
    CwdConfinement::new(
        vec![abs("/work/project")],
        Vec::new(),
        allow_outside_reads,
        /*allow_outside_writes*/ false,
    )
    .expect("confined")
}

/// (read, write) access that `profile` grants on `path`.
fn access(profile: &PermissionProfile, path: &str) -> (bool, bool) {
    let policy = profile.file_system_sandbox_policy();
    let cwd = abs("/work/project");
    (
        policy.can_read_local_path_with_cwd(abs(path).as_path(), cwd.as_path()),
        policy.can_write_local_path_with_cwd(abs(path).as_path(), cwd.as_path()),
    )
}

#[test]
fn allowing_outside_writes_lifts_the_confinement() {
    assert_eq!(
        CwdConfinement::new(Vec::new(), Vec::new(), false, true),
        None
    );
}

#[test]
fn unsandboxed_profile_is_held_to_the_roots() {
    let profile = confinement(false).apply(&PermissionProfile::Disabled, None);

    assert_eq!(access(&profile, "/work/project/src/a.rs"), (true, true));
    assert_eq!(access(&profile, "/work/other/a.rs"), (false, false));
    assert_eq!(access(&profile, "/Users/someone/.ssh/id"), (false, false));
}

#[test]
fn workspace_write_profile_loses_outside_reads_and_tmp() {
    let profile = confinement(false).apply(&PermissionProfile::workspace_write(), None);

    assert_eq!(access(&profile, "/work/project/a.rs"), (true, true));
    assert_eq!(access(&profile, "/work/project/.git/HEAD"), (true, true));
    assert_eq!(access(&profile, "/work/other"), (false, false));
    assert_eq!(access(&profile, "/private/tmp/x"), (false, false));
}

#[test]
fn read_only_profile_stays_read_only() {
    let profile = confinement(false).apply(&PermissionProfile::read_only(), None);

    assert_eq!(access(&profile, "/work/project/a.rs"), (true, false));
    assert_eq!(access(&profile, "/work/other"), (false, false));
}

#[test]
fn outside_reads_feature_keeps_outside_writes_blocked() {
    let profile = confinement(true).apply(&PermissionProfile::Disabled, None);

    assert_eq!(access(&profile, "/work/other"), (true, false));
    assert_eq!(access(&profile, "/work/project/a.rs"), (true, true));
}

#[test]
fn grants_for_other_workspaces_are_dropped() {
    let profile = confinement(false).apply(
        &PermissionProfile::workspace_write(),
        Some(&[abs("/work/other")]),
    );

    assert_eq!(access(&profile, "/work/other/a.rs"), (false, false));
}

#[test]
fn applying_twice_changes_nothing() {
    let once = confinement(false).apply(&PermissionProfile::workspace_write(), None);

    assert_eq!(confinement(false).apply(&once, None), once);
}

#[test]
fn network_is_off_whatever_the_profile_allowed() {
    for profile in [
        PermissionProfile::Disabled,
        PermissionProfile::workspace_write(),
    ] {
        let confined = confinement(false).apply(&profile, None);

        assert!(!confined.network_sandbox_policy().is_enabled());
    }
}

/// (read, write) access that `profile` grants on `path` for a session started in `root`.
fn access_in(profile: &PermissionProfile, root: &AbsolutePathBuf, path: &Path) -> (bool, bool) {
    let policy = profile.file_system_sandbox_policy();
    (
        policy.can_read_local_path_with_cwd(path, root.as_path()),
        policy.can_write_local_path_with_cwd(path, root.as_path()),
    )
}

#[test]
fn git_config_and_hooks_stay_read_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical");
    std::fs::create_dir_all(root.join(".git/hooks")).expect("hooks");
    std::fs::create_dir_all(root.join(".git/objects")).expect("objects");
    std::fs::write(root.join(".git/config"), "").expect("config");
    let root = AbsolutePathBuf::from_absolute_path(root).expect("absolute path");
    let confinement =
        CwdConfinement::new(vec![root.clone()], Vec::new(), false, false).expect("confined");

    for profile in [
        PermissionProfile::Disabled,
        PermissionProfile::workspace_write(),
    ] {
        let profile = confinement.apply(&profile, None);
        let at = |path: &str| access_in(&profile, &root, root.join(path).as_path());
        assert_eq!(at(".git/objects/ab"), (true, true));
        assert_eq!(at(".git/HEAD"), (true, true));
        assert_eq!(at(".git/config"), (true, false));
        assert_eq!(at(".git/hooks/pre-push"), (true, false));
        assert_eq!(at("src/a.rs"), (true, true));
    }
}

#[test]
fn secrets_in_codex_home_are_hidden() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().canonicalize().expect("canonical");
    std::fs::create_dir_all(home.join("sessions")).expect("sessions");
    std::fs::create_dir_all(home.join("skills")).expect("skills");
    std::fs::write(home.join("auth.json"), "{}").expect("auth");
    std::fs::write(home.join(".env"), "").expect("env");
    let home = AbsolutePathBuf::from_absolute_path(home).expect("absolute path");
    let root = abs("/work/project");
    let confinement = CwdConfinement::new(vec![root.clone()], vec![home.clone()], false, false)
        .expect("confined");

    let profile = confinement.apply(&PermissionProfile::workspace_write(), None);
    let at = |path: &str| access_in(&profile, &root, home.join(path).as_path());
    assert_eq!(at("skills/x/SKILL.md"), (true, false));
    assert_eq!(at("auth.json"), (false, false));
    assert_eq!(at(".env"), (false, false));
    assert_eq!(at("sessions/2026/rollout.jsonl"), (false, false));
}

#[test]
fn rust_projects_get_a_cargo_home_of_their_own() {
    // Only meaningful when the test itself runs without CARGO_HOME, which is how the
    // user chooses another place; with it set there is nothing to assert.
    if std::env::var_os("CARGO_HOME").is_some() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical");
    let abs_root = AbsolutePathBuf::from_absolute_path(root.clone()).expect("absolute path");
    let confinement =
        CwdConfinement::new(vec![abs_root], Vec::new(), false, false).expect("confined");

    assert_eq!(confinement.project_cargo_home(), None);

    std::fs::create_dir_all(root.join("codex-rs")).expect("workspace");
    std::fs::write(root.join("codex-rs/Cargo.toml"), "").expect("manifest");
    assert_eq!(
        confinement.project_cargo_home(),
        Some(root.join(".cargo-home"))
    );
}

/// A git directory at `path`, with what git keeps in one.
fn make_git_dir(path: &Path) {
    std::fs::create_dir_all(path.join("hooks")).expect("hooks");
    std::fs::create_dir_all(path.join("objects")).expect("objects");
    std::fs::create_dir_all(path.join("refs")).expect("refs");
    std::fs::write(path.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
    std::fs::write(path.join("config"), "").expect("config");
}

fn write_grant(path: &Path) -> FileSystemSandboxEntry {
    FileSystemSandboxEntry::new(
        AbsolutePathBuf::from_absolute_path(path)
            .expect("absolute path")
            .into(),
        FileSystemAccessMode::Write,
    )
}

/// The confined workspace-write profile of a session in `root` with `grants` applied the
/// way the sandbox applies them: the grants, then their read-only git entries.
fn profile_with_grants(
    root: &AbsolutePathBuf,
    grants: &[FileSystemSandboxEntry],
) -> PermissionProfile {
    let confinement =
        CwdConfinement::new(vec![root.clone()], Vec::new(), false, false).expect("confined");
    let (mut policy, network) = confinement
        .apply(&PermissionProfile::workspace_write(), None)
        .to_runtime_permissions();
    policy.entries.extend(grants.iter().cloned());
    policy.entries.extend(git_read_only_entries(grants));
    PermissionProfile::from_runtime_permissions(&policy, network)
}

/// A launch directory `<tmp>/repo/sub` in a repository `<tmp>/repo`.
fn repo_with_subfolder() -> (tempfile::TempDir, std::path::PathBuf, AbsolutePathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().canonicalize().expect("canonical").join("repo");
    make_git_dir(&repo.join(".git"));
    std::fs::create_dir_all(repo.join("sub")).expect("sub");
    let root = AbsolutePathBuf::from_absolute_path(repo.join("sub")).expect("absolute path");
    (dir, repo, root)
}

#[test]
fn granted_git_dir_keeps_config_and_hooks_read_only() {
    let (_dir, repo, root) = repo_with_subfolder();

    let profile = profile_with_grants(&root, &[write_grant(&repo.join(".git"))]);

    let at = |path: &str| access_in(&profile, &root, repo.join(path).as_path());
    assert_eq!(at(".git/objects/ab/cd"), (true, true));
    assert_eq!(at(".git/refs/heads/main"), (true, true));
    assert_eq!(at(".git/HEAD"), (true, true));
    assert_eq!(at(".git/config"), (true, false));
    assert_eq!(at(".git/hooks/pre-commit"), (true, false));
    // The grant is for the git directory, not the repository around it.
    assert_eq!(at("README.md"), (false, false));
}

#[test]
fn granted_bare_git_dir_keeps_config_and_hooks_read_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    make_git_dir(&base.join("project.git"));
    std::fs::create_dir_all(base.join("work")).expect("work");
    let root = AbsolutePathBuf::from_absolute_path(base.join("work")).expect("absolute path");

    let profile = profile_with_grants(&root, &[write_grant(&base.join("project.git"))]);

    let at = |path: &str| access_in(&profile, &root, base.join("project.git").join(path).as_path());
    assert_eq!(at("objects/ab/cd"), (true, true));
    assert_eq!(at("config"), (true, false));
    assert_eq!(at("hooks/pre-commit"), (true, false));
}

#[test]
fn granted_repository_keeps_config_and_hooks_read_only() {
    let (_dir, repo, root) = repo_with_subfolder();

    // The repository folder alone: its `.git` stays protected as a whole, which is what
    // the sandbox does for any writable folder without an entry for `.git`.
    let profile = profile_with_grants(&root, &[write_grant(&repo)]);
    let at = |path: &str| access_in(&profile, &root, repo.join(path).as_path());
    assert_eq!(at("README.md"), (true, true));
    assert_eq!(at(".git/config"), (true, false));
    assert_eq!(at(".git/hooks/pre-commit"), (true, false));
    assert_eq!(at(".git/objects/ab/cd"), (true, false));

    // The repository and its git directory: git can commit, and still not plant a hook.
    let profile = profile_with_grants(
        &root,
        &[write_grant(&repo), write_grant(&repo.join(".git"))],
    );
    let at = |path: &str| access_in(&profile, &root, repo.join(path).as_path());
    assert_eq!(at("README.md"), (true, true));
    assert_eq!(at(".git/objects/ab/cd"), (true, true));
    assert_eq!(at(".git/refs/heads/main"), (true, true));
    assert_eq!(at(".git/config"), (true, false));
    assert_eq!(at(".git/hooks/pre-commit"), (true, false));
}

#[test]
fn explicit_grant_on_git_config_wins() {
    let (_dir, repo, root) = repo_with_subfolder();
    let grants = [
        write_grant(&repo.join(".git")),
        write_grant(&repo.join(".git/config")),
    ];

    assert_eq!(
        git_read_only_entries(&grants),
        vec![read(
            AbsolutePathBuf::from_absolute_path(repo.join(".git/hooks")).expect("absolute path")
        )]
    );
    let profile = profile_with_grants(&root, &grants);
    let at = |path: &str| access_in(&profile, &root, repo.join(path).as_path());
    assert_eq!(at(".git/config"), (true, true));
    assert_eq!(at(".git/hooks/pre-commit"), (true, false));

    // Also when the read-only entry is already in force and the grant comes later.
    let (mut policy, network) = profile_with_grants(&root, &[write_grant(&repo.join(".git"))])
        .to_runtime_permissions();
    policy.entries.push(write_grant(&repo.join(".git/config")));
    let profile = PermissionProfile::from_runtime_permissions(&policy, network);
    assert_eq!(
        access_in(&profile, &root, repo.join(".git/config").as_path()),
        (true, true)
    );
}

#[test]
fn grants_that_are_not_git_directories_add_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    std::fs::create_dir_all(base.join("plain/hooks")).expect("plain");
    std::fs::write(base.join("plain/config"), "").expect("config");
    let read_only = FileSystemSandboxEntry::new(
        AbsolutePathBuf::from_absolute_path(base.join("plain"))
            .expect("absolute path")
            .into(),
        FileSystemAccessMode::Read,
    );

    assert_eq!(git_read_only_entries(&[write_grant(&base.join("plain"))]), Vec::new());
    assert_eq!(git_read_only_entries(&[read_only]), Vec::new());
}

#[test]
fn git_dir_above_the_launch_directory_is_found() {
    let (_dir, repo, root) = repo_with_subfolder();
    std::fs::create_dir_all(repo.join("sub/deeper")).expect("deeper");

    let expected = OutsideGitDir {
        git_dirs: vec![AbsolutePathBuf::from_absolute_path(repo.join(".git")).expect("absolute")],
        worktree_root: Some(AbsolutePathBuf::from_absolute_path(&repo).expect("absolute")),
    };
    assert_eq!(find_outside_git_dir(root.as_path()), Some(expected.clone()));
    assert_eq!(
        find_outside_git_dir(repo.join("sub/deeper").as_path()),
        Some(expected)
    );
}

#[test]
fn git_dir_in_the_launch_directory_is_not_outside() {
    let (_dir, repo, _root) = repo_with_subfolder();
    // A repository of its own inside the outer one: the nearest `.git` counts.
    make_git_dir(&repo.join("sub/.git"));

    assert_eq!(find_outside_git_dir(repo.as_path()), None);
    assert_eq!(find_outside_git_dir(repo.join("sub").as_path()), None);
}

#[test]
fn folder_without_a_repository_has_no_git_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    std::fs::create_dir_all(base.join("a/b")).expect("folders");
    // Only meaningful when the temporary folder is not itself inside a repository.
    if base.ancestors().any(|dir| dir.join(".git").exists()) {
        return;
    }

    assert_eq!(find_outside_git_dir(base.join("a/b").as_path()), None);
}

#[test]
fn linked_worktree_resolves_gitdir_and_commondir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    let main_git = base.join("main/.git");
    make_git_dir(&main_git);
    let worktree_git = main_git.join("worktrees/wt");
    std::fs::create_dir_all(&worktree_git).expect("worktree git dir");
    std::fs::write(worktree_git.join("HEAD"), "ref: refs/heads/wt\n").expect("HEAD");
    std::fs::write(worktree_git.join("commondir"), "../..\n").expect("commondir");
    let worktree = base.join("wt");
    std::fs::create_dir_all(worktree.join("sub")).expect("worktree");
    std::fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", worktree_git.display()),
    )
    .expect(".git file");
    let main_git = AbsolutePathBuf::from_absolute_path(&main_git).expect("absolute");

    // Started at the top of the worktree: the common directory holds the worktree's own.
    assert_eq!(
        find_outside_git_dir(&worktree),
        Some(OutsideGitDir {
            git_dirs: vec![main_git.clone()],
            worktree_root: None,
        })
    );
    // Started in a subfolder of it.
    assert_eq!(
        find_outside_git_dir(&worktree.join("sub")),
        Some(OutsideGitDir {
            git_dirs: vec![main_git],
            worktree_root: Some(AbsolutePathBuf::from_absolute_path(&worktree).expect("absolute")),
        })
    );
}

#[test]
fn submodule_resolves_a_relative_gitdir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    make_git_dir(&base.join("super/.git"));
    let module_git = base.join("super/.git/modules/lib");
    make_git_dir(&module_git);
    std::fs::create_dir_all(base.join("super/lib")).expect("submodule");
    std::fs::write(base.join("super/lib/.git"), "gitdir: ../.git/modules/lib\n").expect(".git");

    assert_eq!(
        find_outside_git_dir(&base.join("super/lib")),
        Some(OutsideGitDir {
            git_dirs: vec![AbsolutePathBuf::from_absolute_path(&module_git).expect("absolute")],
            worktree_root: None,
        })
    );
}

#[test]
fn git_file_that_points_at_something_else_is_ignored() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    std::fs::create_dir_all(base.join("secrets")).expect("secrets");
    std::fs::create_dir_all(base.join("work")).expect("work");
    std::fs::write(
        base.join("work/.git"),
        format!("gitdir: {}\n", base.join("secrets").display()),
    )
    .expect(".git file");

    assert_eq!(find_outside_git_dir(&base.join("work")), None);
    std::fs::write(base.join("work/.git"), "not a pointer\n").expect(".git file");
    assert_eq!(find_outside_git_dir(&base.join("work")), None);
}

#[test]
fn approving_the_git_dir_lets_git_commit_but_not_plant_hooks() {
    let (_dir, repo, root) = repo_with_subfolder();
    std::fs::write(repo.join("README.md"), "").expect("readme");
    let found = find_outside_git_dir(root.as_path()).expect("git dir above");

    // "Yes": the git directory, and reading the rest of the repository.
    let profile = profile_with_grants(&root, &found.grant(/*read_worktree*/ true));
    let at = |path: &str| access_in(&profile, &root, repo.join(path).as_path());
    assert_eq!(at(".git/objects/ab/cd"), (true, true));
    assert_eq!(at(".git/index"), (true, true));
    assert_eq!(at(".git/config"), (true, false));
    assert_eq!(at(".git/hooks/pre-commit"), (true, false));
    assert_eq!(at("README.md"), (true, false));
    assert_eq!(at("sub/a.rs"), (true, true));

    // "Git directory only".
    let profile = profile_with_grants(&root, &found.grant(/*read_worktree*/ false));
    let at = |path: &str| access_in(&profile, &root, repo.join(path).as_path());
    assert_eq!(at(".git/objects/ab/cd"), (true, true));
    assert_eq!(at(".git/config"), (true, false));
    assert_eq!(at("README.md"), (false, false));

    // "No": as before.
    let profile = profile_with_grants(&root, &[]);
    let at = |path: &str| access_in(&profile, &root, repo.join(path).as_path());
    assert_eq!(at(".git/objects/ab/cd"), (false, false));
    assert_eq!(at("README.md"), (false, false));
}

#[test]
fn git_config_files_are_readable_and_nothing_else_in_their_folder() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().canonicalize().expect("canonical");
    std::fs::write(home.join(".gitconfig"), "[user]\n\tname = x\n").expect("config");
    std::fs::write(home.join(".netrc"), "").expect("netrc");
    let root = abs("/work/project");
    let config = AbsolutePathBuf::from_absolute_path(home.join(".gitconfig")).expect("absolute");

    let confined = |allow_outside_reads| {
        CwdConfinement::new(vec![root.clone()], Vec::new(), allow_outside_reads, false)
            .expect("confined")
            .with_git_config_read_roots(vec![config.clone()])
            .apply(&PermissionProfile::workspace_write(), None)
    };
    let profile = confined(false);
    let at = |path: &str| access_in(&profile, &root, home.join(path).as_path());
    assert_eq!(at(".gitconfig"), (true, false));
    assert_eq!(at(".netrc"), (false, false));

    // Without the files the profile is what it was before they existed as a default.
    let without = CwdConfinement::new(vec![root.clone()], Vec::new(), false, false)
        .expect("confined")
        .apply(&PermissionProfile::workspace_write(), None);
    assert_eq!(
        access_in(&without, &root, home.join(".gitconfig").as_path()),
        (false, false)
    );
    // With outside reads allowed everything is readable anyway and no entry is added.
    assert_eq!(
        confined(true),
        CwdConfinement::new(vec![root.clone()], Vec::new(), true, false)
            .expect("confined")
            .apply(&PermissionProfile::workspace_write(), None)
    );
}

// boa-codex: repository discovery for the git remote broker.

#[test]
fn repository_is_found_from_a_subfolder() {
    let (_dir, repo, root) = repo_with_subfolder();

    assert_eq!(
        find_git_repository(root.as_path()),
        Some(GitRepository {
            worktree_top: repo.clone(),
            git_dir: repo.join(".git"),
            common_dir: repo.join(".git"),
        })
    );
}

#[test]
fn repository_of_a_linked_worktree_has_a_common_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    let main_git = base.join("main/.git");
    make_git_dir(&main_git);
    let worktree_git = main_git.join("worktrees/wt");
    std::fs::create_dir_all(&worktree_git).expect("worktree git dir");
    std::fs::write(worktree_git.join("HEAD"), "ref: refs/heads/wt\n").expect("HEAD");
    std::fs::write(worktree_git.join("commondir"), "../..\n").expect("commondir");
    let worktree = base.join("wt");
    std::fs::create_dir_all(worktree.join("sub")).expect("worktree");
    std::fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", worktree_git.display()),
    )
    .expect(".git file");

    assert_eq!(
        find_git_repository(&worktree.join("sub")),
        Some(GitRepository {
            worktree_top: worktree,
            git_dir: worktree_git,
            common_dir: main_git,
        })
    );
}

#[test]
fn folder_that_is_not_a_repository_is_not_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    // A repository above, and below it a `.git` that is not a git directory: the search
    // stops there instead of answering with the repository further up.
    make_git_dir(&base.join(".git"));
    std::fs::create_dir_all(base.join("inner/.git")).expect("empty .git");
    assert_eq!(find_git_repository(&base.join("inner")), None);

    // A `.git` file that points nowhere.
    std::fs::create_dir_all(base.join("dangling")).expect("dangling");
    std::fs::write(base.join("dangling/.git"), "gitdir: ../missing\n").expect(".git file");
    assert_eq!(find_git_repository(&base.join("dangling")), None);
}

#[cfg(unix)]
#[test]
fn symlinked_git_dir_is_not_followed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    make_git_dir(&base.join("elsewhere/.git"));
    std::fs::create_dir_all(base.join("work")).expect("work");
    std::os::unix::fs::symlink(base.join("elsewhere/.git"), base.join("work/.git")).expect("link");

    assert_eq!(find_git_repository(&base.join("work")), None);
}
