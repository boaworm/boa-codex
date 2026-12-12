use super::*;
use crate::memory_version::MemoryVersion;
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

/// A profile that reads everything and writes `granted` in each workspace root.
fn profile_granting_a_subfolder_of_the_workspace_roots() -> PermissionProfile {
    let policy = FileSystemSandboxPolicy::restricted(vec![
        special(FileSystemSpecialPath::Root),
        FileSystemSandboxEntry::new(
            FileSystemPath::Special {
                value: FileSystemSpecialPath::project_roots(Some("granted".to_string())),
            },
            FileSystemAccessMode::Write,
        ),
    ]);
    PermissionProfile::from_runtime_permissions(&policy, NetworkSandboxPolicy::Restricted)
}

/// boa-codex: a command started in a subfolder of the launch directory, with a profile
/// that grants relative to the workspace root, gets the grant where it runs.
#[test]
fn workspace_roots_inside_the_confinement_are_bound_where_asked() {
    let profile = profile_granting_a_subfolder_of_the_workspace_roots();
    let command_cwd = abs("/work/project/command-cwd");

    let bound = confinement(false).apply(&profile, Some(std::slice::from_ref(&command_cwd)));
    assert_eq!(
        access(&bound, "/work/project/command-cwd/granted/child.txt"),
        (true, true)
    );
    assert_eq!(
        access(&bound, "/work/project/command-cwd/sibling.txt"),
        (true, false)
    );
    assert_eq!(
        access(&bound, "/work/project/granted/parent.txt"),
        (true, false)
    );
    // Reading everything was not part of the bargain.
    assert_eq!(access(&bound, "/work/other/a.rs"), (false, false));

    // Without a binding the entry refers to the launch directory, as before.
    let unbound = confinement(false).apply(&profile, None);
    assert_eq!(
        access(&unbound, "/work/project/granted/parent.txt"),
        (true, true)
    );
    assert_eq!(
        access(&unbound, "/work/project/command-cwd/granted/child.txt"),
        (true, false)
    );
}

/// boa-codex: binding `:workspace_roots` cannot carry a grant out of the confinement.
#[test]
fn workspace_roots_outside_the_confinement_get_nothing() {
    let profile = profile_granting_a_subfolder_of_the_workspace_roots();
    let outside = abs("/work/other");

    let bound = confinement(false).apply(&profile, Some(std::slice::from_ref(&outside)));
    assert_eq!(access(&bound, "/work/other/granted/x"), (false, false));
    assert_eq!(access(&bound, "/work/other/a.rs"), (false, false));
    assert_eq!(access(&bound, "/work/project/granted/x"), (true, false));

    // The same for a profile that writes its whole workspace root.
    let bound = confinement(false).apply(
        &PermissionProfile::workspace_write(),
        Some(std::slice::from_ref(&outside)),
    );
    assert_eq!(access(&bound, "/work/other/a.rs"), (false, false));

    // A root given through `..` is where it resolves to.
    let escaped = abs("/work/project/../other");
    let bound = confinement(false).apply(&profile, Some(std::slice::from_ref(&escaped)));
    assert_eq!(access(&bound, "/work/other/granted/x"), (false, false));
}

/// boa-codex: a working directory outside the roots is refused before a command starts.
#[test]
fn working_directories_outside_the_roots_are_not_allowed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    std::fs::create_dir_all(base.join("launch/sub")).expect("sub");
    std::fs::create_dir_all(base.join("sibling")).expect("sibling");
    #[cfg(unix)]
    std::os::unix::fs::symlink(base.join("sibling"), base.join("launch/link")).expect("symlink");
    let at = |path: &str| AbsolutePathBuf::from_absolute_path(base.join(path)).expect("absolute");
    let confined = |allow_outside_reads| {
        CwdConfinement::new(vec![at("launch")], Vec::new(), allow_outside_reads, false)
            .expect("confined")
    };

    assert!(confined(false).allows_cwd(&at("launch")));
    assert!(confined(false).allows_cwd(&at("launch/sub")));
    // Not there yet: judged by its name.
    assert!(confined(false).allows_cwd(&at("launch/missing")));
    assert!(!confined(false).allows_cwd(&at("sibling")));
    assert!(!confined(false).allows_cwd(&at("launch/../sibling")));
    assert!(!confined(false).allows_cwd(&at("launch-not")));
    #[cfg(unix)]
    assert!(!confined(false).allows_cwd(&at("launch/link")));
    // With outside reads allowed the command can read its working directory anywhere.
    assert!(confined(true).allows_cwd(&at("sibling")));
}

/// boa-codex: `sessions` and `history.jsonl` are written by the first turn. The profile
/// must not depend on whether that has happened yet.
#[test]
fn secrets_in_codex_home_are_hidden_before_they_exist() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().canonicalize().expect("canonical");
    // Codex's own executable is a runtime root too; nothing is denied below a file.
    let exe = home.join("bin-codex");
    std::fs::write(&exe, "").expect("exe");
    let exe = AbsolutePathBuf::from_absolute_path(exe).expect("absolute path");
    let home = AbsolutePathBuf::from_absolute_path(home).expect("absolute path");
    let root = abs("/work/project");
    let confinement = CwdConfinement::new(
        vec![root.clone()],
        vec![home.clone(), exe.clone()],
        false,
        false,
    )
    .expect("confined");

    let before = confinement.apply(&PermissionProfile::workspace_write(), None);
    let at = |path: &str| access_in(&before, &root, home.join(path).as_path());
    assert_eq!(at("config.toml"), (true, false));
    for secret in CODEX_HOME_SECRETS {
        assert_eq!(at(secret), (false, false), "{secret}");
    }
    // A database is hidden together with the sidecars that hold its newest pages.
    assert_eq!(at("state_5.sqlite-wal"), (false, false));
    assert_eq!(at("state_5.sqlite-shm"), (false, false));
    assert_eq!(at("thread_history_1.sqlite-wal"), (false, false));
    assert_eq!(at("sessions/2026/rollout.jsonl"), (false, false));
    assert_eq!(access_in(&before, &root, exe.as_path()), (true, false));
    let denied_below_exe = before
        .file_system_sandbox_policy()
        .entries
        .iter()
        .any(|entry| {
            matches!(&entry.path, FileSystemPath::Path { path }
                if path.to_abs_path().is_ok_and(|path| {
                    path != exe && path.as_path().starts_with(exe.as_path())
                }))
        });
    assert!(!denied_below_exe);

    std::fs::create_dir_all(home.join("sessions/2026")).expect("sessions");
    std::fs::write(home.join("history.jsonl"), "").expect("history");
    std::fs::write(home.join("auth.json"), "{}").expect("auth");
    let after = confinement.apply(&PermissionProfile::workspace_write(), None);
    assert_eq!(before, after);
}

/// boa-codex: Codex started in its own home. The read entry for the Codex home must not
/// stand in for the launch directory's write entry.
#[test]
fn launch_directory_that_is_the_codex_home_keeps_its_access() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().canonicalize().expect("canonical");
    std::fs::write(home.join("auth.json"), "{}").expect("auth");
    let home = AbsolutePathBuf::from_absolute_path(home).expect("absolute path");
    let confinement = CwdConfinement::new(vec![home.clone()], vec![home.clone()], false, false)
        .expect("confined");

    for profile in [
        PermissionProfile::Disabled,
        PermissionProfile::workspace_write(),
    ] {
        let profile = confinement.apply(&profile, None);
        let at = |path: &str| access_in(&profile, &home, home.join(path).as_path());
        assert_eq!(at("notes.txt"), (true, true));
        assert_eq!(at("sub/notes.txt"), (true, true));
        // The secrets stay hidden, existing or not, although the folder is writable.
        assert_eq!(at("auth.json"), (false, false));
        assert_eq!(at(".env"), (false, false));
        assert_eq!(at("history.jsonl"), (false, false));
        assert_eq!(at("sessions/2026/rollout.jsonl"), (false, false));
        // Applying it again keeps the write entry.
        assert_eq!(confinement.apply(&profile, None), profile);
    }

    // A profile that may only read the launch directory still only reads it.
    let profile = confinement.apply(&PermissionProfile::read_only(), None);
    let at = |path: &str| access_in(&profile, &home, home.join(path).as_path());
    assert_eq!(at("notes.txt"), (true, false));
    assert_eq!(at("auth.json"), (false, false));
}

/// boa-codex: what git executes is read-only before it exists, so it cannot be created.
#[test]
fn missing_git_config_and_hooks_cannot_be_created() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical");
    std::fs::create_dir_all(root.join(".git/objects")).expect("objects");
    std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").expect("HEAD");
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
        assert_eq!(at(".git/config.worktree"), (true, false));
        assert_eq!(at(".git/hooks"), (true, false));
        assert_eq!(at(".git/hooks/pre-commit"), (true, false));
        // The two names that say which folder git reads `config` and `hooks` from.
        assert_eq!(at(".git/commondir"), (true, false));
        assert_eq!(at(".git/gitdir"), (true, false));
        // Applying it again changes nothing.
        assert_eq!(confinement.apply(&profile, None), profile);
    }
}

/// boa-codex: without a `.git` directory there is nothing to protect, and `git init` has
/// to be able to create one. A `.git` file (linked worktree, submodule) is the pointer to the
/// git directory: read-only, and without the write entry that makes a `.git` directory usable.
#[test]
fn launch_directory_without_a_git_directory_gets_no_git_entries() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    std::fs::create_dir_all(base.join("plain")).expect("plain");
    std::fs::create_dir_all(base.join("linked")).expect("linked");
    std::fs::write(base.join("linked/.git"), "gitdir: /elsewhere\n").expect(".git file");

    for (name, access) in [
        ("plain", FileSystemAccessMode::Write),
        ("linked", FileSystemAccessMode::Read),
    ] {
        let root = AbsolutePathBuf::from_absolute_path(base.join(name)).expect("absolute path");
        let confinement =
            CwdConfinement::new(vec![root.clone()], Vec::new(), false, false).expect("confined");
        let profile = confinement.apply(&PermissionProfile::workspace_write(), None);
        let below_git = profile
            .file_system_sandbox_policy()
            .entries
            .iter()
            .filter(|entry| {
                matches!(&entry.path, FileSystemPath::Path { path }
                    if path.to_abs_path().is_ok_and(|path| {
                        path.as_path().starts_with(root.join(".git").as_path())
                    }))
            })
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            below_git,
            vec![FileSystemSandboxEntry::new(
                root.join(".git").into(),
                access
            )],
            "{name}"
        );
        let at = |path: &str| access_in(&profile, &root, root.join(path).as_path());
        assert_eq!(at(".git"), (true, access == FileSystemAccessMode::Write), "{name}");
        assert_eq!(at("a.rs"), (true, true), "{name}");
        // Applying it again changes nothing.
        assert_eq!(confinement.apply(&profile, None), profile, "{name}");
    }
}

/// boa-codex: `.git/commondir` and `.git/gitdir` say which folder git reads its configuration
/// and hooks from, so they are protected with `config` and `hooks`, existing or not: the
/// reproduction plants `evil/config` plus `../evil` in `.git/commondir`, and git then runs what
/// `evil` says without a prompt.
#[test]
fn git_dir_and_commondir_cannot_be_redirected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical");
    std::fs::create_dir_all(root.join(".git/objects/pack")).expect("objects");
    std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").expect("HEAD");
    std::fs::write(root.join(".git/commondir"), "../evil\n").expect("commondir");
    let root = AbsolutePathBuf::from_absolute_path(root).expect("absolute path");
    let confinement =
        CwdConfinement::new(vec![root.clone()], Vec::new(), false, false).expect("confined");

    let profile = confinement.apply(&PermissionProfile::workspace_write(), None);
    let at = |path: &str| access_in(&profile, &root, root.join(path).as_path());
    assert_eq!(at(".git/objects/pack/x.idx"), (true, true));
    assert_eq!(at(".git/HEAD"), (true, true));
    for name in ["commondir", "gitdir", "config", "config.worktree", "hooks"] {
        assert_eq!(at(&format!(".git/{name}")), (true, false), "{name}");
        assert_eq!(at(&format!(".git/{name}/sub")), (true, false), "{name}");
    }
    // The folder a `commondir` is pointed at is outside the protected set, so writing what it
    // names still asks; the escape was that it did not have to.
    assert_eq!(at("evil/config"), (true, true));
}

/// The git directories a repository names below its own `.git`: `worktrees/<name>` for a
/// linked worktree and `modules/<name>` for a submodule. Their `config`, `hooks`, `commondir`
/// and `gitdir` are read-only where they exist; a name that is not there yet is not protected,
/// because masking it would keep `git worktree add` and `git submodule update --init` from
/// creating the folder it goes in.
#[test]
fn nested_git_dirs_keep_their_config_and_hooks() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical");
    make_git_dir(&root.join(".git"));
    make_git_dir(&root.join(".git/modules/lib"));
    let worktree_git = root.join(".git/worktrees/wt");
    std::fs::create_dir_all(&worktree_git).expect("worktree git dir");
    std::fs::write(worktree_git.join("HEAD"), "ref: refs/heads/wt\n").expect("HEAD");
    std::fs::write(worktree_git.join("commondir"), "../..\n").expect("commondir");
    std::fs::write(worktree_git.join("config.worktree"), "[core]\n").expect("config.worktree");
    let root = AbsolutePathBuf::from_absolute_path(root).expect("absolute path");
    let confinement =
        CwdConfinement::new(vec![root.clone()], Vec::new(), false, false).expect("confined");

    let profile = confinement.apply(&PermissionProfile::workspace_write(), None);
    let at = |path: &str| access_in(&profile, &root, root.join(path).as_path());
    assert_eq!(at(".git/modules/lib/config"), (true, false));
    assert_eq!(at(".git/modules/lib/hooks/pre-commit"), (true, false));
    assert_eq!(at(".git/modules/lib/HEAD"), (true, true));
    assert_eq!(at(".git/worktrees/wt/commondir"), (true, false));
    assert_eq!(at(".git/worktrees/wt/config.worktree"), (true, false));
    // A folder git has not been told about yet stays creatable.
    assert_eq!(at(".git/worktrees/new/HEAD"), (true, true));
    assert_eq!(at(".git/modules/other/config"), (true, true));
    // Applying it again changes nothing.
    assert_eq!(confinement.apply(&profile, None), profile);
}

/// A `.git` pointer file names the git directory a folder is run against, so it is protected
/// with the names inside a git directory: `gitdir: ./evilgit` would otherwise move `config`
/// and `hooks` out of the protected set in one write. The pointer files found here are the ones
/// the repository names: by the `gitdir` file of a linked worktree's git directory, and by
/// `core.worktree` in a submodule's.
#[test]
fn worktree_and_submodule_pointer_files_are_read_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical");
    make_git_dir(&root.join(".git"));
    let module_git = root.join(".git/modules/lib");
    make_git_dir(&module_git);
    std::fs::create_dir_all(root.join("lib")).expect("submodule");
    std::fs::write(
        root.join("lib/.git"),
        format!("gitdir: {}\n", module_git.display()),
    )
    .expect("submodule .git");
    std::fs::write(module_git.join("gitdir"), format!("{}/lib/.git\n", root.display()))
        .expect("module gitdir");
    let worktree_git = root.join(".git/worktrees/wt");
    std::fs::create_dir_all(&worktree_git).expect("worktree git dir");
    std::fs::create_dir_all(root.join("wt")).expect("worktree");
    std::fs::write(
        root.join("wt/.git"),
        format!("gitdir: {}\n", worktree_git.display()),
    )
    .expect("worktree .git");
    std::fs::write(worktree_git.join("gitdir"), format!("{}/wt/.git\n", root.display()))
        .expect("worktree gitdir");
    // A submodule as git itself lays it out: no `gitdir` in its git directory, its folder named
    // by `core.worktree` in that git directory's config, relative to the git directory.
    let real_module_git = root.join(".git/modules/real");
    make_git_dir(&real_module_git);
    std::fs::write(
        real_module_git.join("config"),
        "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = ../../../real\n",
    )
    .expect("submodule config");
    std::fs::create_dir_all(root.join("real")).expect("real submodule");
    std::fs::write(root.join("real/.git"), "gitdir: ../.git/modules/real\n")
        .expect("real submodule .git");
    // A pointer out of the launch directory is not this confinement's to protect, and one that
    // is not a file at all is not protected either.
    std::fs::create_dir_all(root.join(".git/modules/elsewhere")).expect("module");
    std::fs::write(
        root.join(".git/modules/elsewhere/gitdir"),
        "/elsewhere/.git\n",
    )
    .expect("outside gitdir");
    let root = AbsolutePathBuf::from_absolute_path(root).expect("absolute path");
    let confinement =
        CwdConfinement::new(vec![root.clone()], Vec::new(), false, false).expect("confined");

    let profile = confinement.apply(&PermissionProfile::workspace_write(), None);
    let at = |path: &str| access_in(&profile, &root, root.join(path).as_path());
    assert_eq!(at("lib/.git"), (true, false));
    assert_eq!(at("wt/.git"), (true, false));
    assert_eq!(at("real/.git"), (true, false));
    assert_eq!(at("lib/a.rs"), (true, true));
    // Applying it again changes nothing.
    assert_eq!(confinement.apply(&profile, None), profile);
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

/// boa-codex: a granted git directory without `hooks` or `config.worktree` must not get
/// them from a confined command.
#[test]
fn granted_git_dir_protects_what_does_not_exist_yet() {
    let (_dir, repo, root) = repo_with_subfolder();
    std::fs::remove_dir(repo.join(".git/hooks")).expect("remove hooks");
    std::fs::remove_file(repo.join(".git/config")).expect("remove config");

    for grant in [repo.join(".git"), repo.clone()] {
        let grants = [write_grant(&grant), write_grant(&repo.join(".git"))];
        let profile = profile_with_grants(&root, &grants);
        let at = |path: &str| access_in(&profile, &root, repo.join(path).as_path());
        assert_eq!(at(".git/objects/ab/cd"), (true, true));
        assert_eq!(at(".git/config"), (true, false));
        assert_eq!(at(".git/config.worktree"), (true, false));
        assert_eq!(at(".git/hooks"), (true, false));
        assert_eq!(at(".git/hooks/pre-commit"), (true, false));
    }

    // An explicit grant on exactly `config.worktree` wins, like one on `config`.
    let grants = [
        write_grant(&repo.join(".git")),
        write_grant(&repo.join(".git/config.worktree")),
    ];
    let profile = profile_with_grants(&root, &grants);
    let at = |path: &str| access_in(&profile, &root, repo.join(path).as_path());
    assert_eq!(at(".git/config.worktree"), (true, true));
    assert_eq!(at(".git/config"), (true, false));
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
        vec![
            read(
                AbsolutePathBuf::from_absolute_path(repo.join(".git/config.worktree"))
                    .expect("absolute path")
            ),
            read(
                AbsolutePathBuf::from_absolute_path(repo.join(".git/hooks"))
                    .expect("absolute path")
            ),
            read(
                AbsolutePathBuf::from_absolute_path(repo.join(".git/commondir"))
                    .expect("absolute path")
            ),
            read(
                AbsolutePathBuf::from_absolute_path(repo.join(".git/gitdir"))
                    .expect("absolute path")
            ),
        ]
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

#[test]
fn the_whole_folder_is_the_directory_a_requested_file_is_in() {
    let home = tempfile::tempdir().expect("home");
    let home_path = home.path().canonicalize().expect("canonical home");
    let cache = home_path.join(".aws").join("cli").join("cache");
    std::fs::create_dir_all(&cache).expect("cache dir");
    let abs = |path: std::path::PathBuf| AbsolutePathBuf::from_absolute_path(path).expect("absolute");
    let folder = |path: std::path::PathBuf| {
        folder_grant_with_home(&abs(path), Some(home_path.clone()))
            .map(|folder| folder.as_path().to_path_buf())
    };

    // A file, existing or not: the directory it is in.
    assert_eq!(folder(cache.join("b8f8.json")), Some(cache.clone()));
    // A directory is what it is; there is no wider answer for it.
    assert_eq!(folder(cache.clone()), None);
    // Never the home directory or anything above it.
    assert_eq!(folder(home_path.join(".netrc")), None);
    assert_eq!(folder(home_path.clone()), None);
    // Never a folder directly below the root.
    assert_eq!(
        folder_grant_with_home(&abs(std::path::PathBuf::from("/etc/hosts")), /*home*/ None),
        None
    );
}

#[test]
fn the_whole_folder_of_a_uri_follows_the_same_limits() {
    let folder = |path: &str, home: Option<&str>| {
        folder_grant_uri_with_home(
            &PathUri::parse(&format!("file://{path}")).expect("uri"),
            home.map(std::path::PathBuf::from),
        )
        .map(|folder| folder.to_path_buf())
    };

    // A target that does not exist yet still has a folder: this is the patch case, where
    // creating the name is what needs the folder.
    assert_eq!(
        folder("/home/user/src/app/main.rs", Some("/home/user")),
        Some(std::path::PathBuf::from("/home/user/src/app"))
    );
    // Never the home directory or anything above it.
    assert_eq!(folder("/home/user/.zlogin", Some("/home/user")), None);
    assert_eq!(folder("/home/user", Some("/home/user")), None);
    assert_eq!(
        folder("/home/user/.zlogin", None),
        Some(std::path::PathBuf::from("/home/user"))
    );
    // Never a folder directly below the root.
    assert_eq!(folder("/tmp/new.txt", None), None);

    // A patch target and a command's request agree on what the folder of a file is.
    let dir = tempfile::tempdir().expect("dir");
    let target = abs(
        dir.path()
            .join("a")
            .join("b")
            .join("c.txt")
            .to_string_lossy()
            .as_ref(),
    );
    assert_eq!(
        folder_grant_uri(&PathUri::from_abs_path(&target)).map(|folder| folder.to_path_buf()),
        folder_grant(&target).map(|folder| folder.to_path_buf())
    );
}

#[test]
fn folder_grants_widen_every_entry_or_none() {
    let dir = tempfile::tempdir().expect("dir");
    let root = dir.path().canonicalize().expect("canonical");
    std::fs::create_dir_all(root.join("a/cache")).expect("dirs");
    let abs = |path: std::path::PathBuf| AbsolutePathBuf::from_absolute_path(path).expect("absolute");
    let files = FileSystemPermissions::from_read_write_roots(
        Some(vec![abs(root.join("a/cache/one.json"))]),
        Some(vec![
            abs(root.join("a/cache/two.json")),
            abs(root.join("a/cache/three.json")),
        ]),
    );
    assert_eq!(
        folder_grants(&files),
        Some(FileSystemPermissions::from_read_write_roots(
            Some(vec![abs(root.join("a/cache"))]),
            Some(vec![abs(root.join("a/cache"))]),
        ))
    );
    // One entry that is a directory: no folder answer for the request as a whole.
    let mixed = FileSystemPermissions::from_read_write_roots(
        Some(vec![abs(root.join("a/cache/one.json")), abs(root.join("a/cache"))]),
        /*write*/ None,
    );
    assert_eq!(folder_grants(&mixed), None);
}

/// boa-codex: a Codex home reached through a symlink. A denial written only at the name
/// the secret was built from is missed by anything that matches the location the name
/// opens, which is what a sandbox enforces a read grant at; then `auth.json` reads as
/// allowed while the profile looks denied. Both locations are denied.
#[cfg(unix)]
#[test]
fn secrets_behind_a_symlinked_codex_home_are_denied_at_both_locations() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    let real_home = base.join("real-home");
    std::fs::create_dir_all(real_home.join("sessions")).expect("sessions");
    std::fs::write(real_home.join("auth.json"), "{}").expect("auth");
    let link = base.join("codex-home");
    std::os::unix::fs::symlink(&real_home, &link).expect("symlinked codex home");
    let link = AbsolutePathBuf::from_absolute_path(&link).expect("absolute path");
    let real_home = AbsolutePathBuf::from_absolute_path(real_home).expect("absolute path");
    let root = abs("/work/project");
    let confinement =
        CwdConfinement::new(vec![root.clone()], vec![link.clone()], false, false)
            .expect("confined");

    let profile = confinement.apply(&PermissionProfile::workspace_write(), None);
    let denied_at = |path: &AbsolutePathBuf| {
        profile
            .file_system_sandbox_policy()
            .entries
            .iter()
            .any(|entry| {
                entry.access == FileSystemAccessMode::Deny
                    && matches!(&entry.path, FileSystemPath::Path { path: entry_path }
                        if entry_path.to_abs_path().is_ok_and(|entry_path| entry_path == *path))
            })
    };
    for name in CODEX_HOME_SECRETS {
        assert!(denied_at(&link.join(name)), "the name it was built from: {name}");
        assert!(denied_at(&real_home.join(name)), "the location it opens: {name}");
    }

    // The ordinary files of the home keep what the runtime root granted them; only the
    // secrets follow the link.
    assert_eq!(
        access_in(&profile, &root, link.join("config.toml").as_path()),
        (true, false)
    );
    // Confining the result again changes nothing, the extra denials included: a restored
    // session compares equal to the profile that was saved.
    assert_eq!(
        confinement.apply(&profile, None),
        profile,
        "the confinement is stable with the extra denials"
    );
}

/// boa-codex: the databases, the memories and the logs of the Codex home hold what the other
/// sessions said; the folder that holds the snapshot of this session stays readable, because
/// the sandboxed shell sources it.
#[test]
fn codex_home_databases_memories_and_logs_are_hidden() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().canonicalize().expect("canonical");
    let home = AbsolutePathBuf::from_absolute_path(home).expect("absolute path");
    let root = abs("/work/project");
    let confinement = CwdConfinement::new(vec![root.clone()], vec![home.clone()], false, false)
        .expect("confined");

    let profile = confinement.apply(&PermissionProfile::workspace_write(), None);
    let at = |path: &str| access_in(&profile, &root, home.join(path).as_path());

    for database in CODEX_HOME_DATABASES {
        assert_eq!(at(database), (false, false), "{database}");
        for suffix in DATABASE_SIDE_FILE_SUFFIXES {
            let side_file = format!("{database}{suffix}");
            assert_eq!(at(&side_file), (false, false), "{side_file}");
        }
    }
    assert_eq!(at("log/logs_2.sqlite"), (false, false));
    assert_eq!(at("log/codex-tui.log"), (false, false));
    assert_eq!(at("secrets/gateway_oauth.json"), (false, false));
    assert_eq!(at("memories/project/memory.md"), (false, false));
    assert_eq!(at("memories_v2/project/memory.md"), (false, false));

    // What a command needs from the Codex home stays readable.
    assert_eq!(at("config.toml"), (true, false));
    assert_eq!(at("skills/x/SKILL.md"), (true, false));
    assert_eq!(at("shell_snapshots/thread.1234.sh"), (true, false));
}

/// boa-codex: `allow_outside_reads` says "stop asking for reads". It does not say "read the
/// credentials and the other sessions": those stay denied with the flag on.
#[test]
fn secrets_stay_hidden_when_outside_reads_are_allowed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().canonicalize().expect("canonical");
    std::fs::create_dir_all(home.join("sessions")).expect("sessions");
    std::fs::write(home.join("auth.json"), "{}").expect("auth");
    let home = AbsolutePathBuf::from_absolute_path(home).expect("absolute path");
    let root = abs("/work/project");
    let confinement =
        CwdConfinement::new(vec![root.clone()], vec![home.clone()], true, false).expect("confined");

    let profile = confinement.apply(&PermissionProfile::workspace_write(), None);
    let at = |path: &str| access_in(&profile, &root, home.join(path).as_path());

    // The confinement is lifted: a file outside the launch directory reads without asking.
    assert_eq!(
        access_in(&profile, &root, abs("/etc/hosts").as_path()),
        (true, false)
    );
    assert_eq!(at("config.toml"), (true, false));

    assert_eq!(at("auth.json"), (false, false));
    assert_eq!(at("sessions/2026/rollout.jsonl"), (false, false));
    assert_eq!(at("state_5.sqlite"), (false, false));
    assert_eq!(at("state_5.sqlite-wal"), (false, false));
    assert_eq!(at("log/logs_2.sqlite"), (false, false));
    assert_eq!(at("secrets/gateway_oauth.json"), (false, false));
    assert_eq!(at("history.jsonl"), (false, false));

    // Applying the confinement to its own result changes nothing.
    assert_eq!(confinement.apply(&profile, None), profile);
}

/// boa-codex: the memory consolidation session runs with the memory folder of the Codex home
/// as its workspace root, so the home's denials stop at that folder. Everything else in the
/// home stays hidden from it, and the folder stays hidden from every other session (see
/// `codex_home_databases_memories_and_logs_are_hidden`).
#[test]
fn the_session_that_owns_the_memory_folder_can_write_it() {
    // The folders named here are the pipelines' roots, and they are on the secret list too.
    assert_eq!(
        MEMORY_FOLDERS.to_vec(),
        vec![
            MemoryVersion::V1.directory_name(),
            MemoryVersion::V2.directory_name()
        ]
    );
    for folder in MEMORY_FOLDERS {
        assert!(
            CODEX_HOME_SECRETS.contains(folder),
            "{folder} is hidden from a session that does not own it"
        );
    }

    for folder in ["memories", "memories_v2"] {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().canonicalize().expect("canonical");
        std::fs::create_dir_all(home.join(folder)).expect("memory folder");
        let home = AbsolutePathBuf::from_absolute_path(home).expect("absolute");
        let memory_root = home.join(folder);
        let confinement =
            CwdConfinement::new(vec![memory_root.clone()], vec![home.clone()], false, false)
                .expect("confined");

        let profile = confinement.apply(&PermissionProfile::workspace_write(), None);
        let at = |path: &str| access_in(&profile, &memory_root, memory_root.join(path).as_path());

        assert_eq!(at("proj/MEMORY.md"), (true, true), "{folder}");
        assert_eq!(
            at("rollout_summaries/2026-12-11-thread.md"),
            (true, true),
            "{folder}"
        );
        // The rest of the home is still none of its business.
        let outside = |path: &str| access_in(&profile, &memory_root, home.join(path).as_path());
        assert_eq!(outside("auth.json"), (false, false), "{folder}");
        assert_eq!(outside("state_5.sqlite"), (false, false), "{folder}");
        assert_eq!(
            outside("sessions/2026-12-11/rollout.jsonl"),
            (false, false),
            "{folder}"
        );
        assert_eq!(outside("log/codex-tui.log"), (false, false), "{folder}");
        assert_eq!(
            outside("secrets/gateway_oauth.json"),
            (false, false),
            "{folder}"
        );

        // Applying the confinement to its own result changes nothing.
        assert_eq!(confinement.apply(&profile, None), profile, "{folder}");
    }
}

/// boa-codex: a session launched anywhere else keeps the memory folder hidden. A writable root
/// for that folder in the session's own profile changes nothing: the confinement drops grants
/// outside the launch directories, and the denials of the home are added to every profile. The
/// memory worker is started inside the folder, which the test above covers.
#[test]
fn the_memory_folder_stays_hidden_from_a_session_rooted_elsewhere() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().canonicalize().expect("canonical");
    std::fs::create_dir_all(home.join("memories")).expect("memory folder");
    let home = AbsolutePathBuf::from_absolute_path(home).expect("absolute");
    let memory_root = home.join("memories");
    let project = abs("/work/project");
    let confinement = CwdConfinement::new(vec![project.clone()], vec![home.clone()], false, false)
        .expect("confined");
    let profile = PermissionProfile::workspace_write_with(
        std::slice::from_ref(&memory_root),
        NetworkSandboxPolicy::Restricted,
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    );

    let confined = confinement.apply(&profile, Some(std::slice::from_ref(&memory_root)));
    let at = |path: &str| access_in(&confined, &memory_root, memory_root.join(path).as_path());

    assert_eq!(at("proj/MEMORY.md"), (false, false));
    assert_eq!(at("raw_memories.md"), (false, false));
    assert_eq!(
        access_in(&confined, &memory_root, home.join("auth.json").as_path()),
        (false, false)
    );
    // What the profile grants stands on its own: this one may write only the memory folder it
    // was handed, so the launch directory reads and is not writable.
    assert_eq!(
        access_in(&confined, &project, project.join("a.rs").as_path()),
        (true, false)
    );
}

#[test]
fn installed_software_read_roots_hold_no_service_data() {
    let roots = toolchain_read_roots();
    for prefix in TOOLCHAIN_PACKAGE_PREFIXES {
        let prefix = std::path::PathBuf::from(prefix);
        for dir in TOOLCHAIN_PACKAGE_DIRS {
            assert!(
                roots.contains(&prefix.join(dir)),
                "{} holds the programs and libraries a command runs",
                prefix.join(dir).display()
            );
        }
        // The prefix itself, and the `var` and `etc` beside `bin`, hold the data and
        // configuration of the services these packages install.
        for broad in [prefix.clone(), prefix.join("var"), prefix.join("etc")] {
            assert!(
                !roots.contains(&broad),
                "reading {} by default is wider than installed software",
                broad.display()
            );
        }
    }
    if cfg!(target_os = "macos") {
        assert!(
            roots.contains(&std::path::PathBuf::from("/opt/homebrew/bin"))
                && roots.contains(&std::path::PathBuf::from("/usr/local/bin")),
            "the default read set must still hold the installed programs: {roots:?}"
        );
    }
}

#[test]
fn a_write_grant_never_opens_the_whole_machine() {
    use std::path::Path;
    let dirs = tempfile::tempdir().expect("dirs");
    let base = dirs.path().canonicalize().expect("canonical base");
    let home = base.join("Home");
    let work = home.join("src").join("project");
    std::fs::create_dir_all(home.join(".ssh")).expect("ssh dir");
    std::fs::create_dir_all(&work).expect("work dir");
    let home = home.to_path_buf();
    let roots = vec![work.clone()];
    let broad = |path: &Path| too_broad_write_target_with(path, Some(home.clone()), &roots);

    // The root itself, and any folder directly below it.
    assert!(broad(Path::new("/")));
    assert!(broad(Path::new("/tmp")));
    assert!(broad(Path::new("/users")));
    // The home directory, and anything above it.
    assert!(broad(&home));
    assert!(broad(&base));
    // A folder above the directory the session was launched in: approving it would open
    // every project beside it.
    assert!(broad(home.join("src").as_path()));
    // The launch directory itself is already writable; it is no permission to ask for.
    assert!(broad(&work));

    // The file the command wanted, and the folder it is in: one answer, a few files.
    assert!(!broad(home.join("src/project/a.rs").as_path()));
    assert!(!broad(home.join("src/project/sub").as_path()));
    assert!(!broad(home.join(".ssh/config").as_path()));
}

#[test]
fn a_broad_write_target_is_recognized_however_it_is_spelled() {
    use std::path::Path;
    // The comparison is made without case, because the file system may ignore case while
    // `$HOME` was spelled by a person: `/users/someone` is that person's home directory.
    assert!(too_broad_write_target_with(
        Path::new("/Users/Someone"),
        Some(std::path::PathBuf::from("/users/someone")),
        &[],
    ));
    assert!(too_broad_write_target_with(
        Path::new("/users/someone"),
        Some(std::path::PathBuf::from("/Users/Someone")),
        &[],
    ));
    // A folder above the home directory, deep enough that only the home rule catches it.
    assert!(too_broad_write_target_with(
        Path::new("/data/Users/Someone"),
        Some(std::path::PathBuf::from("/data/users/someone/src/project")),
        &[],
    ));
    // And a folder that is merely similar: not an ancestor of the home directory.
    assert!(!too_broad_write_target_with(
        Path::new("/users/someone_else"),
        Some(std::path::PathBuf::from("/Users/Someone")),
        &[],
    ));
    // A file in the home directory is the file the command wanted; it is not the home.
    assert!(!too_broad_write_target_with(
        Path::new("/users/someone/.ssh/id_ed25519"),
        Some(std::path::PathBuf::from("/Users/Someone")),
        &[],
    ));
    // `..` written out, and a folder named through a symbolic link, are the same place.
    let dirs = tempfile::tempdir().expect("dirs");
    let base = dirs.path().canonicalize().expect("canonical base");
    let home = base.join("Home");
    let elsewhere = base.join("elsewhere");
    std::fs::create_dir_all(home.join("src")).expect("dirs");
    std::fs::create_dir_all(&elsewhere).expect("dirs");
    std::os::unix::fs::symlink(&home, base.join("link")).expect("symlink");
    let home = home.to_path_buf();

    assert!(too_broad_write_target_with(
        &home.join("src").join(".."),
        Some(home.clone()),
        &[],
    ));
    assert!(too_broad_write_target_with(
        &base.join("link"),
        Some(home.clone()),
        &[],
    ));
    assert!(!too_broad_write_target_with(
        &base.join("link").join("src").join("a.rs"),
        Some(home),
        &[],
    ));
}
