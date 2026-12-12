//! boa-codex: commands that need the network are asked about, one command at a
//! time. Confined commands have no network of their own (see
//! `codex_protocol::cwd_confinement`); an approved command gets it for that run.
//!
//! Recognising a command by name is a courtesy, not the lock: anything this
//! misses simply fails to connect and the model has to ask for the network.

use codex_protocol::models::AdditionalPermissionProfile;
use codex_protocol::models::FileSystemPermissions;
use codex_protocol::models::NetworkPermissions;
use codex_shell_command::bash::extract_bash_command;
use codex_shell_command::bash::parse_shell_lc_plain_commands;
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

/// Programs that run another program, which is the one that counts.
const WRAPPERS: &[&str] = &[
    "env", "sudo", "command", "time", "nohup", "exec", "nice", "builtin",
    // Shell keywords in front of a command, when a script is split roughly.
    "if", "then", "elif", "else", "while", "until", "do", "!",
];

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

/// The words that say what runs: leading `NAME=value` words and the options of wrapper
/// programs left off.
fn effective(mut words: &[String]) -> Option<&[String]> {
    loop {
        let (first, rest) = words.split_first()?;
        if is_assignment(first) {
            words = rest;
        } else if WRAPPERS.contains(&program_name(first)) {
            words = rest;
            while let Some((word, rest)) = words.split_first() {
                if word.starts_with('-') || is_assignment(word) {
                    words = rest;
                } else {
                    break;
                }
            }
        } else {
            break;
        }
    }
    Some(words)
}

fn simple_commands(command: &[String]) -> Vec<Vec<String>> {
    if let Some(commands) = parse_shell_lc_plain_commands(command) {
        return commands;
    }
    match extract_bash_command(command) {
        Some((_, script)) => rough_split(script),
        None => rough_split(&command.join(" ")),
    }
}

/// Splits a script that could not be parsed into words per command. It can
/// over-match (a quoted `git push` in an `echo`), which only costs a prompt.
fn rough_split(script: &str) -> Vec<Vec<String>> {
    script
        .split([';', '&', '|', '(', ')', '{', '}', '`', '\n', '<', '>'])
        .map(|part| {
            part.split_whitespace()
                .map(|word| word.trim_matches(['\'', '"', '$']).to_string())
                .filter(|word| !word.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|words| !words.is_empty())
        .collect()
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
            return rough_split(script)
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
                let inner = rough_split(&script)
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

fn first_word(args: &[String]) -> Option<&str> {
    args.iter()
        .map(String::as_str)
        .find(|arg| !arg.starts_with('-'))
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
