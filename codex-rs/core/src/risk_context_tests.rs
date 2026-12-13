//! The classifier's view of the session: what git tracks, and what this session made.

use super::CreatedFiles;
use super::created_locally;
use super::launch_dir;
use super::list_tracked;
use super::opened_roots;
use super::risk_context;
use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemSandboxEntry;
use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

/// An absolute path, for policies and roots named as strings in these tests.
fn abs(path: &str) -> AbsolutePathBuf {
    AbsolutePathBuf::from_absolute_path(path).expect("absolute path")
}

/// Run one `git` command in `dir`, panicking with its output when it fails.
fn git<I, S>(dir: &Path, args: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let argv: Vec<OsString> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_os_string())
        .collect();
    let output = Command::new("git")
        .args(&argv)
        .current_dir(dir)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {argv:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The tracked set is what `git ls-files` prints next to the directory it ran in, so it has to
/// come back absolute, from the directory the command runs in and not from the repository root.
#[test]
fn tracked_paths_come_back_absolute_for_the_directory_asked_about() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();
    fs::create_dir(root.join("src")).expect("directory");
    fs::write(root.join("README.md"), "one\n").expect("write");
    fs::write(root.join("src/main.rs"), "two\n").expect("write");
    fs::write(root.join("src/untracked.rs"), "three\n").expect("write");
    git(root, &["init", "-q", "--initial-branch", "main"]);
    git(root, &["add", "README.md", "src/main.rs"]);

    let tracked = list_tracked(root);
    assert_eq!(
        tracked,
        [root.join("README.md"), root.join("src/main.rs")]
            .into_iter()
            .collect::<HashSet<PathBuf>>()
    );

    // From `src`, the listing names what is under `src`, resolved against `src`.
    let tracked = list_tracked(&root.join("src"));
    assert_eq!(
        tracked,
        [root.join("src/main.rs")]
            .into_iter()
            .collect::<HashSet<PathBuf>>()
    );
}

/// A directory git cannot answer for is not a repository with no files in it: the lookup says
/// nothing, and the classifier stays cautious.
#[test]
fn a_directory_that_is_not_a_repository_has_no_tracked_set() {
    let temp = TempDir::new().expect("tempdir");
    fs::write(temp.path().join("loose.txt"), "one\n").expect("write");
    assert!(list_tracked(temp.path()).is_empty());
}

/// A non-UTF-8 file name is still a tracked file: the listing is read as bytes.
#[test]
fn a_tracked_name_that_is_not_utf8_is_still_listed() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();
    let odd = OsString::from_vec(b"odd\xffname.txt".to_vec());
    fs::write(root.join(&odd), "one\n").expect("write");
    git(root, &["init", "-q", "--initial-branch", "main"]);
    let args: Vec<OsString> = vec!["add".into(), "--".into(), odd.clone()];
    git(root, &args);

    assert_eq!(
        list_tracked(root),
        [root.join(odd)].into_iter().collect::<HashSet<PathBuf>>()
    );
}

/// What one turn's `apply_patch` made is what the turns after it write into.
#[test]
fn created_files_grows_turn_after_turn() {
    let files = CreatedFiles::default();
    files.record(PathBuf::from("/project/first.rs"));
    files.record(PathBuf::from("/project/second.rs"));
    files.record(PathBuf::from("/project/first.rs"));
    assert_eq!(
        files.paths(),
        [
            PathBuf::from("/project/first.rs"),
            PathBuf::from("/project/second.rs")
        ]
        .into_iter()
        .collect::<HashSet<PathBuf>>()
    );
}

/// The set lives in the thread's own data, which holds only values that outlive the thread and
/// can cross between its tasks.
#[test]
fn created_files_can_live_in_the_thread_data() {
    fn assert_thread_data<T: Send + Sync + 'static>() {}
    assert_thread_data::<CreatedFiles>();
}

/// A path another environment created says nothing about this machine; a path with no named
/// environment is the local one, because a session without environments leaves the id empty.
#[test]
fn only_the_local_environment_says_what_was_created_here() {
    assert!(created_locally(""));
    assert!(created_locally(codex_exec_server::LOCAL_ENVIRONMENT_ID));
    assert!(!created_locally("remote-ubuntu"));
}

/// A command runs wherever the model asks it to, with its `workdir` argument. That directory is
/// the command's, never the session's: were it the launch directory, `echo x > newfile` run in
/// `/home/u/.config` would read as a new file inside the project and come out GREEN.
#[tokio::test]
async fn a_command_run_elsewhere_still_sits_against_the_launch_directory_of_the_session() {
    let (session, turn) = crate::session::tests::make_session_and_context().await;
    let launch = launch_dir(&turn).expect("the test session names where it started");
    // And the directory it names is the session's own: what the local environment runs in is what
    // `Config::cwd` carries for the turn, and what `core` resolves relative paths against.
    assert_eq!(launch, turn.config.cwd.to_path_buf());

    let temp = TempDir::new().expect("tempdir");
    let elsewhere = temp.path().join("elsewhere");
    fs::create_dir(&elsewhere).expect("directory");
    assert_ne!(launch, elsewhere, "the test needs two different places");

    let context = risk_context(&session, &turn, &elsewhere).await;

    // Relative targets resolve against the directory the command runs in…
    assert_eq!(context.cwd, elsewhere);
    // …while inside and outside are read against the session's own directory.
    assert_eq!(context.launch_dir, Some(launch.clone()));
    assert_eq!(context.writable_roots.first(), Some(&launch));
}

/// The plain sandboxed session opens nothing beyond the directory it started in, so that is the
/// only root the classifier is given.
#[test]
fn a_read_only_policy_names_the_launch_directory_alone() {
    assert_eq!(
        opened_roots(
            &FileSystemSandboxPolicy::read_only(),
            Path::new("/project"),
            &[][..]
        ),
        vec![PathBuf::from("/project")]
    );
}

/// The launch directory comes first, and the roots the policy and the workspace have opened up
/// follow it in the order they are known, without repeats.
#[test]
fn the_opened_roots_are_the_launch_directory_then_what_the_policy_and_workspace_opened() {
    let launch = PathBuf::from("/project");
    let policy = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry::new(
        abs("/var/log/app").into(),
        FileSystemAccessMode::Write,
    )]);
    let workspace = PathUri::from_abs_path(&abs("/workspace"));
    let also_launch =
        PathUri::from_abs_path(&AbsolutePathBuf::from_absolute_path(&launch).expect("absolute"));

    assert_eq!(
        opened_roots(&policy, &launch, &[workspace.clone()]),
        vec![
            launch.clone(),
            PathBuf::from("/var/log/app"),
            PathBuf::from("/workspace")
        ]
    );
    // The workspace folder the session started in is not opened up a second time.
    assert_eq!(
        opened_roots(&policy, &launch, &[also_launch, workspace]),
        vec![
            launch.clone(),
            PathBuf::from("/var/log/app"),
            PathBuf::from("/workspace")
        ]
    );
}

/// Where the sandbox lets the command write anywhere, nothing beyond the launch directory counts
/// as already opened up: the classifier cannot tell an opened root from the rest of the disk.
#[test]
fn a_policy_that_opens_everything_names_no_root_beyond_the_launch_directory() {
    let launch = PathBuf::from("/project");
    let workspace = PathUri::from_abs_path(&abs("/workspace"));
    for policy in [
        FileSystemSandboxPolicy::unrestricted(),
        FileSystemSandboxPolicy::external_sandbox(),
    ] {
        assert_eq!(
            opened_roots(&policy, &launch, &[workspace.clone()]),
            vec![launch.clone()],
            "{policy:?}"
        );
    }
}
