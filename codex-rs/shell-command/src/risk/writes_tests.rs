//! The table of commands and the writes they name: where each command writes, and whose file
//! that is.
//!
//! The tree each case reads is built under `$TMPDIR` and holds a file git tracks, an untracked
//! file that is already there, a file this session created, a symlink, a directory, and files
//! outside the launch directory — one of them inside a root the session opened up.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

use super::WriteKind;
use super::WriteTarget;
use crate::risk::RiskContext;
use crate::risk::RiskLevel;
use crate::risk::assess_command;
use crate::risk::network::NetworkEffect;
use crate::risk::network::network_findings;
use crate::risk::writes::write_findings;

/// One command and the writes it makes: `how`, the target, and the kind it is expected to be.
type Case<'a> = (&'a str, &'a [(&'a str, &'a str, WriteKind)]);

/// The scratch tree the cases read.
struct Tree {
    /// Above everything, so `{OUT}/x` and `../x` land outside the launch directory.
    base: PathBuf,
    /// The launch directory, and the directory the command runs in.
    root: PathBuf,
    /// The session's home directory, outside the launch directory.
    home: PathBuf,
    /// A root the session opened up, outside the launch directory.
    opened: PathBuf,
    /// Kept so the tree is removed with the test.
    _dir: tempfile::TempDir,
}

impl Tree {
    fn new() -> Self {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let base = dir.path().to_path_buf();
        let root = base.join("project");
        let home = base.join("home");
        let opened = base.join("opened");
        for directory in [
            root.join("src"),
            root.join("build"),
            root.join("sub/empty"),
            home.clone(),
            opened.clone(),
            base.join("outside"),
        ] {
            fs::create_dir_all(&directory).expect("directory");
        }
        for file in [
            root.join("README.md"),
            root.join("src/main.rs"),
            root.join("notes_old.md"),
            root.join("scratch.txt"),
            home.join(".bashrc"),
            opened.join("log.txt"),
            base.join("outside/there.txt"),
        ] {
            fs::write(&file, "one line\n").expect("write");
        }
        // A symlink: writing through it writes the file it points at, elsewhere.
        std::os::unix::fs::symlink(base.join("outside/there.txt"), root.join("link"))
            .expect("symlink");
        Self {
            base,
            root,
            home,
            opened,
            _dir: dir,
        }
    }

    /// What the tree looks like to `core`: the launch directory, one root the session opened
    /// up, two tracked files and one file this session created.
    fn context(&self) -> RiskContext {
        RiskContext {
            cwd: self.root.clone(),
            writable_roots: vec![self.root.clone(), self.opened.clone()],
            launch_dir: Some(self.root.clone()),
            home: Some(self.home.clone()),
            created_this_session: [self.root.join("scratch.txt")].into_iter().collect(),
            tracked: [self.root.join("README.md"), self.root.join("src/main.rs")]
                .into_iter()
                .collect(),
        }
    }

    /// `{ROOT}`, `{HOME}`, `{OPENED}` and `{OUT}` stand for the tree's directories, so a case
    /// can name an absolute path without knowing where the temporary directory is.
    fn expand(&self, text: &str) -> String {
        text.replace("{ROOT}", &self.root.display().to_string())
            .replace("{HOME}", &self.home.display().to_string())
            .replace("{OPENED}", &self.opened.display().to_string())
            .replace("{OUT}", &self.base.display().to_string())
    }

    /// The target a case names: relative to the launch directory, in the home directory with
    /// `~/`, in the tree with one of the markers above, or absolute. `-` is a target the
    /// classifier cannot name at all.
    fn path(&self, name: &str) -> Option<PathBuf> {
        match self.expand(name).as_str() {
            "-" => None,
            "~" => Some(self.home.clone()),
            text if text.starts_with("~/") => Some(self.home.join(&text[2..])),
            text if text.starts_with('/') => Some(PathBuf::from(text)),
            text => Some(self.root.join(text)),
        }
    }

    /// The writes of one `bash -lc` script.
    fn findings(&self, script: &str) -> Vec<WriteTarget> {
        self.findings_in(script, &self.context())
    }

    /// The writes of one `bash -lc` script, read against a context the caller built.
    fn findings_in(&self, script: &str, context: &RiskContext) -> Vec<WriteTarget> {
        let script = self.expand(script);
        let command = vec!["bash".to_string(), "-lc".to_string(), script];
        write_findings(&command, context)
    }

    /// Assert the writes of `script`, in the order the command writes them.
    fn check(&self, script: &str, expected: &[(&str, &str, WriteKind)]) {
        let found = self.findings(script);
        let wanted: Vec<(&str, Option<PathBuf>, WriteKind)> = expected
            .iter()
            .map(|(how, name, kind)| (*how, self.path(name), *kind))
            .collect();
        let named = found
            .iter()
            .map(|target| (target.how.as_str(), target.path.clone(), target.kind))
            .collect::<Vec<_>>();
        assert_eq!(named, wanted, "{script}");
    }
}

/// Every write the commands in the table make, and whose file each one is.
#[test]
fn the_table_of_writes_a_command_makes() {
    let tree = Tree::new();
    let cases: Vec<Case<'_>> = vec![
        // Redirections, and the descriptors that are not files.
        (
            "echo hi > notes.md",
            &[(">", "notes.md", WriteKind::InsideNew)],
        ),
        (
            "echo hi >> README.md",
            &[(">>", "README.md", WriteKind::InsideTracked)],
        ),
        (
            "echo hi > notes_old.md",
            &[(">", "notes_old.md", WriteKind::InsideExisting)],
        ),
        (
            "echo hi > scratch.txt",
            &[(">", "scratch.txt", WriteKind::InsideCreatedThisSession)],
        ),
        (
            "echo hi > ./fresh.md",
            &[(">", "./fresh.md", WriteKind::InsideNew)],
        ),
        (
            "echo hi > sub/../notes.md",
            &[(">", "notes.md", WriteKind::InsideNew)],
        ),
        (
            "echo hi > {ROOT}/notes.md",
            &[(">", "notes.md", WriteKind::InsideNew)],
        ),
        (
            "make 2> err.log",
            &[("2>", "err.log", WriteKind::InsideNew)],
        ),
        (
            "make all 2>&1 > out.log",
            &[(">", "out.log", WriteKind::InsideNew)],
        ),
        // A program nobody here knows writes, and what it writes is not in the words. `make` runs
        // programs, which is a thing the network analyzer says; here it is left alone so that the
        // command is not reported twice for the same unreadable program.
        ("make all 2>&1", &[]),
        // A shell is read into: the writes of its `-c` script are this module's business, and the
        // shell itself is the network analyzer's to call unreadable.
        (
            "bash -c 'rm notes_old.md'",
            &[("rm", "notes_old.md", WriteKind::InsideExisting)],
        ),
        (
            "sh -c \"touch new.txt && cp notes_old.md copy.md\"",
            &[
                ("touch", "new.txt", WriteKind::InsideNew),
                ("cp", "copy.md", WriteKind::InsideNew),
            ],
        ),
        (
            "bash -c 'cd sub && echo > out.log'",
            &[(">", "sub/out.log", WriteKind::InsideNew)],
        ),
        (
            "bash -c 'bash -c \"echo > deepest\"'",
            &[(">", "deepest", WriteKind::InsideNew)],
        ),
        // What the shell runs is not in the words: `network` says that, and no write is guessed.
        ("bash deploy.sh", &[]),
        ("bash -c \"$SCRIPT\"", &[]),
        ("echo hi >&2", &[]),
        // A program neither analyzer knows: `network` names it as an unknown tool, and this module
        // adds nothing to that — its redirect is all the words give about a write.
        ("build_project &> all.log", &[("&>", "all.log", WriteKind::InsideNew)]),
        ("build_project &>> all.log", &[("&>>", "all.log", WriteKind::InsideNew)]),
        (
            "echo hi >| clobber",
            &[(">|", "clobber", WriteKind::InsideNew)],
        ),
        ("cat x > /dev/null", &[]),
        ("echo hi 2> /dev/stderr", &[]),
        ("echo hi > /dev/stdout", &[]),
        ("cat < notes_old.md", &[]),
        (
            "echo a > sub/deep/file.txt",
            &[(">", "sub/deep/file.txt", WriteKind::InsideNew)],
        ),
        (
            "echo hi > \"quoted name.txt\"",
            &[(">", "quoted name.txt", WriteKind::InsideNew)],
        ),
        (
            "echo hi > out.txt && cat out.txt",
            &[(">", "out.txt", WriteKind::InsideNew)],
        ),
        (
            "echo a > notes.md && echo b >> notes.md",
            &[
                (">", "notes.md", WriteKind::InsideNew),
                (">>", "notes.md", WriteKind::InsideNew),
            ],
        ),
        (
            "echo a > notes.md; echo b > err.log",
            &[
                (">", "notes.md", WriteKind::InsideNew),
                (">", "err.log", WriteKind::InsideNew),
            ],
        ),
        // Outside the launch directory.
        (
            "echo hi > {OUT}/outside/there.txt",
            &[(">", "{OUT}/outside/there.txt", WriteKind::OutsideExisting)],
        ),
        (
            "echo hi > {OUT}/outside/new.txt",
            &[(">", "{OUT}/outside/new.txt", WriteKind::OutsideNew)],
        ),
        (
            "echo hi > /etc/hosts",
            &[(">", "/etc/hosts", WriteKind::OutsideExisting)],
        ),
        (
            "echo hi > /var/lib/surely-absent/file",
            &[(">", "/var/lib/surely-absent/file", WriteKind::OutsideNew)],
        ),
        // A root the session opened up is not the launch directory.
        (
            "echo hi > {OPENED}/log.txt",
            &[(">", "{OPENED}/log.txt", WriteKind::OutsideOpenedUp)],
        ),
        (
            "echo hi > {OPENED}/other.txt",
            &[(">", "{OPENED}/other.txt", WriteKind::OutsideOpenedUp)],
        ),
        // The home directory, named with `~`.
        (
            "printf '%s' x | tee -a ~/.bashrc",
            &[("tee -a", "~/.bashrc", WriteKind::OutsideExisting)],
        ),
        (
            "echo hi > ~/newfile",
            &[(">", "~/newfile", WriteKind::OutsideNew)],
        ),
        // `tee`, with and without `-a`.
        (
            "printf x | tee out2.txt",
            &[("tee", "out2.txt", WriteKind::InsideNew)],
        ),
        (
            "printf x | tee -a README.md",
            &[("tee -a", "README.md", WriteKind::InsideTracked)],
        ),
        (
            "printf x | tee notes_old.md notes.md",
            &[
                ("tee", "notes_old.md", WriteKind::InsideExisting),
                ("tee", "notes.md", WriteKind::InsideNew),
            ],
        ),
        // Copying, moving, linking, installing.
        (
            "cp src/main.rs /etc/x",
            &[("cp", "/etc/x", WriteKind::OutsideNew)],
        ),
        (
            "cp notes_old.md moved.md",
            &[("cp", "moved.md", WriteKind::InsideNew)],
        ),
        (
            "cp notes_old.md notes.md src/",
            &[("cp", "src/", WriteKind::InsideExisting)],
        ),
        (
            "cp notes_old.md {OPENED}/copy.txt",
            &[("cp", "{OPENED}/copy.txt", WriteKind::OutsideOpenedUp)],
        ),
        (
            "cp -t sub notes_old.md",
            &[("cp", "sub", WriteKind::InsideExisting)],
        ),
        (
            "mv notes_old.md moved.md",
            &[("mv", "moved.md", WriteKind::InsideNew)],
        ),
        (
            "mv README.md sub/README.md",
            &[("mv", "sub/README.md", WriteKind::InsideNew)],
        ),
        (
            "ln -s /bin/true newlink",
            &[("ln", "newlink", WriteKind::InsideNew)],
        ),
        (
            "ln -s /bin/true /etc/link",
            &[("ln", "/etc/link", WriteKind::OutsideNew)],
        ),
        (
            "install -m 755 notes_old.md /usr/local/bin/tool",
            &[("install", "/usr/local/bin/tool", WriteKind::OutsideNew)],
        ),
        (
            "install -d newdir",
            &[("install -d", "newdir", WriteKind::InsideNew)],
        ),
        // Deleting is a write.
        (
            "rm -rf build",
            &[("rm", "build", WriteKind::InsideExisting)],
        ),
        (
            "rm README.md",
            &[("rm", "README.md", WriteKind::InsideTracked)],
        ),
        ("rm notes.md", &[("rm", "notes.md", WriteKind::InsideNew)]),
        (
            "rmdir sub/empty",
            &[("rmdir", "sub/empty", WriteKind::InsideExisting)],
        ),
        // Making files and directories, and changing them in place.
        (
            "touch fresh.txt",
            &[("touch", "fresh.txt", WriteKind::InsideNew)],
        ),
        (
            "touch README.md",
            &[("touch", "README.md", WriteKind::InsideTracked)],
        ),
        (
            "mkdir -p newdir",
            &[("mkdir", "newdir", WriteKind::InsideNew)],
        ),
        (
            "truncate -s 0 notes_old.md",
            &[("truncate", "notes_old.md", WriteKind::InsideExisting)],
        ),
        (
            "chmod 755 notes_old.md",
            &[("chmod", "notes_old.md", WriteKind::InsideExisting)],
        ),
        (
            "chmod +x README.md",
            &[("chmod", "README.md", WriteKind::InsideTracked)],
        ),
        (
            "chown henrik notes_old.md",
            &[("chown", "notes_old.md", WriteKind::InsideExisting)],
        ),
        (
            "sed -i s/a/b/ src/main.rs",
            &[("sed -i", "src/main.rs", WriteKind::InsideTracked)],
        ),
        (
            "sed -i.bak s/a/b/ notes.md",
            &[("sed -i", "notes.md", WriteKind::InsideNew)],
        ),
        (
            "sed -i -e s/a/b/ README.md notes_old.md",
            &[
                ("sed -i", "README.md", WriteKind::InsideTracked),
                ("sed -i", "notes_old.md", WriteKind::InsideExisting),
            ],
        ),
        ("sed s/a/b/ README.md", &[]),
        (
            "perl -i -pe s/a/b/ src/main.rs",
            &[("perl -i", "src/main.rs", WriteKind::InsideTracked)],
        ),
        (
            "dd if=/dev/zero of=disk.img bs=1 count=8",
            &[("dd of=", "disk.img", WriteKind::InsideNew)],
        ),
        ("dd if=/dev/zero of=/dev/null", &[]),
        // Archives, into `-C`/`-d` or into the directory the command runs in.
        (
            "tar -xf bundle.tar -C sub",
            &[("tar -x", "sub", WriteKind::InsideExisting)],
        ),
        (
            "tar -zxvf bundle.tar.gz -C sub",
            &[("tar -x", "sub", WriteKind::InsideExisting)],
        ),
        (
            "tar -xf bundle.tar",
            &[("tar -x", ".", WriteKind::InsideExisting)],
        ),
        (
            "tar -cf ../backup.tar .",
            &[("tar -c", "{OUT}/backup.tar", WriteKind::OutsideNew)],
        ),
        ("tar -tzf bundle.tar.gz", &[]),
        // tar reads a leading word of bare letters as its own options: `tar xf` is `tar -xf`.
        (
            "tar xf bundle.tar",
            &[("tar -x", ".", WriteKind::InsideExisting)],
        ),
        (
            "tar czf backup.tar.gz src",
            &[("tar -c", "backup.tar.gz", WriteKind::InsideNew)],
        ),
        ("tar tvf bundle.tar", &[]),
        (
            "tar --create --file out.tar src",
            &[("tar -c", "out.tar", WriteKind::InsideNew)],
        ),
        (
            "unzip bundle.zip -d sub",
            &[("unzip", "sub", WriteKind::InsideExisting)],
        ),
        (
            "unzip bundle.zip",
            &[("unzip", ".", WriteKind::InsideExisting)],
        ),
        ("unzip -l bundle.zip", &[]),
        // The output options of the network tools; task 02 reads the rest of those.
        (
            "curl -o dest.bin https://example.com/y",
            &[("curl -o", "dest.bin", WriteKind::InsideNew)],
        ),
        (
            "curl -o ../x https://example.com/y",
            &[("curl -o", "{OUT}/x", WriteKind::OutsideNew)],
        ),
        (
            "curl --output=README.md https://example.com/y",
            &[("curl -o", "README.md", WriteKind::InsideTracked)],
        ),
        (
            "curl -O https://example.com/pkg.tgz",
            &[("curl -O", "pkg.tgz", WriteKind::InsideNew)],
        ),
        (
            "curl --output-dir sub -O https://x.example/pkg.tgz",
            &[("curl -O", "sub/pkg.tgz", WriteKind::InsideNew)],
        ),
        (
            // Without an output option the name the tool picks is its own business, and task
            // 02 reads the tool itself.
            "curl -s https://example.com/x",
            &[],
        ),
        (
            "wget -O saved.txt https://example.com/y",
            &[("wget -O", "saved.txt", WriteKind::InsideNew)],
        ),
        (
            "wget -P sub https://example.com/a.txt",
            &[("wget -P", "sub/a.txt", WriteKind::InsideNew)],
        ),
        ("wget -O - https://example.com/y", &[]),
        // wget with no `-O` keeps what it downloads in a file named after the URL.
        (
            "wget https://example.com/z.txt",
            &[("wget", "z.txt", WriteKind::InsideNew)],
        ),
        (
            "wget -o mirror.log https://example.com/z.txt",
            &[
                ("wget -o", "mirror.log", WriteKind::InsideNew),
                ("wget", "z.txt", WriteKind::InsideNew),
            ],
        ),
        // curl writes its cookie jar, and its trace, whatever `-o` says.
        (
            "curl -c cookies.txt https://example.com/x",
            &[("curl -c", "cookies.txt", WriteKind::InsideNew)],
        ),
        (
            "curl --trace=run.log https://example.com/x",
            &[("curl --trace", "run.log", WriteKind::InsideNew)],
        ),
        // The answer's headers, curl's own messages and a `-w filename:` summary are files too.
        (
            "curl -D headers.txt https://example.com/x",
            &[("curl -D", "headers.txt", WriteKind::InsideNew)],
        ),
        (
            "curl --dump-header README.md https://example.com/x",
            &[("curl -D", "README.md", WriteKind::InsideTracked)],
        ),
        (
            "curl --stderr run.log https://example.com/x",
            &[("curl --stderr", "run.log", WriteKind::InsideNew)],
        ),
        (
            "curl -s -w 'filename:summary.txt' https://example.com/x",
            &[("curl -w", "summary.txt", WriteKind::InsideNew)],
        ),
        // A format that is not read may still begin with `filename:`, and an option that is not
        // in the table at all is no reason to believe nothing is written.
        ("curl -s -w '%{http_code}' https://example.com/x", &[]),
        (
            "curl -s -w \"$FORMAT\" https://example.com/x",
            &[("curl -w", "-", WriteKind::Unreadable)],
        ),
        // `-J` lets the answer name the file, `-r` lets the pages name theirs: the write stands,
        // the names are not in the words.
        (
            "curl -J -O https://example.com/pkg.tgz",
            &[("curl -J", "-", WriteKind::Unreadable)],
        ),
        (
            "curl -J --output-dir sub -O https://example.com/pkg.tgz",
            &[
                ("curl --output-dir", "sub", WriteKind::InsideExisting),
                ("curl -J", "-", WriteKind::Unreadable),
            ],
        ),
        (
            "wget -r https://example.com/index.html",
            &[("wget -r", "-", WriteKind::Unreadable)],
        ),
        (
            "wget -r -P sub https://example.com/index.html",
            &[
                ("wget -P", "sub", WriteKind::InsideExisting),
                ("wget -r", "-", WriteKind::Unreadable),
            ],
        ),
        (
            "wget --content-disposition https://example.com/x.html",
            &[("wget --content-disposition", "-", WriteKind::Unreadable)],
        ),
        // `-O` says the name, and with it the server and the pages have nothing to say.
        (
            "wget -O saved.txt -r https://example.com/x.html",
            &[("wget -O", "saved.txt", WriteKind::InsideNew)],
        ),
        (
            "wget --content-disposition -O saved.txt https://example.com/x.html",
            &[("wget -O", "saved.txt", WriteKind::InsideNew)],
        ),
        // `-o -` and `-O -` are stdout, not a file named `-`.
        ("curl -o - https://example.com/x", &[]),
        ("dd if=/dev/zero of=- bs=1", &[]),
        (
            "echo x | tee - README.md",
            &[("tee", "README.md", WriteKind::InsideTracked)],
        ),
        // `cd` moves the directory the rest resolves against.
        (
            "cd sub && echo > y",
            &[(">", "sub/y", WriteKind::InsideNew)],
        ),
        (
            "cd sub && cd .. && echo > notes_old.md",
            &[(">", "notes_old.md", WriteKind::InsideExisting)],
        ),
        (
            "cd {ROOT}/sub && echo > y",
            &[(">", "sub/y", WriteKind::InsideNew)],
        ),
        // A wrapper runs the command that writes.
        (
            "sudo rm -f scratch.txt",
            &[("rm", "scratch.txt", WriteKind::InsideCreatedThisSession)],
        ),
        (
            "timeout 5 curl -o down.bin https://example.com/y",
            &[("curl -o", "down.bin", WriteKind::InsideNew)],
        ),
        // A target the words do not give is never guessed.
        ("echo > \"$F\"", &[(">", "-", WriteKind::Unreadable)]),
        ("echo hi > $OUT", &[(">", "-", WriteKind::Unreadable)]),
        (
            // The name is only known when the command runs, and `mktemp` makes the file it prints.
            "echo hi > \"$(mktemp)\"",
            &[(">", "-", WriteKind::Unreadable)],
        ),
        (
            "cp notes_old.md \"$DST\"",
            &[("cp", "-", WriteKind::Unreadable)],
        ),
        ("rm -rf \"$DIR\"", &[("rm", "-", WriteKind::Unreadable)]),
        (
            "sed -i s/a/b/ \"$F\"",
            &[("sed -i", "-", WriteKind::Unreadable)],
        ),
        (
            "cd \"$D\" && echo > y",
            &[(">", "-", WriteKind::Unreadable)],
        ),
        (
            "echo a; cd sub; echo > y",
            &[(">", "-", WriteKind::Unreadable)],
        ),
        // A program is known by its name, not by the directory it is run from.
        (
            "/bin/rm notes_old.md",
            &[("rm", "notes_old.md", WriteKind::InsideExisting)],
        ),
        (
            "sudo /usr/bin/touch new.txt",
            &[("touch", "new.txt", WriteKind::InsideNew)],
        ),
        // A tool no rule here knows writes, and names nothing: the read-only list is the only
        // thing that buys a command the answer "writes nothing". `awk` prints, unless the program
        // text it is handed sends its output somewhere — then it writes, and not where these
        // words can say.
        (
            "awk '{print > \"out.txt\"}' README.md",
            &[("awk", "-", WriteKind::Unreadable)],
        ),
        (
            "awk -F, 'NR>1 { total += $3 } END { print total }' data.csv",
            &[],
        ),
        (
            "awk -f prog.awk data.csv",
            &[("awk", "-", WriteKind::Unreadable)],
        ),
        ("jq -r .version version.json", &[]),
        (
            "jq '. > \"out.json\"' version.json",
            &[("jq", "-", WriteKind::Unreadable)],
        ),
        ("rg -n TODO src", &[]),
        (
            "rg --pre unzip TODO src",
            &[("rg with a program of its own", "-", WriteKind::Unreadable)],
        ),
        // An upload writes on the other machine; the files named here are only read.
        ("scp notes.md bastion.example.com:/home/deploy/notes.md", &[]),
        (
            "scp bastion.example.com:/home/deploy/notes.md notes_old.md",
            &[("scp", "notes_old.md", WriteKind::InsideExisting)],
        ),
        // Commits move between repositories; no file of this one is written by it.
        ("git push origin main", &[]),
        ("git fetch origin", &[]),
        (
            "gzip README.md",
            &[
                ("gzip", "README.md.gz", WriteKind::InsideNew),
                ("gzip removes", "README.md", WriteKind::InsideTracked),
            ],
        ),
        // The compressors write the name they make from their operand, and remove the operand.
        (
            "gzip -k README.md",
            &[("gzip", "README.md.gz", WriteKind::InsideNew)],
        ),
        (
            "gzip -c README.md",
            &[],
        ),
        (
            "gunzip notes_old.md.gz",
            &[
                ("gunzip", "notes_old.md", WriteKind::InsideExisting),
                ("gunzip removes", "notes_old.md.gz", WriteKind::InsideNew),
            ],
        ),
        (
            "bunzip2 README.md.bz2",
            &[
                ("bunzip2", "README.md", WriteKind::InsideTracked),
                ("bunzip2 removes", "README.md.bz2", WriteKind::InsideNew),
            ],
        ),
        (
            "xz -d src/main.rs.xz",
            &[
                ("xz", "src/main.rs", WriteKind::InsideTracked),
                ("xz removes", "src/main.rs.xz", WriteKind::InsideNew),
            ],
        ),
        // `zstd` keeps the file it read unless `--rm` says otherwise, so one write and no removal.
        (
            "zstd notes_old.md",
            &[("zstd", "notes_old.md.zst", WriteKind::InsideNew)],
        ),
        (
            "zstd --rm notes_old.md",
            &[
                ("zstd", "notes_old.md.zst", WriteKind::InsideNew),
                ("zstd removes", "notes_old.md", WriteKind::InsideExisting),
            ],
        ),
        // `-S` picks its own suffix and `-r` walks a tree: neither name is in the words.
        (
            "gzip -S .bak README.md",
            &[("a write by gzip", "-", WriteKind::Unreadable)],
        ),
        (
            "gzip -r src",
            &[("a write by gzip", "-", WriteKind::Unreadable)],
        ),
        // A glob is several files and a `$` is none of them yet: the name the rule would work out
        // for either is a guess, so nothing is named.
        (
            "gunzip *.gz",
            &[("a write by gunzip", "-", WriteKind::Unreadable)],
        ),
        (
            "gunzip $ARCHIVE.gz",
            &[("a write by gunzip", "-", WriteKind::Unreadable)],
        ),
        // An unpacker names its archive and its destination, never a file of its own.
        (
            "7z x bundle.7z",
            &[("7z x", ".", WriteKind::InsideExisting)],
        ),
        (
            "7z x bundle.7z -ounpacked",
            &[("7z x", "unpacked", WriteKind::InsideNew)],
        ),
        (
            "7za e bundle.7z",
            &[("7za e", ".", WriteKind::InsideExisting)],
        ),
        (
            "ar x bundle.a",
            &[("ar x", ".", WriteKind::InsideExisting)],
        ),
        (
            "jar xf bundle.jar",
            &[("jar xf", ".", WriteKind::InsideExisting)],
        ),
        (
            "jar -xf bundle.jar",
            &[("jar -x", ".", WriteKind::InsideExisting)],
        ),
        (
            "bsdtar -xf bundle.tar -C sub",
            &[("tar -x", "sub", WriteKind::InsideExisting)],
        ),
        (
            "python3 -m zipfile -e bundle.zip sub",
            &[("python -m", "sub", WriteKind::InsideExisting)],
        ),
        ("7z l bundle.7z", &[]),
        ("ar t bundle.a", &[]),
        ("jar tf bundle.jar", &[]),
        // An archive on stdin has no name to give, so nothing is named.
        (
            "cpio -i < bundle.cpio",
            &[("cpio -i", "-", WriteKind::Unreadable)],
        ),
        (
            "pax -r < bundle.pax",
            &[("pax -r", "-", WriteKind::Unreadable)],
        ),
        // What an unpacker does that is not unpacking is a write this module does not read.
        (
            "7z a bundle.7z src",
            &[("a write by 7z", "-", WriteKind::Unreadable)],
        ),
        (
            "ar r bundle.a src/main.rs",
            &[("a write by ar", "-", WriteKind::Unreadable)],
        ),
        (
            "xargs rm < files.txt",
            &[],
        ),
        (
            "docker ps",
            &[],
        ),
        (
            "time rm notes_old.md",
            &[("a write by time", "-", WriteKind::Unreadable)],
        ),
        ("ls -la", &[]),
        // `find` writes with the actions below and with nothing else: its tests, its printing and
        // its `-newer` words read.
        (
            "find . -delete",
            &[("find -delete", "-", WriteKind::Unreadable)],
        ),
        (
            "find . -name x -exec rm {} +",
            &[("find -exec", "-", WriteKind::Unreadable)],
        ),
        (
            "find src -execdir sh {} +",
            &[("find -execdir", "-", WriteKind::Unreadable)],
        ),
        (
            "find . -name x -ok rm {} +",
            &[("find -ok", "-", WriteKind::Unreadable)],
        ),
        (
            "find . -okdir sh {} +",
            &[("find -okdir", "-", WriteKind::Unreadable)],
        ),
        (
            "find . -fprint found.txt",
            &[("find -fprint", "found.txt", WriteKind::InsideNew)],
        ),
        (
            "find . -fprint0 found.jsonl",
            &[("find -fprint0", "found.jsonl", WriteKind::InsideNew)],
        ),
        (
            "find . -fls {ROOT}/found.log",
            &[("find -fls", "found.log", WriteKind::InsideNew)],
        ),
        (
            "find . -fprintf found.txt %p",
            &[("find -fprintf", "found.txt", WriteKind::InsideNew)],
        ),
        // `find` reads with everything else it is given.
        ("find . -name '*.rs'", &[]),
        ("find src -type f -print", &[]),
        // git reads only with the subcommands that never touch the worktree, the index or the
        // refs, and only in the shapes that ask a question.
        ("git status", &[]),
        ("git log --oneline -3", &[]),
        ("git diff HEAD", &[]),
        ("git ls-files", &[]),
        ("git rev-parse HEAD", &[]),
        ("git branch", &[]),
        ("git branch -a", &[]),
        ("git remote -v", &[]),
        ("git remote get-url origin", &[]),
        ("git remote show origin", &[]),
        ("git config --get user.name", &[]),
        ("git config --list", &[]),
        (
            "git log --output=log.txt",
            &[("git --output", "log.txt", WriteKind::InsideNew)],
        ),
        // A writing subcommand keeps its write even when it names a file as well.
        (
            "git checkout --output=log.txt",
            &[
                ("git --output", "log.txt", WriteKind::InsideNew),
                ("git checkout", "-", WriteKind::Unreadable),
            ],
        ),
        (
            "git checkout -- .",
            &[("git checkout", "-", WriteKind::Unreadable)],
        ),
        (
            "git switch other",
            &[("git switch", "-", WriteKind::Unreadable)],
        ),
        (
            "git restore README.md",
            &[("git restore", "-", WriteKind::Unreadable)],
        ),
        (
            "git reset --hard",
            &[("git reset", "-", WriteKind::Unreadable)],
        ),
        (
            "git clean -fdx",
            &[("git clean", "-", WriteKind::Unreadable)],
        ),
        ("git stash", &[("git stash", "-", WriteKind::Unreadable)]),
        (
            "git apply patch.diff",
            &[("git apply", "-", WriteKind::Unreadable)],
        ),
        ("git add .", &[("git add", "-", WriteKind::Unreadable)]),
        (
            "git rm notes_old.md",
            &[("git rm", "-", WriteKind::Unreadable)],
        ),
        // A push moves commits, not files: `network` says what it sends.
        ("git push", &[]),
        (
            "git worktree add ../x",
            &[("git worktree", "-", WriteKind::Unreadable)],
        ),
        (
            "git -C sub checkout -- .",
            &[("git checkout", "-", WriteKind::Unreadable)],
        ),
        (
            "git config user.name someone",
            &[("git config", "-", WriteKind::Unreadable)],
        ),
        (
            "git branch old-name",
            &[("git branch", "-", WriteKind::Unreadable)],
        ),
        (
            "git branch -d old-name",
            &[("git branch", "-", WriteKind::Unreadable)],
        ),
        (
            "git remote add origin https://example.com/x",
            &[("git remote", "-", WriteKind::Unreadable)],
        ),
        // The reading programs whose one option writes a file.
        (
            "sort -o sorted.txt notes_old.md",
            &[("sort -o", "sorted.txt", WriteKind::InsideNew)],
        ),
        (
            "sort -T work notes_old.md",
            &[("sort -T", "work", WriteKind::InsideNew)],
        ),
        (
            "uniq notes_old.md counts.txt",
            &[("uniq", "counts.txt", WriteKind::InsideNew)],
        ),
        (
            "tar --delete --file bundle.tar",
            &[("tar --delete", "bundle.tar", WriteKind::InsideNew)],
        ),
        (
            "tar xf bundle.tar --to-command=sh",
            &[("tar --to-command", "-", WriteKind::Unreadable)],
        ),
    ];
    for (script, expected) in cases {
        tree.check(script, expected);
    }
}

/// A symlink in the path is not a target: the write lands wherever the link points.
#[test]
fn a_target_through_a_symlink_is_unreadable() {
    let tree = Tree::new();
    tree.check("echo hi > link", &[(">", "link", WriteKind::Unreadable)]);
    let found = tree.findings("echo hi > link");
    assert_eq!(
        found[0].path,
        Some(tree.root.join("link")),
        "the link itself is named, only its kind is unknown"
    );
}

/// A script the grammar cannot read names no target at all, and says so.
#[test]
fn a_script_that_does_not_parse_is_unreadable() {
    let tree = Tree::new();
    for script in ["echo hi >", "echo hi > ("] {
        let found = tree.findings(script);
        assert_eq!(found.len(), 1, "{script}: {found:?}");
        assert_eq!(found[0].kind, WriteKind::Unreadable, "{script}");
        assert_eq!(found[0].path, None, "{script}");
    }
}

/// A `cd` inside a subshell moves that subshell's directory, not the one the commands after
/// it write into, so a relative target there cannot be placed.
#[test]
fn a_cd_in_a_subshell_leaves_relative_targets_unreadable() {
    let tree = Tree::new();
    tree.check(
        "(cd sub && echo > y) && echo > notes.md",
        &[(">", "-", WriteKind::Unreadable)],
    );
}

/// A plain argv is read as the words the program is handed, with no shell to expand them.
#[test]
fn a_plain_argv_is_read_as_written() {
    let tree = Tree::new();
    let argv = ["cp", "notes_old.md", "copied.md"]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let found = write_findings(&argv, &tree.context());
    assert_eq!(
        found,
        vec![WriteTarget {
            path: Some(tree.root.join("copied.md")),
            kind: WriteKind::InsideNew,
            how: "cp".to_string(),
            unpacks: None,
            removes: false,
            spelled: None,
        }]
    );
    // A word of an argv is literal even when it looks like something the shell would expand.
    let argv = ["rm", "-rf", "$DIR"]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let found = write_findings(&argv, &tree.context());
    assert_eq!(found[0].kind, WriteKind::InsideNew, "{found:?}");
    assert_eq!(found[0].path, Some(tree.root.join("$DIR")));
}

/// A write that names nothing outside the launch directory, and a file this session made, are
/// told apart from a file that was there before.
#[test]
fn the_three_inside_kinds_are_told_apart() {
    let tree = Tree::new();
    let context = tree.context();
    assert!(
        context
            .created_this_session
            .contains(&tree.root.join("scratch.txt"))
    );
    assert!(context.tracked.contains(&tree.root.join("README.md")));
    assert_eq!(
        tree.findings("echo > scratch.txt")[0].kind,
        WriteKind::InsideCreatedThisSession
    );
    assert_eq!(
        tree.findings("echo > README.md")[0].kind,
        WriteKind::InsideTracked
    );
    assert_eq!(
        tree.findings("echo > notes_old.md")[0].kind,
        WriteKind::InsideExisting
    );
    assert_eq!(
        tree.findings("echo > notes.md")[0].kind,
        WriteKind::InsideNew
    );
}

/// An empty `created_this_session` and `tracked`, as `core` leaves them when it could not read
/// either, only makes the answer more cautious.
#[test]
fn an_unknown_session_is_read_as_the_most_cautious_it_can_be() {
    let tree = Tree::new();
    let mut context = tree.context();
    context.created_this_session = HashSet::new();
    context.tracked = HashSet::new();
    let command = vec![
        "bash".to_string(),
        "-lc".to_string(),
        "echo > scratch.txt && echo > README.md".to_string(),
    ];
    let found = write_findings(&command, &context);
    assert_eq!(
        found.iter().map(|target| target.kind).collect::<Vec<_>>(),
        vec![WriteKind::InsideExisting, WriteKind::InsideExisting]
    );
}

/// Nothing in the table's "no writes" cases is a write, so a command that only reads names no
/// target at all.
#[test]
fn reading_names_no_target() {
    let tree = Tree::new();
    for script in [
        "cat notes_old.md",
        "grep -r TODO src",
        "curl -s https://example.com/x | head",
        "wget -q https://example.com/x -O -",
        "tar -tzf bundle.tar.gz",
        "sed -n 1p README.md",
        "tar -tvf bundle.tar",
        "unzip -c bundle.zip",
        "ls -la",
        "find . -name '*.rs' -print",
        "sort README.md",
        "uniq README.md",
        "sha256sum README.md",
        "git status",
        "git log --oneline -3",
        "git diff",
        "git ls-files",
        "git branch -a",
        "git remote -v",
        "git config --get user.name",
        "echo hi >&2",
    ] {
        assert!(tree.findings(script).is_empty(), "{script}");
    }
}

/// The rule the table must never break: a program that is not positively known to read is
/// reported, never left to silence. It is reported **once** — either as a write this module cannot
/// name, or as a program the network analyzer speaks for — and never as a command that writes
/// nothing. A program that reaches no network and is unknown to both analyzers is the network
/// module's `unknown tool`, because that module reads every program in the command and holds the
/// free-text channel that can name it.
#[test]
fn a_program_that_is_not_known_to_read_is_reported_once() {
    let tree = Tree::new();
    for script in [
        "make",
        "cargo build --release",
        "python3 -c 'import os'",
        "rg --pre unzip TODO src",
        "jq '. > \"out.json\"' README.md",
        "awk '{print > \"out.txt\"}' README.md",
        // The programs whose writes neither module can name, from either side.
        "cpio -i < bundle.cpio",
        "pax -r < bundle.pax",
        "7z a bundle.7z src",
        "zip bundle.zip src",
        "npm ci",
        "docker ps",
        "mktemp",
        "mv-not-known notes_old.md",
        "/usr/local/bin/deploy.sh",
    ] {
        let command = vec!["bash".to_string(), "-lc".to_string(), script.to_string()];
        let here = tree.findings(script);
        let there = network_findings(&command, &RiskContext::default()).effects;
        let named_here = here
            .iter()
            .filter(|target| target.kind == WriteKind::Unreadable)
            .count();
        let named_there = there
            .iter()
            .filter(|effect| matches!(effect, NetworkEffect::Unreadable { .. }))
            .count();
        assert_eq!(
            named_here + named_there,
            1,
            "{script}: writes {here:?}, network {there:?}"
        );
    }
    // A wrapper does not hide the write, and does not double it either: `make` is spoken for once.
    let found = tree.findings("sudo make install");
    assert!(found.is_empty(), "{found:?}");
}

/// The unpackers, in every spelling their programs accept. Each claims one write: the archive it
/// read and, when the words name one, the directory its members land in. The files themselves are
/// written inside the archive — they can be `../x`, absolute, or a symlink, and they land on
/// whatever is in the way — so none of these may ever come out `[YES]`, whatever the destination
/// looks like on its own.
#[test]
fn an_unpacker_names_its_archive_and_is_never_a_clean_read() {
    let tree = Tree::new();
    let cases: &[(&str, &str, Option<&str>)] = &[
        ("tar xf bundle.tar", "bundle.tar", None),
        ("tar -xf bundle.tar", "bundle.tar", None),
        ("tar xzf bundle.tar.gz", "bundle.tar.gz", None),
        ("tar -xzf bundle.tar.gz -C sub", "bundle.tar.gz", Some("sub")),
        (
            "tar --extract --file=bundle.tar --directory=sub",
            "bundle.tar",
            Some("sub"),
        ),
        ("unzip bundle.zip", "bundle.zip", None),
        ("unzip -o bundle.zip -d sub", "bundle.zip", Some("sub")),
        ("7z x bundle.7z", "bundle.7z", None),
        ("7za e bundle.7z", "bundle.7z", None),
        ("7z x bundle.7z -ounpacked", "bundle.7z", Some("unpacked")),
        ("ar x bundle.a", "bundle.a", None),
        ("jar xf bundle.jar", "bundle.jar", None),
        ("bsdtar -xf bundle.tar", "bundle.tar", None),
        ("python3 -m zipfile -e bundle.zip sub", "bundle.zip", Some("sub")),
        ("python3 -m tarfile -e bundle.tar sub", "bundle.tar", Some("sub")),
    ];
    for (script, archive, into) in cases {
        let found = tree.findings(script);
        assert_eq!(found.len(), 1, "{script}: {found:?}");
        let unpacks = found[0]
            .unpacks
            .as_ref()
            .unwrap_or_else(|| panic!("{script}: no unpacking claimed in {found:?}"));
        assert_eq!(unpacks.archive, *archive, "{script}: {found:?}");
        assert_eq!(unpacks.into.as_deref(), *into, "{script}: {found:?}");

        let command = vec!["bash".to_string(), "-lc".to_string(), script.to_string()];
        let assessment = assess_command(&command, &tree.context());
        assert_ne!(
            assessment.level,
            RiskLevel::Green,
            "{script}: {}",
            assessment.classifier_line()
        );
    }

    // A listing reads the archive and writes nothing, and so is not held anywhere.
    for script in [
        "tar tf bundle.tar",
        "tar tvf bundle.tar",
        "tar -tzf bundle.tar.gz",
        "unzip -l bundle.zip",
        "unzip -t bundle.zip",
        "unzip -p bundle.zip NOTES.txt",
        "7z l bundle.7z",
        "7z t bundle.7z",
        "ar t bundle.a",
        "jar tf bundle.jar",
    ] {
        let found = tree.findings(script);
        assert!(found.is_empty(), "{script}: {found:?}");
    }
}

/// The names `-O` and `-P` take from a URL: the last part of its path, without a query.
#[test]
fn a_name_taken_from_a_url() {
    assert_eq!(
        super::url_file_name("https://x.example/a/pkg.tgz"),
        Some("pkg.tgz")
    );
    assert_eq!(
        super::url_file_name("https://x.example/a/pkg.tgz?x=1#f"),
        Some("pkg.tgz")
    );
    assert_eq!(super::url_file_name("https://x.example/"), None);
}

/// Only a leading word that names an action is a `tar` option bundle: a dashed word, a file and
/// the absence of a word are not.
#[test]
fn a_leading_tar_word_is_options_only_when_it_names_an_action() {
    assert_eq!(
        super::tar_option_bundle(&[Some("xf"), Some("b.tar")]),
        Some("xf")
    );
    assert_eq!(
        super::tar_option_bundle(&[Some("tvf"), Some("b.tar")]),
        Some("tvf")
    );
    for args in [
        vec![Some("-xf"), Some("b.tar")],
        vec![Some("notes.md")],
        vec![Some("backup.tar")],
        vec![None],
        vec![],
    ] {
        assert_eq!(super::tar_option_bundle(&args), None, "{args:?}");
    }
}

/// A command that runs outside the launch directory — the model asked for another `workdir` —
/// writes outside it, even when the target is a bare name with nothing to say about where it is.
#[test]
fn a_command_running_outside_the_launch_directory_writes_outside_it() {
    let tree = Tree::new();
    let mut context = tree.context();
    context.cwd = tree.base.join("outside");

    let found = tree.findings_in("echo x > newfile", &context);
    assert_eq!(
        found,
        vec![WriteTarget {
            path: Some(tree.base.join("outside/newfile")),
            kind: WriteKind::OutsideNew,
            how: ">".to_string(),
            unpacks: None,
            removes: false,
            spelled: None,
        }]
    );

    let found = tree.findings_in("echo x > there.txt", &context);
    assert_eq!(found[0].kind, WriteKind::OutsideExisting, "{found:?}");

    // And the same for a target written as an absolute path elsewhere.
    let found = tree.findings_in("echo x > {ROOT}/fresh.md", &context);
    assert_eq!(found[0].kind, WriteKind::InsideNew, "{found:?}");
}

/// With no launch directory and no writable root to stand in for one — as `core` leaves it when
/// it cannot tell where the session started — inside and outside cannot be told apart, so the
/// write is named but no kind is claimed for it.
#[test]
fn an_unnamed_launch_directory_claims_no_kind() {
    let tree = Tree::new();
    let mut context = tree.context();
    context.launch_dir = None;
    context.writable_roots.clear();

    let found = tree.findings_in("echo x > notes.md", &context);
    assert_eq!(found[0].kind, WriteKind::Unreadable, "{found:?}");
    assert_eq!(found[0].path, Some(tree.root.join("notes.md")));
}

/// The review's randomized sweep: two hundred thousand scripts made of the words that decide a
/// write, read through the parser and the classifier, must never panic and never hang.
#[test]
fn review_sweep_never_panics() {
    let pieces = [
        ">",
        ">>",
        "&>",
        ">|",
        "2>",
        "2>&1",
        "<",
        "<<EOF",
        "EOF",
        "tee",
        "-a",
        "cp",
        "mv",
        "rm",
        "-rf",
        "sed",
        "-i",
        "tar",
        "xf",
        "-C",
        "curl",
        "-o",
        "-O",
        "wget",
        "-P",
        "git",
        "clone",
        "cd",
        "..",
        "~",
        "~/x",
        "/",
        "/etc/x",
        "./a",
        "a/b",
        "$(",
        ")",
        "`",
        "\"",
        "'",
        "\\",
        "é",
        "日本",
        "💥",
        "",
        " ",
        "\n",
        "|",
        ";",
        "&&",
        "{",
        "}",
        "(",
        ")",
        "sudo",
        "env",
        "xargs",
        "bash",
        "-c",
        "install",
        "-D",
        "ln",
        "-s",
        "touch",
        "mkdir",
        "-p",
        "dd",
        "of=x",
        "rsync",
        "chmod",
        "truncate",
        "$HOME",
        "${X}",
        "*",
        "?",
        "[",
        "--",
        "-",
        "-t",
        "--target-directory=/x",
        "pushd",
        "popd",
    ];
    let ctx = RiskContext {
        cwd: PathBuf::from("/nonexistent/proj"),
        writable_roots: vec![
            PathBuf::from("/nonexistent/proj"),
            PathBuf::from("/nonexistent/other"),
        ],
        launch_dir: Some(PathBuf::from("/nonexistent/proj")),
        home: Some(PathBuf::from("/nonexistent/home")),
        created_this_session: HashSet::new(),
        tracked: HashSet::new(),
    };
    let mut seed: u64 = 0x2545f4914f6cdd1d;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..200000 {
        let n = (next() % 12) as usize;
        let words: Vec<String> = (0..n)
            .map(|_| pieces[(next() % pieces.len() as u64) as usize].to_string())
            .collect();
        let script = words.join(if next() % 3 == 0 { "" } else { " " });
        let _ = write_findings(&["bash".to_string(), "-lc".to_string(), script], &ctx);
        let _ = write_findings(&words, &ctx);
    }
}
