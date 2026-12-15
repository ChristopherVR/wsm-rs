//! Sign in through the selected instance's virtual keyboard.

use std::io::{self, IsTerminal, Write};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Result, bail, ensure};
use wsm_core::{QmpEndpoint, WsmConfig};
use wsm_daemon::{DaemonRequest, DaemonResponse, send_daemon_request};
use wsm_hypervisor::{BlockingQmp, VmBackendKind, VmState, VmStatusReport, keys::TypingPace};

use crate::agent_client::AgentClient;
use crate::{char_to_qmp_keys, provision, read_password_masked};

#[derive(clap::Args, Debug)]
pub struct Login {
    /// Override the saved password (prefer --password-stdin for scripts).
    #[arg(long, conflicts_with = "password_stdin")]
    password: Option<String>,
    /// Read password from stdin (one line, for scripts/pipelines).
    #[arg(long)]
    password_stdin: bool,
    /// QEMU QMP endpoint for sending login keystrokes (default: `daemon.qmp_addr` from config;
    /// `unix:<path>` for a socket path).
    #[arg(long)]
    qmp_addr: Option<String>,
    /// Maximum seconds to wait for the macOS desktop to unlock.
    #[arg(long, default_value_t = 30)]
    wait_secs: u64,
}

// The per-user agent and kCGSessionLoginDoneKey both stay active on the lock screen.
// Read the session in the agent's own GUI context. macOS omits the lock key when
// unlocked. loginwindow can be foreground briefly before secure input is ready.
const PROBE: &str = r#"
ObjC.import("AppKit");
ObjC.import("CoreGraphics");
const s = ObjC.deepUnwrap(ObjC.castRefToObject($.CGSessionCopyCurrentDictionary()));
const app = $.NSWorkspace.sharedWorkspace.frontmostApplication;
const pid = app.processIdentifier;
JSON.stringify({
    user: s.kCGSSessionUserNameKey,
    audit: s.kCGSSessionAuditIDKey,
    active: s.kCGSSessionOnConsoleKey === true && s.kCGSessionLoginDoneKey === true &&
        s.kCGSSessionUserNameKey === $.NSUserName().js && pid > 0,
    locked: s.CGSSessionScreenIsLocked === undefined ? false : s.CGSSessionScreenIsLocked,
    login_window: app.executableURL.path.js === "/System/Library/CoreServices/loginwindow.app/Contents/MacOS/loginwindow",
    secure: s.kCGSSessionSecureInputPID === pid
})
"#;

#[derive(serde::Deserialize)]
struct Session {
    user: String,
    audit: u64,
    active: bool,
    locked: bool,
    login_window: bool,
    secure: bool,
}

impl Session {
    fn same_session(&self, other: &Self) -> bool {
        self.user == other.user && self.audit == other.audit
    }

    fn unlocked(&self) -> bool {
        self.active && !self.locked && !self.login_window
    }

    fn accepts_password(&self) -> bool {
        self.active && self.locked && self.login_window && self.secure
    }
}

fn unverified() -> anyhow::Error {
    anyhow::anyhow!("{}", tr!("Cannot confirm the macOS login screen. Check it with `wsm view`."))
}

/// Only a disconnected agent permits the manual, pre-login path. A failed
/// command or a malformed reply cannot establish where keystrokes would go.
fn probe(agent: &AgentClient, limit: Duration) -> Result<Option<Session>> {
    // Keep the read timeout inside the remaining unlock budget. A general
    // exec_argv call allows an extra ten seconds for command cleanup.
    let request = serde_json::json!({
        "cmd": "exec", "command": "/usr/bin/osascript",
        "args": ["-l", "JavaScript", "-e", PROBE], "shell": false,
        "timeout_secs": limit.as_secs().clamp(1, 5)
    });
    let reply = match agent.request_with_timeout(request, limit.min(Duration::from_secs(6))) {
        Ok(reply) => reply,
        Err(e) => {
            if let Some(e) = e.downcast_ref::<io::Error>()
                && matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::BrokenPipe
                        | io::ErrorKind::UnexpectedEof
                )
            {
                return Ok(None);
            }
            return Err(unverified());
        }
    };
    if reply["ok"] != true || reply["exit_code"] != 0 || reply["timed_out"] == true || reply["truncated"] == true {
        return Err(unverified());
    }
    let stdout = reply["stdout"].as_str().ok_or_else(unverified)?;
    let session: Session = serde_json::from_str(stdout).map_err(|_| unverified())?;
    if !session.active || session.user.is_empty() {
        return Err(unverified());
    }
    Ok(Some(session))
}

fn validate_password(password: &str) -> Result<()> {
    ensure!(!password.is_empty(), "{}", tr!("empty password provided; aborting login"));
    ensure!(
        password.chars().all(|c| char_to_qmp_keys(c).is_some()),
        "{}",
        tr!("unsupported password character for QMP keyboard mapping")
    );
    Ok(())
}

impl Login {
    pub async fn run(self, config: WsmConfig, registered: bool) -> Result<()> {
        let status = crate::current_vm_status(&config).await;
        if let Some(st) = &status {
            if st.vm_name != config.vm.name || st.backend == VmBackendKind::InProcessSimulator {
                return Err(unverified());
            }
            if st.state == VmState::Paused {
                eprintln!("{}", wsm_core::locale::messages().resume);
                let request = send_daemon_request(&config.daemon.control_addr, &DaemonRequest::ResumeVm);
                match tokio::time::timeout(Duration::from_secs(60), request).await?? {
                    DaemonResponse::Ok { .. } => {}
                    DaemonResponse::Error { message } => {
                        bail!("{}", tr!("Could not start macOS: {}", message))
                    }
                    _ => bail!("{}", tr!("Unexpected response to VM start request")),
                }
            } else {
                crate::check_boot_state(st.state, st.last_exit.as_deref())?;
            }
        }
        tokio::task::spawn_blocking(move || self.sign_in(config, status, registered)).await?
    }

    fn sign_in(mut self, mut config: WsmConfig, status: Option<VmStatusReport>, registered: bool) -> Result<()> {
        let agent = AgentClient::new(&config.daemon.guest_agent_addr);
        let before = probe(&agent, Duration::from_secs(6))?;
        if before.as_ref().is_some_and(Session::unlocked) {
            return already_unlocked();
        }
        if before.as_ref().is_some_and(|s| !s.locked) {
            return Err(unverified());
        }

        let check_name = self.qmp_addr.is_none();
        if let Some(addr) = &self.qmp_addr {
            config.daemon.qmp_addr.clone_from(addr);
        }
        let endpoint = status.map(|st| config.daemon.qmp_endpoint(st.backend == VmBackendKind::QemuWslKvm));
        let password = match self.password_for(&config, &agent, before.as_ref(), endpoint.as_ref(), registered)? {
            Some(password) => password,
            None if io::stdin().is_terminal() => read_password_masked(tr!("macOS password: "))?,
            None => {
                bail!("{}", tr!("No matching saved account for this screen. Use `wsm view` or --password-stdin."))
            }
        };
        validate_password(&password)?;
        let mut qmp = connect_keyboard(&config, endpoint.as_ref(), check_name)?;

        // Wake a sleeping display. Recheck after waiting on a prompt or QMP:
        // the user might have unlocked the desktop or switched accounts.
        qmp.release_modifiers().map_err(|_| unverified())?;
        qmp.key_chord(&["shift"], Duration::from_millis(50)).map_err(|_| unverified())?;
        if !ready_for_input(&agent, before.as_ref())? {
            return already_unlocked();
        }
        println!("{}", tr!("Sending sign-in credentials to macOS login screen..."));
        send_password(&mut qmp, &password).map_err(|_| {
            anyhow::anyhow!("{}", tr!("Could not type the password. Check the login screen with `wsm view`."))
        })?;
        drop(password);
        drop(qmp);
        wait_for_unlock(&agent, before.as_ref(), self.wait_secs)?;
        let _ = agent.setup_host_integration(config.daemon.bridge_webdav_port);
        Ok(())
    }

    fn password_for(
        &mut self,
        config: &WsmConfig,
        agent: &AgentClient,
        before: Option<&Session>,
        endpoint: Option<&QmpEndpoint>,
        registered: bool,
    ) -> Result<Option<String>> {
        if let Some(p) = self.password.take() {
            return Ok(Some(p));
        }
        if self.password_stdin {
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            return Ok(Some(line.trim_end_matches(['\r', '\n']).to_owned()));
        }
        // Only the selected instance's local agent and private keyboard may
        // use a managed credential. Never send it to an endpoint override.
        if registered
            && self.qmp_addr.is_none()
            && agent.has_token()
            && agent.addr().parse::<std::net::SocketAddr>().is_ok_and(|a| a.ip().is_loopback())
            && matches!(endpoint, Some(QmpEndpoint::Unix(_) | QmpEndpoint::WslUnix(_)))
            && let Some(session) = before
            && session.active
            && session.locked
            && let Some(account) = provision::load_account(&config.data_dir())
            && account.user == session.user
        {
            return Ok(Some(account.password));
        }
        Ok(None)
    }
}

fn connect_keyboard(config: &WsmConfig, endpoint: Option<&QmpEndpoint>, check_name: bool) -> Result<BlockingQmp> {
    let Some(endpoint) = endpoint else {
        // Preserve manual sign-in for QEMU launched outside wsmd.
        return crate::apple_id::connect_qmp(config);
    };
    let mut qmp = BlockingQmp::connect(endpoint)
        .map_err(|e| anyhow::anyhow!("{}", tr!("could not reach the VM's keyboard (QMP): {}", e)))?;
    if check_name && qmp.execute("query-name", None).map_err(|_| unverified())?["name"] != config.vm.name {
        return Err(unverified());
    }
    Ok(qmp)
}

fn already_unlocked() -> Result<()> {
    println!("{}", tr!("The macOS desktop is already unlocked."));
    Ok(())
}

/// Returns false when the user has already unlocked the same session.
fn ready_for_input(agent: &AgentClient, before: Option<&Session>) -> Result<bool> {
    let started = Instant::now();
    loop {
        sleep(Duration::from_millis(250));
        match (before, probe(agent, Duration::from_secs(4))?) {
            (None, None) => return Ok(true), // manual first sign-in
            (Some(old), Some(now)) if old.same_session(&now) => {
                if now.unlocked() {
                    return Ok(false);
                }
                if now.accepts_password() {
                    return Ok(true);
                }
                if !now.locked || started.elapsed() >= Duration::from_secs(4) {
                    return Err(unverified());
                }
            }
            _ => return Err(unverified()),
        }
    }
}

fn send_password(qmp: &mut BlockingQmp, password: &str) -> Result<()> {
    let hold = Duration::from_millis(60);
    qmp.key_chord(&["meta_l", "a"], hold)?;
    sleep(hold);
    qmp.key_chord(&["backspace"], hold)?;
    sleep(Duration::from_millis(120));
    qmp.type_text(password, TypingPace::default().slower(3))?;
    sleep(Duration::from_millis(180));
    qmp.key_chord(&["ret"], hold)?;
    Ok(())
}

fn wait_for_unlock(agent: &AgentClient, before: Option<&Session>, wait_secs: u64) -> Result<()> {
    let started = Instant::now();
    let timeout = Duration::from_secs(wait_secs.max(1));
    print!("{}", tr!("Waiting for macOS desktop unlock"));
    let _ = io::stdout().flush();
    while started.elapsed() < timeout {
        sleep(Duration::from_millis(350).min(timeout.saturating_sub(started.elapsed())));
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            break;
        }
        if let Ok(Some(now)) = probe(agent, remaining)
            && now.unlocked()
            && before.is_none_or(|s| s.same_session(&now))
        {
            println!();
            println!(
                "{}",
                tr!("macOS desktop unlocked ({}s).", format_args!("{:.1}", started.elapsed().as_secs_f64()))
            );
            return Ok(());
        }
        print!(".");
        let _ = io::stdout().flush();
    }
    println!();
    bail!(
        "{}",
        tr!(
            "Timed out after {}s waiting for macOS sign-in. Check your password or run `wsm view` to inspect the login screen.",
            timeout.as_secs()
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_matching_managed_session_gets_the_saved_password() {
        let dir = std::env::temp_dir().join(format!("wsm-login-{}", std::process::id()));
        let mut config = WsmConfig::default();
        config.vm.data_dir = Some(dir.clone());
        let path = wsm_core::setup_state::account_file_path(&dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"user":"orchard","password":"fixture"}"#).unwrap();
        let mut login = Login { password: None, password_stdin: false, qmp_addr: None, wait_secs: 1 };
        let agent = AgentClient::with_token("127.0.0.1:48001", Some("fixture".into()));
        let no_token = AgentClient::with_token(agent.addr(), None);
        let mut session = Session {
            user: "orchard".into(),
            audit: 1,
            active: true,
            locked: true,
            login_window: true,
            secure: true,
        };
        let socket = config.daemon.qmp_endpoint(false);
        let tcp = QmpEndpoint::Tcp("127.0.0.1:4444".into());
        let read = |login: &mut Login, agent: &AgentClient, session: Option<&Session>, endpoint, registered| {
            login.password_for(&config, agent, session, endpoint, registered).unwrap()
        };
        assert_eq!(read(&mut login, &agent, Some(&session), Some(&socket), true).as_deref(), Some("fixture"));
        assert!(read(&mut login, &agent, None, Some(&socket), true).is_none());
        assert!(read(&mut login, &agent, Some(&session), None, true).is_none());
        assert!(read(&mut login, &agent, Some(&session), Some(&tcp), true).is_none());
        assert!(read(&mut login, &agent, Some(&session), Some(&socket), false).is_none());
        assert!(read(&mut login, &no_token, Some(&session), Some(&socket), true).is_none());
        session.user = "other".into();
        assert!(read(&mut login, &agent, Some(&session), Some(&socket), true).is_none());
        session.user = "orchard".into();
        login.password = Some("override".into());
        assert_eq!(read(&mut login, &agent, Some(&session), Some(&socket), true).as_deref(), Some("override"));
        login.qmp_addr = Some("unix:elsewhere".into());
        assert!(read(&mut login, &agent, Some(&session), Some(&socket), true).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn secure_input_must_belong_to_the_lock_screen() {
        let mut session = Session {
            user: "orchard".into(),
            audit: 1,
            active: true,
            locked: true,
            login_window: true,
            secure: false,
        };
        assert!(!session.accepts_password());
        assert!(!session.unlocked());
        session.secure = true;
        assert!(session.accepts_password());
        session.login_window = false;
        assert!(!session.accepts_password());
        assert!(!session.unlocked());
        session.locked = false;
        assert!(session.unlocked());
        assert!(!session.accepts_password());
    }

    #[test]
    fn invalid_input_is_rejected_without_echoing_characters() {
        for password in ["", "abc\t", "abc\r", "abc\n", "abc\x1b", "abcé"] {
            let message = validate_password(password).unwrap_err().to_string();
            assert!(!message.contains("abc") && !message.contains('é'));
        }
        assert!(validate_password(" aZ9-$! ").is_ok());
    }
}
