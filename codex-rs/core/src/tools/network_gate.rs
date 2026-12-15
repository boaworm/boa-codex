//! boa-codex: commands that need the network are asked about, one command at a
//! time. Confined commands have no network of their own (see
//! `codex_protocol::cwd_confinement`); an approved command gets it for that run.
//!
//! Recognising a command by name is a courtesy, not the lock: anything this
//! misses simply fails to connect and the model has to ask for the network.

use codex_protocol::models::AdditionalPermissionProfile;
use codex_protocol::models::FileSystemPermissions;
use codex_protocol::models::NetworkPermissions;
use codex_shell_command::bash::UNKNOWN_WORD;
use codex_shell_command::bash::parse_shell_script_calls;
use codex_shell_command::bash::shell_script_of_command;
use codex_shell_command::shell_detect::ShellType;
use codex_shell_command::shell_detect::detect_shell_type;
use codex_utils_absolute_path::AbsolutePathBuf;
use std::collections::HashMap;
use std::path::Path;

/// Why a command needs the network, and how often the user must say yes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NetworkGate {
    /// What the code matches on, such as `git push`: the program without its directory,
    /// so `/usr/bin/git push` is judged as `git push`. [`Self::shown`] puts the directory
    /// back for the prompt.
    pub(crate) label: String,
    /// The program as the command writes it: `git`, or `/usr/bin/git`. Only the prompt
    /// text uses it; every match is on [`Self::label`].
    written: String,
    /// True for commands that change a remote or pull its changes in: the user
    /// is asked every time and cannot answer "yes, always".
    pub(crate) every_time: bool,
    /// The program this gate was raised for, without its directory: `git` for `git fetch`,
    /// `python3` for `python3 -m pip install`. A network approval that is remembered for the
    /// session goes with this program alone, not with every tool of the command line
    /// (`git fetch origin && python3 scripts/gen.py`). `None` when it cannot be told.
    pub(crate) program: Option<String>,
}

impl NetworkGate {
    /// What the prompt calls the command: `label` with the program spelled the way the
    /// command spells it, so a program named by a path is not shown as a bare name.
    pub(crate) fn shown(&self) -> String {
        match self.label.split_once(' ') {
            Some((_, rest)) => format!("{} {rest}", self.written),
            None => self.written.clone(),
        }
    }

    pub(crate) fn reason(&self) -> String {
        // boa-codex: point at the broker, which needs neither the network nor credentials
        // in the sandbox. The shell path keeps working as before.
        let shown = self.shown();
        if self.has_git_remote_equivalent() {
            return format!(
                "Needs network access: {shown}. The git_remote tool does this without extra permissions.",
            );
        }
        format!("Needs network access: {shown}")
    }

    /// Whether the `git_remote` tool can do what the command is for: fetch, pull (a
    /// fetch and a local merge) or push.
    pub(crate) fn has_git_remote_equivalent(&self) -> bool {
        matches!(self.label.as_str(), "git fetch" | "git pull" | "git push")
    }

    /// Whether the command may log in over ssh.
    fn uses_ssh(&self) -> bool {
        self.label
            .split_whitespace()
            .next()
            .is_some_and(|program| SSH_PROGRAMS.contains(&program))
    }

    /// Whether the command downloads into cargo's caches.
    fn uses_cargo_caches(&self) -> bool {
        self.label.split_whitespace().next() == Some("cargo")
    }
}

/// Programs that can log in over ssh.
const SSH_PROGRAMS: &[&str] = &["git", "ssh", "scp", "sftp", "rsync"];

/// What a command that logs in over ssh may read besides the network: the user's ssh
/// config and known hosts, and the socket of the ssh-agent, which signs the login without
/// handing over the key. Never `~/.ssh` as a whole: the private keys are there.
pub(crate) fn ssh_login_grants() -> Option<FileSystemPermissions> {
    if !cfg!(unix) {
        return None;
    }
    let existing = |path: std::path::PathBuf| {
        path.exists()
            .then(|| AbsolutePathBuf::from_absolute_path(path).ok())
            .flatten()
    };
    let reads: Vec<AbsolutePathBuf> = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .map(|home| {
            ["config", "known_hosts", "known_hosts2"]
                .iter()
                .filter_map(|name| existing(home.join(".ssh").join(name)))
                .collect()
        })
        .unwrap_or_default();
    // Connecting to a socket takes write access to it.
    let writes: Vec<AbsolutePathBuf> = std::env::var_os("SSH_AUTH_SOCK")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .and_then(existing)
        .into_iter()
        .collect();
    if reads.is_empty() && writes.is_empty() {
        return None;
    }
    Some(FileSystemPermissions::from_read_write_roots(
        Some(reads),
        Some(writes),
    ))
}

/// Write access to cargo's download caches, for a cargo command that fetches. Nothing
/// else gets it: what is unpacked there is built and run by later, unsandboxed builds.
fn cargo_cache_grants() -> Option<FileSystemPermissions> {
    let writes = codex_protocol::cwd_confinement::cargo_cache_write_roots();
    (!writes.is_empty())
        .then(|| FileSystemPermissions::from_read_write_roots(/*read*/ None, Some(writes)))
}

/// File grants that go with one approved network command and are never remembered for
/// the session.
pub(crate) fn run_only_grants() -> Vec<FileSystemPermissions> {
    ssh_login_grants()
        .into_iter()
        .chain(cargo_cache_grants())
        .collect()
}

/// The permission an approved network command runs with.
pub(crate) fn network_permission(gate: &NetworkGate) -> AdditionalPermissionProfile {
    let file_system = if gate.uses_ssh() {
        ssh_login_grants()
    } else if gate.uses_cargo_caches() {
        cargo_cache_grants()
    } else {
        None
    };
    AdditionalPermissionProfile {
        network: Some(NetworkPermissions {
            enabled: Some(true),
        }),
        file_system,
        ..Default::default()
    }
}

/// Programs that use the network whatever they are asked to do. The list is shared with the
/// approval memory (`codex_shell_command::exact_scope`), which reads a command to tell
/// whether it reaches out; the two must not drift apart.
const ALWAYS_ONLINE: &[&str] = codex_shell_command::exact_scope::NETWORK_PROGRAMS;

/// Programs that only use the network for some subcommands.
const ONLINE_SUBCOMMANDS: &[(&str, &[&str])] = &[
    (
        "npm",
        &[
            "install", "i", "ci", "add", "update", "up", "upgrade", "publish", "audit", "outdated",
            "view", "info", "search", "create", "login", "exec", "x",
        ],
    ),
    (
        "pnpm",
        &[
            "install", "i", "add", "update", "up", "upgrade", "publish", "audit", "outdated",
            "view", "info", "search", "create", "dlx", "fetch", "login",
        ],
    ),
    (
        "yarn",
        &[
            "install", "add", "up", "upgrade", "publish", "audit", "outdated", "info", "create",
            "dlx", "login",
        ],
    ),
    (
        "bun",
        &[
            "install", "i", "add", "update", "upgrade", "publish", "outdated", "create", "x",
        ],
    ),
    ("pip", &["install", "download", "index", "search"]),
    (
        "uv",
        &["sync", "add", "lock", "pip", "tool", "python", "run"],
    ),
    (
        "cargo",
        &[
            "install", "fetch", "update", "add", "search", "publish", "login", "info",
        ],
    ),
    ("go", &["get", "install", "mod"]),
    ("docker", &["pull", "push", "login", "search"]),
    ("podman", &["pull", "push", "login", "search"]),
    ("gem", &["install", "update", "fetch", "push", "search"]),
    ("bundle", &["install", "update", "outdated"]),
    (
        "composer",
        &["install", "update", "require", "create-project"],
    ),
];

/// Git subcommands that change a remote or merge its changes in.
const GIT_EVERY_TIME: &[&str] = &["push", "pull", "send-pack"];

/// Other git subcommands that talk to a remote. `submodule` and `lfs` are judged by what
/// they are asked to do, see `git_gate`.
const GIT_ONLINE: &[&str] = &["fetch", "ls-remote", "clone"];

/// `git lfs` subcommands that change the remote.
const GIT_LFS_EVERY_TIME: &[&str] = &["push", "prune"];

/// Programs that run another program, which is the one that counts. `timeout` runs what it
/// is given after a duration, and is named `gtimeout` where the GNU coreutils are not the
/// system ones.
const WRAPPERS: &[&str] = &[
    "env", "sudo", "command", "time", "timeout", "gtimeout", "nohup", "exec", "nice", "builtin",
    // Shell keywords in front of a command, when a script is split roughly.
    "if", "then", "elif", "else", "while", "until", "do", "!",
];

/// Per wrapper: the options that are followed by a value of their own, so the word after
/// one names a thing rather than a program: `sudo -u u curl x` runs `curl`, and the `u` is
/// the user it runs as. An option that takes no value is not here, and the word after it
/// is the program: `sudo -s curl x`, `env -i curl x`. A wrapper that is not listed has no
/// such options.
const WRAPPER_VALUE_OPTIONS: &[(&str, &[&str])] = &[
    (
        "sudo",
        &[
            "-u",
            "-g",
            "-h",
            "-p",
            "-C",
            "-D",
            "-R",
            "-T",
            "-r",
            "--user",
            "--group",
            "--host",
            "--prompt",
            "--close-from",
            "--chdir",
            "--chroot",
            "--command-timeout",
            "--role",
        ],
    ),
    (
        "env",
        &[
            "-u",
            "-s",
            "-S",
            "-v",
            "-P",
            "-a",
            "--unset",
            "--split-string",
            "--set",
            "--var",
            "--path",
            "--chdir",
        ],
    ),
    ("timeout", &["-k", "-s", "--kill-after", "--signal"]),
    ("gtimeout", &["-k", "-s", "--kill-after", "--signal"]),
    ("nice", &["-n", "--adjustment"]),
];

/// True for an option of `wrapper` that is followed by a value of its own.
fn option_takes_a_value(wrapper: &str, option: &str) -> bool {
    WRAPPER_VALUE_OPTIONS
        .iter()
        .find(|(program, _)| *program == wrapper)
        .is_some_and(|(_, options)| options.contains(&option))
}

/// The gate for `command`: the strictest one among the programs it runs.
pub(crate) fn classify(command: &[String]) -> Option<NetworkGate> {
    let mut found: Option<NetworkGate> = None;
    for simple in simple_commands(command) {
        let Some(gate) = gate_for(&simple, 0) else {
            continue;
        };
        // The program whose subcommand raised the gate: the only tool a remembered network
        // approval may go with.
        let gate = NetworkGate {
            program: program_of(&simple).map(str::to_string),
            ..gate
        };
        if gate.every_time {
            return Some(gate);
        }
        found.get_or_insert(gate);
    }
    found
}

/// The program `words` runs: the first word that is neither a `NAME=value` nor an option of
/// a wrapper, without its directory.
fn program_of(words: &[String]) -> Option<&str> {
    Some(program_name(effective(words)?.first()?))
}

/// The words that say what runs: leading `NAME=value` words and the arguments of wrapper
/// programs left off — their options, the value of an option that takes one (`sudo -u u
/// curl x` runs `curl`), and a number, which names no program (`timeout 5 wget x`,
/// `nice -n 5 wget x`).
fn effective(mut words: &[String]) -> Option<&[String]> {
    loop {
        let (first, rest) = words.split_first()?;
        if is_assignment(first) {
            words = rest;
            continue;
        }
        let wrapper = program_name(first);
        if !WRAPPERS.contains(&wrapper) {
            break;
        }
        words = rest;
        while let Some((word, following)) = words.split_first() {
            if word.starts_with('-') && !word.contains('=') && option_takes_a_value(wrapper, word) {
                // The option is followed by its value, which belongs to the wrapper and is
                // no program either.
                words = following.split_first().map_or(following, |(_, rest)| rest);
            } else if word.starts_with('-') || is_assignment(word) || names_no_program(word) {
                words = following;
            } else {
                break;
            }
        }
    }
    Some(words)
}

/// True for a word that cannot name a program: a number, which is what `timeout 5 wget x`
/// and `nice -n 5 wget x` are given before the program they run, and the word that stands
/// for one that is only known when the command runs (`env "$VAR=1" wget x`). Skipping such
/// a word can only name a program later in the line, never earlier, which is the safe way
/// to be wrong: it costs a prompt at most.
fn names_no_program(word: &str) -> bool {
    word == UNKNOWN_WORD || word.starts_with(|c: char| c.is_ascii_digit())
}

/// The commands to judge: every command the script runs, read from its parse tree.
fn simple_commands(command: &[String]) -> Vec<Vec<String>> {
    match shell_script_of_command(command) {
        Some(script) => script_commands(script),
        // Nothing here is a shell script: the words are the command.
        None => split_words(&command.join(" ")),
    }
}

/// What a script runs: the commands in its parse tree, or, when the grammar cannot read it
/// at all, the words cut out of its text. Unparseable scripts stay cautious — cutting words
/// out of text over-matches (a quoted `git push` in an `echo`), and the cost of
/// over-matching is one prompt.
fn script_commands(script: &str) -> Vec<Vec<String>> {
    match parse_shell_script_calls(script) {
        Some(calls) => {
            // A script that runs inside the script and does not parse is still run: the
            // body of a heredoc handed to `sh`, or a `bash -c` that does not parse.
            let mut commands = calls.commands;
            commands.extend(
                calls
                    .unreadable_scripts
                    .iter()
                    .flat_map(|inner| rough_split(inner)),
            );
            commands
        }
        None => rough_split(script),
    }
}

/// Cuts a script that could not be parsed into words per command, after taking out the
/// heredoc bodies the shell never runs: every word of a file being written used to look
/// like a program, because `host` at the start of a piece is one of the names on the list.
fn rough_split(script: &str) -> Vec<Vec<String>> {
    let (runs, bodies_read_by_a_shell) = without_heredoc_bodies(script);
    std::iter::once(runs)
        .chain(bodies_read_by_a_shell)
        .flat_map(|text| split_words(&text))
        .collect()
}

/// The words of shell text, cut at the characters that end a command. Only for text the
/// grammar could not read; see [`script_commands`].
fn split_words(text: &str) -> Vec<Vec<String>> {
    text.split([';', '&', '|', '(', ')', '{', '}', '`', '\n', '<', '>'])
        .map(|part| {
            part.split_whitespace()
                .map(|word| word.trim_matches(['\'', '"', '$']).to_string())
                .filter(|word| !word.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|words| !words.is_empty())
        .collect()
}

/// The script with its heredoc bodies taken out, and the bodies that a shell reads, which
/// are scripts of their own (`cat <<EOF | sh`). Nothing is taken out when a heredoc is
/// never closed: the text after an unterminated `<<DELIM` cannot be told from a body, and
/// dropping commands is the one mistake not to make.
fn without_heredoc_bodies(script: &str) -> (String, Vec<String>) {
    let mut runs: Vec<&str> = Vec::new();
    let mut bodies: Vec<String> = Vec::new();
    // The heredocs the lines so far have opened and not closed, and the body being read.
    let mut open: Vec<String> = Vec::new();
    let mut body: Vec<&str> = Vec::new();
    let mut body_runs = false;
    for line in script.lines() {
        if !open.is_empty() {
            if line.trim() == open[0] {
                open.remove(0);
                if body_runs {
                    bodies.push(body.join("\n"));
                }
                body.clear();
            } else {
                body.push(line);
            }
            continue;
        }
        let delimiters = heredoc_delimiters(line);
        if !delimiters.is_empty() {
            open = delimiters;
            body_runs = script_line_runs_a_shell(line);
        }
        // The line that opens a heredoc still runs: `cat > file <<'EOF'` is a command.
        runs.push(line);
    }
    if !open.is_empty() {
        return (script.to_string(), Vec::new());
    }
    (runs.join("\n"), bodies)
}

/// The delimiters of the heredocs one line opens: `<<'EOF'`, `<<-EOF`, `<< "EOF"`. Quoted
/// text and comments are not shell, so a `<<` inside them opens nothing, and `<<<` and
/// `1<<2` are not heredocs either. Only for text the grammar could not read.
fn heredoc_delimiters(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut delimiters = Vec::new();
    let mut index = 0;
    let mut quote: Option<char> = None;
    while index < chars.len() {
        let current = chars[index];
        if let Some(marker) = quote {
            if marker == '"' && current == '\\' {
                index += 2;
                continue;
            }
            if current == marker {
                quote = None;
            }
            index += 1;
            continue;
        }
        // An unquoted `#` at the start of a word begins a comment, and what follows it is
        // not shell.
        if current == '#' && (index == 0 || chars[index - 1].is_whitespace()) {
            break;
        }
        if current == '\'' || current == '"' {
            quote = Some(current);
            index += 1;
            continue;
        }
        if current == '<' && chars.get(index + 1) == Some(&'<') {
            index += 2;
            // `<<<` is a herestring: one word of text, no body.
            if chars.get(index) == Some(&'<') {
                index += 1;
                continue;
            }
            while matches!(chars.get(index), Some('-') | Some(' ')) {
                index += 1;
            }
            let marker = chars
                .get(index)
                .copied()
                .filter(|c| *c == '\'' || *c == '"');
            index += usize::from(marker.is_some());
            let start = index;
            while chars
                .get(index)
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '.')
            {
                index += 1;
            }
            let delimiter: String = chars[start..index].iter().collect();
            if chars.get(index) == marker.as_ref() {
                index += 1;
            }
            // A delimiter is a word the shell can close on its own line: names start with a
            // letter or `_`, so `$((1 << 2))` and `x=1<<2` open nothing.
            if delimiter.is_empty() || delimiter.starts_with(|c: char| c.is_ascii_digit()) {
                continue;
            }
            delimiters.push(delimiter);
        } else {
            index += 1;
        }
    }
    delimiters
}

/// True when one word of a line names a shell, which is what reads the heredoc of the line
/// (`sh <<EOF`, `cat <<EOF | sh`). The words are the rough ones, because this is only
/// reached for text the grammar could not read.
fn script_line_runs_a_shell(line: &str) -> bool {
    split_words(line).iter().flatten().any(|word| {
        matches!(
            detect_shell_type(Path::new(word)),
            Some(ShellType::Bash) | Some(ShellType::Sh) | Some(ShellType::Zsh)
        )
    })
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

fn gate_for(words: &[String], depth: usize) -> Option<NetworkGate> {
    // Leading `VAR=value` words and wrapper programs (and their options).
    let words = effective(words)?;
    // `written` is the program the way the command writes it, which is what the prompt
    // has to say; `program` is the same without its directory, which is what is matched.
    let (written, args) = words.split_first()?;
    let program = program_name(written);
    // `python -m pip install ...` is `pip install ...`.
    if program.starts_with("python")
        && let [flag, module, rest @ ..] = args
        && flag == "-m"
        && matches!(module.as_str(), "pip" | "pip3")
    {
        return subcommand_gate("pip", "pip", rest);
    }
    match program {
        "git" => git_gate(args, depth, written),
        "rustup" => rustup_gate(args, written),
        "yarn" if first_word(args).is_none() => Some(standard("yarn", written)),
        _ if ALWAYS_ONLINE.contains(&program) => Some(standard(program, written)),
        "pip3" => subcommand_gate("pip", program, args),
        _ => subcommand_gate(program, written, args),
    }
}

/// `program` is the matched name, `written` the same program as the command names it.
fn subcommand_gate(program: &str, written: &str, args: &[String]) -> Option<NetworkGate> {
    let (_, subcommands) = ONLINE_SUBCOMMANDS
        .iter()
        .find(|(name, _)| *name == program)?;
    let subcommand = first_word(args)?;
    subcommands
        .contains(&subcommand)
        .then(|| standard(&format!("{program} {subcommand}"), written))
}

/// boa-codex: the `rustup` subcommands that download: installing or updating a toolchain,
/// adding a component or a target, updating rustup itself, and checking for updates. Some of
/// them are two words deep (`rustup toolchain install`), which `ONLINE_SUBCOMMANDS` cannot
/// say. Everything else (`rustup show`, `rustup default 1.100`, `rustup run`) works offline,
/// or fails to connect and the model asks, as any program this list does not know.
fn rustup_gate(args: &[String], written: &str) -> Option<NetworkGate> {
    let mut words = args
        .iter()
        .map(String::as_str)
        .filter(|word| !word.starts_with('-') && !word.starts_with('+'));
    let subcommand = words.next()?;
    let label = match subcommand {
        "update" | "upgrade" | "install" | "check" => format!("rustup {subcommand}"),
        "toolchain" | "component" | "target" | "self" => {
            let action = words.next()?;
            let online = match subcommand {
                "toolchain" => matches!(action, "install" | "add" | "update"),
                "component" | "target" => matches!(action, "add" | "install"),
                _ => matches!(action, "update" | "upgrade"),
            };
            if !online {
                return None;
            }
            format!("rustup {subcommand} {action}")
        }
        _ => return None,
    };
    Some(standard(&label, written))
}

/// The `git` gate: `written` is the program word, `args` what follows it.
fn git_gate(args: &[String], depth: usize, written: &str) -> Option<NetworkGate> {
    let mut aliases: HashMap<&str, &str> = HashMap::new();
    let mut args = args.iter();
    let mut subcommand = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-c" => {
                if let Some((name, value)) = args.next().and_then(|pair| pair.split_once('='))
                    && let Some(name) = name.strip_prefix("alias.")
                {
                    aliases.insert(name, value);
                }
            }
            "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
            | "--super-prefix" | "--exec-path" => {
                args.next();
            }
            other if other.starts_with('-') => {}
            other => {
                subcommand = Some((other, args.by_ref().cloned().collect::<Vec<_>>()));
                break;
            }
        }
    }
    let (mut name, rest) = subcommand?;
    // `git -c alias.x=push x`: judge what the alias runs.
    if let Some(&value) = aliases.get(name)
        && depth < 4
    {
        if let Some(script) = value.strip_prefix('!') {
            // What the alias runs is a script: read it the way every other script is read.
            return script_commands(script)
                .iter()
                .find_map(|words| gate_for(words, depth + 1));
        }
        name = value.split_whitespace().next()?;
    }
    let every_time = |label: String| NetworkGate {
        label,
        written: written.to_string(),
        every_time: true,
        program: None,
    };
    if GIT_EVERY_TIME.contains(&name) {
        Some(every_time(format!("git {name}")))
    } else if name == "lfs" {
        // `git lfs push` uploads; the rest (`fetch`, `pull`, `install`, ...) only downloads.
        match first_word(&rest) {
            Some(action) if GIT_LFS_EVERY_TIME.contains(&action) => {
                Some(every_time(format!("git lfs {action}")))
            }
            _ => Some(standard("git lfs", written)),
        }
    } else if name == "submodule" {
        // `git submodule foreach <command>` runs that command in every submodule: it is
        // the command that counts. Whatever cannot be read as one asks every time.
        match rest.iter().position(|arg| arg == "foreach") {
            Some(position) if depth < 4 => {
                let script = rest[position + 1..]
                    .iter()
                    .filter(|arg| !arg.starts_with('-'))
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ");
                let inner = script_commands(&script)
                    .iter()
                    .filter_map(|words| gate_for(words, depth + 1))
                    .max_by_key(|gate| gate.every_time);
                match inner {
                    Some(gate) if gate.every_time => Some(gate),
                    _ => Some(every_time("git submodule foreach".to_string())),
                }
            }
            Some(_) => Some(every_time("git submodule foreach".to_string())),
            None => Some(standard("git submodule", written)),
        }
    } else if GIT_ONLINE.contains(&name) || (name == "remote" && rest.iter().any(|a| a == "update"))
    {
        Some(standard(&format!("git {name}"), written))
    } else {
        None
    }
}

/// A gate the user can answer "yes, always" to. `label` is the matched name; `program`
/// the program word as the command writes it, which is what the prompt shows.
fn standard(label: &str, program: &str) -> NetworkGate {
    NetworkGate {
        label: label.to_string(),
        written: program.to_string(),
        every_time: false,
        // `classify` fills this in with the program the words name.
        program: None,
    }
}

/// boa-codex: what a confined command without the network prints when it tries to use it. It
/// has a resolver configuration that names a server it cannot reach, so the first thing to go
/// is the name lookup, and the error reads like a DNS fault rather than a missing permission.
const OFFLINE_FAILURE_MARKERS: &[&str] = &[
    "temporary failure in name resolution",
    "could not resolve host",
    "could not resolve hostname",
    "name or service not known",
    "failed to lookup address information",
    "failed to resolve address",
    "no address associated with hostname",
    "getaddrinfo enotfound",
    "getaddrinfo eai_again",
    "network is unreachable",
    "dns error",
];

/// The notice for a command that ran without the network, exited with an error, and printed
/// what a missing network looks like. `None` otherwise. A command that is still running is not
/// judged: some retry, and the notice comes with the exit.
pub(crate) fn offline_failure_notice(exit_code: Option<i32>, output: &str) -> Option<String> {
    if exit_code.is_none_or(|code| code == 0) {
        return None;
    }
    let output = output.to_lowercase();
    OFFLINE_FAILURE_MARKERS
        .iter()
        .any(|marker| output.contains(marker))
        .then(|| {
            "this command ran without network access: a command only has the network when it \
             is approved for it. The name lookup or connection errors in the output come from \
             that, not from a DNS fault. If it needs the network, run it again with \
             `sandbox_permissions: \"with_additional_permissions\"` and \
             `additional_permissions: {\"network\": {\"enabled\": true}}`; the user is asked."
                .to_string()
        })
}

/// The subcommand: the first word that is not an option, nor a rustup toolchain override
/// (`cargo +1.100 fetch` fetches like `cargo fetch`).
fn first_word(args: &[String]) -> Option<&str> {
    args.iter()
        .map(String::as_str)
        .find(|arg| !arg.starts_with('-') && !arg.starts_with('+'))
}

fn program_name(program: &str) -> &str {
    Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program)
}

#[cfg(test)]
#[path = "network_gate_tests.rs"]
mod tests;
