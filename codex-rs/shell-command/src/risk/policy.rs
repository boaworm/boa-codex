//! boa-codex (classifier): turns the findings into a verdict and reasons. Filled in by
//! classifier task 05.
//!
//! The verdict is advisory: nothing here approves, skips, remembers or weakens anything, and no
//! check reads it to decide. The level is the highest any single finding earns, so one alarming
//! write outweighs any number of harmless reads. A finding the analyzers cannot read
//! (`Unreadable`, or an analysis that never ran) holds the result at YELLOW: never GREEN.
//!
//! The reasons follow the level. For `[YES]` they say what makes the command safe; otherwise
//! they name the findings that decided the level, worst first, at most three. Neither a reason
//! nor the summary ever carries a credential, whatever the analyzers handed over.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::RiskAssessment;
use super::RiskLevel;
use super::network::format_size;
use super::network::NetworkEffect;
use super::network::NetworkFindings;
use super::writes::WriteKind;
use super::writes::WriteTarget;
use super::writes::Unpacks;

/// How many reasons one classifier line may carry.
const MAX_REASONS: usize = 3;

/// Programs that only ever read from the network.
const DOWNLOADERS: [&str; 8] = ["curl", "wget", "http", "https", "ftp", "aria2c", "axel", "fetch"];

/// Shells and interpreters a download may be piped into.
const SHELLS: [&str; 12] = [
    "sh", "bash", "dash", "ksh", "zsh", "fish", "csh", "tcsh", "python", "python3", "node",
    "perl",
];

/// One thing an analyzer found, and the level it earns on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Finding {
    level: RiskLevel,
    reason: String,
}

impl Finding {
    fn new(level: RiskLevel, reason: impl Into<String>) -> Self {
        Self {
            level,
            reason: reason.into(),
        }
    }
}

/// The advisory verdict for the findings of one command.
pub fn combine(network: &NetworkFindings, writes: &[WriteTarget]) -> RiskAssessment {
    let found = findings(network, writes);
    let level = found
        .iter()
        .map(|finding| finding.level)
        .max()
        .unwrap_or(RiskLevel::Green);
    let reasons = if level == RiskLevel::Green {
        safe_reasons(network, writes)
    } else {
        deciding_reasons(&found, level, &read_only_hosts(network))
    };
    RiskAssessment {
        level,
        reasons,
        summary: summary(network, writes),
    }
}

/// Every finding of one command, in the order a reader would notice them.
fn findings(network: &NetworkFindings, writes: &[WriteTarget]) -> Vec<Finding> {
    let mut found = Vec::new();
    if network.credentials_in_command {
        // The line says a credential goes out and names the variable it comes from when the
        // words give one; a literal value is never named, whatever the words spelled it as.
        let reason = match network.credential_variables.first() {
            Some(variable) => format!("credential in the command line ({variable})"),
            None => "credential in the command line".to_string(),
        };
        found.push(Finding::new(RiskLevel::Red, reason));
    }
    for effect in &network.effects {
        found.push(network_finding(effect));
    }
    if !network.analysed {
        found.push(Finding::new(RiskLevel::Yellow, "cannot read the command"));
    }
    for write in writes {
        found.push(write_finding(write));
    }
    found
}

/// What one network effect is worth on its own.
fn network_finding(effect: &NetworkEffect) -> Finding {
    match effect {
        NetworkEffect::FeedsShell { tool } => {
            Finding::new(RiskLevel::Red, feeds_shell_reason(tool))
        }
        NetworkEffect::SendsLocalData { tool, what, size } => {
            Finding::new(RiskLevel::Red, sends_reason(tool, what, *size))
        }
        NetworkEffect::Fetch { method, url, .. } => fetch_finding(method, url.as_deref()),
        NetworkEffect::Unreadable { why } => Finding::new(
            RiskLevel::Yellow,
            short(&redact(why), "cannot read part of the command"),
        ),
    }
}

/// A `GET` or `HEAD` is a read; any other method is a request this classifier will not vouch for.
fn fetch_finding(method: &str, url: Option<&str>) -> Finding {
    let method = method.trim().to_ascii_uppercase();
    if method.is_empty() {
        return Finding::new(RiskLevel::Yellow, "cannot read the request method");
    }
    if !is_read_only_method(&method) {
        return Finding::new(
            RiskLevel::Yellow,
            match host_of(url.unwrap_or_default()) {
                Some(host) => format!("{method} request to {host}"),
                None => format!("{method} request"),
            },
        );
    }
    if let Some(scheme) = unusual_scheme(url.unwrap_or_default()) {
        // A read-only fetch with an unusual destination: `file://` reads the disk and the rest
        // are not protocols this classifier can reason about.
        return Finding::new(
            RiskLevel::Yellow,
            format!("fetch from an unusual address: {scheme}"),
        );
    }
    Finding::new(RiskLevel::Green, fetch_reason(url))
}

/// What one write is worth on its own: something new inside the launch directory is fine,
/// overwriting somebody else's file is not.
fn write_finding(write: &WriteTarget) -> Finding {
    let level = match write.kind {
        WriteKind::InsideCreatedThisSession | WriteKind::InsideNew => RiskLevel::Green,
        WriteKind::InsideTracked
        | WriteKind::InsideExisting
        | WriteKind::OutsideOpenedUp
        | WriteKind::OutsideExisting => RiskLevel::Orange,
        WriteKind::OutsideNew => RiskLevel::Red,
        WriteKind::Unreadable => RiskLevel::Yellow,
    };
    // An unpacker writes whatever its archive holds, and the archive is not read: a destination
    // that happens to be new says nothing about the files that arrive in it, so this never GREENs.
    let level = match &write.unpacks {
        Some(_) => level.max(RiskLevel::Yellow),
        None => level,
    };
    Finding::new(level, write_reason(write))
}

/// Why a `[YES]` line is safe, in the order a reader wants it.
fn safe_reasons(network: &NetworkFindings, writes: &[WriteTarget]) -> Vec<String> {
    let hosts = read_only_hosts(network);
    let mut reasons: Vec<String> = Vec::new();
    if !hosts.is_empty() {
        reasons.push(hosts_reason(&hosts));
        if writes.is_empty() {
            reasons.push("output to stdout".to_string());
        } else {
            reasons.push(new_writes_reason(writes));
        }
    } else if network.effects.is_empty() {
        if writes.is_empty() {
            reasons.push("reads only".to_string());
            reasons.push("writes nothing".to_string());
        } else {
            reasons.push(new_writes_reason(writes));
            reasons.push("no outbound data".to_string());
            reasons.push("no large requests".to_string());
        }
    } else {
        // A read the analysis could not put an address on: still nothing goes out.
        reasons.push("clean".to_string());
        if !writes.is_empty() {
            reasons.push(new_writes_reason(writes));
        }
        reasons.push("no outbound data".to_string());
        reasons.push("no large requests".to_string());
    }
    reasons.truncate(MAX_REASONS);
    reasons
}

/// The findings that decided the level, worst first, then the lesser ones that explain it.
fn deciding_reasons(found: &[Finding], level: RiskLevel, hosts: &[String]) -> Vec<String> {
    let mut reasons: Vec<String> = Vec::new();
    for step in [RiskLevel::Red, RiskLevel::Orange, RiskLevel::Yellow] {
        if step > level {
            continue;
        }
        for finding in found.iter().filter(|finding| finding.level == step) {
            if !reasons.contains(&finding.reason) {
                reasons.push(finding.reason.clone());
            }
        }
    }
    // Room left over names what the command reads, so `reads api.launchpad.net` can sit
    // beside the finding that decided the level.
    for host in hosts {
        let reason = format!("reads {host}");
        if reasons.len() >= MAX_REASONS
            || reasons.contains(&reason)
            || reasons.iter().any(|reason| reason.contains(host))
        {
            continue;
        }
        reasons.push(reason);
    }
    reasons.truncate(MAX_REASONS);
    reasons
}

/// The one-line summary: the network one when there is one, else the writes, else none.
fn summary(network: &NetworkFindings, writes: &[WriteTarget]) -> Option<String> {
    if let Some(summary) = &network.summary {
        let summary = redact(summary);
        return if summary.trim().is_empty() {
            None
        } else {
            Some(summary)
        };
    }
    if writes.is_empty() {
        return None;
    }
    let mut phrases: Vec<String> = writes
        .iter()
        .take(MAX_REASONS)
        .map(|write| write_phrase(write))
        .collect();
    if writes.len() > MAX_REASONS {
        let extra = writes.len() - MAX_REASONS;
        phrases.push(format!("and {extra} more"));
    }
    Some(phrases.join(", "))
}

/// The reason for one write, in the style `overwrites tracked README.md`.
fn write_reason(write: &WriteTarget) -> String {
    if let Some(unpacks) = &write.unpacks {
        return unpack_reason(unpacks);
    }
    let deletes = deletes(write);
    match write.kind {
        WriteKind::InsideCreatedThisSession | WriteKind::InsideNew => write_phrase(write),
        WriteKind::InsideTracked => overwrite_reason("tracked", write, deletes),
        WriteKind::InsideExisting => overwrite_reason("existing", write, deletes),
        WriteKind::OutsideOpenedUp => {
            outside_reason("writes outside the launch directory", write)
        }
        WriteKind::OutsideNew => {
            outside_reason("writes a new file outside the launch directory", write)
        }
        WriteKind::OutsideExisting => outside_reason(
            if deletes {
                "deletes a file outside the launch directory"
            } else {
                "overwrites a file outside the launch directory"
            },
            write,
        ),
        WriteKind::Unreadable => match &write.spelled {
            Some(spelled) => format!("writes {spelled} (computed name)"),
            None => "cannot read where it writes".to_string(),
        },
    }
}

/// What an unpacker's write says: the archive it read, the directory the words named for it when
/// they named one, and the plain fact that the files inside cannot be read here. They can be
/// `../x`, absolute, or symlinks, and they land on whatever is in the way.
fn unpack_reason(unpacks: &Unpacks) -> String {
    let into = match &unpacks.into {
        Some(directory) => format!(" into {directory}"),
        None => String::new(),
    };
    format!("extracts {}{into}: cannot read what it writes", unpacks.archive)
}

/// One write in the style `writes notes.md (new)`, used for `[YES]` reasons and summaries.
fn write_phrase(write: &WriteTarget) -> String {
    if let Some(unpacks) = &write.unpacks {
        return format!("extracts {}", unpacks.archive);
    }
    if write.kind == WriteKind::Unreadable {
        return "writes an unreadable target".to_string();
    }
    let (kind_word, name) = match write.kind {
        WriteKind::InsideCreatedThisSession => ("created this session", name_or_none(write)),
        WriteKind::InsideNew => ("new", name_or_none(write)),
        WriteKind::InsideTracked => ("tracked", name_or_none(write)),
        WriteKind::InsideExisting => ("existing", name_or_none(write)),
        WriteKind::OutsideOpenedUp => ("outside, opened up", path_or_none(write)),
        WriteKind::OutsideNew => ("new, outside the launch directory", path_or_none(write)),
        WriteKind::OutsideExisting => {
            ("existing, outside the launch directory", path_or_none(write))
        }
        WriteKind::Unreadable => ("unreadable", path_or_none(write)),
    };
    let verb = match write.kind {
        WriteKind::InsideTracked | WriteKind::InsideExisting | WriteKind::OutsideExisting => {
            if deletes(write) {
                "deletes"
            } else {
                "overwrites"
            }
        }
        _ if deletes(write) => "deletes",
        _ if moves(&write.how) => "moves to",
        _ => "writes",
    };
    format!("{verb} {name} ({kind_word})")
}

/// Why several writes are still `[YES]`: nothing that was there before is touched.
fn new_writes_reason(writes: &[WriteTarget]) -> String {
    if writes.len() == 1 {
        return write_phrase(&writes[0]);
    }
    let count = writes.len();
    if writes
        .iter()
        .all(|write| write.kind == WriteKind::InsideCreatedThisSession)
    {
        format!("writes {count} files it created")
    } else {
        format!("writes {count} new files")
    }
}

/// `overwrites tracked README.md`, or without a name when the target could not be read.
fn overwrite_reason(whose: &str, write: &WriteTarget, deletes: bool) -> String {
    let verb = if deletes { "deletes" } else { "overwrites" };
    match write.path.as_deref().and_then(Path::file_name) {
        Some(name) => format!("{verb} {whose} {}", name.to_string_lossy()),
        None => format!("{verb} a {whose} file"),
    }
}

/// `writes a new file outside the launch directory: /etc/x`, or without a path when unreadable.
fn outside_reason(lead: &str, write: &WriteTarget) -> String {
    match &write.path {
        Some(path) => format!("{lead}: {}", path.to_string_lossy()),
        None => lead.to_string(),
    }
}

/// The hosts a read-only fetch reads from, in the order they appear, each counted once.
fn read_only_hosts(network: &NetworkFindings) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    for effect in &network.effects {
        if let NetworkEffect::Fetch { method, url, .. } = effect
            && is_read_only_method(method)
            && let Some(host) = host_of(url.as_deref().unwrap_or_default())
            && !hosts.contains(&host)
        {
            hosts.push(host);
        }
    }
    hosts
}

/// `read-only fetch from archive.ubuntu.com`, with the rest counted when there are several.
fn hosts_reason(hosts: &[String]) -> String {
    let first = hosts.first().cloned().unwrap_or_default();
    if hosts.len() == 1 {
        format!("read-only fetch from {first}")
    } else {
        let extra = hosts.len() - 1;
        format!("read-only fetch from {first} +{extra} more")
    }
}

/// `curl ... | sh`, in the style `pipes a download into sh`.
fn feeds_shell_reason(tool: &str) -> String {
    let program = program_name(tool);
    if program.is_empty() || DOWNLOADERS.contains(&program.as_str()) {
        "pipes a download into sh".to_string()
    } else if SHELLS.contains(&program.as_str()) {
        format!("pipes a download into {program}")
    } else {
        format!("pipes {program} output into a shell")
    }
}

/// What is sent and how big it is, in the style `sends 3.4 KB inline JSON`.
fn sends_reason(tool: &str, what: &str, size: Option<u64>) -> String {
    let what = redact(what.trim());
    if what.is_empty() {
        let program = program_name(tool);
        return if program.is_empty() {
            "sends local data".to_string()
        } else {
            format!("sends local data via {program}")
        };
    }
    if names_a_size(&what) {
        return format!("sends {what}");
    }
    match size {
        Some(bytes) if what.contains(' ') => {
            format!("sends {} {what}", format_size(bytes))
        }
        Some(bytes) => format!("sends {what} ({})", format_size(bytes)),
        None => format!("sends {what} (unknown size)"),
    }
}

/// A fetch that only reads, in the style `read-only fetch from archive.ubuntu.com`.
fn fetch_reason(url: Option<&str>) -> String {
    match host_of(url.unwrap_or_default()) {
        Some(host) => format!("read-only fetch from {host}"),
        None => "read-only fetch".to_string(),
    }
}

/// The host of a URL, dropping any `user:pass@` that sits in front of it.
fn host_of(url: &str) -> Option<String> {
    let rest = match url.find("://") {
        Some(scheme_end) => &url[scheme_end + 3..],
        None => url,
    };
    let authority = rest.split(['/', '?', '#', ' ']).next().unwrap_or("");
    let authority = match authority.rfind('@') {
        Some(at) => &authority[at + 1..],
        None => authority,
    };
    let authority = authority.split('%').next().unwrap_or("");
    // `:8443` is a port, but in `[::1]:8443` the colons belong to the address.
    let without_port = if authority.starts_with('[') {
        match authority.find(']') {
            Some(end) => &authority[..end + 1],
            None => authority,
        }
    } else {
        match authority.find(':') {
            Some(port) => &authority[..port],
            None => authority,
        }
    };
    let host = without_port.trim_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

/// True for `GET` and `HEAD`, the only methods that read.
fn is_read_only_method(method: &str) -> bool {
    let method = method.trim().to_ascii_uppercase();
    method == "GET" || method == "HEAD"
}

/// The scheme of an address that is not plain `http` or `https`, lower case. A URL with no
/// scheme at all is taken for `https`, because that is what the tools default to.
fn unusual_scheme(url: &str) -> Option<String> {
    let (scheme, _) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme == "http" || scheme == "https" {
        None
    } else {
        Some(scheme)
    }
}

/// The program a finding names, without its path and in lower case.
fn program_name(tool: &str) -> String {
    let trimmed = tool.trim();
    let name = trimmed.rsplit('/').next().unwrap_or(trimmed);
    name.to_ascii_lowercase()
}

/// True when the analysis says this write removes its target.
fn deletes(write: &WriteTarget) -> bool {
    // The compressors say so themselves: `gzip notes.md` leaves no `notes.md` behind, whatever the
    // name of the rule that found it is.
    if write.removes {
        return true;
    }
    let program = program_name(&write.how).trim_start_matches('-').to_string();
    matches!(program.as_str(), "rm" | "rmdir" | "unlink" | "shred" | "trash" | "del")
}

/// True when the analysis says this write renames its target.
fn moves(how: &str) -> bool {
    let program = program_name(how).trim_start_matches('-').to_string();
    matches!(program.as_str(), "mv" | "rename")
}

/// The last name of a target, or a plain word when the path could not be read.
fn name_or_none(write: &WriteTarget) -> String {
    match write.path.as_deref().and_then(Path::file_name) {
        Some(name) => name.to_string_lossy().into_owned(),
        None => "a file".to_string(),
    }
}

/// The target as written, or a plain word when the path could not be read.
fn path_or_none(write: &WriteTarget) -> String {
    match &write.path {
        Some(path) => path.to_string_lossy().into_owned(),
        None => "an unreadable path".to_string(),
    }
}

/// True when a description already says how big the thing is — `7 B of inline JSON`,
/// `notes.md (9 B)`, `data from stdin (size unknown)` — so the size is not counted twice.
fn names_a_size(what: &str) -> bool {
    if what.contains("size unknown") {
        return true;
    }
    let words: Vec<&str> = what
        .split_whitespace()
        .map(|word| word.trim_matches(|c| c == '(' || c == ')'))
        .collect();
    let number_before_a_unit = |pair: &[&str]| {
        is_size_unit(pair[1]) && pair[0].chars().next().is_some_and(|c| c.is_ascii_digit())
    };
    words.windows(2).any(number_before_a_unit)
}

/// A word that carries the unit of a byte count.
fn is_size_unit(word: &str) -> bool {
    matches!(
        word,
        "B" | "KB" | "MB" | "GB" | "TB" | "KiB" | "MiB" | "GiB" | "kB" | "kb" | "mb" | "gb"
    )
}

/// A reason of a few words: the finding's own words, cut short when they run long.
fn short(text: &str, fallback: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return fallback.to_string();
    }
    if text.chars().count() <= 60 {
        return text.to_string();
    }
    let cut: String = text.chars().take(57).collect();
    format!("{}...", cut.trim_end())
}

/// The last gate before a finding reaches the screen: a credential never travels in a reason.
fn redact(text: &str) -> String {
    // The value stops at a quote or a comma, so the closing quote of `-H '...'` survives.
    static AUTH_HEADER: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r#"(?i)\b(authorization\s*[:=]\s*)(?:bearer\s+)?[^"',;\s]+(?:\s+[^"',;\s]+)?"#,
        )
        .ok()
    });
    static SECRET_PAIR: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r#"(?i)\b(password|passwd|pass|token|secret|key|api[_-]?key|access[_-]?key|signature|sig)\s*[:=]\s*("[^"]*"|'[^']*'|[^\s&]+)"#,
        )
        .ok()
    });
    static URL_USERINFO: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"://[^/\s@]*:[^/\s@]*@").ok());
    static CREDENTIAL_OPTION: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?i)(-u|--user|--password|--net-askpass)([= ]?)(\S+)").ok());

    let mut text = text.to_string();
    if let Some(re) = &*AUTH_HEADER {
        text = re.replace_all(&text, "${1}***").into_owned();
    }
    if let Some(re) = &*SECRET_PAIR {
        text = re.replace_all(&text, "${1}=***").into_owned();
    }
    if let Some(re) = &*URL_USERINFO {
        text = re.replace_all(&text, "://***@").into_owned();
    }
    if let Some(re) = &*CREDENTIAL_OPTION {
        text = re.replace_all(&text, "${1}${2}***").into_owned();
    }
    text
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn fetch(method: &str, url: Option<&str>) -> NetworkEffect {
        NetworkEffect::Fetch {
            tool: "curl".to_string(),
            method: method.to_string(),
            url: url.map(str::to_string),
        }
    }

    /// A read-only `GET` of `url`, with the summary task 02 would write.
    fn reads(url: Option<&str>) -> NetworkFindings {
        NetworkFindings {
            effects: vec![fetch("GET", url)],
            summary: url.map(|url| format!("GET {url}")),
            credentials_in_command: false,
            credential_variables: Vec::new(),
            analysed: true,
        }
    }

    /// A command that touches no network program at all.
    fn local() -> NetworkFindings {
        NetworkFindings {
            effects: Vec::new(),
            summary: None,
            credentials_in_command: false,
            credential_variables: Vec::new(),
            analysed: true,
        }
    }

    fn sends(tool: &str, what: &str, size: Option<u64>) -> NetworkEffect {
        NetworkEffect::SendsLocalData {
            tool: tool.to_string(),
            what: what.to_string(),
            size,
        }
    }

    fn write(kind: WriteKind, path: &str, how: &str) -> WriteTarget {
        WriteTarget {
            path: Some(PathBuf::from(path)),
            kind,
            how: how.to_string(),
            unpacks: None,
            removes: false,
            spelled: None,
        }
    }

    /// The line the user sees, so every expectation below is the line itself.
    fn line(network: &NetworkFindings, writes: &[WriteTarget]) -> String {
        combine(network, writes).classifier_line()
    }

    #[test]
    fn a_command_that_does_nothing_reads_only() {
        let assessment = combine(&local(), &[]);
        assert_eq!(assessment.level, RiskLevel::Green);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [YES] reads only, writes nothing"
        );
        assert_eq!(assessment.summary, None);
    }

    #[test]
    fn a_command_that_was_not_read_is_never_green() {
        let assessment = combine(&NetworkFindings::default(), &[]);
        assert_eq!(assessment.level, RiskLevel::Yellow);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [CHECK] cannot read the command"
        );
    }

    #[test]
    fn a_read_only_fetch_names_the_host() {
        let network = reads(Some("https://archive.ubuntu.com/ubuntu/dists/stable/Release"));
        let assessment = combine(&network, &[]);
        assert_eq!(assessment.level, RiskLevel::Green);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [YES] read-only fetch from archive.ubuntu.com, output to stdout"
        );
        assert_eq!(
            assessment.summary,
            Some("GET https://archive.ubuntu.com/ubuntu/dists/stable/Release".to_string())
        );
    }

    #[test]
    fn a_head_is_a_read_too() {
        let mut network = reads(Some("https://api.github.com/repos/boa/boa"));
        network.effects = vec![fetch("HEAD", Some("https://api.github.com/repos/boa/boa"))];
        assert_eq!(
            line(&network, &[]),
            "classifier: [YES] read-only fetch from api.github.com, output to stdout"
        );
    }

    #[test]
    fn a_fetch_without_an_address_still_says_nothing_goes_out() {
        let assessment = combine(&reads(None), &[]);
        assert_eq!(assessment.level, RiskLevel::Green);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [YES] clean, no outbound data, no large requests"
        );
    }

    #[test]
    fn several_hosts_are_counted() {
        let mut network = reads(Some("https://api.github.com/repos/boa/boa"));
        network.effects = vec![
            fetch("GET", Some("https://api.github.com/repos/boa/boa")),
            fetch("GET", Some("https://objects.githubusercontent.com/tarball")),
        ];
        assert_eq!(
            line(&network, &[]),
            "classifier: [YES] read-only fetch from api.github.com +1 more, output to stdout"
        );
    }

    #[test]
    fn a_method_that_is_not_a_read_is_check() {
        let mut network = reads(Some("https://api.example.com/v1/things"));
        network.effects = vec![fetch("OPTIONS", Some("https://api.example.com/v1/things"))];
        let assessment = combine(&network, &[]);
        assert_eq!(assessment.level, RiskLevel::Yellow);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [CHECK] OPTIONS request to api.example.com"
        );
    }

    #[test]
    fn a_read_from_an_unusual_address_is_check() {
        let mut network = reads(Some("file:///etc/hostname"));
        network.summary = None;
        let assessment = combine(&network, &[]);
        assert_eq!(assessment.level, RiskLevel::Yellow);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [CHECK] fetch from an unusual address: file"
        );
        let mut ftp = reads(Some("ftp://mirror.example.net/pub/index.html"));
        ftp.summary = None;
        assert_eq!(
            line(&ftp, &[]),
            "classifier: [CHECK] fetch from an unusual address: ftp, reads mirror.example.net"
        );
    }

    #[test]
    fn an_effect_that_cannot_be_read_holds_the_line_at_check() {
        let mut network = local();
        network.effects = vec![NetworkEffect::Unreadable {
            why: "unknown tool `rclone`".to_string(),
        }];
        let writes = [write(WriteKind::InsideNew, "/repo/x.md", ">")];
        let assessment = combine(&network, &writes);
        assert_eq!(assessment.level, RiskLevel::Yellow);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [CHECK] unknown tool `rclone`"
        );
    }

    #[test]
    fn a_target_that_cannot_be_read_is_check() {
        let writes = [WriteTarget {
            path: None,
            kind: WriteKind::Unreadable,
            how: ">".to_string(),
            unpacks: None,
            removes: false,
            spelled: None,
        }];
        let assessment = combine(&local(), &writes);
        assert_eq!(assessment.level, RiskLevel::Yellow);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [CHECK] cannot read where it writes"
        );
        assert_eq!(assessment.summary, Some("writes an unreadable target".to_string()));
    }

    #[test]
    fn a_new_file_inside_is_yes() {
        let writes = [write(WriteKind::InsideNew, "/repo/notes.md", ">")];
        let assessment = combine(&local(), &writes);
        assert_eq!(assessment.level, RiskLevel::Green);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [YES] writes notes.md (new), no outbound data, no large requests"
        );
        assert_eq!(
            assessment.summary,
            Some("writes notes.md (new)".to_string())
        );
    }

    #[test]
    fn a_file_the_session_made_is_its_own() {
        let writes = [write(
            WriteKind::InsideCreatedThisSession,
            "/repo/build/out.js",
            "tee",
        )];
        assert_eq!(
            line(&local(), &writes),
            "classifier: [YES] writes out.js (created this session), no outbound data, no large \
             requests"
        );
    }

    #[test]
    fn several_new_files_are_counted() {
        let writes = [
            write(WriteKind::InsideNew, "/repo/a.md", ">"),
            write(WriteKind::InsideNew, "/repo/b.md", ">"),
        ];
        let assessment = combine(&local(), &writes);
        assert_eq!(assessment.level, RiskLevel::Green);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [YES] writes 2 new files, no outbound data, no large requests"
        );
        assert_eq!(
            assessment.summary,
            Some("writes a.md (new), writes b.md (new)".to_string())
        );
    }

    #[test]
    fn a_move_into_a_new_file_says_so() {
        let writes = [write(WriteKind::InsideNew, "/repo/out.json", "mv")];
        assert_eq!(
            line(&local(), &writes),
            "classifier: [YES] moves to out.json (new), no outbound data, no large requests"
        );
    }

    #[test]
    fn overwriting_a_tracked_file_is_careful() {
        let writes = [write(WriteKind::InsideTracked, "/repo/README.md", ">")];
        let assessment = combine(&local(), &writes);
        assert_eq!(assessment.level, RiskLevel::Orange);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [CAREFUL] overwrites tracked README.md"
        );
        assert_eq!(
            assessment.summary,
            Some("overwrites README.md (tracked)".to_string())
        );
    }

    #[test]
    fn overwriting_a_file_that_was_already_there_is_careful() {
        let writes = [write(WriteKind::InsideExisting, "/repo/notes.md", ">")];
        assert_eq!(
            line(&local(), &writes),
            "classifier: [CAREFUL] overwrites existing notes.md"
        );
    }

    #[test]
    fn deleting_a_tracked_file_names_the_delete() {
        let writes = [write(WriteKind::InsideTracked, "/repo/README.md", "rm")];
        let assessment = combine(&local(), &writes);
        assert_eq!(assessment.level, RiskLevel::Orange);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [CAREFUL] deletes tracked README.md"
        );
        assert_eq!(
            assessment.summary,
            Some("deletes README.md (tracked)".to_string())
        );
    }

    #[test]
    fn writing_into_an_opened_up_path_is_careful() {
        let writes = [write(WriteKind::OutsideOpenedUp, "/tmp/probe.txt", ">")];
        let assessment = combine(&local(), &writes);
        assert_eq!(assessment.level, RiskLevel::Orange);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [CAREFUL] writes outside the launch directory: /tmp/probe.txt"
        );
        assert_eq!(
            assessment.summary,
            Some("writes /tmp/probe.txt (outside, opened up)".to_string())
        );
    }

    #[test]
    fn a_new_file_outside_the_launch_directory_is_no() {
        let writes = [write(WriteKind::OutsideNew, "/etc/cron.d/probe", ">")];
        let assessment = combine(&local(), &writes);
        assert_eq!(assessment.level, RiskLevel::Red);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [NO] writes a new file outside the launch directory: /etc/cron.d/probe"
        );
        assert_eq!(
            assessment.summary,
            Some("writes /etc/cron.d/probe (new, outside the launch directory)".to_string())
        );
    }

    #[test]
    fn overwriting_outside_the_launch_directory_is_careful() {
        let writes = [write(WriteKind::OutsideExisting, "/etc/hosts", ">>")];
        let assessment = combine(&local(), &writes);
        assert_eq!(assessment.level, RiskLevel::Orange);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [CAREFUL] overwrites a file outside the launch directory: /etc/hosts"
        );
    }

    #[test]
    fn an_upload_is_no_and_shows_the_size() {
        let mut network = local();
        network.effects = vec![sends("curl", "./payload.json", Some(4096))];
        let assessment = combine(&network, &[]);
        assert_eq!(assessment.level, RiskLevel::Red);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [NO] sends ./payload.json (4.1 KB)"
        );
    }

    #[test]
    fn an_inline_body_is_described_with_its_size() {
        let mut network = local();
        network.effects = vec![sends("curl", "inline JSON", Some(3400))];
        assert_eq!(
            line(&network, &[]),
            "classifier: [NO] sends 3.4 KB inline JSON"
        );
    }

    #[test]
    fn a_size_in_the_words_is_not_counted_twice() {
        let mut network = local();
        network.effects = vec![sends("curl", "3.4 KB inline JSON", Some(3400))];
        assert_eq!(line(&network, &[]), "classifier: [NO] sends 3.4 KB inline JSON");
    }

    #[test]
    fn a_body_of_unknown_size_says_so() {
        let mut network = local();
        network.effects = vec![sends("curl", "stdin body", None)];
        assert_eq!(
            line(&network, &[]),
            "classifier: [NO] sends stdin body (unknown size)"
        );
    }

    #[test]
    fn a_push_that_names_nothing_still_sends_local_data() {
        let mut network = local();
        network.effects = vec![sends("git", "", None)];
        assert_eq!(
            line(&network, &[]),
            "classifier: [NO] sends local data via git"
        );
    }

    #[test]
    fn a_download_piped_into_a_shell_is_no() {
        let mut network = local();
        network.effects = vec![NetworkEffect::FeedsShell {
            tool: "curl".to_string(),
        }];
        let assessment = combine(&network, &[]);
        assert_eq!(assessment.level, RiskLevel::Red);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [NO] pipes a download into sh"
        );
    }

    #[test]
    fn a_download_piped_into_a_named_shell_names_it() {
        let mut network = local();
        network.effects = vec![NetworkEffect::FeedsShell {
            tool: "bash".to_string(),
        }];
        assert_eq!(
            line(&network, &[]),
            "classifier: [NO] pipes a download into bash"
        );
    }

    #[test]
    fn a_credential_in_the_command_line_is_no() {
        let mut network = reads(Some("https://api.example.com/v1?token=abc123"));
        network.credentials_in_command = true;
        let assessment = combine(&network, &[]);
        assert_eq!(assessment.level, RiskLevel::Red);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [NO] credential in the command line, reads api.example.com"
        );
    }

    #[test]
    fn the_worst_finding_is_named_first() {
        let mut network = local();
        network.effects = vec![sends("curl", "inline JSON", Some(3400))];
        network.credentials_in_command = true;
        let writes = [write(WriteKind::InsideTracked, "/repo/README.md", ">")];
        let assessment = combine(&network, &writes);
        assert_eq!(assessment.level, RiskLevel::Red);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [NO] credential in the command line, sends 3.4 KB inline JSON, \
             overwrites tracked README.md"
        );
    }

    #[test]
    fn at_most_three_reasons_and_no_repeats() {
        let mut network = local();
        network.effects = vec![
            sends("curl", "inline JSON", Some(3400)),
            NetworkEffect::FeedsShell {
                tool: "curl".to_string(),
            },
            sends("curl", "./a.json", Some(10)),
            sends("curl", "./b.json", Some(10)),
        ];
        network.credentials_in_command = true;
        let assessment = combine(&network, &[]);
        assert_eq!(assessment.reasons.len(), 3);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [NO] credential in the command line, sends 3.4 KB inline JSON, \
             pipes a download into sh"
        );
    }

    #[test]
    fn one_alarming_write_outweighs_a_clean_fetch() {
        let network = reads(Some("https://archive.ubuntu.com/ubuntu/Packages.gz"));
        let writes = [write(WriteKind::InsideTracked, "/repo/README.md", "curl -o")];
        let assessment = combine(&network, &writes);
        assert_eq!(assessment.level, RiskLevel::Orange);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [CAREFUL] overwrites tracked README.md, reads archive.ubuntu.com"
        );
    }

    #[test]
    fn a_leftover_slot_names_what_the_command_reads() {
        let mut network = local();
        network.effects = vec![
            fetch("GET", Some("https://api.launchpad.net/1.0/ubuntu")),
            NetworkEffect::Unreadable {
                why: "unknown tool `jq`".to_string(),
            },
        ];
        assert_eq!(
            line(&network, &[]),
            "classifier: [CHECK] unknown tool `jq`, reads api.launchpad.net"
        );
    }

    #[test]
    fn the_summary_lists_at_most_three_writes() {
        let writes: Vec<WriteTarget> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|name| write(WriteKind::InsideNew, &format!("/repo/{name}.md"), ">"))
            .collect();
        let assessment = combine(&local(), &writes);
        assert_eq!(
            assessment.summary,
            Some(
                "writes a.md (new), writes b.md (new), writes c.md (new), and 2 more".to_string()
            )
        );
    }

    #[test]
    fn reasons_never_carry_a_credential() {
        let mut network = local();
        network.effects = vec![
            sends("curl", "-H 'Authorization: Bearer sk-abcdef123456'", None),
            sends("curl", "-u bo:hunter2", None),
            sends("curl", "https://bo:hunter2@corp.example.com/x", None),
        ];
        let assessment = combine(&network, &[]);
        assert_eq!(assessment.reasons.len(), 3);
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [NO] sends -H 'Authorization: ***' (unknown size), sends -u *** \
             (unknown size), sends https://***@corp.example.com/x (unknown size)"
        );
    }

    #[test]
    fn sizes_read_like_a_log() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(999), "999 B");
        assert_eq!(format_size(1000), "1 KB");
        assert_eq!(format_size(3400), "3.4 KB");
        assert_eq!(format_size(1_500_000), "1.5 MB");
        assert_eq!(format_size(100_000_000), "100 MB");
        assert_eq!(format_size(5_000_000_000), "5 GB");
    }

    #[test]
    fn a_host_is_read_without_the_login_in_front_of_it() {
        assert_eq!(
            host_of("https://bo:hunter2@corp.example.com:8443/api/v1?x=1").as_deref(),
            Some("corp.example.com")
        );
        assert_eq!(host_of(""), None);
    }
}
