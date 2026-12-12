//! boa-codex (classifier): where a command writes and whose file that is. Filled in by
//! classifier task 03.

use std::path::PathBuf;

use super::RiskContext;

/// Where one write lands, relative to the launch directory and the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteKind {
    /// Inside the launch directory (or a writable root), a file this session created.
    InsideCreatedThisSession,
    /// Inside the launch directory, a file git tracks.
    InsideTracked,
    /// Inside the launch directory, an existing file that is neither of the above.
    InsideExisting,
    /// Inside the launch directory, a file that does not exist yet.
    InsideNew,
    /// Outside the launch directory, inside a place the session already opened up.
    OutsideOpenedUp,
    /// Outside the launch directory, a file that does not exist yet.
    OutsideNew,
    /// Outside the launch directory, an existing file.
    OutsideExisting,
    /// A target that cannot be read for certain (computed, through a symlink, ...).
    Unreadable,
}

/// One write the command makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteTarget {
    /// The target, resolved lexically against the working directory, when it can be read.
    pub path: Option<PathBuf>,
    pub kind: WriteKind,
    /// How it writes: `>`, `>>`, `tee`, `cp`, `curl -o`, `rm`, ...
    pub how: String,
}

/// The writes of `command`. Stub until classifier task 03: reports none.
pub fn write_findings(_command: &[String], _ctx: &RiskContext) -> Vec<WriteTarget> {
    Vec::new()
}
