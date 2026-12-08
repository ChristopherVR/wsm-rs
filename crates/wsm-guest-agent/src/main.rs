use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use tracing_subscriber::EnvFilter;
use wsm_guest_agent::GuestAgentServer;

#[derive(Parser, Debug)]
#[command(name = "wsm-agent", about = "macOS guest-side daemon for WSM-RS")]
struct Args {
    /// Address to listen on for host daemon connections.
    #[arg(long, default_value = "127.0.0.1:47901")]
    bind: String,
    /// Run in simulator mode (works on Windows and Linux without macOS).
    #[arg(long, default_value_t = false)]
    simulator: bool,
    /// Number of parallel tile-diffing worker threads.
    #[arg(long, default_value_t = 4)]
    tile_workers: usize,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("info".parse()?))
        .init();

    let args = Args::parse();
    let agent = Arc::new(GuestAgentServer::new(args.simulator, args.tile_workers));
    agent.listen_tcp(&args.bind).await
}
