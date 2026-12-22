//! `wsm host-desktop`: show the host desktop in macOS Screen Sharing, so Mac apps that
//! operate the screen (Shortcuts, automation tools) can operate host windows.

use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use wsm_core::config::WsmConfig;
use wsm_daemon::{DaemonRequest, DaemonResponse};

use crate::agent_client::{AgentClient, GuestWindowInfo};

const SCREEN_SHARING: &str = "com.apple.ScreenSharing";

pub async fn run(config: &WsmConfig, stop: bool, all_displays: bool) -> Result<()> {
    if stop {
        let _ = AgentClient::new(&config.daemon.guest_agent_addr)
            .exec_shell("osascript -e 'tell application \"Screen Sharing\" to quit' >/dev/null 2>&1; true", Duration::from_secs(15));
        match crate::send_or_autostart(config, &DaemonRequest::HostDesktop { enable: false, all_displays: false }).await? {
            DaemonResponse::Error { message } => bail!("{message}"),
            _ => println!("{}", tr!("The host desktop is no longer shared with macOS.")),
        }
        return Ok(());
    }
    if share(config, all_displays, || true).await? {
        println!("{}", tr!("The host desktop fills the hidden macOS screen. Mac apps that operate the screen can now see and use your host windows, and Orchard's own windows are left out of the picture.\nStop sharing with `wsm host-desktop --stop`."));
    } else {
        println!("{}", tr!("The host desktop is shared, but macOS Screen Sharing did not go full screen. Open `wsm view` and choose View > Enter Full Screen."));
    }
    Ok(())
}

/// Share the host desktop and show it full screen in macOS, unless `wanted` says no by then.
/// Returns whether it went full screen.
async fn share(config: &WsmConfig, all_displays: bool, wanted: impl Fn() -> bool) -> Result<bool> {
    if !config.interop.enabled {
        bail!("{}", tr!("Interop is off (`[interop] enabled = false`), so macOS may not control the host desktop."));
    }
    let (port, password) = match crate::send_or_autostart(config, &DaemonRequest::HostDesktop { enable: true, all_displays }).await? {
        DaemonResponse::HostDesktop { port, password } => (port, password),
        DaemonResponse::Error { message } => bail!("{message}"),
        other => bail!("{}", tr!("unexpected answer from wsmd: {}", format_args!("{:?}", other))),
    };
    if !wanted() {
        return Ok(false);
    }
    let agent = AgentClient::new(&config.daemon.guest_agent_addr);
    keep_visible(&agent, "Screen Sharing");
    let url = format!("vnc://:{password}@10.0.2.2:{port}");
    let r = agent.exec_shell(&format!("open {}", crate::mcp::sh_quote(&url)), Duration::from_secs(30))?;
    if r.exit_code != 0 {
        bail!("{}", tr!("macOS could not open Screen Sharing: {}", r.stderr.trim()));
    }
    let (addr, vnc) = (config.daemon.guest_agent_addr.clone(), config.daemon.vnc_addr.clone());
    Ok(tokio::task::spawn_blocking(move || fill_guest_screen(&agent, &addr, &vnc)).await?.unwrap_or(false))
}

/// Focusing an app makes the agent hide the other Mac apps, except those the host named before.
/// Name `app` while it is not running: that only registers it. Hiding a helper while it starts
/// makes its first session time out.
fn keep_visible(agent: &AgentClient, app: &str) {
    if is_running(agent, app) == Some(false) {
        let _ = agent.focus_app(app);
    }
}

/// None when macOS did not answer.
fn is_running(agent: &AgentClient, app: &str) -> Option<bool> {
    let r = agent.exec_argv("/usr/bin/pgrep", &["-x".into(), literal_pattern(app)], Duration::from_secs(5)).ok()?;
    match r.exit_code {
        0 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

/// `pgrep` takes a pattern: match this name only.
fn literal_pattern(name: &str) -> String {
    name.chars()
        .flat_map(|c| [(!c.is_alphanumeric() && c != ' ').then_some('\\'), Some(c)])
        .flatten()
        .collect()
}

/// The helper that may use this PC while this viewer's app is open.
#[cfg(any(windows, test))]
static HELPER: std::sync::OnceLock<String> = std::sync::OnceLock::new();

#[cfg(any(windows, test))]
pub(crate) fn helper() -> Option<&'static str> {
    HELPER.get().map(String::as_str)
}

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Nothing,
    Share,
    Stop,
}

/// Decides when the runs of an app's helper start and end sharing.
#[cfg(any(windows, test))]
#[derive(Default)]
struct Follow {
    running: bool,
    gone: u32,
    /// This viewer started the sharing, so it also ends it.
    ours: bool,
}

#[cfg(any(windows, test))]
impl Follow {
    /// `helper` is None when macOS did not answer. One start shares once: after a
    /// `wsm host-desktop --stop` the desktop stays private until the helper starts again.
    fn observe(&mut self, helper: Option<bool>, shared: bool) -> Step {
        self.ours &= shared;
        match helper {
            Some(true) => {
                self.gone = 0;
                if !std::mem::replace(&mut self.running, true) && !shared {
                    self.ours = true;
                    return Step::Share;
                }
            }
            Some(false) if self.running => {
                // It is briefly gone while it updates or restarts itself.
                self.gone += 1;
                if self.gone >= 3 {
                    self.running = false;
                    self.gone = 0;
                    if std::mem::take(&mut self.ours) {
                        return Step::Stop;
                    }
                }
            }
            _ => {}
        }
        Step::Nothing
    }
}

/// Shares the desktop while an app's helper runs (`[interop] share_desktop_with`). `finish`
/// before the viewer exits.
#[cfg(windows)]
pub(crate) struct HelperSharing {
    config: WsmConfig,
    helper: String,
    /// Held while sharing is switched, so `finish` cannot be overtaken by a late start.
    state: std::sync::Mutex<SharingState>,
}

#[cfg(windows)]
#[derive(Default)]
struct SharingState {
    finished: bool,
    ours: bool,
}

#[cfg(windows)]
impl HelperSharing {
    /// None unless the settings name a helper for `app`. `notify` tells the user that sharing
    /// with this helper began, or that it ended (None).
    pub(crate) fn start(
        app: &str,
        config: WsmConfig,
        notify: impl Fn(Option<&str>) + Send + 'static,
    ) -> Option<std::sync::Arc<Self>> {
        let helper = config.interop.screen_helper(app).filter(|_| config.interop.enabled)?.to_string();
        let _ = HELPER.set(helper.clone());
        let this = std::sync::Arc::new(Self { config, helper, state: Default::default() });
        let watch = std::sync::Arc::clone(&this);
        std::thread::spawn(move || watch.run(notify));
        Some(this)
    }

    fn state(&self) -> std::sync::MutexGuard<'_, SharingState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn run(&self, notify: impl Fn(Option<&str>)) {
        let agent = AgentClient::new(&self.config.daemon.guest_agent_addr);
        let port = self.config.daemon.host_desktop_port();
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        let mut follow = Follow::default();
        let mut failures = 0;
        // Before the helper first starts.
        keep_visible(&agent, &self.helper);
        while !self.state().finished {
            let helper = is_running(&agent, &self.helper);
            match follow.observe(helper, wsm_daemon::host_desktop::is_shared(port)) {
                Step::Share => {
                    let wanted = || {
                        let mut state = self.state();
                        state.ours = true;
                        if state.finished {
                            self.stop_server();
                        }
                        !state.finished
                    };
                    match rt.block_on(share(&self.config, false, wanted)) {
                        Ok(true) => {
                            failures = 0;
                            notify(Some(&self.helper));
                        }
                        // The helper would only see part of the desktop, or nothing: share nothing.
                        _ => {
                            self.stop();
                            failures += 1;
                            // Try again while it runs, but not for ever.
                            follow = Follow { running: failures >= 3, ..Default::default() };
                        }
                    }
                }
                Step::Stop => {
                    self.stop();
                    notify(None);
                }
                Step::Nothing => {}
            }
            std::thread::sleep(Duration::from_millis(1500));
        }
    }

    fn stop_server(&self) {
        let request = DaemonRequest::HostDesktop { enable: false, all_displays: false };
        // Its own thread: the caller may be inside a Tokio runtime.
        let addr = self.config.daemon.control_addr.clone();
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
            let send = async { tokio::time::timeout(Duration::from_secs(5), wsm_daemon::send_daemon_request(&addr, &request)).await };
            rt.block_on(send).ok()
        })
        .join();
    }

    fn stop(&self) {
        let mut state = self.state();
        if std::mem::take(&mut state.ours) {
            self.stop_server();
            let _ = AgentClient::new(&self.config.daemon.guest_agent_addr).exec_argv(
                "/usr/bin/killall",
                &["Screen Sharing".into()],
                Duration::from_secs(5),
            );
        }
    }

    /// The viewer is closing: stop sharing if the helper started it.
    pub(crate) fn finish(&self) {
        self.state().finished = true;
        self.stop();
    }
}

#[cfg(windows)]
/// Show the host desktop's Space in macOS (`app` is None) or the one with `app`'s windows.
/// `open` switches Spaces, but only when it changes the active app, so the result is checked and
/// another app is made active before trying again.
pub(crate) fn switch_space(agent: &AgentClient, app: Option<&str>) -> bool {
    let open = |args: [&str; 2]| {
        let _ = agent.exec_argv("/usr/bin/open", &args.map(String::from), Duration::from_secs(5));
    };
    for _ in 0..3 {
        match app {
            Some(app) => open(["-a", app]),
            None => open(["-b", SCREEN_SHARING]),
        }
        // The slide takes about half a second and lists the windows of both Spaces.
        let mut settled = 0;
        for _ in 0..12 {
            std::thread::sleep(Duration::from_millis(100));
            let there = agent.window_stack().is_ok_and(|s| shows_only(&s.windows, app.is_none()));
            settled = if there { settled + 1 } else { 0 };
            if settled == 2 {
                return true;
            }
        }
        open(["-b", "com.apple.finder"]);
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

#[cfg(any(windows, test))]
/// Only the host desktop's Space (`host`), or only another one, is on screen.
fn shows_only(windows: &[GuestWindowInfo], host: bool) -> bool {
    let mut normal = windows.iter().filter(|w| w.layer == 0).peekable();
    if host {
        crate::viewer::host_desktop_in_front(windows, helper())
    } else {
        normal.peek().is_some() && !normal.any(|w| w.owner == "Screen Sharing")
    }
}

/// Put Screen Sharing in full screen, so the host desktop is all that Mac apps see. The window's
/// green button is clicked on the virtual screen, which needs no macOS permission.
fn fill_guest_screen(agent: &AgentClient, addr: &str, vnc: &str) -> Result<bool> {
    let session = crate::rfb::connect(vnc, &crate::rfb::RfbOptions::loopback())?;
    let screen = {
        let fb = session.fb.lock().unwrap_or_else(|e| e.into_inner());
        (fb.width, fb.height)
    };
    // macOS lists windows in points; the pointer takes pixels.
    let density = crate::agent_client::display_density(Some(addr), screen.0);
    let screen = (screen.0 / density, screen.1 / density);
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut last: Option<GuestWindowInfo> = None;
    let mut clicks = 0;
    let mut raised = Instant::now();
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(500));
        let stack = agent.window_stack()?;
        let Some(at) = stack.windows.iter().position(|w| w.layer == 0 && w.owner == "Screen Sharing") else {
            last = None;
            continue;
        };
        let w = &stack.windows[at];
        if fills(w, screen) {
            return Ok(true);
        }
        // Only click a button in plain sight: the helper may open a window of its own in front.
        if full_screen_button(w, screen).is_some_and(|b| covered(&stack.windows[..at], b)) {
            last = None;
            if raised.elapsed() > Duration::from_secs(3) {
                raised = Instant::now();
                let _ = agent.exec_argv("/usr/bin/open", &["-b".into(), SCREEN_SHARING.into()], Duration::from_secs(5));
            }
            continue;
        }
        let settled = last.as_ref().is_some_and(|l| (l.id, l.x, l.y, l.w, l.h) == (w.id, w.x, w.y, w.w, w.h));
        last = Some(w.clone());
        if settled && clicks < 3 && let Some((x, y)) = full_screen_button(w, screen) {
            clicks += 1;
            last = None;
            for mask in [0, 1, 0] {
                session.writer.pointer_event(mask, x * density as u16, y * density as u16)?;
                std::thread::sleep(Duration::from_millis(80));
            }
            // The animation takes about a second.
            std::thread::sleep(Duration::from_millis(1500));
        }
    }
    Ok(false)
}

/// Whether an ordinary window in `above` lies over the point.
fn covered(above: &[GuestWindowInfo], (x, y): (u16, u16)) -> bool {
    let (x, y) = (i32::from(x), i32::from(y));
    above.iter().any(|w| {
        w.layer == 0 && (w.x..w.x + w.w as i32).contains(&x) && (w.y..w.y + w.h as i32).contains(&y)
    })
}

fn fills(w: &GuestWindowInfo, screen: (u32, u32)) -> bool {
    w.x == 0 && w.y == 0 && (w.w, w.h) == screen
}

/// Centre of the green button in a macOS 26 toolbar window. The connection window, not a small
/// password or error dialog.
fn full_screen_button(w: &GuestWindowInfo, screen: (u32, u32)) -> Option<(u16, u16)> {
    let (x, y) = (u32::try_from(w.x + 72).ok()?, u32::try_from(w.y + 26).ok()?);
    (w.w >= 480 && w.h >= 270 && x < screen.0 && y < screen.1).then_some((x as u16, y as u16))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(x: i32, y: i32, w: u32, h: u32) -> GuestWindowInfo {
        GuestWindowInfo { id: 1, owner: "Screen Sharing".into(), title: String::new(), x, y, w, h, layer: 0 }
    }

    #[test]
    fn clicks_only_the_connection_window() {
        let screen = (1920, 1080);
        // Measured on macOS 26.7.5.
        assert_eq!(full_screen_button(&window(153, 30, 1614, 960), screen), Some((225, 56)));
        assert_eq!(full_screen_button(&window(700, 300, 420, 180), screen), None);
        assert_eq!(full_screen_button(&window(-200, 30, 1614, 960), screen), None);
        assert!(fills(&window(0, 0, 1920, 1080), screen));
        assert!(!fills(&window(0, 30, 1920, 1050), screen));
        // A helper's welcome window in front leaves the button free; a larger one does not.
        assert!(!covered(&[window(660, 210, 600, 600)], (225, 56)));
        assert!(covered(&[window(100, 30, 600, 600)], (225, 56)));
    }

    #[test]
    fn sharing_follows_the_helper() {
        assert_eq!((literal_pattern("Skydive"), literal_pattern("My App+")), ("Skydive".into(), "My App\\+".into()));

        let mut f = Follow::default();
        assert_eq!(f.observe(Some(false), false), Step::Nothing);
        assert_eq!(f.observe(Some(true), false), Step::Share);
        assert_eq!(f.observe(Some(true), true), Step::Nothing);
        // No answer from macOS, or a short restart, changes nothing.
        for s in [None, Some(false), Some(false), Some(true), Some(false), Some(false)] {
            assert_eq!(f.observe(s, true), Step::Nothing);
        }
        assert_eq!(f.observe(Some(false), true), Step::Stop);
        assert_eq!(f.observe(Some(true), false), Step::Share);
        // Stopped by hand: stays off for this run of the helper.
        for _ in 0..3 {
            assert_eq!(f.observe(Some(true), false), Step::Nothing);
        }
        for _ in 0..4 {
            assert_eq!(f.observe(Some(false), false), Step::Nothing);
        }
        // Shared by hand before the helper started: not ours to end.
        assert_eq!(f.observe(Some(true), true), Step::Nothing);
        for _ in 0..4 {
            assert_eq!(f.observe(Some(false), true), Step::Nothing);
        }
    }

    #[test]
    fn a_slide_between_spaces_is_not_settled() {
        let host = |x| window(x, 0, 1920, 1080);
        let app = |x| GuestWindowInfo { owner: "Calculator".into(), ..window(x, 494, 230, 408) };
        // As listed by macOS 26.7.5.
        for sliding in [vec![app(-119), host(1355)], vec![app(510), host(1984)], vec![]] {
            assert!(!shows_only(&sliding, false) && !shows_only(&sliding, true), "{sliding:?}");
        }
        assert!(shows_only(&[app(510)], false));
        assert!(shows_only(&[host(0)], true));
    }

    /// Needs a signed-in macOS with a Screen Sharing connection open. Set
    /// `ORCHARD_TEST_AGENT` and `ORCHARD_TEST_VNC` to the instance's addresses.
    #[test]
    #[ignore = "needs a running macOS"]
    fn live_screen_sharing_goes_full_screen() {
        let var = |name| std::env::var(name).unwrap();
        let agent = AgentClient::new(var("ORCHARD_TEST_AGENT"));
        assert!(fill_guest_screen(&agent, &var("ORCHARD_TEST_AGENT"), &var("ORCHARD_TEST_VNC")).unwrap());
    }
}
