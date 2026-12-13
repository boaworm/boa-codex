//! Checks on the macOS GPU policy text that run on every platform: the SBPL is plain text, so
//! narrowing it is covered on Linux, where it was written. These cannot say the rules are
//! *correct* — only `sandbox-exec` on a Mac can, through scripts/metal-probe/check.sh — so
//! they hold the shape: nothing broad sneaks in, every grant names something, every rule says
//! where its names came from, and the text stays appendable to the pieces in `seatbelt.rs`.

use super::METAL_POLICY;
use super::seatbelt_gpu_policy;
use codex_protocol::sandbox_gpu::SandboxGpu;
use pretty_assertions::assert_eq;

/// The policy with `; ...` comments and blank lines removed, so shape checks read the rules.
fn code(policy: &str) -> Vec<String> {
    policy
        .lines()
        .map(|line| match line.find(';') {
            Some(index) => line[..index].to_string(),
            None => line.to_string(),
        })
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

/// The top-level s-expressions of the policy, `"(allow iokit-open\n  ...\n)"`, in order.
fn rules(policy: &str) -> Vec<String> {
    let mut rules = Vec::new();
    let mut current = String::new();
    let mut depth: i64 = 0;
    for ch in code(policy).join("\n").chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth > 0 || ch == ')' {
            current.push(ch);
        }
        if depth < 0 {
            panic!("a ')' with no '(' before it, in:\n{policy}");
        }
        if depth == 0 && !current.trim().is_empty() {
            rules.push(current.trim().to_string());
            current.clear();
        }
    }
    assert_eq!(depth, 0, "unbalanced '(' in the GPU policy:\n{policy}");
    rules
}

/// The operation of a rule: `(allow iokit-open ...)` -> `iokit-open`.
fn operation(rule: &str) -> &str {
    rule.split_whitespace()
        .nth(1)
        .unwrap_or_else(|| panic!("rule with no operation: {rule}"))
}

/// The comment block directly above each top-level `(allow ...)`, as text. A blank line ends a
/// block, which is also how the policy separates its sections.
fn comments_above_rules(policy: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    for line in policy.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("(allow") {
            blocks.push(pending.join("\n"));
            pending.clear();
        } else if trimmed.starts_with(';') {
            pending.push(trimmed.to_string());
        } else if trimmed.is_empty() {
            pending.clear();
        }
    }
    blocks
}

#[test]
fn no_request_grants_nothing() {
    assert_eq!(seatbelt_gpu_policy(&[]), String::new());
}

#[test]
fn the_linux_families_grant_no_seatbelt_rules() {
    // nvidia and dri are device nodes, passed through by the Linux sandbox. On macOS there is
    // nothing to grant for them, and inventing a rule would be worse than granting nothing.
    for gpus in [
        vec![SandboxGpu::Nvidia],
        vec![SandboxGpu::Dri],
        vec![SandboxGpu::Nvidia, SandboxGpu::Dri],
    ] {
        let names: Vec<&str> = gpus.iter().copied().map(SandboxGpu::name).collect();
        assert_eq!(
            seatbelt_gpu_policy(&gpus),
            String::new(),
            "a request for {names:?} must add no macOS rule"
        );
    }
}

#[test]
fn metal_grants_the_named_classes_and_services() {
    let policy = seatbelt_gpu_policy(&[SandboxGpu::Metal]);
    for expected in [
        "(allow iokit-open",
        "(iokit-user-client-class \"AGXDeviceUserClient\")",
        "(iokit-user-client-class \"AGXCommandQueue\")",
        "(iokit-user-client-class \"AGXSharedUserClient\")",
        "(iokit-user-client-class \"AGXMemoryMap\")",
        "(iokit-registry-entry-class \"IOAccelerator\")",
        "(iokit-registry-entry-class \"IntelAccelerator\")",
        "(iokit-registry-entry-class \"RadeonAccelerator\")",
        "(allow mach-lookup",
        "(global-name \"com.apple.MTLCompilerService\")",
        "(xpc-service-name-prefix \"com.apple.MTLCompilerService\")",
        "(allow file-write*",
        "(subpath \"/private/tmp/com.apple.Metal\")",
        "(subpath \"/private/var/tmp/com.apple.Metal\")",
    ] {
        assert!(
            policy.contains(expected),
            "the metal policy must contain {expected}:\n{policy}"
        );
    }
    assert_eq!(policy, METAL_POLICY, "the policy is the text of the const");
}

#[test]
fn metal_opens_nothing_broad() {
    let policy = seatbelt_gpu_policy(&[SandboxGpu::Metal]);
    for forbidden in [
        "(allow default",
        "(allow file-read*)",
        "(allow file-write*)",
        "(allow mach-lookup)",
        "(allow iokit-open)",
        "(iokit-user-client-class \"\")",
        "(iokit-registry-entry-class \"\")",
        "(global-name \"\")",
        "(global-name-prefix \"com.apple\")",
        "(global-name-prefix \"\")",
        "(xpc-service-name-prefix \"\")",
        "(subpath \"/\")",
        "(subpath \"/private\")",
    ] {
        assert!(
            !policy.contains(forbidden),
            "the metal policy must not contain {forbidden}:\n{policy}"
        );
    }
    // A catch-all pattern, in the rules rather than in the prose that says not to use one.
    for line in code(&policy) {
        assert!(
            !line.contains(".*"),
            "the metal policy must not contain a catch-all pattern:\n{line}"
        );
    }
}

#[test]
fn every_rule_names_a_class_a_service_or_a_path() {
    let policy = seatbelt_gpu_policy(&[SandboxGpu::Metal]);
    let rules = rules(&policy);
    assert_eq!(rules.len(), 4, "one rule per grant:\n{rules:#?}");
    for rule in &rules {
        let filters: &[&str] = match operation(rule) {
            "iokit-open" => &["iokit-user-client-class", "iokit-registry-entry-class"],
            "mach-lookup" => &["global-name", "xpc-service-name"],
            "file-write*" | "file-read*" => &["subpath", "literal", "regex", "extension"],
            other => panic!(
                "unexpected operation {other:?} in the GPU policy: {rule}\nA new operation \
                 needs its own filter check here, and a name sandbox-exec does not know makes \
                 it reject the whole policy."
            ),
        };
        assert!(
            filters.iter().any(|name| rule.contains(name)),
            "rule without a class/name/path filter: {rule}"
        );
        assert!(
            !rule.contains("\"\""),
            "an empty filter value matches everything: {rule}"
        );
    }
}

#[test]
fn no_regex_rule_is_unanchored() {
    // Today the policy uses no `(regex ...)` at all: an anchored class or service name is
    // auditable against a denial log, a pattern is not. Should one be added, it has to be
    // anchored and it must not be a catch-all.
    let policy = seatbelt_gpu_policy(&[SandboxGpu::Metal]);
    let lines = code(&policy);
    let regex_lines: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains("(regex"))
        .collect();
    assert!(
        regex_lines.is_empty(),
        "no regex rule is expected: {regex_lines:?}"
    );
    for line in code(&policy) {
        if let Some((_, pattern)) = line.split_once("(regex #\"") {
            let pattern = pattern.trim_end_matches("\")").trim_end_matches(')');
            assert!(
                pattern.starts_with('^') && pattern != "^.*" && pattern != ".*",
                "unanchored regex in the GPU policy: {pattern}"
            );
        }
    }
}

#[test]
fn metal_reaches_no_display_camera_or_capture_service() {
    // The grant is the GPU driver and its shader compiler. Everything that moves pixels from
    // the display, the screen or the camera to the command lives behind these names, and none
    // of them may appear, in a rule or in a comment: IOSurface is how a shared frame travels.
    let policy = seatbelt_gpu_policy(&[SandboxGpu::Metal]).to_lowercase();
    for forbidden in [
        "windowserver",
        "iosurface",
        "camera",
        "screencapture",
        "screen capture",
        "cvms",
        "glypc",
        "opengl",
        "opencl",
        "displayservice",
        "audiotoolbox",
    ] {
        assert!(
            !policy.contains(forbidden),
            "the metal policy must not mention {forbidden}:\n{policy}"
        );
    }
}

#[test]
fn the_text_is_an_appendable_fragment() {
    let policy = seatbelt_gpu_policy(&[SandboxGpu::Metal]);
    // seatbelt.rs joins these pieces into one policy that already starts with `(version 1)`
    // and `(deny default)`; a second copy of either would change the whole sandbox. A
    // `(param ...)` would need a matching `-D` argument, which the wiring does not pass.
    for forbidden in ["(version", "(deny default", "(param ", "#\""] {
        assert!(
            !policy.contains(forbidden),
            "the GPU piece must be appendable and hold no {forbidden}:\n{policy}"
        );
    }
    assert!(
        policy.starts_with(';'),
        "the piece opens with what it is, for whoever reads a dumped policy"
    );
}

#[test]
fn parentheses_are_balanced() {
    // An unbalanced piece is not a narrowing problem: sandbox-exec rejects the whole policy
    // and every confined command fails, not only the Metal one. Comments are stripped first,
    // because a `(` in a comment is not part of the policy.
    for policy in [String::new(), seatbelt_gpu_policy(&[SandboxGpu::Metal])] {
        let mut depth: i64 = 0;
        for line in code(&policy) {
            for ch in line.chars() {
                match ch {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                assert!(depth >= 0, "a ')' with no '(' before it, in:\n{policy}");
            }
        }
        assert_eq!(depth, 0, "unbalanced parentheses in:\n{policy}");
    }
}

#[test]
fn every_rule_records_where_its_names_came_from() {
    // Nobody can run this text here, so the source of each name has to travel with it.
    let policy = seatbelt_gpu_policy(&[SandboxGpu::Metal]);
    let blocks = comments_above_rules(&policy);
    let rules = rules(&policy);
    assert_eq!(
        rules.len(),
        blocks.len(),
        "every rule needs a comment above it"
    );
    for (rule, block) in rules.iter().zip(&blocks) {
        assert!(
            block.contains("source:"),
            "rule without a `source:` comment: {rule}\nabove it:\n{block}"
        );
    }
    for tag in ["source: apple", "source: profile", "source: guess"] {
        assert!(
            policy.contains(tag),
            "the policy must say which rules are documented and which are guesses: {tag}"
        );
    }
}

#[test]
fn the_policy_is_stable() {
    // A snapshot of the rule heads: changing a rule is a deliberate act, so it has to show up
    // here as well as in the text.
    let policy = seatbelt_gpu_policy(&[SandboxGpu::Metal]);
    let rules = rules(&policy);
    let heads: Vec<&str> = rules
        .iter()
        .map(|rule| rule.lines().next().unwrap_or_default())
        .collect();
    assert_eq!(
        heads,
        vec![
            "(allow iokit-open",
            "(allow iokit-open",
            "(allow mach-lookup",
            "(allow file-write*",
        ]
    );
    // Order and repetition in the request change nothing.
    assert_eq!(
        seatbelt_gpu_policy(&[SandboxGpu::Metal, SandboxGpu::Metal]),
        seatbelt_gpu_policy(&[SandboxGpu::Metal])
    );
    assert_eq!(
        seatbelt_gpu_policy(&[SandboxGpu::Dri, SandboxGpu::Metal, SandboxGpu::Nvidia]),
        seatbelt_gpu_policy(&[SandboxGpu::Metal])
    );
    assert_eq!(
        seatbelt_gpu_policy(&[SandboxGpu::Metal, SandboxGpu::Metal]),
        METAL_POLICY.to_string()
    );
}
