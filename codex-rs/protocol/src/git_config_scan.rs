//! boa-codex: which of git's own configuration files confined commands may read.
//!
//! Without the user's git configuration git has no identity (commits fail), no credential
//! helper setting, and cargo stops with "Could not read repository exclude". The files are
//! readable by default, unless one of them holds a secret: a configuration file is scanned
//! first and left unreadable when it does. This runs once, at startup, in Codex itself.

use std::path::Path;
use std::path::PathBuf;

use codex_utils_absolute_path::AbsolutePathBuf;

/// Larger configuration files are not scanned, and so not granted.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// A userinfo without a password that is at least this long is taken for a token
/// (`https://ghp_...@github.com/`).
const TOKEN_USERINFO_LEN: usize = 20;

/// Where git looks for its global configuration, as Codex was started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitConfigLocations {
    pub home: PathBuf,
    /// `$GIT_CONFIG_GLOBAL`, which replaces `~/.gitconfig`.
    pub git_config_global: Option<PathBuf>,
    /// `$XDG_CONFIG_HOME`; `~/.config` when unset.
    pub xdg_config_home: Option<PathBuf>,
}

impl GitConfigLocations {
    /// From the environment; `None` without a home directory.
    pub fn from_env() -> Option<Self> {
        let absolute = |name: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        Some(Self {
            home: absolute("HOME")?,
            git_config_global: absolute("GIT_CONFIG_GLOBAL"),
            xdg_config_home: absolute("XDG_CONFIG_HOME"),
        })
    }
}

/// A configuration file that is not granted, and the rule it matched. Never the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedGitConfig {
    pub path: PathBuf,
    pub rule: &'static str,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitConfigReadRoots {
    /// Files commands may read.
    pub granted: Vec<AbsolutePathBuf>,
    /// Configuration files that hold a secret and stay unreadable.
    pub blocked: Vec<BlockedGitConfig>,
}

/// The git configuration files to make readable: the global configuration, the default
/// ignore and attributes files next to it, the files it names in `core.excludesFile` and
/// `core.attributesFile`, and the files it includes (one level deep; `includeIf` is not
/// followed). Only regular files that exist, and never one that resolves outside the
/// user's home.
pub fn git_config_read_roots(locations: &GitConfigLocations) -> GitConfigReadRoots {
    let mut roots = GitConfigReadRoots::default();
    let Ok(home) = locations.home.canonicalize() else {
        return roots;
    };
    let global = locations
        .git_config_global
        .clone()
        .unwrap_or_else(|| locations.home.join(".gitconfig"));
    let xdg_git = locations
        .xdg_config_home
        .clone()
        .unwrap_or_else(|| locations.home.join(".config"))
        .join("git");

    let mut plain_files = vec![xdg_git.join("ignore"), xdg_git.join("attributes")];
    let mut included = Vec::new();
    for config in [global, xdg_git.join("config")] {
        if let Some(pointers) = scan_config(&config, &home, locations, &mut roots) {
            plain_files.extend(pointers.plain_files);
            included.extend(pointers.includes);
        }
    }
    for config in included {
        // One level deep: what an included file includes in turn is not followed.
        if let Some(pointers) = scan_config(&config, &home, locations, &mut roots) {
            plain_files.extend(pointers.plain_files);
        }
    }
    for file in plain_files {
        grant(&file, &home, &mut roots);
    }
    roots
}

/// Files a configuration file points to.
#[derive(Default)]
struct Pointers {
    /// Ignore and attributes files: no configuration, so not scanned.
    plain_files: Vec<PathBuf>,
    includes: Vec<PathBuf>,
}

/// `path` and what it resolves to, if it is a regular file inside `home`.
fn inside_home(path: &Path, home: &Path) -> Option<Vec<PathBuf>> {
    if !path.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return None;
    }
    let canonical = path.canonicalize().ok()?;
    if !canonical.starts_with(home) {
        return None;
    }
    let mut paths = vec![path.to_path_buf()];
    if canonical != path {
        paths.push(canonical);
    }
    Some(paths)
}

fn grant(path: &Path, home: &Path, roots: &mut GitConfigReadRoots) -> bool {
    let Some(paths) = inside_home(path, home) else {
        return false;
    };
    for path in paths {
        if let Ok(path) = AbsolutePathBuf::from_absolute_path(path)
            && !roots.granted.contains(&path)
        {
            roots.granted.push(path);
        }
    }
    true
}

/// Grants `path` if it is a configuration file without secrets, and returns what it
/// points to. A file with a secret is recorded as blocked and not followed.
fn scan_config(
    path: &Path,
    home: &Path,
    locations: &GitConfigLocations,
    roots: &mut GitConfigReadRoots,
) -> Option<Pointers> {
    inside_home(path, home)?;
    if roots.blocked.iter().any(|blocked| blocked.path == path) {
        return None;
    }
    let mut block = |rule| {
        roots.blocked.push(BlockedGitConfig {
            path: path.to_path_buf(),
            rule,
        });
    };
    if path
        .metadata()
        .is_ok_and(|metadata| metadata.len() > MAX_CONFIG_BYTES)
    {
        block("it is too large to check for secrets");
        return None;
    }
    let Ok(contents) = std::fs::read_to_string(path) else {
        block("it could not be read as text to check for secrets");
        return None;
    };
    if let Some(rule) = secret_rule(&contents) {
        block(rule);
        return None;
    }
    grant(path, home, roots);

    let mut pointers = Pointers::default();
    for item in parse(&contents) {
        let expanded = || expand(&item.value, &locations.home, path.parent());
        match (item.section.as_str(), item.key.as_str()) {
            ("core", "excludesfile" | "attributesfile") => pointers.plain_files.extend(expanded()),
            ("include", "path") => pointers.includes.extend(expanded()),
            _ => {}
        }
    }
    Some(pointers)
}

/// A path as git reads it from a configuration value: `~/` is the home directory and a
/// relative path is relative to the file that names it.
fn expand(value: &str, home: &Path, relative_to: Option<&Path>) -> Option<PathBuf> {
    if value.is_empty() {
        return None;
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return Some(home.join(rest));
    }
    let path = Path::new(value);
    if path.is_absolute() {
        Some(path.to_path_buf())
    } else {
        relative_to.map(|dir| dir.join(path))
    }
}

/// The reason a git configuration file must not be readable by commands, if any. The
/// text names the rule that matched and never the value.
pub fn secret_rule(contents: &str) -> Option<&'static str> {
    let items = parse(contents);
    if items.iter().any(|item| item.key.contains("extraheader")) {
        return Some("an `extraheader` key, which usually carries an authorization header");
    }
    // Anywhere in the file, comments included: a token that is commented out is still one.
    if has_credential_url(contents) {
        return Some("a URL with a password or token in it");
    }
    if items.iter().any(|item| {
        item.section == "credential"
            && item.key == "helper"
            && item.value.split_whitespace().next() == Some("store")
    }) {
        return Some("`credential.helper = store`, which keeps passwords in a plain file");
    }
    if items.iter().any(|item| {
        ["password", "token", "secret"]
            .iter()
            .any(|word| item.key.contains(word))
    }) {
        return Some("a key named like a password, token or secret");
    }
    None
}

/// Whether `text` has a URL whose userinfo holds a password (`scheme://user:secret@host`)
/// or is long enough to be a token (`scheme://token@host`). Also used for the AWS
/// configuration file, whose `sso_start_url` is the same shape.
pub(crate) fn has_credential_url(text: &str) -> bool {
    let mut rest = text;
    while let Some(position) = rest.find("://") {
        let has_scheme = rest[..position]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric());
        rest = &rest[position + 3..];
        if !has_scheme {
            continue;
        }
        let authority = rest
            .split(|c: char| c.is_whitespace() || matches!(c, '/' | '"' | '\'' | '?' | '#' | ']'))
            .next()
            .unwrap_or_default();
        let Some((userinfo, _host)) = authority.rsplit_once('@') else {
            continue;
        };
        let has_password = userinfo
            .split_once(':')
            .is_some_and(|(_, password)| !password.is_empty());
        if has_password || userinfo.len() >= TOKEN_USERINFO_LEN {
            return true;
        }
    }
    false
}

/// One `key = value` of a git configuration file. Section and key are lowercased, as git
/// compares them without case.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Item {
    section: String,
    key: String,
    value: String,
}

/// A line-based reader of git's configuration syntax: `[section]` and
/// `[section "subsection"]` headers, `key = value` and bare `key` lines, `#` and `;`
/// comments, quoted values, and lines continued with a trailing backslash. Good enough to
/// find keys and the paths they name; it does not validate.
fn parse(contents: &str) -> Vec<Item> {
    let mut items = Vec::new();
    let mut section = String::new();
    let mut pending = String::new();
    for line in contents.lines() {
        if let Some(continued) = line.strip_suffix('\\') {
            pending.push_str(continued);
            continue;
        }
        pending.push_str(line);
        let logical = std::mem::take(&mut pending);
        let mut text = logical.trim();
        if text.starts_with(['#', ';']) {
            continue;
        }
        if let Some(header) = text.strip_prefix('[') {
            let Some(end) = header_end(header) else {
                continue;
            };
            // `[section "subsection"]` and the old `[section.subsection]`: the section is
            // the first word either way.
            section = header[..end]
                .split(|c: char| c.is_whitespace() || matches!(c, '.' | '"'))
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            text = header[end + 1..].trim();
        }
        if text.is_empty() || text.starts_with(['#', ';']) {
            continue;
        }
        let (key, value) = match text.split_once('=') {
            Some((key, value)) => (key, parse_value(value)),
            None => (text.split(['#', ';']).next().unwrap_or(text), String::new()),
        };
        items.push(Item {
            section: section.clone(),
            key: key.trim().to_ascii_lowercase(),
            value,
        });
    }
    items
}

/// The position of the `]` that closes a section header, skipping a quoted subsection.
fn header_end(header: &str) -> Option<usize> {
    let mut quoted = false;
    let mut escaped = false;
    for (position, c) in header.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ']' if !quoted => return Some(position),
            _ => {}
        }
    }
    None
}

/// A value without its quotes, escapes and trailing comment.
fn parse_value(raw: &str) -> String {
    let mut value = String::new();
    let mut quoted = false;
    let mut chars = raw.trim_start().chars();
    // Length of `value` up to the last character that is not unquoted whitespace.
    let mut kept = 0;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                match chars.next() {
                    Some('n') => value.push('\n'),
                    Some('t') => value.push('\t'),
                    Some(other) => value.push(other),
                    None => {}
                }
                kept = value.len();
            }
            '"' => {
                quoted = !quoted;
                kept = value.len();
            }
            '#' | ';' if !quoted => break,
            c => {
                value.push(c);
                if quoted || !c.is_whitespace() {
                    kept = value.len();
                }
            }
        }
    }
    value.truncate(kept);
    value
}

/// boa-codex: one variable of a git configuration file, as git itself reads it. Used by
/// the git remote broker, which decides from a repository's own configuration whether
/// running git outside the sandbox is safe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigEntry {
    /// Lowercased: git compares section names without case.
    pub section: String,
    /// `origin` in `[remote "origin"]`, case kept. The old `[remote.origin]` form is
    /// lowercased, as git does.
    pub subsection: Option<String>,
    /// Lowercased.
    pub key: String,
    /// `None` for a key without `=`, which git reads as a true boolean.
    pub value: Option<String>,
}

impl ConfigEntry {
    /// The value as git reads a boolean, or `None` when it is not one.
    pub fn as_bool(&self) -> Option<bool> {
        let Some(value) = self.value.as_deref() else {
            return Some(true);
        };
        match value.to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" => Some(true),
            "false" | "no" | "off" | "" => Some(false),
            other => other.parse::<i64>().ok().map(|number| number != 0),
        }
    }
}

/// boa-codex: reads git's configuration syntax the way git's own parser does, and gives
/// up on anything git would not accept or that this reader does not model. Unlike
/// [`parse`], which only has to find paths and may guess, a caller of this one makes a
/// security decision from the result: a key this reader missed while git still sees it
/// (a comment line that ends in a backslash, an escaped backslash at the end of a value)
/// would be a hole. So it follows git's grammar character by character and fails closed.
pub fn parse_strict(contents: &str) -> Result<Vec<ConfigEntry>, &'static str> {
    if contents.contains('\0') {
        return Err("a NUL character");
    }
    let mut reader = StrictReader {
        chars: contents
            .strip_prefix('\u{feff}')
            .unwrap_or(contents)
            .chars()
            .peekable(),
        eof: false,
    };
    let mut entries = Vec::new();
    let mut section: Option<(String, Option<String>)> = None;
    let mut comment = false;
    loop {
        let c = reader.next();
        if c == '\n' {
            if reader.eof {
                return Ok(entries);
            }
            comment = false;
            continue;
        }
        if comment || is_git_space(c) {
            continue;
        }
        if matches!(c, '#' | ';') {
            comment = true;
            continue;
        }
        if c == '[' {
            section = Some(reader.header()?);
            continue;
        }
        if !c.is_ascii_alphabetic() {
            return Err("a line that is neither a section, a key nor a comment");
        }
        let Some((section, subsection)) = &section else {
            return Err("a key before the first section");
        };
        let mut key = String::from(c.to_ascii_lowercase());
        let mut c = reader.next();
        while !reader.eof && (c.is_ascii_alphanumeric() || c == '-') {
            key.push(c.to_ascii_lowercase());
            c = reader.next();
        }
        while matches!(c, ' ' | '\t') {
            c = reader.next();
        }
        let value = match c {
            '\n' => None,
            '=' => Some(reader.value()?),
            _ => return Err("a key that is not followed by `=`"),
        };
        entries.push(ConfigEntry {
            section: section.clone(),
            subsection: subsection.clone(),
            key,
            value,
        });
    }
}

/// What C's `isspace` accepts, which is what git's parser uses.
fn is_git_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

struct StrictReader<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
    eof: bool,
}

impl StrictReader<'_> {
    /// The next character: `\r\n` is one newline, and the end of the file reads as one.
    fn next(&mut self) -> char {
        match self.chars.next() {
            Some('\r') if self.chars.peek() == Some(&'\n') => {
                self.chars.next();
                '\n'
            }
            Some(c) => c,
            None => {
                self.eof = true;
                '\n'
            }
        }
    }

    /// A section header, after its `[`.
    fn header(&mut self) -> Result<(String, Option<String>), &'static str> {
        const BAD: &str = "a malformed section header";
        let mut name = String::new();
        let mut c;
        loop {
            c = self.next();
            if self.eof {
                return Err(BAD);
            }
            if c == ']' {
                if name.is_empty() {
                    return Err(BAD);
                }
                // The old `[section.subsection]` form.
                return Ok(match name.split_once('.') {
                    Some((section, subsection)) if !section.is_empty() => {
                        (section.to_string(), Some(subsection.to_string()))
                    }
                    Some(_) => return Err(BAD),
                    None => (name, None),
                });
            }
            if is_git_space(c) {
                break;
            }
            if !(c.is_ascii_alphanumeric() || matches!(c, '-' | '.')) {
                return Err(BAD);
            }
            name.push(c.to_ascii_lowercase());
        }
        // `[section "subsection"]`: the subsection keeps its case and may hold anything
        // but a newline.
        if name.is_empty() || name.contains('.') {
            return Err(BAD);
        }
        while is_git_space(c) {
            if c == '\n' {
                return Err(BAD);
            }
            c = self.next();
        }
        if c != '"' {
            return Err(BAD);
        }
        let mut subsection = String::new();
        loop {
            let mut c = self.next();
            if c == '\n' {
                return Err(BAD);
            }
            if c == '"' {
                break;
            }
            if c == '\\' {
                c = self.next();
                if c == '\n' {
                    return Err(BAD);
                }
            }
            subsection.push(c);
        }
        if self.next() != ']' {
            return Err(BAD);
        }
        Ok((name, Some(subsection)))
    }

    /// A value, after its `=`, up to the end of the (possibly continued) line.
    fn value(&mut self) -> Result<String, &'static str> {
        let mut value = String::new();
        let mut quoted = false;
        let mut comment = false;
        // Whitespace inside the value, kept only when more of the value follows.
        let mut pending_space = String::new();
        loop {
            let c = self.next();
            if c == '\n' {
                if quoted {
                    return Err("a quoted value that does not end on its line");
                }
                return Ok(value);
            }
            if comment {
                continue;
            }
            if is_git_space(c) && !quoted {
                if !value.is_empty() {
                    pending_space.push(c);
                }
                continue;
            }
            if !quoted && matches!(c, ';' | '#') {
                comment = true;
                continue;
            }
            value.push_str(&pending_space);
            pending_space.clear();
            match c {
                '\\' => match self.next() {
                    // A backslash at the end of the line continues the value.
                    '\n' => {}
                    't' => value.push('\t'),
                    'b' => value.push('\x08'),
                    'n' => value.push('\n'),
                    escaped @ ('\\' | '"') => value.push(escaped),
                    _ => return Err("an unknown escape in a value"),
                },
                '"' => quoted = !quoted,
                c => value.push(c),
            }
        }
    }
}

#[cfg(test)]
#[path = "git_config_scan_tests.rs"]
mod tests;
