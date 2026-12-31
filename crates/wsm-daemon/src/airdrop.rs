//! AirDrop commands that run Owly once: list nearby devices and send files. The long-running
//! receiver lives in `service::airdrop`. See `wsm_integration::airdrop`.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Serialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use wsm_core::{AirDropConfig, HostOs};
use wsm_integration::airdrop::{OwlyEvent, OwlyInvocation, parse_event};

/// Longest a send may take (discovery plus the transfer itself).
const SEND_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// A device that can receive, from `owly browse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AirDropDevice {
    pub id: String,
    pub name: String,
}

/// A command for `argv` with no console window on Windows.
pub(crate) fn command(argv: &[String]) -> Result<Command> {
    let (program, args) = argv.split_first().context("empty Owly command")?;
    let mut cmd = Command::new(program);
    cmd.args(args).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    Ok(cmd)
}

/// The Owly invocation for this host.
pub(crate) fn invocation(cfg: &AirDropConfig) -> OwlyInvocation {
    let host = if cfg!(windows) { HostOs::Windows } else { HostOs::Linux };
    OwlyInvocation::from_config(cfg, host)
}

/// Devices in range that answer AirDrop discovery (`owly browse`, `seconds` long).
pub async fn browse(cfg: &AirDropConfig, seconds: u64) -> Result<Vec<AirDropDevice>> {
    let inv = invocation(cfg);
    let mut child = command(&inv.browse(seconds))?
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("could not start Owly ({})", inv.prefix.join(" ")))?;
    let stdout = child.stdout.take().context("no stdout")?;
    let mut lines = BufReader::new(stdout).lines();
    let mut found: Vec<AirDropDevice> = Vec::new();
    let read = async {
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(OwlyEvent::Receiver { id, name, .. }) = parse_event(&line)
                && !found.iter().any(|d| d.id == id)
            {
                found.push(AirDropDevice { id, name });
            }
        }
    };
    if tokio::time::timeout(Duration::from_secs(seconds + 30), read).await.is_err() {
        let _ = child.kill().await;
        bail!("Owly did not finish browsing");
    }
    let out = child.wait_with_output().await?;
    if !out.status.success() && found.is_empty() {
        bail!("{}", failure_text("owly browse", &out.stderr));
    }
    Ok(found)
}

/// Send `files` (host paths) to `to` (a name or ID; the first device found when `None`).
pub async fn send(cfg: &AirDropConfig, files: &[PathBuf], to: Option<&str>) -> Result<String> {
    if files.is_empty() {
        bail!("no files to send");
    }
    for f in files {
        if !f.is_file() {
            bail!("not a file: {}", f.display());
        }
    }
    let inv = invocation(cfg);
    let child = command(&inv.send(files, to))?
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("could not start Owly ({})", inv.prefix.join(" ")))?;
    let out = tokio::time::timeout(SEND_TIMEOUT, child.wait_with_output())
        .await
        .context("AirDrop send timed out")??;
    if !out.status.success() {
        bail!("{}", failure_text("owly send", &out.stderr));
    }
    let what = match files.len() {
        1 => files[0]
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        n => format!("{n} files"),
    };
    Ok(match to {
        Some(t) => format!("Sent {what} to {t} with AirDrop."),
        None => format!("Sent {what} with AirDrop."),
    })
}

/// `owly doctor` output (what the Wi-Fi card can do and what stands in the way).
pub async fn doctor(cfg: &AirDropConfig) -> Result<String> {
    let inv = invocation(cfg);
    let out = command(&inv.doctor())?
        .stdin(Stdio::null())
        .output()
        .await
        .with_context(|| format!("could not start Owly ({})", inv.prefix.join(" ")))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok(text)
}

/// The last lines Owly wrote to stderr, for an error message.
pub(crate) fn failure_text(what: &str, stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    // No release up to Owly 0.5.0 has `--json`, and newer source builds still report 0.5.0.
    if text.contains("unexpected argument '--json'") {
        return format!(
            "{what} failed: this Owly is too old (no `--json` output). Build Owly from source at commit b611c3024 or newer (see the AirDrop docs)."
        );
    }
    let tail: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = tail[tail.len().saturating_sub(4)..].join(" | ");
    if tail.is_empty() {
        format!("{what} failed")
    } else {
        format!("{what} failed: {tail}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_text_keeps_the_last_lines() {
        assert_eq!(failure_text("owly send", b""), "owly send failed");
        assert_eq!(
            failure_text("owly send", b"a\n\nb\nc\nd\ne\n"),
            "owly send failed: b | c | d | e"
        );
    }

    #[test]
    fn failure_text_names_an_owly_without_json_output() {
        let stderr = b"error: unexpected argument '--json' found\n\nUsage: owly radio up\n\nFor more information, try '--help'.\n";
        let text = failure_text("owly radio up", stderr);
        assert!(text.contains("this Owly is too old"), "{text}");
        assert!(text.contains("b611c3024"), "{text}");
    }
}
