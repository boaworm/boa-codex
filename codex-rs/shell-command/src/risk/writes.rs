//! boa-codex (classifier): where a command writes and whose file that is.
//!
//! [`write_findings`] reads the command with the same bash grammar the approval code uses
//! and names every file it writes: the target of a `>`/`>>`/`&>`/`>|`/`2>` redirection, of
//! `tee`, of `cp`/`mv`/`install`/`ln`, of `dd of=`, of an in-place `sed`/`perl`, of
//! `touch`/`truncate`/`mkdir`/`rm`/`chmod`, of an extracted `tar`/`unzip`, and the output
//! options of `curl` and `wget`. A leading `cd <dir> &&` moves the directory that relative
//! targets resolve against, as it moves the directory the command runs in.
//!
//! For each target it also says whose file that is, from what [`RiskContext`] knows of the
//! session: created by it, tracked by git, already there, or new; inside the launch
//! directory, in a root the session opened up, or outside it.
//!
//! A command that is not positively known to read is a command that writes: a program with no
//! rule here and no place in [`READ_ONLY_PROGRAMS`] yields a target whose kind is `Unreadable`
//! rather than no target at all, because a program this module has never heard of must never
//! read as one that "writes nothing". The one exception is a program the network analyzer
//! [speaks for](network::speaks_for) — an interpreter, a runner such as `xargs`, a
//! downloader-and-runner such as `docker`, or a program neither analyzer has a rule for. That
//! module says the one sentence about it, so this one stays quiet and the command is not
//! reported twice. Quiet here is only ever allowed for those programs, and only because that
//! sentence holds the verdict at `[CHECK]`; a program whose business is local files is never
//! left to it. A shell is among them, which is why this module reads the script of
//! `bash -c '…'` for its writes: the writes inside it are this module's business.
//!
//! The only I/O is file metadata: nothing is read, written or run. A target that cannot be
//! read for certain — a computed name, a symlink anywhere in the path, a script the grammar
//! cannot read — is `Unreadable` and never a guess, because a wrong GREEN is the worst thing
//! this module can do.

use std::fs;
use std::io;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

use tree_sitter::Node;

use super::RiskContext;
use super::network;
use crate::bash::extract_bash_command;
use crate::bash::parse_literal_shell_word;
use crate::bash::try_parse_shell;

/// Writing to one of these is not writing to a file the classifier has to place.
const NOT_A_FILE: [&str; 3] = ["/dev/null", "/dev/stdout", "/dev/stderr"];

/// Redirection operators that write to a file.
const WRITE_OPERATORS: [&str; 6] = [">", ">>", ">&", "&>", "&>>", ">|"];

/// Redirections that only read, or that only close a descriptor.
const READ_OPERATORS: [&str; 4] = ["<", "<&", "<&-", ">&-"];

/// A command that runs a program the words do not name, so what it writes is unknown too.
const HOW_UNKNOWN_PROGRAM: &str = "a program the words do not name";

/// A script the grammar cannot read at all.
const HOW_UNREADABLE_SCRIPT: &str = "a command that cannot be parsed";

/// A redirection whose operator or target the words do not place.
const HOW_UNPLACED_REDIRECT: &str = "a redirection the words cannot place";

/// Programs that run the words after their own options, so they write what those words write.
const WRAPPERS: [&str; 6] = ["sudo", "doas", "timeout", "gtimeout", "nice", "nohup"];

/// Shells whose `-c` script is a script, read here for its writes the way the network analyzer
/// reads it for the tools it runs.
const SHELLS: [&str; 6] = ["sh", "bash", "zsh", "ksh", "dash", "fish"];

/// The options of a wrapper that take the word after them as their value.
const WRAPPER_VALUES: [&str; 8] = ["-u", "-g", "-C", "-p", "-D", "-t", "-k", "-s"];

/// The programs that only read the files they are given and print, with no option that puts a
/// word in a file. This is the whole of what the classifier is willing to call a read: anything
/// else yields a write it cannot name, so a program belongs here only on the confidence that no
/// flag of it writes. The near misses are why the list is short — `sort -o FILE` and
/// `uniq IN OUT` write, `time -o FILE` writes, `env VAR=1 rm` runs a program, `awk` and `perl`
/// write from inside their own program text, `gzip` and its cousins rewrite the file they
/// compress, `date -s` and `hostname NAME` change the machine, and `rg --pre` runs a program of
/// its own. None of those stands here, and neither does any program whose options this module has
/// not read.
const READ_ONLY_PROGRAMS: &[&str] = &[
    "(",
    // Decompress to standard output; the file they read is left as it is.
    "zcat",
    "gzcat",
    "xzcat",
    "lzcat",
    "bzcat",
    "zstdcat",
    "lz4cat",
    ":",
    "[",
    "alias",
    "basename",
    "base32",
    "base64",
    "b2sum",
    "cal",
    "cat",
    "cksum",
    "cmp",
    "comm",
    "cut",
    "declare",
    "df",
    "diff",
    "dir",
    "dirname",
    "du",
    "echo",
    "expand",
    "export",
    "expr",
    "false",
    "fgrep",
    "file",
    "fold",
    "getconf",
    "grep",
    "head",
    "help",
    "hexdump",
    "id",
    "join",
    "jobs",
    "local",
    "locale",
    "ls",
    "md5sum",
    "nl",
    "nproc",
    "od",
    "paste",
    "printenv",
    "printf",
    "pwd",
    "readonly",
    "readlink",
    "realpath",
    "rev",
    "seq",
    "set",
    "sha1sum",
    "sha224sum",
    "sha256sum",
    "sha384sum",
    "sha512sum",
    "shift",
    "sleep",
    "stat",
    "strings",
    "sum",
    "tac",
    "tail",
    "test",
    "tr",
    "tree",
    "true",
    "tty",
    "type",
    "uname",
    "unexpand",
    "unset",
    "uptime",
    "vdir",
    "wc",
    "whereis",
    "which",
    "whoami",
    "yes",
];

/// Where one write lands, relative to the launch directory and the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteKind {
    /// Inside the launch directory (or a writable root), a file this session created.
    InsideCreatedThisSession,
    /// Inside the launch directory, a file git tracks.
    InsideTracked,
    /// Inside the launch directory, an existing file that is neither of the above.
    InsideExisting,
    /// Inside the launch directory, a file that does not exist yet.
    InsideNew,
    /// Outside the launch directory, inside a place the session already opened up.
    OutsideOpenedUp,
    /// Outside the launch directory, a file that does not exist yet.
    OutsideNew,
    /// Outside the launch directory, an existing file.
    OutsideExisting,
    /// A target that cannot be read for certain (computed, through a symlink, ...).
    Unreadable,
}

/// One write the command makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteTarget {
    /// The target, resolved lexically against the working directory, when it can be read.
    pub path: Option<PathBuf>,
    pub kind: WriteKind,
    /// How it writes: `>`, `>>`, `tee`, `cp`, `curl -o`, `rm`, ...
    pub how: String,
    /// Set for a command that unpacks an archive: which files appear is written inside the
    /// archive, where they can be `../x`, absolute, or a symlink, and they overwrite whatever is
    /// in the way. Only the destination is in the words, so the write names the archive and
    /// says that what lands is not readable.
    pub unpacks: Option<Unpacks>,
    /// True when the program leaves no file behind at this target: `rm`, and the compressors,
    /// which replace `notes.md` with `notes.md.gz`.
    pub removes: bool,
    /// For a target whose name is only known when the command runs: the name as the script
    /// spells it (`tmp/Release-$p`), when exactly one computed word of the command reads as a
    /// path. Shown as written, never resolved: `$p` may hold `../x`, so not even the directory
    /// is promised.
    pub spelled: Option<String>,
}

/// The archive one command unpacks, and the directory its members land in, both as the words
/// spell them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unpacks {
    /// The archive: `a.tar`.
    pub archive: String,
    /// The directory the words name with `tar -C`, `unzip -d` or `7z -o`; `None` when the members
    /// land where the command runs.
    pub into: Option<String>,
}

/// A write whose target cannot be read for certain.
fn unreadable(how: &str) -> WriteTarget {
    WriteTarget {
        path: None,
        kind: WriteKind::Unreadable,
        how: how.to_string(),
        unpacks: None,
        removes: false,
        spelled: None,
    }
}

/// The writes of `command`, in the order the command writes them.
pub fn write_findings(command: &[String], ctx: &RiskContext) -> Vec<WriteTarget> {
    let mut scan = Scan::new(ctx);
    scan.command(command);
    scan.targets
}

/// One command's writes, and the directory its relative targets resolve against.
struct Scan<'a> {
    ctx: &'a RiskContext,
    /// The directory the command runs in, moved by the `cd <dir> &&` in front of it.
    dir: PathBuf,
    /// False once a `cd` has moved that directory in a way the words do not say.
    dir_is_known: bool,
    targets: Vec<WriteTarget>,
    /// How many `bash -c '…'` deep the current script is, so a script nested deeper than the
    /// network analyzer reads is not read here either: what one module stops short of, the other
    /// says out loud instead of leaving to silence.
    depth: usize,
    /// The one computed word of the current command that reads as a path, as the script spells
    /// it; `None` when there is none, or more than one and which is meant cannot be told.
    computed_path: Option<String>,
}

impl<'a> Scan<'a> {
    fn new(ctx: &'a RiskContext) -> Self {
        Self {
            ctx,
            dir: ctx.cwd.clone(),
            dir_is_known: true,
            targets: Vec::new(),
            depth: 0,
            computed_path: None,
        }
    }

    fn command(&mut self, command: &[String]) {
        let Some((_shell, script)) = extract_bash_command(command) else {
            // Not a shell script: the argv *is* what the program is handed, so every word of
            // it can be read as it stands.
            let words: Vec<Option<&str>> = command.iter().map(|word| Some(word.as_str())).collect();
            match words.split_first() {
                Some((Some(program), args)) => self.program(program, args),
                Some((None, _)) | None => self.push(unreadable(HOW_UNKNOWN_PROGRAM)),
            }
            return;
        };
        self.script(script);
    }

    /// The writes of a shell script, in the order the script writes them.
    fn script(&mut self, script: &str) {
        let Some(tree) = try_parse_shell(script) else {
            self.push(unreadable(HOW_UNREADABLE_SCRIPT));
            return;
        };
        let root = tree.root_node();
        if root.has_error() {
            self.push(unreadable(HOW_UNREADABLE_SCRIPT));
            return;
        }
        let mut nodes = Vec::new();
        collect(root, &mut nodes);
        nodes.sort_by_key(Node::start_byte);
        for node in nodes {
            match node.kind() {
                "command" => self.command_node(node, script),
                "file_redirect" => self.file_redirect(node, script),
                _ => {}
            }
        }
    }

    /// What one command writes, and the `cd` that moves the directory the rest writes into.
    fn command_node(&mut self, node: Node<'_>, script: &str) {
        let program = command_name(node, script);
        let owned = command_arguments(node, script);
        let args: Vec<Option<&str>> = owned.iter().map(|word| word.as_deref()).collect();
        self.computed_path = computed_path_spelling(node, script);
        if program.as_deref().map(program_name) == Some("cd") {
            self.change_directory(node, &args);
            return;
        }
        match program.as_deref() {
            Some(program) => self.program(program, &args),
            // What runs is only known when the command runs, so what it writes is unknown.
            None => self.push(unreadable(HOW_UNKNOWN_PROGRAM)),
        }
    }

    /// A `cd <dir> &&` in front of the script moves the directory the rest resolves against.
    /// Any other `cd` — inside a subshell or a loop, or to a directory only known at run
    /// time — leaves what follows in a directory the words do not say, so from there on a
    /// relative target cannot be placed.
    fn change_directory(&mut self, node: Node<'_>, args: &[Option<&str>]) {
        let target = match args.first() {
            // `cd` on its own goes to the home directory.
            None => self.home_dir(),
            Some(target) => target.and_then(|target| self.expand_home(target)),
        };
        if !(front_of_script(node) && joined_by_and(node) && chain_uses_only_and(node)) {
            self.dir_is_known = false;
            return;
        }
        match target {
            Some(target) if target.is_absolute() => self.dir = normalize(&target),
            // A relative `cd` moves the directory the command already runs in.
            Some(target) if self.dir_is_known => self.dir = normalize(&self.dir.join(target)),
            // From an unknown directory a relative `cd` leads somewhere unknown too.
            Some(_) => {}
            None => self.dir_is_known = false,
        }
    }

    /// What one program writes, with the wrappers that only run another program read
    /// through: `sudo rm -rf build` deletes `build`.
    fn program(&mut self, program: &str, args: &[Option<&str>]) {
        let (program, args) = match unwrap_wrapper(program_name(program), args) {
            Some(inner) => inner,
            // The wrapper's own words hide the program it runs.
            None => {
                self.push(unreadable(HOW_UNKNOWN_PROGRAM));
                return;
            }
        };
        // `/bin/rm` is `rm` to the rules here, and so is `sudo /bin/rm`.
        let program = program_name(program);
        match program {
            "tee" => self.tee(&args),
            "cp" | "mv" | "ln" => self.copy_like(program, &args),
            "install" => self.install(&args),
            "dd" => self.dd(&args),
            "sed" => self.sed(&args),
            "perl" => self.perl(&args),
            // They print. What such a program writes, it writes from inside its own text, which
            // is read here for that and for nothing else.
            "jq" => self.prints_unless_its_text_writes("jq", &args, &JQ),
            "awk" => self.prints_unless_its_text_writes("awk", &args, &AWK),
            // A search writes no file; two of its options run a program of the search's own.
            "rg" => self.searcher(&args),
            // An upload writes on the other machine, and reads the files named here.
            "scp" => self.upload(&args),
            "touch" => self.every_operand("touch", &args, &TOUCH),
            "mkdir" => self.every_operand("mkdir", &args, &MKDIR),
            "rmdir" => self.every_operand("rmdir", &args, &RMDIR),
            "rm" => self.every_operand("rm", &args, &RM),
            "truncate" => self.every_operand("truncate", &args, &TRUNCATE),
            "chmod" | "chown" | "chgrp" => self.owner_or_mode(program, &args),
            "tar" | "bsdtar" | "gtar" => self.tar(&args),
            "unzip" => self.unzip(&args),
            // The unpackers: the archive and the destination are in the words, the files inside
            // the archive are not.
            program if extractor_for(program).is_some() => {
                let shape = extractor_for(program).expect("just looked the name up");
                self.extractor(program, &args, shape);
            }
            program if compressor_for(program).is_some() => {
                let suffix = compressor_for(program).expect("just looked the name up");
                self.compressor(program, &args, suffix);
            }
            // `python -m zipfile -e ARCHIVE DIR` unpacks, and says so plainly; whatever else a
            // python does is `network`'s to speak about, which holds it at `[CHECK]`.
            program if program.starts_with("python") => self.python_archives(&args),
            "curl" => self.curl(&args),
            "wget" => self.wget(&args),
            "find" => self.find(&args),
            "git" => self.git(&args),
            "sort" => self.sort(&args),
            "uniq" => self.uniq(&args),
            // `bash -c 'rm x'` writes what `rm x` writes: the script is read for its writes, as
            // the network analyzer reads it for the tools it runs. A shell whose words are not a
            // readable `-c` script says nothing here, and `network` speaks for the shell itself.
            program if SHELLS.contains(&program) => self.nested_script(&args),
            // Everything else: a program is let off with no write only when it is known to read.
            // An unknown one writes something whose target the words do not give — silence here
            // would read as "this command writes nothing", the one wrong answer. The one program
            // let off unknown is the one `network` reports, so that it is named once and not twice.
            other if READ_ONLY_PROGRAMS.contains(&other) => {}
            other if network::speaks_for(other, &words_owned(&args)) => {}
            other => self.push(unreadable(&format!("a write by {other}"))),
        }
    }

    /// The writes of the script a shell is handed: `bash -c 'rm x'` writes what `rm x` writes.
    /// A `-c` whose script the words do not give, and a script named as a file, are left to
    /// `network`, which speaks for the shell and says that it cannot read what the shell runs.
    fn nested_script(&mut self, args: &[Option<&str>]) {
        let Some(script) = nested_c_script(args) else {
            return;
        };
        if self.depth >= network::MAX_NESTED_SHELLS {
            // The same depth the network analyzer stops at, and it says so there.
            return;
        }
        let depth = self.depth;
        self.depth += 1;
        self.script(&script);
        self.depth = depth;
    }

    /// The writes of a program that writes every operand it is given: `touch a b`,
    /// `rm -r a b`, `mkdir a b`.
    fn every_operand(&mut self, how: &str, args: &[Option<&str>], options: &Options) {
        let words = split(args, options);
        self.operand_writes(how, &words);
    }

    /// `tee` writes every file it is given; `-a` appends to them instead of truncating.
    fn tee(&mut self, args: &[Option<&str>]) {
        let words = split(args, &TEE);
        let how = if words.has("-a") || words.has("--append") {
            "tee -a"
        } else {
            "tee"
        };
        // `tee - FILE` keeps one copy on stdout: that `-` is not a file it writes.
        let files: Vec<Option<&str>> = words
            .operands
            .iter()
            .copied()
            .filter(|word| *word != Some("-"))
            .collect();
        self.operand_writes(
            how,
            &Words {
                operands: files,
                ..words
            },
        );
    }

    /// The writes of a program whose operands are all targets, `tee` and `touch` among them.
    fn operand_writes(&mut self, how: &str, words: &Words<'_>) {
        // An option that cannot be placed could have taken the next word as its value, which
        // would make that word an operand that is not one.
        if words.unknown_option {
            self.push(unreadable(how));
            return;
        }
        for operand in &words.operands {
            self.target(how, *operand);
        }
    }

    /// The writes of `cp`, `mv` and `ln`: the last operand, or the directory `-t` names.
    fn copy_like(&mut self, program: &str, args: &[Option<&str>]) {
        let options = match program {
            "ln" => &LN,
            "mv" => &MV,
            _ => &CP,
        };
        let words = split(args, options);
        if let Some(target) = words
            .value("-t")
            .or_else(|| words.value("--target-directory"))
        {
            self.target(program, target);
            return;
        }
        let Some(operands) = self.operands_by_position(program, &words) else {
            return;
        };
        // `cp a b dir/` writes into `dir`; in every shape the last operand is where the write
        // lands. `ln -s target link` writes the link.
        if let Some(target) = operands.last() {
            self.target(program, Some(target));
        }
    }

    /// `install` writes its last operand, except with `-d`, which makes every one of them.
    fn install(&mut self, args: &[Option<&str>]) {
        let words = split(args, &INSTALL);
        if let Some(target) = words
            .value("-t")
            .or_else(|| words.value("--target-directory"))
        {
            self.target("install", target);
            return;
        }
        let directory = words.has("-d") || words.has("--directory");
        let Some(operands) = self.operands_by_position("install", &words) else {
            return;
        };
        if directory {
            for operand in operands {
                self.target("install -d", Some(operand));
            }
            return;
        }
        // One operand alone gives no destination: where `install` puts the file is the
        // program's own choice, so the write cannot be named.
        if operands.len() > 1
            && let Some(target) = operands.last()
        {
            self.target("install", Some(target));
        }
    }

    /// `dd of=PATH`; its other words are reads and settings.
    fn dd(&mut self, args: &[Option<&str>]) {
        let words = split(args, &DD);
        let mut named = false;
        let mut hidden = false;
        for operand in &words.operands {
            match operand {
                Some(operand) => {
                    if let Some(target) = operand.strip_prefix("of=") {
                        named = true;
                        // `of=-` is stdout, as `tar -f -` is.
                        if target != "-" {
                            self.target("dd of=", Some(target));
                        }
                    }
                }
                // A computed word could be the `of=` of its own.
                None => hidden = true,
            }
        }
        if hidden && !named {
            self.push(unreadable("dd of="));
        }
    }

    /// `sed -i` rewrites the files it is given; without `-i` sed only prints.
    fn sed(&mut self, args: &[Option<&str>]) {
        let words = split(args, &SED);
        if !words.has("-i") && !words.has("--in-place") {
            return;
        }
        // Without `-e` or `-f` the first operand is the script, not a file.
        let script = usize::from(
            !(words.has("-e")
                || words.has("--expression")
                || words.has("-f")
                || words.has("--script-file")),
        );
        self.positional("sed -i", &words, script);
    }

    /// `perl -i` rewrites the files it is given.
    fn perl(&mut self, args: &[Option<&str>]) {
        let words = split(args, &PERL);
        if !words.has("-i") {
            return;
        }
        // Without `-e` the first operand is the program text.
        let script = usize::from(!(words.has("-e") || words.has("-E")));
        self.positional("perl -i", &words, script);
    }

    /// `jq` and `awk` print what they are asked for. The one way either writes a file is from
    /// inside the program text it is handed — `print > "out.txt"`, `. > "a.json"`,
    /// `system("cp a b")` — so the text is read for that, and for nothing else. A text the words
    /// do not give is the same story: what it writes cannot be read either.
    fn prints_unless_its_text_writes(
        &mut self,
        program: &str,
        args: &[Option<&str>],
        options: &Options,
    ) {
        let words = split(args, options);
        // A program read out of a file, a program handed in by `--source`, and gawk's in-place
        // edit, which rewrites every file it is given.
        if words.unknown_option
            || words.has("-f")
            || words.has("--file")
            || words.has("--from-file")
            || words.has("--source")
            || words.has("-i")
            || words.has("--in-place")
        {
            self.push(unreadable(program));
            return;
        }
        let hides_a_write = words
            .operands
            .iter()
            .any(|operand| operand.is_none_or(|text| writes_from_its_text(text)));
        if hides_a_write {
            self.push(unreadable(program));
        }
    }

    /// `rg` prints what it finds and has no option that puts a word in a file. Two options make
    /// it run a program of its own, and what that program writes is not in these words.
    fn searcher(&mut self, args: &[Option<&str>]) {
        let words = split(args, &RG);
        if words.has("--pre") || words.has("--pre-glob") || words.has("--hostname-bin") {
            self.push(unreadable("rg with a program of its own"));
        }
    }

    /// `scp`: the last word is where the copy lands. When it names another machine the command
    /// uploads, and the files named here are only read; when it names a path here the copy is a
    /// download, and that path is the write.
    fn upload(&mut self, args: &[Option<&str>]) {
        let words = split(args, &SCP);
        let Some(operands) = self.operands_by_position("scp", &words) else {
            return;
        };
        let Some(last) = operands.last().copied() else {
            return;
        };
        // Nothing lands on this machine: the words before it name the files it reads.
        if network::names_a_remote(last) {
            return;
        }
        self.target("scp", Some(last));
    }

    /// `chmod MODE FILE...` and `chown WHO FILE...`: the first operand is the mode or the
    /// owner, and the rest are the files it applies them to.
    fn owner_or_mode(&mut self, program: &str, args: &[Option<&str>]) {
        let options = if program == "chmod" { &CHMOD } else { &CHOWN };
        self.positional(program, &split(args, options), 1);
    }

    /// The operands after the first `skip`, which a program spends on a script or a mode.
    fn positional(&mut self, how: &str, words: &Words<'_>, skip: usize) {
        let Some(operands) = self.operands_by_position(how, words) else {
            return;
        };
        for operand in operands.get(skip.min(operands.len())..).unwrap_or_default() {
            self.target(how, Some(operand));
        }
    }

    /// The operands of a program whose write stands or falls by their position: an option
    /// that cannot be placed, or a word whose value is only known at run time, means the
    /// target cannot be named either.
    fn operands_by_position<'w>(&mut self, how: &str, words: &Words<'w>) -> Option<Vec<&'w str>> {
        match words.literal() {
            Some(operands) if !words.unknown_option && !words.unreadable => Some(operands),
            _ => {
                self.push(unreadable(how));
                None
            }
        }
    }

    /// `tar -x` unpacks into `-C DIR` or the directory it runs in; `tar -c` writes the
    /// archive that `-f` names.
    fn tar(&mut self, args: &[Option<&str>]) {
        // `tar xf bundle.tar` is `tar -xf bundle.tar`: tar reads its options from a leading
        // word of bare letters. Only the first word, and only one that names an action, so a
        // file spelled with ordinary letters stays the file it is.
        let bundle = tar_option_bundle(args).map(|bundle| format!("-{bundle}"));
        let mut args = args.to_vec();
        if let Some(bundle) = bundle.as_deref() {
            args[0] = Some(bundle);
        }
        let words = split(&args, &TAR);
        let listing = words.has("-t") || words.has("--list");
        let extracting = words.has("-x") || words.has("--extract") || words.has("--get");
        // `--to-command` and a checkpoint action hand every member to a program of tar's own
        // choosing, which writes what it writes; a listing prints and runs nothing.
        if !listing
            && (words.has("--to-command")
                || words.values.iter().any(|(name, value)| {
                    name == "--checkpoint-action"
                        && value.is_some_and(|value| value.starts_with("exec"))
                }))
        {
            self.push(unreadable("tar --to-command"));
            return;
        }
        if extracting && !listing {
            // Which files the archive holds is written inside it: they can be `../x`, absolute, or
            // a symlink, and they land on whatever is in the way. Only the destination is in the
            // words, so the archive and the destination are all this claims.
            let archive = match words.value("-f").or_else(|| words.value("--file")) {
                Some(Some(name)) if name != "-" => Some(name),
                // With no `-f` tar reads a tape or a stdin nobody named here.
                Some(_) | None => None,
            };
            return match (archive, words.value("-C").or_else(|| words.value("--directory"))) {
                (Some(archive), Some(Some(directory))) => {
                    self.unpacks("tar -x", archive, Some(directory))
                }
                (Some(archive), None) => self.unpacks("tar -x", archive, None),
                // An archive, or a destination, that only the run names: so does every file.
                (None, _) | (_, Some(None)) => self.push(unreadable("tar -x")),
            };
        }
        // `--delete` rewrites the archive itself.
        if words.has("--delete") {
            return match words.value("-f").or_else(|| words.value("--file")) {
                Some(Some(target)) if target != "-" => self.target("tar --delete", Some(target)),
                Some(_) | None => self.push(unreadable("tar --delete")),
            };
        }
        let creating = words.has("-c")
            || words.has("--create")
            || words.has("-r")
            || words.has("--append")
            || words.has("-A")
            || words.has("--catenate");
        if !creating {
            return;
        }
        match words.value("-f").or_else(|| words.value("--file")) {
            // `-`, and no `-f` at all, both send the archive to stdout.
            Some(Some(target)) if target != "-" => self.target("tar -c", Some(target)),
            Some(None) => self.push(unreadable("tar -c")),
            Some(Some(_)) | None => {}
        }
    }

    /// `unzip` unpacks into `-d DIR` or the directory it runs in; the listing options read.
    fn unzip(&mut self, args: &[Option<&str>]) {
        let words = split(args, &UNZIP);
        // The listing options read the archive; `-c` and `-p` print a member to stdout.
        if words.has("-l")
            || words.has("-t")
            || words.has("-v")
            || words.has("-Z")
            || words.has("-c")
            || words.has("-p")
        {
            return;
        }
        // The archive is the first word, `-d` says where the members land.
        let archive = words.operands.iter().copied().flatten().next();
        match (archive, words.value("-d")) {
            (Some(archive), Some(Some(directory))) => self.unpacks("unzip", archive, Some(directory)),
            (Some(archive), None) => self.unpacks("unzip", archive, None),
            (None, _) | (_, Some(None)) => self.push(unreadable("unzip")),
        }
    }

    /// A program from [`EXTRACTORS`] that unpacks an archive: `7z x`, `cpio -i`, `pax -r`, `ar x`,
    /// `jar xf`. What it unpacks is the same write whatever the program: the archive and the
    /// destination are in the words, the files inside are not. Everything else these programs do —
    /// `7z a`, `ar r`, `cpio -o` — writes something this module has no rule for.
    fn extractor(&mut self, program: &str, args: &[Option<&str>], shape: &Extractor) {
        let options = Options {
            with_value: shape.with_value,
            flags: &[],
            attached: shape.attached,
            positional: false,
        };
        let words = split(args, &options);
        // The action: the first word for `7z x` and `ar x`, an option for `cpio -i` and `pax -r`.
        let action = if shape.action_word {
            words
                .operands
                .first()
                .copied()
                .flatten()
                .or_else(|| words.flags.iter().map(String::as_str).next())
        } else {
            words
                .flags
                .iter()
                .map(String::as_str)
                .find(|flag| shape.unpacks.contains(flag) || shape.lists.contains(flag))
        };
        let Some(action) = action else {
            return self.push(unreadable(&format!("a write by {program}")));
        };
        // The action carries its own letters with it — `jar xf`, `ar xs` — so it is matched as a
        // prefix. The word-first programs are written in the table without their dash and the
        // option-first ones with it, so the dash is off both sides before they are compared.
        let letters = action.trim_start_matches('-');
        let says = |words: &[&str]| {
            words
                .iter()
                .any(|word| letters.starts_with(word.trim_start_matches('-')))
        };
        if says(shape.lists) {
            return;
        }
        if !says(shape.unpacks) {
            return self.push(unreadable(&format!("a write by {program}")));
        }
        let archive = shape
            .archive_option
            .iter()
            .find_map(|option| words.value(option))
            .flatten()
            .or_else(|| {
                if !shape.archive_is_operand {
                    return None;
                }
                // The action comes first and the archive right after it, unless the action came in
                // as an option and every word is a file.
                let after = usize::from(
                    words
                        .operands
                        .first()
                        .is_some_and(|word| word.is_some_and(|word| !word.starts_with('-'))),
                );
                words.operands.iter().skip(after).copied().flatten().next()
            });
        let into = shape.into.iter().find_map(|option| words.value(option));
        let how = format!("{program} {action}");
        match (archive, into) {
            (Some(archive), Some(Some(directory))) => self.unpacks(&how, archive, Some(directory)),
            (Some(archive), None) => self.unpacks(&how, archive, None),
            (None, _) | (_, Some(None)) => self.push(unreadable(&how)),
        }
    }

    /// The compressors and what they do to each file they are given: `gzip notes.md` writes
    /// `notes.md.gz` and leaves no `notes.md` behind; `gunzip notes.md.gz` runs the other way and
    /// writes `notes.md`. The name is worked out from the operand, so it can be named. `-c` prints
    /// and writes no file, `-t` and `-l` only look, `-k` keeps the file that was read, and `zstd`
    /// keeps it unless `--rm` says otherwise. What this rule does not read — `-S` with a suffix of
    /// its own, `-r` through a tree, an option it has never seen — is one write whose target the
    /// words do not give, which is the answer that is never wrong.
    fn compressor(&mut self, program: &str, args: &[Option<&str>], suffix: &str) {
        let words = split(args, &COMPRESS);
        if words.has("-c")
            || words.has("--stdout")
            || words.has("--to-stdout")
            || words.has("-t")
            || words.has("--test")
            || words.has("-l")
            || words.has("--list")
        {
            return;
        }
        let give_up = || unreadable(&format!("a write by {program}"));
        // `-S` picks its own suffix, so the name below is not the one the program will use, and
        // `-r` walks a tree whose files the words do not list.
        if words.unknown_option
            || words.has("-S")
            || words.has("--suffix")
            || words.has("-r")
            || words.has("--recursive")
        {
            self.push(give_up());
            return;
        }
        let Some(operands) = words.literal() else {
            self.push(give_up());
            return;
        };
        let inputs: Vec<&str> = operands.into_iter().filter(|word| *word != "-").collect();
        if inputs.is_empty() {
            // Only stdin to work on: the result goes out on stdout.
            return;
        }
        // A word the run still has to make is not a name: `gunzip *.gz` takes the archive out of a
        // glob, and the file behind it is not the one the words show.
        if !inputs.iter().all(|word| is_plain_name(word)) {
            self.push(give_up());
            return;
        }
        let decompresses = !words.has("-z")
            && !words.has("--compress")
            && (DECOMPRESSING_NAMES.contains(&program)
                || words.has("-d")
                || words.has("--decompress")
                || words.has("--uncompress"));
        // `-o` names the result; with more than one file, or with a value only the run knows,
        // which file is whose is not in the words.
        let named = words.value("-o").or_else(|| words.value("--output"));
        if inputs.len() > 1 || named.is_some_and(|value| value.is_none()) {
            self.push(give_up());
            return;
        }
        let keeps = words.has("-k") || words.has("--keep");
        // `zstd` leaves the file it read where it is unless `--rm` says otherwise; the older
        // programs replace it with the result.
        let removes_input = !keeps
            && (words.has("--rm") || !matches!(program, "zstd" | "unzstd"));
        for input in inputs {
            let Some(input_path) = self.resolve(Some(input)) else {
                self.push(give_up());
                continue;
            };
            let result = match named.and_then(|value| value) {
                Some(name) => self.resolve(Some(name)),
                None => match input_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| result_name(name, suffix, decompresses))
                {
                    Some(name) => Some(input_path.with_file_name(name)),
                    // `gunzip notes.md`: what comes out is not a name this rule can work out.
                    None => None,
                },
            };
            let Some(result) = result else {
                self.push(give_up());
                continue;
            };
            self.write_at(program, result, None, false);
            if removes_input {
                self.removes(&format!("{program} removes"), input_path);
            }
        }
    }

    /// What `python -m zipfile -e ARCHIVE DIR` and `python -m tarfile -e ARCHIVE DIR` unpack, and
    /// where. What the archive holds is inside it, which is the same finding the other unpackers
    /// get; the interpreter's own words are `network`'s to speak about.
    fn python_archives(&mut self, args: &[Option<&str>]) {
        // `python -m zipfile -e ARCHIVE DIR`, and nothing else: a word the run fills in leaves the
        // archive unnamed, and so does any other shape, which `network` speaks for.
        let [
            Some("-m"),
            Some("zipfile" | "tarfile"),
            Some("-e"),
            Some(archive),
            Some(directory),
        ] = args
        else {
            return;
        };
        self.unpacks("python -m", archive, Some(directory));
    }

    /// Where `curl` puts what it downloads: `-o`, and `-O` named after the URL.
    fn curl(&mut self, args: &[Option<&str>]) {
        let words = split(args, &CURL);
        for (option, value) in &words.values {
            let how = match option.as_str() {
                "-o" | "--output" => "curl -o",
                // The cookie jar is written on the way out.
                "-c" | "--cookie-jar" => "curl -c",
                // A protocol trace goes to the file named, not to stdout.
                "--trace" | "--trace-ascii" => "curl --trace",
                // The answer's headers, and curl's own messages, land in the file named too.
                "-D" | "--dump-header" => "curl -D",
                "--stderr" => "curl --stderr",
                _ => continue,
            };
            // `-o -` sends the body to stdout, so it names no file.
            if how == "curl -o" && value.is_some_and(|value| value == "-") {
                continue;
            }
            self.target(how, *value);
        }
        // `-w filename:<file>` writes the summary text there instead of printing it.
        match words.value("-w").or_else(|| words.value("--write-out")) {
            Some(Some(format)) => {
                if let Some(path) = summary_file(format) {
                    self.target("curl -w", Some(path.as_str()));
                }
            }
            // A format the words do not give may still begin with `filename:`.
            Some(None) => self.push(unreadable("curl -w")),
            None => {}
        }
        let named_from_url =
            words.has("-O") || words.has("--remote-name") || words.has("--remote-name-all");
        if named_from_url && (words.has("-J") || words.has("--remote-header-name")) {
            // `-J` hands the naming over to the answer: `Content-Disposition` holds the name,
            // which is the server's to choose and may name anything anywhere.
            // The directory it lands in is still the one the command named.
            if let Some(target) = words.value("--output-dir") {
                self.target("curl --output-dir", target);
            }
            self.push(unreadable("curl -J"));
            return;
        }
        if !named_from_url {
            if let Some(target) = words.value("--output-dir") {
                self.target("curl --output-dir", target);
            }
            return;
        }
        self.named_from_urls("curl -O", words.value("--output-dir"), &words.urls());
    }

    /// Where `wget` puts what it downloads: `-O`, and otherwise a file named after the URL it was
    /// given, in `-P` or in the directory it runs in. The log and the WARC archive are writes too.
    fn wget(&mut self, args: &[Option<&str>]) {
        let words = split(args, &WGET);
        // `-o FILE` is the log wget writes its messages to, whatever else it downloads.
        if let Some(target) = words.value("-o").or_else(|| words.value("--output-file")) {
            self.target("wget -o", target);
        }
        // A WARC archive is named after the prefix plus a stamp only the run knows.
        if words.value("--warc-file").is_some() {
            self.push(unreadable("wget --warc-file"));
        }
        // `--spider` asks whether the URL answers and stops there.
        if words.has("--spider") {
            return;
        }
        if let Some(target) = words
            .value("-O")
            .or_else(|| words.value("--output-document"))
        {
            // `-O -` writes to stdout.
            if target.is_none_or(|target| target != "-") {
                self.target("wget -O", target);
            }
            return;
        }
        // `-r`, `-p` and `-m` fetch more than the one URL that was named: the rest of the names
        // come out of the pages wget reads, so no write here can be placed.
        if words.has("-r")
            || words.has("--recursive")
            || words.has("-p")
            || words.has("--page-requisites")
            || words.has("-m")
            || words.has("--mirror")
        {
            // The directory is known even when the names inside it are not.
            if let Some(directory) = words.value("-P").or_else(|| words.value("--prefix")) {
                self.target("wget -P", directory);
            }
            self.push(unreadable("wget -r"));
            return;
        }
        // `--content-disposition` lets the answer name the file it is saved as.
        if words.has("--content-disposition") {
            self.push(unreadable("wget --content-disposition"));
            return;
        }
        // With no `-O`, wget keeps what it downloads in a file named after the URL.
        let directory = words.value("-P").or_else(|| words.value("--prefix"));
        let how = if directory.is_some() {
            "wget -P"
        } else {
            "wget"
        };
        self.named_from_urls(how, directory, &words.urls());
    }

    /// A download named after the URL it comes from, in `directory` or in the directory the
    /// command runs in.
    fn named_from_urls(&mut self, how: &str, directory: Option<Option<&str>>, urls: &[&str]) {
        let directory = match directory {
            Some(Some(directory)) => Some(directory),
            // The directory to write into is only known when the command runs.
            Some(None) => {
                self.push(unreadable(how));
                return;
            }
            None => None,
        };
        if urls.is_empty() {
            // Which name the tool takes from its URL cannot be read; the write stands.
            self.push(unreadable(how));
            return;
        }
        for url in urls {
            let Some(name) = url_file_name(url) else {
                self.push(unreadable(how));
                continue;
            };
            let target = match directory {
                Some(directory) => format!("{directory}/{name}"),
                None => name.to_string(),
            };
            self.target(how, Some(&target));
        }
    }

    /// What `find` writes. Its tests, its printing and its `-newer` words all read: the actions
    /// below are the whole of what makes it write, and they may stand anywhere in the expression.
    /// Which files match is only known when the command runs, so the write is named and the
    /// targets are not — with `-fprint` and its cousins the next word is the file.
    ///
    /// A word that is only known when the command runs is read as a path rather than as an action,
    /// which is the one way this rule can be too kind: `find . "$1"` names no action, and `$1`
    /// could still be `-delete`.
    fn find(&mut self, args: &[Option<&str>]) {
        let mut index = 0;
        while index < args.len() {
            match args[index] {
                Some("-delete") => self.push(unreadable("find -delete")),
                Some(word @ ("-exec" | "-execdir" | "-ok" | "-okdir")) => {
                    self.push(unreadable(&format!("find {word}")));
                }
                Some(word @ ("-fprint" | "-fprint0" | "-fprintf" | "-fls")) => {
                    index += 1;
                    let target = args.get(index).and_then(|target| *target);
                    self.target(&format!("find {word}"), target);
                }
                _ => {}
            }
            index += 1;
        }
    }

    /// What `git` writes. Only a subcommand in [`GIT_READS`], in a shape that only asks a
    /// question, leaves the list empty; every other one moves the worktree, the index or the
    /// refs, a subcommand this list has never heard of included.
    ///
    /// Which files it moves is not in the words: git matches what follows the subcommand against
    /// the repository from its root, not against the directory the command runs in, so even
    /// `git checkout -- src/main.rs` cannot be placed and reads as a write that is not named.
    fn git(&mut self, args: &[Option<&str>]) {
        let words = split(args, &GIT);
        // The reading subcommands print, unless `--output` sends that printing to a file.
        if let Some(target) = words.value("--output") {
            self.target("git --output", target);
        }
        // A pager is a program, and the words do not name the one git runs.
        if words.has("--paginate") || words.has("--open-files-in-pager") {
            self.push(unreadable("git in a pager"));
            return;
        }
        let operands = match words.literal() {
            // The subcommand is only known when the command runs.
            None => return self.push(unreadable("git")),
            Some(operands) => operands,
        };
        // `git` with nothing after it prints its usage. A subcommand that moves commits between
        // repositories leaves the working tree alone: `git push` writes no file here, and what
        // it sends is the network analyzer's to say.
        if let Some(sub) = operands.first().copied()
            && !GIT_MOVES_COMMITS.contains(&sub)
            && (!GIT_READS.contains(&sub) || !git_reads_only(sub, &words, &operands[1..]))
        {
            self.push(unreadable(&format!("git {sub}")));
        }
    }

    /// `sort -o FILE` writes that file and `-T DIR` keeps its working files in `DIR`; the rest of
    /// its words choose the order.
    fn sort(&mut self, args: &[Option<&str>]) {
        let words = split(args, &SORT);
        if let Some(target) = words.value("-o").or_else(|| words.value("--output")) {
            self.target("sort -o", target);
        }
        if let Some(target) = words
            .value("-T")
            .or_else(|| words.value("--temporary-directory"))
        {
            self.target("sort -T", target);
        }
    }

    /// `uniq IN OUT` writes `OUT`. With one file, or with none, it only prints.
    fn uniq(&mut self, args: &[Option<&str>]) {
        let words = split(args, &UNIQ);
        let Some(operands) = self.operands_by_position("uniq", &words) else {
            return;
        };
        if let Some(target) = operands.get(1).copied().filter(|target| *target != "-") {
            self.target("uniq", Some(target));
        }
    }

    /// The write of one redirection, if it is a write to a file at all.
    fn file_redirect(&mut self, node: Node<'_>, script: &str) {
        match redirect_write(node, script) {
            Redirect::NotAFile => {}
            Redirect::Hidden => self.push(unreadable(HOW_UNPLACED_REDIRECT)),
            Redirect::Write { how, destination } => self.target(&how, destination.as_deref()),
        }
    }

    /// One write, to `target` as the words wrote it, or an unreadable write.
    fn target(&mut self, how: &str, target: Option<&str>) {
        let Some(path) = self.resolve(target) else {
            let mut write = unreadable(how);
            if target.is_none() {
                write.spelled = self.computed_path.clone();
            }
            self.push(write);
            return;
        };
        self.write_at(how, path, None, false);
    }

    /// The write of a command that unpacks an archive: `tar -x`, `unzip`, `7z x`. The members are
    /// named inside the archive, which nobody here has read, so what is claimed is the destination
    /// the words name — `-C DIR`, `-d DIR`, `-oDIR`, or the directory the command runs in — and
    /// the archive itself. Which files land, and whether they land on something that was there,
    /// is what cannot be read.
    fn unpacks(&mut self, how: &str, archive: &str, into: Option<&str>) {
        let here;
        let destination = match into {
            Some(directory) => directory,
            None => {
                here = self.dir.display().to_string();
                here.as_str()
            }
        };
        let Some(path) = self.resolve(Some(destination)) else {
            self.push(unreadable(how));
            return;
        };
        self.write_at(
            how,
            path,
            Some(Unpacks {
                archive: archive.to_string(),
                into: into.map(str::to_string),
            }),
            false,
        );
    }

    /// The file a compressor removes: `gzip notes.md` leaves no `notes.md` behind.
    fn removes(&mut self, how: &str, path: PathBuf) {
        self.write_at(how, path, None, true);
    }

    /// One write at a path that is already resolved, with what the words say about it.
    fn write_at(
        &mut self,
        how: &str,
        path: PathBuf,
        unpacks: Option<Unpacks>,
        removes: bool,
    ) {
        if is_not_a_file(&path) {
            return;
        }
        // Bash opens a connection, not a file, for `/dev/tcp/host/port`: the write is real,
        // and where it goes is not something this module can name.
        let kind = if is_a_connection(&path) {
            WriteKind::Unreadable
        } else {
            self.classify(&path)
        };
        self.push(WriteTarget {
            path: Some(path),
            kind,
            how: how.to_string(),
            unpacks,
            removes,
            spelled: None,
        });
    }

    /// The target as an absolute path, resolved lexically against the directory the command
    /// runs in. `None` when the name cannot be read.
    fn resolve(&self, target: Option<&str>) -> Option<PathBuf> {
        let target = target.filter(|target| !target.is_empty())?;
        let path = self.expand_home(target)?;
        if path.is_absolute() {
            return Some(normalize(&path));
        }
        // A relative target means the directory the command runs in, and after a `cd` the
        // words cannot say which that is.
        if !self.dir_is_known {
            return None;
        }
        Some(normalize(&self.dir.join(path)))
    }

    /// `~/notes` names the home directory, and the words say so; nothing else is expanded.
    fn expand_home(&self, target: &str) -> Option<PathBuf> {
        match target.strip_prefix("~/") {
            Some(rest) => self.home_dir().map(|home| home.join(rest)),
            None if target == "~" => self.home_dir(),
            None => Some(PathBuf::from(target)),
        }
    }

    fn home_dir(&self) -> Option<PathBuf> {
        self.ctx
            .home
            .clone()
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
    }

    /// The launch directory: the root the session started in.
    /// The directory the session was launched in, or `None` when the context names neither a
    /// launch directory nor a writable root to stand in for it. The directory the command runs in
    /// is not one: the command chooses it, and calling it the launch directory would make a new
    /// file anywhere look like a new file inside the project.
    fn launch_dir(&self) -> Option<PathBuf> {
        self.ctx
            .launch_dir
            .clone()
            .or_else(|| self.ctx.writable_roots.first().cloned())
    }

    /// The roots the session opened up beyond `launch`.
    fn opened_up(&self, launch: &Path) -> Vec<PathBuf> {
        self.ctx
            .writable_roots
            .iter()
            .map(|root| normalize(root))
            .filter(|root| root.as_path() != launch)
            .collect()
    }

    /// Whose file the target is, and where it stands relative to the session.
    fn classify(&self, path: &Path) -> WriteKind {
        // Without a launch directory there is nothing to place a write against: the write is
        // still named, but whose file it is cannot be read.
        let Some(launch) = self.launch_dir() else {
            return WriteKind::Unreadable;
        };
        let exists = match exists_without_a_symlink(path) {
            // Writing through a symlink writes the file it points at, somewhere the words do
            // not say; any other error does not prove the file is missing either.
            Existence::Symlink | Existence::Unknown => return WriteKind::Unreadable,
            Existence::Absent => false,
            Existence::Present => true,
        };
        if path.starts_with(&launch) {
            if self.ctx.created_this_session.contains(path) {
                return WriteKind::InsideCreatedThisSession;
            }
            if self.ctx.tracked.contains(path) {
                return WriteKind::InsideTracked;
            }
            return if exists {
                WriteKind::InsideExisting
            } else {
                WriteKind::InsideNew
            };
        }
        if self
            .opened_up(&launch)
            .iter()
            .any(|root| path.starts_with(root))
        {
            return WriteKind::OutsideOpenedUp;
        }
        if exists {
            WriteKind::OutsideExisting
        } else {
            WriteKind::OutsideNew
        }
    }

    fn push(&mut self, target: WriteTarget) {
        if !self.targets.contains(&target) {
            self.targets.push(target);
        }
    }
}

/// `tee` writes what it is given, and reads only what it is piped.
const TEE: Options = Options::positional(
    &["--output-error"],
    &[
        "-a",
        "-i",
        "-p",
        "--append",
        "--ignore-interrupts",
        "--ignore-sigpipe",
    ],
);

const TOUCH: Options = Options::positional(
    &["-d", "--date", "-r", "--reference", "-t"],
    &["-a", "-c", "-h", "-m", "--no-create", "--no-dereference"],
);

const MKDIR: Options = Options::positional(
    &["-m", "--mode", "-Z", "--context"],
    &["-p", "-v", "--parents", "--verbose"],
);

const RMDIR: Options = Options::positional(
    &[],
    &[
        "-p",
        "-v",
        "--parents",
        "--verbose",
        "--ignore-fail-on-non-empty",
    ],
);

const RM: Options = Options::positional(
    &[],
    &[
        "-d",
        "-f",
        "-i",
        "-I",
        "-r",
        "-R",
        "-v",
        "--dir",
        "--force",
        "--interactive",
        "--one-file-system",
        "--recursive",
        "--verbose",
        "--preserve-root",
        "--no-preserve-root",
    ],
);

const TRUNCATE: Options = Options::positional(
    &["-s", "--size", "-r", "--reference"],
    &[
        "-a",
        "-c",
        "-o",
        "--no-create",
        "--io-blocks",
        "--no-dereference",
    ],
);

const CHMOD: Options = Options::positional(
    &["--reference"],
    &[
        "-R",
        "-c",
        "-f",
        "-v",
        "-h",
        "--changes",
        "--silent",
        "--quiet",
        "--verbose",
        "--no-dereference",
        "--preserve-root",
        "--no-preserve-root",
    ],
);

const CHOWN: Options = Options::positional(
    &["--reference", "--from"],
    &[
        "-R",
        "-c",
        "-f",
        "-v",
        "-h",
        "--changes",
        "--silent",
        "--quiet",
        "--verbose",
        "--no-dereference",
    ],
);

const CP: Options = Options::positional(
    &[
        "-t",
        "--target-directory",
        "-S",
        "--suffix",
        "--backup",
        "--update",
        "--reflink",
        "--sparse",
        "--preserve",
        "--no-preserve",
    ],
    &[
        "-a",
        "-b",
        "-d",
        "-f",
        "-i",
        "-l",
        "-n",
        "-p",
        "-r",
        "-R",
        "-s",
        "-u",
        "-v",
        "--archive",
        "--attributes-only",
        "--copy-contents",
        "--force",
        "--link",
        "--no-clobber",
        "--recursive",
        "--remove-destination",
        "--strip-trailing-slashes",
        "--symbolic-link",
        "--verbose",
    ],
);

const MV: Options = Options::positional(
    &[
        "-t",
        "--target-directory",
        "-S",
        "--suffix",
        "--backup",
        "--update",
        "-V",
    ],
    &[
        "-b",
        "-f",
        "-i",
        "-n",
        "-u",
        "-v",
        "--force",
        "--no-clobber",
        "--verbose",
        "--strip-trailing-slashes",
        "--exchange",
    ],
);

const LN: Options = Options::positional(
    &["-t", "--target-directory", "-S", "--suffix", "--backup"],
    &[
        "-b",
        "-f",
        "-i",
        "-L",
        "-n",
        "-r",
        "-s",
        "-v",
        "--force",
        "--relative",
        "--symbolic",
        "--verbose",
        "--no-dereference",
    ],
);

const INSTALL: Options = Options::positional(
    &[
        "-t",
        "--target-directory",
        "-g",
        "--group",
        "-o",
        "--owner",
        "-m",
        "--mode",
        "-S",
        "--suffix",
        "--backup",
        "--strip-program",
    ],
    &[
        "-b",
        "-c",
        "-C",
        "-D",
        "-d",
        "-p",
        "-s",
        "-v",
        "--compare",
        "--directory",
        "--preserve-timestamps",
        "--strip",
        "--verbose",
    ],
);

/// `dd` reads its settings out of `KEY=VALUE` operands, so its options do not matter here.
const DD: Options = Options::loose(&[], &[]);

const SED: Options = Options {
    with_value: &[
        "-e",
        "--expression",
        "-f",
        "--script-file",
        "-l",
        "--line-length",
        "--follow-symlinks",
    ],
    flags: &[
        "-n",
        "-E",
        "-r",
        "-s",
        "-z",
        "-b",
        "-u",
        "--quiet",
        "--silent",
        "--regexp-extended",
        "--posix-extended",
        "--extension",
        "--stream-length",
        "--separate-line",
        "--null-data",
        "--binary",
        "--unbuffered",
        "--sandbox",
    ],
    // `-i[SUFFIX]`: the suffix is attached, and never the next word.
    attached: &['i'],
    positional: true,
};

const PERL: Options = Options {
    with_value: &["-e", "-E", "-F", "-I", "-M", "-m", "-D", "-R", "-C", "-U"],
    flags: &[
        "-a",
        "-c",
        "-d",
        "-f",
        "-g",
        "-h",
        "-l",
        "-n",
        "-p",
        "-P",
        "-T",
        "-t",
        "-v",
        "-w",
        "-W",
        "--version",
        "--help",
    ],
    // `-i[SUFFIX]`, `-0[NNN]`, `-l[NNN]`, `-x[DIR]`, `-s[LETTERS]`.
    attached: &['i', '0', 'l', 'x', 's'],
    positional: true,
};

const TAR: Options = Options::loose(
    &[
        "-f",
        "--file",
        "-C",
        "--directory",
        "-T",
        "--files-from",
        "-b",
        "--blocking-factor",
        "-B",
        "--read-size",
        "-I",
        "--use-compress-program",
        "--exclude",
        "--exclude-from",
        "--exclude-ignore",
        "--exclude-ignore-recursive",
        "--exclude-tag",
        "--transform",
        "--mode",
        "--owner",
        "--group",
        "--format",
        "--label",
        "--checkpoint",
        "--checkpoint-action",
        "--seek",
        "--sort",
        "--warn",
        "--time-style",
        "--quoting-style",
        "--to-command",
        "--show-fields",
        "--strip-components",
        "--suffix",
        "--backup",
        "--blake2",
        "--md5",
        "--sha256",
        "--verify",
    ],
    &[
        "-x",
        "-c",
        "-r",
        "-A",
        "-t",
        "-d",
        "-v",
        "-z",
        "-j",
        "-J",
        "-a",
        "-p",
        "-o",
        "-m",
        "-k",
        "-n",
        "-P",
        "-h",
        "-w",
        "-L",
        "--extract",
        "--get",
        "--create",
        "--append",
        "--catenate",
        "--list",
        "--diff",
        "--verbose",
        "--gzip",
        "--bzip2",
        "--xz",
        "--zstd",
        "--lzip",
        "--lzma",
        "--auto-compress",
        "--preserve-permissions",
        "--same-permissions",
        "--no-same-owner",
        "--no-same-permissions",
        "--keep-old-files",
        "--keep-newer-files",
        "--overwrite",
        "--overwrite-dir",
        "--touch",
        "--no-recursion",
        "--absolute-names",
        "--dereference",
        "--confirmation",
        "--update",
        "--wildcards",
        "--wildcards-match-slash",
        "--no-wildcards-match-slash",
        "--sparse",
        "--numeric-owner",
        "--anchored",
        "--force-local",
        "--ignore-failed-read",
        "--totals",
        "--one-file-system",
        "--delay-directory-restore",
        "--create-symlink",
        "--null",
        "--no-unquote",
        "--no-show-default-quote",
        "--record-size",
        "--to-stdout",
        "--unlink-first",
        "--unlink-first-order",
    ],
);

const UNZIP: Options = Options::loose(
    &[
        "-d",
        "-P",
        "-x",
        "-O",
        "-I",
        "-b",
        "-F",
        "-SP",
        "-Z",
        "-G",
        "--unzipinfo",
    ],
    &[
        "-l", "-t", "-v", "-m", "-n", "-o", "-q", "-j", "-a", "-C", "-u", "-f", "-L", "-U", "-V",
        "-X", "-z", "-c", "-DD", "-BB",
    ],
);

/// A program that unpacks an archive, other than `tar` and `unzip`, which have rules of their own.
/// The words that unpack, the words that only look, and the option that says where the members
/// land: the files themselves are named inside the archive and are never read here.
struct Extractor {
    /// The words that unpack the archive: `x` and `e` for `7z`, `-i` for `cpio`.
    unpacks: &'static [&'static str],
    /// The words that read the archive and print, and write nothing.
    lists: &'static [&'static str],
    /// The options that name the directory the members land in, when the program has one.
    into: &'static [&'static str],
    /// The options whose value is the word after them, so that word is not taken for a file.
    with_value: &'static [&'static str],
    /// Short options whose value is attached to them, as `7z x a.7z -oout` attaches its `-o`.
    attached: &'static [char],
    /// True when the first word says what the program is for and carries its own letters with it:
    /// `7z x`, `ar x`, `jar xf`.
    action_word: bool,
    /// True when the archive is a word of its own rather than an option's value.
    archive_is_operand: bool,
    /// The option that names the archive, for the programs whose archive is not a word.
    archive_option: &'static [&'static str],
}

/// `7z x ARCHIVE -oDIR` unpacks with the paths it holds, `7z e` without them; both write whatever
/// the archive says, which is not readable here.
const SEVEN_Z: Extractor = Extractor {
    unpacks: &["x", "e"],
    lists: &["t", "l", "h"],
    into: &["-o"],
    with_value: &["-w"],
    attached: &['o'],
    action_word: true,
    archive_is_operand: true,
    archive_option: &[],
};

/// `cpio -i` unpacks what comes in on stdin, or the archive `-F` names, into `-D` or the directory
/// it runs in. The words after it name the members to take out, not a file to write.
const CPIO: Extractor = Extractor {
    unpacks: &["-i", "--extract"],
    lists: &["-t", "--list"],
    into: &["-D", "--directory"],
    with_value: &[
        "-D",
        "--directory",
        "-F",
        "--file",
        "-I",
        "-H",
        "--format",
        "-R",
        "--owner",
        "-E",
        "--exclude-file",
        "-P",
        "--pattern",
        "-b",
        "--block-size",
        "-T",
        "--tmpdir",
        "--rsh-command",
    ],
    attached: &[],
    action_word: false,
    archive_is_operand: false,
    archive_option: &["-F", "--file", "-I"],
};

/// `pax -r` extracts the archive `-f` names, or the one on stdin, where it runs.
const PAX: Extractor = Extractor {
    unpacks: &["-r", "--read"],
    lists: &[],
    into: &[],
    with_value: &["-f", "-x", "-b", "-o", "-s", "-T"],
    attached: &[],
    action_word: false,
    archive_is_operand: false,
    archive_option: &["-f"],
};

/// `ar x ARCHIVE` unpacks members into the directory it runs in, or into `--output`.
const AR: Extractor = Extractor {
    unpacks: &["x"],
    // `t`, `p` and `y` print what is in the archive. A modifier word of its own is not an
    // operation at all, so it is left out and ends up as a write this module cannot name.
    lists: &["t", "p", "y"],
    into: &["--output"],
    with_value: &["--output"],
    attached: &[],
    action_word: true,
    archive_is_operand: true,
    archive_option: &[],
};

/// `jar xf ARCHIVE` is `tar xf` in its shape: the letters are the options, the word after them is
/// the archive, and the members land where the command runs.
const JAR: Extractor = Extractor {
    unpacks: &["x"],
    lists: &["t"],
    into: &[],
    with_value: &[
        "-f",
        "--file",
        "-C",
        "-e",
        "--main-class",
        "-m",
        "--manifest",
        "--release",
        "--date",
    ],
    attached: &[],
    action_word: true,
    archive_is_operand: true,
    archive_option: &["-f", "--file"],
};

/// The programs this module reads as unpackers, and how each one says it.
const EXTRACTORS: &[(&str, Extractor)] = &[
    ("7z", SEVEN_Z),
    ("7za", SEVEN_Z),
    ("7zr", SEVEN_Z),
    ("cpio", CPIO),
    ("pax", PAX),
    ("ar", AR),
    ("jar", JAR),
];

/// The compressors and the suffix each one adds or takes off. Their result is the operand with
/// that suffix moved, so the file they write can be named.
const COMPRESSORS: &[(&str, &str)] = &[
    ("gzip", ".gz"),
    ("gunzip", ".gz"),
    ("bzip2", ".bz2"),
    ("bunzip2", ".bz2"),
    ("xz", ".xz"),
    ("unxz", ".xz"),
    ("lzma", ".lzma"),
    ("unlzma", ".lzma"),
    ("zstd", ".zst"),
    ("unzstd", ".zst"),
    ("compress", ".Z"),
    ("uncompress", ".Z"),
];

/// The names that decompress without an option saying so.
const DECOMPRESSING_NAMES: &[&str] =
    &["gunzip", "bunzip2", "unxz", "unlzma", "unzstd", "uncompress"];

/// The suffixes a decompressor takes off, and what is left of the name. The `.tar` shapes come
/// first, because `a.tar.gz` becomes `a.tar` and not `a.tgz`.
const COMPRESSION_SUFFIXES: &[(&str, &str)] = &[
    (".tar.gz", ".tar"),
    (".tar.bz2", ".tar"),
    (".tar.xz", ".tar"),
    (".tar.zst", ".tar"),
    (".tar.lzma", ".tar"),
    (".tgz", ".tar"),
    (".tbz2", ".tar"),
    (".tbz", ".tar"),
    (".txz", ".tar"),
    (".tzst", ".tar"),
    (".tlz", ".tar"),
    (".svgz", ".svg"),
    (".gz", ""),
    (".bz2", ""),
    (".xz", ""),
    (".zst", ""),
    (".lzma", ""),
    (".Z", ""),
];

/// The options the compressors share. The layout is positional on purpose: an option this table
/// has never seen could take the next word for its value, and then the words left over are not the
/// files, so nothing is named.
const COMPRESS: Options = Options {
    with_value: &[
        "-o",
        "--output",
        "--outfile",
        "-S",
        "--suffix",
        "-T",
        "--threads",
        "-b",
        "--blocksize",
        "-B",
        "--block-size",
        "-M",
        "--memory",
        "-w",
        "--window",
        "-D",
        "--dict",
        "-C",
        "--check",
        "--format",
        "--zstd",
    ],
    flags: &[
        "-c",
        "--stdout",
        "--to-stdout",
        "-d",
        "--decompress",
        "--uncompress",
        "-z",
        "--compress",
        "-k",
        "--keep",
        "--keep-newer-files",
        "--rm",
        "-f",
        "--force",
        "-v",
        "--verbose",
        "-q",
        "--quiet",
        "-t",
        "--test",
        "-l",
        "--list",
        "-L",
        "--license",
        "-V",
        "--version",
        "-N",
        "--name",
        "-m",
        "--no-name",
        "-a",
        "--ascii",
        "-r",
        "--recursive",
        "-e",
        "--extreme",
        "-s",
        "--sparse",
        "--no-sparse",
        "--long",
        "--ultra",
        "--multiple",
        "--rsyncable",
        "--backup",
        "--fast",
        "--best",
        "-1",
        "-2",
        "-3",
        "-4",
        "-5",
        "-6",
        "-7",
        "-8",
        "-9",
    ],
    attached: &[],
    positional: true,
};

const CURL: Options = Options::loose(
    &[
        "-o",
        "--output",
        "--output-dir",
        // A protocol trace goes to the file these name, not to stdout.
        "--trace",
        "--trace-ascii",
        "-P",
        "--ftp-port",
        "-x",
        "--proxy",
        "-X",
        "--request",
        "-H",
        "--header",
        "-d",
        "--data",
        "--data-raw",
        "--data-binary",
        "--data-ascii",
        "--data-urlencode",
        "-F",
        "--form",
        "--form-string",
        "-u",
        "--user",
        "-A",
        "--user-agent",
        "-e",
        "--referer",
        "-b",
        "--cookie",
        "-c",
        "--cookie-jar",
        "-T",
        "--upload-file",
        "-m",
        "--max-time",
        "--retry",
        "--retry-delay",
        "--retry-max-time",
        "--connect-timeout",
        "--expect100-timeout",
        "--low-speed-limit",
        "-r",
        "--range",
        "-w",
        "--write-out",
        // The answer's headers, and curl's own messages, go to a file these name.
        "-D",
        "--dump-header",
        "--stderr",
        "--resolve",
        "--connect-to",
        "--cert",
        "--cert-type",
        "--key",
        "--key-type",
        "--pass",
        "--cacert",
        "--capath",
        "--engine",
        "--url",
        "--proto",
        "--proto-redir",
        "--proxy-user",
        "--proxy-header",
        "--max-filesize",
        "--limit-rate",
        "--max-redirs",
        "--interface",
        "--libcurl",
        "--local-port",
        "-y",
        "-Y",
    ],
    &[
        "-J",
        "-O",
        "-L",
        "-s",
        "-S",
        "-v",
        "-i",
        "-I",
        "-f",
        "-g",
        "-G",
        "-N",
        "-k",
        "-#",
        "--remote-name",
        "--remote-name-all",
        "--location",
        "--location-trusted",
        "--fail",
        "--fail-early",
        "--silent",
        "--show-error",
        "--verbose",
        "--head",
        "--include",
        "--compressed",
        "--compressed-ssh",
        "--insecure",
        "--no-buffer",
        "--progress-bar",
        "--url-query",
        "--remote-time",
        "--remote-header-name",
        "--ignore-content-length",
        "--tcp-nodelay",
        "--http0.9",
        "--http1.0",
        "--http1.1",
        "--http2",
        "--http2-prior-knowledge",
        "--http3",
        "--no-keepalive",
        "--anyauth",
        "--basic",
        "--digest",
        "--negotiate",
        "--ntlm",
        "--ntlm-wb",
        "--aws-sigv4",
        "--oauth2-bearer",
        "--trace-time",
        "--tr-encoding",
        "--unix-socket",
        "--proxy-anyauth",
        "--proxy-basic",
        "--proxy-digest",
        "--proxy-negotiate",
        "--proxy-ntlm",
        "--proxy-tlsauthtype",
        "--tlstype",
        "--tlsv1.0",
        "--tlsv1.1",
        "--tlsv1.2",
        "--tlsv1.3",
        "--tls-max",
        "--false-start",
        "--ciphers",
        "--proxy-ciphers",
        "--curves",
    ],
);

const WGET: Options = Options::loose(
    &[
        "-O",
        "--output-document",
        "-P",
        "--prefix",
        "-o",
        "--output-file",
        "--warc-file",
        "-e",
        "--execute",
        "-U",
        "--user-agent",
        "-l",
        "--level",
        "-t",
        "--tries",
        "-w",
        "--wait",
        "-T",
        "--timeout",
        "-i",
        "--input-file",
        "-waitretry",
        "-X",
        "--exclude-directories",
        "-I",
        "--include-directories",
        "-A",
        "--accept",
        "-R",
        "--reject",
        "-nH",
        "--header",
        "--user",
        "--password",
        "--progress",
        "--log",
        "--log-file",
        "--restrict-file-names",
        "--backups",
    ],
    &[
        "-c",
        "--content-disposition",
        "-q",
        "-nv",
        "-S",
        "-s",
        "-p",
        "-k",
        "-m",
        "-r",
        "-N",
        "-nd",
        "-x",
        "-H",
        "-nc",
        "--continue",
        "--quiet",
        "--no-verbose",
        "--server-response",
        "--no-parent",
        "--mirror",
        "--recursive",
        "--no-clobber",
        "--no-directories",
        "--force-directories",
        "--timestamping",
        "--spider",
        "--debug",
        "--https-only",
        "--no-check-certificate",
        "--follow-ftp",
        "--ignore-length",
        "--no-cache",
        "--no-dns-cache",
        "--no-proxy",
        "--no-spinner",
        "--no-host-directories",
        "--normalize",
    ],
);

/// git's own options, the ones before the subcommand, so the subcommand is the word that is left.
/// The subcommand's own options need no table: only the first operand is read, and `--output` is
/// asked for wherever it stands.
const GIT: Options = Options::loose(
    &[
        "-C",
        "-c",
        "--git-dir",
        "--work-tree",
        "--namespace",
        "--exec-path",
        "--super-prefix",
        "--shallow-file",
        "--output",
    ],
    &[
        "--no-pager",
        "--paginate",
        "-P",
        "--bare",
        "--no-optional-locks",
        "--literal-pathspecs",
        "--glob-pathspecs",
        "--icase-pathspecs",
        "--no-lazy-fetch",
        "--sparse",
    ],
);

/// `sort -o FILE`, with the options that take a word of their own so `-o` keeps its meaning. The
/// rest of `sort`'s words are order and separators, and every one of them that this table does not
/// know is a flag, which no write depends on.
const SORT: Options = Options::loose(
    &[
        "-o",
        "--output",
        "-t",
        "--field-separator",
        "-k",
        "--key",
        "-T",
        "-S",
        "--temporary-directory",
        "--buffer-size",
    ],
    &[],
);

/// `uniq IN OUT`: the write is the second operand, so an option this table cannot place makes the
/// target unreadable rather than the wrong file.
const UNIQ: Options = Options::positional(
    &[
        "-f",
        "--skip-fields",
        "-w",
        "--check-chars",
        "--skip-chars",
        "--group",
        "--separator",
        "--dim",
    ],
    &[
        "-c",
        "--count",
        "-d",
        "-D",
        "--repeated",
        "-i",
        "--ignore-case",
        "-u",
        "--unique",
        "-z",
        "--zero-terminated",
    ],
);

/// The git subcommands that never touch the worktree, the index or the refs. A subcommand that is
/// not here writes, which is why this list is only as long as what is certain: `git help` opens a
/// pager, `git fsck --cachetree` writes a cache, `git ls-remote --update-head-ok` updates a ref,
/// and none of them is worth the doubt. Even what is here can be put in a writing shape, which is
/// what [`git_reads_only`] is for.
const GIT_READS: &[&str] = &[
    "blame",
    "branch",
    "config",
    "describe",
    "diff",
    "grep",
    "log",
    "ls-files",
    "ls-tree",
    "remote",
    "rev-list",
    "rev-parse",
    "shortlog",
    "show",
    "status",
    "version",
    "whatchanged",
];

/// The `git` subcommands that move commits between this repository and another one. They leave
/// the worktree, the index and every file of the project alone: what a `git push` sends out of
/// the machine is the network analyzer's to say, and a `git fetch` brings objects, not files.
const GIT_MOVES_COMMITS: &[&str] = &["push", "fetch"];

/// `jq` and `awk` again: only the words that move their program text matter here, because that
/// text is the one way either of them writes. The rest of what they are given is a filter and a
/// file to read, and an option this table does not carry cannot move a write, because neither
/// program writes one by position.
const JQ: Options = Options::loose(&["-f", "--from-file"], &[]);

/// `awk`'s in-place edit is `-i inplace` or `--in-place`, and either one rewrites every file the
/// command is given; `-f` and `--source` give a program this module does not read.
const AWK: Options = Options::loose(
    &["-f", "--file", "-i", "--in-place", "--source"],
    &[],
);

/// `rg` writes no file, so the only words here that matter are the two that make it run a program
/// of its own. Every other option of it chooses what to search and how to print it.
const RG: Options = Options::loose(&["--pre", "--pre-glob", "--hostname-bin"], &[]);

/// `scp SRC... DEST`: the write is the last operand by position, so an option this table cannot
/// place makes it unreadable rather than the wrong file.
const SCP: Options = Options::positional(
    &["-l", "-o", "-P", "-S", "-c", "-F", "-i"],
    &[
        "-3", "-4", "-6", "-a", "-B", "-C", "-O", "-p", "-q", "-r", "-T", "-v", "-x", "-X", "-Y",
    ],
);

/// The `git config` words that change a file instead of asking a question of one.
const GIT_CONFIG_WRITES: &[&str] = &[
    "--add",
    "--replace-all",
    "--unset",
    "--unset-all",
    "--edit",
    "-e",
    "--rename-section",
    "--remove-section",
    "--includes",
    "--worktree",
];

/// The `git branch` words that move a ref instead of listing them.
const GIT_BRANCH_WRITES: &[&str] = &[
    "-d",
    "-D",
    "-m",
    "-M",
    "-c",
    "-C",
    "-e",
    "-f",
    "-u",
    "--delete",
    "--move",
    "--rename",
    "--copy",
    "--edit",
    "--force",
    "--set-upstream-to",
    "--unset-upstream",
    "--create-reflog",
];

/// True for a subcommand in [`GIT_READS`] whose words only ask a question: `git config user.name
/// x` writes a file, a bare `git branch new-name` writes a ref and `git remote add` writes one
/// too, though every one of those subcommands reads in its other shapes. `rest` is what the words
/// give the subcommand itself, the subcommand's own name left out.
fn git_reads_only(sub: &str, words: &Words<'_>, rest: &[&str]) -> bool {
    let asked_to_write = |options: &[&str]| options.iter().any(|option| words.has(option));
    match sub {
        "config" => {
            (words.has("--get")
                || words.has("--get-all")
                || words.has("--get-regexp")
                || words.has("--list")
                || words.has("-l"))
                && !asked_to_write(GIT_CONFIG_WRITES)
        }
        // `git branch` with nothing after it prints the refs, and so do its listing options.
        "branch" => rest.is_empty() && !asked_to_write(GIT_BRANCH_WRITES),
        // `git remote` lists the remotes with nothing after it, and with `show` or `get-url`.
        "remote" => {
            rest.is_empty() || matches!(rest.first().copied(), Some("show") | Some("get-url"))
        }
        _ => true,
    }
}

/// How one program's options are laid out, so the words between them can be read.
struct Options {
    /// Options whose value is the word after them, or the text after `=`.
    with_value: &'static [&'static str],
    /// Options that take no value.
    flags: &'static [&'static str],
    /// Short options whose value, when they are given one, is attached: `sed -i.bak`.
    attached: &'static [char],
    /// True when the write is found by position, so an option that the words cannot place
    /// makes the target unreadable rather than shifting it onto the wrong file.
    positional: bool,
}

impl Options {
    /// The layout of a program whose write is one of its operands by position.
    const fn positional(
        with_value: &'static [&'static str],
        flags: &'static [&'static str],
    ) -> Self {
        Self {
            with_value,
            flags,
            attached: &[],
            positional: true,
        }
    }

    /// The layout of a program whose write comes from the value of an option, where an
    /// unknown option cannot move the write anywhere.
    const fn loose(with_value: &'static [&'static str], flags: &'static [&'static str]) -> Self {
        Self {
            with_value,
            flags,
            attached: &[],
            positional: false,
        }
    }

    /// True for an option this layout knows, in either shape.
    fn knows(&self, option: &str) -> bool {
        self.with_value.contains(&option)
            || self.flags.contains(&option)
            || option
                .strip_prefix('-')
                .and_then(|rest| rest.chars().next())
                .is_some_and(|flag| self.attached.contains(&flag))
    }
}

/// The words of one program's arguments, split the way its [`Options`] say they split.
struct Words<'a> {
    /// The operands: the words that are not options, and every word after `--`. `None` is a
    /// word whose value is only known when the command runs.
    operands: Vec<Option<&'a str>>,
    /// The options, one entry per flag: `-rf` is `-r` and `-f`, `--output=x` is `--output`.
    flags: Vec<String>,
    /// The value each option was given, by option name; `None` is a computed value.
    values: Vec<(String, Option<&'a str>)>,
    /// True when a word could not be read, so the words after it cannot be placed either.
    unreadable: bool,
    /// True for an option this program's layout does not know, which matters when the write
    /// is found by position.
    unknown_option: bool,
}

impl<'a> Words<'a> {
    /// True when the option was given, with or without a value.
    fn has(&self, option: &str) -> bool {
        self.flags.iter().any(|flag| flag.as_str() == option)
            || self.values.iter().any(|(name, _)| name == option)
    }

    /// The value of `option`: `None` when the option is absent, `Some(None)` when it is
    /// there with a value the words do not give.
    fn value(&self, option: &str) -> Option<Option<&str>> {
        self.values
            .iter()
            .find(|(name, _)| name == option)
            .map(|(_, value)| *value)
    }

    /// The operands as written, or `None` when one of them is only known at run time.
    fn literal(&self) -> Option<Vec<&'a str>> {
        self.operands.iter().copied().collect()
    }

    /// The operands that read as a URL: the names `-O` and `-P` take their file from.
    fn urls(&self) -> Vec<&'a str> {
        self.operands
            .iter()
            .flatten()
            .filter(|word| word.contains("://"))
            .copied()
            .collect()
    }
}

/// Split one program's arguments into options and operands.
fn split<'a>(args: &[Option<&'a str>], options: &Options) -> Words<'a> {
    let mut words = Words {
        operands: Vec::new(),
        flags: Vec::new(),
        values: Vec::new(),
        unreadable: false,
        unknown_option: false,
    };
    let mut index = 0;
    let mut operands_only = false;
    while index < args.len() {
        let Some(word) = args[index] else {
            // A computed word could be an option with a value, an operand, or a word that
            // moves the whole command somewhere else.
            words.unreadable = true;
            words.operands.push(None);
            index += 1;
            continue;
        };
        index += 1;
        if !operands_only && word == "--" {
            operands_only = true;
            continue;
        }
        // A lone `-` names stdin or stdout, not an option.
        if operands_only || word == "-" || !word.starts_with('-') {
            words.operands.push(Some(word));
            continue;
        }
        if word.starts_with("--") {
            let (name, attached) = match word.split_once('=') {
                Some((name, value)) => (name.to_string(), Some(value)),
                None => (word.to_string(), None),
            };
            words.unknown_option |= options.positional && !options.knows(&name);
            if options.with_value.contains(&name.as_str()) {
                let value = attached.or_else(|| take_value(args, &mut index));
                words.values.push((name, value));
            } else {
                words.flags.push(name);
            }
            continue;
        }
        // A cluster of short options: `-rf`, `-ofile`, `-i.bak`.
        let cluster = &word[1..];
        let mut offset = 0;
        while let Some(flag) = cluster[offset..].chars().next() {
            offset += flag.len_utf8();
            let name = format!("-{flag}");
            words.unknown_option |= options.positional && !options.knows(&name);
            let attached = &cluster[offset..];
            if options.attached.contains(&flag) {
                let value = (!attached.is_empty()).then_some(attached);
                words.values.push((name, value));
                break;
            }
            if options.with_value.contains(&name.as_str()) {
                let value = match attached.is_empty() {
                    true => take_value(args, &mut index),
                    false => Some(attached),
                };
                words.values.push((name, value));
                break;
            }
            words.flags.push(name);
        }
    }
    words
}

/// The next word, as the value of the option before it; a computed word is consumed too.
fn take_value<'a>(args: &[Option<&'a str>], index: &mut usize) -> Option<&'a str> {
    let word = args.get(*index)?;
    *index += 1;
    *word
}

/// The script a shell is handed by `-c`, `-lc` and their like, when the words write it out. The
/// flags are the ones the network analyzer reads the same way, so both stop at the same words.
fn nested_c_script(args: &[Option<&str>]) -> Option<String> {
    let flag = args
        .iter()
        .position(|word| matches!(word, Some("-c" | "-lc" | "-ic" | "-sc" | "-cex")))?;
    let script = *args.get(flag + 1)?;
    script.map(|text| text.to_string())
}

/// The same words as `network` sees them, which reads an argument vector of owned words.
fn words_owned(args: &[Option<&str>]) -> Vec<Option<String>> {
    args.iter()
        .map(|word| word.map(str::to_string))
        .collect()
}

/// True when the text of a `jq` or `awk` program sends its output somewhere: to a named file
/// (`print > "out.txt"`, `. > "a.json"`, `printf x >> "log"`), through another program
/// (`print | "sort"`) or out of the language (`system("cp a b")`). The same marks in a condition
/// — `NR>1`, `x >= 2`, `a || b` — compare two numbers and write nothing, so a total computed from
/// a CSV stays the read it is.
fn writes_from_its_text(text: &str) -> bool {
    if text.contains("system(") {
        return true;
    }
    let mut rest = text;
    while let Some(at) = rest.find(['>', '|']) {
        // A write says where: a quoted target, or a word that holds one.
        let after = rest[at + 1..].trim_start();
        if after.starts_with(['"', '\'', '$']) {
            return true;
        }
        rest = &rest[at + 1..];
    }
    false
}

/// The program a wrapper runs and its arguments; `None` when the wrapper's words hide it.
fn unwrap_wrapper<'a>(
    program: &'a str,
    args: &'a [Option<&str>],
) -> Option<(&'a str, Vec<Option<&'a str>>)> {
    if !WRAPPERS.contains(&program) {
        return Some((program, args.to_vec()));
    }
    // `timeout` takes a duration before the program, `nice` an adjustment that reads as an
    // option. Both run what their remaining words name.
    let skipped = usize::from(matches!(program, "timeout" | "gtimeout"));
    let mut index = 0;
    let mut skipped_operands = 0;
    while index < args.len() {
        // The wrapper's program is only known when the command runs.
        let word = args[index]?;
        index += 1;
        if word.starts_with('-') && word.len() > 1 {
            if WRAPPER_VALUES.contains(&word) {
                index += 1;
            }
            continue;
        }
        if skipped_operands < skipped {
            skipped_operands += 1;
            continue;
        }
        return Some((word, args[index..].to_vec()));
    }
    None
}

/// The `command` and `file_redirect` nodes of a tree, in the order they are written.
fn collect<'a>(node: Node<'a>, nodes: &mut Vec<Node<'a>>) {
    if matches!(node.kind(), "command" | "file_redirect") {
        nodes.push(node);
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        collect(child, nodes);
    }
}

/// The program a command names, or `None` when its name is only known at run time.
fn command_name(node: Node<'_>, script: &str) -> Option<String> {
    let mut cursor = node.walk();
    let name = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == "command_name")?
        .named_child(0)?;
    parse_literal_shell_word(name, script)
}

/// A word the shell hands over as written, `~/` at the front included: bash expands the home
/// directory itself, and the words still say which file is meant. Anything else the shell
/// would still expand is not a word yet.
fn literal_word(node: Node<'_>, script: &str) -> Option<String> {
    if node.kind() == "word"
        && let Some(rest) = node
            .utf8_text(script.as_bytes())
            .ok()
            .and_then(|text| text.strip_prefix("~/"))
    {
        let mut cursor = node.walk();
        let plain = node.named_children(&mut cursor).next().is_none()
            && !rest.contains(['{', '}', '*', '?', '[', ']', '\\', '~', '^', '#', '$', '`']);
        if plain {
            return node.utf8_text(script.as_bytes()).ok().map(str::to_string);
        }
    }
    parse_literal_shell_word(node, script)
}

/// The words after a command's name, each as written or `None` when it is computed.
/// Redirections are read where the walk meets them, and a `NAME=value` in front of a command
/// writes no file.
/// The spelling of the one computed argument of `node` that reads as a file path: it holds a
/// `/` or a `.`, is not an option, a URL or an assignment. `None` for none, or for more than one.
fn computed_path_spelling(node: Node<'_>, script: &str) -> Option<String> {
    let mut cursor = node.walk();
    let mut found: Option<String> = None;
    for child in node.named_children(&mut cursor) {
        if matches!(
            child.kind(),
            "command_name"
                | "variable_assignment"
                | "file_redirect"
                | "heredoc_redirect"
                | "herestring_redirect"
        ) || literal_word(child, script).is_some()
        {
            continue;
        }
        let text = child.utf8_text(script.as_bytes()).ok()?.trim();
        let text = text
            .strip_prefix(['"', '\''])
            .and_then(|rest| rest.strip_suffix(['"', '\'']))
            .unwrap_or(text);
        if text.starts_with('-')
            || text.contains("://")
            || text.contains('=')
            || !(text.contains('/') || text.contains('.'))
            || text.contains(['\n', '`'])
            || text.chars().count() > 60
        {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(text.to_string());
    }
    found
}

fn command_arguments(node: Node<'_>, script: &str) -> Vec<Option<String>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| {
            !matches!(
                child.kind(),
                "command_name"
                    | "variable_assignment"
                    | "file_redirect"
                    | "heredoc_redirect"
                    | "herestring_redirect"
            )
        })
        .map(|child| literal_word(child, script))
        .collect()
}

/// The name of a program without its directory: `/bin/rm` is `rm` to the rules here.
fn program_name(program: &str) -> &str {
    Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program)
}

/// The rule for a program that unpacks an archive, if this module has one.
fn extractor_for(program: &str) -> Option<&'static Extractor> {
    EXTRACTORS
        .iter()
        .find(|(name, _)| *name == program)
        .map(|(_, shape)| shape)
}

/// The suffix a compressor adds or takes off, if this module knows the program.
fn compressor_for(program: &str) -> Option<&'static str> {
    COMPRESSORS
        .iter()
        .find(|(name, _)| *name == program)
        .map(|(_, suffix)| *suffix)
}

/// True for a word that is a file name already, with nothing left for the run to work out. A glob
/// stands for several files and a `$` for a name nobody has yet, and the point of the compressor
/// rule is that it names the file: once the operand is not one name, the name it is worked out to
/// is a guess, and a guess is the one thing this module does not print.
fn is_plain_name(word: &str) -> bool {
    !word
        .chars()
        .any(|c| matches!(c, '*' | '?' | '[' | ']' | '{' | '}' | '$' | '`' | '(' | ')' | ';' | '|'))
}

/// The name a compressor writes: its operand with the suffix added, or with a compression suffix
/// taken off. `None` when the name carries no suffix this program knows, because what comes out of
/// `gunzip notes.md` is not a name the words give.
fn result_name(operand: &str, suffix: &str, decompresses: bool) -> Option<String> {
    if !decompresses {
        return Some(format!("{operand}{suffix}"));
    }
    COMPRESSION_SUFFIXES
        .iter()
        .find(|(end, _)| operand.len() > end.len() && operand.ends_with(end))
        .map(|(end, replacement)| {
            format!(
                "{}{replacement}",
                &operand[..operand.len() - end.len()]
            )
        })
}

/// The letters that make a bare first word a `tar` bundle rather than a file: the actions tar
/// takes. `t` is one, so a listing bundle reads as the read it is.
const TAR_ACTION_LETTERS: [char; 6] = ['x', 'c', 't', 'r', 'd', 'A'];

/// The leading word `tar` reads as its own options: the `xf` of `tar xf bundle.tar`. Only the
/// first word, only letters, and only when they name an action — a file operand spelled with
/// ordinary letters stays the operand it is.
fn tar_option_bundle<'a>(args: &[Option<&'a str>]) -> Option<&'a str> {
    let word = *args.first()?;
    let word = word?;
    if word.is_empty() || word.starts_with('-') {
        return None;
    }
    let mut actions = 0;
    for letter in word.chars() {
        if !letter.is_ascii_alphabetic() {
            return None;
        }
        actions += usize::from(TAR_ACTION_LETTERS.contains(&letter));
    }
    (actions > 0).then_some(word)
}

/// True for a command with only the `&&` chain it belongs to, a redirect, a pipe and the
/// script above it: the test `session_scope` uses for a `cd` whose directory the rest of the
/// script runs in. A `cd` inside a subshell, a loop or a function moves a shell that is not
/// the one those commands run in.
fn front_of_script(node: Node<'_>) -> bool {
    let mut current = node;
    while let Some(parent) = current.parent() {
        if !matches!(
            parent.kind(),
            "list" | "program" | "redirected_statement" | "pipeline"
        ) {
            return false;
        }
        current = parent;
    }
    true
}

/// True when `&&` joins this command to the one after it, which is what makes its directory
/// the one the rest writes into. A `;` or a newline leaves the rest where it started.
/// In `a && b && c` the grammar nests the chain to the left, so only `a` has the `&&` after it
/// as its own sibling: the `&&` that follows `b` stands after the chain `a && b`. Climbing
/// through the lists it ends finds it. A subshell, a loop or a function stops the climb, so a
/// `cd` inside one is not joined to the commands outside it.
fn joined_by_and(node: Node<'_>) -> bool {
    let mut current = node;
    loop {
        match current.next_sibling() {
            Some(token) => return token.kind() == "&&",
            None => {
                let Some(parent) = current.parent() else {
                    return false;
                };
                if parent.kind() != "list" {
                    return false;
                }
                current = parent;
            }
        }
    }
}

/// True when no `||` stands in the chain the command belongs to. With one, the commands after
/// the `cd` can run without the `cd` having run at all, and the directory they write in is not
/// the one the words name.
fn chain_uses_only_and(node: Node<'_>) -> bool {
    let mut current = node;
    while let Some(parent) = current.parent() {
        if parent.kind() == "list" {
            let mut cursor = parent.walk();
            if parent
                .children(&mut cursor)
                .any(|child| child.kind() == "||")
            {
                return false;
            }
        }
        current = parent;
    }
    true
}

/// What a redirection does with a file.
enum Redirect {
    /// `<`, `<&`, and a duplicated or closed descriptor: no file is written.
    NotAFile,
    /// The target is only known when the command runs, or the operator is not one here.
    Hidden,
    /// A write, with the operator for its `how` and the destination as the words wrote it.
    Write {
        how: String,
        destination: Option<String>,
    },
}

/// The operator and the destination of one redirection.
fn redirect_write(node: Node<'_>, script: &str) -> Redirect {
    let mut cursor = node.walk();
    let mut operator: Option<&str> = None;
    let mut descriptor = String::new();
    let mut destination = String::new();
    let mut parts = 0;
    let mut hidden = false;
    for child in node.children(&mut cursor) {
        if child.kind() == "file_descriptor" {
            descriptor = child
                .utf8_text(script.as_bytes())
                .unwrap_or_default()
                .to_string();
            continue;
        }
        if !child.is_named() {
            let kind = child.kind();
            if READ_OPERATORS.contains(&kind) {
                return Redirect::NotAFile;
            }
            if WRITE_OPERATORS.contains(&kind) {
                operator = Some(kind);
            } else if !kind.trim().is_empty() {
                // An operator this module does not know could write anything.
                return Redirect::Hidden;
            }
            continue;
        }
        // The named children spell the destination.
        parts += 1;
        match literal_word(child, script) {
            Some(word) => destination.push_str(&word),
            None => hidden = true,
        }
    }
    let Some(operator) = operator else {
        return Redirect::NotAFile;
    };
    // `2>&1` copies a descriptor and `>&-` closes one; neither writes a file. A `>&` to a word
    // that is not a descriptor number is a write to that file.
    let descriptor_only = operator == ">&"
        && !destination.is_empty()
        && (destination == "-" || destination.chars().all(|c| c.is_ascii_digit()));
    if descriptor_only {
        return Redirect::NotAFile;
    }
    if parts == 0 {
        return Redirect::Hidden;
    }
    let how = match descriptor.as_str() {
        "" | "1" => operator.to_string(),
        descriptor => format!("{descriptor}{operator}"),
    };
    Redirect::Write {
        how,
        destination: (!hidden).then_some(destination),
    }
}

/// Whether a path is there, from metadata alone and refusing to guess through a symlink.
fn exists_without_a_symlink(path: &Path) -> Existence {
    let mut current = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                current.pop();
            }
            other => {
                current.push(other.as_os_str());
                match fs::symlink_metadata(&current) {
                    // Nothing below a directory that is not there can be there either.
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        return Existence::Absent;
                    }
                    // A directory we may not look in says nothing about what is in it.
                    Err(_) => return Existence::Unknown,
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        return Existence::Symlink;
                    }
                    Ok(_) => {}
                }
            }
        }
    }
    Existence::Present
}

/// What metadata says about a path, without following a symlink.
enum Existence {
    /// There, with no symlink anywhere in the path.
    Present,
    /// Some part of the path is not there, so the path is not either.
    Absent,
    /// A symlink in the path: the write lands somewhere the words do not say.
    Symlink,
    /// Metadata could not be read, which proves nothing either way.
    Unknown,
}

/// The same path with `.` and `..` removed, resolved lexically. Nothing is opened, so a
/// symlinked directory is not followed: that is what [`exists_without_a_symlink`] is for.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// A write to one of the standard devices is not a write to a file.
fn is_not_a_file(path: &Path) -> bool {
    NOT_A_FILE.iter().any(|name| path == Path::new(name))
}

/// Bash opens a connection, not a file, for `/dev/tcp/host/port` and `/dev/udp/host/port`.
fn is_a_connection(path: &Path) -> bool {
    path.starts_with("/dev/tcp") || path.starts_with("/dev/udp")
}

/// The file `-w filename:<file>` writes the summary text to, when that is what the format is.
fn summary_file(format: &str) -> Option<String> {
    let (name, path) = format.split_once(':')?;
    (name == "filename").then(|| path.to_string())
}

/// The name `-O` and `wget -P` take from a URL.
fn url_file_name(url: &str) -> Option<&str> {
    let name = url.split(['?', '#']).next()?.rsplit('/').next()?;
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
#[path = "writes_tests.rs"]
mod tests;
