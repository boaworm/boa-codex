//! Answers the parent-folder question for a test that drives a real terminal.
//!
//! boa-codex asks before it loads a `.codex` folder or an `AGENTS.md` found above the cwd
//! (`tui/src/parent_items.rs`), and a test's temp tree sits under whatever the machine keeps
//! above it: `/tmp/.codex` on one host, `~/.codex` on another and nothing on a third. Startup
//! waits for the answer, so a test that waits for a screen of its own waits forever, and the
//! answer depends on the host rather than on the test. This answers for the missing person: `n`
//! for an item that belongs to the machine, and `y` for one inside the tree the test made, which
//! is the project the run means to read. A startup can ask one more question, and it is answered
//! the same way: `tui/src/git_dir_question.rs` asks leave to use a git directory that lies outside
//! the launch folder, and the checkout a test makes names one inside its own tree. Both questions
//! are the product's and stay asked.

use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;

/// How long a question has to stay on screen before it is answered. Opening one throws away the
/// input typed before it appeared, and that drain keeps reading while input keeps arriving
/// (`tui/src/tui/input_boundary.rs`), so an answer typed at once can go with it.
const ANSWER_AFTER: Duration = Duration::from_millis(/*millis*/ 150);

/// Answers to send for one question before giving up. Without an upper bound, a question this
/// helper mis-reads would keep typing into the composer later in the test.
const MAX_ANSWERS: u8 = 3;

/// The parent-folder questions of one terminal, and what this helper has already done about them.
pub struct ParentItems {
    /// Items under this folder belong to the test; everything else belongs to the machine.
    own_tree: Option<PathBuf>,
    parser: vt100::Parser,
    /// Bytes fed to `parser`, which tells a redraw from a child that drew nothing.
    drawn: usize,
    open: Option<OpenItem>,
}

/// One question that is on the screen.
struct OpenItem {
    /// The item's place in the list and its path. A redraw of the same question keeps the
    /// signature, so the next item is not answered by accident and an answered one is not
    /// answered twice.
    signature: String,
    /// `y` for an item of the test's own, `n` for one of the machine's.
    answer: u8,
    first_seen: Instant,
    answers: u8,
    drawn_at_answer: usize,
}

impl ParentItems {
    /// A harness that owns none of what it is asked about, so every item is refused.
    pub fn new(rows: u16, cols: u16) -> Self {
        Self::with_own_tree(/*own_tree*/ None, rows, cols)
    }

    /// Items under `tree` were made by the test: they are the project its session reads.
    pub fn for_tree(tree: &Path, rows: u16, cols: u16) -> Self {
        Self::with_own_tree(Some(tree.to_path_buf()), rows, cols)
    }

    fn with_own_tree(own_tree: Option<PathBuf>, rows: u16, cols: u16) -> Self {
        Self {
            own_tree,
            parser: vt100::Parser::new(rows, cols, /*scrollback_len*/ 0),
            drawn: 0,
            open: None,
        }
    }

    /// What the terminal shows, for the assertions of the test that owns this harness.
    pub fn screen_contents(&self) -> String {
        self.parser.screen().contents()
    }

    /// The terminal itself, for a test that asserts on a mode rather than on the text: which
    /// screen is drawn and whether the child asks for mouse reports.
    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    /// Records what the child just drew and returns the bytes to answer with, if any.
    pub fn observe(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.parser.process(bytes);
        self.drawn += bytes.len();
        self.poll()
    }

    /// The answer that is due now. Worth calling when nothing new arrived too, because a child
    /// that is waiting for a keystroke draws nothing.
    pub fn poll(&mut self) -> Vec<u8> {
        let contents = self.parser.screen().contents();
        let Some((signature, answer)) = question_on_screen(&contents, self.own_tree.as_deref())
        else {
            self.open = None;
            return Vec::new();
        };
        let open = match &mut self.open {
            Some(open) if open.signature == signature => open,
            unopened => {
                // A different question is a different item, so the answer to the previous one
                // landed.
                *unopened = Some(OpenItem {
                    signature,
                    answer,
                    first_seen: Instant::now(),
                    answers: 0,
                    drawn_at_answer: 0,
                });
                return Vec::new();
            }
        };
        if !answer_is_due(
            open.first_seen.elapsed(),
            open.answers,
            self.drawn > open.drawn_at_answer,
        ) {
            return Vec::new();
        }
        open.answers += 1;
        open.drawn_at_answer = self.drawn;
        vec![open.answer]
    }
}

/// The heading `tui/src/parent_items.rs` draws for a `.codex` folder or an `AGENTS.md` above the
/// cwd, and the count `"<which> of <total>"` that follows it on the same line.
const PARENT_ITEM_HEAD: &str = "Found in a parent folder (";

/// The heading `tui/src/git_dir_question.rs` draws for a git directory outside the launch folder.
const OUTSIDE_GIT_DIR_HEAD: &str = "whose git directory is outside it:";

/// The question the child has on the screen: what identifies it, and the keystroke that answers
/// it.
///
/// Both questions draw their heading first and the thing they are about on the next non-empty
/// line. The parent-folder question also draws its `"<which> of <total>"` count, which is what
/// tells one item of a list from the next. A heading, a count and a path change from one item to
/// the next and none of them changes when the same question is redrawn, so together they are a
/// signature: an item that was answered is not answered twice, and the next one is not answered
/// by accident.
///
/// The answer follows the item. A folder of the machine is refused, because its `.codex` would
/// load somebody else's configuration into the session; one inside `own_tree` belongs to the run
/// and is the project the test means to read.
fn question_on_screen(screen: &str, own_tree: Option<&Path>) -> Option<(String, u8)> {
    let mut lines = screen.lines();
    let head = lines
        .find(|line| line.contains(PARENT_ITEM_HEAD) || line.contains(OUTSIDE_GIT_DIR_HEAD))?;
    let path = lines
        .map(str::trim)
        .find(|line| !line.is_empty())?
        .to_string();
    let kind = match head.split_once(PARENT_ITEM_HEAD) {
        Some((_, rest)) => format!("parent {}", rest.split(')').next()?.trim()),
        None => "git-dir".to_string(),
    };
    let answer = match own_tree {
        Some(tree) if Path::new(&path).starts_with(tree) => b'y',
        _ => b'n',
    };
    Some((format!("{kind} {path}"), answer))
}

/// Whether an answer may go out now: `elapsed` since the question first appeared, `answers` sent
/// for it so far, and whether the child drew anything since the last answer. The first answer
/// waits out the input drain; a retry needs a fresh draw, because a question that is unchanged
/// since the answer was answered.
fn answer_is_due(elapsed: Duration, answers: u8, drawn_since_answer: bool) -> bool {
    if answers >= MAX_ANSWERS {
        return false;
    }
    let wait = ANSWER_AFTER * u32::from(answers + 1);
    elapsed >= wait && (answers == 0 || drawn_since_answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MACHINE: &str =
        "Found in a parent folder (1 of 2):\n\n  /tmp/.codex\n\nwarning\n\nanswer\n";

    const GIT_DIR: &str = "This folder belongs to a git repository whose git directory is outside it:\
        \n\n  /tmp/.tmp8/source/.git\n\nWith it git can read the repository here.\
        \n\ny = Yes   n / Esc = no\n";

    #[test]
    fn the_question_is_read_off_the_screen() {
        assert_eq!(
            question_on_screen(MACHINE, /*own_tree*/ None),
            Some(("parent 1 of 2 /tmp/.codex".to_string(), b'n'))
        );
        // A redraw of one item is the same question; the next item is a new one.
        assert_eq!(
            question_on_screen(&MACHINE.replace("(1 of 2)", "(2 of 2)"), None),
            Some(("parent 2 of 2 /tmp/.codex".to_string(), b'n'))
        );
        assert_eq!(question_on_screen("Boa-Codex\nready", None), None);
    }

    /// A checkout of the test's own lives in a pool and keeps its git directory in the source
    /// repository, so the second question is about a folder the run made - and the answer to it
    /// must not be taken as an answer to the parent-folder question, or vice versa.
    #[test]
    fn the_git_directory_question_is_a_question_of_its_own() {
        let tree = Path::new("/tmp/.tmp8");
        assert_eq!(
            question_on_screen(GIT_DIR, Some(tree)),
            Some(("git-dir /tmp/.tmp8/source/.git".to_string(), b'y'))
        );
        assert_eq!(
            question_on_screen(GIT_DIR, Some(Path::new("/tmp/other"))),
            Some(("git-dir /tmp/.tmp8/source/.git".to_string(), b'n'))
        );
        // Two questions on the screen at once, as they appear one after the other during startup.
        let mut harness = ParentItems::for_tree(tree, /*rows*/ 40, /*cols*/ 120);
        assert!(harness.observe(MACHINE.as_bytes()).is_empty());
        std::thread::sleep(ANSWER_AFTER);
        assert_eq!(harness.poll(), b"n".to_vec());
        // The next question startup draws, over a screen the child cleared for it.
        let mut cleared = b"\x1b[2J\x1b[H".to_vec();
        cleared.extend_from_slice(GIT_DIR.as_bytes());
        assert!(harness.observe(&cleared).is_empty());
        std::thread::sleep(ANSWER_AFTER);
        assert_eq!(harness.poll(), b"y".to_vec());
    }

    #[test]
    fn an_answer_waits_for_the_input_drain_to_end() {
        // Not before the drain, once after it, and at most `MAX_ANSWERS` times.
        assert!(!answer_is_due(
            Duration::from_millis(/*millis*/ 50),
            /*answers*/ 0,
            /*drawn_since_answer*/ false
        ));
        assert!(answer_is_due(
            ANSWER_AFTER,
            /*answers*/ 0,
            /*drawn_since_answer*/ false
        ));
        // A retried answer waits for the child to draw, so an answer that landed is not repeated.
        assert!(!answer_is_due(
            Duration::from_millis(/*millis*/ 600),
            /*answers*/ 1,
            /*drawn_since_answer*/ false
        ));
        assert!(answer_is_due(
            Duration::from_millis(/*millis*/ 600),
            /*answers*/ 1,
            /*drawn_since_answer*/ true
        ));
        assert!(!answer_is_due(
            Duration::from_secs(/*secs*/ 60),
            MAX_ANSWERS,
            /*drawn_since_answer*/ true
        ));
    }

    #[test]
    fn the_machine_is_refused_and_the_test_is_accepted() {
        let tree = Path::new("/tmp/own");
        let mut owned = ParentItems::for_tree(tree, /*rows*/ 40, /*cols*/ 120);
        let question =
            "Found in a parent folder (1 of 2):\n\n  /tmp/own/home/worktrees/x/.codex\n\nx\n\ny\n";
        // Nothing is typed while the drain that opened the question is still running.
        assert!(owned.observe(question.as_bytes()).is_empty());
        assert!(owned.poll().is_empty());
        // Once the drain has ended, the item of the test's own gets a `y`.
        std::thread::sleep(ANSWER_AFTER);
        assert_eq!(owned.poll(), b"y".to_vec());
        // The same question again, without a new draw, was answered: it is not typed twice.
        std::thread::sleep(ANSWER_AFTER);
        assert!(owned.poll().is_empty());
        // A folder that is not the test's own is refused, and so is every item when the harness
        // owns nothing at all.
        let mut machine = ParentItems::for_tree(tree, /*rows*/ 40, /*cols*/ 120);
        assert!(machine.observe(MACHINE.as_bytes()).is_empty());
        std::thread::sleep(ANSWER_AFTER);
        assert_eq!(machine.poll(), b"n".to_vec());
        let mut ownerless = ParentItems::new(/*rows*/ 40, /*cols*/ 120);
        assert!(ownerless.observe(question.as_bytes()).is_empty());
        std::thread::sleep(ANSWER_AFTER);
        assert_eq!(ownerless.poll(), b"n".to_vec());
    }
}
