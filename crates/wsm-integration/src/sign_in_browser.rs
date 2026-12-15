//! Per-instance sign-in browser selection. No sign-in links are persisted.

use reqwest::Url;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Macos,
    Copy,
    Windows,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Macos => "macos",
            Self::Copy => "copy",
            Self::Windows => "windows",
        }
    }

    fn path(data_dir: &Path) -> PathBuf {
        wsm_core::setup_state::runtime_dir(data_dir).join("sign-in-browser")
    }

    pub fn load(data_dir: &Path) -> Self {
        match std::fs::read_to_string(Self::path(data_dir)).as_deref() {
            Ok("windows") => Self::Windows,
            Ok("copy") => Self::Copy,
            _ => Self::Macos,
        }
    }

    pub fn allows(self, copied: bool) -> bool {
        self == Self::Windows || (self == Self::Copy && copied)
    }

    pub fn save(self, data_dir: &Path) -> anyhow::Result<()> {
        let path = Self::path(data_dir);
        wsm_core::create_private_dir(path.parent().unwrap())?;
        wsm_core::config::write_file_atomically(&path, self.name().as_bytes())
    }
}

/// Only the initial OpenAI authorization request can leave macOS. Do not
/// rewrite it or accept redirects, arbitrary websites, callbacks or tokens.
pub struct SignInLink {
    url: Url,
    pub port: u16,
}

impl SignInLink {
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.len() > 8192
            || !raw.starts_with("https://auth.openai.com/oauth/authorize?")
            || raw.bytes().any(|c| !c.is_ascii_graphic() || matches!(c, b'"' | b'\\' | b'#'))
        {
            return None;
        }
        let url = Url::parse(raw).ok()?;
        if url.as_str() != raw {
            return None;
        }
        let mut keys = std::collections::HashSet::new();
        let mut port = None;
        for (key, value) in url.query_pairs() {
            if !keys.insert(key.clone())
                || value.is_empty()
                || value.chars().any(char::is_control)
                || value.contains('\u{fffd}')
            {
                return None;
            }
            match key.as_ref() {
                "redirect_uri" => {
                    let target = Url::parse(&value).ok()?;
                    let p = target.port()?;
                    if p < 1024
                        || !matches!(target.host_str()?, "localhost" | "127.0.0.1")
                        || value != format!("http://{}:{p}/auth/callback", target.host_str()?)
                    {
                        return None;
                    }
                    port = Some(p);
                }
                "response_type" if value == "code" => {}
                "code_challenge_method" if value == "S256" => {}
                "code_challenge"
                    if value.len() == 43
                        && value.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-') => {}
                "client_id"
                | "state"
                | "scope"
                | "originator"
                | "id_token_add_organizations"
                | "codex_cli_simplified_flow"
                | "allowed_workspace_id"
                | "current_workspace_id"
                | "login_hint"
                | "connection"
                | "prompt" => {}
                _ => return None,
            }
        }
        if !["client_id", "state", "response_type", "code_challenge", "code_challenge_method"]
            .iter()
            .all(|k| keys.contains(*k))
        {
            return None;
        }
        Some(Self { url, port: port? })
    }

    #[cfg(windows)]
    pub fn open(self) -> bool {
        use windows::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        use windows::core::{HSTRING, w};
        let target = HSTRING::from(self.url.as_str());
        // Pass a URL directly to the registered HTTPS handler. No command interpreter.
        unsafe { ShellExecuteW(None, w!("open"), &target, None, None, SW_SHOWNORMAL).0 as usize > 32 }
    }

    #[cfg(not(windows))]
    pub fn open(self) -> bool {
        let _ = self.url;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> String {
        format!(
            "https://auth.openai.com/oauth/authorize?client_id=test&state=fixture&response_type=code&code_challenge_method=S256&code_challenge={}&redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback",
            "a".repeat(43)
        )
    }

    #[test]
    fn only_accepts_initial_requests_with_a_loopback_return() {
        let good = example();
        let link = SignInLink::parse(&good).unwrap();
        assert_eq!(link.port, 1455);
        assert_eq!(link.url.as_str(), good);
        let expanded = format!(
            "{}&scope=openid+profile&codex_cli_simplified_flow=true&originator=codex",
            good.replace("localhost", "127.0.0.1")
        );
        assert!(SignInLink::parse(&expanded).is_some());
        for bad in [
            good.replace("auth.openai.com", "auth.openai.com.evil.test"),
            good.replace("auth.openai.com", "test@auth.openai.com"),
            good.replace("https:", "http:"),
            good.replace("localhost", "other.test"),
            good.replace("1455", "80"),
            good.replace("callback", "other"),
            good.replace("oauth/authorize", "logout"),
            good.replace("S256", "plain"),
            good.replace("response_type=code", "RESPONSE_TYPE=token"),
            good.replace("code_challenge=", "CODE_CHALLENGE="),
            good.replace("fixture", "%0d%0a"),
            good.replace("oauth/", "hidden/../oauth/"),
            good.replace("fixture", ""),
            good.replace("fixture", &"a".repeat(8192)),
            format!("{good}&%73tate=again"),
            format!("{good}&next=https://example.org"),
            format!("{good}&code=secret"),
            format!("{good}&access_token=secret"),
            format!("{good}&redirect_uri=test"),
            format!("{good}#secret"),
            format!("{good}\n"),
            format!("{good}\""),
        ] {
            assert!(SignInLink::parse(&bad).is_none());
        }
    }

    #[test]
    fn preferences_are_per_instance_and_unknown_modes_use_the_mac() {
        let root = std::env::temp_dir()
            .join(format!("orchard-browser-test-{}", crate::random_token_hex(8).unwrap()));
        let a = root.join("a");
        let b = root.join("b");
        Mode::Copy.save(&a).unwrap();
        Mode::Windows.save(&b).unwrap();
        assert!(Mode::load(&a).allows(true));
        assert!(!Mode::load(&a).allows(false));
        assert!(Mode::load(&b).allows(true));
        assert!(Mode::load(&b).allows(false));
        std::fs::write(Mode::path(&b), "unknown").unwrap();
        assert_eq!(Mode::load(&b), Mode::Macos);
        assert!(!Mode::load(&b).allows(true));
        Mode::Macos.save(&a).unwrap();
        assert!(!Mode::load(&a).allows(false));
        std::fs::remove_dir_all(root).unwrap();
    }
}
