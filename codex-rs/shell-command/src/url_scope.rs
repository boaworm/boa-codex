//! boa-codex: a `curl` that only reads from this machine can be approved up to a point of
//! its URL.
//!
//! `curl` is otherwise remembered word for word ([`crate::exact_scope`]): it sends or
//! fetches whatever it is pointed at. A plain read from a loopback address is narrower than
//! that, so it gets the same "don't ask again" ladder other tools get, cut at the pieces of
//! its URL: `curl http://localhost:8188...`, `curl http://localhost:8188/userdata...`,
//! `curl http://localhost:8188/userdata?dir=workflows...`.
//!
//! What counts as a plain read is narrow on purpose:
//! - exactly one URL, written out in full, `http` or `https`, to `localhost`, `127.0.0.1`
//!   or `[::1]`, with no login in it, no `.`/`..` path piece (curl would fold it away, out
//!   from under the approved prefix), no backslash and none of curl's glob characters;
//! - only options that change what curl prints or how long it waits, plus `-X GET`/`HEAD`
//!   and request headers that are written out (not read from a file with `@`).
//!
//! Anything that sends data, writes a file, reads a config file, follows a redirect (which
//! could leave the machine) or names a proxy keeps the whole command line as before.
//!
//! The options are not part of what is remembered: none of the ones let through here
//! changes what is fetched or where it goes, so `curl -s URL` and `curl -sv -w ... URL`
//! are the same approval.

/// Hosts a URL may name: this machine only.
const LOOPBACK_HOSTS: &[&str] = &["localhost", "127.0.0.1", "[::1]"];

/// Short options that take no value and only change what curl prints, how it talks HTTP or
/// whether it fails on an error status.
const SHORT_FLAGS: &[char] = &['s', 'S', 'v', 'i', 'I', 'f', 'g', 'k', 'N', '4', '6'];

/// Short options whose value is the next word, or the rest of the same word.
const SHORT_WITH_VALUE: &[char] = &['w', 'H', 'm', 'X', 'A', 'e'];

/// Long options that take no value.
const LONG_FLAGS: &[&str] = &[
    "--silent",
    "--show-error",
    "--verbose",
    "--include",
    "--head",
    "--fail",
    "--fail-with-body",
    "--globoff",
    "--insecure",
    "--compressed",
    "--no-buffer",
    "--no-progress-meter",
    "--ipv4",
    "--ipv6",
    "--http1.0",
    "--http1.1",
    "--http2",
];

/// Long options whose value is the next word. curl has no `--name=value` form.
const LONG_WITH_VALUE: &[&str] = &[
    "--write-out",
    "--header",
    "--max-time",
    "--connect-timeout",
    "--request",
    "--user-agent",
    "--referer",
    "--retry",
    "--retry-delay",
    "--retry-max-time",
];

/// The pieces of the URL a loopback read of `curl` fetches: the origin, then one piece per
/// path segment (each starting with `/`), then the query (starting with `?`) if there is
/// one. `None` when the command is anything but such a read. `args` are the words after
/// `curl`; a `None` word is one only known at run time.
pub fn loopback_read_pieces(args: &[Option<String>]) -> Option<Vec<String>> {
    let mut url: Option<&str> = None;
    let mut index = 0;
    while index < args.len() {
        let word = args[index].as_deref()?;
        index += 1;
        if let Some(long) = word.strip_prefix("--") {
            if long.is_empty() {
                // `--` ends the options; a URL after it is still a URL, but nothing in a
                // plain read needs it.
                return None;
            }
            if LONG_FLAGS.contains(&word) {
                continue;
            }
            if LONG_WITH_VALUE.contains(&word) {
                let value = args.get(index)?.as_deref()?;
                index += 1;
                if !value_is_plain(word, value) {
                    return None;
                }
                continue;
            }
            return None;
        }
        if let Some(cluster) = word.strip_prefix('-') {
            if cluster.is_empty() {
                return None;
            }
            let mut chars = cluster.char_indices();
            while let Some((at, c)) = chars.next() {
                if SHORT_FLAGS.contains(&c) {
                    continue;
                }
                if !SHORT_WITH_VALUE.contains(&c) {
                    return None;
                }
                let rest = &cluster[at + c.len_utf8()..];
                let value = if rest.is_empty() {
                    let value = args.get(index)?.as_deref()?;
                    index += 1;
                    value
                } else {
                    rest
                };
                let option = match c {
                    'X' => "--request",
                    'H' => "--header",
                    _ => "",
                };
                if !value_is_plain(option, value) {
                    return None;
                }
                break;
            }
            continue;
        }
        if url.replace(word).is_some() {
            // More than one URL: each would need its own approval.
            return None;
        }
    }
    url_pieces(url?)
}

/// True for a value an option may be given in a plain read.
fn value_is_plain(option: &str, value: &str) -> bool {
    match option {
        "--request" => matches!(value, "GET" | "HEAD"),
        // `-H @file` reads the headers to send from a file.
        "--header" => !value.starts_with('@'),
        _ => true,
    }
}

/// `http://localhost:8188/userdata/x.json?dir=a` as `http://localhost:8188`, `/userdata`,
/// `/x.json`, `?dir=a`. `None` for anything but a plain loopback URL.
fn url_pieces(url: &str) -> Option<Vec<String>> {
    if url
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\\' | '{' | '}' | '#'))
    {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, rest) = rest.split_at(authority_end);
    if authority.contains('@') {
        return None;
    }
    let (host, port) = split_host_port(authority)?;
    let host = host.to_ascii_lowercase();
    if !LOOPBACK_HOSTS.contains(&host.as_str()) {
        return None;
    }
    // Brackets outside the host are curl's glob syntax.
    if rest.contains(['[', ']']) {
        return None;
    }
    let mut pieces = vec![match port {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    }];
    let (path, query) = match rest.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (rest, None),
    };
    if let Some(path) = path.strip_prefix('/') {
        for segment in path.split('/') {
            if is_dot_segment(segment) {
                return None;
            }
            pieces.push(format!("/{segment}"));
        }
    }
    if let Some(query) = query {
        pieces.push(format!("?{query}"));
    }
    Some(pieces)
}

/// `localhost:8188` as (`localhost`, `8188`), `[::1]:80` as (`[::1]`, `80`).
fn split_host_port(authority: &str) -> Option<(&str, Option<&str>)> {
    let (host, port) = if authority.starts_with('[') {
        let end = authority.find(']')? + 1;
        let (host, rest) = authority.split_at(end);
        match rest {
            "" => (host, None),
            _ => (host, Some(rest.strip_prefix(':')?)),
        }
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    if let Some(port) = port
        && (port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    Some((host, port))
}

/// `.` and `..`, also percent-encoded: curl and servers fold them away, so a URL with one
/// can reach outside the path it seems to name.
fn is_dot_segment(segment: &str) -> bool {
    let decoded = segment.to_ascii_lowercase().replace("%2e", ".");
    decoded == "." || decoded == ".."
}

/// True for a piece [`loopback_read_pieces`] made that continues the URL before it: it is
/// written right after that piece, without a space.
pub fn continues_url(previous: &str, piece: &str) -> bool {
    (piece.starts_with('/') || piece.starts_with('?'))
        && (previous.starts_with("http://")
            || previous.starts_with("https://")
            || previous.starts_with('/'))
}

/// A URL that [`crate::session_scope::scope_label`] wrote together, taken apart into the
/// pieces it was made of again; any other word as it is. Nothing is checked: this is for
/// comparing labels, never for deciding what an approval covers.
pub fn url_into_pieces(word: &str) -> Vec<String> {
    let Some(scheme_end) = word.find("://").filter(|_| {
        word.starts_with("http://") || word.starts_with("https://")
    }) else {
        return vec![word.to_string()];
    };
    let after = scheme_end + "://".len();
    let origin_end = word[after..]
        .find(['/', '?'])
        .map_or(word.len(), |at| after + at);
    let mut pieces = vec![word[..origin_end].to_string()];
    let rest = &word[origin_end..];
    let (path, query) = match rest.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (rest, None),
    };
    if let Some(path) = path.strip_prefix('/') {
        pieces.extend(path.split('/').map(|segment| format!("/{segment}")));
    }
    if let Some(query) = query {
        pieces.push(format!("?{query}"));
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces(command: &str) -> Option<Vec<String>> {
        let args: Vec<Option<String>> = command
            .split_whitespace()
            .map(|word| Some(word.to_string()))
            .collect();
        loopback_read_pieces(&args)
    }

    #[test]
    fn a_loopback_read_is_cut_into_url_pieces() {
        assert_eq!(
            pieces("-s http://localhost:8188/userdata/workflows/x.json?dir=a"),
            Some(vec![
                "http://localhost:8188".to_string(),
                "/userdata".to_string(),
                "/workflows".to_string(),
                "/x.json".to_string(),
                "?dir=a".to_string(),
            ])
        );
        assert_eq!(
            pieces("http://LOCALHOST:8188"),
            Some(vec!["http://localhost:8188".to_string()])
        );
        assert_eq!(
            pieces("-sw \\n%{http_code}\\n http://127.0.0.1/x"),
            Some(vec!["http://127.0.0.1".to_string(), "/x".to_string()])
        );
        assert_eq!(
            pieces("-XGET -H Accept:json -m 5 http://[::1]:80/a"),
            Some(vec!["http://[::1]:80".to_string(), "/a".to_string()])
        );
        assert!(pieces("-sv --max-time 3 https://localhost/").is_some());
    }

    #[test]
    fn anything_but_a_plain_loopback_read_stays_exact() {
        for command in [
            // Other hosts, also ones that only start like this machine.
            "https://example.com/x",
            "http://localhost.evil.com/x",
            "http://localhost:8188@evil.com/x",
            "http://192.168.1.5/x",
            // No scheme, another scheme.
            "localhost:8188/x",
            "file:///etc/passwd",
            "ftp://localhost/x",
            // Sends, writes, reads config, follows redirects, proxies.
            "-d x=1 http://localhost/x",
            "-F f=@secret http://localhost/x",
            "-T secret http://localhost/x",
            "-o out http://localhost/x",
            "-K cfg http://localhost/x",
            "-L http://localhost/x",
            "-x http://proxy http://localhost/x",
            "-X POST http://localhost/x",
            "-XPOST http://localhost/x",
            "-H @headers http://localhost/x",
            "--max-time=5 http://localhost/x",
            "--data x http://localhost/x",
            // Two URLs, none, globs, dot segments.
            "http://localhost/a http://localhost/b",
            "-s",
            "http://localhost/{a,b}",
            "http://localhost/x[1-3]",
            "http://localhost/a/../b",
            "http://localhost/a/%2E%2e/b",
            "http://localhost/a\\b",
            "http://localhost:x/a",
        ] {
            assert_eq!(pieces(command), None, "{command}");
        }
        assert_eq!(
            loopback_read_pieces(&[Some("-s".to_string()), None]),
            None,
            "a computed URL"
        );
    }

    #[test]
    fn a_url_written_together_comes_apart_into_the_same_pieces() {
        let url = "-s http://localhost:8188/userdata/x.json?dir=a";
        let made = pieces(url).expect("pieces");
        assert_eq!(url_into_pieces(&made.concat()), made);
        assert_eq!(url_into_pieces("curl"), vec!["curl".to_string()]);
    }

    #[test]
    fn url_pieces_are_written_together() {
        assert!(continues_url("http://localhost:8188", "/userdata"));
        assert!(continues_url("/userdata", "?dir=a"));
        assert!(!continues_url("curl", "/userdata"));
        assert!(!continues_url("ls", "/tmp"));
    }
}
