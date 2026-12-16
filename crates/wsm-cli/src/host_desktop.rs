//! `wsm host-desktop`: show the host desktop in macOS Screen Sharing, so Mac apps that
//! operate the screen (ChatGPT Skydive, Shortcuts, automation tools) can operate host windows.

use std::time::Duration;

use anyhow::{Result, bail};
use wsm_core::config::WsmConfig;
use wsm_daemon::{DaemonRequest, DaemonResponse};

use crate::agent_client::AgentClient;

pub async fn run(config: &WsmConfig, stop: bool) -> Result<()> {
    if stop {
        let _ = AgentClient::new(&config.daemon.guest_agent_addr)
            .exec_shell("osascript -e 'tell application \"Screen Sharing\" to quit' >/dev/null 2>&1; true", Duration::from_secs(15));
        match crate::send_or_autostart(config, &DaemonRequest::HostDesktop { enable: false }).await? {
            DaemonResponse::Error { message } => bail!("{message}"),
            _ => println!("{}", tr!("The host desktop is no longer shared with macOS.")),
        }
        return Ok(());
    }
    if !config.interop.enabled {
        bail!("{}", tr!("Interop is off (`[interop] enabled = false`), so macOS may not control the host desktop."));
    }
    let (port, password) = match crate::send_or_autostart(config, &DaemonRequest::HostDesktop { enable: true }).await? {
        DaemonResponse::HostDesktop { port, password } => (port, password),
        DaemonResponse::Error { message } => bail!("{message}"),
        other => bail!("{}", tr!("unexpected answer from wsmd: {}", format_args!("{:?}", other))),
    };
    let agent = AgentClient::new(&config.daemon.guest_agent_addr);
    let url = format!("vnc://:{password}@10.0.2.2:{port}");
    let r = agent.exec_shell(&format!("open {}", crate::mcp::sh_quote(&url)), Duration::from_secs(30))?;
    if r.exit_code != 0 {
        bail!("{}", tr!("macOS could not open Screen Sharing: {}", r.stderr.trim()));
    }
    println!(
        "{}",
        tr!(
            "The host desktop is open in macOS Screen Sharing. Mac apps that operate the screen, such as ChatGPT Skydive, can now see and use your host windows.\nStop sharing with `wsm host-desktop --stop`."
        )
    );
    Ok(())
}
