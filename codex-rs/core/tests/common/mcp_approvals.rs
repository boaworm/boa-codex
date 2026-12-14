//! The user's approval of one MCP server that a project declares.
//!
//! A `.codex/config.toml` inside the project may name an MCP server, but the declaration starts
//! nothing until the user has approved that exact text (`config/src/loader/mod.rs`,
//! `gate_project_mcp_servers`), which is keyed by the fingerprint of the declaration. Without the
//! approval the declaration is dropped on the way in, so a test that exercises a project's server
//! has to answer for the user itself; this builds that answer.

use anyhow::Context;
use anyhow::Result;

/// The `[mcp_server_approvals.<name>]` entry approving `declaration`.
///
/// `declaration` is the server's own table without its heading, for instance
/// `command = "server"\nrequired = true`. The fingerprint is of that table, so the project file
/// and the approval have to say exactly the same thing.
pub fn approval_entry(name: &str, declaration: &str) -> Result<String> {
    let declaration: toml::Value = toml::from_str(declaration).with_context(|| {
        format!("parse the MCP server declaration the user is approving: {declaration}")
    })?;
    let hash = codex_config::version_for_toml(&declaration);
    Ok(format!(
        "[mcp_server_approvals.{name}]\nhash = \"{hash}\"\n"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_follows_the_declaration_and_only_the_declaration() {
        let declaration = "command = \"server\"\nrequired = true\n";
        let approved = approval_entry("broken", declaration).expect("approval");
        assert!(approved.starts_with("[mcp_server_approvals.broken]\nhash = \""));
        // The approval is of one declaration, not of a server name: a changed value needs a new
        // answer, while the same table written in another order is the same declaration.
        let changed =
            approval_entry("broken", "command = \"server\"\nrequired = false\n").expect("approval");
        assert_ne!(approved, changed);
        let reordered =
            approval_entry("broken", "required = true\ncommand = \"server\"\n").expect("approval");
        assert_eq!(approved, reordered);
    }

    #[test]
    fn approval_reports_a_declaration_that_is_not_toml() {
        let err = approval_entry("broken", "[broken").expect_err("not a table");
        assert!(
            err.to_string()
                .contains("the MCP server declaration the user is approving"),
            "{err}"
        );
    }
}
