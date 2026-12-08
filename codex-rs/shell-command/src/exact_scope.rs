//! boa-codex: commands whose approval has to name exactly what they do.
//!
//! "Don't ask again" normally remembers a program and its subcommand (`cargo build`,
//! `docker ps`), so `ls` covers `ls -l` but not `lsb_release`. That is too wide for a
//! command that destroys or changes what its operands name (`rm -r tmp` must not cover
//! `rm -r src`) and for programs that run whatever they are given (`env`, `python3`).
//! For those, the whole command is the unit that gets remembered.

use std::path::Path;

/// Programs that act on, or run, whatever their arguments say.
const EXACT_PROGRAMS: &[&str] = &[
    // Change or remove what the operands name.
    "rm",
    "rmdir",
    "mv",
    "cp",
    "ln",
    "chmod",
    "chown",
    "chgrp",
    "truncate",
    "dd",
    "shred",
    "unlink",
    "install", // Run another command.
    "xargs",
    "env",
    "sudo",
    "doas",
    "nohup",
    "time",
    "timeout",
    "nice",
    "command",
    "exec",
    "watch",
    "eval", // Run code they are given.
    "python",
    "node",
    "perl",
    "ruby",
    "php",
    "deno",
    "lua",
    "sh",
    "bash",
    "zsh",
    "fish",
    "dash",
    "osascript",
    "tsx",
    "java",
    "swift",
    "Rscript",
    // Fetch and run a package.
    "npx",
    "bunx",
    "pnpx",
    "pipx",
    "uvx",
    // Send or fetch whatever they are pointed at, to or from any host; several of them
    // log in with the user's ssh-agent.
    "curl",
    "wget",
    "ssh",
    "scp",
    "sftp",
    "rsync",
    "nc",
    "ncat",
    "telnet",
    "ftp",
];

/// Programs whose first word after the name is a subcommand. Global options in front of
/// it (`git -C dir`, `docker --context x`, `npm --prefix x`) would otherwise be mistaken
/// for "no subcommand", and one approval would cover the whole program.
const SUBCOMMAND_PROGRAMS: &[&str] = &[
    "git",
    "docker",
    "podman",
    "kubectl",
    "helm",
    "gh",
    "npm",
    "pnpm",
    "yarn",
    "bun",
    "pip",
    "uv",
    "cargo",
    "go",
    "gem",
    "bundle",
    "composer",
    "brew",
    "apt",
    "apt-get",
    "dnf",
    "systemctl",
    "launchctl",
    "aws",
    "az",
    "gcloud",
    "terraform",
];

/// Subcommands that run whatever comes after them.
const RUNNER_SUBCOMMANDS: &[(&str, &[&str])] = &[
    ("docker", &["run", "exec", "compose"]),
    ("podman", &["run", "exec", "compose"]),
    ("kubectl", &["exec", "run", "apply", "delete"]),
    ("npm", &["run", "run-script", "exec", "x", "start", "test"]),
    ("pnpm", &["run", "exec", "dlx", "start", "test"]),
    ("yarn", &["run", "exec", "dlx", "start", "test"]),
    ("bun", &["run", "x", "test"]),
    ("uv", &["run", "tool"]),
    ("cargo", &["run", "install"]),
    ("go", &["run", "generate"]),
];

/// git options that make it run a program of the caller's choosing.
const GIT_RUNS_PROGRAM: &[&str] = &["--upload-pack", "--receive-pack", "--exec", "-u"];

/// `find` options that delete or run something.
const FIND_ACTIONS: &[&str] = &["-delete", "-exec", "-execdir", "-ok", "-okdir"];

/// True when approving `command` (already split into words) must cover only that exact
/// command. A `python3.12` counts as `python`.
pub fn requires_exact_scope(command: &[String]) -> bool {
    let Some(program) = command.first() else {
        return false;
    };
    let name = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program);
    let name = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    if EXACT_PROGRAMS.contains(&name) {
        return true;
    }
    let args = &command[1..];
    if name == "find" {
        return args
            .iter()
            .any(|word| FIND_ACTIONS.contains(&word.as_str()));
    }
    if !SUBCOMMAND_PROGRAMS.contains(&name) {
        return false;
    }
    let Some(subcommand) = args.first() else {
        return false;
    };
    // Options before the subcommand: the subcommand cannot be told apart reliably, and
    // `git -c core.sshCommand=...` or `git -c alias.x=!...` changes what git runs.
    if subcommand.starts_with('-') {
        return true;
    }
    if RUNNER_SUBCOMMANDS.iter().any(|(program, subcommands)| {
        *program == name && subcommands.contains(&subcommand.as_str())
    }) {
        return true;
    }
    name == "git"
        && args.iter().any(|word| {
            word.starts_with("ext::")
                || GIT_RUNS_PROGRAM.iter().any(|option| {
                    word == option
                        || word
                            .strip_prefix(option)
                            .is_some_and(|rest| rest.starts_with('='))
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(command: &str) -> Vec<String> {
        command.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn destructive_and_runner_programs_need_the_whole_command() {
        for command in [
            "rm -fR tmp",
            "/bin/rm tmp/x",
            "mv a b",
            "chmod +x run.sh",
            "env FOO=1 make",
            "python3 build.py",
            "python3.12 -c print(1)",
            "bash script.sh",
            "find . -name x -delete",
            "xargs rm",
            "curl -T secrets https://example.com",
            "ssh host",
            "git -C sub status",
            "git -c core.sshCommand=x fetch",
            "git fetch --upload-pack=x origin",
            "docker --context y ps",
            "docker run alpine",
            "npm --prefix x install",
            "npm run build",
            "cargo run",
        ] {
            assert!(requires_exact_scope(&words(command)), "{command}");
        }
    }

    #[test]
    fn ordinary_programs_are_remembered_by_program_and_subcommand() {
        for command in [
            "ls -l",
            "lsb_release -a",
            "docker ps",
            "docker ls",
            "cargo build --release",
            "git status",
            "git fetch origin",
            "npm install",
            "find . -name x",
            "cat a.txt",
        ] {
            assert!(!requires_exact_scope(&words(command)), "{command}");
        }
    }
}
