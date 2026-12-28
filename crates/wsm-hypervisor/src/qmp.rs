//! QEMU Machine Protocol (QMP) client.
//!
//! QMP is reached over a private AF_UNIX socket (or, for the WSL 2 backend, through a relay
//! process inside WSL), never over a network port by default: QMP has no authentication, so a
//! loopback TCP monitor could be driven by any local user or by a web page. See
//! [`wsm_core::DaemonConfig::qmp_endpoint`].

use std::io::{BufRead, BufReader, Read, Write};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use thiserror::Error;
use wsm_core::QmpEndpoint;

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
    #[error("QMP timed out")]
    Timeout,
}

/// Whether the answers to `query-status` and `query-block` say that QEMU stopped macOS's CPUs
/// because the drive with a disk image is full. It tries the write again when told to go on.
fn held_by_full_disk(status: &str, blocks: &Value) -> bool {
    status == "io-error"
        && blocks
            .as_array()
            .is_some_and(|b| b.iter().any(|d| d["io-status"] == "nospace"))
}

/// Why QEMU does not run macOS's CPUs, if it does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    No,
    /// `stop` was sent, or an older QEMU met an exit from WHPX that it does not know.
    Paused,
    DiskFull,
    /// KVM or WHPX could not go on. Only a new start (or a reset) helps.
    HypervisorFailed,
}

/// Read/write timeout for socket transports, and the overall limit for one async call.
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// Shell script run inside WSL that connects stdin/stdout to the AF_UNIX socket `$1`, with
/// `socat` if installed and Python 3 otherwise (`$2` is the Python program).
const WSL_RELAY_SH: &str = "if command -v socat >/dev/null 2>&1; then exec socat - \"UNIX-CONNECT:$1\"; fi; \
if command -v python3 >/dev/null 2>&1; then exec python3 -c \"$2\" \"$1\"; fi; \
echo 'orchard: install socat or python3 in WSL to reach QEMU' >&2; exit 127";

const WSL_RELAY_PY: &str = "import os,socket,sys,threading
s=socket.socket(socket.AF_UNIX,socket.SOCK_STREAM)
s.connect(sys.argv[1])
def up():
    while True:
        d=os.read(0,65536)
        if not d:
            break
        s.sendall(d)
    s.shutdown(socket.SHUT_WR)
threading.Thread(target=up,daemon=True).start()
while True:
    d=s.recv(65536)
    if not d:
        break
    os.write(1,d)
";

/// Kills the relay process (WSL backend) when the last connection half is dropped.
struct ChildGuard(Mutex<std::process::Child>);

impl ChildGuard {
    fn kill(&self) {
        let mut c = self.0.lock();
        let _ = c.kill();
        let _ = c.wait();
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Blocking QMP connection. Used directly by synchronous callers (`wsm login`) and wrapped by
/// [`QmpClient`] for async code.
pub struct BlockingQmp {
    reader: BufReader<Box<dyn Read + Send>>,
    writer: Box<dyn Write + Send>,
    child: Option<Arc<ChildGuard>>,
}

impl BlockingQmp {
    /// Connect to `endpoint`, read the greeting, and enter command mode (`qmp_capabilities`).
    pub fn connect(endpoint: &QmpEndpoint) -> Result<Self, QmpError> {
        let (reader, writer, child) = open_transport(endpoint)?;
        // A relay pipe has no read timeout, and QEMU greets only one QMP client at a time: while
        // another client (an install, `wsm view`) holds the connection, the greeting never comes.
        // Kill the relay if the handshake does not finish in time, so the read returns and the
        // `wsl.exe` process does not pile up (hundreds did during a long install).
        let handshake = child.clone().map(|guard| {
            let (done, wait) = std::sync::mpsc::channel::<()>();
            std::thread::spawn(move || {
                if wait.recv_timeout(IO_TIMEOUT) != Ok(()) {
                    guard.kill();
                }
            });
            done
        });
        let mut c = Self {
            reader: BufReader::new(reader),
            writer,
            child,
        };
        let _greeting = c.read_json_line()?;
        c.execute("qmp_capabilities", None)?;
        if let Some(done) = handshake {
            let _ = done.send(());
        }
        Ok(c)
    }

    /// Execute a QMP command and return its `"return"` value.
    pub fn execute(&mut self, command: &str, arguments: Option<Value>) -> Result<Value, QmpError> {
        let payload = match arguments {
            Some(args) => json!({ "execute": command, "arguments": args }),
            None => json!({ "execute": command }),
        };
        let mut line = serde_json::to_string(&payload)?;
        line.push('\n');
        self.writer.write_all(line.as_bytes())?;
        self.writer.flush()?;

        // Skip asynchronous QMP `event` notifications until we see `return` or `error`.
        loop {
            let resp = self.read_json_line()?;
            if let Some(ret) = resp.get("return") {
                return Ok(ret.clone());
            }
            if let Some(err) = resp.get("error") {
                return Err(QmpError::RemoteError(err.to_string()));
            }
        }
    }

    /// Send one `input-send-event` batch.
    pub fn input_events(&mut self, events: Vec<Value>) -> Result<(), QmpError> {
        self.execute("input-send-event", Some(crate::keys::events_args(events)))?;
        Ok(())
    }

    /// Release every modifier key, in case one was left held down.
    pub fn release_modifiers(&mut self) -> Result<(), QmpError> {
        let ups = crate::keys::MODIFIERS
            .iter()
            .map(|k| crate::keys::key_event(k, false))
            .collect();
        self.input_events(ups)
    }

    /// Press a chord (such as `["shift", "meta_l", "t"]`) for `hold`, then release it.
    pub fn key_chord(&mut self, keys: &[&str], hold: Duration) -> Result<(), QmpError> {
        let (down, up) = crate::keys::chord_events(keys);
        self.input_events(down)?;
        std::thread::sleep(hold);
        self.input_events(up)
    }

    /// Type `text` key by key at `pace` (see [`crate::keys`]). Characters without a US-layout
    /// key are refused before anything is typed.
    pub fn type_text(&mut self, text: &str, pace: crate::keys::TypingPace) -> Result<(), QmpError> {
        let strokes = crate::keys::text_keystrokes(text).map_err(|c| {
            QmpError::RemoteError(format!("cannot type {c:?} on the virtual keyboard"))
        })?;
        self.release_modifiers()?;
        std::thread::sleep(pace.gap);
        // One event at a time: with Shift released together with its key, a busy guest can still
        // apply it to the next character ("S=" arrives as "S+").
        for (down, up) in strokes {
            for (events, pause) in [(down, pace.hold), (up, pace.gap)] {
                for event in events {
                    self.input_events(vec![event])?;
                    std::thread::sleep(pause);
                }
            }
        }
        Ok(())
    }

    /// Move the tablet pointer to (`fx`, `fy`), fractions of the screen.
    pub fn pointer_move(&mut self, fx: f64, fy: f64) -> Result<(), QmpError> {
        self.input_events(crate::keys::pointer_abs_events(fx, fy))
    }

    /// Left click at (`fx`, `fy`), fractions of the screen.
    pub fn click(&mut self, fx: f64, fy: f64) -> Result<(), QmpError> {
        self.pointer_move(fx, fy)?;
        std::thread::sleep(Duration::from_millis(60));
        self.input_events(vec![crate::keys::button_event(true)])?;
        std::thread::sleep(Duration::from_millis(80));
        self.input_events(vec![crate::keys::button_event(false)])
    }

    fn read_json_line(&mut self) -> Result<Value, QmpError> {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line)?;
        if n == 0 {
            return Err(QmpError::Eof);
        }
        Ok(serde_json::from_str(&line)?)
    }
}

type Transport = (
    Box<dyn Read + Send>,
    Box<dyn Write + Send>,
    Option<Arc<ChildGuard>>,
);

fn open_transport(endpoint: &QmpEndpoint) -> Result<Transport, QmpError> {
    match endpoint {
        QmpEndpoint::Unix(path) => {
            let (r, w) = connect_unix(path)?;
            Ok((r, w, None))
        }
        QmpEndpoint::Tcp(addr) => {
            let s = std::net::TcpStream::connect(addr.as_str())?;
            s.set_read_timeout(Some(IO_TIMEOUT))?;
            s.set_write_timeout(Some(IO_TIMEOUT))?;
            let _ = s.set_nodelay(true);
            Ok((Box::new(s.try_clone()?), Box::new(s), None))
        }
        QmpEndpoint::WslUnix(path) => {
            let mut cmd = wsm_core::wsl::qmp_command(path);
            cmd.args(wsl_relay_args(path))
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let mut child = cmd.spawn()?;
            let stdin = child.stdin.take().ok_or(QmpError::Eof)?;
            let stdout = child.stdout.take().ok_or(QmpError::Eof)?;
            Ok((
                Box::new(stdout),
                Box::new(stdin),
                Some(Arc::new(ChildGuard(Mutex::new(child)))),
            ))
        }
    }
}

/// `wsl.exe` arguments that relay stdin/stdout to the QMP socket `path` inside WSL.
/// `--cd ~` makes a relative `path` resolve against the WSL user's home, like QEMU's.
pub fn wsl_relay_args(path: &str) -> Vec<String> {
    vec![
        "--cd".into(),
        "~".into(),
        "-e".into(),
        "sh".into(),
        "-c".into(),
        WSL_RELAY_SH.into(),
        "orchard-qmp".into(),
        path.into(),
        WSL_RELAY_PY.into(),
    ]
}

/// Connect to the AF_UNIX socket `path`, giving up after `limit`. On Linux a plain connect waits
/// without end when the server's queue is full, which a server that stands still never empties:
/// a hung QEMU (its queue holds one client) or sound server would hang Orchard too.
#[cfg(unix)]
pub(crate) fn connect_within(
    path: &std::path::Path,
    limit: Duration,
) -> std::io::Result<std::os::unix::net::UnixStream> {
    use socket2::{Domain, SockAddr, Socket, Type};
    let s = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    // Linux applies the send timeout to the connect as well.
    s.set_write_timeout(Some(limit))?;
    s.connect(&SockAddr::unix(path)?).map_err(|e| match e.kind() {
        std::io::ErrorKind::WouldBlock => {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "the server does not take connections")
        }
        _ => e,
    })?;
    s.set_write_timeout(None)?;
    Ok(s.into())
}

#[cfg(unix)]
fn connect_unix(
    path: &std::path::Path,
) -> std::io::Result<(Box<dyn Read + Send>, Box<dyn Write + Send>)> {
    let s = connect_within(path, IO_TIMEOUT)?;
    s.set_read_timeout(Some(IO_TIMEOUT))?;
    s.set_write_timeout(Some(IO_TIMEOUT))?;
    Ok((Box::new(s.try_clone()?), Box::new(s)))
}

#[cfg(windows)]
fn connect_unix(
    path: &std::path::Path,
) -> std::io::Result<(Box<dyn Read + Send>, Box<dyn Write + Send>)> {
    // Windows 10 1803+ supports AF_UNIX stream sockets; std has no wrapper, socket2 does.
    use socket2::{Domain, SockAddr, Socket, Type};
    let s = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    s.connect(&SockAddr::unix(path)?)?;
    s.set_read_timeout(Some(IO_TIMEOUT))?;
    s.set_write_timeout(Some(IO_TIMEOUT))?;
    Ok((Box::new(s.try_clone()?), Box::new(s)))
}

#[cfg(not(any(unix, windows)))]
fn connect_unix(
    _path: &std::path::Path,
) -> std::io::Result<(Box<dyn Read + Send>, Box<dyn Write + Send>)> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "AF_UNIX sockets are not supported on this platform",
    ))
}

/// Async QEMU Machine Protocol (QMP) client for live VM pause/resume, dynamic port forwarding,
/// key injection, and graceful ACPI shutdown. Each call runs the blocking transport on
/// Tokio's blocking pool, so the async runtime is never stalled by QEMU.
pub struct QmpClient {
    conn: Option<BlockingQmp>,
    child: Option<Arc<ChildGuard>>,
}

impl Drop for QmpClient {
    fn drop(&mut self) {
        // A call that timed out still owns the connection on a blocking thread: stopping the
        // relay process ends its read so the thread exits.
        if let Some(c) = &self.child {
            c.kill();
        }
    }
}

impl QmpClient {
    /// Connect to `endpoint` and perform the mandatory `qmp_capabilities` handshake.
    pub async fn connect(endpoint: &QmpEndpoint) -> Result<Self, QmpError> {
        let ep = endpoint.clone();
        let conn = run_blocking(move || BlockingQmp::connect(&ep)).await?;
        let child = conn.child.clone();
        Ok(Self {
            conn: Some(conn),
            child,
        })
    }

    /// Execute an arbitrary QMP command and return the `"return"` value.
    pub async fn execute(&mut self, command: &str, arguments: Option<Value>) -> Result<Value, QmpError> {
        let mut conn = self.conn.take().ok_or(QmpError::Eof)?;
        let command = command.to_string();
        let (conn, result) = run_blocking(move || {
            let r = conn.execute(&command, arguments);
            Ok((conn, r))
        })
        .await?;
        self.conn = Some(conn);
        result
    }

    pub async fn query_status(&mut self) -> Result<String, QmpError> {
        let ret = self.execute("query-status", None).await?;
        Ok(ret
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string())
    }

    /// Whether QEMU holds macOS, and why.
    pub async fn held(&mut self) -> Result<Held, QmpError> {
        let status = self.query_status().await?;
        Ok(match status.as_str() {
            "internal-error" => Held::HypervisorFailed,
            "paused" => Held::Paused,
            "io-error" => {
                let blocks = self.execute("query-block", None).await?;
                if held_by_full_disk(&status, &blocks) { Held::DiskFull } else { Held::No }
            }
            _ => Held::No,
        })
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

    /// Hold Control-Option-Command-Power, macOS's own "quit everything and shut down" keys. With
    /// the hypervisor flag hidden, macOS 15 and later ignore the short ACPI press of
    /// [`Self::system_powerdown`] but honour this at the desktop (measured by quickemu).
    pub async fn hold_shutdown_keys(&mut self) -> Result<(), QmpError> {
        self.execute("send-key", Some(shutdown_keys())).await?;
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
}

/// Run blocking QMP I/O off the async runtime, bounded by [`IO_TIMEOUT`] plus slack for the
/// WSL relay's start-up.
async fn run_blocking<T, F>(f: F) -> Result<T, QmpError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, QmpError> + Send + 'static,
{
    let task = tokio::task::spawn_blocking(f);
    match tokio::time::timeout(IO_TIMEOUT + Duration::from_secs(10), task).await {
        Ok(Ok(r)) => r,
        Ok(Err(join)) => Err(QmpError::Io(std::io::Error::other(join.to_string()))),
        Err(_) => Err(QmpError::Timeout),
    }
}

/// `send-key` arguments for [`QmpClient::hold_shutdown_keys`].
fn shutdown_keys() -> Value {
    let keys: Vec<Value> = ["ctrl", "alt", "meta_l", "power"]
        .iter()
        .map(|k| json!({ "type": "qcode", "data": k }))
        .collect();
    json!({ "keys": keys, "hold-time": 2000 })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bind an AF_UNIX listener at `path` and return a function that accepts one client.
    #[cfg(unix)]
    fn listen_unix(
        path: &std::path::Path,
    ) -> impl FnOnce() -> (Box<dyn Read + Send>, Box<dyn Write + Send>) + Send + 'static {
        let l = std::os::unix::net::UnixListener::bind(path).unwrap();
        move || {
            let (s, _) = l.accept().unwrap();
            (Box::new(s.try_clone().unwrap()), Box::new(s))
        }
    }

    #[cfg(windows)]
    fn listen_unix(
        path: &std::path::Path,
    ) -> impl FnOnce() -> (Box<dyn Read + Send>, Box<dyn Write + Send>) + Send + 'static {
        use socket2::{Domain, SockAddr, Socket, Type};
        let l = Socket::new(Domain::UNIX, Type::STREAM, None).unwrap();
        l.bind(&SockAddr::unix(path).unwrap()).unwrap();
        l.listen(1).unwrap();
        move || {
            let (s, _) = l.accept().unwrap();
            (Box::new(s.try_clone().unwrap()), Box::new(s))
        }
    }

    #[test]
    fn only_a_vm_qemu_stopped_for_space_is_held_by_a_full_disk() {
        let blocks = |s: &str| json!([{ "device": "OpenCoreBoot" }, { "device": "MacHDD", "io-status": s }]);
        assert!(held_by_full_disk("io-error", &blocks("nospace")));
        assert!(!held_by_full_disk("io-error", &blocks("failed")));
        // Told to go on, or paused by a person.
        assert!(!held_by_full_disk("running", &blocks("nospace")));
        assert!(!held_by_full_disk("paused", &blocks("nospace")));
    }

    /// A server that stands still with a full queue, like a hung QEMU, does not hang the client.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_connect_to_a_full_queue_gives_up() {
        use socket2::{Domain, SockAddr, Socket, Type};
        let dir = std::env::temp_dir().join(format!("wsm-qmp-full-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("f.sock");
        let _ = std::fs::remove_file(&path);
        let server = Socket::new(Domain::UNIX, Type::STREAM, None).unwrap();
        server.bind(&SockAddr::unix(&path).unwrap()).unwrap();
        server.listen(1).unwrap();
        let (done, wait) = std::sync::mpsc::channel();
        let p = path.clone();
        std::thread::spawn(move || {
            let mut taken = Vec::new();
            let err = loop {
                match connect_within(&p, Duration::from_millis(200)) {
                    Ok(s) if taken.len() < 8 => taken.push(s),
                    Ok(_) => break None,
                    Err(e) => break Some(e.kind()),
                }
            };
            let _ = done.send(err);
        });
        let err = wait.recv_timeout(Duration::from_secs(10)).expect("the connect never returned");
        assert_eq!(err, Some(std::io::ErrorKind::TimedOut));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fake QEMU: greeting, then an event and a `return` per request line.
    #[cfg(any(unix, windows))]
    #[test]
    fn talks_qmp_over_a_unix_socket() {
        let dir = std::env::temp_dir().join(format!("wsm-qmp-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("q.sock");
        let _ = std::fs::remove_file(&path);
        let accept = listen_unix(&path);
        let server = std::thread::spawn(move || {
            let (r, mut w) = accept();
            let mut r = BufReader::new(r);
            w.write_all(b"{\"QMP\":{}}\n").unwrap();
            let mut line = String::new();
            let mut seen = Vec::new();
            while r.read_line(&mut line).unwrap_or(0) > 0 {
                let v: Value = serde_json::from_str(&line).unwrap();
                seen.push(v["execute"].as_str().unwrap().to_string());
                w.write_all(b"{\"event\":\"X\"}\n{\"return\":{\"status\":\"running\"}}\n")
                    .unwrap();
                line.clear();
            }
            seen
        });
        let mut c = BlockingQmp::connect(&QmpEndpoint::Unix(path.clone())).unwrap();
        let ret = c.execute("query-status", None).unwrap();
        assert_eq!(ret["status"], "running");
        drop(c);
        assert_eq!(server.join().unwrap(), ["qmp_capabilities", "query-status"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `type_text` releases modifiers, then sends explicit down and up batches per character.
    #[cfg(any(unix, windows))]
    #[test]
    fn types_text_as_explicit_key_events() {
        let dir = std::env::temp_dir().join(format!("wsm-qmp-type-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("t.sock");
        let _ = std::fs::remove_file(&path);
        let accept = listen_unix(&path);
        let server = std::thread::spawn(move || {
            let (r, mut w) = accept();
            let mut r = BufReader::new(r);
            w.write_all(b"{\"QMP\":{}}\n").unwrap();
            let mut line = String::new();
            let mut seen = Vec::new();
            while r.read_line(&mut line).unwrap_or(0) > 0 {
                seen.push(serde_json::from_str::<Value>(&line).unwrap());
                w.write_all(b"{\"return\":{}}\n").unwrap();
                line.clear();
            }
            seen
        });
        let mut c = BlockingQmp::connect(&QmpEndpoint::Unix(path.clone())).unwrap();
        let fast = crate::keys::TypingPace {
            hold: Duration::from_millis(1),
            gap: Duration::from_millis(1),
        };
        c.type_text("aB", fast).unwrap();
        assert!(c.type_text("\u{e9}", fast).is_err());
        drop(c);
        let seen = server.join().unwrap();
        assert_eq!(seen[0]["execute"], "qmp_capabilities");
        let events: Vec<&Value> = seen[1..].iter().map(|v| &v["arguments"]["events"]).collect();
        assert_eq!(events[0].as_array().unwrap().len(), crate::keys::MODIFIERS.len());
        assert_eq!(events[1][0]["data"]["key"]["data"], "a");
        assert_eq!(events[1][0]["data"]["down"], true);
        assert_eq!(events[2][0]["data"]["down"], false);
        assert_eq!(events[3][0]["data"]["key"]["data"], "shift");
        assert_eq!(events[4][0]["data"]["key"]["data"], "b");
        assert_eq!(events[5][0]["data"]["key"]["data"], "b");
        assert_eq!(events[6][0]["data"]["key"]["data"], "shift");
        assert_eq!(events[6][0]["data"]["down"], false);
        assert_eq!(events.len(), 7, "nothing typed for the refused text");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Starts a real, empty QEMU (`-machine none`, no guest) on a private socket and talks QMP
    /// to it. Set `WSM_TEST_QEMU` to the QEMU binary:
    /// `WSM_TEST_QEMU=qemu-system-x86_64 cargo test -p wsm-hypervisor -- --ignored real_qemu`.
    #[test]
    #[ignore]
    fn real_qemu_serves_qmp_on_a_unix_socket() {
        let qemu = std::env::var("WSM_TEST_QEMU").expect("set WSM_TEST_QEMU");
        let dir = std::env::temp_dir().join(format!("wsm-qemu-qmp-{}", std::process::id()));
        wsm_core::create_private_dir(&dir).unwrap();
        let ep = QmpEndpoint::Unix(dir.join("qmp.sock"));
        let mut child = std::process::Command::new(qemu)
            .args(["-machine", "none", "-nodefaults", "-display", "none", "-qmp"])
            .arg(ep.qemu_arg())
            .spawn()
            .unwrap();
        let mut conn = None;
        for _ in 0..100 {
            if let Ok(c) = BlockingQmp::connect(&ep) {
                conn = Some(c);
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut c = conn.expect("QEMU did not open its QMP socket");
        let status = c.execute("query-status", None).unwrap();
        assert!(status.get("status").is_some(), "{status}");
        let _ = c.execute("quit", None);
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A QEMU busy with another client accepts but never greets: the connect gives up and its
    /// `wsl.exe` relay exits. Needs WSL 2 with python3.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn wsl_relay_without_greeting_times_out_and_exits() {
        let sock = format!(".orchard/run/qmp-silent-{}.sock", std::process::id());
        let server = r#"
import os, socket, sys, time
p = sys.argv[1]
os.makedirs(os.path.dirname(p), mode=0o700, exist_ok=True)
if os.path.exists(p): os.unlink(p)
s = socket.socket(socket.AF_UNIX); s.bind(p); s.listen(8)
print('ready', flush=True)
time.sleep(40)
os.unlink(p)
"#;
        let mut srv = std::process::Command::new("wsl")
            .args(["--cd", "~", "-e", "python3", "-c", server, &sock])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        BufReader::new(srv.stdout.take().unwrap()).read_line(&mut ready).unwrap();
        let count = || {
            let out = std::process::Command::new("powershell")
                .args(["-NoProfile", "-Command", &format!("(Get-CimInstance Win32_Process -Filter \"Name='wsl.exe'\" | Where-Object {{ $_.CommandLine -match 'UNIX-CONNECT' -and $_.CommandLine -match 'qmp-silent-{}' }}).Count", std::process::id())])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().parse::<u32>().unwrap_or(0)
        };
        let started = std::time::Instant::now();
        assert!(BlockingQmp::connect(&QmpEndpoint::WslUnix(sock)).is_err());
        assert!(started.elapsed() < IO_TIMEOUT + Duration::from_secs(5), "{:?}", started.elapsed());
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(count(), 0, "the relay is gone");
        let _ = srv.kill();
        srv.wait().unwrap();
    }

    /// Needs WSL 2 with python3: `cargo test -p wsm-hypervisor -- --ignored wsl_relay`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn wsl_relay_reaches_a_socket_in_wsl() {
        let sock = format!(".orchard/run/qmp-test-{}.sock", std::process::id());
        let server = r#"
import os, socket, sys
p = sys.argv[1]
os.makedirs(os.path.dirname(p), mode=0o700, exist_ok=True)
try:
    os.unlink(p)
except FileNotFoundError:
    pass
s = socket.socket(socket.AF_UNIX)
s.bind(p)
s.listen(1)
print('ready', flush=True)
c, _ = s.accept()
f = c.makefile('rwb', buffering=0)
f.write(b'{"QMP":{}}\n')
for line in f:
    f.write(b'{"return":{"status":"running"}}\n')
os.unlink(p)
"#;
        // The default distribution (python3), with no QMP record: what clients use for a VM an
        // older wsmd started.
        let mut srv = std::process::Command::new("wsl")
            .args(["--cd", "~", "-e", "python3", "-c", server, &sock])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        BufReader::new(srv.stdout.take().unwrap()).read_line(&mut ready).unwrap();
        assert_eq!(ready.trim(), "ready");
        let mut c = BlockingQmp::connect(&QmpEndpoint::WslUnix(sock)).unwrap();
        assert_eq!(c.execute("query-status", None).unwrap()["status"], "running");
        drop(c);
        let _ = srv.wait();
    }

    #[test]
    fn wsl_relay_runs_from_the_wsl_home() {
        let a = wsl_relay_args(".orchard/run/qmp-47902.sock");
        assert_eq!(&a[..5], ["--cd", "~", "-e", "sh", "-c"]);
        assert_eq!(a[7], ".orchard/run/qmp-47902.sock");
        assert!(a[5].contains("UNIX-CONNECT:$1"));
    }
}
