//! Checks on the macOS policy texts that every platform can run: the `.sbpl` files are
//! read as plain text here, so narrowing them is covered on Linux and CI alike.

const BASE_POLICY: &str = include_str!("seatbelt_base_policy.sbpl");
const PLATFORM_DEFAULTS: &str = include_str!("seatbelt_read_only_platform_defaults.sbpl");

#[test]
fn platform_defaults_grant_no_terminal_device() {
    // A confined command gets a terminal only through the pty sandbox extension, which
    // Seatbelt grants for a pty it opened itself. The platform defaults must not reopen
    // the slave terminals by path: that would let a background command read another
    // tab's input, or write escape sequences to the terminal the TUI draws on.
    for (index, line) in PLATFORM_DEFAULTS.lines().enumerate() {
        let line = line.trim();
        if line.starts_with(';') || !line.contains("/dev/ttys") {
            continue;
        }
        assert!(
            line.starts_with("(allow file-read-metadata"),
            "platform defaults give more than metadata on a terminal device, line {}: {line}",
            index + 1
        );
    }
}

#[test]
fn base_policy_opens_a_terminal_only_with_the_pty_extension() {
    // The base policy keeps the two rules an interactive shell needs: the
    // extension-gated open of the slave terminal, and ioctl, which a pty created by the
    // parent before Seatbelt was entered has no extension for.
    assert!(
        BASE_POLICY.contains(
            "(allow file-read* file-write*\n  (require-all\n    (regex #\"^/dev/ttys[0-9]+\")\n    (extension \"com.apple.sandbox.pty\")))"
        ),
        "base policy must keep the pty-extension rule:\n{BASE_POLICY}"
    );
    let terminal_rules: Vec<&str> = BASE_POLICY
        .lines()
        .filter(|line| line.contains("/dev/ttys"))
        .collect();
    assert_eq!(
        terminal_rules
            .iter()
            .filter(|line| !line.contains("(allow file-ioctl (regex"))
            .count(),
        1,
        "only the extension-gated rule and the ioctl rule may name a slave terminal: {terminal_rules:?}"
    );
}

#[test]
fn platform_defaults_read_no_service_data() {
    // The platform defaults are the read set every confined command gets. Service data
    // and machine-wide configuration are not part of it: only what the loader and the
    // system libraries need, plus the program folders named by the confinement's
    // toolchain read roots.
    for broad in [
        "(subpath \"/var/db\")",
        "(subpath \"/private/var/db\")",
        "(subpath \"/Library/Preferences\")",
        "(subpath \"/opt/homebrew\")",
        "(subpath \"/usr/local\")",
    ] {
        assert!(
            !PLATFORM_DEFAULTS.contains(broad),
            "platform defaults must not read {broad}"
        );
    }
    for needed in [
        "(subpath \"/Library/Preferences/Logging\")",
        // Without it `xcodebuild` says the Xcode license was never accepted.
        "(literal \"/Library/Preferences/com.apple.dt.Xcode.plist\")",
        "(subpath \"/private/var/db/timezone\")",
        "(literal \"/private/var/db/eligibilityd/eligibility.plist\")",
    ] {
        assert!(
            PLATFORM_DEFAULTS.contains(needed),
            "platform defaults must keep {needed} for the system libraries"
        );
    }
}
