use anyhow::Result;
use clap::Parser;
use tracing_subscriber::EnvFilter;
use wsm_core::{WsmConfig, default_config_path};
use wsm_daemon::WsmDaemon;

#[derive(Parser, Debug)]
#[command(name = "wsmd", about = "WSM-RS high-performance host daemon (Windows & Linux)")]
struct Args {
    /// Path to wsm.toml configuration file.
    #[arg(long)]
    config: Option<std::path::PathBuf>,
    /// Internal test-only simulator backend (hidden from end users; real WHPX/KVM is default).
    #[arg(long, default_value_t = false, hide = true)]
    simulator: bool,
    /// Force headless compositor (no host OS windows created).
    #[arg(long, default_value_t = false)]
    headless: bool,
}

fn main() -> Result<()> {
    // QEMU starts this for each connection macOS makes to the host bridge on the WSL2 backend.
    if let Some(port) = wsm_core::wsl::relay_port(std::env::args()) {
        return Ok(wsm_core::wsl::run_tcp_relay(port)?);
    }
    serve()
}

#[tokio::main]
async fn serve() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("info".parse()?))
        .init();

    let args = Args::parse();
    let cfg_path = args.config.unwrap_or_else(default_config_path);
    let config = WsmConfig::load_or_default(&cfg_path)?;
    let daemon = WsmDaemon::new(config, args.simulator, args.headless);

    if args.simulator {
        daemon.vm.start().await?;
        daemon.connect_guest().await?;
    }

    daemon.serve_control_plane().await
}
