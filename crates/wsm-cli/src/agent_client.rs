//! Re-export of the shared `orchard-agent` client (lives in `wsm-integration` so the daemon
//! can use it too).

pub use wsm_integration::agent::*;

/// Pixels per macOS point when macOS cannot be asked: Orchard gives a Retina display 3840 or
/// more pixels across, and macOS uses 2x there.
pub(crate) fn usual_density(px_width: u32) -> u32 {
    if px_width >= 3840 { 2 } else { 1 }
}

/// Pixels per macOS point on a display `px_width` pixels wide: 2 when it runs as Retina.
pub(crate) fn display_density(agent_addr: Option<&str>, px_width: u32) -> u32 {
    // Too small to be Retina, so do not spend half a second asking.
    if px_width < 2400 {
        return 1;
    }
    let asked = agent_addr.and_then(|addr| {
        let script = "ObjC.import('AppKit'); $.NSScreen.screens.objectAtIndex(0).frame.size.width";
        let args = ["-l", "JavaScript", "-e", script].map(String::from);
        let r = AgentClient::new(addr)
            .exec_argv("/usr/bin/osascript", &args, std::time::Duration::from_secs(5))
            .ok()?;
        density_of(px_width, r.stdout.trim().parse().ok()?)
    });
    asked.unwrap_or_else(|| usual_density(px_width))
}

fn density_of(px_width: u32, points: f64) -> Option<u32> {
    (points >= 1.0).then(|| (px_width as f64 / points).round().clamp(1.0, 3.0) as u32)
}

/// The guest's major macOS version, as every agent reports it in `ping`.
pub(crate) fn guest_macos_major(agent_addr: Option<&str>) -> Option<u32> {
    let reply = AgentClient::new(agent_addr?).request(serde_json::json!({ "cmd": "ping" })).ok()?;
    macos_major(reply["macos"].as_str()?)
}

/// From "Version 26.2 (Build 25C56)", whose words follow the language of macOS.
fn macos_major(version: &str) -> Option<u32> {
    let digits = version.trim_start_matches(|c: char| !c.is_ascii_digit());
    digits.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

#[cfg(test)]
#[test]
fn macos_major_is_read_from_any_language() {
    assert_eq!(macos_major("Version 26.2 (Build 25C56)"), Some(26));
    assert_eq!(macos_major("\u{7248}\u{672c}15.7\u{ff08}24G222\u{ff09}"), Some(15));
    assert_eq!(macos_major("27.0"), Some(27));
    assert_eq!(macos_major("macOS"), None);
}

#[cfg(test)]
#[test]
fn density_follows_the_macos_display() {
    assert_eq!(density_of(3840, 1920.0), Some(2));
    assert_eq!(density_of(3840, 3840.0), Some(1));
    assert_eq!(density_of(2560, 2560.0), Some(1));
    assert_eq!(density_of(3840, 0.0), None);
    assert_eq!((usual_density(1920), usual_density(2560), usual_density(3840)), (1, 1, 2));
    assert_eq!(display_density(None, 1920), 1);
}

/// Whether macOS's network answers but nothing listens on the agent's port: QEMU's port forward
/// accepts the connection and closes it. A macOS that is still booting stays silent instead.
/// The agent only runs in a signed-in session, so at the login window this is what the host sees.
pub(crate) fn agent_port_closed(agent: &AgentClient) -> bool {
    use std::io::ErrorKind;
    agent.request(serde_json::json!({ "cmd": "ping" })).is_err_and(|e| {
        e.downcast_ref::<std::io::Error>().is_some_and(|e| {
            matches!(
                e.kind(),
                ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
                    | ErrorKind::UnexpectedEof
            )
        })
    })
}

#[cfg(test)]
#[test]
fn a_closed_forward_differs_from_a_silent_one() {
    let serve = |close: bool| {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            use std::io::BufRead as _;
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            let _ = std::io::BufReader::new(&stream).read_line(&mut line);
            if !close {
                std::thread::sleep(std::time::Duration::from_secs(8));
            }
        });
        AgentClient::with_token(addr, None)
    };
    assert!(agent_port_closed(&serve(true)));
    assert!(!agent_port_closed(&serve(false)));
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Probe {
    Agent,
    Window,
}

/// Asks a starting macOS again and again whether it is ready, without waiting for the previous
/// answer: QEMU accepts connections before macOS listens, and such a connection stays silent
/// until its 5 s timeout, although macOS may be ready long before that.
pub(crate) struct BootProbes {
    agent: AgentClient,
    purpose: Probe,
    replies: tokio::sync::mpsc::UnboundedSender<ReadyGuest>,
    first: tokio::sync::mpsc::UnboundedReceiver<ReadyGuest>,
}

impl BootProbes {
    /// Time between two probes.
    const EVERY: std::time::Duration = std::time::Duration::from_millis(600);

    pub fn new(agent: AgentClient, purpose: Probe) -> Self {
        let (replies, first) = tokio::sync::mpsc::unbounded_channel();
        Self { agent, purpose, replies, first }
    }

    /// Send one more probe and wait until the next one is due for an answer to any of them.
    pub async fn next(&mut self) -> Option<ReadyGuest> {
        let (agent, purpose, replies) = (self.agent.clone(), self.purpose, self.replies.clone());
        // Not a Tokio blocking task: the runtime would wait for the silent ones when `wsm` ends.
        std::thread::spawn(move || {
            if let Some(reply) = ReadyGuest::ask(agent, purpose) {
                let _ = replies.send(reply);
            }
        });
        tokio::time::timeout(Self::EVERY, self.first.recv()).await.ok()?
    }
}

/// Metadata from the first successful, authenticated ping, valid for this launch only.
pub(crate) struct ReadyGuest {
    pub agent: AgentClient,
    pub macos: Option<String>,
    pub sign_in_browser: bool,
    display_awake: bool,
}

impl ReadyGuest {
    pub async fn probe(agent: &AgentClient, purpose: Probe) -> Option<Self> {
        let agent = agent.clone();
        tokio::task::spawn_blocking(move || Self::ask(agent, purpose)).await.ok()?
    }

    fn ask(agent: AgentClient, purpose: Probe) -> Option<Self> {
        let mut request = serde_json::json!({ "cmd": "ping" });
        if purpose == Probe::Window {
            request["check_display"] = true.into();
        }
        let reply = agent.request(request).ok()?;
        (reply["ok"] == true).then(|| Self {
            agent,
            macos: reply["macos"].as_str().map(str::to_owned),
            sign_in_browser: reply["sign_in_browser"] == true,
            display_awake: reply["display_awake"] == true,
        })
    }

    pub async fn wake_display_if_needed(self) -> anyhow::Result<()> {
        // An old agent omits display_awake. Keep the existing best-effort wake for
        // sleeping displays and for any reply that does not confirm an active display.
        if !self.display_awake {
            tokio::task::spawn_blocking(move || {
                let _ = self.agent.exec_argv(
                    "caffeinate",
                    &["-u".into(), "-t".into(), "1".into()],
                    std::time::Duration::from_secs(5),
                );
            })
            .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead as _, Write as _};

    #[tokio::test]
    async fn a_silent_connection_does_not_delay_the_next_probe() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            // QEMU's side of a macOS that is still starting: accepted, never answered.
            let mut silent = Vec::new();
            for (n, conn) in listener.incoming().flatten().enumerate() {
                if n < 2 {
                    silent.push(conn);
                    continue;
                }
                let mut line = String::new();
                let _ = std::io::BufReader::new(&conn).read_line(&mut line);
                let _ = (&conn).write_all(b"{\"ok\":true,\"macos\":\"26.7.5\"}\n");
            }
        });
        let mut probes = BootProbes::new(AgentClient::with_token(addr, None), Probe::Agent);
        let started = std::time::Instant::now();
        let reply = loop {
            if let Some(reply) = probes.next().await {
                break reply;
            }
            assert!(started.elapsed().as_secs() < 30, "never answered");
        };
        assert_eq!(reply.macos.as_deref(), Some("26.7.5"));
        assert!(started.elapsed().as_secs() < 4, "waited for a silent connection");
    }
}
