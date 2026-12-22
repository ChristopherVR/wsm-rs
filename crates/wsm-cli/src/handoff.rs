//! Follow a user-initiated switch to another macOS app, such as a browser,
//! a setup helper or System Settings. Observe the existing geometry poll.

use std::collections::HashMap;
use std::process::Child;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use crate::agent_client::{AgentClient, GuestWindowInfo as Window, GuestWindowStack};

/// The UI thread can cancel an outstanding click even while the tracker is
/// waiting for window geometry from macOS.
#[derive(Default)]
pub struct Activation(AtomicU8);

impl Activation {
    pub fn record(&self) {
        self.0.store(1, Ordering::Release);
    }

    pub fn cancel(&self) {
        self.0.store(2, Ordering::Release);
    }

    fn consume(&self, state: &mut Transition) -> bool {
        match self.0.swap(0, Ordering::AcqRel) {
            1 => true,
            2 => {
                state.armed = None;
                state.pending = None;
                false
            }
            _ => false,
        }
    }
}

/// A utility can replace its onboarding window with a floating NSPanel.
/// Exclude menus, badges and the attached panels of regular app windows.
pub fn floating_panel(w: &Window) -> bool {
    w.layer == 3 && w.w >= 220 && w.h >= 60
}

/// Older agents limit get_window_by_id to normal windows.
pub fn attached_window(agent: &AgentClient, id: u32) -> anyhow::Result<Option<Window>> {
    if let Some(w) = agent.get_window_by_id(id)? {
        return Ok(Some(w));
    }
    Ok(agent.window_stack()?.windows.into_iter().find(|w| w.id == id && floating_panel(w)))
}

pub fn track_window(w: &Window, bound_id: Option<u32>) -> bool {
    w.layer == 0 || (Some(w.id) == bound_id && floating_panel(w))
}

/// Never click through a dismissed helper into the app that replaced it.
/// A floating panel has no standard close control at the traffic light position.
pub fn close_point(agent: &AgentClient, id: u32) -> Option<(u16, u16)> {
    verified_close_point(&agent.window_stack().ok()?, id)
}

fn verified_close_point(stack: &GuestWindowStack, id: u32) -> Option<(u16, u16)> {
    let w = stack.windows.iter().find(|w| w.layer == 0)?;
    if w.id != id || !stack.owns_menu(w) {
        return None;
    }
    let x = w.x.checked_add(14)?;
    let y = w.y.checked_add(14)?;
    for above in stack.windows.iter().take_while(|a| a.id != id) {
        if (0..i64::from(above.w)).contains(&(i64::from(x) - i64::from(above.x)))
            && (0..i64::from(above.h)).contains(&(i64::from(y) - i64::from(above.y)))
        {
            return None;
        }
    }
    Some((x.try_into().ok()?, y.try_into().ok()?))
}

fn safe_owner(owner: &str) -> bool {
    let name = owner.trim();
    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
        && !matches!(
            name,
            "loginwindow" | "Window Server" | "Dock" | "SystemUIServer" | "Notification Center"
                // The host desktop itself (`wsm host-desktop`).
                | "Screen Sharing"
        )
        && ![".dmg", ".app", ".pkg"].iter().any(|ext| name.to_ascii_lowercase().ends_with(ext))
}

#[derive(Default)]
struct Transition {
    /// Background helper of the source app (`[interop] share_desktop_with`).
    helper: Option<String>,
    last_front: Option<u32>,
    visible: Vec<u32>,
    armed: Option<Instant>,
    pending: Option<u32>,
}

impl Transition {
    /// Require two consecutive observations after a click or keyboard activation.
    /// Some helpers appear in front without taking over the global menu bar.
    fn observe<'a>(
        &mut self,
        stack: &'a GuestWindowStack,
        source: u32,
        owner: &str,
        input: bool,
        now: Instant,
    ) -> Option<&'a Window> {
        if input {
            self.armed = Some(now);
        }
        let wins = &stack.windows;
        let eligible = |w: &Window| w.layer == 0 && w.w >= 100 && w.h >= 60;
        let front = wins.iter().find(|w| eligible(w) || (w.id == source && floating_panel(w)));
        let previous = self.last_front;
        self.last_front = front.map(|w| w.id);
        let pending = self.pending.take();
        let armed = self.armed.is_some_and(|at| now.saturating_duration_since(at) <= Duration::from_secs(12));

        let target = armed
            .then(|| {
                let external = |w: &&Window| !w.owner.eq_ignore_ascii_case(owner);
                let appeared = |w: &&Window| pending == Some(w.id) || !self.visible.contains(&w.id);
                // Apps using a floating NSPanel do not always acquire the menu.
                // Do not detach a badge or panel belonging to an existing window.
                let panel = || {
                    wins.iter().take_while(|w| w.id != source).filter(external).filter(appeared).find(|w| {
                        floating_panel(w) && !wins.iter().any(|main| main.layer == 0 && main.owner == w.owner)
                    })
                };
                // Accessory apps can launch underneath the window that opened them.
                // Only follow a newly visible helper or the app that took the menu.
                let behind = || {
                    wins.iter().filter(external).filter(appeared).find(|w| {
                        eligible(w)
                            && (stack.owns_menu(w)
                                || self.helper.as_ref().is_some_and(|h| w.owner.eq_ignore_ascii_case(h)))
                    })
                };
                front.filter(external).or_else(panel).or_else(behind)
            })
            .flatten();

        let source_present = wins.iter().any(|w| w.id == source);
        let uncovered = target.is_some_and(|w| !source_present && self.visible.contains(&w.id));
        self.visible.clear();
        self.visible.extend(wins.iter().filter(|w| eligible(w) || floating_panel(w)).map(|w| w.id));
        if !armed {
            self.armed = None;
            return None;
        }
        let target = target?;
        // Closing the source can expose an unrelated window that was already open.
        if target.id == 0 || !safe_owner(&target.owner) || (uncovered && pending != Some(target.id)) {
            return None;
        }
        if pending != Some(target.id) {
            if previous == Some(source) || (input && previous != Some(target.id) && stack.owns_menu(target)) {
                self.pending = Some(target.id);
            }
            return None;
        }
        self.armed = None;
        Some(target)
    }
}

pub struct Handoffs {
    interop: wsm_core::config::InteropConfig,
    transition: Transition,
    viewers: HashMap<u32, Child>,
}

impl Handoffs {
    pub fn new(interop: wsm_core::config::InteropConfig) -> Self {
        Self { interop, transition: Transition::default(), viewers: HashMap::new() }
    }

    pub fn poll(
        &mut self,
        stack: &GuestWindowStack,
        source: u32,
        owner: &str,
        activation: &Activation,
        windows_frame: bool,
        vnc_addr: &str,
    ) {
        self.transition.helper = self.interop.screen_helper(owner).map(String::from);
        self.viewers.retain(|_, child| matches!(child.try_wait(), Ok(None)));
        let input = activation.consume(&mut self.transition);
        let Some(target) = self.transition.observe(stack, source, owner, input, Instant::now()) else {
            return;
        };
        if raise_existing(vnc_addr, target.id) || self.viewers.contains_key(&target.id) {
            return;
        }
        let Ok(exe) = std::env::current_exe() else { return };
        let mut cmd = crate::viewer::detached_command(
            &exe,
            crate::CONFIG_PATH.get().map(|p| p.as_path()),
            &target.owner,
            crate::viewer::BoundWindow { id: target.id, handoff: true },
            windows_frame,
        );
        // A browser or System Settings can outlive the app that opened it.
        if let Ok(child) = cmd.spawn() {
            #[cfg(windows)]
            unsafe {
                // Pass our foreground permission to this viewer only. Windows
                // revokes it automatically on the next unrelated user input.
                let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(child.id());
            }
            self.viewers.insert(target.id, child);
        }
    }
}

#[cfg(windows)]
fn raise_existing(vnc_addr: &str, id: u32) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GW_HWNDNEXT, GetPropW, GetTopWindow, GetWindow, IsIconic, SW_RESTORE, SetForegroundWindow,
        ShowWindowAsync,
    };
    use windows::core::HSTRING;
    let property = HSTRING::from(format!("Orchard.GuestWindow.{vnc_addr}"));
    // The viewer publishes the guest ID under an instance-specific property.
    unsafe {
        let Ok(mut hwnd) = GetTopWindow(None) else { return false };
        for _ in 0..1024 {
            if GetPropW(hwnd, &property).0 as usize == id as usize {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindowAsync(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
                return true;
            }
            let Ok(next) = GetWindow(hwnd, GW_HWNDNEXT) else { break };
            hwnd = next;
        }
    }
    false
}

#[cfg(not(windows))]
fn raise_existing(_: &str, _: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn window(id: u32, name: &str, layer: i32) -> Value {
        json!({"id":id, "owner":name, "title":"", "x":22, "y":35, "w":500, "h":110, "layer":layer})
    }

    fn stack(above: Vec<Value>) -> GuestWindowStack {
        let mut windows = above;
        windows.push(window(1, "ChatGPT", 0));
        serde_json::from_value(json!({"windows": windows})).unwrap()
    }

    #[test]
    fn a_click_shows_one_browser_or_helper_even_without_menu_ownership() {
        for name in ["Safari", "Skydive", "System Settings"] {
            let mut tracker = Transition { helper: Some("Skydive".into()), ..Default::default() };
            let now = Instant::now();
            let mut other = stack(vec![window(2, name, 0)]);
            if name == "Skydive" {
                other = serde_json::from_value(json!({
                    "windows":other.windows, "frontmost_windows":[1]
                }))
                .unwrap();
            }
            let parent = stack(vec![]);
            assert!(tracker.observe(&parent, 1, "chatgpt", false, now).is_none());
            assert!(tracker.observe(&other, 1, "chatgpt", true, now).is_none());
            assert_eq!(tracker.observe(&other, 1, "chatgpt", false, now).unwrap().id, 2);
            assert!(tracker.observe(&other, 1, "chatgpt", false, now).is_none());
            // Identical Safari window ID, newly raised by a different click.
            assert!(tracker.observe(&parent, 1, "ChatGPT", true, now).is_none());
            assert!(tracker.observe(&other, 1, "ChatGPT", false, now).is_none());
            assert_eq!(tracker.observe(&other, 1, "ChatGPT", false, now).unwrap().id, 2);
        }
    }

    #[test]
    fn losing_host_focus_cancels_a_delayed_window() {
        let activation = Activation::default();
        let now = Instant::now();
        let mut tracker = Transition::default();
        let browser = stack(vec![window(2, "Safari", 0)]);
        activation.record();
        let input = activation.consume(&mut tracker);
        tracker.observe(&stack(vec![]), 1, "ChatGPT", input, now);
        tracker.observe(&browser, 1, "ChatGPT", false, now);
        activation.cancel();
        let input = activation.consume(&mut tracker);
        assert!(tracker.observe(&browser, 1, "ChatGPT", input, now).is_none());
        assert!(tracker.armed.is_none() && tracker.pending.is_none());
    }

    #[test]
    fn a_new_accessory_can_appear_behind_its_caller() {
        let now = Instant::now();
        for name in ["Skydive", "Unrelated"] {
            let mut t = Transition { helper: Some("Skydive".into()), ..Default::default() };
            let mut behind = stack(vec![]);
            behind.windows.push(serde_json::from_value(window(2, name, 0)).unwrap());
            t.observe(&stack(vec![]), 1, "ChatGPT", false, now);
            assert!(t.observe(&behind, 1, "ChatGPT", true, now).is_none());
            assert_eq!(t.observe(&behind, 1, "ChatGPT", false, now).is_some(), name == "Skydive");
            for _ in 0..3 {
                assert!(t.observe(&behind, 1, "ChatGPT", true, now).is_none());
            }
            // Closing the parent exposes a pre-existing window. It must not pop out.
            behind.windows.remove(0);
            for _ in 0..3 {
                assert!(t.observe(&behind, 1, "ChatGPT", false, now).is_none());
            }
        }
    }

    #[test]
    fn no_reaction_to_unrelated_or_stale_windows() {
        let now = Instant::now();
        let parent = stack(vec![]);
        let browser = stack(vec![window(2, "Safari", 0)]);
        for (owner, layer) in [
            ("ChatGPT", 0),
            ("Dock", 0),
            ("--help", 0),
            ("other.pkg", 0),
            ("loginwindow", 0),
            ("Safari", 101),
            ("a/b", 0),
        ] {
            let mut t = Transition::default();
            let other = stack(vec![window(2, owner, layer)]);
            t.observe(&parent, 1, "ChatGPT", true, now);
            for _ in 0..3 {
                assert!(t.observe(&other, 1, "ChatGPT", false, now).is_none());
            }
        }
        for input in [true, false] {
            let mut t = Transition::default();
            t.observe(&parent, 1, "ChatGPT", input, now);
            for _ in 0..3 {
                let at = if input { now + Duration::from_secs(15) } else { now };
                assert!(t.observe(&browser, 1, "ChatGPT", false, at).is_none());
            }
        }
    }

    #[test]
    fn standalone_panels_are_attachable_but_never_clicked_on_close() {
        let mut t = Transition::default();
        let now = Instant::now();
        let app = stack(vec![]);
        let panel = stack(vec![window(3, "Skydive", 3)]);
        t.observe(&app, 1, "ChatGPT", true, now);
        assert!(t.observe(&panel, 1, "ChatGPT", false, now).is_none());
        let shown = t.observe(&panel, 1, "ChatGPT", false, now).unwrap();
        assert!(track_window(shown, Some(3)));
        assert!(!track_window(shown, Some(1)));
        assert_eq!(verified_close_point(&panel, 3), None);
        assert_eq!(verified_close_point(&panel, 1), None);
        assert_eq!(verified_close_point(&app, 3), None);
        assert_eq!(verified_close_point(&app, 1), Some((36, 49)));
        t.observe(&panel, 1, "ChatGPT", true, now);
        assert!(t.observe(&panel, 1, "ChatGPT", false, now).is_none());
    }
}
