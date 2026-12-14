//! AirDrop through Owly (<https://github.com/t4t5/owly>, MIT), an open AWDL and AirDrop
//! implementation for Linux.
//!
//! macOS in the VM has no Wi-Fi radio, so AirDrop cannot run inside it. Instead wsmd runs Owly
//! on the host (inside WSL2 on Windows) with a supported Wi-Fi card: files an iPhone sends are
//! handed to macOS, and files macOS sends go out through Owly. This module is the protocol and
//! invocation side, with no processes or I/O: Owly's JSON Lines events (`docs/cli-json.md`),
//! the decisions written back to it, the command lines, path translation for WSL, and the shell
//! snippets that run inside macOS.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use wsm_core::{AirDropConfig, HostOs};

/// One JSON Lines event from `owly radio up|receive|browse --json`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
pub enum OwlyEvent {
    /// The radio is up, or the receiver is listening and announced.
    Ready,
    /// A sender asks to send `items`; answer within `timeout` seconds.
    Request {
        id: u64,
        sender: String,
        #[serde(default)]
        items: Vec<String>,
        #[serde(default = "default_timeout")]
        timeout: u64,
    },
    /// The sender withdrew, or the approval window passed.
    Withdrawn { id: u64 },
    /// Files were written to the receive folder (Owly's paths).
    Received { id: u64, paths: Vec<String> },
    /// Accepted links.
    Urls { id: u64, urls: Vec<String> },
    /// The transfer failed.
    Failed { id: u64, reason: String },
    /// `browse`: a device that can receive.
    Receiver {
        id: String,
        name: String,
        #[serde(default)]
        address: String,
    },
    /// An event this version does not know (Owly may add more).
    #[serde(other)]
    Other,
}

fn default_timeout() -> u64 {
    15
}

/// Parse one stdout line. Blank and non-JSON lines give `None`.
pub fn parse_event(line: &str) -> Option<OwlyEvent> {
    let line = line.trim();
    if !line.starts_with('{') {
        return None;
    }
    serde_json::from_str(line).ok()
}

/// The stdin line that answers request `id`.
pub fn decision_line(id: u64, accept: bool) -> String {
    format!("{{\"id\":{id},\"accept\":{accept}}}\n")
}

/// How Owly is started on this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwlyInvocation {
    /// Program and leading arguments (`["wsl.exe", "--", "owly"]`, `["owly"]`).
    pub prefix: Vec<String>,
    /// Owly runs inside WSL: host paths become `/mnt/<drive>/...`.
    pub wsl: bool,
    /// `--name` for every AirDrop command.
    pub name: Option<String>,
}

impl OwlyInvocation {
    /// From `[airdrop]`: the configured command, or the platform default.
    pub fn from_config(cfg: &AirDropConfig, host: HostOs) -> Self {
        let prefix = if cfg.command.is_empty() {
            match host {
                HostOs::Windows => vec!["wsl.exe".into(), "--".into(), "owly".into()],
                _ => vec!["owly".into()],
            }
        } else {
            cfg.command.clone()
        };
        // Either separator: the config may be shared between Windows and Linux hosts.
        let first = prefix
            .first()
            .and_then(|p| p.rsplit(['/', '\\']).next())
            .unwrap_or_default()
            .to_ascii_lowercase();
        Self {
            wsl: first == "wsl" || first == "wsl.exe",
            prefix,
            name: cfg.name.clone().filter(|n| !n.trim().is_empty()),
        }
    }

    /// Full argv for `args` (the first element is the program).
    pub fn argv(&self, args: &[String]) -> Vec<String> {
        let mut v = self.prefix.clone();
        v.extend(args.iter().cloned());
        v
    }

    fn named(&self, mut args: Vec<String>) -> Vec<String> {
        if let Some(n) = &self.name {
            args.push("--name".into());
            args.push(n.clone());
        }
        args
    }

    /// `owly radio up --json`: holds the radio until the process ends.
    pub fn radio_up(&self) -> Vec<String> {
        self.argv(&["radio".into(), "up".into(), "--json".into()])
    }

    /// `owly receive --json --dir <dir> [--accept]`.
    pub fn receive(&self, dir: &Path, accept_all: bool) -> Vec<String> {
        let mut a = vec!["receive".into(), "--json".into(), "--dir".into(), self.to_owly_path(dir)];
        if accept_all {
            a.push("--accept".into());
        }
        self.argv(&self.named(a))
    }

    /// `owly browse --json --seconds <n>`.
    pub fn browse(&self, seconds: u64) -> Vec<String> {
        let a = vec!["browse".into(), "--json".into(), "--seconds".into(), seconds.to_string()];
        self.argv(&self.named(a))
    }

    /// `owly send [--to <to>] -- <files>`.
    pub fn send(&self, files: &[PathBuf], to: Option<&str>) -> Vec<String> {
        let mut a = vec!["send".into()];
        if let Some(t) = to.filter(|t| !t.trim().is_empty()) {
            a.push("--to".into());
            a.push(t.to_string());
        }
        let mut a = self.named(a);
        a.push("--".into());
        a.extend(files.iter().map(|f| self.to_owly_path(f)));
        self.argv(&a)
    }

    /// `owly doctor`.
    pub fn doctor(&self) -> Vec<String> {
        self.argv(&["doctor".into()])
    }

    /// A host path as Owly sees it.
    pub fn to_owly_path(&self, p: &Path) -> String {
        if self.wsl {
            windows_to_wsl(p)
        } else {
            p.to_string_lossy().into_owned()
        }
    }

    /// A path Owly reported, as a host path.
    pub fn to_host_path(&self, p: &str) -> PathBuf {
        if self.wsl {
            wsl_to_windows(p).unwrap_or_else(|| PathBuf::from(p))
        } else {
            PathBuf::from(p)
        }
    }
}

/// `C:\a\b` -> `/mnt/c/a/b`. Other paths are returned with forward slashes.
pub fn windows_to_wsl(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let s = s.strip_prefix("//?/").unwrap_or(&s);
    let b = s.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        let drive = (b[0] as char).to_ascii_lowercase();
        format!("/mnt/{drive}/{}", s[2..].trim_start_matches('/'))
    } else {
        s.to_string()
    }
}

/// `/mnt/c/a/b` -> `C:\a\b`; `None` for paths outside `/mnt/<drive>`.
pub fn wsl_to_windows(path: &str) -> Option<PathBuf> {
    let rest = path.strip_prefix("/mnt/")?;
    let mut parts = rest.splitn(2, '/');
    let drive = parts.next()?;
    if drive.len() != 1 || !drive.as_bytes()[0].is_ascii_alphabetic() {
        return None;
    }
    let tail = parts.next().unwrap_or("").replace('/', "\\");
    Some(PathBuf::from(format!("{}:\\{tail}", drive.to_ascii_uppercase())))
}

/// A file name that is safe as a single path component on every host and in macOS, and that
/// the host bridge serves (`to-macos/<name>`): no separators, no control characters, no
/// leading dot, at most 200 bytes. Empty names become `AirDrop file`.
pub fn safe_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut out: String = base
        .chars()
        .map(|c| match c {
            ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    out = out.trim().trim_start_matches('.').to_string();
    while out.len() > 200 {
        out.pop();
    }
    if out.is_empty() { "AirDrop file".into() } else { out }
}

/// POSIX shell single-quoting.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// AppleScript string literal.
fn as_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// zsh run by orchard-agent in macOS: ask whether to accept a transfer. Prints `accept` or
/// `decline`; gives up (declines) after `seconds`.
pub fn ask_script(sender: &str, items: &[String], seconds: u64) -> String {
    let what = match items.len() {
        0 => "something".to_string(),
        1 => format!("\u{201c}{}\u{201d}", items[0]),
        n => format!("{n} items"),
    };
    let msg = format!("{sender} would like to share {what} with this Mac.");
    let script = format!(
        "display dialog {} with title \"AirDrop\" buttons {{\"Decline\", \"Accept\"}} default button \"Accept\" giving up after {}",
        as_string(&msg),
        seconds.max(1)
    );
    format!(
        "r=$(/usr/bin/osascript -e {} 2>/dev/null); case \"$r\" in *'button returned:Accept'*'gave up:false'*) echo accept;; *) echo decline;; esac",
        sh_quote(&script)
    )
}

/// zsh run by orchard-agent in macOS: download each staged file from the host bridge into
/// `~/Downloads` (keeping the name, adding ` 2`, ` 3`... when taken), then notify and reveal
/// the last one in Finder, as AirDrop does. Prints the saved paths, one per line.
/// `files` pairs the staged name on the bridge with the name to save as.
pub fn deliver_script(base_url: &str, files: &[(String, String)], sender: &str) -> String {
    let mut s = String::from("set -u; d=\"$HOME/Downloads\"; mkdir -p \"$d\"; last=\n");
    for (staged, name) in files {
        s.push_str(&format!(
            "n={}; u={}; f=\"$d/$n\"; i=2; while [ -e \"$f\" ]; do case \"$n\" in *.*) f=\"$d/${{n%.*}} $i.${{n##*.}}\";; *) f=\"$d/$n $i\";; esac; i=$((i+1)); done; \
if /usr/bin/curl -sf --max-time 600 -o \"$f\" \"$u\"; then /usr/bin/xattr -w com.apple.quarantine \"0081;$(printf %x $(date +%s));AirDrop;\" \"$f\" 2>/dev/null; echo \"$f\"; last=\"$f\"; fi\n",
            sh_quote(name),
            sh_quote(&format!("{base_url}/{}", pct_encode(staged))),
        ));
    }
    let note = format!(
        "display notification {} with title \"AirDrop\"",
        as_string(&format!("{sender} shared {} with this Mac.", match files.len() {
            1 => files[0].1.clone(),
            n => format!("{n} items"),
        }))
    );
    s.push_str(&format!(
        "if [ -n \"$last\" ]; then /usr/bin/osascript -e {} >/dev/null 2>&1; /usr/bin/open -R \"$last\" >/dev/null 2>&1; fi\n",
        sh_quote(&note)
    ));
    s
}

/// zsh run in macOS: show links an iPhone shared (Safari opens them only when clicked).
pub fn urls_script(sender: &str, urls: &[String]) -> String {
    let list = urls.join("\n");
    let script = format!(
        "set r to display dialog {} with title \"AirDrop\" buttons {{\"Ignore\", \"Open\"}} default button \"Open\" giving up after 60\nif button returned of r is \"Open\" then\nrepeat with u in paragraphs of {}\nopen location u\nend repeat\nend if",
        as_string(&format!("{sender} shared:\n{list}")),
        as_string(&list)
    );
    format!("/usr/bin/osascript -e {} >/dev/null 2>&1 || true", sh_quote(&script))
}

/// Percent-encode one URL path segment.
pub fn pct_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `orchard-airdrop`, the macOS command (and Finder Quick Action) that sends files through
/// the host's AirDrop radio.
pub const GUEST_SEND_SCRIPT: &str = include_str!("../../../scripts/orchard-airdrop.py");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_owly_events() {
        assert_eq!(parse_event(r#"{"event":"ready"}"#), Some(OwlyEvent::Ready));
        assert_eq!(
            parse_event(r#"{"event":"request","id":7,"sender":"Ann's iPhone","items":["photo.jpg"],"timeout":15}"#),
            Some(OwlyEvent::Request {
                id: 7,
                sender: "Ann's iPhone".into(),
                items: vec!["photo.jpg".into()],
                timeout: 15
            })
        );
        assert_eq!(
            parse_event(r#"{"event":"received","id":7,"paths":["/mnt/c/in/photo.jpg"],"extra":1}"#),
            Some(OwlyEvent::Received { id: 7, paths: vec!["/mnt/c/in/photo.jpg".into()] })
        );
        assert_eq!(
            parse_event(r#"{"event":"receiver","id":"0123456789ab","name":"iPhone","address":"[fe80::1%4]:8770"}"#),
            Some(OwlyEvent::Receiver {
                id: "0123456789ab".into(),
                name: "iPhone".into(),
                address: "[fe80::1%4]:8770".into()
            })
        );
        assert_eq!(parse_event(r#"{"event":"something-new","x":1}"#), Some(OwlyEvent::Other));
        assert_eq!(parse_event("owly: radio busy"), None);
        assert_eq!(decision_line(7, true), "{\"id\":7,\"accept\":true}\n");
    }

    #[test]
    fn builds_command_lines() {
        let mut cfg = AirDropConfig::default();
        let win = OwlyInvocation::from_config(&cfg, HostOs::Windows);
        assert!(win.wsl);
        assert_eq!(
            win.receive(Path::new(r"C:\Users\me\in"), false),
            ["wsl.exe", "--", "owly", "receive", "--json", "--dir", "/mnt/c/Users/me/in"]
        );
        assert_eq!(win.to_host_path("/mnt/c/Users/me/in/a b.jpg"), PathBuf::from(r"C:\Users\me\in\a b.jpg"));
        let linux = OwlyInvocation::from_config(&cfg, HostOs::Linux);
        assert!(!linux.wsl);
        assert_eq!(linux.radio_up(), ["owly", "radio", "up", "--json"]);
        cfg.name = Some("Orchard".into());
        cfg.command = vec!["/usr/local/bin/owly".into()];
        let named = OwlyInvocation::from_config(&cfg, HostOs::Linux);
        assert_eq!(
            named.send(&[PathBuf::from("/tmp/-x.pdf")], Some("Ann's iPhone")),
            ["/usr/local/bin/owly", "send", "--to", "Ann's iPhone", "--name", "Orchard", "--", "/tmp/-x.pdf"]
        );
        assert_eq!(
            named.browse(8),
            ["/usr/local/bin/owly", "browse", "--json", "--seconds", "8", "--name", "Orchard"]
        );
        cfg.command = vec!["C:\\Windows\\System32\\wsl.exe".into(), "-d".into(), "Ubuntu".into(), "--".into(), "owly".into()];
        assert!(OwlyInvocation::from_config(&cfg, HostOs::Windows).wsl);
    }

    #[test]
    fn translates_wsl_paths() {
        assert_eq!(windows_to_wsl(Path::new(r"D:\x\y.txt")), "/mnt/d/x/y.txt");
        assert_eq!(windows_to_wsl(Path::new(r"\\?\C:\x")), "/mnt/c/x");
        assert_eq!(wsl_to_windows("/mnt/d/x/y.txt"), Some(PathBuf::from(r"D:\x\y.txt")));
        assert_eq!(wsl_to_windows("/home/u/x"), None);
        assert_eq!(wsl_to_windows("/mnt/wsl/x"), None);
    }

    #[test]
    fn file_names_are_single_safe_components() {
        assert_eq!(safe_file_name("IMG_0001.HEIC"), "IMG_0001.HEIC");
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name("..\\a:b.txt"), "a_b.txt");
        assert_eq!(safe_file_name(".hidden"), "hidden");
        assert_eq!(safe_file_name("a\nb"), "a_b");
        assert_eq!(safe_file_name(""), "AirDrop file");
        assert_eq!(safe_file_name(".."), "AirDrop file");
        assert!(safe_file_name(&"é".repeat(300)).len() <= 200);
    }

    #[test]
    fn guest_scripts_carry_untrusted_text_as_data() {
        let evil = "x'; rm -rf ~; echo '\"";
        let ask = ask_script(evil, &["a'b.jpg".into()], 13);
        assert!(ask.contains("giving up after 13"));
        // The AppleScript (with the sender's text) is one single-quoted shell word.
        assert!(ask.starts_with("r=$(/usr/bin/osascript -e 'display dialog \"x'\\''; rm -rf ~;"), "{ask}");
        let d = deliver_script("http://10.0.2.2:47905/tok/to-macos", &[("s1".into(), evil.into())], evil);
        assert!(d.contains(&sh_quote("http://10.0.2.2:47905/tok/to-macos/s1")));
        assert!(d.contains(&format!("n={}", sh_quote(evil))));
        assert_eq!(as_string("a\"b\\"), "\"a\\\"b\\\\\"");
        assert_eq!(pct_encode("a b/é"), "a%20b%2F%C3%A9");
    }

    #[cfg(unix)]
    #[test]
    fn sh_quote_round_trips_through_sh() {
        for s in ["plain", "it's", "x'; rm -rf ~; echo '\"", "$(id) `id` $HOME \\ \n"] {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("printf %s {}", sh_quote(s)))
                .output()
                .unwrap();
            assert_eq!(String::from_utf8(out.stdout).unwrap(), s);
        }
    }
}
