//! What `wsm diagnostics` hides before it writes a report that people attach to public issues:
//! the user name and home folder, the Apple Account, and network addresses. The same address gets
//! the same number everywhere in a report, so the logs can still be compared.
//!
//! Addresses of nobody in particular stay: loopback, QEMU's own guest network and broadcast.

use std::net::{Ipv4Addr, Ipv6Addr};

/// The values a report must not contain.
#[derive(Debug, Default)]
pub struct Private {
    pub username: String,
    /// The home folder, as the OS writes it.
    pub profile: String,
    /// Apple Account emails or phone numbers.
    pub apple_accounts: Vec<String>,
}

impl Private {
    /// `text` without the private values and network addresses.
    pub fn redact(&self, text: &str) -> String {
        let mut out = text.to_string();
        for account in self.apple_accounts.iter().map(|a| a.trim()).filter(|a| a.len() >= 2) {
            out = out.replace(account, "<apple-account>");
        }
        // TOML and JSON write each backslash twice, and QEMU logs may use forward slashes.
        let profile = self.profile.trim_end_matches(['/', '\\']);
        for needle in [profile.replace('\\', r"\\"), profile.into(), profile.replace('\\', "/"), self.username.clone()] {
            if needle.len() >= 2 {
                out = out.replace(&needle, "<redacted>");
            }
        }
        hide_addresses(&out)
    }
}

/// `text` with a numbered stand-in for each hardware and IP address.
fn hide_addresses(text: &str) -> String {
    let (mut macs, mut ips) = (Vec::new(), Vec::new());
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        hide_in_line(line, &mut macs, &mut ips, &mut out);
    }
    out
}

fn hide_in_line(line: &str, macs: &mut Vec<[u8; 6]>, ips: &mut Vec<String>, out: &mut String) {
    let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '-');
    let mut at = 0;
    while let Some(c) = line[at..].chars().next() {
        let len = line[at..].find(|c| !word(c)).unwrap_or(line.len() - at);
        if len == 0 {
            out.push(c);
            at += c.len_utf8();
            continue;
        }
        hide_in_word(&line[..at], &line[at..at + len], macs, ips, out);
        at += len;
    }
}

/// `word` holds only letters, digits, `.`, `:` and `-`, as an address with a port or a full stop
/// after it does. `line` is what comes before it.
fn hide_in_word(line: &str, word: &str, macs: &mut Vec<[u8; 6]>, ips: &mut Vec<String>, out: &mut String) {
    let mut at = 0;
    while at < word.len() {
        let starts = at == 0 || !word.as_bytes()[at - 1].is_ascii_alphanumeric();
        let found = starts
            .then(|| address_at(&word[at..], if at == 0 { line } else { &word[..at] }))
            .flatten()
            .filter(|(_, a)| !(matches!(a, Address::Hardware(_)) && continues_an_id(&word[..at])));
        let (len, name) = match found {
            Some((len, Address::Hardware(mac))) => (len, format!("<address {}>", number(macs, mac))),
            Some((len, Address::Ip(ip))) => (len, format!("<ip {}>", number(ips, ip))),
            Some((len, Address::Nobodys)) => (len, word[at..at + len].to_string()),
            None => {
                out.push(word.as_bytes()[at] as char);
                at += 1;
                continue;
            }
        };
        out.push_str(&name);
        at += len;
    }
}

/// Whether `before` ends with two hexadecimal digits and a separator, so what follows is the rest
/// of an ID with more groups than a hardware address.
fn continues_an_id(before: &str) -> bool {
    let Some(b) = before.strip_suffix([':', '-']) else { return false };
    let group = b.rsplit(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or_default();
    group.len() == 2 && group.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The place of `one` in `seen`, from 1.
fn number<T: PartialEq>(seen: &mut Vec<T>, one: T) -> usize {
    seen.iter().position(|s| *s == one).unwrap_or_else(|| {
        seen.push(one);
        seen.len() - 1
    }) + 1
}

enum Address {
    Hardware([u8; 6]),
    Ip(String),
    /// Looks like an address, and may stay.
    Nobodys,
}

/// The address `text` starts with, and its length. `before` is the text up to it.
fn address_at(text: &str, before: &str) -> Option<(usize, Address)> {
    if let Some((len, mac)) = hardware(text) {
        return Some((len, Address::Hardware(mac)));
    }
    if let Some((len, ip)) = ipv4(text) {
        let private = is_private_v4(ip, &text[len..], before);
        return Some((len, if private { Address::Ip(ip.to_string()) } else { Address::Nobodys }));
    }
    let v6 = text.find(|c: char| !c.is_ascii_hexdigit() && c != ':').unwrap_or(text.len());
    if text[v6..].starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return None;
    }
    // An IPv4 address at the end of an IPv6 one: `::ffff:192.0.2.1`.
    let last = text[..v6].rfind(':').map_or(0, |colon| colon + 1);
    if let Some((len, _)) = ipv4(&text[last..])
        && let Ok(ip) = text[..last + len].parse::<Ipv6Addr>()
    {
        // The rest of an address that is more than a written-out IPv4 one can still name a network.
        let address = if ip.to_ipv4().is_some_and(is_nobodys_v4) { Address::Nobodys } else { Address::Ip(ip.to_canonical().to_string()) };
        return Some((last + len, address));
    }
    // One colon at the end is the sentence's, two are the address's.
    let run = &text[..v6];
    let said = run.strip_suffix(':').filter(|r| !r.ends_with(':')).unwrap_or(run);
    let ip: Ipv6Addr = said.parse().ok()?;
    // `add::dead` can be a name in C++.
    let name = !said.bytes().any(|b| b.is_ascii_digit()) && said.split(':').filter(|g| !g.is_empty()).count() < 3;
    let nobodys = ip.is_loopback() || ip.is_unspecified() || ip.segments()[..4] == [0xfec0, 0, 0, 0];
    (!name && !nobodys).then(|| (said.len(), Address::Ip(ip.to_string())))
}

/// The IPv4 address `text` starts with, and its length. tcpdump writes a port as a fifth number.
fn ipv4(text: &str) -> Option<(usize, Ipv4Addr)> {
    let run = text.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(text.len());
    if text[run..].starts_with(|c: char| c.is_ascii_alphabetic()) && !text[..run].ends_with('.') {
        return None;
    }
    let said = text[..run].trim_end_matches('.');
    let ip = match said.match_indices('.').nth(3) {
        Some((dot, _)) if said[dot + 1..].parse::<u16>().is_ok() => &said[..dot],
        _ => said,
    };
    Some((ip.len(), ip.parse().ok()?))
}

fn is_nobodys_v4(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_unspecified() || ip.is_broadcast() || ip.octets()[..3] == [10, 0, 2]
}

/// Whether `ip` may tell where someone is. A public address can also be a version number with four
/// parts: a kernel's such as `6.6.87.2-microsoft-standard-WSL2`, or one that follows a word such
/// as `driverVersion`.
fn is_private_v4(ip: Ipv4Addr, after: &str, before: &str) -> bool {
    if is_nobodys_v4(ip) {
        return false;
    }
    if ip.is_private() || ip.is_link_local() {
        return true;
    }
    let before = before.to_ascii_lowercase();
    let word = before.trim_end_matches([' ', '\t', '"', '\'', '(', '=', ':']);
    // `driver=` is an option of QEMU, whose command line can hold an address.
    let version = !before.ends_with("driver=") && ["version", "driver", "vulkan"].iter().any(|w| word.ends_with(w));
    !version && !after.to_ascii_lowercase().starts_with("-microsoft")
}

/// A hardware address: six groups of hexadecimal digits between `:` or `-`. macOS leaves out a
/// group's leading zero between colons (`52:55:a:0:2:2`).
fn hardware(text: &str) -> Option<(usize, [u8; 6])> {
    let sep = text.chars().find(|c| !c.is_ascii_hexdigit()).filter(|c| matches!(c, ':' | '-'))?;
    let mut mac = [0; 6];
    let mut len = 0;
    for (i, byte) in mac.iter_mut().enumerate() {
        if i > 0 {
            len += text[len..].starts_with(sep).then_some(1)?;
        }
        let digits = text[len..].bytes().take_while(u8::is_ascii_hexdigit).count();
        if digits != 2 && !(digits == 1 && sep == ':') {
            return None;
        }
        *byte = u8::from_str_radix(&text[len..len + digits], 16).ok()?;
        len += digits;
    }
    let mut after = text[len..].chars();
    let more = match after.next() {
        // A seventh group: an IPv6 address, or a longer ID.
        Some(c) if c == sep => after.next().is_some_and(|c| c.is_ascii_hexdigit() || c == sep),
        Some(c) => c.is_ascii_alphanumeric(),
        None => false,
    };
    let nobodys = mac == [0; 6] || mac == [0xff; 6];
    (!more && !nobodys).then_some((len, mac))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn private() -> Private {
        Private {
            username: "Alice".into(),
            profile: r"C:\Users\ali~home".into(),
            apple_accounts: vec!["alice@example.com".into(), String::new()],
        }
    }

    #[test]
    fn hides_the_user_and_the_home_folder_however_it_is_written() {
        for raw in [
            r"Path: C:\Users\ali~home\x\Alice.log",
            r#"disk_image = "C:\\Users\\ali~home\\x\\Alice.qcow2""#,
            "file=C:/Users/ali~home/x/Alice.img",
        ] {
            let out = private().redact(raw);
            assert!(!out.contains("Alice") && !out.contains("ali~home"), "{out}");
            assert_eq!(out.matches("<redacted>").count(), 2, "{out}");
        }
        // Nothing known: nothing is replaced.
        assert_eq!(Private::default().redact("a text"), "a text");
    }

    #[test]
    fn hides_the_apple_account() {
        assert_eq!(private().redact(r#"account = "alice@example.com""#), r#"account = "<apple-account>""#);
    }

    #[test]
    fn numbers_addresses_across_the_report() {
        for (raw, want) in [
            ("peer 52:55:a:0:9:2 (192.168.7.1)\nmac=52:55:0A:00:09:02,", "peer <address 1> (<ip 1>)\nmac=<address 1>,"),
            ("at 192.168.7.1:5900. Then 203.0.113.9.", "at <ip 1>:5900. Then <ip 2>."),
            ("addr:52:55:0a:00:09:02", "addr:<address 1>"),
            ("02-00-0a-00-0b-0d: gone", "<address 1>: gone"),
            ("up 2001:db8::7: and fe80::1%en0", "up <ip 1>: and <ip 2>%en0"),
            ("1:2:3:4:5:6:7:8", "<ip 1>"),
            ("tcp:192.168.7.1:80-:81 é 192.168.7.1", "tcp:<ip 1>:80-:81 é <ip 1>"),
            ("driver 192.168.7.1", "driver <ip 1>"),
            ("-blockdev driver=nbd,server.host=203.0.113.9", "-blockdev driver=nbd,server.host=<ip 1>"),
            ("driver=203.0.113.9", "driver=<ip 1>"),
            ("QEMU version 10.1 connected to 203.0.113.9", "QEMU version 10.1 connected to <ip 1>"),
            ("version:203.0.113.9, driver at 203.0.113.9", "version:203.0.113.9, driver at <ip 1>"),
            ("203.0.113.9.443 > 10.0.2.15.5000: Flags", "<ip 1>.443 > 10.0.2.15.5000: Flags"),
            ("203.0.113.9.static.example", "<ip 1>.static.example"),
            ("::ffff:203.0.113.9 is 203.0.113.9.", "<ip 1> is <ip 1>."),
            ("[::ffff:203.0.113.9]:443 ::ffff:192.168.7.1:80", "[<ip 1>]:443 <ip 2>:80"),
            ("64:ff9b::203.0.113.9.443", "<ip 1>.443"),
            ("2001:db8:1:2:3:4:10.0.2.15", "<ip 1>"),
            ("tcp:203.0.113.9:80 add:203.0.113.9", "tcp:<ip 1>:80 add:<ip 1>"),
        ] {
            assert_eq!(hide_addresses(raw), want);
        }
    }

    #[test]
    fn keeps_what_only_looks_like_an_address() {
        for raw in [
            "127.0.0.1:47900 0.0.0.0 10.0.2.15 10.0.2.2:47906 255.255.255.255 ::1 fec0::2",
            "127.0.0.1.4444 10.0.2.15.80 ::ffff:127.0.0.1 ::ffff:10.0.2.15.80",
            "00:00:00:00:00:00 ff:ff:ff:ff:ff:ff",
            "12:34:56.789 2026-12-24T10:11:12Z 0000:02:00.0 10de:2204 046d:085e",
            "driverVersion = 31.0.15.4, Vulkan 1.4.32.0",
            r#""driver_version": "31.0.15.4" (Driver Version: 31.0.15.4) version 1.2.3.4.5"#,
            "Linux 6.6.87.2-microsoft-standard-WSL2",
            "Windows 11 (10.0.26100.4000) v1.2.3.4x",
            "std::add::dead IONScanManager::startScan()",
            "4a2b8c1d-0e3f-4a5b-8c6d-7e8f9a0b1c2d 01-02-03-04-05-06-07",
            "hostfwd=tcp:127.0.0.1:4444-:4444",
        ] {
            assert_eq!(hide_addresses(raw), raw);
        }
    }
}
