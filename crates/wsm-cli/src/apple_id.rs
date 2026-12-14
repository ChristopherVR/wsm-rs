//! `wsm apple-id`: sign macOS in to an Apple Account once, for iCloud, Messages, FaceTime and
//! the App Store.
//!
//! The account comes from `--account`, `WSM_APPLE_ID` or `[apple_id] account` in wsm.toml. The
//! password is never stored: with `WSM_APPLE_ID_PASSWORD` set it is typed for you, otherwise
//! you type it yourself in the macOS window this command opens. Apple then asks for a
//! verification code from one of your devices, which you type in the same window.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use wsm_core::WsmConfig;
use wsm_integration::agent::{AgentClient, GuestWindowInfo};

/// System Settings, Apple Account pane (macOS 13 and later).
const APPLE_ACCOUNT_PANE: &str = "x-apple.systempreferences:com.apple.systempreferences.AppleIDSettings";

#[derive(Subcommand, Debug, Clone)]
pub enum AppleIdCommands {
    /// Open the Apple Account sign-in in macOS and fill in the account (and the password when
    /// `WSM_APPLE_ID_PASSWORD` is set). You finish with the verification code in the window.
    SignIn {
        /// Apple Account email or phone number (default: `WSM_APPLE_ID`, then `[apple_id]
        /// account` in wsm.toml).
        #[arg(long)]
        account: Option<String>,
        /// Do not open the macOS window (`wsm view`) for you.
        #[arg(long)]
        no_view: bool,
    },
    /// Show whether macOS is signed in, and to which account.
    Status,
}

pub async fn cmd_apple_id(config: &WsmConfig, action: AppleIdCommands) -> Result<()> {
    match action {
        AppleIdCommands::Status => {
            let agent = ready_agent(config).await?;
            match signed_in_account(&agent)? {
                Some(a) => println!("{}", tr!("macOS is signed in to the Apple Account {}.", a)),
                None => println!("{}", crate::i18n::translate("macOS is not signed in to an Apple Account. Run `wsm apple-id sign-in`.")),
            }
            Ok(())
        }
        AppleIdCommands::SignIn { account, no_view } => sign_in(config, account, no_view).await,
    }
}

/// `--account`, then `WSM_APPLE_ID`, then wsm.toml.
pub fn resolve_account(arg: Option<String>, env: Option<String>, config: &WsmConfig) -> Option<String> {
    [arg, env, config.apple_id.account.clone()]
        .into_iter()
        .flatten()
        .map(|a| a.trim().to_string())
        .find(|a| !a.is_empty())
}

async fn ready_agent(config: &WsmConfig) -> Result<AgentClient> {
    if !crate::ensure_guest_ready(config).await {
        bail!("{}", crate::i18n::translate("macOS did not come up; check `wsm status`"));
    }
    let token = wsm_integration::agent::load_or_create_agent_token()?;
    Ok(AgentClient::with_token(config.daemon.guest_agent_addr.clone(), Some(token)))
}

/// The signed-in Apple Account, from `~/Library/Preferences/MobileMeAccounts.plist`.
fn signed_in_account(agent: &AgentClient) -> Result<Option<String>> {
    let r = agent.exec_shell(
        "/usr/libexec/PlistBuddy -c 'Print :Accounts:0:AccountID' \"$HOME/Library/Preferences/MobileMeAccounts.plist\" 2>/dev/null",
        Duration::from_secs(20),
    )?;
    let id = r.stdout.trim();
    Ok((r.exit_code == 0 && !id.is_empty()).then(|| id.to_string()))
}

async fn sign_in(config: &WsmConfig, account: Option<String>, no_view: bool) -> Result<()> {
    let account = resolve_account(account, std::env::var("WSM_APPLE_ID").ok(), config).context(
        crate::i18n::translate("no Apple Account given: pass --account, set WSM_APPLE_ID, or add `[apple_id] account = \"you@example.com\"` to wsm.toml"),
    )?;
    if !wsm_hypervisor::keys::is_typable(&account) {
        bail!("{}", tr!("the account {} has characters Orchard cannot type; sign in yourself in System Settings (`wsm view`)", format_args!("{:?}", account)));
    }
    let password = std::env::var("WSM_APPLE_ID_PASSWORD").ok().filter(|p| !p.is_empty());
    if let Some(p) = &password
        && !wsm_hypervisor::keys::is_typable(p)
    {
        bail!("{}", crate::i18n::translate("WSM_APPLE_ID_PASSWORD has characters Orchard cannot type; unset it and type the password in the macOS window"));
    }

    let agent = ready_agent(config).await?;
    if let Some(current) = signed_in_account(&agent)? {
        println!("{}", tr!("macOS is already signed in to the Apple Account {}.", current));
        return Ok(());
    }

    println!("{}", crate::i18n::translate("Opening the Apple Account sign-in in System Settings..."));
    let r = agent.exec_shell(
        &format!("/usr/bin/open '{APPLE_ACCOUNT_PANE}' && sleep 4 && /usr/bin/osascript -e 'tell application \"System Settings\" to activate' >/dev/null 2>&1; true"),
        Duration::from_secs(60),
    )?;
    if r.exit_code != 0 {
        bail!("{}", tr!("could not open System Settings: {}", r.stderr.trim()));
    }
    if !no_view {
        // The whole macOS screen, so the sign-in sheet and the code prompt are visible.
        let exe = std::env::current_exe().unwrap_or_else(|_| "wsm".into());
        let mut cmd = std::process::Command::new(exe);
        cmd.args(["view", "--desktop"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Some(path) = crate::CONFIG_PATH.get() {
            cmd.arg("--config").arg(path);
        }
        let _ = cmd.spawn();
        tokio::time::sleep(Duration::from_secs(3)).await;
    }

    // macOS 15 opens the pane without focusing the email field (typing went nowhere): click it.
    let field = email_field(&agent);
    if field.is_none() {
        eprintln!("{}", crate::i18n::translate("warning: could not find the System Settings window; click the email field if the account does not appear"));
    }
    let cfg = config.clone();
    let acct = account.clone();
    let pw = password.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let mut q = connect_qmp(&cfg)?;
        if let Some((fx, fy)) = field {
            q.click(fx, fy)?;
            std::thread::sleep(Duration::from_millis(400));
        }
        let pace = wsm_hypervisor::keys::TypingPace::default().slower(2);
        q.type_text(&acct, pace)?;
        q.key_chord(&["ret"], Duration::from_millis(60))?;
        if let Some(p) = pw {
            std::thread::sleep(Duration::from_secs(5));
            q.type_text(&p, pace)?;
            q.key_chord(&["ret"], Duration::from_millis(60))?;
        }
        Ok(())
    })
    .await??;

    if password.is_some() {
        println!("{}", tr!("Typed {} and the password from WSM_APPLE_ID_PASSWORD.", account));
    } else {
        println!("{}", tr!("Typed {}. Type your Apple Account password in the macOS window.", account));
    }
    println!(
        "{}", crate::i18n::translate("Apple then sends a verification code to your other devices: type it in the macOS window.\n\
         If macOS asks for this Mac's password, it is in runtime/macos-account.json in Orchard's data folder.\n\
         Check the result with `wsm apple-id status`."));
    Ok(())
}

pub(crate) fn connect_qmp(config: &WsmConfig) -> Result<wsm_hypervisor::BlockingQmp> {
    let mut eps = vec![config.daemon.qmp_endpoint(false)];
    if cfg!(windows) && !matches!(eps[0], wsm_core::QmpEndpoint::Tcp(_)) {
        eps.push(config.daemon.qmp_endpoint(true));
    }
    let mut last = String::new();
    for ep in &eps {
        match wsm_hypervisor::BlockingQmp::connect(ep) {
            Ok(c) => return Ok(c),
            Err(e) => last = format!("{ep:?}: {e}"),
        }
    }
    bail!("{}", tr!("could not reach the VM's keyboard (QMP): {}", last))
}

/// Where the email field of the sign-in pane is, as fractions of the screen for a QMP click.
fn email_field(agent: &AgentClient) -> Option<(f64, f64)> {
    let screen = agent
        .exec_shell(
            "/usr/bin/osascript -l JavaScript -e 'ObjC.import(\"AppKit\"); var f=$.NSScreen.mainScreen.frame; f.size.width+\"x\"+f.size.height'",
            Duration::from_secs(20),
        )
        .ok()?;
    let (w, h) = screen.stdout.trim().split_once('x')?;
    let (w, h): (f64, f64) = (w.parse().ok()?, h.parse().ok()?);
    let windows = agent.list_all_windows().ok()?;
    let win = windows
        .iter()
        .filter(|x| x.owner == "System Settings" && x.layer == 0)
        .max_by_key(|x| u64::from(x.w) * u64::from(x.h))?;
    email_field_point(win, w, h)
}

/// The field is centred in the pane right of System Settings' 216-point sidebar, 85 points below
/// the window's middle (measured on macOS 15.8 in a 715x625 window at (282, 64): the field's
/// centre is (747, 461)).
fn email_field_point(win: &GuestWindowInfo, screen_w: f64, screen_h: f64) -> Option<(f64, f64)> {
    if screen_w <= 0.0 || screen_h <= 0.0 || win.w <= 216 {
        return None;
    }
    let x = f64::from(win.x) + (216.0 + f64::from(win.w)) / 2.0;
    let y = f64::from(win.y) + f64::from(win.h) / 2.0 + 85.0;
    Some(((x / screen_w).clamp(0.0, 1.0), (y / screen_h).clamp(0.0, 1.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_field_is_centred_in_the_sign_in_pane() {
        let win = GuestWindowInfo {
            id: 1,
            owner: "System Settings".into(),
            title: "Sign in".into(),
            x: 282,
            y: 64,
            w: 715,
            h: 625,
            layer: 0,
        };
        let (fx, fy) = email_field_point(&win, 1280.0, 800.0).unwrap();
        assert!((fx * 1280.0 - 747.0).abs() < 2.0, "{}", fx * 1280.0);
        assert!((fy * 800.0 - 461.0).abs() < 2.0, "{}", fy * 800.0);
        assert_eq!(email_field_point(&win, 0.0, 800.0), None);
    }

    #[test]
    fn account_comes_from_flag_then_env_then_config() {
        let mut cfg = WsmConfig::default();
        cfg.apple_id.account = Some("toml@example.com".into());
        assert_eq!(
            resolve_account(Some("flag@example.com".into()), Some("env@example.com".into()), &cfg).as_deref(),
            Some("flag@example.com")
        );
        assert_eq!(resolve_account(None, Some(" env@example.com ".into()), &cfg).as_deref(), Some("env@example.com"));
        assert_eq!(resolve_account(None, Some("".into()), &cfg).as_deref(), Some("toml@example.com"));
        cfg.apple_id.account = None;
        assert_eq!(resolve_account(None, None, &cfg), None);
    }
}
