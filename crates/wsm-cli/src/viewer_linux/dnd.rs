//! `text/uri-list` encoding for host drag and drop (RFC 2483 lists of `file://` URIs), shared
//! by the Wayland drop target and the macOS -> host drag source.

use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

/// Local file paths from a `text/uri-list` payload. Comments, non-`file` URIs and remote
/// hosts are skipped; percent escapes are decoded byte-wise (paths need not be UTF-8).
pub fn parse_uri_list(data: &[u8]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in data.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let line = trim_ascii(line);
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let Some(rest) = strip_prefix_ignore_case(line, b"file://") else {
            continue;
        };
        // `file:///path` (empty host) or `file://localhost/path`.
        let path = if rest.starts_with(b"/") {
            rest
        } else if let Some(p) = strip_prefix_ignore_case(rest, b"localhost/") {
            &rest[rest.len() - p.len() - 1..]
        } else {
            continue;
        };
        let Some(bytes) = percent_decode(path) else {
            continue;
        };
        out.push(PathBuf::from(std::ffi::OsString::from_vec(bytes)));
    }
    out
}

/// `text/uri-list` payload for absolute local paths (CRLF line ends, per RFC 2483).
pub fn file_uri_list(paths: &[PathBuf]) -> String {
    let mut s = String::new();
    for p in paths {
        s.push_str("file://");
        s.push_str(&percent_encode_path(p));
        s.push_str("\r\n");
    }
    s
}

fn percent_encode_path(p: &Path) -> String {
    let mut s = String::new();
    for &b in p.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~!$&'()*+,;=:@".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

fn percent_decode(s: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            let v = u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?;
            out.push(v);
            i += 3;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    Some(out)
}

fn trim_ascii(mut s: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = s {
        if !first.is_ascii_whitespace() {
            break;
        }
        s = rest;
    }
    while let [rest @ .., last] = s {
        if !last.is_ascii_whitespace() {
            break;
        }
        s = rest;
    }
    s
}

fn strip_prefix_ignore_case<'a>(s: &'a [u8], prefix: &[u8]) -> Option<&'a [u8]> {
    (s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix)).then(|| &s[prefix.len()..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_local_file_uris_and_skips_the_rest() {
        let data = b"# comment\r\nfile:///home/u/My%20File.txt\r\nFILE://localhost/tmp/a%2Bb\r\n\
            https://example.com/x\r\nfile://otherhost/etc/passwd\r\n\r\nfile:///bad%2\r\nfile:///t%C3%A9st\n";
        let paths = parse_uri_list(data);
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/home/u/My File.txt"),
                PathBuf::from("/tmp/a+b"),
                PathBuf::from("/t\u{e9}st"),
            ]
        );
    }

    #[test]
    fn encodes_and_round_trips_paths() {
        let paths = vec![PathBuf::from("/tmp/Orchard Drops/r\u{e9}sum\u{e9} #1.pdf"), PathBuf::from("/a/b%c")];
        let list = file_uri_list(&paths);
        assert_eq!(
            list,
            "file:///tmp/Orchard%20Drops/r%C3%A9sum%C3%A9%20%231.pdf\r\nfile:///a/b%25c\r\n"
        );
        assert_eq!(parse_uri_list(list.as_bytes()), paths);
    }
}
