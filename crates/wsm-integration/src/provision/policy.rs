//! Decisions of the two long waits of the unattended install, as pure state machines fed with
//! observations (time, VM state, disk size, screen facts, agent answers), so every rule can be
//! tested without a VM:
//!
//! - [`InstallWatch`]: from `startosinstall` to macOS waiting at its first-run setup.
//! - [`SignInWatch`]: from the first boot after the offline setup to the desktop with
//!   orchard-agent answering.
//!
//! The signals and bounded recoveries (card geometry with a quiet disk, the dark-screen
//! fallback, restart-a-stopped-VM, one cold restart after 300 s without an answer, one restart
//! for a stuck first-run screen, Setup Assistant re-skips) follow WSM's `provisioner.cpp`, PR
//! #99 and PR #103 (https://github.com/mxhm11cr/WSM, Copyright 2026 mxhm11cr and WSM
//! contributors, Apache-2.0); independent implementation.

use super::screen::{Card, Verdict, card_means_finished, same_card};

const GIB: u64 = 1024 * 1024 * 1024;

/// What one look at the screen found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenFacts {
    pub width: u32,
    pub height: u32,
    pub lit: f64,
    pub verdict: Verdict,
    pub card: Option<Card>,
    pub digest: u32,
    /// Recovery's main window, with no Terminal in front of it.
    pub recovery: bool,
}

impl ScreenFacts {
    pub fn is_dark(&self) -> bool {
        self.lit < 0.05
    }
}

/// Why the wait fails when `startosinstall` painted red. A damaged package is one cause.
pub const INSTALLER_ERROR: &str = "the macOS installer reported an error";

/// Disk growth smaller than this does not count as the installer still writing.
const QUIET_SLACK: u64 = 64 * 1024 * 1024;

/// This much written while the screen is dark means the installer is still working, also when
/// the image file does not grow: with TRIM, new data goes where deleted data was. A finished
/// macOS that only writes its logs stays far below it.
const STILL_WRITING: u64 = 2 * GIB;

/// Recovery's main window this long, with the disk growing less than [`RECOVERY_SLACK`], means that
/// the installation stopped (WSM PR #302: setups sat there for up to 4 hours).
const RECOVERY_SECS: u64 = 120;
const RECOVERY_SLACK: u64 = 100 * 1024 * 1024;

/// Install-wait limits.
#[derive(Debug, Clone, Copy)]
pub struct InstallLimits {
    /// Give up after this long.
    pub budget_secs: u64,
    /// The disk grows about this much from `startosinstall` to the first boot.
    pub expected_growth: u64,
    /// A first-run screen is believed only after the disk grew at least this much.
    pub min_growth: u64,
    /// ... and not before this long.
    pub min_secs: u64,
    /// Restarts of a VM that powered off on its own.
    pub max_vm_starts: u32,
}

impl Default for InstallLimits {
    fn default() -> Self {
        Self {
            budget_secs: 4 * 3600,
            expected_growth: 36 * GIB,
            min_growth: 8 * GIB,
            min_secs: 8 * 60,
            max_vm_starts: 6,
        }
    }
}

/// Next step of the install wait.
#[derive(Debug, Clone, PartialEq)]
pub enum InstallAction {
    /// Keep waiting; `fraction` is the progress through the install stage.
    Wait {
        fraction: f32,
        detail: String,
    },
    /// The VM powered off: start it again.
    StartVm,
    /// macOS restarted into Recovery, where nothing installs any more: start over.
    BackInRecovery,
    /// macOS finished installing (the reason is logged).
    Finished(String),
    Failed(String),
}

/// From `startosinstall` to the first-run setup.
#[derive(Debug, Clone)]
pub struct InstallWatch {
    limits: InstallLimits,
    baseline: Option<u64>,
    last_disk: u64,
    last_growth_at: u64,
    saw_dark: bool,
    card: Option<Card>,
    card_since: Option<u64>,
    dark_since: Option<(u64, u64)>,
    /// Bytes the VM has written to its disk, now and when `dark_since` was set.
    written: u64,
    dark_written: u64,
    dark_limit: u64,
    vm_starts: u32,
    last_wake: Option<u64>,
    resumed: bool,
    /// When Recovery's window came up, and the disk's size then.
    recovery_since: Option<(u64, u64)>,
}

impl InstallWatch {
    /// A watch for an install a previous run already started: when the disk already holds
    /// an installed system (20 GiB or more), the restart that ends the install counts as seen,
    /// so a first-run screen that is already up is believed.
    pub fn resumed(limits: InstallLimits) -> Self {
        Self {
            resumed: true,
            ..Self::new(limits)
        }
    }

    pub fn new(limits: InstallLimits) -> Self {
        Self {
            limits,
            baseline: None,
            last_disk: 0,
            last_growth_at: 0,
            saw_dark: false,
            card: None,
            card_since: None,
            dark_since: None,
            written: 0,
            dark_written: 0,
            dark_limit: 45 * 60,
            vm_starts: 0,
            last_wake: None,
            resumed: false,
            recovery_since: None,
        }
    }

    /// Bytes this QEMU has written to the macOS disk so far (a restarted QEMU counts from 0).
    pub fn wrote(&mut self, total: u64) {
        self.written = total;
        self.dark_written = self.dark_written.min(total);
    }

    /// Whether to wake a sleeping display now (move the pointer, press Shift). At most once a
    /// minute.
    pub fn wake_due(&mut self, t: u64, screen: Option<&ScreenFacts>) -> bool {
        let dark = screen.is_some_and(ScreenFacts::is_dark);
        if dark && self.last_wake.is_none_or(|w| t >= w + 60) {
            self.last_wake = Some(t);
            return true;
        }
        false
    }

    /// Feed one observation taken `t` seconds into the wait.
    pub fn observe(
        &mut self,
        t: u64,
        vm_running: bool,
        disk_bytes: u64,
        screen: Option<&ScreenFacts>,
    ) -> InstallAction {
        let baseline = *self.baseline.get_or_insert_with(|| {
            // A resumed install may already hold most of macOS: anchor progress at most at the
            // size of a copied installer so it does not sit at the end from the start.
            let b = disk_bytes.min(20 * GIB);
            if disk_bytes >= 36 * GIB {
                self.dark_limit = 10 * 60;
            }
            if self.resumed && disk_bytes >= 20 * GIB {
                self.saw_dark = true;
            }
            b
        });
        // A set-up macOS keeps writing logs at Setup Assistant (the qcow2 grew 64 KiB a
        // minute in a live install): only real growth breaks the disk's quiet time.
        if disk_bytes > self.last_disk.saturating_add(QUIET_SLACK) || self.last_disk == 0 {
            self.last_disk = disk_bytes;
            self.last_growth_at = t;
        }
        if t >= self.limits.budget_secs {
            return InstallAction::Failed(format!(
                "macOS did not finish installing within {} hours",
                self.limits.budget_secs / 3600
            ));
        }
        if !vm_running {
            if self.vm_starts >= self.limits.max_vm_starts {
                return InstallAction::Failed("the VM kept powering off during the install".into());
            }
            self.vm_starts += 1;
            return InstallAction::StartVm;
        }
        let grown = disk_bytes.saturating_sub(baseline);
        let quiet = t.saturating_sub(self.last_growth_at);
        let fraction = (grown as f64 / self.limits.expected_growth as f64).min(1.0) as f32;
        let minutes = t / 60;
        let mut detail = format!(
            "{minutes} min, disk {:.1} GiB; macOS downloads, then restarts several times",
            disk_bytes as f64 / GIB as f64
        );
        if let Some(s) = screen {
            // A red verdict while Recovery's Terminal is still up (no restart yet) is the
            // installer failing. After a restart a red picture is not ours.
            if !self.saw_dark && s.verdict == Verdict::Red {
                return InstallAction::Failed(INSTALLER_ERROR.into());
            }
            match self.recovery_since {
                _ if !s.recovery => self.recovery_since = None,
                Some((_, size)) if disk_bytes.saturating_sub(size) >= RECOVERY_SLACK => {
                    self.recovery_since = Some((t, disk_bytes));
                }
                Some((since, _)) if t - since >= RECOVERY_SECS => return InstallAction::BackInRecovery,
                Some(_) => {}
                None => self.recovery_since = Some((t, disk_bytes)),
            }
            if s.is_dark() {
                self.saw_dark = true;
                match self.dark_since {
                    None => {
                        self.dark_since = Some((t, disk_bytes));
                        self.dark_written = self.written;
                    }
                    Some((since, size)) => {
                        // The installer itself can go dark long before its last write.
                        if disk_bytes.saturating_sub(size) >= 100 * 1024 * 1024
                            || self.written - self.dark_written >= STILL_WRITING
                        {
                            self.dark_since = Some((t, disk_bytes));
                            self.dark_written = self.written;
                        } else if t - since >= self.dark_limit
                            && grown >= self.limits.min_growth
                        {
                            return InstallAction::Finished(format!(
                                "screen dark for {} min with macOS written ({:.1} GiB); continuing from Recovery",
                                (t - since) / 60,
                                disk_bytes as f64 / GIB as f64
                            ));
                        }
                    }
                }
            } else {
                self.dark_since = None;
            }
            if s.card.is_some() && same_card(s.card, self.card) {
                self.card_since.get_or_insert(t);
            } else {
                self.card_since = s.card.map(|_| t);
            }
            self.card = s.card;
            let stable = self.card_since.map_or(0, |c| t - c);
            if self.saw_dark
                && t >= self.limits.min_secs
                && grown >= self.limits.min_growth
                && card_means_finished(s.card, s.width, s.height, stable, quiet)
            {
                return InstallAction::Finished(format!(
                    "first-run setup screen steady for {stable} s, disk quiet for {quiet} s"
                ));
            }
            if s.card.is_some() && self.saw_dark {
                detail = format!("{minutes} min; macOS is finishing its first start");
            }
        }
        InstallAction::Wait { fraction, detail }
    }
}

/// What orchard-agent said about the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentObservation {
    NotAnswering,
    Answering {
        console_user: Option<String>,
        finder: bool,
        setup_assistant: bool,
    },
}

/// Sign-in limits.
#[derive(Debug, Clone, Copy)]
pub struct SignInLimits {
    pub budget_secs: u64,
    /// No answer for this long: one cold restart (PR #103: a wedged first boot sat on the
    /// Apple logo; one restart brought it up in 37 s).
    pub cold_restart_after: u64,
    /// The same first-run screen this long without an answer: one restart.
    pub stuck_screen_after: u64,
    pub max_reskips: u32,
    pub max_vm_starts: u32,
    /// Without an agent: how long the desktop must stay unchanged to count as up.
    pub settle_secs: u64,
}

impl Default for SignInLimits {
    fn default() -> Self {
        Self {
            budget_secs: 25 * 60,
            cold_restart_after: 300,
            stuck_screen_after: 6 * 60,
            max_reskips: 3,
            max_vm_starts: 6,
            settle_secs: 90,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SignInAction {
    Wait(String),
    StartVm,
    /// Stop the VM (QEMU `quit` after pausing it: Setup Assistant ignores ACPI) and start it.
    ColdRestart(String),
    /// Ask macOS to restart (ACPI power button, then start).
    GracefulRestart(String),
    /// Write the Setup Assistant skip keys again through the agent and restart loginwindow.
    Reskip,
    Ready,
    /// No agent to ask: macOS booted to a steady desktop, sign-in not verified.
    ReadyUnverified,
    Failed(String),
}

/// From the first boot after the offline setup to a signed-in desktop.
#[derive(Debug, Clone)]
pub struct SignInWatch {
    limits: SignInLimits,
    user: String,
    expect_agent: bool,
    cold_done: bool,
    stuck_done: bool,
    reskips: u32,
    vm_starts: u32,
    last_answer: u64,
    last_reskip: Option<u64>,
    card: Option<Card>,
    card_since: Option<u64>,
    digest: Option<u32>,
    digest_since: u64,
}

impl SignInWatch {
    /// `cold_done` / `stuck_done` / `reskips` carry the bounded recoveries over from an earlier
    /// run (persisted in the setup state).
    pub fn new(
        limits: SignInLimits,
        user: &str,
        expect_agent: bool,
        cold_done: bool,
        stuck_done: bool,
        reskips: u32,
    ) -> Self {
        Self {
            limits,
            user: user.to_string(),
            expect_agent,
            cold_done,
            stuck_done,
            reskips,
            vm_starts: 0,
            last_answer: 0,
            last_reskip: None,
            card: None,
            card_since: None,
            digest: None,
            digest_since: 0,
        }
    }

    pub fn cold_done(&self) -> bool {
        self.cold_done
    }
    pub fn stuck_done(&self) -> bool {
        self.stuck_done
    }
    pub fn reskips(&self) -> u32 {
        self.reskips
    }

    /// The watch restarted the VM: time without an answer counts from now.
    fn restarted(&mut self, t: u64) {
        self.last_answer = t;
        self.card = None;
        self.card_since = None;
        self.digest = None;
        self.digest_since = t;
    }

    pub fn observe(
        &mut self,
        t: u64,
        vm_running: bool,
        agent: &AgentObservation,
        screen: Option<&ScreenFacts>,
    ) -> SignInAction {
        if !vm_running {
            if self.vm_starts >= self.limits.max_vm_starts {
                return SignInAction::Failed(
                    "the VM kept powering off during its first start".into(),
                );
            }
            self.vm_starts += 1;
            self.restarted(t);
            return SignInAction::StartVm;
        }
        if let Some(s) = screen {
            if s.card.is_some() && same_card(s.card, self.card) {
                self.card_since.get_or_insert(t);
            } else {
                self.card_since = s.card.map(|_| t);
            }
            self.card = s.card;
            if self.digest != Some(s.digest) {
                self.digest = Some(s.digest);
                self.digest_since = t;
            }
        }
        match agent {
            AgentObservation::Answering {
                console_user,
                finder,
                setup_assistant,
            } => {
                self.last_answer = t;
                let ours = console_user.as_deref() == Some(self.user.as_str());
                if ours && *finder && !*setup_assistant {
                    return SignInAction::Ready;
                }
                if *setup_assistant
                    && self.reskips < self.limits.max_reskips
                    && self.last_reskip.is_none_or(|r| t >= r + 60)
                {
                    self.reskips += 1;
                    self.last_reskip = Some(t);
                    return SignInAction::Reskip;
                }
                if t >= self.limits.budget_secs {
                    return SignInAction::Failed(format!(
                        "macOS answered but the desktop of '{}' did not come up (console user: {})",
                        self.user,
                        console_user.as_deref().unwrap_or("none")
                    ));
                }
                SignInAction::Wait("signing in".into())
            }
            AgentObservation::NotAnswering => {
                if t >= self.limits.budget_secs {
                    return SignInAction::Failed(if self.expect_agent {
                        "macOS started, but orchard-agent never answered".into()
                    } else {
                        "macOS did not reach a steady desktop".into()
                    });
                }
                if !self.expect_agent {
                    let steady = t.saturating_sub(self.digest_since);
                    let lit = screen.is_some_and(|s| !s.is_dark());
                    if lit && self.card.is_none() && steady >= self.limits.settle_secs {
                        return SignInAction::ReadyUnverified;
                    }
                }
                let silent = t.saturating_sub(self.last_answer);
                if self.expect_agent && !self.cold_done && silent >= self.limits.cold_restart_after
                {
                    self.cold_done = true;
                    self.restarted(t);
                    return SignInAction::ColdRestart(format!(
                        "macOS has not answered for {silent} s; restarting it once"
                    ));
                }
                let stuck = self.card_since.map_or(0, |c| t - c);
                if !self.stuck_done && stuck >= self.limits.stuck_screen_after {
                    self.stuck_done = true;
                    self.restarted(t);
                    return SignInAction::GracefulRestart(format!(
                        "the same first-run screen has been up for {} min; restarting macOS once",
                        stuck / 60
                    ));
                }
                SignInAction::Wait(format!("waiting for the macOS desktop ({} min)", t / 60))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(lit: f64, card: Option<Card>, verdict: Verdict, digest: u32) -> ScreenFacts {
        ScreenFacts {
            width: 1280,
            height: 800,
            lit,
            verdict,
            card,
            digest,
            recovery: false,
        }
    }

    #[test]
    fn install_that_lands_back_in_recovery_starts_over() {
        let recovery = ScreenFacts { recovery: true, ..screen(0.5, None, Verdict::None, 1) };
        let terminal = screen(0.5, None, Verdict::None, 2);
        let wait = |a| matches!(a, InstallAction::Wait { .. });
        let mut w = InstallWatch::new(InstallLimits::default());
        assert!(wait(w.observe(0, true, 11 * GIB, Some(&terminal))));
        assert!(wait(w.observe(1000, true, 11 * GIB, Some(&recovery))));
        assert!(wait(w.observe(1110, true, 11 * GIB, Some(&recovery))));
        // It went away in between: count again.
        assert!(wait(w.observe(1115, true, 11 * GIB, Some(&terminal))));
        assert!(wait(w.observe(1120, true, 11 * GIB, Some(&recovery))));
        // The disk still grows, so something still installs.
        assert!(wait(w.observe(1240, true, 12 * GIB, Some(&recovery))));
        assert!(wait(w.observe(1350, true, 12 * GIB, Some(&recovery))));
        assert_eq!(w.observe(1360, true, 12 * GIB, Some(&recovery)), InstallAction::BackInRecovery);
    }
    const CARD: Card = Card {
        x: 320,
        y: 160,
        width: 640,
        height: 480,
    };

    #[test]
    fn install_finishes_on_a_steady_card_after_a_restart_and_growth() {
        let mut w = InstallWatch::new(InstallLimits::default());
        let mut disk = GIB;
        // Downloading/installing: Terminal visible, disk growing.
        for t in (0..1800).step_by(30) {
            disk += GIB / 2;
            let a = w.observe(t, true, disk, Some(&screen(0.6, None, Verdict::None, 1)));
            assert!(matches!(a, InstallAction::Wait { .. }), "{t}: {a:?}");
        }
        // Restart: dark.
        assert!(matches!(
            w.observe(1800, true, disk, Some(&screen(0.0, None, Verdict::None, 2))),
            InstallAction::Wait { .. }
        ));
        // A red-looking first-run screen after the restart is not a failure.
        assert!(matches!(
            w.observe(1830, true, disk, Some(&screen(0.8, None, Verdict::Red, 3))),
            InstallAction::Wait { .. }
        ));
        // Card shows up; disk stops growing at 1830.
        let mut done = None;
        for t in (1860..3000).step_by(30) {
            if let InstallAction::Finished(r) = w.observe(
                t,
                true,
                disk,
                Some(&screen(0.8, Some(CARD), Verdict::None, 4)),
            ) {
                done = Some((t, r));
                break;
            }
        }
        let (t, reason) = done.expect("finished");
        // Disk quiet since 1800 (last growth observed at t=1770): >= 300 s after that.
        assert!(t >= 1770 + 300, "{t}");
        assert!(reason.contains("steady"));
    }

    #[test]
    fn install_ignores_a_card_without_restart_or_growth() {
        // The guided installer window (light, centered) before anything was installed.
        let mut w = InstallWatch::new(InstallLimits::default());
        for t in (0..3600).step_by(30) {
            let a = w.observe(
                t,
                true,
                GIB,
                Some(&screen(0.8, Some(CARD), Verdict::None, 1)),
            );
            assert!(matches!(a, InstallAction::Wait { .. }));
        }
        // Even after the display slept once, no growth means no finish.
        w.observe(3630, true, GIB, Some(&screen(0.0, None, Verdict::None, 1)));
        for t in (3660..7200).step_by(30) {
            let a = w.observe(
                t,
                true,
                GIB,
                Some(&screen(0.8, Some(CARD), Verdict::None, 1)),
            );
            assert!(matches!(a, InstallAction::Wait { .. }), "{t}");
        }
    }

    #[test]
    fn resumed_install_believes_a_card_already_on_screen() {
        let mut fresh = InstallWatch::new(InstallLimits::default());
        let mut resumed = InstallWatch::resumed(InstallLimits::default());
        let card = screen(0.8, Some(CARD), Verdict::None, 1);
        let mut finished = None;
        for t in (0..1200).step_by(30) {
            assert!(matches!(
                fresh.observe(t, true, 30 * GIB, Some(&card)),
                InstallAction::Wait { .. }
            ));
            if finished.is_none()
                && let InstallAction::Finished(_) = resumed.observe(t, true, 30 * GIB, Some(&card))
            {
                finished = Some(t);
            }
        }
        assert_eq!(
            finished,
            Some(480),
            "after min_secs, card steady and disk quiet"
        );
        // A small disk on resume is not an installed system.
        let mut small = InstallWatch::resumed(InstallLimits::default());
        for t in (0..1200).step_by(30) {
            assert!(matches!(
                small.observe(t, true, 5 * GIB, Some(&card)),
                InstallAction::Wait { .. }
            ));
        }
    }

    /// Live macOS 15.4.1: Setup Assistant's logs grew the qcow2 by 64 KiB about once a
    /// minute, which kept the disk from ever counting as quiet.
    #[test]
    fn log_writes_at_setup_assistant_do_not_hold_the_finish() {
        let mut w = InstallWatch::resumed(InstallLimits::default());
        let card = screen(0.8, Some(CARD), Verdict::None, 1);
        let mut disk = 32 * GIB;
        let mut finished = None;
        for t in (0..1200).step_by(30) {
            if t % 60 == 0 {
                disk += 64 * 1024;
            }
            if let InstallAction::Finished(_) = w.observe(t, true, disk, Some(&card)) {
                finished = Some(t);
                break;
            }
        }
        assert_eq!(finished, Some(480));
    }

    #[test]
    fn red_terminal_before_restart_fails_the_install() {
        let mut w = InstallWatch::new(InstallLimits::default());
        w.observe(0, true, GIB, Some(&screen(0.6, None, Verdict::None, 1)));
        assert!(matches!(
            w.observe(30, true, GIB, Some(&screen(0.6, None, Verdict::Red, 1))),
            InstallAction::Failed(_)
        ));
    }

    #[test]
    fn dark_install_waits_from_last_significant_growth() {
        let mut w = InstallWatch::new(InstallLimits::default());
        let dark = screen(0.0, None, Verdict::None, 1);
        for t in (0..=3900).step_by(10) {
            let size = (20 + (t / 60).min(20)) * GIB + t * 1024;
            let action = w.observe(t, true, size, Some(&dark));
            assert_eq!(matches!(action, InstallAction::Finished(_)), t == 3900);
        }
    }

    #[test]
    fn dark_install_that_reuses_freed_space_is_not_finished() {
        let mut w = InstallWatch::new(InstallLimits::default());
        let dark = screen(0.0, None, Verdict::None, 1);
        let mut finished = None;
        for t in (0..=9000).step_by(10) {
            // The file stops growing after 20 min; the installer writes for 80 min, with a
            // restart (QEMU counts from 0 again) in between, then macOS only writes its logs.
            let size = (4 + (t / 60).min(20)) * GIB;
            let counted_from = if t < 3000 { 0 } else { 3000 };
            let written = (t.min(4800).saturating_sub(counted_from)) * 10 * 1024 * 1024;
            w.wrote(written + t.saturating_sub(4800) * 256 * 1024);
            if let InstallAction::Finished(_) = w.observe(t, true, size, Some(&dark)) {
                finished = Some(t);
                break;
            }
        }
        let t = finished.expect("a quiet macOS is finished");
        assert!((4800 + 2300..=4800 + 2700).contains(&t), "{t}");
    }

    #[test]
    fn dark_first_boot_fallback_after_45_minutes() {
        let mut w = InstallWatch::new(InstallLimits::default());
        let mut disk = GIB;
        for t in (0..1200).step_by(60) {
            disk += 2 * GIB;
            w.observe(t, true, disk, Some(&screen(0.5, None, Verdict::None, 1)));
        }
        let start = 1200;
        let mut finished_at = None;
        for t in (start..start + 3 * 3600).step_by(60) {
            if let InstallAction::Finished(r) =
                w.observe(t, true, disk, Some(&screen(0.0, None, Verdict::None, 2)))
            {
                assert!(r.contains("dark"));
                finished_at = Some(t);
                break;
            }
        }
        assert_eq!(finished_at, Some(start + 45 * 60));
    }

    #[test]
    fn stopped_vm_is_started_a_bounded_number_of_times() {
        let mut w = InstallWatch::new(InstallLimits::default());
        for i in 0..6 {
            assert_eq!(w.observe(i, false, GIB, None), InstallAction::StartVm);
        }
        assert!(matches!(
            w.observe(7, false, GIB, None),
            InstallAction::Failed(_)
        ));
    }

    #[test]
    fn install_times_out_and_reports_progress() {
        let mut w = InstallWatch::new(InstallLimits::default());
        match w.observe(0, true, 2 * GIB, None) {
            InstallAction::Wait { fraction, .. } => assert_eq!(fraction, 0.0),
            a => panic!("{a:?}"),
        }
        match w.observe(60, true, 2 * GIB + 18 * GIB, None) {
            InstallAction::Wait { fraction, .. } => assert!((fraction - 0.5).abs() < 0.01),
            a => panic!("{a:?}"),
        }
        assert!(matches!(
            w.observe(4 * 3600, true, 3 * GIB, None),
            InstallAction::Failed(_)
        ));
    }

    #[test]
    fn wakes_a_dark_display_at_most_once_a_minute() {
        let mut w = InstallWatch::new(InstallLimits::default());
        let dark = screen(0.0, None, Verdict::None, 0);
        assert!(w.wake_due(0, Some(&dark)));
        assert!(!w.wake_due(30, Some(&dark)));
        assert!(w.wake_due(60, Some(&dark)));
        assert!(!w.wake_due(200, Some(&screen(0.5, None, Verdict::None, 0))));
    }

    fn answering(user: &str, finder: bool, sa: bool) -> AgentObservation {
        AgentObservation::Answering {
            console_user: Some(user.into()),
            finder,
            setup_assistant: sa,
        }
    }

    #[test]
    fn sign_in_ready_when_our_user_has_a_desktop() {
        let mut w = SignInWatch::new(SignInLimits::default(), "orchard", true, false, false, 0);
        let lit = screen(0.7, None, Verdict::None, 1);
        assert!(matches!(
            w.observe(10, true, &AgentObservation::NotAnswering, Some(&lit)),
            SignInAction::Wait(_)
        ));
        assert!(matches!(
            w.observe(20, true, &answering("orchard", false, false), Some(&lit)),
            SignInAction::Wait(_)
        ));
        assert!(matches!(
            w.observe(30, true, &answering("root", true, false), Some(&lit)),
            SignInAction::Wait(_)
        ));
        assert_eq!(
            w.observe(40, true, &answering("orchard", true, false), Some(&lit)),
            SignInAction::Ready
        );
    }

    #[test]
    fn one_cold_restart_after_300_seconds_of_silence() {
        let mut w = SignInWatch::new(SignInLimits::default(), "orchard", true, false, false, 0);
        let logo = screen(0.03, None, Verdict::None, 1);
        for t in (0..300).step_by(10) {
            assert!(
                matches!(
                    w.observe(t, true, &AgentObservation::NotAnswering, Some(&logo)),
                    SignInAction::Wait(_)
                ),
                "{t}"
            );
        }
        assert!(matches!(
            w.observe(300, true, &AgentObservation::NotAnswering, Some(&logo)),
            SignInAction::ColdRestart(_)
        ));
        assert!(w.cold_done());
        // Never a second one.
        for t in (310..1400).step_by(10) {
            let a = w.observe(t, true, &AgentObservation::NotAnswering, Some(&logo));
            assert!(!matches!(a, SignInAction::ColdRestart(_)), "{t}");
        }
        // Carried over from an earlier run: none at all.
        let mut w = SignInWatch::new(SignInLimits::default(), "orchard", true, true, false, 0);
        for t in (0..1400).step_by(10) {
            assert!(!matches!(
                w.observe(t, true, &AgentObservation::NotAnswering, Some(&logo)),
                SignInAction::ColdRestart(_)
            ));
        }
    }

    #[test]
    fn stuck_first_run_screen_gets_one_graceful_restart() {
        let mut w = SignInWatch::new(SignInLimits::default(), "orchard", true, true, false, 0);
        let card = screen(0.8, Some(CARD), Verdict::None, 5);
        let mut restarts = 0;
        for t in (0..1400).step_by(10) {
            if matches!(
                w.observe(t, true, &AgentObservation::NotAnswering, Some(&card)),
                SignInAction::GracefulRestart(_)
            ) {
                assert_eq!(t, 360);
                restarts += 1;
            }
        }
        assert_eq!(restarts, 1);
    }

    #[test]
    fn setup_assistant_is_reskipped_at_most_three_times_a_minute_apart() {
        let mut w = SignInWatch::new(SignInLimits::default(), "orchard", true, false, false, 0);
        let sa = answering("orchard", false, true);
        let mut at = Vec::new();
        for t in (0..600).step_by(10) {
            if w.observe(t, true, &sa, None) == SignInAction::Reskip {
                at.push(t);
            }
        }
        assert_eq!(at, vec![0, 60, 120]);
        assert_eq!(w.reskips(), 3);
    }

    #[test]
    fn sign_in_fails_after_the_budget() {
        let mut w = SignInWatch::new(SignInLimits::default(), "orchard", true, true, true, 3);
        assert!(matches!(
            w.observe(25 * 60, true, &AgentObservation::NotAnswering, None),
            SignInAction::Failed(_)
        ));
    }

    #[test]
    fn without_an_agent_a_steady_desktop_is_enough() {
        let mut w = SignInWatch::new(SignInLimits::default(), "orchard", false, false, false, 0);
        let desk = screen(0.8, None, Verdict::None, 9);
        assert!(matches!(
            w.observe(0, true, &AgentObservation::NotAnswering, Some(&desk)),
            SignInAction::Wait(_)
        ));
        assert!(matches!(
            w.observe(60, true, &AgentObservation::NotAnswering, Some(&desk)),
            SignInAction::Wait(_)
        ));
        assert_eq!(
            w.observe(90, true, &AgentObservation::NotAnswering, Some(&desk)),
            SignInAction::ReadyUnverified
        );
        // No cold restart without an agent to wait for.
        let mut w = SignInWatch::new(SignInLimits::default(), "orchard", false, false, false, 0);
        let dark = screen(0.0, None, Verdict::None, 1);
        for t in (0..600).step_by(10) {
            assert!(!matches!(
                w.observe(t, true, &AgentObservation::NotAnswering, Some(&dark)),
                SignInAction::ColdRestart(_)
            ));
        }
    }

    #[test]
    fn powered_off_vm_is_started_again() {
        let mut w = SignInWatch::new(SignInLimits::default(), "orchard", true, false, false, 0);
        for t in 0..6 {
            assert_eq!(
                w.observe(t, false, &AgentObservation::NotAnswering, None),
                SignInAction::StartVm
            );
        }
        assert!(matches!(
            w.observe(7, false, &AgentObservation::NotAnswering, None),
            SignInAction::Failed(_)
        ));
    }
}
