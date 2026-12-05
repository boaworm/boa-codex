use super::*;
use pretty_assertions::assert_eq;

#[test]
fn finds_paths_in_common_denial_messages() {
    let output = "cat: ../out.txt: Operation not permitted\n\
                  fatal: unable to access '/etc/hosts': Operation not permitted\n\
                  all good";

    let found: Vec<_> = blocked_paths(output, Path::new("/usr/share"))
        .into_iter()
        .map(|path| path.as_path().to_path_buf())
        .collect();

    assert_eq!(
        found,
        vec![PathBuf::from("/usr/out.txt"), PathBuf::from("/etc/hosts")]
    );
}
