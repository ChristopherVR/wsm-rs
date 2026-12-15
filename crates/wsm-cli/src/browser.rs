//! Per-instance ChatGPT sign-in routing. Windows handoff is opt-in.

use std::time::Duration;

use anyhow::{Result, bail};
use wsm_core::WsmConfig;
use wsm_daemon::{DaemonRequest, DaemonResponse, send_daemon_request};
use wsm_integration::sign_in_browser::Mode;

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Choice {
    Macos,
    Copy,
    Windows,
}

impl From<Choice> for Mode {
    fn from(choice: Choice) -> Self {
        match choice {
            Choice::Macos => Self::Macos,
            Choice::Copy => Self::Copy,
            Choice::Windows => Self::Windows,
        }
    }
}

pub async fn configure(config: &WsmConfig, choice: Option<Choice>) -> Result<()> {
    let data_dir = config.data_dir();
    let previous = Mode::load(&data_dir);
    let Some(mode) = choice.map(Mode::from) else {
        println!("{}", tr!("Sign-in browser is set to {}.", previous.name()));
        return Ok(());
    };
    if mode != Mode::Macos && (!cfg!(windows) || !config.interop.enabled || !config.vm.localhost_forwarding) {
        bail!(
            "{}",
            tr!("Windows sign-in requires a Windows host with interop and localhost forwarding enabled.")
        );
    }
    if mode == Mode::Copy && !config.compositor.clipboard_sync {
        bail!("{}", tr!("Enable clipboard sync to use copied sign-in links."));
    }

    // Always check the Mac on an explicit reset, even after a cancelled or
    // interrupted change that never updated the host preference.
    if cfg!(windows) || previous == Mode::Windows {
        let Some(guest) = crate::ensure_guest_reply(config, None).await else {
            bail!("{}", tr!("macOS did not answer through orchard-agent"));
        };
        if mode != Mode::Macos {
            if !guest.agent.has_token() || !guest.sign_in_browser {
                bail!(
                    "{}",
                    tr!("Update orchard-agent with `wsm agent install` before enabling Windows sign-in.")
                );
            }
            if !daemon_ready(&config.daemon.control_addr, None).await {
                bail!(
                    "{}",
                    tr!("Update and restart wsmd with the host bridge enabled before using Windows sign-in.")
                );
            }
        }
        if mode == Mode::Windows || previous == Mode::Windows {
            println!("{}", tr!("Confirm the browser change in macOS. Use `wsm view` to see the prompt."));
        }
        let result = tokio::task::spawn_blocking(move || {
            guest.agent.exec_argv(
                "/bin/sh",
                &[
                    "-c".into(),
                    include_str!("../../../scripts/configure-browser.sh").replace("\r\n", "\n"),
                    "orchard-browser".into(),
                    mode.name().into(),
                    include_str!("../../../scripts/orchard-browser.applescript").replace("\r\n", "\n"),
                ],
                Duration::from_secs(140),
            )
        })
        .await?;
        if !matches!(result, Ok(r) if r.exit_code == 0 && !r.timed_out) {
            bail!(
                "{}",
                tr!(
                    "Could not confirm the browser change. Check the default browser in macOS System Settings."
                )
            );
        }
    }
    mode.save(&data_dir)?;
    println!("{}", tr!("Sign-in browser is set to {}.", mode.name()));
    Ok(())
}

/// An activation can only consume one new guest clipboard generation.
#[cfg(any(windows, test))]
#[derive(Default)]
pub struct RecentClick {
    start: std::sync::OnceLock<std::time::Instant>,
    last: std::sync::atomic::AtomicU64,
}

#[cfg(any(windows, test))]
impl RecentClick {
    pub fn record(&self) {
        let start = self.start.get_or_init(std::time::Instant::now);
        self.last.store(start.elapsed().as_millis() as u64 + 1, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn take(&self) -> bool {
        let at = self.last.swap(0, std::sync::atomic::Ordering::Relaxed);
        at != 0 && self.start.get().is_some_and(|start| start.elapsed().as_millis() < u128::from(at) + 2000)
    }
}

#[cfg(test)]
#[test]
fn a_clipboard_change_requires_a_new_click() {
    let click = RecentClick::default();
    assert!(!click.take());
    click.record();
    assert!(click.take());
    assert!(!click.take());
}

async fn daemon_ready(addr: &str, copied_port: Option<u16>) -> bool {
    let req = DaemonRequest::SignInBrowser { copied_port };
    let reply = tokio::time::timeout(Duration::from_secs(20), send_daemon_request(addr, &req)).await;
    matches!(reply, Ok(Ok(DaemonResponse::SignInBrowser { ready: true })))
}

#[cfg(windows)]
pub fn open_copied_link(config: &WsmConfig, text: &str) {
    use wsm_integration::sign_in_browser::SignInLink;

    let Some(link) = SignInLink::parse(text) else { return };
    let dir = config.data_dir();
    if Mode::load(&dir) == Mode::Macos {
        return;
    }
    let addr = config.daemon.control_addr.clone();
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        if rt.block_on(daemon_ready(&addr, Some(link.port))) && Mode::load(&dir) != Mode::Macos {
            link.open();
        }
    });
}
