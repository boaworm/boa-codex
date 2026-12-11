//! boa-codex: what a "don't ask again" answer covers for a command.
//!
//! The answer is remembered per tool, not per command line: `aws ssm` for
//! `aws ssm send-command --instance-ids ...`, and `aws ssm` plus `python3` for a script
//! that runs both. A later command is covered when every tool it runs has been approved,
//! so the same handful of tools in a new pipeline, loop or `cd x && ...` does not ask
//! again.
//!
//! A script is read with the bash grammar and every command in it counts, also inside
//! loops, substitutions and subshells. Whatever cannot be read for certain falls back to
//! the exact command line: a program named by a variable, a redirect to a computed
//! target, a changed `PATH`, a shell function, and the programs
//! [`crate::exact_scope`] keeps exact (`rm`, `mv`, `sudo`, `curl`, ...). Because a name
//! only means `/usr/bin/cat` while `PATH` still says so, a script that names `PATH` at
//! all is unreadable too, whatever construct it uses to write it.
//!
//! The core (what is remembered) and the TUI (what the prompt says is remembered) both
//! call [`session_tool_scopes`], so they cannot drift apart.

use tree_sitter::Node;

use crate::bash::extract_bash_command;
use crate::bash::parse_literal_shell_word;
use crate::bash::try_parse_shell;
use crate::exact_scope::has_subcommands;
use crate::exact_scope::requires_exact_scope;
use crate::exact_scope::runs_given_code;
use crate::is_dangerous_command::dangerous_command_match;
use crate::powershell::extract_powershell_command;

/// Shell builtins and read-only filters that neither run another program nor change
/// anything. A script is not asked about for these alone when it also runs a real tool.
const HARMLESS: &[&str] = &[
    "cd", "echo", "printf", "true", "false", ":", "test", "[", "pwd", "export", "set", "unset",
    "read", "sleep", "local", "declare", "break", "continue", "exit", "return", "wait", "shift",
    "cat", "head", "tail", "wc", "cut", "tr", "uniq", "grep", "seq", "date", "basename", "dirname",
    "ls",
    // Writes what it reads to a file, like a `>` redirect: the sandbox decides where.
    "tee",
    // Look things up or reformat what they are given; none of them runs a program.
    "which", "type", "stat", "file", "jq", "column", "nl", "rev", "tac", "fold", "realpath",
    "readlink", "du", "df", "id", "whoami", "hostname", "uname", "diff", "cmp", "md5sum",
    "sha256sum", "shasum", "base64", "xxd", "od", "strings",
];

/// Variables that change which program a name runs, or what it loads on the way.
const EXEC_VARIABLES: &[&str] = &[
    "PATH",
    // zsh keeps arrays of its own under the other case of these names.
    "path",
    "FPATH",
    "fpath",
    "CDPATH",
    "cdpath",
    // Where `~` points, which is how a program written as `~/bin/tool` is found.
    "HOME",
    "ZDOTDIR",
    "IFS",
    "ENV",
    "BASH_ENV",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "PYTHONHOME",
    "NODE_OPTIONS",
    "NODE_PATH",
    "PERL5LIB",
    "PERL5OPT",
    "RUBYLIB",
    "RUBYOPT",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_EXEC_PATH",
    // Which AWS account a command works in, other than by profile name.
    "AWS_CONFIG_FILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_ENDPOINT_URL",
    "AWS_CA_BUNDLE",
];

/// The variables that choose the AWS account an `aws` command works in. A `NAME=value` in
/// front of the command is read there; any *other* mention of one means the account cannot
/// be read and the command is remembered word for word, because these names are also set
/// without a `variable_assignment` node for the parser to see: `export "AWS_PROFILE=prod"`,
/// `declare -x "AWS_PROFILE=prod"`, `read AWS_PROFILE`, `for AWS_PROFILE in prod`,
/// `unset AWS_PROFILE`.
const AWS_VARIABLES: &[&str] = &[
    "AWS_PROFILE",
    "AWS_DEFAULT_PROFILE",
    "AWS_CONFIG_FILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_ENDPOINT_URL",
    "AWS_CA_BUNDLE",
];

/// Builtins whose arguments name the variables they write or clear, so that a plain
/// argument word `AWS_PROFILE` says the account is set for what follows.
const VARIABLE_BUILTINS: &[&str] = &[
    "read",
    "printf",
    "declare",
    "typeset",
    "local",
    "export",
    "readonly",
    "unset",
    "mapfile",
    "readarray",
];

/// The names of [`EXEC_VARIABLES`] that a script can write by any construct, so that
/// naming one is enough on its own: the variables that say where a program comes from,
/// and the files the shell reads before it runs its first word.
const EXEC_VARIABLE_MENTIONS: &[&str] = &[
    "PATH",
    "path",
    "FPATH",
    "fpath",
    "CDPATH",
    "cdpath",
    "BASH_ENV",
    "ENV",
    "ZDOTDIR",
];

/// Programs that work in one of several accounts, the option that names the account and
/// the variables that do the same. The account is part of what an approval covers:
/// `aws ssm` approved with `--profile dev` does not cover `--profile prod`.
const ACCOUNT_OPTIONS: &[(&str, &str, &[&str])] =
    &[("aws", "--profile", &["AWS_PROFILE", "AWS_DEFAULT_PROFILE"])];

/// One tool a command runs, as far as its words are written out in the script.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolUse {
    /// The program and the arguments after it, up to the first one whose value is only
    /// known at run time (`$i`, `$(...)`, a glob).
    pub words: Vec<String>,
    /// How many of `words` a plain "don't ask again" remembers: the program, or the
    /// program and its subcommand.
    pub default_len: usize,
    /// True for a builtin or read-only filter (`cd`, `echo`, `head`, ...): nothing that
    /// needs an approval of its own.
    pub harmless: bool,
    /// The program and, for a program that works in one of several accounts, the account
    /// it is given: 1, or 3 for `aws --profile dev`. Wherever the option stood in the
    /// command, it comes right after the program here.
    pub fixed_len: usize,
    /// The shortest prefix that may be approved. 1 for most programs; for `aws` never
    /// less than the account, so that no approval covers every profile at once.
    pub min_len: usize,
}

impl ToolUse {
    /// What a plain "don't ask again" remembers: `[aws, ssm]`.
    pub fn default_scope(&self) -> Vec<String> {
        self.words[..self.default_len].to_vec()
    }

    /// The prefixes of this use that can be approved, shortest first: the program, the
    /// program with its subcommands, and then one more option (with its value) at a time.
    /// `aws ssm get-command-invocation --profile dev --region us-west-2 --command-id x`
    /// gives `aws`, `aws ssm`, `aws ssm get-command-invocation`, `... --profile dev` and
    /// `... --profile dev --region us-west-2`.
    pub fn ladder(&self) -> Vec<Vec<String>> {
        let mut lengths = vec![self.fixed_len, self.default_len];
        // Subcommand words after the program: two for a program that has them.
        let subcommands = if has_subcommands(&self.words[0]) { 2 } else { 1 };
        let mut end = self.fixed_len;
        while end < self.words.len()
            && end - self.fixed_len < subcommands
            && looks_like_subcommand(&self.words[end])
        {
            end += 1;
        }
        lengths.push(end.max(self.default_len));
        let mut end = end.max(self.default_len);
        for _ in 0..MAX_OPTION_STEPS {
            let Some(option) = self.words.get(end).filter(|word| word.starts_with('-')) else {
                break;
            };
            // `--profile dev` is two words, `--profile=dev` and `--details` are one.
            let takes_value = !option.contains('=')
                && self
                    .words
                    .get(end + 1)
                    .is_some_and(|value| !value.starts_with('-'));
            end += if takes_value { 2 } else { 1 };
            lengths.push(end);
        }
        lengths.sort_unstable();
        lengths.dedup();
        lengths
            .into_iter()
            .filter(|length| *length >= self.min_len)
            .map(|length| self.words[..length].to_vec())
            .collect()
    }

    /// True when an approval of `prefix` covers this use.
    pub fn starts_with(&self, prefix: &[String]) -> bool {
        prefix.len() >= self.min_len && self.words.starts_with(prefix)
    }
}

/// How many options after the subcommand [`ToolUse::ladder`] offers, one step each.
const MAX_OPTION_STEPS: usize = 2;

/// How a word of an account program's arguments relates to its account option.
#[derive(Debug, PartialEq, Eq)]
enum AccountWord<'a> {
    /// `--profile dev` (`Option(None)`, the value is the next word) or `--profile=dev`.
    Option(Option<&'a str>),
    /// A shortened `--profile`: `--prof dev`, `--pro=dev`. Whether the CLI takes it for the
    /// profile, for another option that starts the same way (`--page-size`, a subcommand's
    /// `--protocol`), or not at all was not established, so the account cannot be read:
    /// read as the profile it could let an approval for that profile cover a command that
    /// really runs under the inherited one.
    Abbreviation,
    /// Anything else.
    Other,
}

fn account_option_word<'a>(word: &'a str, option: &str) -> AccountWord<'a> {
    let (flag, value) = match word.split_once('=') {
        Some((flag, value)) => (flag, Some(value)),
        None => (word, None),
    };
    if flag == option {
        AccountWord::Option(value)
    } else if flag.len() > 2 && flag.starts_with("--") && option.starts_with(flag) {
        AccountWord::Abbreviation
    } else {
        AccountWord::Other
    }
}

/// The tools `command` runs that an approval has to cover, in the order they appear.
/// `None` when the command can only be approved as the exact command line.
///
/// Harmless words (`cd`, `echo`, `head`, ...) are left out next to a real tool; for a
/// command made of them only they are what is returned, marked as harmless.
pub fn session_tool_uses(command: &[String]) -> Option<Vec<ToolUse>> {
    if dangerous_command_match(command).is_some() {
        return None;
    }
    let invocations = match extract_bash_command(command) {
        Some((_, script)) => script_invocations(script)?,
        None if extract_powershell_command(command).is_some() => return None,
        None => {
            let (name, args) = command.split_first()?;
            vec![Invocation {
                name: name.clone(),
                args: args.iter().cloned().map(Some).collect(),
                assignments: Vec::new(),
            }]
        }
    };
    let mut tools: Vec<ToolUse> = Vec::new();
    let mut harmless: Vec<ToolUse> = Vec::new();
    for invocation in &invocations {
        let unwrapped = invocation.unwrapped();
        let invocation = unwrapped.as_ref().unwrap_or(invocation);
        // The account goes right after the program, wherever it was given.
        let (invocation, account) = invocation.account()?;
        let scope = invocation.scope()?;
        let is_harmless = HARMLESS.contains(&scope[0].as_str());
        let fixed_len = 1 + account.len();
        let tool_use = ToolUse {
            harmless: is_harmless,
            // The text after `echo` or `printf` is not something to approve by.
            words: if is_harmless {
                scope.clone()
            } else {
                std::iter::once(invocation.name.clone())
                    .chain(account.iter().cloned())
                    .chain(invocation.args.iter().map_while(Clone::clone))
                    .collect()
            },
            default_len: scope.len() + account.len(),
            fixed_len,
            min_len: match (invocation.account_option().is_some(), account.is_empty()) {
                // No approval of `aws` alone: it would cover every profile.
                (true, true) => scope.len(),
                (true, false) => fixed_len,
                (false, _) => 1,
            },
        };
        let list = if is_harmless {
            &mut harmless
        } else {
            &mut tools
        };
        if !list.contains(&tool_use) {
            list.push(tool_use);
        }
    }
    let uses = if tools.is_empty() { harmless } else { tools };
    (!uses.is_empty()).then_some(uses)
}

/// The tools a plain "don't ask again" answer for `command` remembers, each as `[program]`
/// or `[program, subcommand]`, in the order they appear. `None` when the answer has to
/// cover the exact command line instead.
pub fn session_tool_scopes(command: &[String]) -> Option<Vec<Vec<String>>> {
    let mut scopes: Vec<Vec<String>> = Vec::new();
    for tool_use in session_tool_uses(command)? {
        let scope = tool_use.default_scope();
        if !scopes.contains(&scope) {
            scopes.push(scope);
        }
    }
    Some(scopes)
}

/// Every command `command` runs, as far as its words are written out: the program and the
/// arguments up to the first computed one, with leading `NAME=value` words left off, and
/// both `timeout 90 aws ssm ...` and the `aws ssm ...` it runs. Also inside pipes, loops
/// and substitutions.
///
/// This is for rules that forbid a command. It reads what it can and skips the rest: it
/// must never be used to decide that a command is allowed.
pub fn commands_in_script(command: &[String]) -> Vec<Vec<String>> {
    let Some((_, script)) = extract_bash_command(command) else {
        return vec![command.to_vec()];
    };
    let Some(tree) = try_parse_shell(script) else {
        return Vec::new();
    };
    let mut commands = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if node.kind() == "command"
            && let Some(invocation) = invocation(node, script)
        {
            let words = |invocation: &Invocation| -> Vec<String> {
                std::iter::once(invocation.name.clone())
                    .chain(invocation.args.iter().map_while(Clone::clone))
                    .collect()
            };
            let unwrapped = invocation.unwrapped();
            // `aws --profile dev ssm send-command` is `aws ssm send-command` to a rule.
            for form in [unwrapped.as_ref(), Some(&invocation)].into_iter().flatten() {
                if let Some((plain, account)) = form.account()
                    && !account.is_empty()
                {
                    commands.push((node.start_byte(), words(&plain)));
                }
            }
            if let Some(unwrapped) = &unwrapped {
                commands.push((node.start_byte(), words(unwrapped)));
            }
            commands.push((node.start_byte(), words(&invocation)));
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            stack.push(child);
        }
    }
    commands.sort_by_key(|(start, _)| *start);
    commands.into_iter().map(|(_, words)| words).collect()
}

/// How a prompt names the tools: `aws ssm, python3`. Programs are shown without their
/// directory.
pub fn tool_scopes_label(scopes: &[Vec<String>]) -> String {
    scopes
        .iter()
        .map(|scope| {
            let program = scope.first().map(String::as_str).unwrap_or_default();
            let program = std::path::Path::new(program)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(program);
            std::iter::once(program)
                .chain(scope.iter().skip(1).map(String::as_str))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// One program being run. A `None` argument is one whose value is only known at run time.
#[derive(Clone)]
struct Invocation {
    name: String,
    args: Vec<Option<String>>,
    /// `NAME=value` words in front of the command; `None` for a computed value.
    assignments: Vec<(String, Option<String>)>,
}

/// Programs that run the command given after their own options, unchanged. What counts
/// for an approval is that command: `timeout 90 aws ssm ...` is `aws ssm ...`.
const WRAPPERS: &[&str] = &["timeout", "time", "nice", "nohup", "env", "command"];

impl Invocation {
    /// The command a wrapper runs, when the wrapper's own words can all be read. `None`
    /// for anything else, including a wrapper used in a way that is not understood: that
    /// one is then judged as the program it is, which keeps it exact.
    fn unwrapped(&self) -> Option<Invocation> {
        let mut current: Option<Invocation> = None;
        let mut assignments = self.assignments.clone();
        for _ in 0..3 {
            let (name, args) = match &current {
                Some(invocation) => (&invocation.name, &invocation.args),
                None => (&self.name, &self.args),
            };
            if !WRAPPERS.contains(&name.as_str()) {
                break;
            }
            let mut rest = args.as_slice();
            let word = |rest: &mut &[Option<String>]| -> Option<String> {
                let (first, tail) = rest.split_first()?;
                *rest = tail;
                first.clone()
            };
            match name.as_str() {
                "timeout" => {
                    // Options, then the duration.
                    loop {
                        let option = rest.first()?.as_deref()?;
                        if !option.starts_with('-') {
                            break;
                        }
                        let takes_value = matches!(option, "-k" | "-s" | "--kill-after" | "--signal");
                        word(&mut rest)?;
                        if takes_value {
                            word(&mut rest)?;
                        }
                    }
                    word(&mut rest)?;
                }
                "nice" => {
                    if let Some(option) = rest.first()?.as_deref().filter(|w| w.starts_with('-')) {
                        let takes_value = matches!(option, "-n" | "--adjustment");
                        word(&mut rest)?;
                        if takes_value {
                            word(&mut rest)?;
                        }
                    }
                }
                "time" => {
                    if rest.first()?.as_deref() == Some("-p") {
                        word(&mut rest)?;
                    }
                }
                "env" => {
                    // Plain `NAME=value` words only; an option changes what env does.
                    while let Some(assignment) = rest.first()?.as_deref().filter(|w| w.contains('=')) {
                        let (name, value) = assignment.split_once('=')?;
                        if EXEC_VARIABLES.contains(&name) || name.starts_with("DYLD_") {
                            return None;
                        }
                        assignments.push((name.to_string(), Some(value.to_string())));
                        word(&mut rest)?;
                    }
                }
                _ => {}
            }
            let program = word(&mut rest)?;
            if program.starts_with('-') || program.contains('=') {
                return None;
            }
            current = Some(Invocation {
                name: program,
                args: rest.to_vec(),
                assignments: assignments.clone(),
            });
        }
        current
    }

    /// The account option and variables of this program, if it has them.
    fn account_option(&self) -> Option<(&'static str, &'static [&'static str])> {
        let family = std::path::Path::new(&self.name)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&self.name);
        ACCOUNT_OPTIONS
            .iter()
            .find(|(program, _, _)| *program == family)
            .map(|(_, option, variables)| (*option, *variables))
    }

    /// This command without its account option, and the account as `[--profile, dev]`: from
    /// the option wherever it stands among the arguments, else from the variable in front of
    /// the command, else from the environment core recorded at startup, else empty. `None`
    /// when the account cannot be read (the option or the variable given twice, or by a
    /// computed value), and for an account variable in front of another program, which would
    /// run under that account unseen.
    fn account(&self) -> Option<(Invocation, Vec<String>)> {
        self.account_in(codex_protocol::aws_env::inherited().profile.as_deref())
    }

    /// The same, with the inherited profile given by the caller instead of read from the
    /// process: what [`crate::session_scope`] tests use.
    fn account_in(&self, inherited: Option<&str>) -> Option<(Invocation, Vec<String>)> {
        let Some((option, variables)) = self.account_option() else {
            let names_an_account = self.assignments.iter().any(|(name, _)| {
                ACCOUNT_OPTIONS
                    .iter()
                    .any(|(_, _, variables)| variables.contains(&name.as_str()))
            });
            return (!names_an_account).then(|| (self.clone(), Vec::new()));
        };
        let mut args = Vec::new();
        let mut given: Vec<String> = Vec::new();
        let mut rest = self.args.iter();
        while let Some(arg) = rest.next() {
            let named = match arg.as_deref() {
                Some(word) => account_option_word(word, option),
                None => AccountWord::Other,
            };
            match named {
                AccountWord::Option(Some(value)) => given.push(value.to_string()),
                AccountWord::Option(None) => given.push(rest.next()?.clone()?),
                AccountWord::Abbreviation => return None,
                AccountWord::Other => args.push(arg.clone()),
            }
        }
        let account = match given.as_slice() {
            [] => self.assigned_account(variables, inherited)?,
            [account] => Some(account.clone()),
            _ => return None,
        };
        let account = match account {
            Some(account) if !account.is_empty() => vec![option.to_string(), account],
            Some(_) => return None,
            None => Vec::new(),
        };
        Some((
            Invocation {
                name: self.name.clone(),
                args,
                assignments: self.assignments.clone(),
            },
            account,
        ))
    }

    /// The account of a command that names no `--profile`: the account variable in front of
    /// it, else `inherited`, the profile of the environment the command runs in. `None` for
    /// a computed value or for the same variable given twice, where which of the two the
    /// program sees depends on how the wrapper in between applies them
    /// (`AWS_PROFILE=dev env AWS_PROFILE=prod aws`).
    fn assigned_account(
        &self,
        variables: &[&str],
        inherited: Option<&str>,
    ) -> Option<Option<String>> {
        for variable in variables {
            let assigned: Vec<&Option<String>> = self
                .assignments
                .iter()
                .filter(|(name, _)| name == variable)
                .map(|(_, value)| value)
                .collect();
            match assigned.as_slice() {
                [] => continue,
                // A value only known at run time: the account cannot be read.
                [None] => return None,
                [Some(value)] => return Some(Some(value.clone())),
                _ => return None,
            }
        }
        // Nothing in the command: the account is the one the shell it runs in already has.
        Some(inherited.map(str::to_string))
    }

    fn scope(&self) -> Option<Vec<String>> {
        self.scope_with(&is_vetted_script)
    }

    /// `vetted` says whether a script file is one the model cannot have written.
    fn scope_with(&self, vetted: &dyn Fn(&str) -> bool) -> Option<Vec<String>> {
        let literal: Vec<String> = std::iter::once(self.name.clone())
            .chain(self.args.iter().flatten().cloned())
            .collect();
        if dangerous_command_match(&literal).is_some() || requires_exact_scope(&literal) {
            return None;
        }
        let dynamic = self.args.iter().any(Option::is_none);
        let family = std::path::Path::new(&self.name)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&self.name);
        // What these two do depends on options anywhere among the arguments
        // (`find -delete`, `git --upload-pack=...`), so all of them must be readable.
        if dynamic && matches!(family, "find" | "git") {
            return None;
        }
        // An interpreter that runs a script the model cannot have written (a skill's own
        // script, outside the launch directory) is remembered with that script: approving
        // `bash ~/.claude/skills/x/status.sh` covers that script with any arguments, and
        // not every other `bash`.
        if runs_given_code(&literal)
            && let Some(Some(script)) = self.args.first()
            && !script.starts_with('-')
            && vetted(script)
        {
            return Some(vec![self.name.clone(), script.clone()]);
        }
        // Any other interpreter is remembered whole, and a harmless word has no
        // subcommands: the word after `echo` or `printf` is text, which has no place in
        // a prompt label.
        if runs_given_code(&literal) || HARMLESS.contains(&self.name.as_str()) {
            return Some(vec![self.name.clone()]);
        }
        match self.args.first() {
            None => Some(vec![self.name.clone()]),
            Some(None) if has_subcommands(&self.name) => None,
            Some(Some(word)) if looks_like_subcommand(word) => {
                Some(vec![self.name.clone(), word.clone()])
            }
            Some(_) => Some(vec![self.name.clone()]),
        }
    }
}

/// True for a script file the model cannot have written or changed: an existing regular
/// file, named by an absolute path or one under `~/`, that lies outside every directory
/// the session was launched with. Those directories are the only ones commands can write
/// without asking. False when nothing is confined, since then every file is writable.
fn is_vetted_script(script: &str) -> bool {
    let Some(confinement) = codex_protocol::cwd_confinement::active() else {
        return false;
    };
    let roots: Vec<std::path::PathBuf> = confinement
        .roots()
        .iter()
        .map(|root| root.as_path().to_path_buf())
        .collect();
    is_script_outside(
        script,
        &roots,
        std::env::var_os("HOME").map(std::path::PathBuf::from),
    )
}

fn is_script_outside(
    script: &str,
    roots: &[std::path::PathBuf],
    home: Option<std::path::PathBuf>,
) -> bool {
    let path = match script.strip_prefix("~/") {
        Some(rest) => match home {
            Some(home) => home.join(rest),
            None => return false,
        },
        None => std::path::PathBuf::from(script),
    };
    // A relative path depends on where the command runs, which is inside the roots.
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return false;
    }
    let Ok(canonical) = path.canonicalize() else {
        return false;
    };
    if !canonical.is_file() {
        return false;
    }
    !roots.iter().any(|root| {
        path.starts_with(root)
            || canonical.starts_with(root)
            || root
                .canonicalize()
                .is_ok_and(|root| canonical.starts_with(root))
    })
}

fn looks_like_subcommand(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with('-')
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// True when `script` names one of [`EXEC_VARIABLE_MENTIONS`].
///
/// This is a text match, not a parse, on purpose: what matters is that the script knows
/// the name, because the constructs that write such a variable are more than any list to
/// check (`path=(...)`, `for PATH in ...; do`, `read PATH`, `printf -v PATH`,
/// `export "PATH=..."`, `declare -n p=PATH`, ...), and a name that is only read costs
/// nothing but a prompt. A name counts between characters that cannot stand in a word
/// around it, so `PYTHONPATH` and `LD_LIBRARY_PATH` are names of their own and a path
/// component (`src/path/file`, `os.path`) is data.
fn names_an_exec_variable(script: &str) -> bool {
    let bytes = script.as_bytes();
    // `-` and `.` belong to a word here: `--path`, `-path` and `os.path` name a file.
    let joins = |letter: Option<&u8>| {
        letter.is_some_and(|letter| {
            letter.is_ascii_alphanumeric() || matches!(letter, b'_' | b'-' | b'/' | b'.')
        })
    };
    EXEC_VARIABLE_MENTIONS.iter().any(|name| {
        script.match_indices(name).any(|(start, matched)| {
            !joins(start.checked_sub(1).and_then(|i| bytes.get(i)))
                && !joins(bytes.get(start + matched.len()))
        })
    })
}

/// The text a node was written as, or empty when it is not text.
fn node_text(node: Node<'_>, script: &str) -> String {
    node.utf8_text(script.as_bytes())
        .unwrap_or_default()
        .to_string()
}

/// True when the script writes or clears one of the AWS account variables somewhere other
/// than in front of a command, where [`Invocation::account`] reads it. Those forms have no
/// `variable_assignment` node to check: `export "AWS_PROFILE=prod"` and
/// `declare -x "AWS_PROFILE=prod"` are strings, `read AWS_PROFILE` and
/// `for AWS_PROFILE in prod` name the variable in a plain word or a `variable_name`, and
/// `unset AWS_PROFILE` takes it away. Each changes the account of an `aws` that follows, so
/// such a script is remembered word for word.
fn aws_account_is_written(root: Node<'_>, script: &str) -> bool {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let writes_one = match node.kind() {
            "variable_name" => {
                AWS_VARIABLES.contains(&node_text(node, script).as_str())
                    && !is_read_or_assigned(node, script)
            }
            "command" => builtin_names_one(node, script),
            // A quoted assignment, and a search pattern that cannot be told from one.
            // In what a program is given (`env AWS_PROFILE=dev aws ...`) the account is read
            // from the word itself, so it is not a write hidden in the script.
            "word" | "string" | "string_content" | "raw_string" | "concatenation" => {
                sets_one(node, script) && !a_program_is_given_it(node)
            }
            _ => false,
        };
        if writes_one {
            return true;
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            stack.push(child);
        }
    }
    false
}

/// Whether a `variable_name` is one that is only read (`echo $AWS_PROFILE`) or the name of
/// an assignment, which is judged where the assignment is read. `${AWS_PROFILE=x}` writes,
/// so it counts as a write.
fn is_read_or_assigned(name: Node<'_>, script: &str) -> bool {
    let Some(parent) = name.parent() else {
        return false;
    };
    match parent.kind() {
        "simple_expansion" | "variable_assignment" => true,
        "expansion" => !node_text(parent, script).contains('='),
        _ => false,
    }
}

/// True when the node is one of the words a program is given, where `NAME=value` belongs to
/// that program (`env AWS_PROFILE=dev aws ...`) instead of being written for the rest of
/// the script. A declaration (`export`, `declare`) and a loop are writes, not arguments.
fn a_program_is_given_it(node: Node<'_>) -> bool {
    let mut current = node.parent();
    while let Some(parent) = current {
        match parent.kind() {
            "command" => return true,
            "declaration_command" | "unset_command" | "variable_assignment" | "for_statement" => {
                return false;
            }
            _ => current = parent.parent(),
        }
    }
    false
}

/// True when a builtin that works on the variables named in its arguments is given one of
/// the AWS ones: `read AWS_PROFILE`, `printf -v AWS_PROFILE ...`, `mapfile AWS_PROFILE`.
fn builtin_names_one(command: Node<'_>, script: &str) -> bool {
    let Some(name) = command.child_by_field_name("name") else {
        return false;
    };
    let written = node_text(name, script);
    let program = std::path::Path::new(&written)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(&written);
    if !VARIABLE_BUILTINS.contains(&program) {
        return false;
    }
    let mut cursor = command.walk();
    command
        .named_children(&mut cursor)
        .filter(|child| child.kind() != "command_name")
        .any(|child| {
            node_text(child, script)
                .split_whitespace()
                .any(|word| AWS_VARIABLES.contains(&word.trim_matches(['"', '\''])))
        })
}

/// True when a literal word sets one of the AWS account variables, as it is written or as
/// the shell reads it: `export "AWS_PROFILE=prod"`, `declare -x "AWS_PROFILE=$P"`.
fn sets_one(node: Node<'_>, script: &str) -> bool {
    sets_an_aws_variable(&node_text(node, script))
        || parse_literal_shell_word(node, script).is_some_and(|word| sets_an_aws_variable(&word))
}

/// True when `text` contains `NAME=` for one of the AWS account variables, where `NAME` is
/// a whole word. A pattern that merely looks the same (`grep 'AWS_PROFILE=' file`) cannot be
/// told from an assignment by reading, and guessing wrong remembers the wrong account.
fn sets_an_aws_variable(text: &str) -> bool {
    AWS_VARIABLES.iter().any(|name| {
        text.match_indices(*name).any(|(at, found)| {
            text[at + found.len()..].starts_with('=')
                && !text[..at].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        })
    })
}

/// Every program `script` runs, or `None` when that cannot be told for certain.
fn script_invocations(script: &str) -> Option<Vec<Invocation>> {
    // A script that knows the name of a variable that says what runs is not read through:
    // any of its words could mean something else by the time it runs.
    if names_an_exec_variable(script) {
        return None;
    }
    let tree = try_parse_shell(script)?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    // An account variable written somewhere other than in front of a command changes the
    // account of what follows without leaving a node that can be read.
    if aws_account_is_written(root, script) {
        return None;
    }
    let mut invocations = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "command" => invocations.push((node.start_byte(), invocation(node, script)?)),
            // A function gives a name a new meaning for the rest of the script.
            "function_definition" => return None,
            "file_redirect" => {
                if !redirect_target_is_plain(node, script) {
                    return None;
                }
            }
            "variable_assignment" => {
                let name = node
                    .child_by_field_name("name")
                    .and_then(|name| name.utf8_text(script.as_bytes()).ok())?;
                if EXEC_VARIABLES.contains(&name) || name.starts_with("DYLD_") {
                    return None;
                }
                // `export AWS_PROFILE=prod; aws ...` changes the account of what follows.
                let on_a_command = node.parent().is_some_and(|parent| parent.kind() == "command");
                if !on_a_command
                    && ACCOUNT_OPTIONS
                        .iter()
                        .any(|(_, _, variables)| variables.contains(&name))
                {
                    return None;
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            stack.push(child);
        }
    }
    invocations.sort_by_key(|(start, _)| *start);
    Some(
        invocations
            .into_iter()
            .map(|(_, invocation)| invocation)
            .collect(),
    )
}

fn invocation(command: Node<'_>, script: &str) -> Option<Invocation> {
    let mut name = None;
    let mut args = Vec::new();
    let mut assignments = Vec::new();
    let mut cursor = command.walk();
    for child in command.named_children(&mut cursor) {
        match child.kind() {
            "command_name" => name = Some(program_word(child.named_child(0)?, script)?),
            "variable_assignment" => {
                let variable = child
                    .child_by_field_name("name")
                    .and_then(|name| name.utf8_text(script.as_bytes()).ok())?;
                let value = match child.child_by_field_name("value") {
                    Some(value) => parse_literal_shell_word(value, script),
                    None => Some(String::new()),
                };
                assignments.push((variable.to_string(), value));
            }
            // Checked where the walk meets them.
            "file_redirect" | "heredoc_redirect" | "herestring_redirect" => {}
            // A path under the home directory counts as written out, as for the program.
            _ if name.is_some() => args.push(
                parse_literal_shell_word(child, script).or_else(|| {
                    program_word(child, script).filter(|word| word.starts_with("~/"))
                }),
            ),
            _ => return None,
        }
    }
    Some(Invocation {
        name: name?,
        args,
        assignments,
    })
}

/// The program as written, when the shell runs exactly that: a plain or quoted word,
/// or a path under the home directory (`~/bin/tool`).
fn program_word(node: Node<'_>, script: &str) -> Option<String> {
    if node.kind() == "word" {
        let word = node.utf8_text(script.as_bytes()).ok()?;
        let mut cursor = node.walk();
        let plain = node.named_children(&mut cursor).next().is_none()
            && !word.starts_with('=')
            && !word.contains(['{', '}', '*', '?', '[', ']', '\\', '^', '#', '$', '`'])
            && match word.strip_prefix("~/") {
                Some(rest) => !rest.contains('~'),
                None => !word.contains('~'),
            };
        return (plain && !word.is_empty()).then(|| word.to_string());
    }
    parse_literal_shell_word(node, script).filter(|word| !word.is_empty())
}

/// A redirect to a file or descriptor that is written out in the script. Bash opens a
/// connection for `/dev/tcp/host/port`, and a computed target could name one.
fn redirect_target_is_plain(redirect: Node<'_>, script: &str) -> bool {
    let mut cursor = redirect.walk();
    redirect
        .named_children(&mut cursor)
        .filter(|child| child.kind() != "file_descriptor")
        .all(|child| {
            parse_literal_shell_word(child, script)
                .is_some_and(|target| !target.contains("/dev/tcp") && !target.contains("/dev/udp"))
        })
}

#[cfg(test)]
#[path = "session_scope_tests.rs"]
mod tests;
