//! Exercise editor handoff through a terminal, including editors that switch screens.
//!
//! Codex never takes the alternate screen in this build: `determine_alt_screen_mode` in
//! `codex-rs/tui/src/lib.rs` answers `false` whatever `tui.alternate_screen` or
//! `tui.fullscreen_transcript` says, which `alternate_screen_is_never_used_whatever_the_config_says`
//! in `codex-rs/tui/src/lib_tests.rs` pins. So every case below runs in the terminal's own
//! scrollback. What the loop varies is what the editor does while it owns the terminal, taking
//! the alternate screen for itself included, and whether it restores canonical mode on the way
//! out.

use super::PtyCodex;
use super::write_test_config_with_bundled_models;
use anyhow::Result;
use anyhow::ensure;
use std::os::fd::AsRawFd;
use std::time::Duration;
use std::time::Instant;

#[test]
fn external_editors_keep_the_screen_and_return_the_draft() -> Result<()> {
    let repo_root = codex_utils_cargo_bin::repo_root()?;
    for (editor_output, opt_out_of_fullscreen) in [
        ("", false),
        ("printf '\\033[?1049h\\033[2J\\033[Hterminal editor'", false),
        ("printf '\\033[2J\\033[Hterminal editor'", false),
        ("printf '\\033[?1049l\\033[2J\\033[Hterminal editor'", false),
        ("", true),
    ] {
        let home = tempfile::tempdir()?;
        write_test_config_with_bundled_models(home.path(), &repo_root)?;
        let editor = home.path().join("editor.sh");
        codex_utils_cargo_bin::write_executable(
            &editor,
            &format!(
                "#!/bin/sh\n{editor_output}\n: > \"$0.ready\"\nIFS= read -r ignored\n\
                 {reset_mode}{exit_screen}\nprintf 'edited draft' > \"$1\"\n",
                // The opt-out case is also the one editor that restores canonical mode, the way
                // an editor does after suspending and resuming its shell.
                reset_mode = if opt_out_of_fullscreen {
                    "stty sane || exit 1\n"
                } else {
                    ""
                },
                exit_screen = if editor_output.contains("1049h") {
                    "printf '\\033[?1049l'"
                } else {
                    ""
                },
            ),
        )?;
        // Give each editor its own app server and wait for the thread before sending Ctrl+G.
        let args = if opt_out_of_fullscreen {
            vec![
                "-c",
                "sandbox_mode=\"read-only\"",
                "-c",
                "tui.fullscreen_transcript=false",
            ]
        } else {
            vec!["-c", "sandbox_mode=\"read-only\""]
        };
        let codex = codex_utils_cargo_bin::cargo_bin("codex-tui")
            .or_else(|_| codex_utils_cargo_bin::cargo_bin("codex"))?;
        let mut terminal = PtyCodex::start_binary(&codex, &repo_root, home, &args, Some(&editor))?;
        terminal.wait_for_startup()?;
        terminal.wait_for_screen("GPT-5.6-Terra")?;
        terminal.write_input(b"initial draft")?;
        terminal.wait_for_screen("initial draft")?;
        terminal.write_input(b"\x07")?;

        let deadline = Instant::now() + Duration::from_secs(/*secs*/ 10);
        while !editor.with_extension("sh.ready").exists() && Instant::now() < deadline {
            terminal.read_output(Duration::from_millis(/*millis*/ 50))?;
            terminal.ensure_running()?;
        }
        ensure!(
            editor.with_extension("sh.ready").exists(),
            "editor did not start (opt_out_of_fullscreen={opt_out_of_fullscreen}, \
             output={editor_output:?}); screen:\n{}",
            terminal.screen_contents()
        );

        let mut visible = None;
        if editor_output.is_empty() {
            terminal.wait_for_screen("Save and close external editor to continue.")?;
            ensure!(terminal.screen_contains("initial draft"));
            if !opt_out_of_fullscreen {
                ensure!(terminal.screen_contains("Boa-Codex"));
                ensure!(terminal.screen_contains("GPT-5.6-Terra"));
            }
            ensure!(terminal.screen().mouse_protocol_mode() == vt100::MouseProtocolMode::None);
            if !opt_out_of_fullscreen {
                visible = Some(
                    terminal
                        .screen_contents()
                        .lines()
                        .filter(|line| {
                            line.contains("initial draft")
                                || line.contains("Save and close external editor to continue.")
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
            }
        } else {
            terminal.wait_for_screen("terminal editor")?;
        }

        terminal.write_input(b"\n")?;
        terminal.wait_for_screen("edited draft")?;
        let mut mode = std::mem::MaybeUninit::<libc::termios>::uninit();
        // SAFETY: the PTY master is open and mode points to writable termios storage.
        ensure!(unsafe { libc::tcgetattr(terminal.master.as_raw_fd(), mode.as_mut_ptr()) } == 0);
        // SAFETY: tcgetattr succeeded and initialized mode.
        let mode = unsafe { mode.assume_init() };
        ensure!(mode.c_lflag & (libc::ICANON | libc::ECHO) == 0);
        // Whatever the editor did to the screen, and whatever the two settings say, Codex is
        // back inline when the editor is gone: it never holds the alternate screen itself, and
        // an editor that took it has given it back.
        ensure!(
            !terminal.screen().alternate_screen(),
            "Codex left the terminal in the alternate screen (editor output \
             {editor_output:?}, opt out {opt_out_of_fullscreen})"
        );
        terminal.write_input(b"!")?;
        terminal.wait_for_screen("edited draft!")?;
        if let Some(visible) = visible {
            insta::assert_snapshot!("external_editor_visible_handoff", visible);
        }
    }
    Ok(())
}
