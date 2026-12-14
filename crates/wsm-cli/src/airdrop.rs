//! `wsm airdrop`: AirDrop through the host's Wi-Fi radio (see `wsm_integration::airdrop`).

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, bail};
use clap::Subcommand;
use wsm_core::WsmConfig;
use wsm_daemon::{DaemonRequest, DaemonResponse};
use wsm_integration::agent::AgentClient;
use wsm_integration::airdrop::GUEST_SEND_SCRIPT;

const QUICK_ACTION_INFO: &str = include_str!("../../../scripts/airdrop-quick-action/Info.plist");
const QUICK_ACTION_WFLOW: &str = include_str!("../../../scripts/airdrop-quick-action/document.wflow");
const QUICK_ACTION_DIR: &str = "$HOME/Library/Services/Send with AirDrop (via PC).workflow";

#[derive(Subcommand, Debug, Clone)]
pub enum AirDropCommands {
    /// What the AirDrop bridge is doing.
    Status,
    /// Install `orchard-airdrop` and the Finder Quick Action "Send with AirDrop (via PC)" in
    /// macOS, then check the host's Wi-Fi card with `owly doctor`.
    Setup,
    /// List AirDrop devices in range (iPhones must be set to "Everyone for 10 minutes").
    Devices {
        /// How long to look, in seconds.
        #[arg(long, default_value_t = 10)]
        seconds: u64,
    },
    /// Send host files with AirDrop.
    Send {
        /// Files to send.
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Receiver name or ID (`wsm airdrop devices`); the first device found when left out.
        #[arg(long)]
        to: Option<String>,
    },
    /// What the host's Wi-Fi card can do for AirDrop (`owly doctor`).
    Doctor,
}

async fn ask(config: &WsmConfig, req: DaemonRequest) -> Result<String> {
    match super::send_or_autostart(config, &req).await? {
        DaemonResponse::Ok { message } => Ok(message),
        DaemonResponse::Error { message } => bail!("{message}"),
        other => bail!("{}", tr!("unexpected answer from wsmd: {}", format_args!("{:?}", other))),
    }
}

pub async fn cmd_airdrop(config: &WsmConfig, action: AirDropCommands) -> Result<()> {
    match action {
        AirDropCommands::Status => println!("{}", ask(config, DaemonRequest::AirDropStatus).await?),
        AirDropCommands::Devices { seconds } => {
            println!("{}", ask(config, DaemonRequest::AirDropDevices { seconds }).await?)
        }
        AirDropCommands::Send { files, to } => {
            let mut paths = Vec::new();
            for f in files {
                let abs = std::fs::canonicalize(&f)
                    .map_err(|e| anyhow::anyhow!("{}: {e}", f.display()))?;
                if !abs.is_file() {
                    bail!("{}", tr!("not a file: {}", f.display()));
                }
                // canonicalize gives \\?\C:\... on Windows; Owly (in WSL) wants C:\....
                let s = abs.to_string_lossy();
                paths.push(s.strip_prefix(r"\\?\").unwrap_or(&s).to_string());
            }
            println!("{}", ask(config, DaemonRequest::AirDropSend { paths, to }).await?);
        }
        AirDropCommands::Doctor => println!("{}", ask(config, DaemonRequest::AirDropDoctor).await?),
        AirDropCommands::Setup => {
            if !config.airdrop.enabled {
                println!(
                    "{}", crate::i18n::translate("AirDrop is off. Add this to wsm.toml, then run `wsm --shutdown` and this command again:\n\n  [airdrop]\n  enabled = true\n"));
            }
            install_guest_helper(config)?;
            println!("{}", crate::i18n::translate("Installed `orchard-airdrop` and the Finder Quick Action \"Send with AirDrop (via PC)\" in macOS."));
            if config.airdrop.enabled {
                println!("{}", crate::i18n::translate("\nHost Wi-Fi card (owly doctor):"));
                match ask(config, DaemonRequest::AirDropDoctor).await {
                    Ok(t) => println!("{t}"),
                    Err(e) => println!("  {e:#}"),
                }
            }
        }
    }
    Ok(())
}

/// Copy the macOS side of AirDrop into the running macOS through orchard-agent.
fn install_guest_helper(config: &WsmConfig) -> Result<()> {
    let token = wsm_integration::agent::load_or_create_agent_token()?;
    let agent = AgentClient::with_token(config.daemon.guest_agent_addr.clone(), Some(token));
    if !agent.ping() {
        bail!("{}", crate::i18n::translate("macOS is not running or orchard-agent is not answering; start it with `wsm start`"));
    }
    let r = agent.exec_shell(
        &format!("mkdir -p \"$HOME/.orchard/bin\" \"{QUICK_ACTION_DIR}/Contents\" && printf '%s' \"$HOME\""),
        Duration::from_secs(30),
    )?;
    let home = r.stdout.trim().to_string();
    if r.exit_code != 0 || home.is_empty() {
        bail!("{}", tr!("could not prepare folders in macOS: {}", r.stderr.trim()));
    }
    let qa = QUICK_ACTION_DIR.replace("$HOME", &home);
    crate::parity::push_guest_file(&agent, GUEST_SEND_SCRIPT.as_bytes(), &format!("{home}/.orchard/bin/orchard-airdrop"))?;
    crate::parity::push_guest_file(&agent, QUICK_ACTION_INFO.as_bytes(), &format!("{qa}/Contents/Info.plist"))?;
    crate::parity::push_guest_file(&agent, QUICK_ACTION_WFLOW.as_bytes(), &format!("{qa}/Contents/document.wflow"))?;
    let r = agent.exec_shell(
        "chmod 755 \"$HOME/.orchard/bin/orchard-airdrop\"; /System/Library/CoreServices/pbs -update >/dev/null 2>&1; true",
        Duration::from_secs(60),
    )?;
    if r.exit_code != 0 {
        bail!("{}", tr!("could not finish the macOS setup: {}", r.stderr.trim()));
    }
    Ok(())
}
