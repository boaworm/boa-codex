//! boa-codex (classifier): which way data flows for the network programs in a command, and the
//! one-line summary of what they do. Filled in by classifier task 02.

/// What one network program in the command does with data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkEffect {
    /// Only reads from the network: `method` is `GET` or `HEAD`; `url` when it can be read.
    Fetch {
        tool: String,
        method: String,
        url: Option<String>,
    },
    /// Sends local data: a request body, an upload, an `@file`, a `git push`. `what` says what
    /// is sent, `size` its size in bytes when it can be known.
    SendsLocalData {
        tool: String,
        what: String,
        size: Option<u64>,
    },
    /// Feeds what it downloads to a shell or interpreter (`curl ... | sh`).
    FeedsShell { tool: String },
    /// A network program whose effect cannot be read for certain.
    Unreadable { why: String },
}

/// Everything the network analysis found in one command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkFindings {
    /// One entry per network program; empty when the command uses none.
    pub effects: Vec<NetworkEffect>,
    /// A one-line plain-language summary, credentials redacted.
    pub summary: Option<String>,
    /// True when the command line carries a credential (token, password, auth header).
    pub credentials_in_command: bool,
    /// False when the analysis has not run or could not read the command at all.
    pub analysed: bool,
}

/// The network findings for `command`. Stub until classifier task 02: reports "not analysed".
pub fn network_findings(_command: &[String]) -> NetworkFindings {
    NetworkFindings::default()
}
