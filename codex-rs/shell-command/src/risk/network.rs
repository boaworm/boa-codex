//! boa-codex (classifier): which way data flows for the network programs in a command, and the
//! one-line summary of what they do. Filled in by classifier task 02.
//!
//! Every program in the command is read with the same bash grammar the approval code uses, also
//! inside pipelines, `&&` and `;` chains, subshells, loops and substitutions, and read through
//! the wrappers an approval looks past (`env`, `timeout`, `nice`, `command`, `NAME=value`
//! prefixes). A program is only ever reported as a plain fetch when its direction of data can
//! be read from its own words: a computed value, an option this table does not know or a tool
//! this module cannot follow comes out as [`NetworkEffect::Unreadable`] instead, which keeps it
//! out of the calm end of the verdict.
//!
//! The only input this module reads besides the command line is file metadata, for the size of
//! a payload the command names (`curl -T build.tar.gz`); nothing is read, written or spawned.
//! Writes are *named* here (`curl -o out`, `wget -P dir`) so a person can see where a download
//! lands, but their target is not classified: [`crate::risk::writes`] says whose file it is.
//!
//! A credential in the command line is never repeated: it is redacted to `***` wherever it
//! would appear, and only the kind of it is named ("Authorization header").

use std::collections::VecDeque;
use std::path::Path;
use std::path::PathBuf;

use tree_sitter::Node;

use super::RiskContext;
use crate::bash::extract_bash_command;
use crate::bash::parse_literal_shell_word;
use crate::bash::try_parse_shell;
use crate::exact_scope::program_family;
use url::Url;

/// What one network program in the command does with data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkEffect {
    /// Only reads from the network. `method` is `GET` or `HEAD` for the HTTP tools and the name
    /// of the read for the others (`clone`, `fetch`, `ls-remote`, `submodule update`, `download`,
    /// `update`, `source`, `copy`, `probe`); `url` when it can be read.
    Fetch {
        tool: String,
        method: String,
        url: Option<String>,
    },
    /// Sends local data: a request body, an upload, an `@file`, a `git push`. `what` says what
    /// is sent, `size` its size in bytes when it can be known.
    SendsLocalData {
        tool: String,
        what: String,
        size: Option<u64>,
    },
    /// Feeds what it downloads to a shell or interpreter (`curl ... | sh`).
    FeedsShell { tool: String },
    /// A network program whose effect cannot be read for certain.
    Unreadable { why: String },
}

/// Everything the network analysis found in one command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkFindings {
    /// One entry per network program; empty when the command uses none.
    pub effects: Vec<NetworkEffect>,
    /// A one-line plain-language summary, credentials redacted.
    pub summary: Option<String>,
    /// True when the command line carries a credential (token, password, auth header).
    pub credentials_in_command: bool,
    /// The variables a credential's value is taken from, when the words name one
    /// (`$GITHUB_TOKEN`). A literal value never comes here: an unreadable credential is named by
    /// its kind, and a readable one is redacted wherever it appears.
    pub credential_variables: Vec<String>,
    /// False when the analysis has not run or could not read the command at all.
    pub analysed: bool,
}

/// The network findings for `command`: which way its data flows, and one line that says so.
/// `ctx` is the session: it says where the command runs, which is where a payload named by a
/// relative path (`curl -T build.tar.gz`) is looked up, and what `~/secrets` means.
pub fn network_findings(command: &[String], ctx: &RiskContext) -> NetworkFindings {
    if command.is_empty() {
        return NetworkFindings::default();
    }
    let mut scan = Scan {
        run_dir: ctx.cwd.clone(),
        home: ctx.home.clone(),
        ..Default::default()
    };
    match extract_bash_command(command) {
        Some((_, script)) => scan.script(script, 0),
        // Not a shell script handed to `-c`: the argument vector is the command itself.
        None => scan.argv(command),
    }
    scan.findings()
}

/// How far a `bash -c "..."` inside the script is read for the tools it runs. `writes` stops at
/// the same depth, so a script too deep for one analyzer is too deep for the other and the claim
/// pushed here for it is the one the person sees.
pub(crate) const MAX_NESTED_SHELLS: usize = 3;

/// What is reported when the grammar cannot be made sense of at all.
const UNREADABLE_SCRIPT: &str = "the script cannot be parsed";

/// The commands found so far, and whether any of them was unreadable as a whole.
#[derive(Default)]
struct Scan {
    steps: Vec<Step>,
    /// A script the grammar could not read: nothing this command does is a plain fetch.
    unreadable_script: bool,
    /// Where the command runs: the directory a relative payload name is looked up in.
    run_dir: PathBuf,
    /// The session's home directory, so a payload written `~/secrets.pem` can be looked up too.
    home: Option<PathBuf>,
}

/// One program the command runs, as far as its words can be read.
#[derive(Debug, Clone, Default)]
struct Step {
    /// The program, once the wrappers an approval looks past are gone. `None` when the words
    /// do not name one; `hole` then says why.
    name: Option<String>,
    /// The words after the program. `None` for a word whose value only exists when it runs.
    args: Vec<Option<String>>,
    /// `NAME=value` in front of the program; the value is `None` when it is computed.
    assignments: Vec<(Option<String>, Option<String>)>,
    /// What the shell wires to its standard input and out of its standard output.
    redirects: Vec<Redirect>,
    /// True when what it downloads ends up in a shell: `curl ... | sh`, `bash <(curl ...)`.
    fed_shell: bool,
    /// True when this command is the one that reads a download another part of the script
    /// fetches: the `sh` of `curl ... | sh`, the `bash` of `bash <(curl ...)`. The `FeedsShell`
    /// finding says the whole of what happens there, so the interpreter does not also report
    /// itself unreadable next to it.
    consumes_a_download: bool,
    /// The words whose value only exists when the command runs, spelled as the script writes
    /// them. Their value cannot be read, but their spelling still says what they are for: a
    /// word spelled `Authorization: Bearer $TOKEN` carries a credential to the remote.
    hidden_words: Vec<String>,
    /// True when the shell hands it the previous command's output on standard input.
    stdin_from_a_pipe: bool,
    /// A script handed to `-c`, which is read for the tools it runs.
    nested: Option<String>,
    /// Why this command cannot be read at all, when the words do not give a program.
    hole: Option<String>,
    /// What the words say about this command but cannot be read: a wrapper option only known
    /// when the command runs, a computed argument.
    unreadable: Vec<String>,
    start: usize,
    /// Where the command runs, and the session's home: the two places a payload named by a
    /// relative path (`curl -T build.tar.gz`, `--data @~/secrets.json`) is looked up. Only its
    /// metadata is read, and only to say how big it is.
    run_dir: PathBuf,
    home: Option<PathBuf>,
}

/// A redirection the shell puts on a command.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Redirect {
    /// True when the shell feeds the command's standard input from it.
    input: bool,
    /// The file as written; `None` when only known when the command runs.
    target: Option<String>,
    /// Where the bytes come from or go to.
    kind: RedirectKind,
    /// The descriptor it is written on: the digits before the sign, so `2>` is standard error
    /// and a plain `>` is standard output.
    descriptor: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RedirectKind {
    File,
    /// `<<EOF`: the text follows in the script, but it is stdin, so its size is not counted.
    Heredoc,
    /// `<<<text`: stdin, and the text is written out.
    Herestring,
    /// `>&2` and friends: another descriptor, not a file.
    Descriptor,
}

impl Scan {
    /// An argument vector with no shell around it: one command, no pipeline.
    fn argv(&mut self, command: &[String]) {
        let words: Vec<Option<String>> = command.iter().map(|word| Some(word.clone())).collect();
        let mut step = Step {
            name: words.first().cloned().flatten(),
            args: words.get(1..).unwrap_or_default().to_vec(),
            start: 0,
            run_dir: self.run_dir.clone(),
            home: self.home.clone(),
            ..Default::default()
        };
        step.read_through_wrappers();
        self.steps.push(step);
    }

    /// Every command `script` runs, in the order it runs them, and what feeds a shell.
    fn script(&mut self, script: &str, depth: usize) {
        let Some(tree) = try_parse_shell(script) else {
            self.unreadable_script = true;
            return;
        };
        let root = tree.root_node();
        if root.has_error() {
            self.unreadable_script = true;
            return;
        }
        let mut commands = Vec::new();
        collect_commands(root, &mut commands);
        // Where each step of this script starts, to line commands up with pipeline segments.
        let mut starts: Vec<(usize, usize)> = Vec::new();
        for command in &commands {
            let step = Step::from_command(command, script, &self.run_dir, self.home.as_deref());
            let nested = step.nested.clone();
            let name = step.name.clone();
            let index = self.steps.len();
            starts.push((step.start, index));
            self.steps.push(step);
            if let Some(nested) = &nested {
                if depth < MAX_NESTED_SHELLS {
                    self.script(nested, depth + 1);
                } else {
                    let name = name.unwrap_or_else(|| "sh".to_string());
                    self.steps[index].unreadable.push(format!(
                        "`{name}` runs a script nested deeper than this classifier reads"
                    ));
                }
            }
        }
        // A marker for a script too deep to read: its tools are nobody's business here.
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            match node.kind() {
                "pipeline" => {
                    self.pipeline_feeds_shell(node, &starts);
                    self.pipeline_feeds_stdin(node, &starts);
                }
                "process_substitution" | "command_substitution" => {
                    self.substitution_feeds_shell(node, script, &starts);
                }
                _ => {}
            }
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                stack.push(child);
            }
        }
    }

    /// True when the step at `index` runs the code it is given, also behind a runner such as
    /// `sudo`, whose own words hide the shell that reads the pipe.
    fn runs_code(&self, index: usize) -> bool {
        let step = &self.steps[index];
        if step.name.as_deref().is_some_and(|name| runs_code(name)) {
            return true;
        }
        command_behind_a_runner(step).is_some_and(runs_code)
    }

    /// True when the step at `index` may run what it reads on standard input as code: a
    /// shell, an interpreter given no code of its own, or one whose code could turn what it
    /// reads into code. `python3 -c "json.load(sys.stdin)..."` and `python3 -m json.tool`
    /// read it as data. See [`given_code_reads_stdin_as_data`].
    fn runs_stdin_as_code(&self, index: usize) -> bool {
        if !self.runs_code(index) {
            return false;
        }
        let step = &self.steps[index];
        match step.name.as_deref() {
            Some(name) if runs_code(name) => !given_code_reads_stdin_as_data(name, &step.args),
            // Behind a runner (`sudo bash`): what the runner hands on is not read here.
            _ => true,
        }
    }

    /// The shell hands every segment after the first what the previous one printed.
    fn pipeline_feeds_stdin(&mut self, node: Node<'_>, starts: &[(usize, usize)]) {
        let mut cursor = node.walk();
        for segment in node
            .named_children(&mut cursor)
            .map(|segment| steps_in(segment, starts))
            .skip(1)
        {
            for index in segment {
                self.steps[index].stdin_from_a_pipe = true;
            }
        }
    }

    /// A download that ends up in the shell reading the next segment of the pipeline.
    fn pipeline_feeds_shell(&mut self, node: Node<'_>, starts: &[(usize, usize)]) {
        let mut cursor = node.walk();
        let segments: Vec<Vec<usize>> = node
            .named_children(&mut cursor)
            .map(|segment| steps_in(segment, starts))
            .collect();
        for (index, segment) in segments.iter().enumerate() {
            if !segment.iter().any(|step| self.runs_stdin_as_code(*step)) {
                continue;
            }
            let mut feeds = false;
            for step in segments[..index].iter().flatten() {
                if self.steps[*step].could_be_a_download() {
                    self.steps[*step].fed_shell = true;
                    feeds = true;
                }
            }
            // The segment that runs the download is told so: `FeedsShell` is the finding about
            // it, and the shell does not also report itself unreadable next to that.
            if feeds {
                for step in segment {
                    self.steps[*step].consumes_a_download = true;
                }
            }
        }
    }

    /// `bash <(curl ...)` and `sh -c "$(curl ...)`: the substitution prints a program that the
    /// enclosing shell then runs.
    fn substitution_feeds_shell(
        &mut self,
        node: Node<'_>,
        script: &str,
        starts: &[(usize, usize)],
    ) {
        let Some(owner) = enclosing_command(node) else {
            return;
        };
        // The step is read when it is here, because the runner's arguments say what runs.
        let owner_index = starts
            .iter()
            .find(|(start, _)| *start == owner.start_byte())
            .map(|(_, index)| *index);
        let runs_it = match owner_index {
            Some(index) => self.runs_code(index),
            None => command_program(owner, script).is_some_and(|name| runs_code(&name)),
        };
        if !runs_it {
            return;
        }
        let mut feeds = false;
        for (start, index) in starts {
            let inside = *start >= node.start_byte() && *start < node.end_byte();
            if inside && self.steps[*index].could_be_a_download() {
                self.steps[*index].fed_shell = true;
                feeds = true;
            }
        }
        // The shell reading what the substitution fetched is the one `FeedsShell` is about.
        if feeds {
            if let Some(index) = owner_index {
                self.steps[index].consumes_a_download = true;
            }
        }
    }

    /// The effects and the summary line for everything found.
    fn findings(self) -> NetworkFindings {
        let analysed = !self.unreadable_script;
        let mut effects = Vec::new();
        let mut clauses: Vec<String> = Vec::new();
        let mut credentials: Vec<String> = Vec::new();
        let mut variables: Vec<String> = Vec::new();
        for step in &self.steps {
            let report = analyze(step);
            effects.extend(report.effects);
            clauses.extend(report.clause);
            for variable in report.credential_variables {
                if !variables.contains(&variable) {
                    variables.push(variable);
                }
            }
            for kind in report.credentials {
                if !credentials.contains(&kind) {
                    credentials.push(kind);
                }
            }
        }
        if self.unreadable_script {
            effects.push(NetworkEffect::Unreadable {
                why: UNREADABLE_SCRIPT.to_string(),
            });
        }
        let clauses: Vec<String> = clauses.into_iter().map(|clause| redact(&clause)).collect();
        let mut summary = clauses.join("; ");
        if !summary.is_empty() && !credentials.is_empty() {
            summary.push_str(&format!(
                " (credentials in the command line: {})",
                credentials.join(", ")
            ));
        }
        NetworkFindings {
            effects,
            summary: (!summary.is_empty()).then_some(summary),
            credentials_in_command: !credentials.is_empty(),
            credential_variables: variables,
            analysed,
        }
    }
}

/// A command, with the redirections written around it: the grammar puts `< file` and `<<EOF`
/// beside the command rather than inside it, so they are collected together here.
struct Command<'a> {
    node: Node<'a>,
    redirects: Vec<Node<'a>>,
}

/// Every command in the script, in the order they are written.
fn collect_commands<'a>(node: Node<'a>, into: &mut Vec<Command<'a>>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            // Recurse into it as well: a command holds another one inside `$( ... )`
            // and `< ( ... )`, and those are counted too.
            "command" => {
                into.push(Command {
                    node: child,
                    redirects: Vec::new(),
                });
                collect_commands(child, into);
            }
            "redirected_statement" => {
                let mut redirects = Vec::new();
                let mut inner: Vec<Command<'a>> = Vec::new();
                let mut parts = child.walk();
                for part in child.named_children(&mut parts) {
                    match part.kind() {
                        "file_redirect" | "heredoc_redirect" | "herestring_redirect" => {
                            redirects.push(part);
                        }
                        "command" => inner.push(Command {
                            node: part,
                            redirects: Vec::new(),
                        }),
                        // A compound statement: every command inside it reads that standard input.
                        _ => collect_commands(part, &mut inner),
                    }
                }
                for mut command in inner {
                    command.redirects.extend(redirects.iter().copied());
                    into.push(command);
                }
            }
            _ => collect_commands(child, into),
        }
    }
    into.sort_by_key(|command| command.node.start_byte());
}

/// The steps written inside `node`, which is one segment of a pipeline.
fn steps_in(node: Node<'_>, starts: &[(usize, usize)]) -> Vec<usize> {
    let mut found = Vec::new();
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        if current.kind() == "command"
            && let Some((_, index)) = starts
                .iter()
                .find(|(start, _)| *start == current.start_byte())
        {
            found.push(*index);
        }
        let mut cursor = current.walk();
        for child in current.named_children(&mut cursor) {
            stack.push(child);
        }
    }
    found.sort();
    found
}

/// The command a substitution stands in the place of, if it has one.
fn enclosing_command(node: Node<'_>) -> Option<Node<'_>> {
    let mut current = node.parent()?;
    while current.kind() != "command" {
        current = current.parent()?;
    }
    Some(current)
}

/// The program a `command` node names, wrappers and all.
fn command_program(node: Node<'_>, script: &str) -> Option<String> {
    let mut cursor = node.walk();
    let name = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == "command_name")?;
    literal_word(name.named_child(0), script)
}

/// A word the shell passes as written; `None` for one whose value comes later.
fn literal_word(node: Option<Node<'_>>, script: &str) -> Option<String> {
    node.and_then(|node| parse_literal_shell_word(node, script))
}

/// The word as the script spells it, with the quotes that only hold it together taken off.
/// A computed word has no value to read here, but its spelling still says what it is for, and
/// that is enough to name a credential: `Authorization: Bearer $TOKEN` sends a token wherever
/// the request goes. Never shown as a value, only as the name of the variable.
fn word_spelling(node: Node<'_>, script: &str) -> String {
    let text = node
        .utf8_text(script.as_bytes())
        .unwrap_or_default()
        .trim()
        .to_string();
    let stripped = text
        .strip_prefix(['"', '\''])
        .and_then(|rest| rest.strip_suffix(['"', '\'']))
        .unwrap_or(&text);
    stripped.trim().to_string()
}

impl Step {
    fn from_command(
        command: &Command<'_>,
        script: &str,
        run_dir: &Path,
        home: Option<&Path>,
    ) -> Step {
        let mut step = Step {
            start: command.node.start_byte(),
            run_dir: run_dir.to_path_buf(),
            home: home.map(Path::to_path_buf),
            ..Default::default()
        };
        let mut cursor = command.node.walk();
        let mut named = false;
        for child in command.node.named_children(&mut cursor) {
            match child.kind() {
                "command_name" => {
                    named = true;
                    step.name = literal_word(child.named_child(0), script);
                }
                "variable_assignment" => {
                    let name = child
                        .child_by_field_name("name")
                        .and_then(|name| name.utf8_text(script.as_bytes()).ok())
                        .map(str::to_string);
                    let value = match child.child_by_field_name("value") {
                        Some(value) => literal_word(Some(value), script),
                        None => Some(String::new()),
                    };
                    step.assignments.push((name, value));
                }
                "file_redirect" | "heredoc_redirect" | "herestring_redirect" => {
                    step.redirects.push(read_redirect(child, script));
                }
                // A comment or a label changes nothing; anything else is a word.
                "comment" => {}
                _ => {
                    let word = literal_word(Some(child), script);
                    if word.is_none() {
                        step.hidden_words.push(word_spelling(child, script));
                    }
                    step.args.push(word);
                }
            }
        }
        if !named {
            step.hole = Some("a command the parser did not read".to_string());
        }
        for redirect in &command.redirects {
            step.redirects.push(read_redirect(*redirect, script));
        }
        step.read_through_wrappers();
        step.read_nested_shell();
        step
    }

    /// True for a program this module knows anything about. Its lists say what each one does,
    /// so any of them in front of a pipe could be the download the next segment runs.
    fn could_be_a_download(&self) -> bool {
        self.name
            .as_deref()
            .is_some_and(|name| !name.contains('/') && is_a_known_program(program_family(name)))
    }

    /// True when a `NAME=value` in front of the command changes where its data goes, what it
    /// trusts or which program runs: nothing about it is then a plain read.
    fn steered(&self) -> bool {
        self.assignments.iter().any(|(name, _value)| {
            name.as_deref()
                .is_some_and(|name| steers_the_command(name).is_some())
        })
    }

    /// The program a wrapper runs, the way the approval code reads through it.
    fn read_through_wrappers(&mut self) {
        for _ in 0..3 {
            let Some(name) = self.name.clone() else {
                return;
            };
            if !is_a_wrapper(&name) {
                return;
            }
            if program_family(&name) == "env" {
                // `env NAME=value curl ...` sets the variable for the command it runs, so the
                // words count as the assignments in front of it.
                while self
                    .args
                    .first()
                    .and_then(Option::as_deref)
                    .is_some_and(|word| word.contains('='))
                {
                    let Some(assignment) = self.args.remove(0) else {
                        break;
                    };
                    let (variable, value) = match assignment.split_once('=') {
                        Some((name, value)) => (Some(name.to_string()), Some(value.to_string())),
                        None => (None, None),
                    };
                    self.assignments.push((variable, value));
                }
            }
            match wrapper_runs(&name, &self.args) {
                Wrapper::Runs(at) if at < self.args.len() => {
                    let program = self.args[at].clone();
                    self.args = self.args.get(at + 1..).unwrap_or_default().to_vec();
                    match program.as_deref() {
                        None => {
                            self.hole =
                                Some(format!("`{name}` runs a program the words do not name"));
                            self.name = None;
                            return;
                        }
                        Some(word) if word.starts_with('-') || word.contains('=') => {
                            self.hole = Some(format!(
                                "`{name}` is used in a way this classifier does not read"
                            ));
                            self.name = None;
                            return;
                        }
                        Some(_) => self.name = program,
                    }
                }
                Wrapper::Runs(_) => {
                    // Nothing after the wrapper: it runs nothing.
                    self.name = None;
                    return;
                }
                Wrapper::Nothing => {
                    // `command -v curl` only asks whether a program exists.
                    self.name = None;
                    return;
                }
                Wrapper::Unreadable => {
                    // The wrapper's own words are only known when it runs, but the words after
                    // them still name what it runs: start there and say what was hidden.
                    let at = self
                        .args
                        .iter()
                        .position(|word| word.as_deref().is_some_and(is_a_tool_name));
                    match at {
                        Some(at) => {
                            self.unreadable.push(format!(
                                "the options of `{name}` are only known when the command runs"
                            ));
                            self.name = self.args[at].clone();
                            self.args = self.args.get(at + 1..).unwrap_or_default().to_vec();
                        }
                        None => {
                            self.hole =
                                Some(format!("`{name}` runs a program the words do not name"));
                            self.name = None;
                            self.args.clear();
                            return;
                        }
                    }
                }
            }
        }
    }

    /// The script a nested `bash -c "..."` is handed, when it is written out.
    fn read_nested_shell(&mut self) {
        let Some(name) = &self.name else { return };
        if !is_a_shell(name) {
            return;
        }
        let flag = self.args.iter().position(|word| {
            matches!(word.as_deref(), Some("-c" | "-lc" | "-ic" | "-sc" | "-cex"))
        });
        let Some(flag) = flag else {
            // `bash file.sh`: the file's contents are not read, only its metadata may be.
            if self
                .args
                .iter()
                .any(|word| matches!(word, Some(word) if !word.starts_with('-')))
            {
                self.unreadable.push(format!(
                    "`{name}` runs a script file, whose contents are not read"
                ));
            }
            return;
        };
        match self.args.get(flag + 1) {
            Some(Some(nested)) => self.nested = Some(nested.clone()),
            Some(None) => self.unreadable.push(format!(
                "the script `{name} -c` runs is only known when it runs"
            )),
            None => {}
        }
    }
}

/// The redirection of one command, and which way it goes.
fn read_redirect(node: Node<'_>, script: &str) -> Redirect {
    let text = node.utf8_text(script.as_bytes()).unwrap_or_default();
    let head = text.trim_start_matches(|digit: char| digit.is_ascii_digit());
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    let mut cursor = node.walk();
    let destination = node
        .named_children(&mut cursor)
        .filter(|child| child.kind() != "file_descriptor")
        .last();
    let kind = match node.kind() {
        "heredoc_redirect" => RedirectKind::Heredoc,
        "herestring_redirect" => RedirectKind::Herestring,
        // `2>&1` and `<&0` move a descriptor around; no file is named.
        _ if head.starts_with("<&") || head.starts_with(">&") || destination.is_none() => {
            RedirectKind::Descriptor
        }
        _ => RedirectKind::File,
    };
    let target = match kind {
        RedirectKind::Descriptor | RedirectKind::Heredoc => None,
        RedirectKind::Herestring | RedirectKind::File => literal_word(destination, script),
    };
    Redirect {
        input: head.starts_with('<'),
        target,
        kind,
        descriptor: digits.parse().ok(),
    }
}

/// Where the shell sends the command's standard output, when it redirects it to a file.
fn stdout_redirect(step: &Step) -> Option<&str> {
    step.redirects
        .iter()
        .filter(|redirect| !redirect.input && redirect.kind == RedirectKind::File)
        .filter(|redirect| redirect.descriptor.unwrap_or(1) == 1)
        .find_map(|redirect| redirect.target.as_deref())
}

/// What one program adds to the findings.
#[derive(Debug, Default)]
struct Report {
    effects: Vec<NetworkEffect>,
    /// This program's clause of the summary line.
    clause: Option<String>,
    /// The kinds of credential the command line carries, never the credential itself.
    credentials: Vec<String>,
    /// The variables those credentials' values come from, when the words name one.
    credential_variables: Vec<String>,
}

impl Report {
    fn unreadable(&mut self, why: impl Into<String>) {
        self.effects
            .push(NetworkEffect::Unreadable { why: why.into() });
    }

    fn credential(&mut self, kind: impl Into<String>) {
        self.credentials.push(kind.into());
    }

    /// One request that only reads, and where its answer lands.
    fn fetch(&mut self, tool: &str, method: &str, url: Option<String>) {
        self.effects.push(NetworkEffect::Fetch {
            tool: tool.to_string(),
            method: method.to_string(),
            url,
        });
    }

    /// One thing the command sends out of the machine.
    fn sends(&mut self, tool: &str, payload: &Payload, destination: &str) {
        self.effects.push(NetworkEffect::SendsLocalData {
            tool: tool.to_string(),
            what: format!("{} to {destination}", payload.description),
            size: payload.size,
        });
    }
}

/// The findings for one command in the script.
fn analyze(step: &Step) -> Report {
    let mut report = Report::default();
    for why in &step.unreadable {
        report.unreadable(why.clone());
    }
    for (name, _value) in &step.assignments {
        if let Some(name) = name
            && let Some(changed) = steers_the_command(name)
        {
            report.unreadable(format!(
                "`{name}=` in front of the command changes {changed}"
            ));
        }
    }
    if let Some(hole) = &step.hole {
        report.unreadable(hole.clone());
        return report;
    }
    let Some(name) = &step.name else {
        // A command that runs nothing at all, like `command -v curl`.
        return report;
    };
    match tool_for(name, &step.args) {
        Some((tool, skip)) => {
            // A word whose value only exists when the command runs can still be spelled like a
            // credential, and a network program is where that matters: it goes to the remote.
            for shape in &step.hidden_words {
                if let Some(kind) = shape_credential(shape) {
                    report.credential(kind);
                    if let Some(variable) = credential_variable(shape) {
                        report.credential_variables.push(variable);
                    }
                }
            }
            // A credential the option table found, with a word the shell fills in for its value:
            // `--oauth2-bearer $API_TOKEN`. The line says which variable goes out; a value,
            // literal or computed, never appears in it.
            if !report.credentials.is_empty() && report.credential_variables.is_empty() {
                if let Some(variable) = step.hidden_words.iter().find_map(|shape| a_bare_variable(shape))
                {
                    report.credential_variables.push(variable);
                }
            }
            let label = tool.label(name);
            tool.run(&label, &step.args[skip..], step, &mut report);
            if step.fed_shell {
                // The download is the finding: the read underneath it is the same bytes the
                // shell then runs, so naming both says one thing twice.
                report
                    .effects
                    .retain(|effect| !matches!(effect, NetworkEffect::Fetch { .. }));
                report
                    .effects
                    .push(NetworkEffect::FeedsShell { tool: label });
            }
        }
        None => read_the_rest(name, step, &mut report),
    }
    if step.steered() {
        // The words in front of the command change where it sends, what it trusts or what it
        // runs, so nothing it does can be reported as a plain read. Why is already in `report`.
        report
            .effects
            .retain(|effect| !matches!(effect, NetworkEffect::Fetch { .. }));
    }
    report
}

/// True when this module is the one that speaks for `name`, so [`crate::risk::writes`] stays
/// quiet about it and a command is reported once for it. A network tool is not: the local files
/// of `scp`, `curl -o` and `git` are judged there. A wrapper is not either, because `writes`
/// reads through a different set of wrappers and would then report nothing at all. A program
/// whose business is local files is not either: `writes` has the rule for it, and for the ones it
/// has no rule for it reports a write it cannot name. Everything else — an interpreter, a runner,
/// a downloader-and-runner, or a program neither analyzer has ever heard of — gets its one
/// finding here, and is never GREEN.
pub(crate) fn speaks_for(name: &str, args: &[Option<String>]) -> bool {
    if tool_for(name, args).is_some() || is_a_wrapper(name) {
        return false;
    }
    let family = program_family(name);
    !READ_ONLY_LOCAL_TOOLS.contains(&family) && !writes_judges(name)
}

/// True for a program whose whole business is local files, which `writes` judges. The list is
/// spelled with the names as they are typed and [`program_family`] cuts `bzip2` down to `bzip`, so
/// both spellings are tried: on the family alone `bzip2` would be reported here *and* written about
/// by `writes`, and its one write would be named twice in one line.
fn writes_judges(name: &str) -> bool {
    let spelled = name.rsplit('/').next().unwrap_or(name);
    LOCAL_WRITERS.contains(&program_family(name)) || LOCAL_WRITERS.contains(&spelled)
}

/// A program [`tool_for`] has no table for: what can be said about it, said plainly. Only what it
/// does to the network, or to the code and the programs it runs, is said here; where it writes is
/// [`crate::risk::writes`] to say, so a program with no network effect yields no effect at all.
fn read_the_rest(name: &str, step: &Step, report: &mut Report) {
    // The name as it is spelled. `program_family` cuts `sqlite3` to `sqlite` and `mkfs.ext4` to
    // `mkfs.ext`, which is what the tables below want and not what a sentence wants.
    let shown = name.rsplit('/').next().unwrap_or(name);
    let family = program_family(name);
    if is_an_interpreter(family) {
        // The shell of `curl ... | sh`, the shell whose `-c` script was read, and a command that
        // already carries a claim of its own: something else says what cannot be read there, and
        // saying it twice is noise, not safety.
        if step.consumes_a_download || step.nested.is_some() || !step.unreadable.is_empty() {
            return;
        }
        let named = names_a_network_tool(&step.args);
        let suffix = match named {
            Some(tool) => format!(", and it names `{tool}`"),
            None => String::new(),
        };
        report.unreadable(format!(
            "`{shown}` runs code this classifier cannot read{suffix}"
        ));
    } else if RUNS_ANOTHER_PROGRAM.contains(&family) {
        report.unreadable(format!(
            "`{shown}` runs another program, named in its words"
        ));
    } else if DOWNLOADS_AND_RUNS.contains(&family) {
        report.unreadable(format!(
            "`{shown}` downloads from the network and runs it"
        ));
    } else if READ_ONLY_LOCAL_TOOLS.contains(&family) {
        // Neither of the network's business: it reads and prints, and runs nothing.
    } else if writes_judges(name) {
        // Local files and nothing else: `writes` places them and says whose file each one is.
    } else {
        report.unreadable(format!("unknown tool `{shown}`"));
    }
}

/// A wrapper's own words, and where the program it runs starts.
enum Wrapper {
    /// The index of the program it runs.
    Runs(usize),
    /// It runs nothing at all: `command -v curl` only asks whether a program exists.
    Nothing,
    /// Its words are not readable enough to say what runs.
    Unreadable,
}

/// How far a wrapper's own words reach, so the program it runs can be read as the command.
///
/// Only wrappers whose options come before the command and say nothing about what runs are
/// read through; anything else stays the program it is.
fn wrapper_runs(name: &str, args: &[Option<String>]) -> Wrapper {
    let family = program_family(name);
    let mut index = 0;
    match family {
        "command" => {
            // `command -v curl` looks a name up instead of running it.
            if matches!(
                args.first().and_then(Option::as_deref),
                Some("-v" | "-V" | "-p")
            ) {
                return Wrapper::Nothing;
            }
        }
        "nohup" => {
            // No options of its own: whatever follows is the command.
        }
        "time" => {
            if matches!(args.first().and_then(Option::as_deref), Some("-p")) {
                index = 1;
            }
        }
        "nice" => {
            if let Some(option) = args.first().and_then(Option::as_deref)
                && option.starts_with('-')
            {
                index = 1;
                if matches!(option, "-n" | "--adjustment") {
                    if !matches!(args.get(1), Some(Some(_))) {
                        return Wrapper::Unreadable;
                    }
                    index += 1;
                }
            }
        }
        "timeout" | "gtimeout" => {
            // Options, then the duration, then the command.
            while let Some(option) = args.get(index).and_then(Option::as_deref) {
                if !option.starts_with('-') {
                    break;
                }
                let takes_value = matches!(option, "-k" | "-s" | "--kill-after" | "--signal");
                index += 1;
                if takes_value {
                    if args.get(index).is_none() || args[index].is_none() {
                        return Wrapper::Unreadable;
                    }
                    index += 1;
                }
            }
            if args.get(index).is_none() || args[index].is_none() {
                return Wrapper::Unreadable;
            }
            index += 1;
        }
        "stdbuf" => {
            while let Some(option) = args.get(index).and_then(Option::as_deref) {
                if !option.starts_with('-') {
                    break;
                }
                if option.starts_with("--filter") {
                    return Wrapper::Unreadable;
                }
                let takes_value = matches!(
                    option,
                    "-o" | "-i" | "-e" | "-W" | "--output" | "--input" | "--error"
                );
                index += 1;
                if takes_value {
                    if args.get(index).is_none() || args[index].is_none() {
                        return Wrapper::Unreadable;
                    }
                    index += 1;
                }
            }
        }
        "setsid" => {
            while let Some(option) = args.get(index).and_then(Option::as_deref) {
                if !option.starts_with('-') {
                    break;
                }
                let takes_value = matches!(option, "-o" | "--keep-fds");
                index += 1;
                if takes_value {
                    if args.get(index).is_none() || args[index].is_none() {
                        return Wrapper::Unreadable;
                    }
                    index += 1;
                }
            }
        }
        "env" => {
            // The `NAME=value` words in front are already taken out by the caller; an option
            // here (`env -i`, `env -S`) changes what env runs, so it is not read through.
            if args
                .first()
                .and_then(Option::as_deref)
                .is_some_and(|word| word.starts_with('-'))
            {
                return Wrapper::Unreadable;
            }
        }
        // A wrapper this function has no words for is not read through.
        _ => {
            return Wrapper::Unreadable;
        }
    }
    // A computed word where the program should be is unreadable, not a program named `-`.
    if args.get(index).is_none() {
        return Wrapper::Unreadable;
    }
    Wrapper::Runs(index)
}

/// One thing the command sends out of the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Payload {
    /// `3.4 KB of inline JSON`, `./secrets.pem (1.7 KB)`, `data from stdin (size unknown)`.
    description: String,
    /// Bytes, when the command line or the file's metadata says.
    size: Option<u64>,
    /// True when the bytes come from a local file or from standard input rather than out of
    /// the command line itself.
    from_the_machine: bool,
    /// True when the description already says the bytes arrive on standard input, so the
    /// summary does not have to name where they come from again.
    from_stdin: bool,
}

impl Payload {
    /// Text written out in the command line. `kind` names what it is: "inline JSON".
    fn inline(bytes: u64, kind: &str) -> Payload {
        Payload {
            description: format!("{} of {kind}", format_size(bytes)),
            size: Some(bytes),
            from_the_machine: false,
            from_stdin: false,
        }
    }

    /// A local file the command reads. Only its metadata is consulted, and only for the size.
    fn file(path: &str, step: &Step) -> Payload {
        let size = file_size(path, step);
        Payload {
            description: match size {
                Some(size) => format!("{path} ({})", format_size(size)),
                None => format!("{path} (size unknown)"),
            },
            size,
            from_the_machine: true,
            from_stdin: false,
        }
    }

    /// Standard input, whose content the command line does not give.
    fn stdin(content: Option<&str>) -> Payload {
        Payload {
            description: match content {
                Some(text) => format!("data from stdin ({})", format_size(text.len() as u64)),
                None => "data from stdin (size unknown)".to_string(),
            },
            size: content.map(|text| text.len() as u64),
            from_the_machine: true,
            from_stdin: true,
        }
    }

    /// A payload the words say exists but do not describe.
    fn hidden(what: &str) -> Payload {
        Payload {
            description: what.to_string(),
            size: None,
            from_the_machine: true,
            from_stdin: false,
        }
    }
}

/// What an HTTP-ish tool (curl, wget, httpie) is asked to do.
#[derive(Default)]
struct HttpScan {
    /// The method from `-X`/`--request`/`--method`, `None` when it is computed.
    method: Option<String>,
    /// True when a method was asked for in a way that cannot be read.
    method_hidden: bool,
    /// `-I`/`--head`.
    head: bool,
    /// `-G`/`--get`: the data goes into the URL and the request stays a GET.
    get_with_data: bool,
    /// Text bodies written in the command line: (text, what it is called).
    inline: Vec<(String, &'static str)>,
    /// Local files whose contents are sent.
    files: Vec<String>,
    /// Standard input is the payload.
    stdin: bool,
    /// A payload the words say exists but do not describe.
    hidden_payload: Option<String>,
    /// `-T`/`--upload-file`: the file itself is the request.
    upload: bool,
    urls: Vec<String>,
    url_hidden: bool,
    /// `-i FILE`: the URLs to fetch are written in a file, which this classifier does not read.
    reads_a_url_list: bool,
    /// The file behind `-i`; `None` when the words do not name it.
    url_list: Option<String>,
    /// Where the answer lands. `None` is stdout.
    output: Option<String>,
    /// The answer goes to a file named after the URL: `curl -O`, `wget` with no `-O`.
    named_after_url: bool,
    /// The directory a tool writes named files into (`wget -P`).
    directory: Option<String>,
    /// `curl --output-dir`, which also holds the file named by `-o` unless that names a path
    /// of its own. wget's `-P` does not do that, so it is not the same thing.
    output_dir: Option<String>,
    headers: usize,
    credentials: Vec<String>,
    unreadable: Vec<String>,
    /// An option this table does not know: its value may be the word the classifier took for
    /// a URL, so the URLs here are not to be trusted.
    doubtful: Option<String>,
    /// The options come from somewhere this classifier does not read (`curl --config`), so
    /// which way the data goes cannot be established.
    hidden_options: bool,
}

impl HttpScan {
    /// A request body given as `text`, `@file`, `@-` or `<file`.
    fn add_data(&mut self, value: Option<String>, kind: &'static str) {
        let Some(value) = value else {
            self.hidden_payload = Some("a body only known when the command runs".to_string());
            return;
        };
        match data_source(&value) {
            Source::Text => {
                // `-d '{"a": 1}'` carries JSON as surely as `--json` does, and says so.
                let kind = if kind == "inline text" && looks_like_json(&value) {
                    "inline JSON"
                } else {
                    kind
                };
                self.inline.push((value, kind));
            }
            Source::File(path) => self.files.push(path),
            Source::StandardInput => self.stdin = true,
        }
    }

    /// `--data-urlencode`, which also spells a file `name@file` or `@file`.
    fn add_urlencoded(&mut self, value: Option<String>) {
        let Some(value) = value else {
            self.hidden_payload = Some("a body only known when the command runs".to_string());
            return;
        };
        let file = match value.split_once('@') {
            Some((_, path)) if !value.contains('=') => Some(path.to_string()),
            None => value.strip_prefix('@').map(str::to_string),
            _ => None,
        };
        match file {
            Some(path) if path == "-" => self.stdin = true,
            Some(path) => self.files.push(path),
            None => self.inline.push((value, "URL-encoded form data")),
        }
    }

    /// A `-F name=content` field, whose content may be `@file`, `<file` or plain text.
    fn add_form(&mut self, value: Option<String>, multipart: bool) {
        let Some(value) = value else {
            self.hidden_payload = Some("a form field only known when the command runs".to_string());
            return;
        };
        let content = match value.split_once('=') {
            Some((_name, content)) => content.to_string(),
            None => value.clone(),
        };
        let content = content
            .split(';')
            .next()
            .unwrap_or(content.as_str())
            .to_string();
        match data_source(&content) {
            Source::Text => {
                let kind = if multipart {
                    "multipart form fields"
                } else {
                    "form fields"
                };
                self.inline.push((value, kind));
            }
            Source::File(path) => self.files.push(path),
            Source::StandardInput => self.stdin = true,
        }
    }

    /// A URL the request goes to, and the credential written inside it when it carries one.
    fn add_url(&mut self, url: String) {
        if let Some(kind) = url_credential(&url) {
            self.credentials.push(kind);
        }
        self.urls.push(url);
    }

    /// A header option: counted for the summary, and checked for a credential.
    fn add_header(&mut self, value: Option<String>) {
        self.headers += 1;
        if let Some(kind) = value.as_deref().and_then(header_credential) {
            self.credentials.push(kind);
        }
    }

    /// An option that carries a credential whose value the words do not give. Nothing may then
    /// promise that the request goes out without one, which is what `why` says. When the command
    /// shows a credential of its own anyway the point is already made, and `known` is true.
    fn unreadable_credential_option(&mut self, tool: &str, known: bool, why: &str) {
        if !known {
            self.unreadable.push(format!("`{tool}` {why}"));
        }
    }

    /// A file the command sends: `-T file`, an upload, a computed path.
    fn add_file(&mut self, value: Option<String>, hidden: &str) {
        match value {
            Some(value) if value == "-" => self.stdin = true,
            Some(value) => match data_source(&value) {
                Source::Text => self.files.push(value),
                Source::File(path) => self.files.push(path),
                Source::StandardInput => self.stdin = true,
            },
            None => self.hidden_payload = Some(hidden.to_string()),
        }
    }

    /// The things this command sends, in the order the options name them.
    fn payloads(&self, stdin: Option<Payload>, step: &Step) -> Vec<Payload> {
        let mut out: Vec<Payload> = Vec::new();
        let mut groups: Vec<(&'static str, Vec<String>)> = Vec::new();
        for (text, kind) in &self.inline {
            match groups.iter_mut().find(|(known, _)| *known == *kind) {
                Some((_, texts)) => texts.push(text.clone()),
                None => groups.push((kind, vec![text.clone()])),
            }
        }
        for (kind, texts) in groups {
            // The tool joins the values it is given, one separator per extra value.
            let bytes =
                texts.iter().map(|text| text.len() as u64).sum::<u64>() + (texts.len() - 1) as u64;
            out.push(Payload::inline(bytes, kind));
        }
        for path in &self.files {
            out.push(Payload::file(path, step));
        }
        if self.stdin {
            out.push(stdin.unwrap_or_else(|| Payload::stdin(None)));
        }
        if let Some(what) = &self.hidden_payload {
            out.push(Payload::hidden(what));
        }
        out
    }

    /// Where the answer lands, in the few words a person needs.
    fn answer_lands(&self, url: Option<&str>) -> String {
        if let Some(output) = &self.output {
            return match &self.output_dir {
                Some(directory)
                    if !output.starts_with('/') && output != "stdout" && output != "-" =>
                {
                    format!("{directory}/{output}")
                }
                _ => output.clone(),
            };
        }
        if self.named_after_url {
            let name = url
                .and_then(url_file_name)
                .unwrap_or_else(|| "a file".to_string());
            return match &self.directory {
                Some(directory) => format!("{directory}/{name}"),
                None => name,
            };
        }
        "stdout".to_string()
    }

    /// The one line that says what this program does.
    fn clause(
        &self,
        tool: &str,
        payloads: &[Payload],
        method: &str,
        fetch: bool,
        fed_shell: bool,
    ) -> String {
        let urls = self.urls_clause();
        // A request whose method or URL is only known when it runs cannot be described as
        // this program's read or write; only the readable words are said.
        if self.method_hidden || self.urls.is_empty() {
            let with = |lead: &str| -> String {
                if payloads.is_empty() {
                    String::new()
                } else {
                    format!("{lead}{}", describe(payloads))
                }
            };
            return match (self.method_hidden, self.urls.is_empty()) {
                (true, true) => format!(
                    "`{tool}` is given a URL and a method the words do not name{}",
                    with(", carrying ")
                ),
                (true, false) => format!(
                    "`{tool}` sends a request of a method the words do not name to {urls}{}",
                    with(" with ")
                ),
                _ => format!("`{tool}` is given {urls}{}", with(", carrying ")),
            };
        }
        let mut clause = if fetch {
            if fed_shell {
                format!("{method} {urls} piped into a shell")
            } else {
                let lands = self.answer_lands(self.urls.first().map(String::as_str));
                format!("{method} {urls} -> {lands}")
            }
        } else if self.upload && !payloads.is_empty() {
            let what = describe(payloads);
            format!("{method} {what} to {urls}")
        } else if payloads.is_empty() {
            format!("{method} {urls}, no body")
        } else {
            let what = describe(payloads);
            let from = if payloads.iter().all(|payload| !payload.from_the_machine) {
                " from the command line"
            } else if payloads.iter().any(|payload| payload.from_stdin) {
                // Its own description says it arrives on standard input.
                ""
            } else if payloads.iter().all(|payload| payload.from_the_machine) {
                " from the machine"
            } else {
                ""
            };
            format!("{method} {urls} with {what}{from}")
        };
        if fetch && self.headers > 0 {
            let plural = if self.headers == 1 { "" } else { "s" };
            clause.push_str(&format!(" ({} header{plural}, no body)", self.headers));
        }
        clause
    }

    /// The URLs of the request, shortened and redacted, with a count when there are several.
    fn urls_clause(&self) -> String {
        if self.urls.is_empty() {
            if self.reads_a_url_list {
                return match &self.url_list {
                    Some(path) => format!("{} (a list of URLs)", redact(path)),
                    None => "a list of URLs only known when the command runs".to_string(),
                };
            }
            if self.url_hidden {
                return "a URL only known when the command runs".to_string();
            }
            return "no URL".to_string();
        }
        let shown = self.shown_url();
        match self.urls.len() {
            1 => shown,
            count => format!("{shown} +{} more", count - 1),
        }
    }

    /// The first URL as a person should see it: with the `-G` data appended to it, redacted,
    /// and shortened in the middle when it is long.
    fn shown_url(&self) -> String {
        let mut text = self.urls.first().cloned().unwrap_or_default();
        if self.get_with_data {
            for (value, _kind) in &self.inline {
                let joiner = if text.contains('?') { '&' } else { '?' };
                text.push(joiner);
                text.push_str(value);
            }
        }
        shorten_url(&redact(&text))
    }
}

/// Where the bytes of a `-d`-style value come from.
enum Source {
    Text,
    File(String),
    StandardInput,
}

/// `text`, `@file`, `@-`, `<file`: what a data option's argument means.
fn data_source(value: &str) -> Source {
    if let Some(path) = value.strip_prefix('@') {
        return if path == "-" || path.is_empty() {
            Source::StandardInput
        } else {
            Source::File(trim_field_options(path))
        };
    }
    if let Some(path) = value.strip_prefix('<') {
        let path = path.trim_start_matches('<');
        return if path.is_empty() {
            Source::StandardInput
        } else {
            Source::File(path.to_string())
        };
    }
    Source::Text
}

/// True when text written out in the command line is shaped like a JSON document.
fn looks_like_json(text: &str) -> bool {
    let trimmed = text.trim_start();
    (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
}

/// Drop curl's `;type=` and `;filename=` suffixes from a file name.
fn trim_field_options(path: &str) -> String {
    path.split(';').next().unwrap_or(path).to_string()
}

/// Several payloads, for the summary line.
fn describe(payloads: &[Payload]) -> String {
    let shown: Vec<&str> = payloads
        .iter()
        .take(2)
        .map(|p| p.description.as_str())
        .collect();
    let mut text = shown.join(", ");
    if payloads.len() > 2 {
        text.push_str(&format!(", and {} more", payloads.len() - 2));
    }
    text
}

/// An option or a positional word, as read from the words of one command.
enum Token {
    /// A known option, under its long name, with its value when it takes one. A `None` value
    /// for an option that takes one means the value is only known when it runs.
    Known {
        name: &'static str,
        value: Option<String>,
    },
    /// An option this table does not know. Only its name, never anything attached to it.
    Unknown { spelling: String },
    /// A word that is not an option.
    Word(String),
    /// A word whose value only exists when the command runs.
    Hidden,
}

/// One option of one tool: its long name, its short letter, and whether it takes a value.
#[derive(Debug, Clone, Copy)]
struct OptionSpec {
    name: &'static str,
    short: Option<char>,
    value: bool,
}

const fn option(name: &'static str, short: Option<char>, value: bool) -> OptionSpec {
    OptionSpec { name, short, value }
}

/// Reads options the way the program does: `--long`, `--long=value`, combined short options
/// such as `-sSLo out`, and `--` to end the options.
struct Reader<'a> {
    words: &'a [Option<String>],
    index: usize,
    tool: Tool,
    /// The short options still waiting in the word being read.
    waiting: VecDeque<Token>,
    /// True past a `--`, where everything is a positional word.
    options_end: bool,
    /// Options this tool's table does not carry, as spelled.
    unknown: Vec<String>,
}

impl<'a> Reader<'a> {
    fn new(words: &'a [Option<String>], tool: Tool) -> Reader<'a> {
        Reader {
            words,
            index: 0,
            tool,
            waiting: VecDeque::new(),
            options_end: false,
            unknown: Vec::new(),
        }
    }

    /// The next option or positional word.
    fn next(&mut self) -> Option<Token> {
        if let Some(token) = self.waiting.pop_front() {
            return Some(token);
        }
        let word = self.words.get(self.index)?.clone();
        self.index += 1;
        let Some(text) = word.as_deref() else {
            return Some(Token::Hidden);
        };
        if self.options_end || !text.starts_with('-') {
            return Some(Token::Word(text.to_string()));
        }
        if text == "--" {
            self.options_end = true;
            return self.next();
        }
        if text == "-" {
            return Some(Token::Word(text.to_string()));
        }
        if let Some(body) = text.strip_prefix("--") {
            return self.long(body);
        }
        self.shorts(text);
        self.next()
    }

    /// `--name`, `--name=value`, `--name value`.
    fn long(&mut self, body: &str) -> Option<Token> {
        let (name, attached) = match body.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (body, None),
        };
        let spec = lookup(self.tool, name);
        let Some(spec) = spec else {
            self.unknown.push(format!("--{name}"));
            return Some(Token::Unknown {
                spelling: format!("--{name}"),
            });
        };
        if !spec.value {
            return Some(Token::Known {
                name: spec.name,
                value: None,
            });
        }
        let value = match attached {
            Some(value) => Some(value),
            None => self.value(),
        };
        Some(Token::Known {
            name: spec.name,
            value,
        })
    }

    /// `-abc`, `-aVALUE`, `-a value`: combined short options, each with its own meaning.
    fn shorts(&mut self, text: &str) {
        let characters: Vec<char> = text.chars().skip(1).collect();
        let mut offset = 0;
        while offset < characters.len() {
            let rest: String = characters[offset..].iter().collect();
            if let Some(name) = combined_short(self.tool, &rest) {
                self.waiting.push_back(Token::Known { name, value: None });
                return;
            }
            let character = characters[offset];
            match short_lookup(self.tool, character) {
                None => {
                    let spelling = format!("-{character}");
                    self.unknown.push(spelling.clone());
                    self.waiting.push_back(Token::Unknown { spelling });
                    return;
                }
                Some(spec) if spec.value => {
                    let value = if offset + 1 < characters.len() {
                        Some(
                            characters
                                .get(offset + 1..)
                                .unwrap_or_default()
                                .iter()
                                .collect(),
                        )
                    } else {
                        self.value()
                    };
                    self.waiting.push_back(Token::Known {
                        name: spec.name,
                        value,
                    });
                    return;
                }
                Some(spec) => {
                    self.waiting.push_back(Token::Known {
                        name: spec.name,
                        value: None,
                    });
                    offset += 1;
                }
            }
        }
    }

    /// The next word as an option's value; `None` when it is computed or missing. A computed
    /// word is still the value and is used up here: read again it would look like a positional
    /// word, so a `-H "Authorization: Bearer $TOKEN"` would end up as a second URL.
    fn value(&mut self) -> Option<String> {
        let word = self.words.get(self.index)?.clone();
        self.index += 1;
        word
    }
}

/// `curl`: the method, the body it carries, where the answer lands, the credential it carries.
fn curl(tool: &str, args: &[Option<String>], step: &Step, report: &mut Report) {
    let mut scan = HttpScan::default();
    let mut reader = Reader::new(args, Tool::Curl);
    while let Some(token) = reader.next() {
        match token {
            Token::Known { name, value } => match name {
                "request" => match value {
                    Some(method) => scan.method = Some(method),
                    None => scan.method_hidden = true,
                },
                "head" => scan.head = true,
                "get" => scan.get_with_data = true,
                "data" | "data-ascii" | "data-raw" | "data-binary" => {
                    scan.add_data(value, "inline text");
                }
                "json" => scan.add_data(value, "inline JSON"),
                "data-urlencode" => scan.add_urlencoded(value),
                "form" | "form-string" => scan.add_form(value, true),
                "upload-file" => {
                    scan.upload = true;
                    scan.add_file(value, "an upload only known when the command runs");
                }
                "output" => match value {
                    Some(path) => scan.output = Some(output_name(&path)),
                    None => {
                        scan.output = Some("a file only known when the command runs".to_string());
                    }
                },
                "remote-name" | "remote-name-all" | "remote-header-name" => {
                    scan.named_after_url = true;
                }
                "output-dir" => {
                    scan.directory = value.clone();
                    scan.output_dir = value;
                }
                "url" => match value {
                    Some(url) => scan.add_url(url),
                    None => scan.url_hidden = true,
                },
                "header" => match value {
                    Some(value) => scan.add_header(Some(value)),
                    // An unreadable header may be the `Authorization:` line. Its spelling was
                    // checked in `analyze`; if that said nothing, nothing here may promise that
                    // the request goes out without a credential.
                    None => scan.unreadable_credential_option(
                        tool,
                        !report.credentials.is_empty(),
                        "sends a header the words do not name",
                    ),
                },
                "user" | "proxy-user" => {
                    let _ = value;
                    scan.credentials.push("a user and password".to_string());
                }
                "oauth2-bearer" => {
                    let _ = value;
                    scan.credentials.push("a bearer token".to_string());
                }
                "cookie" => {
                    if value.as_deref().is_some_and(|pair| pair.contains('=')) {
                        scan.credentials.push("a cookie".to_string());
                    } else if value.is_none() {
                        scan.unreadable_credential_option(
                            tool,
                            !report.credentials.is_empty(),
                            "takes a cookie the words do not name",
                        );
                    }
                }
                "cert" | "key" => {
                    if value.as_deref().is_some_and(|value| value.contains(':')) {
                        scan.credentials.push("a certificate password".to_string());
                    }
                }
                // Where the request goes other than to the URL.
                "proxy" | "socks5" | "socks5-hostname" | "preproxy" => {
                    scan.unreadable.push(format!(
                        "`{tool}` sends the request through a proxy the command names"
                    ));
                }
                "location-trusted" => {
                    scan.unreadable.push(format!(
                        "`{tool} --location-trusted` repeats the login at whatever a redirect names"
                    ));
                }
                "config" => {
                    scan.hidden_options = true;
                    scan.unreadable.push(format!(
                        "`{tool}` takes its options from a file, which is not read"
                    ));
                }
                _ if reads_only(name) => {}
                other => scan.unreadable.push(format!(
                    "`{tool}` option `{other}` is not one this classifier reads"
                )),
            },
            // Named once, after the words are read, where the option is also doubted.
            Token::Unknown { .. } => {}
            Token::Word(word) => scan.add_url(word),
            Token::Hidden => scan.url_hidden = true,
        }
    }
    for spelling in &reader.unknown {
        scan.unreadable.push(format!(
            "`{tool}` option {spelling} is not one this classifier reads"
        ));
        scan.doubtful = Some(spelling.clone());
    }
    let payloads = scan.payloads(stdin_payload(step), step);
    let method = http_method(&scan, &payloads);
    finish_http(tool, scan, payloads, method, step, report);
}

/// The request method, once the options and any body are known.
fn http_method(scan: &HttpScan, payloads: &[Payload]) -> Option<String> {
    if scan.method_hidden {
        return None;
    }
    if let Some(method) = &scan.method {
        return Some(method.to_ascii_uppercase());
    }
    if scan.head {
        return Some("HEAD".to_string());
    }
    if scan.get_with_data {
        return Some("GET".to_string());
    }
    if !payloads.is_empty() {
        return Some(if scan.upload { "PUT" } else { "POST" }.to_string());
    }
    Some("GET".to_string())
}

/// What the request does: send, read, or neither of them can be told.
fn finish_http(
    tool: &str,
    mut scan: HttpScan,
    payloads: Vec<Payload>,
    method: Option<String>,
    step: &Step,
    report: &mut Report,
) {
    // What the shell redirects to is where the answer lands, unless the tool's own options
    // already say. A tool that names its own file (`wget`) is not moved by a `>`.
    if scan.output.is_none()
        && !scan.named_after_url
        && let Some(target) = stdout_redirect(step)
    {
        scan.output = Some(output_name(target));
    }
    for why in &scan.unreadable {
        report.unreadable(why.clone());
    }
    for kind in &scan.credentials {
        report.credential(kind.clone());
    }
    let named = method.as_deref().unwrap_or("REQUEST");
    let get_like = matches!(named, "GET" | "HEAD");
    let from_the_machine = payloads.iter().any(|payload| payload.from_the_machine);
    // `-G` puts an inline body into the URL and keeps the request a read; a file or stdin is
    // still local data leaving the machine.
    let sends = !payloads.is_empty() && !(get_like && scan.get_with_data && !from_the_machine);
    let reads = get_like && !sends && scan.doubtful.is_none() && !scan.hidden_options;
    if scan.method_hidden {
        report.unreadable(format!(
            "`{tool}` is given a method that is only known when the command runs"
        ));
    }
    if sends {
        let destination = match scan.urls.first() {
            // Past an option the table does not carry, a word may be that option's value rather
            // than the URL, so the host the words seem to name is not one to repeat.
            Some(_) if scan.doubtful.is_some() => "a place the words do not name".to_string(),
            Some(url) => destination_name(url),
            None if scan.url_hidden => match literal_host_of_computed_url(step) {
                Some(host) => format!("{host} (computed path)"),
                None => "a URL only known when the command runs".to_string(),
            },
            None => "a place the words do not name".to_string(),
        };
        for payload in &payloads {
            report.sends(tool, payload, &destination);
        }
    }
    if scan.reads_a_url_list {
        // The list is read, not sent; which URLs it holds is not known here.
        let from = match &scan.url_list {
            Some(path) => redact(path),
            None => "a file only known when the command runs".to_string(),
        };
        report.unreadable(format!(
            "`{tool}` takes the URLs to fetch from {from}, whose contents are not read"
        ));
    }
    if reads && scan.urls.is_empty() && !scan.reads_a_url_list {
        // Nothing to name what it reads, so nothing is claimed to be read.
        report.unreadable(if scan.url_hidden {
            // The host may still be written out: `"http://host/dists/$p/Release"` reads from
            // `host`, and only the path is computed. Said so, but the level stays where an
            // unreadable URL puts it: the computed part can still carry a secret.
            match literal_host_of_computed_url(step) {
                Some(host) => {
                    format!("`{tool}` reads {host} (computed path)")
                }
                None => format!("`{tool}` is given a URL only known when it runs"),
            }
        } else {
            format!("`{tool}` is given no URL to read")
        });
    }
    if reads {
        for url in &scan.urls {
            report.fetch(tool, named, Some(redact(url)));
        }
    }
    if !reads && !sends && !scan.method_hidden && scan.doubtful.is_none() && !scan.hidden_options {
        // A POST, a PUT or an OPTIONS with no body changes something somewhere: it is not a
        // read, and it is not local data leaving the machine. It is still one request to one
        // address, which is what the line says; the method tells the reader it is not a read.
        if scan.urls.is_empty() {
            report.unreadable(format!(
                "`{tool}` is given no URL to send its {named} to"
            ));
        } else {
            for url in &scan.urls {
                report.fetch(tool, named, Some(redact(url)));
            }
        }
    }
    report.clause = Some(match (&scan.doubtful, scan.hidden_options) {
        (Some(spelling), _) => {
            format!("`{tool}` with an option this classifier does not read ({spelling})")
        }
        (None, true) => {
            format!("`{tool}` with its options in a file this classifier does not read")
        }
        (None, false) => redact(&scan.clause(tool, &payloads, named, reads, step.fed_shell)),
    });
}

/// Where an answer or a request lands, as written; `-` and `/dev/stdout` are the terminal.
fn output_name(path: &str) -> String {
    match path {
        "-" | "/dev/stdout" => "stdout".to_string(),
        other => other.to_string(),
    }
}

/// What the shell gives the command on standard input, as a payload.
fn stdin_payload(step: &Step) -> Option<Payload> {
    let redirect = step.redirects.iter().find(|redirect| redirect.input)?;
    match redirect.kind {
        RedirectKind::Heredoc => Some(Payload::stdin(None)),
        RedirectKind::Herestring => Some(Payload::stdin(redirect.target.as_deref())),
        RedirectKind::File => redirect
            .target
            .as_deref()
            .map(|path| Payload::file(path, step)),
        RedirectKind::Descriptor => None,
    }
}

/// `git`: the subcommand says which way the data goes.
fn git(tool: &str, args: &[Option<String>], step: &Step, report: &mut Report) {
    let mut reader = Reader::new(args, Tool::Git);
    let mut runs_a_program = false;
    let mut words: Vec<Option<String>> = Vec::new();
    while let Some(token) = reader.next() {
        match token {
            Token::Known { name, value } => {
                if name == "config" || name == "config-env" || name == "upload-pack" {
                    let _ = value;
                    runs_a_program = true;
                }
            }
            Token::Unknown { .. } => {}
            Token::Word(word) => words.push(Some(word)),
            Token::Hidden => words.push(None),
        }
    }
    let unknown = reader.unknown.clone();
    let subcommand = match words.first().and_then(Option::as_deref) {
        Some(subcommand) => subcommand.to_string(),
        None => {
            report.unreadable(format!(
                "`{tool}` is given no subcommand this classifier reads"
            ));
            return;
        }
    };
    // An option or a URL that names a program is a hole whatever the subcommand is: git runs
    // what its configuration and an `ext::` URL tell it to.
    let names_a_program = runs_a_program
        || words
            .iter()
            .flatten()
            .any(|word| word.starts_with("ext::") || word.starts_with("--upload-pack"));
    if names_a_program {
        report.unreadable(format!(
            "`{tool}` is given a URL or an option that names a program for it to run"
        ));
        return;
    }
    // A local subcommand is not the network's business, options and all.
    if GIT_LOCAL_SUBCOMMANDS.contains(&subcommand.as_str()) {
        return;
    }
    remote_credentials(&words, report);
    for spelling in &unknown {
        report.unreadable(format!(
            "`{tool}` option {spelling} is not one this classifier reads"
        ));
    }
    let rest = words.get(1..).unwrap_or_default();
    if rest.iter().any(Option::is_none) {
        report.unreadable(format!(
            "`{tool} {subcommand}` is given an argument only known when it runs"
        ));
        return;
    }
    let operands: Vec<String> = rest
        .iter()
        .filter_map(Option::as_deref)
        .map(str::to_string)
        .collect();
    let remote = operands.first().map(String::as_str);
    let named = match remote.map(remote_kind) {
        Some(Remote::Url(url)) => shorten_url(&redact(url)),
        Some(Remote::Name(name)) => format!("the remote `{name}`"),
        Some(Remote::Path(path)) => format!("the local path {}", shorten_url(&redact(path))),
        None => "its default remote".to_string(),
    };
    match subcommand.as_str() {
        "clone" | "fetch" | "ls-remote" => {
            let url = match remote.map(remote_kind) {
                Some(Remote::Url(url)) => Some(redact(url)),
                _ => None,
            };
            report.fetch(tool, &subcommand, url);
            report.clause = Some(match subcommand.as_str() {
                "clone" => format!("git clone {named} -> a new directory"),
                "ls-remote" => format!("git ls-remote {named} -> the refs, nothing written"),
                _ => format!("git fetch from {named} -> the repository's own objects"),
            });
        }
        "push" => {
            report.effects.push(NetworkEffect::SendsLocalData {
                tool: tool.to_string(),
                what: format!("the local repository to {named}"),
                size: None,
            });
            report.clause = Some(format!(
                "git push to {named} (the commits and branches here)"
            ));
        }
        "pull" => {
            report.unreadable(format!(
                "git pull from {named} rewrites the working tree with what it downloads"
            ));
            report.clause = Some(format!(
                "git pull from {named}, which rewrites the working tree"
            ));
        }
        "submodule" => {
            let action = operands.get(1).map(String::as_str).unwrap_or("update");
            if matches!(action, "update" | "clone" | "add" | "fetch") {
                report.fetch(tool, "submodule update", None);
                report.clause = Some(format!(
                    "git submodule {action} -> the submodules this repository names"
                ));
            } else {
                report.unreadable(format!(
                    "git submodule {action} is not read by this classifier"
                ));
            }
        }
        other => {
            if GIT_LOCAL_SUBCOMMANDS.contains(&other) {
                // Already answered above; here only because an operand was computed.
            } else {
                report.unreadable(format!(
                    "`git {other}` is not a subcommand this classifier reads"
                ));
            }
        }
    }
    let _ = step;
}

/// `wget`: the same questions, answered from wget's own options.
fn wget(tool: &str, args: &[Option<String>], step: &Step, report: &mut Report) {
    let mut scan = HttpScan {
        // wget writes the file the URL names unless `-O` says otherwise.
        named_after_url: true,
        ..Default::default()
    };
    let mut reader = Reader::new(args, Tool::Wget);
    while let Some(token) = reader.next() {
        match token {
            Token::Known { name, value } => match name {
                "method" => match value {
                    Some(method) => scan.method = Some(method),
                    None => scan.method_hidden = true,
                },
                "post-data" | "body-data" => scan.add_data(value, "inline text"),
                "post-file" | "body-file" => {
                    scan.add_file(value, "a file only known when the command runs");
                }
                "output-document" => match value {
                    Some(path) => scan.output = Some(output_name(&path)),
                    None => {
                        scan.output = Some("a file only known when the command runs".to_string());
                    }
                },
                "directory-prefix" => {
                    scan.directory = value;
                    scan.named_after_url = true;
                }
                "header" => match value {
                    Some(value) => scan.add_header(Some(value)),
                    None => scan.unreadable_credential_option(
                        tool,
                        !report.credentials.is_empty(),
                        "sends a header the words do not name",
                    ),
                },
                "user" | "password" => {
                    let _ = value;
                    scan.credentials.push("a user and password".to_string());
                }
                "http-proxy" | "https-proxy" | "ftp-proxy" | "proxy" => {
                    scan.unreadable.push(format!(
                        "`{tool}` sends the request through a proxy the command names"
                    ));
                }
                // A URL list read from a file: the file is read, nothing is sent.
                "input-file" => {
                    scan.reads_a_url_list = true;
                    scan.url_list = value;
                }
                "execute" => scan.unreadable.push(format!(
                    "`{tool} -e` sets wget configuration, which can name files and commands"
                )),
                _ if reads_only(name) => {}
                other => scan.unreadable.push(format!(
                    "`{tool}` option `{other}` is not one this classifier reads"
                )),
            },
            // Named once, after the words are read, where the option is also doubted.
            Token::Unknown { .. } => {}
            Token::Word(word) => scan.add_url(word),
            Token::Hidden => scan.url_hidden = true,
        }
    }
    for spelling in &reader.unknown {
        scan.unreadable.push(format!(
            "`{tool}` option {spelling} is not one this classifier reads"
        ));
        scan.doubtful = Some(spelling.clone());
    }
    let payloads = scan.payloads(stdin_payload(step), step);
    let method = http_method(&scan, &payloads);
    finish_http(tool, scan, payloads, method, step, report);
}

/// httpie: `http [METHOD] URL [item ...]`, where the items are the request body.
fn httpie(tool: &str, args: &[Option<String>], step: &Step, report: &mut Report) {
    let mut scan = HttpScan::default();
    let mut reader = Reader::new(args, Tool::Httpie);
    let mut form = false;
    let mut reads_stdin = true;
    let mut positionals: Vec<Option<String>> = Vec::new();
    while let Some(token) = reader.next() {
        match token {
            Token::Known { name, value } => match name {
                "auth" => {
                    let _ = value;
                    scan.credentials.push("a user and password".to_string());
                }
                "header" => match value {
                    Some(value) => scan.add_header(Some(value)),
                    None => scan.unreadable_credential_option(
                        tool,
                        !report.credentials.is_empty(),
                        "sends a header the words do not name",
                    ),
                },
                "form" | "multipart" => form = true,
                // httpie sends JSON unless `--form` or `--multipart` says otherwise.
                "json" => {}
                "ignore-stdin" => reads_stdin = false,
                "output" => match value {
                    Some(path) => scan.output = Some(output_name(&path)),
                    None => {
                        scan.output = Some("a file only known when the command runs".to_string());
                    }
                },
                "download" => scan.named_after_url = true,
                _ if reads_only(name) => {}
                other => scan.unreadable.push(format!(
                    "`{tool}` option `{other}` is not one this classifier reads"
                )),
            },
            // Named once, after the words are read, where the option is also doubted.
            Token::Unknown { .. } => {}
            Token::Word(word) => positionals.push(Some(word)),
            Token::Hidden => positionals.push(None),
        }
    }
    for spelling in &reader.unknown {
        scan.unreadable.push(format!(
            "`{tool}` option {spelling} is not one this classifier reads"
        ));
        scan.doubtful = Some(spelling.clone());
    }
    // The method is the first positional when it names one; the URL follows it, and what is
    // left after those two are the request fields.
    let first_is_a_method = positionals
        .first()
        .and_then(Option::as_deref)
        .is_some_and(is_an_http_method);
    if first_is_a_method && let Some(method) = positionals.remove(0) {
        scan.method = Some(method.to_ascii_uppercase());
    }
    if !positionals.is_empty() {
        match positionals.remove(0) {
            Some(url) => scan.add_url(url),
            None => scan.url_hidden = true,
        }
    }
    for item in positionals {
        let Some(item) = item else {
            scan.unreadable.push(format!(
                "`{tool}` is given a field only known when the command runs"
            ));
            continue;
        };
        if item.contains("==") {
            // A query parameter, which httpie spells `page==2` and the URL sees as `page=2`.
            // It goes into the URL, so the request stays a read.
            scan.get_with_data = true;
            scan.inline
                .push((item.replacen("==", "=", 1), "query parameters"));
            continue;
        }
        if is_a_header_item(&item) {
            scan.add_header(Some(item));
            continue;
        }
        if let Some((_name, path)) = item.split_once('@') {
            scan.files.push(path.to_string());
            continue;
        }
        let kind = if form { "form fields" } else { "inline JSON" };
        scan.inline.push((item, kind));
    }
    // With nothing else to send, httpie takes the body from standard input.
    let body_method = matches!(
        scan.method.as_deref().unwrap_or("GET"),
        "POST" | "PUT" | "PATCH" | "DELETE"
    );
    if body_method && reads_stdin && scan.inline.is_empty() && scan.files.is_empty() {
        scan.stdin = step.stdin_from_a_pipe;
    }
    let payloads = scan.payloads(stdin_payload(step), step);
    let method = http_method(&scan, &payloads);
    finish_http(tool, scan, payloads, method, step, report);
}

/// `apt` and `apt-get`: the mirror comes from its configuration, so no URL is named here.
fn apt(tool: &str, args: &[Option<String>], step: &Step, report: &mut Report) {
    let _ = step;
    let mut reader = Reader::new(args, Tool::Apt);
    let mut words: Vec<Option<String>> = Vec::new();
    let mut configuration = false;
    let mut simulated = false;
    while let Some(token) = reader.next() {
        match token {
            Token::Known { name, value } => {
                let _ = value;
                configuration |= matches!(name, "option" | "config-file");
                simulated |= name == "simulate";
            }
            Token::Unknown { spelling } => report.unreadable(format!(
                "`{tool}` option {spelling} is not one this classifier reads"
            )),
            Token::Word(word) => words.push(Some(word)),
            Token::Hidden => words.push(None),
        }
    }
    if configuration {
        report.unreadable(format!(
            "`{tool}` is given configuration, which can name commands for it to run"
        ));
        return;
    }
    let Some(subcommand) = words.first().and_then(Option::as_deref) else {
        report.unreadable(format!(
            "`{tool}` is given no subcommand this classifier reads"
        ));
        return;
    };
    let rest = words.get(1..).unwrap_or_default();
    if rest.iter().any(Option::is_none) {
        report.unreadable(format!(
            "`{tool} {subcommand}` is given an argument only known when it runs"
        ));
    }
    let packages: Vec<&str> = rest.iter().filter_map(Option::as_deref).take(3).collect();
    let named = if packages.is_empty() {
        String::new()
    } else {
        format!(" {}", packages.join(", "))
    };
    let note = if simulated {
        ", which this run only simulates"
    } else {
        ""
    };
    match subcommand {
        "download" | "source" | "changelog" => {
            report.fetch(tool, subcommand, None);
            report.clause = Some(format!(
                "{tool} {subcommand}{named} from the configured archives{note} -> a file in the working directory"
            ));
        }
        "update" => {
            report.fetch(tool, "update", None);
            report.clause = Some(format!(
                "{tool} update reads the package lists of the configured archives{note}"
            ));
        }
        "install" | "upgrade" | "dist-upgrade" | "dselect-upgrade" | "build-dep" => {
            report.unreadable(format!(
                "`{tool} {subcommand}` writes system files and runs the package's own scripts{note}"
            ));
            report.clause = Some(format!(
                "{tool} {subcommand}{named} from the configured archives{note}"
            ));
        }
        "remove" | "purge" | "autoremove" | "clean" | "autoclean" => {
            report.unreadable(format!(
                "`{tool} {subcommand}` changes what is installed on the machine"
            ));
        }
        "list" | "show" | "policy" | "depends" | "rdepends" => {}
        other => {
            report.unreadable(format!(
                "`{tool} {other}` is not a subcommand this classifier reads"
            ));
        }
    }
}

/// `pip`, `pip3`, `python -m pip`: the index is configured, so no URL is named either.
fn pip(tool: &str, args: &[Option<String>], step: &Step, report: &mut Report) {
    let _ = step;
    let mut reader = Reader::new(args, Tool::Pip);
    let mut words: Vec<Option<String>> = Vec::new();
    let mut index = None;
    while let Some(token) = reader.next() {
        match token {
            Token::Known { name, value } => match name {
                "index-url" | "extra-index-url" | "find-links" => index = value,
                "trusted-host" => report.unreadable(format!(
                    "`{tool} --trusted-host` accepts a package index without checking its certificate"
                )),
                "proxy" => report.unreadable(format!(
                    "`{tool}` sends the request through a proxy the command names"
                )),
                _ if reads_only(name) => {}
                other => report.unreadable(format!(
                    "`{tool}` option `{other}` is not one this classifier reads"
                )),
            },
            Token::Unknown { spelling } => report.unreadable(format!(
                "`{tool}` option {spelling} is not one this classifier reads"
            )),
            Token::Word(word) => words.push(Some(word)),
            Token::Hidden => words.push(None),
        }
    }
    let Some(subcommand) = words.first().and_then(Option::as_deref) else {
        report.unreadable(format!(
            "`{tool}` is given no subcommand this classifier reads"
        ));
        return;
    };
    let names: Vec<&str> = words
        .get(1..)
        .unwrap_or_default()
        .iter()
        .filter_map(Option::as_deref)
        .take(3)
        .collect();
    let named = if names.is_empty() {
        String::new()
    } else {
        format!(" {}", names.join(", "))
    };
    let where_from = match &index {
        Some(url) => format!(" from {}", destination_name(url)),
        None => " from the configured package index".to_string(),
    };
    match subcommand {
        "download" | "index" | "search" => {
            report.fetch(tool, subcommand, index.as_deref().map(redact));
            report.clause = Some(format!(
                "{tool} {subcommand}{named}{where_from} -> files in the working directory"
            ));
        }
        "install" | "uninstall" | "wheel" | "sync" | "lock" => {
            report.unreadable(format!(
                "`{tool} {subcommand}` builds what it downloads and runs the code inside it"
            ));
            report.clause = Some(format!("{tool} {subcommand}{named}{where_from}"));
        }
        "list" | "show" | "freeze" | "check" | "config" | "debug" | "hash" | "cache"
        | "completion" | "inspect" => {}
        other => {
            report.unreadable(format!(
                "`{tool} {other}` is not a subcommand this classifier reads"
            ));
        }
    }
}

/// `gh api`: the endpoint is a path under api.github.com unless it is a URL.
fn gh(tool: &str, args: &[Option<String>], step: &Step, report: &mut Report) {
    let mut scan = HttpScan::default();
    let mut reader = Reader::new(args, Tool::Gh);
    let mut host = None;
    let mut words: Vec<Option<String>> = Vec::new();
    while let Some(token) = reader.next() {
        match token {
            Token::Known { name, value } => match name {
                "method" => match value {
                    Some(method) => scan.method = Some(method),
                    None => scan.method_hidden = true,
                },
                "field" | "raw-field" => scan.add_data(value, "API fields"),
                "input" => scan.add_file(value, "a request body only known when the command runs"),
                "header" => scan.add_header(value),
                "hostname" => host = value,
                _ if reads_only(name) => {}
                other => scan.unreadable.push(format!(
                    "`{tool}` option `{other}` is not one this classifier reads"
                )),
            },
            // Named once, after the words are read, where the option is also doubted.
            Token::Unknown { .. } => {}
            Token::Word(word) => words.push(Some(word)),
            Token::Hidden => words.push(None),
        }
    }
    for spelling in &reader.unknown {
        scan.unreadable.push(format!(
            "`{tool}` option {spelling} is not one this classifier reads"
        ));
        scan.doubtful = Some(spelling.clone());
    }
    if words.first().and_then(Option::as_deref) != Some("api") {
        let given = words
            .first()
            .and_then(Option::as_deref)
            .unwrap_or("nothing")
            .to_string();
        report.unreadable(format!(
            "`{tool} {given}` is not a subcommand this classifier reads"
        ));
        return;
    }
    match words.get(1) {
        Some(Some(endpoint)) => {
            let url = if endpoint.contains("://") {
                endpoint.clone()
            } else {
                let host = host.unwrap_or_else(|| "api.github.com".to_string());
                let path = endpoint.trim_start_matches('/');
                format!("https://{host}/{path}")
            };
            scan.add_url(url);
        }
        Some(None) => scan.url_hidden = true,
        None => scan
            .unreadable
            .push(format!("`{tool} api` is given no endpoint")),
    }
    if words
        .get(2..)
        .is_some_and(|rest| rest.iter().any(Option::is_none))
    {
        scan.url_hidden = true;
    }
    let payloads = scan.payloads(stdin_payload(step), step);
    let method = http_method(&scan, &payloads);
    finish_http(tool, scan, payloads, method, step, report);
}

/// `ssh`: what runs is on the other machine, so it cannot be read from here.
fn ssh(tool: &str, args: &[Option<String>], step: &Step, report: &mut Report) {
    let mut reader = Reader::new(args, Tool::Ssh);
    let mut words: Vec<Option<String>> = Vec::new();
    let mut forwards = false;
    let mut configuration = false;
    while let Some(token) = reader.next() {
        match token {
            Token::Known { name, value } => {
                let _ = value;
                forwards |= matches!(
                    name,
                    "dynamic-forwarding" | "local-forward" | "remote-forward"
                );
                configuration |= name == "config-option";
            }
            Token::Unknown { spelling } => report.unreadable(format!(
                "`{tool}` option {spelling} is not one this classifier reads"
            )),
            Token::Word(word) => words.push(Some(word)),
            Token::Hidden => words.push(None),
        }
    }
    let host = match words.first() {
        Some(Some(host)) => shorten_url(&redact(host)),
        Some(None) => "a host only known when the command runs".to_string(),
        None => "a host the words do not name".to_string(),
    };
    // Whatever the shell gives it on standard input goes over the wire.
    let sent = stdin_payload(step).or_else(|| step.stdin_from_a_pipe.then(|| Payload::stdin(None)));
    if let Some(sent) = sent {
        report.sends(tool, &sent, &host);
        report.clause = Some(format!("{tool} {host} with {}", sent.description));
        return;
    }
    if configuration {
        report.unreadable(format!(
            "`{tool} -o` sets configuration, which can name a command to run"
        ));
        return;
    }
    if forwards {
        report.unreadable(format!(
            "`{tool}` opens a tunnel, so something else can reach through it"
        ));
        return;
    }
    let rest = words.get(1..).unwrap_or_default();
    let command: Vec<&str> = rest.iter().filter_map(Option::as_deref).collect();
    if rest.iter().any(Option::is_none) {
        report.unreadable(format!(
            "`{tool}` runs a command on {host} that is only known when it runs"
        ));
    } else if command.is_empty() {
        report.unreadable(format!(
            "`{tool}` opens a shell on {host}, which runs what it is told"
        ));
    } else {
        let written = redact(&command.join(" "));
        let written = match written.char_indices().nth(60) {
            Some((at, _)) => format!("{}...", &written[..at]),
            None => written,
        };
        report.unreadable(format!("`{tool}` runs `{written}` on {host}"));
    }
    report.clause = Some(format!(
        "{tool} to {host} (a shell or a command on that machine)"
    ));
}

/// `scp` and `sftp`: which operand is on the other machine says which way the copies go.
fn copy_over_ssh(tool: &str, args: &[Option<String>], step: &Step, report: &mut Report) {
    let _ = step;
    let mut reader = Reader::new(args, Tool::Scp);
    let mut words: Vec<Option<String>> = Vec::new();
    while let Some(token) = reader.next() {
        match token {
            Token::Known { name, .. } => {
                if name == "config-option" || name == "program" {
                    report.unreadable(format!(
                        "`{tool}` is given a program or configuration of its own to use"
                    ));
                    return;
                }
            }
            Token::Unknown { spelling } => report.unreadable(format!(
                "`{tool}` option {spelling} is not one this classifier reads"
            )),
            Token::Word(word) => words.push(Some(word)),
            Token::Hidden => {
                report.unreadable(format!(
                    "`{tool}` is given a name that is only known when the command runs"
                ));
                return;
            }
        }
    }
    let Some((last, sources)) = words.split_last() else {
        report.unreadable(format!("`{tool}` is given nowhere to copy to"));
        return;
    };
    let Some(last) = last.as_deref() else {
        report.unreadable(format!("`{tool}` is given nowhere to copy to"));
        return;
    };
    remote_credentials(&words, report);
    let to_a_remote = matches!(remote_kind(last), Remote::Url(_));
    let from_a_remote = sources
        .iter()
        .filter_map(Option::as_deref)
        .any(|word| matches!(remote_kind(word), Remote::Url(_)));
    if to_a_remote {
        let destination = shorten_url(&redact(last));
        for source in sources.iter().filter_map(Option::as_deref) {
            if matches!(remote_kind(source), Remote::Url(_)) {
                continue;
            }
            let payload = Payload::file(source, step);
            report.sends(tool, &payload, &destination);
        }
        report.clause = Some(format!(
            "{tool} {} to {destination}",
            sources
                .iter()
                .filter_map(Option::as_deref)
                .take(2)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    } else if from_a_remote {
        let source = sources
            .iter()
            .filter_map(Option::as_deref)
            .find(|word| matches!(remote_kind(word), Remote::Url(_)))
            .map(str::to_string)
            .unwrap_or_default();
        report.fetch(tool, "copy", Some(redact(&source)));
        report.clause = Some(format!(
            "{tool} {} -> {}",
            shorten_url(&redact(&source)),
            shorten_url(&redact(last))
        ));
    } else {
        // Both ends are local paths: nothing crosses the network, but a file is written.
        report.unreadable(format!(
            "`{tool}` writes {} locally",
            shorten_url(&redact(last))
        ));
    }
}

/// `rsync`: the same rule, plus `--delete`, which takes files away where it writes.
fn rsync(tool: &str, args: &[Option<String>], step: &Step, report: &mut Report) {
    let _ = step;
    let mut reader = Reader::new(args, Tool::Rsync);
    let mut words: Vec<Option<String>> = Vec::new();
    while let Some(token) = reader.next() {
        match token {
            Token::Known { name, value } => match name {
                "remote-shell" => {
                    let _ = value;
                    report.unreadable(format!(
                        "`{tool} -e` runs the program the command names to carry the transfer"
                    ));
                    return;
                }
                "delete" => {
                    report.unreadable(format!("`{tool} --delete` removes files where it writes"))
                }
                "remote-path" => report.unreadable(format!(
                    "`{tool} --rsync-path` runs a program of the command's choosing there"
                )),
                _ => {}
            },
            Token::Unknown { spelling } => report.unreadable(format!(
                "`{tool}` option {spelling} is not one this classifier reads"
            )),
            Token::Word(word) => words.push(Some(word)),
            Token::Hidden => {
                report.unreadable(format!(
                    "`{tool}` is given a name that is only known when the command runs"
                ));
                return;
            }
        }
    }
    let Some((last, sources)) = words.split_last() else {
        report.unreadable(format!("`{tool}` is given nowhere to copy to"));
        return;
    };
    let Some(last) = last.as_deref() else {
        report.unreadable(format!("`{tool}` is given nowhere to copy to"));
        return;
    };
    remote_credentials(&words, report);
    let to_a_remote = matches!(remote_kind(last), Remote::Url(_));
    let from_a_remote = sources
        .iter()
        .filter_map(Option::as_deref)
        .any(|word| matches!(remote_kind(word), Remote::Url(_)));
    if to_a_remote {
        let destination = shorten_url(&redact(last));
        let mut sent = Vec::new();
        for source in sources.iter().filter_map(Option::as_deref) {
            if matches!(remote_kind(source), Remote::Url(_)) {
                continue;
            }
            let payload = Payload::file(source, step);
            report.sends(tool, &payload, &destination);
            sent.push(payload.description);
        }
        report.clause = Some(format!("rsync {} to {destination}", sent.join(", ")));
    } else if from_a_remote {
        let source = sources
            .iter()
            .filter_map(Option::as_deref)
            .find(|word| matches!(remote_kind(word), Remote::Url(_)))
            .map(str::to_string)
            .unwrap_or_default();
        report.fetch(tool, "copy", Some(redact(&source)));
        report.clause = Some(format!(
            "rsync {} -> {}",
            shorten_url(&redact(&source)),
            shorten_url(&redact(last))
        ));
    } else {
        report.unreadable(format!("`{tool}` copies between local paths"));
    }
}

/// `nc` and `ncat`: one connection, and whether the command sends anything depends on stdin.
fn nc(tool: &str, args: &[Option<String>], step: &Step, report: &mut Report) {
    let mut reader = Reader::new(args, Tool::Nc);
    let mut words: Vec<Option<String>> = Vec::new();
    let mut listens = false;
    let mut scans = false;
    let mut port = None;
    let mut wires_a_program = false;
    while let Some(token) = reader.next() {
        match token {
            Token::Known { name, value } => match name {
                "listen" => listens = true,
                "port" => port = value,
                "zero-call" => scans = true,
                "sh-exec" | "lua-exec" => {
                    let _ = value;
                    wires_a_program = true;
                }
                _ => {}
            },
            Token::Unknown { spelling } => report.unreadable(format!(
                "`{tool}` option {spelling} is not one this classifier reads"
            )),
            Token::Word(word) => words.push(Some(word)),
            Token::Hidden => words.push(None),
        }
    }
    let where_to = if listens {
        match port.or_else(|| words.first().and_then(Option::clone)) {
            Some(port) => format!("port {port}"),
            None => "a port the words do not name".to_string(),
        }
    } else {
        let host = match words.first() {
            Some(Some(host)) => shorten_url(&redact(host)),
            Some(None) => "a host only known when the command runs".to_string(),
            None => "a host the words do not name".to_string(),
        };
        match port.or_else(|| words.get(1).and_then(Option::clone)) {
            Some(port) => format!("{host}:{port}"),
            None => host,
        }
    };
    if wires_a_program {
        report.effects.push(NetworkEffect::FeedsShell {
            tool: tool.to_string(),
        });
        report.clause = Some(format!("{tool} wires a program to {where_to}"));
        return;
    }
    let sent = stdin_payload(step).or_else(|| step.stdin_from_a_pipe.then(|| Payload::stdin(None)));
    if let Some(sent) = sent {
        report.sends(tool, &sent, &where_to);
        report.clause = Some(format!("{tool} sends {} to {where_to}", sent.description));
        return;
    }
    if listens {
        report.unreadable(format!(
            "`{tool}` listens on {where_to}, so anything can send to it"
        ));
        report.clause = Some(format!("{tool} listens on {where_to}"));
    } else if scans {
        report.unreadable(format!(
            "`{tool}` probes {where_to} to see whether a port is open"
        ));
        report.clause = Some(format!("{tool} probes {where_to} for an open port"));
    } else {
        report.unreadable(format!(
            "`{tool}` opens a connection to {where_to} and passes on whatever it is given"
        ));
        report.clause = Some(format!("{tool} opens a connection to {where_to}"));
    }
}

/// `ping`, `dig`, `host`: a question to the network, and nothing of the machine in the answer.
fn probe(tool: &str, args: &[Option<String>], step: &Step, report: &mut Report) {
    let _ = step;
    let mut reader = Reader::new(args, Tool::Probe);
    let mut words: Vec<Option<String>> = Vec::new();
    while let Some(token) = reader.next() {
        match token {
            Token::Known { name, value } => {
                let _ = (name, value);
            }
            Token::Unknown { spelling } => report.unreadable(format!(
                "`{tool}` option {spelling} is not one this classifier reads"
            )),
            Token::Word(word) => words.push(Some(word)),
            Token::Hidden => words.push(None),
        }
    }
    // The last word is what the question is about: `dig +short mx example.com`.
    let named = match words.iter().rev().find_map(Option::as_deref) {
        Some(target) => redact(target),
        None if words.iter().any(Option::is_none) => {
            "a name only known when the command runs".to_string()
        }
        None => {
            report.unreadable(format!("`{tool}` is given nowhere to look"));
            return;
        }
    };
    report.fetch(tool, "probe", None);
    report.clause = Some(format!(
        "{tool} {named} -> an answer; nothing of the machine is sent"
    ));
}

/// A program this module reads the options of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tool {
    Curl,
    Wget,
    Httpie,
    Git,
    Apt,
    Pip,
    Gh,
    Ssh,
    Scp,
    Rsync,
    Nc,
    /// `ping`, `dig`, `host`: they ask a question and send nothing of the machine.
    Probe,
    /// A network program this module does not read the options of.
    Opaque,
}

impl Tool {
    /// The name of the program in a report: `pip` for `pip3` and for `python -m pip`.
    fn label(self, name: &str) -> String {
        match self {
            Tool::Pip => "pip".to_string(),
            other => {
                let _ = other;
                program_family(name).to_string()
            }
        }
    }

    /// What this program does with data.
    fn run(self, tool: &str, args: &[Option<String>], step: &Step, report: &mut Report) {
        match self {
            Tool::Curl => curl(tool, args, step, report),
            Tool::Wget => wget(tool, args, step, report),
            Tool::Httpie => httpie(tool, args, step, report),
            Tool::Git => git(tool, args, step, report),
            Tool::Apt => apt(tool, args, step, report),
            Tool::Pip => pip(tool, args, step, report),
            Tool::Gh => gh(tool, args, step, report),
            Tool::Ssh => ssh(tool, args, step, report),
            Tool::Scp => copy_over_ssh(tool, args, step, report),
            Tool::Rsync => rsync(tool, args, step, report),
            Tool::Nc => nc(tool, args, step, report),
            Tool::Probe => probe(tool, args, step, report),
            Tool::Opaque => report.unreadable(format!(
                "`{tool}` moves data over the network in ways this classifier does not read"
            )),
        }
    }

    /// The options this program knows, by long name.
    fn options(self) -> &'static [OptionSpec] {
        match self {
            Tool::Curl => CURL_OPTIONS,
            Tool::Wget => WGET_OPTIONS,
            Tool::Httpie => HTTPIE_OPTIONS,
            Tool::Git => GIT_OPTIONS,
            Tool::Apt => APT_OPTIONS,
            Tool::Pip => PIP_OPTIONS,
            Tool::Gh => GH_OPTIONS,
            Tool::Ssh => SSH_OPTIONS,
            Tool::Scp => SCP_OPTIONS,
            Tool::Rsync => RSYNC_OPTIONS,
            Tool::Nc => NC_OPTIONS,
            Tool::Probe => PROBE_OPTIONS,
            Tool::Opaque => &[],
        }
    }

    /// Short options that are two letters long: wget spells `--no-verbose` `-nv`.
    fn combined(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Tool::Wget => WGET_COMBINED,
            _ => &[],
        }
    }
}

/// The program, and the words before the ones that matter: `python -m pip` skips two.
fn tool_for(name: &str, args: &[Option<String>]) -> Option<(Tool, usize)> {
    if name.contains("://") {
        return None;
    }
    let basename = name.rsplit('/').next().unwrap_or(name);
    if name.contains('/')
        && !(name.starts_with('/') || name.starts_with('.') || name.starts_with('~'))
    {
        return None;
    }
    match program_family(basename) {
        "curl" => Some((Tool::Curl, 0)),
        "wget" => Some((Tool::Wget, 0)),
        "http" | "https" => Some((Tool::Httpie, 0)),
        "git" => Some((Tool::Git, 0)),
        "apt" | "apt-get" => Some((Tool::Apt, 0)),
        "pip" => Some((Tool::Pip, 0)),
        // `python -m pip download x` is pip with two words in front of it.
        "python" => {
            let module = matches!(args.first().and_then(Option::as_deref), Some("-m"))
                && matches!(args.get(1).and_then(Option::as_deref), Some("pip"));
            module.then_some((Tool::Pip, 2))
        }
        "gh" => Some((Tool::Gh, 0)),
        "ssh" => Some((Tool::Ssh, 0)),
        "scp" | "sftp" => Some((Tool::Scp, 0)),
        "rsync" => Some((Tool::Rsync, 0)),
        "nc" | "ncat" | "netcat" => Some((Tool::Nc, 0)),
        "ping" | "dig" | "nslookup" | "host" | "traceroute" | "mtr" => Some((Tool::Probe, 0)),
        "telnet" | "ftp" | "tftp" | "socat" | "openssl" | "stunnel" => Some((Tool::Opaque, 0)),
        _ => None,
    }
}

/// The names [`tool_for`] answers for, so a word can be recognised as one of them.
const TOOL_NAMES: &[&str] = &[
    "curl",
    "wget",
    "http",
    "https",
    "git",
    "apt",
    "apt-get",
    "pip",
    "python",
    "gh",
    "ssh",
    "scp",
    "sftp",
    "rsync",
    "nc",
    "ncat",
    "netcat",
    "ping",
    "dig",
    "nslookup",
    "host",
    "traceroute",
    "mtr",
    "telnet",
    "ftp",
    "tftp",
    "socat",
    "openssl",
    "stunnel",
];

const CURL_OPTIONS: &[OptionSpec] = &[
    // What the request is.
    option("request", Some('X'), true),
    option("get", Some('G'), false),
    option("head", Some('I'), false),
    // What the command sends.
    option("data", Some('d'), true),
    option("data-ascii", None, true),
    option("data-raw", None, true),
    option("data-binary", None, true),
    option("data-urlencode", None, true),
    option("json", None, true),
    option("form", Some('F'), true),
    option("form-string", None, true),
    option("upload-file", Some('T'), true),
    // Where the answer goes.
    option("output", Some('o'), true),
    option("remote-name", Some('O'), false),
    option("remote-name-all", None, false),
    option("remote-header-name", Some('J'), false),
    option("output-dir", None, true),
    option("create-dirs", None, false),
    option("dump-header", Some('D'), true),
    option("cookie-jar", Some('c'), true),
    option("trace", None, true),
    option("trace-ascii", None, true),
    option("trace-time", None, false),
    option("write-out", Some('w'), true),
    // Who it logs in as.
    option("user", Some('u'), true),
    option("proxy-user", Some('U'), true),
    option("oauth2-bearer", None, true),
    option("header", Some('H'), true),
    option("cookie", Some('b'), true),
    option("cert", Some('E'), true),
    option("key", None, true),
    // Where the request goes.
    option("url", None, true),
    option("proxy", Some('x'), true),
    option("socks5", None, true),
    option("socks5-hostname", None, true),
    option("preproxy", None, true),
    option("unix-socket", None, true),
    option("abstract-unix-socket", None, true),
    option("interface", None, true),
    option("resolve", None, true),
    option("resolve4", None, true),
    option("resolve6", None, true),
    option("connect-to", None, true),
    option("noproxy", None, true),
    option("doh-url", None, true),
    option("location-trusted", None, false),
    option("config", Some('K'), true),
    // Neither data nor destination.
    option("silent", Some('s'), false),
    option("show-error", Some('S'), false),
    option("location", Some('L'), false),
    option("verbose", Some('v'), false),
    option("version", Some('V'), false),
    option("help", Some('h'), false),
    option("insecure", Some('k'), false),
    option("compressed", None, false),
    option("compressed-ssh", None, false),
    option("fail", Some('f'), false),
    option("fail-with-body", None, false),
    option("globoff", Some('g'), false),
    option("include", Some('i'), false),
    option("no-buffer", Some('N'), false),
    option("netrc", Some('n'), false),
    option("netrc-optional", None, false),
    option("netrc-file", None, true),
    option("basic", None, false),
    option("digest", None, false),
    option("ntlm", None, false),
    option("negotiation", None, false),
    option("aws-sigv4", None, true),
    option("cacert", None, true),
    option("capath", None, true),
    option("cert-type", None, true),
    option("key-type", None, true),
    option("ciphers", None, true),
    option("tls-max", None, true),
    option("tls-min", None, true),
    option("tlsv1", None, false),
    option("tlsv1.0", None, false),
    option("tlsv1.1", None, false),
    option("tlsv1.2", None, false),
    option("tlsv1.3", None, false),
    option("http-version", Some('0'), true),
    option("http1.1", Some('1'), false),
    option("http2", Some('2'), false),
    option("http2-prior-knowledge", None, false),
    option("http3", None, false),
    option("ipv4", Some('4'), false),
    option("ipv6", Some('6'), false),
    option("max-time", Some('m'), true),
    option("connect-timeout", None, true),
    option("retry", None, true),
    option("retry-delay", None, true),
    option("retry-all-errors", None, false),
    option("retry-connrefused", None, false),
    option("retry-max-time", None, true),
    option("speed-limit", Some('y'), true),
    option("speed-time", Some('Y'), true),
    option("limit-rate", None, true),
    option("max-redirs", None, true),
    option("max-filesize", None, true),
    option("continue-at", Some('C'), true),
    option("range", Some('r'), true),
    option("time-cond", Some('z'), true),
    option("remote-time", Some('R'), false),
    option("tcp-nodelay", None, false),
    option("no-keepalive", None, false),
    option("no-alpn", None, false),
    option("proxytunnel", Some('p'), false),
    option("haproxy-protocol", None, false),
    option("tcp-fastopen", None, true),
    option("dns-servers", None, true),
    option("next", None, false),
    option("parallel", Some('M'), false),
    option("parallel-max", Some('Z'), true),
    option("progress-bar", Some('#'), false),
    option("no-progress-meter", None, false),
    option("stderr", None, true),
    option("proto", None, true),
    option("proto-redir", None, true),
    option("proto-default", None, true),
    option("raw", None, false),
    option("crlf", None, false),
    option("path-as-is", None, false),
    option("tr-encoding", None, false),
    option("variable", None, true),
    option("xattr", None, false),
    option("junk-session-cookies", Some('j'), false),
    option("rate", None, true),
    option("sessionid", None, false),
    option("doh-insecure", None, false),
    option("happy-eyeballs-timeouts", None, true),
    option("libcurl", None, true),
    option("disable", Some('q'), false),
];

const WGET_OPTIONS: &[OptionSpec] = &[
    // What the request is and what it carries.
    option("method", None, true),
    option("post-data", None, true),
    option("post-file", None, true),
    option("body-data", None, true),
    option("body-file", None, true),
    option("header", None, true),
    option("user", None, true),
    option("password", None, true),
    option("ask-password", None, false),
    option("authentication", None, true),
    option("auth-only", None, false),
    // Where the answer goes.
    option("output-document", Some('O'), true),
    option("directory-prefix", Some('P'), true),
    option("input-file", Some('i'), true),
    option("log-file", Some('o'), true),
    option("content-disposition", None, false),
    // Where the request goes.
    option("proxy", None, true),
    option("http-proxy", None, true),
    option("https-proxy", None, true),
    option("ftp-proxy", None, true),
    option("execute", Some('e'), true),
    option("bind-address", None, true),
    // Neither data nor destination.
    option("quiet", Some('q'), false),
    option("verbose", Some('v'), false),
    option("no-verbose", None, false),
    option("continue", Some('c'), false),
    option("recursive", Some('r'), false),
    option("level", Some('l'), true),
    option("spider", None, false),
    option("test-mode", None, false),
    option("tries", Some('t'), true),
    option("timeout", Some('T'), true),
    option("dns-timeout", None, true),
    option("read-timeout", None, true),
    option("wait", Some('w'), true),
    option("waitretry", Some('W'), true),
    option("user-agent", Some('U'), true),
    option("no-check-certificate", None, false),
    option("check-certificate", None, true),
    option("certificate", None, true),
    option("private-key", None, true),
    option("ca-certificate", None, true),
    option("secure-protocol", None, true),
    option("no-clobber", None, false),
    option("no-directories", None, false),
    option("no-host-directories", None, false),
    option("force-directories", Some('x'), false),
    option("html-extension", Some('E'), false),
    option("convert-links", Some('k'), false),
    option("backup-converted", Some('K'), false),
    option("page-requisites", Some('p'), false),
    option("server-response", Some('S'), false),
    option("timestamping", Some('N'), false),
    option("restrict-file-names", Some('A'), true),
    option("progress", None, true),
    option("show-progress", None, false),
    option("no-parent", None, false),
    option("https-only", None, false),
    option("ignore-length", None, false),
    option("adjust-extension", None, false),
    option("max-redirect", None, true),
    option("limit-rate", None, true),
    option("quota", Some('Q'), true),
    option("no-cache", None, false),
    option("no-cookies", None, false),
    option("load-cookies", None, true),
    option("save-cookies", None, true),
    option("default-pagefile", None, true),
    option("no-http-keep-alive", None, false),
    option("content-on-error", None, false),
    option("no-netrc", None, false),
    option("netrc", None, false),
    option("netrc-file", None, true),
];

/// wget writes two letters for one option: `-nv` is `--no-verbose`.
const WGET_COMBINED: &[(&str, &str)] = &[
    ("nv", "no-verbose"),
    ("nd", "no-directories"),
    ("np", "no-parent"),
    ("nc", "no-clobber"),
    ("nH", "no-host-directories"),
    ("nvc", "no-verbose"),
];

const HTTPIE_OPTIONS: &[OptionSpec] = &[
    option("auth", Some('a'), true),
    option("auth-type", Some('A'), true),
    option("header", None, true),
    option("json", Some('j'), false),
    option("form", Some('f'), false),
    option("multipart", Some('m'), false),
    option("ignore-stdin", Some('I'), false),
    option("output", Some('o'), true),
    option("download", Some('d'), false),
    option("verbose", Some('v'), false),
    option("print", Some('p'), true),
    option("all", Some('P'), false),
    option("off", Some('O'), false),
    option("style", Some('s'), true),
    option("follow", Some('F'), false),
    option("timeout", None, true),
    option("max-redirects", None, true),
    option("verify", None, true),
    option("cert", None, true),
    option("cert-key", None, true),
    option("default-scheme", None, true),
    option("session", None, true),
    option("session-read-only", None, true),
    option("offline", None, false),
    option("debug", None, false),
    option("debug-sheets", None, false),
    option("traceback", None, false),
    option("curl", None, false),
    option("curl-long", None, false),
    option("history-headers", None, false),
    option("meta", None, false),
    option("headers", None, false),
    option("body", Some('b'), false),
    option("response-headers", None, false),
    option("sort-headers", None, false),
    option("unsorted", None, false),
];

/// git's own options and the ones of the subcommands that reach the network. A local
/// subcommand is answered before its options matter.
const GIT_OPTIONS: &[OptionSpec] = &[
    // Options that name a program for git to run.
    option("config", Some('c'), true),
    option("config-env", None, true),
    option("upload-pack", None, true),
    option("receive-pack", None, true),
    option("exec-path", None, true),
    option("template", None, true),
    // git's own options.
    option("directory", Some('C'), true),
    option("git-dir", None, true),
    option("work-tree", None, true),
    option("namespace", None, true),
    option("super-prefix", None, true),
    option("bare", None, false),
    option("no-pager", None, false),
    option("no-color", None, false),
    option("paginate", None, false),
    option("end-of-options", None, false),
    // What to fetch, and how much of it.
    option("branch", Some('b'), true),
    option("depth", None, true),
    option("shallow-since", None, true),
    option("shallow-exclude", None, true),
    option("shallow-file", None, true),
    option("single-branch", None, false),
    option("no-tags", None, false),
    option("tags", None, false),
    option("origin", None, true),
    option("reference", None, true),
    option("reference-if-able", None, true),
    option("dissociate", None, false),
    option("separate-git-dir", None, true),
    option("filter", None, true),
    option("local", None, false),
    option("no-checkout", Some('n'), false),
    option("sparse", None, false),
    option("recurse-submodules", None, false),
    option("also-filter-submodules", None, false),
    option("jobs", Some('j'), true),
    option("unshallow", None, false),
    option("update-head-ok", None, false),
    option("append", None, false),
    option("refmap", None, true),
    option("negotiation-only", None, false),
    option("prefetch", None, false),
    option("multiple", None, false),
    // How to put what it fetched to work.
    option("rebase", None, false),
    option("no-rebase", None, false),
    option("ff", None, false),
    option("no-ff", None, false),
    option("autostash", None, false),
    option("no-edit", None, false),
    option("verify", None, false),
    option("no-verify", None, false),
    option("commit", None, false),
    option("no-commit", None, false),
    option("stat", None, false),
    option("cleanup", None, true),
    option("strategy", None, true),
    option("strategy-option", None, true),
    option("allow-unrelated-histories", None, false),
    option("squash", None, false),
    option("message", Some('m'), true),
    option("file", Some('F'), true),
    // How to push.
    option("force", Some('f'), false),
    option("force-with-lease", None, false),
    option("force-if-includes", None, false),
    option("atomic", None, false),
    option("follow-tags", None, false),
    option("dry-run", None, false),
    option("porcelain", None, false),
    option("delete", Some('d'), false),
    option("mirror", None, false),
    option("all", None, false),
    option("prune", None, false),
    option("prune-tags", None, false),
    option("repo", None, true),
    option("thin", None, false),
    option("signed", None, false),
    option("exec", None, true),
    // ls-remote and submodule.
    option("heads", None, false),
    option("refs", None, false),
    option("abbrev", None, true),
    option("init", None, false),
    option("recursive", None, false),
    option("update", None, true),
    option("fetch", None, false),
    option("remote", None, false),
    option("no-fetch", None, false),
    option("checkout", None, false),
    option("merge", None, false),
    option("recommend-shallow", None, false),
    option("summary", None, false),
    option("name", None, false),
    // archive reaches the network only with --remote.
    option("archive-remote", None, true),
    option("format", None, true),
    option("output", None, true),
    option("prefix", None, true),
    option("worktree-attributes", None, false),
    // Said of everywhere.
    option("quiet", Some('q'), false),
    option("verbose", Some('v'), false),
    option("progress", None, false),
    option("color", None, true),
];

const APT_OPTIONS: &[OptionSpec] = &[
    option("option", Some('o'), true),
    option("config-file", Some('c'), true),
    option("target-release", Some('t'), true),
    option("yes", Some('y'), false),
    option("quiet", Some('q'), false),
    option("simulate", Some('s'), false),
    option("download-only", Some('d'), false),
    option("show-upgraded", Some('u'), false),
    option("fix-broken", Some('f'), false),
    option("fix-missing", None, false),
    option("print-uris", Some('S'), false),
    option("no-install-recommends", None, false),
    option("install-recommends", None, false),
    option("no-download", None, false),
    option("only-upgrade", None, false),
    option("no-upgrade", None, false),
    option("reinstall", None, false),
    option("purge", None, false),
    option("auto-remove", None, false),
    option("allow-unauthenticated", None, false),
    option("allow-insecure-repositories", None, false),
    option("allow-downgrades", None, false),
    option("ignore-missing", None, false),
    option("show-progress", None, false),
    option("list-cleanup", None, false),
    option("no-list-cleanup", None, false),
    option("continue", Some('m'), false),
    option("version", Some('V'), false),
];

const PIP_OPTIONS: &[OptionSpec] = &[
    option("requirement", Some('r'), true),
    option("constraint", Some('c'), true),
    option("index-url", Some('i'), true),
    option("extra-index-url", None, true),
    option("find-links", Some('f'), true),
    option("trusted-host", None, true),
    option("proxy", None, true),
    option("cert", None, true),
    option("client-cert", None, true),
    option("target", None, true),
    option("dest", Some('d'), true),
    option("prefix", None, true),
    option("root", None, true),
    option("editable", Some('e'), true),
    option("upgrade", Some('U'), false),
    option("user", None, false),
    option("quiet", Some('q'), false),
    option("verbose", Some('v'), false),
    option("no-cache-dir", None, false),
    option("cache-dir", None, true),
    option("no-deps", None, false),
    option("pre", None, false),
    option("only-binary", None, true),
    option("no-binary", None, true),
    option("prefer-binary", None, false),
    option("require-hashes", None, false),
    option("break-system-packages", None, false),
    option("dry-run", None, false),
    option("no-build-isolation", None, false),
    option("no-input", None, false),
    option("disable-pip-version-check", None, false),
    option("force-reinstall", None, false),
    option("ignore-installed", Some('I'), false),
    option("isolated", None, false),
    option("no-clean", None, false),
    option("log", None, true),
    option("timeout", None, true),
    option("retries", None, true),
    option("progress-bar", None, true),
    option("report", None, true),
    option("platform", None, true),
    option("python-version", None, true),
    option("implementation", None, true),
    option("abi", None, true),
    option("global-option", None, true),
    option("config-settings", None, true),
    option("no-color", None, false),
    option("no-python-version-warning", None, false),
];

const GH_OPTIONS: &[OptionSpec] = &[
    option("repo", Some('R'), true),
    option("hostname", None, true),
    option("method", Some('X'), true),
    option("field", Some('f'), true),
    option("raw-field", Some('F'), true),
    option("jq", Some('q'), true),
    option("input", None, true),
    option("header", Some('H'), true),
    option("exclude", None, true),
    option("cache", None, true),
    option("indent", None, true),
    option("unixsocket", None, true),
    option("paginate", None, false),
    option("slurp", None, false),
    option("include", None, false),
    option("silent", None, false),
    option("hidden", None, false),
    option("microformat", None, false),
    option("verbose", Some('v'), false),
    option("version", None, false),
];

const SSH_OPTIONS: &[OptionSpec] = &[
    option("config-option", Some('o'), true),
    option("config-file", Some('F'), true),
    option("identity", Some('i'), true),
    option("port", Some('p'), true),
    option("login-name", Some('l'), true),
    option("jump", Some('J'), true),
    option("local-forward", Some('L'), true),
    option("remote-forward", Some('R'), true),
    option("dynamic-forwarding", Some('D'), true),
    option("forward-stdin-to", Some('W'), true),
    option("bind-address", Some('b'), true),
    option("cipher", Some('c'), true),
    option("mac", Some('m'), true),
    option("log-file", Some('E'), true),
    option("certificate", Some('I'), true),
    option("control-path", Some('S'), true),
    option("control-command", Some('O'), true),
    option("tunnels", Some('w'), true),
    option("escape-command", Some('e'), true),
    option("force-command", Some('f'), true),
    option("disable-pubkey", None, false),
    option("ipv4", Some('4'), false),
    option("ipv6", Some('6'), false),
    option("agent-forwarding", Some('A'), false),
    option("no-agent-forwarding", Some('a'), false),
    option("compression", Some('C'), false),
    option("gateway-ports", Some('g'), false),
    option("no-command", Some('N'), false),
    option("no-stdin", Some('n'), false),
    option("quiet", Some('q'), false),
    option("no-tty", Some('T'), false),
    option("tty", Some('t'), false),
    option("version", Some('V'), false),
    option("verbose", Some('v'), false),
    option("x11-forwarding", Some('X'), false),
    option("trusted-x11-forwarding", Some('Y'), false),
    option("deny-x11-forwarding", Some('x'), false),
];

const SCP_OPTIONS: &[OptionSpec] = &[
    option("config-option", Some('o'), true),
    option("program", Some('S'), true),
    option("config-file", Some('F'), true),
    option("identity", Some('i'), true),
    option("port", Some('P'), true),
    option("limit", Some('l'), true),
    option("cipher", Some('c'), true),
    option("preserve", Some('p'), false),
    option("recursive", Some('r'), false),
    option("compress", Some('C'), false),
    option("quiet", Some('q'), false),
    option("verbose", Some('v'), false),
    option("batch", Some('B'), false),
    option("legacy-protocol", Some('O'), false),
    option("third-hop", Some('3'), false),
    option("ipv4", Some('4'), false),
    option("ipv6", Some('6'), false),
    option("x11-forwarding", Some('X'), false),
    option("no-forwarding", Some('x'), false),
    option("no-tty", Some('T'), false),
    option("legacy-protocol-2", Some('2'), false),
];

const RSYNC_OPTIONS: &[OptionSpec] = &[
    option("remote-shell", Some('e'), true),
    option("rsh", None, true),
    option("remote-path", None, true),
    option("delete", None, false),
    option("delete-delay", None, false),
    option("delete-excluded", None, false),
    option("archive", Some('a'), false),
    option("recursive", Some('r'), false),
    option("compress", Some('z'), false),
    option("verbose", Some('v'), false),
    option("human-readable", Some('h'), false),
    option("dry-run", Some('n'), false),
    option("partial", Some('P'), false),
    option("perms", Some('p'), false),
    option("times", Some('t'), false),
    option("group", Some('g'), false),
    option("owner", Some('o'), false),
    option("devices", Some('D'), false),
    option("acls", Some('A'), false),
    option("xattrs", Some('X'), false),
    option("hard-links", Some('H'), false),
    option("executability", Some('E'), false),
    option("protect-args", Some('s'), false),
    option("quiet", Some('q'), false),
    option("itemize-changes", Some('i'), false),
    option("existing", None, false),
    option("ignore-existing", None, false),
    option("ignore-missing-args", None, false),
    option("inplace", None, false),
    option("update", Some('u'), false),
    option("whole-file", Some('W'), false),
    option("one-file-system", Some('x'), false),
    option("relative", Some('R'), false),
    option("prune-empty-dirs", Some('m'), false),
    option("checksum", Some('c'), false),
    option("numeric-ids", None, false),
    option("backup", Some('b'), false),
    option("chmod", None, true),
    option("backup-dir", None, true),
    option("suffix", None, true),
    option("link-dest", None, true),
    option("compare-dest", None, true),
    option("copy-dest", None, true),
    option("include", None, true),
    option("exclude", None, true),
    option("include-from", None, true),
    option("exclude-from", None, true),
    option("files-from", None, true),
    option("filter", None, true),
    option("log-file", None, true),
    option("out-format", None, true),
    option("max-size", None, true),
    option("min-size", None, true),
    option("bwlimit", None, true),
    option("timeout", None, true),
    option("contimeout", None, true),
    option("port", None, true),
    option("address", None, true),
    option("bind-address", None, true),
    option("config", None, true),
    option("temp-dir", None, true),
    option("partial-dir", None, true),
    option("compress-choice", None, true),
    option("skip-compress", None, true),
];

const NC_OPTIONS: &[OptionSpec] = &[
    option("listen", Some('l'), false),
    option("listen-reuse", Some('L'), false),
    option("port", Some('p'), true),
    option("sh-exec", Some('e'), true),
    option("sh-exec-short", Some('c'), true),
    option("lua-exec", None, true),
    option("zero-call", Some('z'), false),
    option("keep-open", Some('k'), false),
    option("verbose", Some('v'), false),
    option("udp", Some('u'), false),
    option("ipv4", Some('4'), false),
    option("ipv6", Some('6'), false),
    option("shutdown", Some('N'), false),
    option("no-shutdown", None, false),
    option("interval", Some('i'), true),
    option("wait", Some('w'), true),
    option("quit-time", Some('q'), true),
    option("source", Some('s'), true),
    option("send-only", Some('o'), false),
    option("recv-only", None, false),
    option("half-close", None, false),
    option("telnet", Some('t'), false),
    option("broker", Some('b'), false),
    option("crlf", None, false),
    option("ssl", None, false),
    option("ssl-verify", None, false),
    option("proxy", None, true),
    option("proxy-type", None, true),
    option("proxy-auth", None, true),
    option("max-conns", None, true),
    option("max-listen-time", None, true),
    option("idle-timeout", None, true),
    option("chat-film", None, true),
];

/// The options of the tools that only ask a question: `ping`, `dig`, `host`, `traceroute`.
const PROBE_OPTIONS: &[OptionSpec] = &[
    option("count", Some('c'), true),
    option("interval", Some('i'), true),
    option("wait", Some('w'), true),
    option("ttl", Some('t'), true),
    option("max-hops", Some('m'), true),
    option("size", Some('s'), true),
    option("interface", Some('I'), true),
    option("timeout", Some('W'), true),
    option("type", Some('T'), true),
    option("port", Some('p'), true),
    option("quiet", Some('q'), false),
    option("verbose", Some('v'), false),
    option("numeric", Some('n'), false),
    option("ipv4", Some('4'), false),
    option("ipv6", Some('6'), false),
    option("flood", Some('f'), false),
    option("audit", Some('a'), false),
    option("report", Some('r'), false),
    option("record-route", Some('R'), false),
    option("no-dns", Some('x'), false),
];

fn lookup(tool: Tool, name: &str) -> Option<OptionSpec> {
    tool.options()
        .iter()
        .copied()
        .find(|spec| spec.name == name)
}

fn short_lookup(tool: Tool, character: char) -> Option<OptionSpec> {
    tool.options()
        .iter()
        .copied()
        .find(|spec| spec.short == Some(character))
}

/// wget's two-letter short options, which a letter at a time cannot see.
fn combined_short(tool: Tool, spelling: &str) -> Option<&'static str> {
    tool.combined()
        .iter()
        .find(|(written, _)| *written == spelling)
        .map(|(_, name)| *name)
}

/// Wrappers whose options come before the command and say nothing about what runs. The same
/// ones the approval code reads through: `timeout 90 curl ...` is `curl ...` to both.
const WRAPPERS: &[&str] = &[
    "timeout", "gtimeout", "time", "nice", "nohup", "env", "command", "stdbuf", "setsid",
];

/// Shells whose `-c` argument is a script this module can parse.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "ksh", "dash", "fish"];

/// Interpreters: what they run is the code they are given, so nothing about it can be read
/// here. They are also what a pipe into a shell ends up in.
const INTERPRETERS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "ksh",
    "dash",
    "fish",
    "csh",
    "python",
    "perl",
    "ruby",
    "php",
    "node",
    "deno",
    "bun",
    "lua",
    "tclsh",
    "expect",
    "osascript",
    "Rscript",
    "java",
    "swift",
    "tsx",
    "eval",
    "source",
    ".",
];

/// Programs whose job is to run another program named in their own words.
const RUNS_ANOTHER_PROGRAM: &[&str] = &[
    "xargs",
    "parallel",
    "sudo",
    "doas",
    "pkexec",
    "watch",
    "entr",
    "flock",
    "script",
    "make",
    "ninja",
    "just",
    "task",
    "at",
    "batch",
    "systemd-run",
    "crontab",
];

/// Programs that fetch from the network and run what they fetch, in a way this module does not
/// read subcommand by subcommand.
const DOWNLOADS_AND_RUNS: &[&str] = &[
    "npm",
    "pnpm",
    "yarn",
    "bun",
    "npx",
    "bunx",
    "pnpx",
    "pipx",
    "uvx",
    "uv",
    "poetry",
    "pipenv",
    "conda",
    "cargo",
    "go",
    "gem",
    "bundle",
    "composer",
    "brew",
    "snap",
    "dnf",
    "yum",
    "pacman",
    "docker",
    "podman",
    "kubectl",
    "helm",
    "terraform",
    "ansible",
    "mise",
    "sdk",
    "rustup",
    "flutter",
    "mix",
    "dotnet",
    "nuget",
    "scons",
    "gradle",
    "mvn",
    "mvnw",
];

/// Tools that read files and print, run nothing and reach no network.
const READ_ONLY_LOCAL_TOOLS: &[&str] = &[
    "cd",
    // Decompress to standard output; the file they read is left as it is.
    "zcat",
    "gzcat",
    "xzcat",
    "lzcat",
    "bzcat",
    "zstdcat",
    "lz4cat",
    "pwd",
    "echo",
    "printf",
    "true",
    "false",
    "test",
    "seq",
    "sleep",
    "yes",
    "cat",
    "head",
    "tail",
    "wc",
    "sort",
    "uniq",
    "cut",
    "tr",
    "paste",
    "join",
    "comm",
    "grep",
    "rg",
    "ag",
    "fd",
    "find",
    "tree",
    "ls",
    "stat",
    "file",
    "du",
    "df",
    "which",
    "type",
    "whereis",
    "readlink",
    "realpath",
    "basename",
    "dirname",
    "jq",
    "yq",
    "awk",
    "sed",
    "grep",
    "column",
    "nl",
    "rev",
    "tac",
    "fold",
    "fmt",
    "expand",
    "unexpand",
    "diff",
    "cmp",
    "md5sum",
    "sha1sum",
    "sha256sum",
    "shasum",
    "base64",
    "xxd",
    "od",
    "hexdump",
    "strings",
    "date",
    "id",
    "whoami",
    "hostname",
    "uname",
    "env",
    "printenv",
    "ps",
    "pgrep",
    "lsof",
    "uptime",
    "uptime",
    "getconf",
    "locale",
    "man",
    "less",
    "more",
    "bat",
    "numfmt",
    "getent",
    "groups",
    "logname",
    "tty",
    "arch",
];

/// Tools whose whole business is changing local files. Where they write is
/// [`crate::risk::writes`] to say, so this module adds nothing about them; they are listed here so
/// that [`speaks_for`] leaves them to that module's rule — including the ones (`gzip`, `patch`,
/// `zip`) whose rule `writes` does not have, and whose write it then reports as one it cannot
/// name, which is what keeps `gzip notes.md` out of `[YES]`.
const LOCAL_WRITERS: &[&str] = &[
    "rm", "rmdir", "mv", "cp", "ln", "unlink", "touch", "mkdir", "chmod", "chgrp", "chown",
    "truncate", "dd", "shred", "tee", "tar", "cpio", "ar", "patch", "install", "gzip", "gunzip",
    "bzip2", "bunzip2", "xz", "unxz", "zstd", "unzstd", "zip", "unzip", "setfacl", "bsdtar",
    "gtar", "7z", "7za", "7zr", "pax", "jar", "lzma", "unlzma", "compress", "uncompress",
];

/// git subcommands that stay on the machine.
const GIT_LOCAL_SUBCOMMANDS: &[&str] = &[
    "add",
    "am",
    "annotate",
    "apply",
    "bisect",
    "blame",
    "branch",
    "bundle",
    "cat-file",
    "checkout",
    "cherry",
    "cherry-pick",
    "clean",
    "commit",
    "count-objects",
    "describe",
    "diff",
    "fast-export",
    "fast-import",
    "for-each-ref",
    "format-patch",
    "fsck",
    "gc",
    "grep",
    "help",
    "init",
    "interpret-trailers",
    "log",
    "ls-files",
    "ls-tree",
    "maintenance",
    "merge",
    "merge-base",
    "mktag",
    "mktree",
    "mv",
    "notes",
    "prune",
    "prune-worktree",
    "reflog",
    "remote",
    "remove",
    "rebase",
    "replace",
    "rerere",
    "restore",
    "rm",
    "show",
    "show-branch",
    "shortlog",
    "stash",
    "status",
    "switch",
    "symbolic-ref",
    "tag",
    "worktree",
    "var",
    "verify-commit",
    "verify-pack",
    "verify-tag",
    "whatchanged",
    "write-tree",
];

/// The methods a bare word can mean in httpie's `http POST url`.
const HTTP_METHODS: &[&str] = &[
    "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE", "CONNECT", "LINK",
    "UNLINK",
];

/// Names that say a variable in front of the command changes where it sends, what it trusts,
/// or what runs. `NAME=value` in front is part of the command's meaning, not decoration.
const STEERING_VARIABLES: &[(&str, &str)] = &[
    ("http_proxy", "where it sends the request"),
    ("https_proxy", "where it sends the request"),
    ("all_proxy", "where it sends the request"),
    ("HTTP_PROXY", "where it sends the request"),
    ("HTTPS_PROXY", "where it sends the request"),
    ("ALL_PROXY", "where it sends the request"),
    ("CURL_CA_BUNDLE", "what certificate it trusts"),
    ("CA_BUNDLE", "what certificate it trusts"),
    ("SSL_CERT_FILE", "what certificate it trusts"),
    ("SSL_CERT_DIR", "what certificate it trusts"),
    ("REQUESTS_CA_BUNDLE", "what certificate it trusts"),
    ("NODE_EXTRA_CA_CERTS", "what certificate it trusts"),
    (
        "NODE_TLS_REJECT_UNAUTHORIZED",
        "whether it checks the certificate at all",
    ),
    (
        "PYTHONHTTPSVERIFY",
        "whether it checks the certificate at all",
    ),
    ("PIP_CERT", "what certificate it trusts"),
    (
        "PIP_TRUSTED_HOST",
        "which index it accepts without a certificate check",
    ),
    ("PIP_INDEX_URL", "which package index it asks"),
    ("GIT_SSL_CAINFO", "what certificate it trusts"),
    (
        "GIT_SSL_NO_VERIFY",
        "whether it checks the certificate at all",
    ),
    ("PATH", "which program the name runs"),
    (
        "HOME",
        "which files the program reads, including its credentials",
    ),
    ("GIT_SSH", "which program carries the transfer"),
    ("GIT_SSH_COMMAND", "which program carries the transfer"),
    ("GIT_PROXY_COMMAND", "which program carries the transfer"),
    ("GIT_EXEC_PATH", "which git programs it runs"),
    (
        "GIT_CONFIG_GLOBAL",
        "which configuration it reads, which can name programs",
    ),
    (
        "GIT_CONFIG_SYSTEM",
        "which configuration it reads, which can name programs",
    ),
    ("SSH_ASKPASS", "which program is asked for the passphrase"),
    (
        "CURL_HOME",
        "which curl configuration and cookie jar it reads",
    ),
    ("WGETRC", "which wget configuration it reads"),
    ("NPM_CONFIG_REGISTRY", "which package registry it asks"),
];

/// True for a wrapper the approval code reads through, so the command it runs is the command
/// that counts.
fn is_a_wrapper(name: &str) -> bool {
    WRAPPERS.contains(&program_family(name))
}

/// True for a shell whose `-c` script this module can parse.
fn is_a_shell(name: &str) -> bool {
    SHELLS.contains(&program_family(name))
}

/// True for a program that runs the code it is given: what it does cannot be read from its
/// words, and a pipe into it is a download fed to a shell.
fn runs_code(name: &str) -> bool {
    INTERPRETERS.contains(&program_family(name))
}

/// True when interpreter `name` is given its code in its own words and that code reads
/// standard input only as data. Only `python` and `node` are read this way; every other
/// interpreter, a script file (whose text is not read here), code read from standard input
/// and code that names anything able to run a string or start a program is taken to run
/// what it reads.
fn given_code_reads_stdin_as_data(name: &str, args: &[Option<String>]) -> bool {
    match program_family(name) {
        "python" => python_code(args).is_some_and(|code| match code {
            GivenCode::Inline(code) => !names_any(code, PYTHON_RUNS_STRINGS),
            GivenCode::Module(module) => PYTHON_DATA_MODULES.contains(&module),
        }),
        "node" => node_code(args).is_some_and(|code| !names_any(code, NODE_RUNS_STRINGS)),
        _ => false,
    }
}

/// What a `python` or `node` is told to run in its own words.
enum GivenCode<'a> {
    /// `-c CODE`, `-e CODE`.
    Inline(&'a str),
    /// `-m module`.
    Module(&'a str),
}

/// Standard-library modules that read their input as data: `python3 -m json.tool`.
const PYTHON_DATA_MODULES: &[&str] = &["json.tool"];

/// Words in Python code that can turn a string into code or start a program. A match is
/// enough to keep a download piped into it a finding; the list errs wide.
const PYTHON_RUNS_STRINGS: &[&str] = &[
    "exec",
    "eval",
    "compile",
    "runpy",
    "import_module",
    "__import__",
    "importlib",
    "subprocess",
    "system",
    "popen",
    "spawn",
    "fork",
    "pickle",
    "marshal",
    "shelve",
    "dill",
    "yaml",
    "ctypes",
    "cffi",
    "code.",
    "from code",
    "import code",
    "runsource",
    "Interactive",
    "timeit",
    "doctest",
    "pdb",
    "breakpoint",
    "trace",
    "profile",
    "run(",
    "pty",
    "getattr",
    "setattr",
    "builtins",
    "globals",
    "locals",
    "vars(",
    "__dict__",
    "__class__",
    "__subclasses__",
    "__code__",
    "sys.modules",
    "multiprocessing",
    "concurrent",
    "os.",
    "from os",
    "import os",
    "shutil",
    "webbrowser",
    "open(",
];

/// Words in JavaScript code that can turn a string into code, load another module or start
/// a program.
const NODE_RUNS_STRINGS: &[&str] = &[
    "eval",
    "Function",
    "vm",
    "child_process",
    "exec",
    "spawn",
    "fork",
    "require",
    "import",
    "process.binding",
    "process.dlopen",
    "worker",
    "Worker",
    "wasi",
    "module",
    "constructor",
    "globalThis",
    "global",
    "setTimeout",
    "setInterval",
    "fs.",
    "writeFile",
];

fn names_any(code: &str, words: &[&str]) -> bool {
    words.iter().any(|word| code.contains(word))
}

/// The code a `python` command line gives it: `-c CODE` or `-m module`, after options
/// that take no value (`-I`, `-u`, `-B`, clustered as `-Ic`). `None` for a script file,
/// `-`, no code at all (it then reads its code from standard input) or a word only known
/// when it runs.
fn python_code(args: &[Option<String>]) -> Option<GivenCode<'_>> {
    let mut index = 0;
    while index < args.len() {
        let word = args[index].as_deref()?;
        index += 1;
        let cluster = word
            .strip_prefix('-')
            .filter(|rest| !rest.is_empty() && !rest.starts_with('-'))?;
        for (at, c) in cluster.char_indices() {
            let rest = &cluster[at + c.len_utf8()..];
            let value = || -> Option<&str> {
                if rest.is_empty() {
                    args.get(index)?.as_deref()
                } else {
                    Some(rest)
                }
            };
            match c {
                'c' => return value().map(GivenCode::Inline),
                'm' => return value().map(GivenCode::Module),
                'W' | 'X' => {
                    if rest.is_empty() {
                        index += 1;
                    }
                    break;
                }
                'b' | 'B' | 'd' | 'E' | 'h' | 'i' | 'I' | 'O' | 'P' | 'q' | 's' | 'S' | 'u'
                | 'v' | 'V' | 'x' => {}
                _ => return None,
            }
        }
    }
    None
}

/// The code a `node` command line gives it with `-e`, `--eval`, `-p` or `--print`, as the
/// first word. `None` for anything else.
fn node_code(args: &[Option<String>]) -> Option<&str> {
    let option = args.first()?.as_deref()?;
    if matches!(option, "-e" | "--eval" | "-p" | "--print") && args.len() == 2 {
        return args.get(1)?.as_deref();
    }
    None
}

/// True for an interpreter named by its family alone.
fn is_an_interpreter(family: &str) -> bool {
    INTERPRETERS.contains(&family)
}

/// The options of those runners that take a value, so the word behind them is the option's
/// value and not the command. An option missing here only says less, never more.
const RUNNER_OPTIONS_WITH_VALUE: &[&str] = &[
    "-u",
    "-g",
    "-h",
    "-p",
    "-C",
    "-D",
    "-R",
    "-T",
    "-I",
    "-e",
    "-d",
    "-a",
    "-E",
    "-s",
    "-n",
    "-P",
    "-L",
    "-c",
    "-t",
    "-w",
    "--user",
    "--group",
    "--host",
    "--prompt",
    "--chdir",
    "--login-class",
    "--command",
    "--timeout",
    "--wait",
    "--delimiter",
    "--arg-file",
    "--replace",
    "--max-procs",
    "--open-file",
    "--exclusive",
];

/// The program a runner such as `sudo` or `xargs` puts behind its own words: `curl ... |
/// sudo bash` still ends up in a shell. `None` when the words do not say which program runs.
fn command_behind_a_runner(step: &Step) -> Option<&str> {
    let name = step.name.as_deref()?;
    if !RUNS_ANOTHER_PROGRAM.contains(&program_family(name)) {
        return None;
    }
    let words: Vec<&str> = step.args.iter().filter_map(Option::as_deref).collect();
    let mut index = 0;
    while index < words.len() {
        let word = words[index];
        if word == "--" {
            index += 1;
            break;
        }
        if !word.starts_with('-') {
            break;
        }
        index += 1;
        if RUNNER_OPTIONS_WITH_VALUE.contains(&word) {
            index += 1;
        }
    }
    words.get(index).copied()
}

/// True when a word names one of the programs this module reads, by name or by path.
fn is_a_tool_name(word: &str) -> bool {
    if word.contains("://") {
        return false;
    }
    if word.contains('/')
        && !(word.starts_with('/') || word.starts_with('.') || word.starts_with('~'))
    {
        return false;
    }
    let basename = word.rsplit('/').next().unwrap_or(word);
    TOOL_NAMES.contains(&program_family(basename))
}

/// True when one of this module's lists says something about the program.
fn is_a_known_program(family: &str) -> bool {
    TOOL_NAMES.contains(&family)
        || READ_ONLY_LOCAL_TOOLS.contains(&family)
        || LOCAL_WRITERS.contains(&family)
        || RUNS_ANOTHER_PROGRAM.contains(&family)
        || DOWNLOADS_AND_RUNS.contains(&family)
        || INTERPRETERS.contains(&family)
        || WRAPPERS.contains(&family)
}

/// What a `NAME=value` in front of the command changes, when it changes something that
/// matters for where the data goes.
fn steers_the_command(name: &str) -> Option<&'static str> {
    STEERING_VARIABLES
        .iter()
        .find(|(variable, _)| *variable == name)
        .map(|(_, changed)| *changed)
}

/// The first network program named inside code the classifier cannot read: a hint about what
/// the interpreter is asked to do.
fn names_a_network_tool(args: &[Option<String>]) -> Option<String> {
    const NAMED: &[&str] = &[
        "curl", "wget", "nc", "ncat", "netcat", "scp", "rsync", "ssh", "git", "ftp", "telnet",
        "socat",
    ];
    for word in args.iter().filter_map(Option::as_deref) {
        for piece in word.split(|character: char| {
            !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | '/' | '+'))
        }) {
            let basename = piece.rsplit('/').next().unwrap_or(piece);
            if NAMED.contains(&basename) {
                return Some(basename.to_string());
            }
        }
    }
    None
}

/// True for a word that httpie would read as the method.
fn is_an_http_method(word: &str) -> bool {
    word.is_ascii()
        && word
            .chars()
            .all(|character| character.is_ascii_alphabetic())
        && HTTP_METHODS.contains(&word.to_ascii_uppercase().as_str())
}

/// httpie's rule: a capitalised name before a colon is a header, not a request field.
fn is_a_header_item(item: &str) -> bool {
    if item.contains("://") {
        return false;
    }
    let Some((name, _value)) = item.split_once(':') else {
        return false;
    };
    name.starts_with(char::is_uppercase) && !name.contains(' ')
}

/// Options that neither carry data nor choose where it goes: how the tool talks, retries,
/// prints and formats. Anything a tool's table knows but this list does not is reported as
/// something the classifier cannot read, which keeps it out of the calm end of the verdict.
fn reads_only(name: &str) -> bool {
    const QUIET: &[&str] = &[
        "silent",
        "show-error",
        "location",
        "verbose",
        "version",
        "help",
        "insecure",
        "compressed",
        "compressed-ssh",
        "fail",
        "fail-with-body",
        "globoff",
        "include",
        "no-buffer",
        "netrc",
        "netrc-optional",
        "netrc-file",
        "no-netrc",
        "basic",
        "digest",
        "ntlm",
        "negotiation",
        "aws-sigv4",
        "cacert",
        "capath",
        "cert",
        "cert-type",
        "key",
        "key-type",
        "ciphers",
        "tls-max",
        "tls-min",
        "tlsv1",
        "tlsv1.0",
        "tlsv1.1",
        "tlsv1.2",
        "tlsv1.3",
        "http-version",
        "http1.1",
        "http2",
        "http2-prior-knowledge",
        "http3",
        "ipv4",
        "ipv6",
        "max-time",
        "connect-timeout",
        "retry",
        "retry-delay",
        "retry-all-errors",
        "retry-connrefused",
        "retry-max-time",
        "speed-limit",
        "speed-time",
        "limit-rate",
        "max-filesize",
        "max-redirs",
        "continue-at",
        "range",
        "time-cond",
        "remote-time",
        "tcp-nodelay",
        "no-keepalive",
        "no-alpn",
        "noproxy",
        "proxytunnel",
        "haproxy-protocol",
        "tcp-fastopen",
        "dns-servers",
        "next",
        "parallel",
        "parallel-max",
        "progress-bar",
        "no-progress-meter",
        "stderr",
        "proto",
        "proto-redir",
        "proto-default",
        "raw",
        "crlf",
        "path-as-is",
        "tr-encoding",
        "variable",
        "xattr",
        "junk-session-cookies",
        "rate",
        "sessionid",
        "doh-url",
        "doh-insecure",
        "happy-eyeballs-timeouts",
        "libcurl",
        "disable",
        "create-dirs",
        "dump-header",
        "cookie-jar",
        "trace",
        "trace-ascii",
        "trace-time",
        "write-out",
        "unix-socket",
        "abstract-unix-socket",
        "interface",
        "resolve",
        "resolve4",
        "resolve6",
        "connect-to",
        "quiet",
        "no-verbose",
        "continue",
        "recursive",
        "level",
        "spider",
        "test-mode",
        "tries",
        "timeout",
        "dns-timeout",
        "read-timeout",
        "wait",
        "waitretry",
        "user-agent",
        "no-check-certificate",
        "check-certificate",
        "certificate",
        "private-key",
        "ca-certificate",
        "secure-protocol",
        "no-clobber",
        "no-directories",
        "no-host-directories",
        "force-directories",
        "html-extension",
        "convert-links",
        "backup-converted",
        "page-requisites",
        "server-response",
        "timestamping",
        "restrict-file-names",
        "progress",
        "show-progress",
        "no-parent",
        "https-only",
        "ignore-length",
        "adjust-extension",
        "max-redirect",
        "quota",
        "bind-address",
        "no-cache",
        "no-cookies",
        "load-cookies",
        "save-cookies",
        "default-pagefile",
        "no-http-keep-alive",
        "content-on-error",
        "content-disposition",
        "log-file",
        "ask-password",
        "authentication",
        "auth-only",
        "auth-type",
        "print",
        "all",
        "off",
        "style",
        "follow",
        "max-redirects",
        "verify",
        "cert-key",
        "default-scheme",
        "session",
        "session-read-only",
        "offline",
        "debug",
        "debug-sheets",
        "traceback",
        "curl",
        "curl-long",
        "history-headers",
        "meta",
        "headers",
        "body",
        "response-headers",
        "sort-headers",
        "unsorted",
        "repo",
        "paginate",
        "slurp",
        "jq",
        "exclude",
        "cache",
        "indent",
        "unixsocket",
        "microformat",
        "requirement",
        "constraint",
        "target",
        "dest",
        "prefix",
        "root",
        "editable",
        "upgrade",
        "user",
        "no-cache-dir",
        "cache-dir",
        "no-deps",
        "pre",
        "only-binary",
        "no-binary",
        "prefer-binary",
        "require-hashes",
        "break-system-packages",
        "dry-run",
        "no-build-isolation",
        "no-input",
        "disable-pip-version-check",
        "force-reinstall",
        "ignore-installed",
        "isolated",
        "no-clean",
        "log",
        "retries",
        "progress-bar",
        "report",
        "platform",
        "python-version",
        "implementation",
        "abi",
        "global-option",
        "config-settings",
        "no-color",
        "no-python-version-warning",
    ];
    QUIET.contains(&name)
}

/// The kind of a header that carries a credential, if it carries one. Never the value.
fn header_credential(header: &str) -> Option<String> {
    let (name, _value) = header.split_once(':')?;
    let name = name.trim().to_ascii_lowercase();
    if name == "authorization" || name == "proxy-authorization" {
        return Some("an Authorization header".to_string());
    }
    if name == "cookie" || name == "set-cookie" {
        return Some("a cookie".to_string());
    }
    let secret = name.contains("token")
        || name.contains("secret")
        || name.contains("password")
        || name.contains("credential")
        || name.contains("apikey")
        || name.contains("api-key")
        || name.contains("api_key")
        || name == "key";
    if secret {
        return Some(format!("a `{name}` header"));
    }
    None
}

/// The kind of credential written into a URL: a login in front of the host, or a parameter
/// whose name says it holds a secret. Never the credential itself.
fn url_credential(url: &str) -> Option<String> {
    let (front, query) = match url.split_once(['?', '#']) {
        Some((front, query)) => (front, Some(query)),
        None => (url, None),
    };
    let after_scheme = match front.find("://") {
        Some(at) => front.get(at + 3..).unwrap_or_default(),
        None => front,
    };
    let authority_end = after_scheme.find(['/', '#']).unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    if let Some(at) = authority.find('@')
        && authority[..at].contains(':')
    {
        return Some("a user and password in the URL".to_string());
    }
    let query = query?;
    for pair in query.split('&') {
        if let Some((name, _value)) = pair.split_once('=')
            && is_secret_name(name)
        {
            return Some("a credential in the URL".to_string());
        }
    }
    None
}

/// The kind of credential a word spells out even though its value only exists when the command
/// runs: `"Authorization: Bearer $GITHUB_TOKEN"` and `"https://x?api_key=$KEY"` carry a
/// credential to the remote exactly as a written-out token does, so the spelling is enough to
/// name the kind. The variable it comes from is named with it; a value never is.
fn shape_credential(shape: &str) -> Option<String> {
    // A URL is spelled with a colon too (`https://…`), and `header_credential` reads the part
    // before it as a header name, which finds nothing there; the URL rule then has its turn.
    // A word can carry its own option: `--header=Authorization: Bearer $(cat token)`. What can
    // hold a credential is what follows the `=`, quoted or not, not the option's own name.
    let value = shape
        .strip_prefix('-')
        .and_then(|rest| rest.split_once('='))
        .map_or(shape, |(_option, value)| value);
    let value = value.trim().trim_matches(['"', '\'']);
    let kind = header_credential(value).or_else(|| url_credential(value))?;
    match credential_variable(shape) {
        Some(variable) => Some(format!("{kind} in {variable}")),
        None => Some(kind),
    }
}

/// The `$NAME` or `${NAME}` a computed value is taken from, which is what a person needs to see
/// to know which secret is going out. `None` for `$( … )`, whose text is a command, not a name.
fn credential_variable(shape: &str) -> Option<String> {
    let rest = shape.split('$').nth(1)?;
    let body = rest.strip_prefix('{').unwrap_or(rest);
    let name: String = body
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric() || *character == '_')
        .collect();
    (!name.is_empty()).then(|| format!("${name}"))
}

/// The one word a credential's value can be named by: a whole word that is a variable and
/// nothing else, `$TOKEN` or `${TOKEN}`. A word with more in it is not blamed for the
/// credential: it could be any other word of the command. A value is never named, only the
/// variable it comes from.
fn a_bare_variable(shape: &str) -> Option<String> {
    let rest = shape.strip_prefix('$')?;
    let name = match rest.strip_prefix('{') {
        Some(braced) => braced.strip_suffix('}')?,
        None => rest,
    };
    let named: String = name
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric() || *character == '_')
        .collect();
    (!named.is_empty() && named == name).then(|| format!("${name}"))
}

/// A size a person reads at a glance: `812 B`, `3.4 KB`, `1.2 MB`. The one spelling of a size in
/// this classifier: [`crate::risk::policy`] shows the same bytes the same way, so a line never
/// says `3.4 KB` and `3.3 KB` about one file.
pub(crate) fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    let number = if value >= 100.0 {
        format!("{}", value as u64)
    } else {
        format!("{value:.1}")
    };
    let number = number.strip_suffix(".0").unwrap_or(&number);
    format!("{number} {}", UNITS[unit])
}

/// The size of a file the command names, from its metadata only. A relative name means the
/// directory the command runs in, and `~/` the session's home: the classifier's own working
/// directory is not where the command will be. A directory, a missing file and anything the
/// sandbox will not say give `None`, which the report shows as unknown.
fn file_size(path: &str, step: &Step) -> Option<u64> {
    if path == "-" || path.is_empty() || path.contains("://") {
        return None;
    }
    let named = std::path::Path::new(path);
    let path = match named.strip_prefix("~").ok() {
        Some(rest) => step.home.as_ref()?.join(rest),
        None if named.is_absolute() => named.to_path_buf(),
        None => step.run_dir.join(named),
    };
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    metadata.is_file().then_some(metadata.len())
}

/// Names that say a `name=value` pair is holding a secret.
fn is_secret_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == "key"
        || name.ends_with("_key")
        || name.ends_with("-key")
        || name.contains("apikey")
        || name.contains("api-key")
        || name.contains("api_key")
        || name.contains("token")
        || name.contains("secret")
        || name.contains("password")
        || name.contains("passwd")
        || name.contains("credential")
        || name.contains("signature")
        || name == "auth"
        || name == "authorization"
        || name == "cookie"
}

/// Take the secrets out of what the report would show: the login in a URL, the value of a
/// parameter whose name says it is a secret. The kind is kept, the value is not.
fn redact(text: &str) -> String {
    if let Some(at) = text.find("://") {
        let (head, rest) = text.split_at(at);
        let rest = rest.get(3..).unwrap_or_default();
        let end = rest.find([' ', '\t', '\'', '"', '`']).unwrap_or(rest.len());
        let (url, tail) = rest.split_at(end);
        return format!("{}://{}{}", redact(head), redact_url(url), redact(tail));
    }
    if text.is_empty() {
        return String::new();
    }
    text.split_inclusive(['&', '?', ';', ' ', '\t'])
        .map(redact_piece)
        .collect()
}

/// One `name=value` pair, or a `user:password@host` with no scheme in front of it.
fn redact_piece(piece: &str) -> String {
    if let Some((name, value)) = piece.split_once('=') {
        let clean = name.trim_start_matches(|character: char| {
            !(character.is_ascii_alphanumeric() || character == '_')
        });
        if is_secret_name(clean) {
            let end = value
                .find(['&', '?', ';', ' ', '\t'])
                .unwrap_or(value.len());
            return format!("{name}=***{}", &value[end..]);
        }
    }
    if let Some(at) = piece.find('@') {
        let (left, right) = piece.split_at(at);
        if let Some(colon) = left.rfind(':') {
            let end = right.find([' ', '\t', '/', '\'']).unwrap_or(right.len());
            return format!("{}:***{}", &left[..colon], &right[..end]);
        }
    }
    piece.to_string()
}

/// A URL without its login and without the value of any parameter that is a secret.
fn redact_url(url: &str) -> String {
    let authority_end = url.find(['/', '?', '#']).unwrap_or(url.len());
    let (authority, rest) = url.split_at(authority_end);
    let authority = match authority.rfind('@') {
        Some(at) => {
            let (_login, host) = authority.split_at(at);
            format!("***{host}")
        }
        None => authority.to_string(),
    };
    format!("{authority}{}", redact(rest))
}

/// A long URL loses its middle: the host and both ends stay, so a person can still tell what
/// the command reaches. A path that looks like it carries a key keeps only its start.
fn shorten_url(text: &str) -> String {
    const WHOLE: usize = 76;
    const KEEP_START: usize = 30;
    const KEEP_END: usize = 14;
    if text.chars().count() <= WHOLE {
        return text.to_string();
    }
    let scheme_end = text.find("://").map(|at| at + 3).unwrap_or(0);
    let (scheme, rest) = text.split_at(scheme_end);
    let path_start = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, path) = rest.split_at(path_start);
    let characters: Vec<char> = path.chars().collect();
    if characters.len() <= KEEP_START {
        return format!("{scheme}{host}...");
    }
    let start: String = characters
        .get(..KEEP_START)
        .unwrap_or_default()
        .iter()
        .collect();
    // A long stretch of path rather than of query is what looks like a key in the URL.
    let path_only = path.split(['?', '#']).next().unwrap_or(path);
    let holds_a_key = path_only.split('/').any(|part| part.chars().count() > 24);
    if holds_a_key || characters.len() <= KEEP_START + KEEP_END {
        return format!("{scheme}{host}{start}...");
    }
    let keep_from = characters.len().saturating_sub(KEEP_END);
    let end: String = characters
        .get(keep_from..)
        .unwrap_or_default()
        .iter()
        .collect();
    format!("{scheme}{host}{start}...{end}")
}

/// The file a URL would be saved as, which is what wget names it by default.
fn url_file_name(url: &str) -> Option<String> {
    let path = url.split_once("://").map_or(url, |(_, rest)| rest);
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let name = path.rsplit('/').next().filter(|name| !name.is_empty())?;
    Some(redact(name))
}

/// Where a URL points, in the few words a reason has room for.
/// The host of a URL that is computed only after its host: `"https://host/x/$p"` names `host`,
/// `"https://$HOST/x"` and `"https://host$p/x"` name nothing. `None` unless exactly one host is
/// named that way among the command's computed words.
fn literal_host_of_computed_url(step: &Step) -> Option<String> {
    let mut found: Option<String> = None;
    for spelling in &step.hidden_words {
        let Some((scheme, rest)) = spelling.split_once("://") else {
            continue;
        };
        if scheme.is_empty() || !scheme.chars().all(|c| c.is_ascii_alphabetic()) {
            continue;
        }
        // The host ends at the first `/`, `?` or `#`; the computed part must come after it.
        let Some(end) = rest.find(['/', '?', '#']) else {
            continue;
        };
        let authority = &rest[..end];
        if authority.is_empty()
            || authority.chars().any(|c| {
                matches!(
                    c,
                    '$' | '`' | '\\' | '"' | '\'' | '{' | '}' | '(' | ')' | '@'
                )
            })
        {
            continue;
        }
        let host = Url::parse(&format!("{scheme}://{authority}/"))
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))?;
        match &found {
            Some(other) if *other != host => return None,
            _ => found = Some(host),
        }
    }
    found
}

fn destination_name(url: &str) -> String {
    let text = redact(url);
    let parsed = if text.contains("://") {
        Url::parse(&text).ok()
    } else {
        Url::parse(&format!("http://{text}")).ok()
    };
    match parsed.and_then(|url| url.host_str().map(str::to_string)) {
        Some(host) if !host.is_empty() => host,
        _ => shorten_url(&text),
    }
}

/// How a word names somewhere: another machine, a configured remote, or a path here.
enum Remote<'a> {
    Url(&'a str),
    Name(&'a str),
    Path(&'a str),
}

/// `host:path`, `user@host:path` and `scheme://host/path` name another machine; a word with a
/// slash in it is a path here; anything else is the name of a configured remote.
fn remote_kind(word: &str) -> Remote<'_> {
    if word.contains("://") {
        return Remote::Url(word);
    }
    let names_a_host = word.find(':').is_some_and(|at| {
        let before = &word[..at];
        !before.is_empty() && !before.contains('/') && !before.contains('=')
    });
    if names_a_host {
        return Remote::Url(word);
    }
    if word.starts_with('/') || word.starts_with('.') || word.contains('/') {
        return Remote::Path(word);
    }
    Remote::Name(word)
}

/// True when a word names a place on another machine rather than a file on this one.
/// [`crate::risk::writes`] asks the same question of an `scp` operand, so that an upload stays
/// one upload with a read in front of it, and is not also a local write nobody can name.
pub(crate) fn names_a_remote(word: &str) -> bool {
    matches!(remote_kind(word), Remote::Url(_))
}

/// Credentials written into the words that name another machine, such as the token in
/// `https://user:token@host/repo.git`. The kind is kept for the report, the value is not.
fn remote_credentials(words: &[Option<String>], report: &mut Report) {
    for word in words.iter().filter_map(Option::as_deref) {
        if let Remote::Url(url) = remote_kind(word)
            && let Some(kind) = url_credential(url)
        {
            report.credential(kind);
        }
    }
}

#[cfg(test)]
#[path = "network_tests.rs"]
mod tests;
