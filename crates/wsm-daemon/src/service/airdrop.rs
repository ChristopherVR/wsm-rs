//! The AirDrop receiver: keeps Owly's radio and receiver running while wsmd runs, asks macOS
//! whether to accept each transfer, and hands received files to macOS `~/Downloads`.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Child;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use wsm_core::{AirDropAccept, AirDropConfig};
use wsm_integration::airdrop::{
    OwlyEvent, OwlyInvocation, ask_script, decision_line, deliver_script, parse_event,
    safe_file_name, urls_script,
};

use super::WsmDaemon;
use crate::airdrop::{command, failure_text, invocation};

/// How long the radio may take to come up.
const RADIO_READY_TIMEOUT: Duration = Duration::from_secs(120);
/// Longest wait between restarts after a failure.
const MAX_BACKOFF: Duration = Duration::from_secs(300);

/// Where Owly writes received files before they go to macOS.
pub fn airdrop_inbox() -> PathBuf {
    wsm_core::default_data_dir().join("airdrop").join("inbox")
}

/// Received files macOS could not take yet (it was stopped); delivered when it runs again.
/// Separate from the inbox, so a file Owly is still writing is never picked up.
fn airdrop_pending() -> PathBuf {
    wsm_core::default_data_dir().join("airdrop").join("pending")
}

/// How often waiting files are offered to macOS again.
const PENDING_RETRY: Duration = Duration::from_secs(30);

/// Last few stderr lines of a child, for status and errors.
type Tail = Arc<Mutex<VecDeque<String>>>;

fn collect_stderr(child: &mut Child, what: &'static str) -> Tail {
    let tail: Tail = Arc::new(Mutex::new(VecDeque::new()));
    if let Some(err) = child.stderr.take() {
        let t = Arc::clone(&tail);
        tokio::spawn(async move {
            let mut lines = BufReader::new(err).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                debug!(target: "airdrop", "{what}: {line}");
                let mut t = t.lock();
                if t.len() == 6 {
                    t.pop_front();
                }
                t.push_back(line);
            }
        });
    }
    tail
}

fn tail_text(what: &str, tail: &Tail) -> String {
    let joined: Vec<u8> = tail.lock().iter().flat_map(|l| format!("{l}\n").into_bytes()).collect();
    failure_text(what, &joined)
}

impl WsmDaemon {
    /// Run the AirDrop receiver until wsmd exits, restarting it after failures.
    pub(super) async fn airdrop_supervisor(self: Arc<Self>) {
        let cfg = self.config.airdrop.clone();
        let retry = Arc::clone(&self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(PENDING_RETRY).await;
                retry.airdrop_retry_pending().await;
            }
        });
        let mut backoff = Duration::from_secs(5);
        loop {
            let started = std::time::Instant::now();
            let err = match self.airdrop_session(&cfg).await {
                Ok(()) => "the AirDrop receiver stopped".to_string(),
                Err(e) => format!("{e:#}"),
            };
            warn!(error = %err, "AirDrop");
            self.set_airdrop_status(format!("not running: {err}"));
            if started.elapsed() > Duration::from_secs(600) {
                backoff = Duration::from_secs(5);
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }

    pub(super) fn set_airdrop_status(&self, s: impl Into<String>) {
        *self.airdrop_status.lock() = s.into();
    }

    /// `wsm airdrop status`.
    pub(super) fn airdrop_status_text(&self) -> String {
        if !self.config.airdrop.enabled {
            return "AirDrop is off. Turn it on with `[airdrop] enabled = true` in wsm.toml (see the AirDrop docs).".into();
        }
        let pending = airdrop_pending();
        let waiting = std::fs::read_dir(&pending).map(|d| d.count()).unwrap_or(0);
        let mut s = format!("AirDrop: {}", self.airdrop_status.lock());
        if waiting > 0 {
            s.push_str(&format!(
                "\n{waiting} received file(s) wait for macOS in {} (delivered when macOS runs)",
                pending.display()
            ));
        }
        s
    }

    async fn airdrop_session(self: &Arc<Self>, cfg: &AirDropConfig) -> Result<()> {
        let inv = invocation(cfg);
        // Windows: the USB Wi-Fi adapter has to be inside WSL, where Owly runs.
        let _usbipd = match cfg.adapter_usb.as_deref() {
            Some(id) if cfg!(windows) => Some(forward_adapter_to_wsl(id).await?),
            _ => None,
        };

        self.set_airdrop_status("starting the radio");
        let mut radio = command(&inv.radio_up())?
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("could not start Owly ({})", inv.prefix.join(" ")))?;
        let radio_tail = collect_stderr(&mut radio, "radio");
        let mut radio_out = BufReader::new(radio.stdout.take().context("no stdout")?).lines();
        let ready = tokio::time::timeout(RADIO_READY_TIMEOUT, async {
            while let Ok(Some(line)) = radio_out.next_line().await {
                if parse_event(&line) == Some(OwlyEvent::Ready) {
                    return true;
                }
            }
            false
        })
        .await;
        if ready != Ok(true) {
            let _ = radio.kill().await;
            bail!("{}", tail_text("owly radio up", &radio_tail));
        }
        info!("AirDrop radio is up");

        let inbox = airdrop_inbox();
        std::fs::create_dir_all(&inbox)
            .with_context(|| format!("cannot create {}", inbox.display()))?;
        let accept_all = cfg.accept == AirDropAccept::Always;
        let mut recv = command(&inv.receive(&inbox, accept_all))?
            .stdin(if accept_all { Stdio::null() } else { Stdio::piped() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("could not start the Owly receiver")?;
        let recv_tail = collect_stderr(&mut recv, "receive");
        let mut events = BufReader::new(recv.stdout.take().context("no stdout")?).lines();

        // Decisions are written from one task, in the order they are made.
        let (dec_tx, mut dec_rx) = mpsc::unbounded_channel::<(u64, bool)>();
        if let Some(mut stdin) = recv.stdin.take() {
            tokio::spawn(async move {
                while let Some((id, accept)) = dec_rx.recv().await {
                    if stdin.write_all(decision_line(id, accept).as_bytes()).await.is_err()
                        || stdin.flush().await.is_err()
                    {
                        break;
                    }
                }
            });
        }

        let mut senders: HashMap<u64, String> = HashMap::new();
        loop {
            tokio::select! {
                line = events.next_line() => {
                    let Ok(Some(line)) = line else { break };
                    let Some(ev) = parse_event(&line) else { continue };
                    self.on_airdrop_event(ev, &inv, &mut senders, accept_all, &dec_tx);
                }
                _ = radio.wait() => {
                    let _ = recv.kill().await;
                    bail!("{}", tail_text("owly radio up", &radio_tail));
                }
            }
        }
        let _ = radio.kill().await;
        let _ = recv.kill().await;
        bail!("{}", tail_text("owly receive", &recv_tail))
    }

    fn on_airdrop_event(
        self: &Arc<Self>,
        ev: OwlyEvent,
        inv: &OwlyInvocation,
        senders: &mut HashMap<u64, String>,
        accept_all: bool,
        dec_tx: &mpsc::UnboundedSender<(u64, bool)>,
    ) {
        match ev {
            OwlyEvent::Ready => {
                let name = inv.name.clone().unwrap_or_else(|| "this computer's name".into());
                self.set_airdrop_status(format!("ready: iPhones see it as {name} (Everyone mode)"));
            }
            OwlyEvent::Request { id, sender, items, timeout } => {
                info!(%sender, items = items.len(), "AirDrop request");
                senders.insert(id, sender.clone());
                if !accept_all {
                    let d = Arc::clone(self);
                    let tx = dec_tx.clone();
                    tokio::spawn(async move {
                        let accept = d.airdrop_ask(&sender, &items, timeout).await;
                        let _ = tx.send((id, accept));
                    });
                }
            }
            OwlyEvent::Received { id, paths } => {
                let sender = senders.remove(&id).unwrap_or_else(|| "A nearby device".into());
                let files: Vec<PathBuf> = paths.iter().map(|p| inv.to_host_path(p)).collect();
                let d = Arc::clone(self);
                tokio::spawn(async move {
                    if let Err(e) = d.airdrop_deliver(&files, &sender).await {
                        let pending = airdrop_pending();
                        warn!(error = %format!("{e:#}"), "AirDrop: files wait in {}", pending.display());
                        let _ = std::fs::create_dir_all(&pending);
                        for f in &files {
                            if let Some(name) = f.file_name() {
                                let _ = std::fs::rename(f, unique_path(&pending, name));
                            }
                        }
                    }
                });
            }
            OwlyEvent::Urls { id, urls } => {
                let sender = senders.remove(&id).unwrap_or_else(|| "A nearby device".into());
                let d = Arc::clone(self);
                tokio::spawn(async move {
                    if d.ensure_running_for_guest_work().await.is_ok() {
                        let script = urls_script(&sender, &urls);
                        let _ = d
                            .agent_call(move |a| a.exec_shell(&script, Duration::from_secs(70)))
                            .await;
                    }
                });
            }
            OwlyEvent::Failed { id, reason } => {
                senders.remove(&id);
                warn!(%reason, "AirDrop transfer failed");
            }
            OwlyEvent::Withdrawn { id } => {
                senders.remove(&id);
            }
            OwlyEvent::Receiver { .. } | OwlyEvent::Other => {}
        }
    }

    /// Offer files that arrived while macOS was stopped again, once it runs.
    async fn airdrop_retry_pending(&self) {
        if self.vm.status().state != wsm_hypervisor::VmState::Running {
            return;
        }
        let Ok(dir) = std::fs::read_dir(airdrop_pending()) else { return };
        let files: Vec<PathBuf> = dir.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
        if files.is_empty() {
            return;
        }
        if let Err(e) = self.airdrop_deliver(&files, "AirDrop").await {
            debug!(error = %format!("{e:#}"), "AirDrop: waiting files not delivered yet");
        }
    }

    /// Ask in macOS. Declines when macOS is not running or nobody answers in time.
    async fn airdrop_ask(&self, sender: &str, items: &[String], timeout: u64) -> bool {
        if self.ensure_running_for_guest_work().await.is_err() {
            return false;
        }
        let secs = timeout.saturating_sub(2).max(3);
        let script = ask_script(sender, items, secs);
        match self
            .agent_call(move |a| a.exec_shell(&script, Duration::from_secs(secs + 10)))
            .await
        {
            Ok(r) => r.stdout.trim() == "accept",
            Err(e) => {
                debug!(error = %e, "AirDrop: could not ask macOS");
                false
            }
        }
    }

    /// Copy received files into macOS `~/Downloads` through the host bridge.
    async fn airdrop_deliver(&self, files: &[PathBuf], sender: &str) -> Result<()> {
        self.ensure_running_for_guest_work()
            .await
            .map_err(anyhow::Error::msg)?;
        let token = self.agent_token.clone().context("no agent token")?;
        let stage = wsm_core::default_data_dir().join("drops").join("to-macos");
        std::fs::create_dir_all(&stage)?;
        let mut pairs = Vec::new();
        let mut staged_paths = Vec::new();
        for f in files {
            let name = safe_file_name(&f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
            let staged = format!("airdrop-{}", wsm_integration::random_token_hex(8)?);
            let dst = stage.join(&staged);
            tokio::fs::copy(f, &dst)
                .await
                .with_context(|| format!("cannot stage {}", f.display()))?;
            staged_paths.push(dst);
            pairs.push((staged, name));
        }
        let base = format!(
            "http://10.0.2.2:{}/{token}/to-macos",
            self.config.daemon.bridge_drops_port
        );
        let script = deliver_script(&base, &pairs, sender);
        let r = self
            .agent_call(move |a| a.exec_shell(&script, Duration::from_secs(30 * 60)))
            .await;
        for p in &staged_paths {
            let _ = std::fs::remove_file(p);
        }
        let r = r?;
        let saved = r.stdout.lines().filter(|l| !l.trim().is_empty()).count();
        if saved < files.len() {
            bail!("macOS saved {saved} of {} files: {}", files.len(), r.stderr.trim());
        }
        for f in files {
            let _ = std::fs::remove_file(f);
        }
        info!(saved, %sender, "AirDrop files delivered to macOS ~/Downloads");
        Ok(())
    }
}

/// Forward the USB Wi-Fi adapter `id` into WSL with usbipd-win and keep it there while the
/// returned process lives.
async fn forward_adapter_to_wsl(id: &str) -> Result<Child> {
    use wsm_hypervisor::usb::{UsbId, parse_usbipd_state, usbipd_bind_hint};
    let want = UsbId::parse(id).with_context(|| format!("[airdrop] adapter_usb {id:?} is not vid:pid"))?;
    let out = crate::airdrop::command(&["usbipd".into(), "state".into()])?
        .stdin(Stdio::null())
        .output()
        .await
        .context("usbipd-win is needed to give the Wi-Fi adapter to WSL: winget install dorssel.usbipd-win")?;
    let devices = parse_usbipd_state(&String::from_utf8_lossy(&out.stdout))
        .context("could not read `usbipd state`")?;
    let dev = devices
        .iter()
        .find(|d| d.id == Some(want))
        .with_context(|| format!("the AirDrop Wi-Fi adapter {want} is not plugged in"))?;
    let busid = dev.busid.clone().context("the adapter has no USB bus ID")?;
    if !dev.shared {
        bail!("{}", usbipd_bind_hint(&busid, want, &dev.description));
    }
    let child = crate::airdrop::command(&[
        "usbipd".into(),
        "attach".into(),
        "--wsl".into(),
        "--busid".into(),
        busid.clone(),
        "--auto-attach".into(),
    ])?
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .context("could not start usbipd attach")?;
    info!(%busid, "AirDrop: Wi-Fi adapter forwarded into WSL");
    // Give WSL a moment to load the adapter's driver before the radio starts.
    tokio::time::sleep(Duration::from_secs(5)).await;
    Ok(child)
}

/// `dir/name`, or `dir/name (2)` and so on when taken.
fn unique_path(dir: &std::path::Path, name: &std::ffi::OsStr) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let name = name.to_string_lossy();
    (2..)
        .map(|i| dir.join(format!("{name} ({i})")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

#[cfg(test)]
mod tests {
    use super::unique_path;

    #[test]
    fn unique_path_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("wsm-airdrop-unique-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = unique_path(&dir, "a.jpg".as_ref());
        assert_eq!(a, dir.join("a.jpg"));
        std::fs::write(&a, b"x").unwrap();
        assert_eq!(unique_path(&dir, "a.jpg".as_ref()), dir.join("a.jpg (2)"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
