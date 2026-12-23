//! Command parsing and safety utilities shared across Codex crates.

pub mod exact_scope;
pub mod risk;
pub mod session_scope;
pub mod shell_detect;
pub mod shell_snapshot;
mod startup;
pub mod url_scope;

pub use startup::shell_startup_script;

pub mod bash;
pub(crate) mod command_safety;
pub mod parse_command;
pub mod powershell;

pub use command_safety::is_dangerous_command;
