//! Sign in through the selected instance's virtual keyboard.

use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Result, bail, ensure};
use wsm_core::{QmpEndpoint, WsmConfig};
use wsm_daemon::{DaemonRequest, DaemonResponse, send_daemon_request};
use wsm_hypervisor::{BlockingQmp, VmBackendKind, VmState, VmStatusReport, keys::TypingPace};
use wsm_integration::auto_login::{self, AutoLogin};

use crate::agent_client::AgentClient;
use crate::provision::{self, AccountFile};
use crate::{char_to_qmp_keys, read_password_masked};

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
        let given = self.password.is_some() || self.password_stdin;
        let keeps_account = self.keeps_account(&agent, endpoint.as_ref(), registered);
        let (password, saved) = match self.password_for(&config, &agent, before.as_ref(), endpoint.as_ref(), registered)? {
            Some(password) => (password, !given),
            None if io::stdin().is_terminal() => (read_password_masked(tr!("macOS password: "))?, false),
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
        drop(qmp);
        let now = wait_for_unlock(&agent, before.as_ref(), self.wait_secs, saved)?;
        if !saved && keeps_account {
            save_typed_password(&agent, &config.data_dir(), AccountFile { user: now.user, password });
        }
        let _ = agent.setup_host_integration(config.daemon.bridge_webdav_port);
        Ok(())
    }

    /// Only the selected instance's local agent and private keyboard may use the managed
    /// account, and only what they unlocked may change it. Never an endpoint override.
    fn keeps_account(&self, agent: &AgentClient, endpoint: Option<&QmpEndpoint>, registered: bool) -> bool {
        registered
            && self.qmp_addr.is_none()
            && agent.is_private()
            && matches!(endpoint, Some(QmpEndpoint::Unix(_) | QmpEndpoint::WslUnix(_)))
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
        if self.keeps_account(agent, endpoint, registered)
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

/// What became of a password the user typed.
#[derive(Debug, PartialEq, Eq)]
enum Typed {
    /// Another user's, or the saved one.
    NothingToSave,
    /// macOS did not confirm it.
    Unconfirmed,
    Saved,
}

/// Save `typed` if it is a new password of the managed account. The desktop can also open
/// without it (automatic login while macOS starts, somebody at the screen), so macOS has to
/// confirm it first.
fn update_account(data_dir: &Path, typed: &AccountFile, confirm: impl FnOnce() -> bool) -> Result<Typed> {
    match provision::load_account(data_dir) {
        Some(account) if account.user == typed.user && account.password != typed.password => {}
        _ => return Ok(Typed::NothingToSave),
    }
    if !confirm() {
        return Ok(Typed::Unconfirmed);
    }
    provision::save_account(data_dir, typed)?;
    Ok(Typed::Saved)
}

fn save_typed_password(agent: &AgentClient, data_dir: &Path, typed: AccountFile) {
    let confirm = || auto_login::password_accepted(agent, &typed).unwrap_or(false);
    match update_account(data_dir, &typed, confirm) {
        Ok(Typed::NothingToSave) => {}
        Ok(Typed::Unconfirmed) => {
            eprintln!("{}", tr!("warning: macOS did not confirm this password, so Orchard keeps the one it has saved."))
        }
        Ok(Typed::Saved) => {
            println!("{}", tr!("Orchard saved the new macOS password."));
            // macOS would still sign in with the old one at its next start.
            if auto_login::restore(agent, &typed).is_ok_and(|a| a == AutoLogin::Restored) {
                println!("{}", tr!("Automatic login uses the new password too."));
            }
        }
        Err(e) => eprintln!("{}", tr!("warning: could not save the new macOS password: {}", format_args!("{:#}", e))),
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

fn wait_for_unlock(agent: &AgentClient, before: Option<&Session>, wait_secs: u64, saved: bool) -> Result<Session> {
    let started = Instant::now();
    let timeout = Duration::from_secs(wait_secs.max(1));
    print!("{}", tr!("Waiting for macOS desktop unlock"));
    let _ = io::stdout().flush();
    let mut still_locked = false;
    while started.elapsed() < timeout {
        sleep(Duration::from_millis(350).min(timeout.saturating_sub(started.elapsed())));
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            break;
        }
        let now = probe(agent, remaining).ok().flatten().filter(|now| before.is_none_or(|s| s.same_session(now)));
        still_locked = now.as_ref().is_some_and(Session::accepts_password);
        if let Some(now) = now.filter(Session::unlocked) {
            println!();
            println!(
                "{}",
                tr!("macOS desktop unlocked ({}s).", format_args!("{:.1}", started.elapsed().as_secs_f64()))
            );
            return Ok(now);
        }
        print!(".");
        let _ = io::stdout().flush();
    }
    println!();
    if saved && still_locked {
        bail!("{}", saved_password_refused(timeout.as_secs()));
    }
    bail!(
        "{}",
        tr!(
            "Timed out after {}s waiting for macOS sign-in. Check your password or run `wsm view` to inspect the login screen.",
            timeout.as_secs()
        )
    )
}

fn saved_password_refused(secs: u64) -> String {
    tr!(
        "macOS did not accept Orchard's saved password within {}s. It was probably changed inside macOS. Sign in with `wsm login --password <new>`, and Orchard saves the new one.",
        secs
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
    fn a_typed_password_is_saved_only_for_the_managed_account_and_when_confirmed() {
        let dir = std::env::temp_dir().join(format!("wsm-login-save-{}", std::process::id()));
        let account = |user: &str, password: &str| AccountFile { user: user.into(), password: password.into() };
        let saved = || provision::load_account(&dir);
        let never = || -> bool { panic!("nothing to confirm") };
        // No account of Orchard's: none is made.
        assert_eq!(update_account(&dir, &account("orchard", "new"), never).unwrap(), Typed::NothingToSave);
        assert_eq!(saved(), None);

        let old = account("orchard", "old");
        provision::save_account(&dir, &old).unwrap();
        for typed in [&old, &account("other", "new")] {
            assert_eq!(update_account(&dir, typed, never).unwrap(), Typed::NothingToSave);
        }
        let new = account("orchard", "new");
        assert_eq!(update_account(&dir, &new, || false).unwrap(), Typed::Unconfirmed);
        assert_eq!(saved(), Some(old));
        assert_eq!(update_account(&dir, &new, || true).unwrap(), Typed::Saved);
        assert_eq!(saved(), Some(new));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_refused_saved_password_says_how_to_save_the_new_one() {
        let message = saved_password_refused(30);
        assert!(message.contains("30") && message.contains("`wsm login --password <new>`"), "{message}");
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
