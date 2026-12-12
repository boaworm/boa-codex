//! boa-codex (classifier): what `core` tells the command classifier about the session.
//!
//! [`risk_context`] builds the [`RiskContext`] for one approval request. Stub until classifier
//! task 03, which fills in the files this session created and the files git tracks. Empty sets
//! only make the verdict more cautious, so a failure here must never block an approval.

use std::path::Path;

use codex_shell_command::risk::RiskContext;

use crate::session::session::Session;
use crate::session::turn_context::TurnContext;

/// The classifier's view of the session for a command that runs in `cwd`.
#[allow(dead_code)]
pub(crate) async fn risk_context(
    _session: &Session,
    _turn_context: &TurnContext,
    cwd: &Path,
) -> RiskContext {
    RiskContext {
        cwd: cwd.to_path_buf(),
        writable_roots: vec![cwd.to_path_buf()],
        ..Default::default()
    }
}
