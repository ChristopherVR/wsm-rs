use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

#[derive(Debug, Error)]
pub enum QmpError {
    #[error("QMP I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("QMP JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("QMP command failed: {0}")]
    RemoteError(String),
    #[error("unexpected QMP EOF")]
    Eof,
}

/// Async QEMU Machine Protocol (QMP) client for live VM pause/resume, dynamic port forwarding,
/// key injection, and graceful ACPI shutdown.
pub struct QmpClient {
    reader: BufReader<tokio::io::ReadHalf<TcpStream>>,
    writer: tokio::io::WriteHalf<TcpStream>,
}

impl QmpClient {
    /// Connect to a QMP TCP endpoint and perform the mandatory `qmp_capabilities` handshake.
    pub async fn connect(addr: &str) -> Result<Self, QmpError> {
        let stream = TcpStream::connect(addr).await?;
        let (read_half, write_half) = tokio::io::split(stream);
        let mut client = Self {
            reader: BufReader::new(read_half),
            writer: write_half,
        };

        // Read QMP greeting banner
        let _greeting = client.read_json_line().await?;
        // Enter command mode
        let _ = client.execute("qmp_capabilities", None).await?;
        Ok(client)
    }

    /// Execute an arbitrary QMP command and return the `"return"` value.
    pub async fn execute(&mut self, command: &str, arguments: Option<Value>) -> Result<Value, QmpError> {
        let payload = match arguments {
            Some(args) => json!({ "execute": command, "arguments": args }),
            None => json!({ "execute": command }),
        };
        let mut line = serde_json::to_string(&payload)?;
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await?;
        self.writer.flush().await?;

        // Skip asynchronous QMP `event` notifications until we see `return` or `error`.
        loop {
            let resp = self.read_json_line().await?;
            if let Some(ret) = resp.get("return") {
                return Ok(ret.clone());
            }
            if let Some(err) = resp.get("error") {
                return Err(QmpError::RemoteError(err.to_string()));
            }
        }
    }

    pub async fn query_status(&mut self) -> Result<String, QmpError> {
        let ret = self.execute("query-status", None).await?;
        Ok(ret
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string())
    }

    /// Pause vCPU execution immediately (used for idle auto-pause power saving).
    pub async fn pause_vm(&mut self) -> Result<(), QmpError> {
        self.execute("stop", None).await?;
        Ok(())
    }

    /// Resume vCPU execution immediately (instant wake on app launch).
    pub async fn resume_vm(&mut self) -> Result<(), QmpError> {
        self.execute("cont", None).await?;
        Ok(())
    }

    /// Run a human-monitor (HMP) command and return its text output.
    pub async fn human_monitor_command(&mut self, command_line: &str) -> Result<String, QmpError> {
        let ret = self
            .execute(
                "human-monitor-command",
                Some(json!({ "command-line": command_line })),
            )
            .await?;
        Ok(ret.as_str().unwrap_or_default().to_string())
    }

    /// Forward host `127.0.0.1:host_port` to guest TCP `guest_port` on user-mode netdev `netdev`.
    /// QEMU reports problems (such as the host port already being in use) as HMP text output.
    pub async fn hostfwd_add(&mut self, netdev: &str, host_port: u16, guest_port: u16) -> Result<(), QmpError> {
        let out = self
            .human_monitor_command(&format!(
                "hostfwd_add {netdev} tcp:127.0.0.1:{host_port}-:{guest_port}"
            ))
            .await?;
        if out.trim().is_empty() {
            Ok(())
        } else {
            Err(QmpError::RemoteError(out.trim().to_string()))
        }
    }

    /// Remove a forward added with [`QmpClient::hostfwd_add`].
    pub async fn hostfwd_remove(&mut self, netdev: &str, host_port: u16) -> Result<(), QmpError> {
        let out = self
            .human_monitor_command(&format!("hostfwd_remove {netdev} tcp:127.0.0.1:{host_port}"))
            .await?;
        if out.trim().is_empty() || out.contains("removed") {
            Ok(())
        } else {
            Err(QmpError::RemoteError(out.trim().to_string()))
        }
    }

    /// Send ACPI power button for graceful macOS shutdown.
    pub async fn system_powerdown(&mut self) -> Result<(), QmpError> {
        self.execute("system_powerdown", None).await?;
        Ok(())
    }

    /// Send a single QMP key press (e.g. "ret", "esc", "tab") to the guest VM.
    pub async fn send_key(&mut self, qcode: &str) -> Result<(), QmpError> {
        self.execute(
            "send-key",
            Some(json!({ "keys": [{ "type": "qcode", "data": qcode }] })),
        )
        .await?;
        Ok(())
    }

    /// Force terminate the QEMU process.
    pub async fn quit(&mut self) -> Result<(), QmpError> {
        self.execute("quit", None).await?;
        Ok(())
    }

    async fn read_json_line(&mut self) -> Result<Value, QmpError> {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line).await?;
        if n == 0 {
            return Err(QmpError::Eof);
        }
        Ok(serde_json::from_str(&line)?)
    }
}
