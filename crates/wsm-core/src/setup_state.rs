//! Persisted state of `wsm install-os` (and `wsm repair`), kept in
//! `<data>/runtime/setup-state.json`.
//!
//! The file makes the unattended install resumable: running `wsm install-os` again continues
//! from the stage it stopped at instead of starting over (and never erases a disk that already
//! holds macOS). `wsm status` prints it, wsmd's idle watchdog leaves the VM alone while it says
//! setup is running, and the QEMU command builder reads it to decide whether the recovery image
//! is still attached.
//!
//! Everything here is pure data and file I/O so the transitions can be unit tested.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Current file format.
pub const SETUP_STATE_VERSION: u32 = 1;

/// One stage of the unattended install, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SetupStage {
    /// Preflight and licence acceptance.
    Preparing,
    /// Fetching Apple's recovery image.
    Downloading,
    /// Converting the recovery image, building OpenCore and creating the virtual disk.
    CreatingDisk,
    /// Booting macOS Recovery and opening its Terminal.
    BootingRecovery,
    /// Erasing the target disk and checking the target volume.
    PreparingDisk,
    /// Running Apple's installer (`startosinstall`).
    StartingInstaller,
    /// macOS installing (it downloads, then restarts several times).
    Installing,
    /// Recovery of the installed disk: account, Setup Assistant skip keys, agent.
    FirstBootSetup,
    /// First boot of the installed macOS: waiting for the desktop and orchard-agent.
    FirstSignIn,
    /// Done.
    Ready,
}

impl SetupStage {
    pub const ALL: [SetupStage; 10] = [
        SetupStage::Preparing,
        SetupStage::Downloading,
        SetupStage::CreatingDisk,
        SetupStage::BootingRecovery,
        SetupStage::PreparingDisk,
        SetupStage::StartingInstaller,
        SetupStage::Installing,
        SetupStage::FirstBootSetup,
        SetupStage::FirstSignIn,
        SetupStage::Ready,
    ];

    /// Percent range `(start, end)` the stage covers in the overall progress.
    pub fn percent_range(self) -> (f32, f32) {
        match self {
            SetupStage::Preparing => (0.0, 1.0),
            SetupStage::Downloading => (1.0, 10.0),
            SetupStage::CreatingDisk => (10.0, 12.0),
            SetupStage::BootingRecovery => (12.0, 15.0),
            SetupStage::PreparingDisk => (15.0, 18.0),
            SetupStage::StartingInstaller => (18.0, 20.0),
            SetupStage::Installing => (20.0, 85.0),
            SetupStage::FirstBootSetup => (85.0, 91.0),
            SetupStage::FirstSignIn => (91.0, 99.0),
            SetupStage::Ready => (100.0, 100.0),
        }
    }

    /// Short human title.
    pub fn title(self) -> &'static str {
        crate::locale::EN.stage(self)
    }

    /// The recovery image must stay attached in this stage (macOS is not installed yet).
    pub fn needs_install_media(self) -> bool {
        self < SetupStage::FirstBootSetup
    }
}

/// How the install runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SetupMode {
    /// Orchard drives Recovery itself.
    #[default]
    Automatic,
    /// `--manual`: the user clicks through Disk Utility, the installer and Setup Assistant.
    Manual,
    /// `wsm repair`: only the first-boot setup on an installed disk.
    Repair,
}

/// Where the orchard-agent placed on the new system came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum AgentSource {
    /// Not decided yet.
    #[default]
    Unknown,
    /// Prebuilt release asset (or a local file named by `WSM_AGENT_BINARY`).
    Prebuilt { version: String, sha256: String },
    /// No prebuilt binary for this `wsm` version: macOS is set up without the agent.
    Missing { reason: String },
}

/// Persisted install progress.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetupState {
    pub version: u32,
    pub stage: SetupStage,
    /// Overall progress, 0 to 100.
    pub percent: f32,
    /// What the current stage is doing right now.
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub mode: SetupMode,
    /// `--macos` release name.
    #[serde(default)]
    pub macos: String,
    #[serde(default)]
    pub disk_gb: u32,
    /// Unix seconds.
    pub started_at: u64,
    pub stage_started_at: u64,
    pub updated_at: u64,
    /// `startosinstall` was typed and parsed: macOS may be partly installed, so the disk is
    /// never prepared (erased) again.
    #[serde(default)]
    pub installer_launched: bool,
    /// The installation failed because of a damaged installer package, whose copy is on the disk.
    /// Nobody has used that disk, so the next run erases it and installs again. Stays set until the
    /// installer runs again, so a run that stops before that does not take the disk for a used one.
    #[serde(default)]
    pub erase_disk: bool,
    /// The installer had to be opened as a window for the user (no usable `startosinstall`).
    #[serde(default)]
    pub guided_installer: bool,
    /// The bounded recoveries already used (each happens at most once per install).
    #[serde(default)]
    pub cold_restart_done: bool,
    #[serde(default)]
    pub welcome_restart_done: bool,
    /// Setup Assistant re-skips applied through the agent.
    #[serde(default)]
    pub reskips: u32,
    /// Times the VM was started again after it powered off on its own.
    #[serde(default)]
    pub vm_restarts: u32,
    /// Attempts at reaching the installed disk's Recovery.
    #[serde(default)]
    pub recovery_attempts: u32,
    /// macOS account created by the first-boot setup.
    #[serde(default)]
    pub account_user: Option<String>,
    #[serde(default)]
    pub agent: AgentSource,
    /// Why the last run stopped, if it failed. Cleared when a stage starts again.
    #[serde(default)]
    pub error: Option<String>,
    /// Screen saved when it failed (PNG).
    #[serde(default)]
    pub error_screen: Option<PathBuf>,
}

impl SetupState {
    pub fn new(mode: SetupMode, macos: &str, disk_gb: u32, now: u64) -> Self {
        Self {
            version: SETUP_STATE_VERSION,
            stage: SetupStage::Preparing,
            percent: 0.0,
            detail: String::new(),
            mode,
            macos: macos.to_string(),
            disk_gb,
            started_at: now,
            stage_started_at: now,
            updated_at: now,
            installer_launched: false,
            erase_disk: false,
            guided_installer: false,
            cold_restart_done: false,
            welcome_restart_done: false,
            reskips: 0,
            vm_restarts: 0,
            recovery_attempts: 0,
            account_user: None,
            agent: AgentSource::Unknown,
            error: None,
            error_screen: None,
        }
    }

    /// Enter `stage`: progress jumps to the start of its range, the error is cleared and the
    /// per-stage counters that belong to the stage are reset.
    pub fn enter(&mut self, stage: SetupStage, now: u64) {
        if stage != self.stage {
            self.stage_started_at = now;
            if stage == SetupStage::FirstSignIn {
                self.vm_restarts = 0;
            }
        }
        self.stage = stage;
        let (start, _) = stage.percent_range();
        // Progress never moves backwards within a run, except when a stage really is redone.
        self.percent = if stage == SetupStage::Ready {
            100.0
        } else {
            start
        };
        self.detail.clear();
        self.error = None;
        self.error_screen = None;
        self.updated_at = now;
    }

    /// Report progress `fraction` (0..=1) through the current stage.
    pub fn progress(&mut self, fraction: f32, detail: impl Into<String>, now: u64) {
        let (start, end) = self.stage.percent_range();
        let f = fraction.clamp(0.0, 1.0);
        let p = start + (end - start) * f;
        if p > self.percent {
            self.percent = p;
        }
        self.detail = detail.into();
        self.updated_at = now;
    }

    pub fn fail(&mut self, why: impl Into<String>, screen: Option<PathBuf>, now: u64) {
        self.error = Some(why.into());
        self.error_screen = screen;
        self.updated_at = now;
    }

    pub fn is_ready(&self) -> bool {
        self.stage == SetupStage::Ready
    }

    pub fn is_failed(&self) -> bool {
        self.error.is_some()
    }

    /// The stage a new `wsm install-os` run continues from.
    ///
    /// - Ready stays ready.
    /// - Before the installer was launched, a run restarts at booting Recovery (the disk
    ///   preparation script keeps an existing "Macintosh HD", so this never loses an install).
    /// - Once `startosinstall` ran, never go back before `Installing`.
    /// - A disk that has to be erased first (`erase_disk`) starts at booting Recovery.
    /// - First-boot setup and sign-in resume where they were.
    pub fn resume_stage(&self) -> SetupStage {
        if self.erase_disk && self.stage.needs_install_media() {
            return SetupStage::BootingRecovery;
        }
        match self.stage {
            SetupStage::Ready => SetupStage::Ready,
            SetupStage::Preparing | SetupStage::Downloading | SetupStage::CreatingDisk => {
                SetupStage::Preparing
            }
            SetupStage::BootingRecovery
            | SetupStage::PreparingDisk
            | SetupStage::StartingInstaller => {
                if self.installer_launched {
                    SetupStage::Installing
                } else {
                    SetupStage::Preparing
                }
            }
            SetupStage::Installing => SetupStage::Installing,
            SetupStage::FirstBootSetup => SetupStage::FirstBootSetup,
            SetupStage::FirstSignIn => SetupStage::FirstSignIn,
        }
    }

    /// Setup is under way: wsmd must not pause or stop the VM behind it.
    pub fn in_progress(&self, now: u64) -> bool {
        // A run that stopped updating the file a long time ago (crashed terminal, failure) no
        // longer holds the VM.
        !self.is_ready()
            && !self.is_failed()
            && now.saturating_sub(self.updated_at) < STALE_AFTER_SECS
    }

    /// One progress line: `[ 46%] Preparing the disk - detail (12m 03s)`.
    pub fn progress_line(&self, now: u64) -> String {
        self.progress_line_with_detail(now, &self.detail)
    }

    /// Render the detail selected by the caller without changing the saved setup record.
    pub fn progress_line_with_detail(&self, now: u64, detail: &str) -> String {
        self.progress_in(now, crate::locale::messages(), detail)
    }

    fn progress_in(&self, now: u64, messages: &crate::locale::Messages, detail: &str) -> String {
        let elapsed = now.saturating_sub(self.started_at);
        let mut s = format!("[{:>3.0}%] {}", self.percent.floor(), messages.stage(self.stage));
        if !detail.is_empty() {
            s.push_str(" - ");
            s.push_str(detail);
        }
        s.push_str(&format!(" ({})", format_elapsed(elapsed)));
        s
    }
}

/// An unchanged state file older than this no longer counts as a running setup.
pub const STALE_AFTER_SECS: u64 = 15 * 60;

/// `12m 03s`, `1h 05m`, `45s`.
pub fn format_elapsed(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

/// Seconds since the Unix epoch.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `<data>/runtime`.
pub fn runtime_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("runtime")
}

/// `<data>/runtime/setup-state.json`.
pub fn setup_state_path(data_dir: &Path) -> PathBuf {
    runtime_dir(data_dir).join("setup-state.json")
}

/// `<data>/runtime/license-acceptance.json`.
pub fn license_acceptance_path(data_dir: &Path) -> PathBuf {
    runtime_dir(data_dir).join("license-acceptance.json")
}

/// Raw image of the read-only USB stick that carries the setup scripts (and, for the
/// first-boot setup, the account and agent) into Recovery. Attached while it exists.
pub fn setup_stick_path(data_dir: &Path) -> PathBuf {
    runtime_dir(data_dir)
        .join("setup")
        .join("orchard-setup.img")
}

/// `<data>/runtime/setup/installer.json`: Apple's full installer that `wsm install-os` downloaded
/// on the host (`{"path": ..., "size": ...}`). While it exists and macOS is not installed, the
/// package is attached to the VM as a read-only disk, so Recovery copies it instead of
/// downloading macOS through the VM's slower network.
pub fn installer_link_path(data_dir: &Path) -> PathBuf {
    runtime_dir(data_dir).join("setup").join("installer.json")
}

/// The full installer package to attach and its exact size, when the link names a package of
/// that size.
pub fn installer_link(data_dir: &Path) -> Option<(PathBuf, u64)> {
    #[derive(serde::Deserialize)]
    struct Link {
        path: PathBuf,
        size: u64,
    }
    let link: Link = serde_json::from_slice(&std::fs::read(installer_link_path(data_dir)).ok()?).ok()?;
    let len = std::fs::metadata(&link.path).ok()?.len();
    (len == link.size && link.size > 0).then_some((link.path, link.size))
}

/// Whether the linked package is the user's own file (`--installer`), which Orchard never changes.
/// A link that does not say so, or cannot be read, may be one.
pub fn installer_link_is_supplied(data_dir: &Path) -> bool {
    let link = std::fs::read(installer_link_path(data_dir)).ok();
    let link: Option<serde_json::Value> = link.and_then(|l| serde_json::from_slice(&l).ok());
    link.and_then(|l| l.get("supplied")?.as_bool()).unwrap_or(true)
}

/// Record (or with `None`, forget) the full installer for the next install. `supplied`: the user
/// named it with `--installer`.
pub fn set_installer_link(data_dir: &Path, pkg: Option<(&Path, u64)>, supplied: bool) -> std::io::Result<()> {
    let path = installer_link_path(data_dir);
    match pkg {
        Some((p, size)) => {
            std::fs::create_dir_all(path.parent().unwrap_or(data_dir))?;
            std::fs::write(&path, serde_json::json!({ "path": p, "size": size, "supplied": supplied }).to_string())
        }
        None => match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    }
}

/// `<data>/logs/provision.log`.
pub fn provision_log_path(data_dir: &Path) -> PathBuf {
    data_dir.join("logs").join("provision.log")
}

/// Private file holding the macOS account Orchard created (user name and password).
pub fn account_file_path(data_dir: &Path) -> PathBuf {
    runtime_dir(data_dir).join("macos-account.json")
}

/// Read the state, `None` when there is none.
pub fn load(data_dir: &Path) -> Result<Option<SetupState>> {
    let path = setup_state_path(data_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let state: SetupState = serde_json::from_str(&text).with_context(|| {
        format!(
            "{} is damaged; delete it to start setup over",
            path.display()
        )
    })?;
    Ok(Some(state))
}

/// Write the state atomically (a reader never sees half a file).
pub fn save(data_dir: &Path, state: &SetupState) -> Result<()> {
    let path = setup_state_path(data_dir);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_vec_pretty(state)?;
    crate::config::write_file_atomically(&path, &json)
}

/// Boot disk that starts the recovery image although macOS, or a part of it, is installed. It
/// exists only while the first-boot setup runs or a broken-off installation is erased; while it does, the VM starts from it with the recovery image
/// attached.
pub fn recovery_boot_image_path(data_dir: &Path) -> PathBuf {
    runtime_dir(data_dir).join("setup").join("OpenCore-recovery.img")
}

/// The recovery boot disk, if the VM must start from it now. One that an interrupted `wsm
/// repair` left behind does not count: macOS would start in Recovery every time.
pub fn active_recovery_boot_image(data_dir: &Path) -> Option<PathBuf> {
    let state = load(data_dir).ok().flatten()?;
    let used = [SetupStage::BootingRecovery, SetupStage::PreparingDisk, SetupStage::FirstBootSetup];
    let running = used.contains(&state.stage) && state.in_progress(unix_now());
    Some(recovery_boot_image_path(data_dir)).filter(|p| running && p.is_file())
}

/// Whether the recovery image should be attached to the VM. `None` when no setup state exists
/// (an install made before the unattended setup): the caller falls back to its own rule.
pub fn install_media_wanted(data_dir: &Path) -> Option<bool> {
    let state = load(data_dir).ok().flatten()?;
    Some(state.mode != SetupMode::Repair && state.stage.needs_install_media())
}

/// Whether a setup run currently holds the VM (wsmd must not auto-pause it).
pub fn setup_in_progress(data_dir: &Path) -> bool {
    load(data_dir)
        .ok()
        .flatten()
        .is_some_and(|s| s.in_progress(unix_now()))
}

/// Record that the user accepted Apple's macOS software licence for an unattended install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LicenseAcceptance {
    /// Unix seconds.
    pub accepted_at: u64,
    /// `prompt` (typed yes) or `flag` (`--accept-macos-license`).
    pub method: String,
    pub macos: String,
    pub wsm_version: String,
    pub license_url: String,
}

/// Apple's licence page for macOS, shown before accepting.
pub const MACOS_LICENSE_URL: &str = "https://www.apple.com/legal/sla/";

pub fn save_license_acceptance(data_dir: &Path, rec: &LicenseAcceptance) -> Result<()> {
    let path = license_acceptance_path(data_dir);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::config::write_file_atomically(&path, &serde_json::to_vec_pretty(rec)?)
}

pub fn load_license_acceptance(data_dir: &Path) -> Option<LicenseAcceptance> {
    let text = std::fs::read_to_string(license_acceptance_path(data_dir)).ok()?;
    serde_json::from_str(&text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wsm-setup-state-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn stages_are_ordered_and_ranges_increase() {
        let mut last_end = 0.0;
        for w in SetupStage::ALL.windows(2) {
            assert!(w[0] < w[1]);
        }
        for s in SetupStage::ALL {
            let (a, b) = s.percent_range();
            assert!(a <= b && a >= last_end - f32::EPSILON, "{s:?}");
            last_end = b;
        }
        assert_eq!(SetupStage::Ready.percent_range().1, 100.0);
    }

    #[test]
    fn install_media_only_before_first_boot_setup() {
        assert!(SetupStage::Installing.needs_install_media());
        assert!(SetupStage::PreparingDisk.needs_install_media());
        assert!(!SetupStage::FirstBootSetup.needs_install_media());
        assert!(!SetupStage::FirstSignIn.needs_install_media());
        assert!(!SetupStage::Ready.needs_install_media());
    }

    #[test]
    fn progress_stays_in_stage_range_and_never_goes_back() {
        let mut s = SetupState::new(SetupMode::Automatic, "sequoia", 80, 100);
        s.enter(SetupStage::Installing, 110);
        assert_eq!(s.percent, 20.0);
        s.progress(0.5, "half", 120);
        assert!((s.percent - 52.5).abs() < 0.01);
        s.progress(0.1, "back", 130);
        assert!(
            (s.percent - 52.5).abs() < 0.01,
            "progress must not move back"
        );
        s.progress(7.0, "over", 140);
        assert_eq!(s.percent, 85.0);
        s.enter(SetupStage::Ready, 150);
        assert_eq!(s.percent, 100.0);
    }

    #[test]
    fn resume_never_prepares_a_disk_after_the_installer_ran() {
        let mut s = SetupState::new(SetupMode::Automatic, "sequoia", 80, 0);
        s.enter(SetupStage::PreparingDisk, 1);
        assert_eq!(s.resume_stage(), SetupStage::Preparing);
        s.enter(SetupStage::StartingInstaller, 2);
        s.installer_launched = true;
        assert_eq!(s.resume_stage(), SetupStage::Installing);
        s.enter(SetupStage::FirstBootSetup, 3);
        assert_eq!(s.resume_stage(), SetupStage::FirstBootSetup);
        s.enter(SetupStage::Ready, 4);
        assert_eq!(s.resume_stage(), SetupStage::Ready);
    }

    #[test]
    fn a_disk_with_a_damaged_installer_is_prepared_again() {
        let mut s = SetupState::new(SetupMode::Automatic, "sequoia", 80, 0);
        for stage in [SetupStage::StartingInstaller, SetupStage::Installing] {
            s.enter(stage, 1);
            s.erase_disk = true;
            assert_eq!(s.resume_stage(), SetupStage::BootingRecovery);
            s.erase_disk = false;
        }
        assert_eq!(s.resume_stage(), SetupStage::Installing);
        // Never once macOS is installed.
        s.erase_disk = true;
        for stage in [SetupStage::FirstBootSetup, SetupStage::FirstSignIn, SetupStage::Ready] {
            s.enter(stage, 2);
            assert_eq!(s.resume_stage(), stage);
        }
        // A state written by an older version has no such field.
        let mut old = serde_json::to_value(&s).unwrap();
        old.as_object_mut().unwrap().remove("erase_disk");
        assert!(!serde_json::from_value::<SetupState>(old).unwrap().erase_disk);
    }

    #[test]
    fn installer_link_knows_whose_file_it_is() {
        let dir = tmp("link-owner");
        let pkg = dir.join("InstallAssistant.pkg");
        std::fs::write(&pkg, b"12345").unwrap();
        assert!(installer_link_is_supplied(&dir), "no link");
        for supplied in [true, false] {
            set_installer_link(&dir, Some((&pkg, 5)), supplied).unwrap();
            assert_eq!(installer_link(&dir), Some((pkg.clone(), 5)));
            assert_eq!(installer_link_is_supplied(&dir), supplied);
        }
        // Written by an older version: unknown, so treated as the user's.
        std::fs::write(installer_link_path(&dir), serde_json::json!({"path": pkg, "size": 5}).to_string()).unwrap();
        assert!(installer_link(&dir).is_some() && installer_link_is_supplied(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failure_is_recorded_and_cleared_by_the_next_stage() {
        let mut s = SetupState::new(SetupMode::Automatic, "sequoia", 80, 0);
        s.enter(SetupStage::BootingRecovery, 1);
        s.fail("no terminal", Some(PathBuf::from("x.png")), 2);
        assert!(s.is_failed() && !s.in_progress(3));
        s.enter(SetupStage::BootingRecovery, 4);
        assert!(!s.is_failed() && s.error_screen.is_none());
        assert!(s.in_progress(5));
        assert!(
            !s.in_progress(5 + STALE_AFTER_SECS),
            "a stale file no longer holds the VM"
        );
    }

    #[test]
    fn progress_line_shows_percent_stage_and_elapsed() {
        let mut s = SetupState::new(SetupMode::Automatic, "sequoia", 80, 1000);
        s.enter(SetupStage::PreparingDisk, 1000);
        s.progress(0.0, "erasing", 1000);
        assert_eq!(
            s.progress_in(1000 + 723, &crate::locale::EN, &s.detail),
            "[ 15%] Preparing the disk - erasing (12m 03s)"
        );
        assert_eq!(format_elapsed(45), "45s");
        assert_eq!(format_elapsed(3900), "1h 05m");
    }

    #[test]
    fn round_trips_through_the_file_and_drives_media_choice() {
        let d = tmp("roundtrip");
        assert!(load(&d).unwrap().is_none());
        assert_eq!(install_media_wanted(&d), None);
        let mut s = SetupState::new(SetupMode::Automatic, "sequoia", 80, 5);
        s.enter(SetupStage::Installing, 6);
        s.agent = AgentSource::Prebuilt {
            version: "0.1.5".into(),
            sha256: "ab".into(),
        };
        save(&d, &s).unwrap();
        assert_eq!(load(&d).unwrap().unwrap(), s);
        assert_eq!(install_media_wanted(&d), Some(true));
        s.enter(SetupStage::FirstBootSetup, 7);
        save(&d, &s).unwrap();
        assert_eq!(install_media_wanted(&d), Some(false));
        // Repair never attaches the recovery image.
        let mut r = SetupState::new(SetupMode::Repair, "", 0, 8);
        r.enter(SetupStage::Preparing, 8);
        save(&d, &r).unwrap();
        assert_eq!(install_media_wanted(&d), Some(false));
        std::fs::write(setup_state_path(&d), b"{broken").unwrap();
        assert!(load(&d).is_err());
        assert_eq!(install_media_wanted(&d), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn license_acceptance_round_trips() {
        let d = tmp("license");
        assert!(load_license_acceptance(&d).is_none());
        let rec = LicenseAcceptance {
            accepted_at: 42,
            method: "flag".into(),
            macos: "sequoia".into(),
            wsm_version: "0.1.4".into(),
            license_url: MACOS_LICENSE_URL.into(),
        };
        save_license_acceptance(&d, &rec).unwrap();
        assert_eq!(load_license_acceptance(&d), Some(rec));
        let _ = std::fs::remove_dir_all(&d);
    }
}
