use super::*;
use pretty_assertions::assert_eq;

fn limits(home: &Path, roots: &[&Path]) -> OfferLimits {
    OfferLimits {
        home: Some(home.to_path_buf()),
        roots: roots.iter().map(|root| root.to_path_buf()).collect(),
    }
}

/// A fixture: a home with a folder and a file in it, and a launch directory beside it.
struct Fixture {
    home: PathBuf,
    work: PathBuf,
    limits: OfferLimits,
    _root: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let root = tempfile::tempdir().expect("fixture directory");
    let base = root.path().canonicalize().expect("canonical fixture");
    let home = base.join("Home");
    let work = base.join("work");
    std::fs::create_dir_all(home.join(".ssh")).expect("create .ssh");
    std::fs::write(home.join(".ssh/config"), b"IdentityFile /x").expect("write config");
    std::fs::create_dir_all(home.join("Library/Preferences")).expect("create Library");
    std::fs::create_dir_all(&work).expect("create work");
    let limits = limits(&home, &[&work]);
    Fixture {
        home,
        work,
        limits,
        _root: root,
    }
}

fn resolved(fixture: &Fixture, candidate: &str) -> Option<PathBuf> {
    resolve(candidate, &fixture.work, &fixture.limits).map(|path| path.as_path().to_path_buf())
}

#[test]
fn finds_paths_in_common_denial_messages() {
    let output = "cat: ../out.txt: Operation not permitted\n\
                  fatal: unable to access '/etc/hosts': Operation not permitted\n\
                  all good";

    let found: Vec<_> = blocked_paths(output, Path::new("/usr/share"), &OfferLimits::default())
        .into_iter()
        .map(|path| path.as_path().to_path_buf())
        .collect();

    assert_eq!(
        found,
        vec![PathBuf::from("/usr/out.txt"), PathBuf::from("/etc/hosts")]
    );
}

#[test]
fn an_offer_names_the_file_and_never_a_folder() {
    let fixture = fixture();

    // `cat: ~/.ssh: Operation not permitted` names the folder. Offering it would be
    // offered for reading first and for writing on the next round: the whole folder.
    assert_eq!(resolved(&fixture, "~/.ssh"), None);
    assert_eq!(resolved(&fixture, "~/.ssh/"), None);
    assert_eq!(resolved(&fixture, "~/.ssh/../.ssh"), None);
    assert_eq!(resolved(&fixture, "~/Library"), None);
    assert_eq!(
        resolved(&fixture, fixture.home.join(".ssh").to_str().expect("utf-8")),
        None
    );
    // Folders at the top of the filesystem are the same problem, wider.
    assert_eq!(resolved(&fixture, "/etc"), None);
    assert_eq!(resolved(&fixture, "/tmp"), None);
    assert_eq!(resolved(&fixture, "/"), None);

    // The file the message named is still offered, and it is the only thing the answer
    // can ever cover.
    assert_eq!(
        resolved(&fixture, "~/.ssh/config"),
        Some(fixture.home.join(".ssh/config"))
    );
    assert_eq!(
        resolved(&fixture, "../Home/.ssh/config"),
        Some(fixture.home.join(".ssh/config"))
    );
}

#[test]
fn an_offer_never_holds_the_home_or_a_launch_directory() {
    let fixture = fixture();

    assert_eq!(resolved(&fixture, "~"), None);
    assert_eq!(resolved(&fixture, "~/.."), None);
    assert_eq!(resolved(&fixture, "~/.ssh/../.."), None);
    assert_eq!(resolved(&fixture, "."), None);

    // The same folder spelled differently is still the home directory: the comparison is
    // made without case, because the file system may ignore case even when `$HOME` is
    // spelled with a capital.
    let differently_cased = fixture
        .home
        .to_str()
        .expect("utf-8")
        .replace("Home", "HOME");
    assert_eq!(resolved(&fixture, &differently_cased), None);
    // The names are resolved too: `/users/<name>` stands for `/Users/<name>`.
    let fake_limits = limits(Path::new("/Users/someone"), &[Path::new("/work/project")]);
    assert_eq!(
        resolve("/users/someone", Path::new("/work/project"), &fake_limits),
        None
    );
    assert_eq!(
        resolve("/work", Path::new("/work/project"), &fake_limits),
        None
    );
    assert_eq!(resolve("/", Path::new("/work/project"), &fake_limits), None);
}

#[test]
fn a_denied_read_is_offered_as_a_read() {
    // A path that cannot be read is never offered for writing: the first answer would
    // then be the wider one, and the read would never be asked about on its own.
    assert!(!offer_write(/*readable*/ false, /*missing*/ false));
    assert!(offer_write(/*readable*/ false, /*missing*/ true));
    assert!(offer_write(/*readable*/ true, /*missing*/ false));
}

#[test]
fn text_that_is_not_a_path_is_not_offered() {
    let fixture = fixture();

    for candidate in [
        "",
        "(something)",
        "/tmp/xcrun_db_abc123",
        "nowhere/at/all/file.txt",
        "~/.ssh/config/missing",
    ] {
        assert_eq!(resolved(&fixture, candidate), None, "{candidate}");
    }
}
