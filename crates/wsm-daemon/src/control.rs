use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use wsm_compositor::WindowSummary;
use wsm_core::TelemetrySnapshot;
use wsm_gpu::VgpuStats;
use wsm_hypervisor::VmStatusReport;
use wsm_proto::MacAppInfo;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DaemonRequest {
    Status,
    StartVm {
        #[serde(default)]
        gui: bool,
    },
    StopVm {
        force: bool,
    },
    /// Stop the VM gracefully, then exit the daemon (WSL's `--shutdown`). The next `wsm`
    /// command starts a fresh daemon, which reads `wsm.toml` again.
    Shutdown,
    PauseVm,
    ResumeVm,
    ListApps,
    ListWindows,
    LaunchApp {
        target: String,
        args: Vec<String>,
    },
    InstallPackage {
        host_path: String,
    },
    ExecCommand {
        command: String,
        args: Vec<String>,
    },
    Telemetry,
    VgpuStats,
    /// Lightweight keepalive sent by active viewer windows so idle auto-pause never freezes
    /// an open macOS application or modal dialog mid-session.
    Heartbeat,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DaemonResponse {
    Ok {
        message: String,
    },
    Error {
        message: String,
    },
    Status(VmStatusReport),
    Apps(Vec<MacAppInfo>),
    Windows(Vec<WindowSummary>),
    Launched {
        pid: Option<u32>,
        message: String,
    },
    ExecOutput {
        exit_code: i32,
        stdout: String,
        stderr: String,
    },
    Telemetry(TelemetrySnapshot),
    Vgpu(VgpuStats),
}

/// Send a single control request to a running `wsmd` daemon over its control address.
pub async fn send_daemon_request(addr: &str, req: &DaemonRequest) -> Result<DaemonResponse> {
    let stream = TcpStream::connect(addr).await?;
    let _ = stream.set_nodelay(true);
    let (read_half, mut write_half) = tokio::io::split(stream);

    let mut line = serde_json::to_string(req)?;
    line.push('\n');
    write_half.write_all(line.as_bytes()).await?;
    write_half.flush().await?;

    let mut reader = BufReader::new(read_half);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).await?;
    let resp: DaemonResponse = serde_json::from_str(&resp_line)?;
    Ok(resp)
}
