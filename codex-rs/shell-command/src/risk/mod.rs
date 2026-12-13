//! boa-codex (classifier): an advisory verdict for a command that is about to be approved.
//!
//! [`assess_command`] reads the command with the same shell grammar the approval code uses and
//! returns a [`RiskAssessment`]: a level (`[YES]`, `[CHECK]`, `[CAREFUL]`, `[NO]`), a few
//! reasons and an optional summary. It is advisory only: nothing approves, skips or remembers
//! anything because of it. Anything it cannot read for certain is never GREEN.
//!
//! The work is split by file: [`network`] (which way data flows, the summary line), [`writes`]
//! (where the command writes and whose file that is) and [`policy`] (findings to a verdict).
//! No network access, no writes and no processes while classifying; reading file metadata is
//! the only I/O.

#[cfg(test)]
mod corpus_tests;
pub mod network;
pub mod policy;
pub mod writes;

use std::collections::HashSet;
use std::path::PathBuf;

pub use codex_protocol::approvals::RiskAssessment;
pub use codex_protocol::approvals::RiskLevel;

/// What the classifier knows about the session, filled in by `core`.
#[derive(Debug, Clone, Default)]
pub struct RiskContext {
    /// The directory the command runs in.
    pub cwd: PathBuf,
    /// The launch directory and the other roots the command may write without asking.
    pub writable_roots: Vec<PathBuf>,
    /// The directory the session was launched in, when `core` names it: the first entry of
    /// [`RiskContext::writable_roots`] is assumed to be it otherwise. A write inside it is a
    /// write inside the project; one outside it is not. This is never the directory the command
    /// runs in, which the command itself chooses. With neither a launch directory nor a writable
    /// root, inside and outside cannot be told and every target reads as `Unreadable`.
    pub launch_dir: Option<PathBuf>,
    /// The user's home directory, so a target written as `~/notes` can be placed. Unknown
    /// makes such a target unreadable, which only makes the verdict more cautious.
    pub home: Option<PathBuf>,
    /// Files this session created (absolute paths). Empty when unknown, which only makes the
    /// verdict more cautious.
    pub created_this_session: HashSet<PathBuf>,
    /// Files git tracks in the launch directory (absolute paths). Empty when unknown.
    pub tracked: HashSet<PathBuf>,
}

/// The advisory verdict for `command` (an argv, usually `["bash", "-lc", script]`).
pub fn assess_command(command: &[String], ctx: &RiskContext) -> RiskAssessment {
    let network = network::network_findings(command, ctx);
    let writes = writes::write_findings(command, ctx);
    policy::combine(&network, &writes)
}
