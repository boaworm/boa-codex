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
    "rm", "rmdir", "mv", "cp", "ln", "chmod", "chown", "chgrp", "truncate", "dd", "shred", "unlink",
    "install", // Run another command.
    "xargs", "env", "sudo", "doas", "nohup", "time", "timeout", "nice", "command", "exec", "watch",
    "eval", // Run code they are given.
    "python", "node", "perl", "ruby", "php", "deno", "lua", "sh", "bash", "zsh", "fish", "dash",
];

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
    EXACT_PROGRAMS.contains(&name)
        || (name == "find"
            && command
                .iter()
                .any(|word| FIND_ACTIONS.contains(&word.as_str())))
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
            "find . -name x",
            "cat a.txt",
        ] {
            assert!(!requires_exact_scope(&words(command)), "{command}");
        }
    }
}
