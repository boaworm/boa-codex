use super::ExecApprovalRequest;
use super::ExecPolicyCommandOrigin;
use super::ExecPolicyCommands;
use super::ExecPolicyManager;
use super::commands_for_exec_policy_for_platform;
use super::powershell_command_origin;
use crate::shell::Shell;
use crate::tools::sandboxing::ExecApprovalRequirement;
use codex_shell_command::is_dangerous_command::DangerousCommandPlatform;
use codex_shell_command::powershell::extract_powershell_command;
use codex_shell_command::powershell::parse_powershell_script_into_plain_commands;
use std::path::Path;

impl ExecPolicyManager {
    pub(crate) async fn create_exec_approval_requirement_for_shell(
        &self,
        mut request: ExecApprovalRequest<'_>,
        configured_shell: &Shell,
        command_platform: DangerousCommandPlatform,
    ) -> ExecApprovalRequirement {
        let command = request.command;
        let executable = shell_approval_command(command, configured_shell);
        if executable.len() == command.len() {
            return self
                .create_exec_approval_requirement_for_command_platform(request, command_platform)
                .await;
        }

        let mut policy_commands = if command_platform == DangerousCommandPlatform::Windows {
            match extract_powershell_command(command) {
                Some((_, script)) => {
                    let commands = parse_powershell_script_into_plain_commands(script);
                    let command_origin = commands
                        .as_ref()
                        .map_or(ExecPolicyCommandOrigin::PowerShell, |commands| {
                            powershell_command_origin(script, commands)
                        });
                    ExecPolicyCommands {
                        commands: commands.unwrap_or_else(|| vec![command.to_vec()]),
                        command_origin,
                    }
                }
                None => commands_for_exec_policy_for_platform(command, command_platform),
            }
        } else {
            commands_for_exec_policy_for_platform(command, command_platform)
        };

        // Evaluate the executable alongside its apparent commands. Inner
        // commands can add restrictions, but cannot grant the executable trust.
        policy_commands.commands.insert(0, executable.to_vec());
        request.command = executable;
        self.create_exec_approval_requirement_for_parsed_commands(
            request,
            policy_commands,
            command_platform,
        )
        .await
    }
}

fn shell_approval_command<'a>(command: &'a [String], configured_shell: &Shell) -> &'a [String] {
    let Some(executable) = command.first() else {
        return command;
    };
    let executable_path = Path::new(executable);

    let is_system_shell = executable_path
        .parent()
        .is_some_and(|parent| parent == Path::new("/bin") || parent == Path::new("/usr/bin"));

    let is_configured_shell = executable_path == configured_shell.shell_path.as_path();

    if is_configured_shell || is_system_shell {
        command
    } else {
        // An unfamiliar executable can ignore its arguments, so evaluate the
        // executable separately from any restrictions on its apparent command.
        std::slice::from_ref(executable)
    }
}

#[cfg(test)]
#[path = "executable_identity_tests.rs"]
mod tests;
