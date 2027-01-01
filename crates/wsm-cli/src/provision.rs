//! Unattended macOS install (`wsm install-os`) and first-boot repair (`wsm repair`).
//!
//! Drives macOS Recovery through QEMU's keyboard (QMP `input-send-event`), reads each typed
//! command's result as a colour from the VNC screen, erases the target disk, runs Apple's
//! installer, waits for the first boot, then reboots into the installed disk's Recovery to
//! create the `orchard` account offline (with Setup Assistant skipped, automatic login and
//! orchard-agent), and finally waits until the agent answers from the signed-in desktop.
//!
//! The VM-facing side is the [`GuestIo`] trait so the whole loop runs against a fake in the
//! tests. Pure decisions live in `wsm_integration::provision`.
//!
//! The flow follows WSM's provisioner (https://github.com/mxhm11cr/WSM,
//! `src/wsm-runtime/src/provisioner.cpp`, Copyright 2026 mxhm11cr and WSM contributors,
//! Apache-2.0); this is an independent implementation (see THIRD_PARTY_NOTICES.md).

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use wsm_core::setup_state::{self, SetupStage, SetupState};
use wsm_integration::apple_installer::{self, DamagedInstaller};
use wsm_integration::apple_recovery::MacOsRelease;
use wsm_integration::provision::guest_shell::{self, Step};
use wsm_integration::provision::payload::{self, FirstBootPayload};
use wsm_integration::provision::policy::{
    AgentObservation, INSTALLER_ERROR, InstallAction, InstallLimits, InstallWatch, ScreenFacts,
    SignInAction, SignInLimits, SignInWatch,
};
pub use wsm_integration::provision::account::{AccountFile, load_account, save_account};
use wsm_integration::provision::screen::{
    self, Frame, Verdict, colour_count, detect_card, frame_digest, lit_fraction, read_verdict,
    recovery_window_visible, terminal_visible,
};

/// The macOS account the setup creates (also `wsm autologin`'s default user).
pub const SETUP_USER: &str = "orchard";

/// How often one run starts the installation when macOS keeps restarting into Recovery (as WSM).
const MAX_INSTALLS: u32 = 3;

/// Everything the driver needs from the VM. Times are seconds on the io's own clock.
pub trait GuestIo {
    fn now(&self) -> f64;
    fn sleep(&mut self, secs: f64);
    fn vm_running(&mut self) -> Result<bool>;
    fn start_vm(&mut self) -> Result<()>;
    /// Stop the VM. `quit`: pause it and let QEMU quit (Recovery and Setup Assistant ignore
    /// the ACPI power button); otherwise ask macOS to shut down.
    fn stop_vm(&mut self, quit: bool) -> Result<()>;
    fn frame(&mut self) -> Option<Frame>;
    /// Type `text`; `slow` multiplies the keystroke pacing (1 = normal).
    fn type_text(&mut self, text: &str, slow: u32) -> Result<()>;
    fn chord(&mut self, keys: &[&str]) -> Result<()>;
    fn click(&mut self, fx: f64, fy: f64) -> Result<()>;
    /// Wake a sleeping display without typing anything (pointer move, Shift).
    fn wake(&mut self) -> Result<()>;
    fn disk_bytes(&mut self) -> u64;
    /// Bytes the running QEMU has written to the macOS disk, if it answers.
    fn written_bytes(&mut self) -> Option<u64>;
    /// Free bytes on the host volume holding the disk image, if known.
    fn host_free_bytes(&mut self) -> Option<u64>;
    fn agent(&mut self) -> AgentObservation;
    /// Mark Setup Assistant's screens as seen again through the agent.
    fn reskip(&mut self) -> Result<()>;
    /// Open a window on the VM's screen for the user (guided fallback).
    fn show_screen(&mut self);
    /// Check Apple's full installer on the host again. Takes a minute or more, and needs Apple's
    /// servers. `supplied`: it is the user's own file.
    fn installer_damage(&mut self, pkg: &Path, release: MacOsRelease, supplied: bool) -> Result<Option<DamagedInstaller>>;
}

/// Inputs of a run.
pub struct ProvisionOptions {
    pub data_dir: PathBuf,
    pub disk_gb: u32,
    /// First-boot payload without the password (filled from the account file).
    pub agent_token: String,
    pub bridge_port: u16,
    pub agent_binary: Option<Vec<u8>>,
    pub wsmhost: Vec<u8>,
    /// The boot disk to copy for starting the recovery image after the install, when that image
    /// is still on the host.
    pub recovery_boot: Option<PathBuf>,
    /// Print progress lines to stdout.
    pub verbose: bool,
}

/// Read the stored account, or create one with a fresh random password.
pub fn load_or_create_account(data_dir: &Path) -> Result<AccountFile> {
    if let Some(acc) = load_account(data_dir) {
        return Ok(acc);
    }
    let acc = AccountFile {
        user: SETUP_USER.into(),
        password: payload::random_password(20)?,
    };
    save_account(data_dir, &acc)?;
    Ok(acc)
}

/// The run's state, log and screen saving.
pub struct Provisioner<G: GuestIo> {
    pub io: G,
    pub state: SetupState,
    opts: ProvisionOptions,
    /// The setup stick is visible in Recovery.
    on_stick: bool,
    /// Keystroke pacing multiplier (raised after a garbled line).
    slow: u32,
    /// The installer package was checked for damage in this run: its content does not change.
    installer_checked: bool,
    /// A damaged download that could not be deleted while the VM had it open.
    leftover: Option<DamagedInstaller>,
    last_print: f64,
    last_printed_percent: f32,
}

/// Failure of a stage; the state already records it.
#[derive(Debug)]
pub struct StageFailed(pub String);

impl std::fmt::Display for StageFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for StageFailed {}

impl<G: GuestIo> Provisioner<G> {
    pub fn new(io: G, state: SetupState, opts: ProvisionOptions) -> Self {
        Self {
            io,
            state,
            opts,
            on_stick: false,
            slow: 1,
            installer_checked: false,
            leftover: None,
            last_print: f64::NEG_INFINITY,
            last_printed_percent: -1.0,
        }
    }

    fn unix_now(&self) -> u64 {
        setup_state::unix_now()
    }

    pub fn log(&self, msg: &str) {
        let path = setup_state::provision_log_path(&self.opts.data_dir);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(f, "{} {msg}", utc_stamp(self.unix_now()));
        }
    }

    fn save(&self) {
        if let Err(e) = setup_state::save(&self.opts.data_dir, &self.state) {
            self.log(&format!("cannot save the setup state: {e:#}"));
        }
    }

    fn print_progress(&mut self, force: bool) {
        let now = self.io.now();
        let moved = self.state.percent.floor() > self.last_printed_percent.floor();
        if force || moved || now - self.last_print >= 60.0 {
            self.last_print = now;
            self.last_printed_percent = self.state.percent;
            if self.opts.verbose {
                println!("{}", crate::setup_text::progress(&self.state, self.unix_now()));
            }
        }
    }

    pub fn enter(&mut self, stage: SetupStage) {
        let now = self.unix_now();
        self.state.enter(stage, now);
        self.log(&format!("[{stage:?}] {}", stage.title()));
        self.save();
        self.print_progress(true);
    }

    fn progress(&mut self, fraction: f32, detail: impl Into<String>) {
        let detail = detail.into();
        let now = self.unix_now();
        if detail != self.state.detail {
            self.log(&format!("  {detail}"));
        }
        self.state.progress(fraction, detail, now);
        self.save();
        self.print_progress(false);
    }

    /// Record a failure with the current screen and return the error to propagate.
    pub fn fail(&mut self, why: &str) -> anyhow::Error {
        let screen = self.save_screen("failure-screen");
        self.fail_with(why, screen)
    }

    fn fail_with(&mut self, why: &str, screen: Option<PathBuf>) -> anyhow::Error {
        self.log(&format!("[failed] {why}"));
        let now = self.unix_now();
        self.state.fail(why, screen.clone(), now);
        self.save();
        let stage = wsm_core::locale::messages().stage(self.state.stage);
        let mut msg = tr!("{} failed: {}", stage, crate::setup_text::display(why));
        if let Some(p) = screen {
            msg.push_str(&tr!("\nThe last screen is saved as {}.", p.display()));
        }
        msg.push_str(&tr!(
            "\nLog: {}\nRun `wsm install-os` again to continue from this step, or `wsm install-os --manual` to finish by hand.",
            setup_state::provision_log_path(&self.opts.data_dir).display()
        ));
        anyhow::Error::new(StageFailed(msg))
    }

    /// Save the current screen as `<data>/logs/<name>.png`.
    pub fn save_screen(&mut self, name: &str) -> Option<PathBuf> {
        let frame = self.io.frame()?;
        let path = self.opts.data_dir.join("logs").join(format!("{name}.png"));
        std::fs::create_dir_all(path.parent()?).ok()?;
        std::fs::write(&path, screen::encode_png(&frame)).ok()?;
        Some(path)
    }

    fn facts(&mut self) -> Option<ScreenFacts> {
        let f = self.io.frame()?;
        Some(ScreenFacts {
            width: f.width,
            height: f.height,
            lit: lit_fraction(&f),
            verdict: read_verdict(&f),
            card: detect_card(&f),
            digest: frame_digest(&f),
            recovery: recovery_window_visible(&f),
        })
    }

    /// Wait up to `timeout` seconds for a colour verdict, waking a display that went to sleep.
    fn wait_verdict(&mut self, timeout: f64) -> Verdict {
        let start = self.io.now();
        let mut last_wake = f64::NEG_INFINITY;
        loop {
            if let Some(f) = self.io.frame() {
                let v = read_verdict(&f);
                if v != Verdict::None {
                    return v;
                }
                // Recovery blanks its display after about ten idle minutes.
                if lit_fraction(&f) < 0.05 && self.io.now() - last_wake >= 30.0 {
                    last_wake = self.io.now();
                    let _ = self.io.wake();
                    self.io.sleep(1.5);
                    continue;
                }
            }
            if self.io.now() - start >= timeout {
                return Verdict::None;
            }
            self.io.sleep(2.0);
        }
    }

    /// Type the reset line, wait for a neutral screen, then type `command`.
    fn send_command(&mut self, command: &str) -> Result<()> {
        self.log(&format!("guest$ {command}"));
        self.io.type_text(&guest_shell::reset_line(), self.slow)?;
        for _ in 0..30 {
            match self.io.frame() {
                Some(f) if read_verdict(&f) != Verdict::None => self.io.sleep(1.0),
                _ => break,
            }
        }
        self.io
            .type_text(&guest_shell::command_line(command), self.slow)
    }

    /// Run one step and return its verdict. A garbled line is typed again 3x, then 6x slower.
    pub fn run_step(&mut self, step: Step, timeout: f64) -> Result<Verdict> {
        let Some(cmd) = guest_shell::step_command(step, self.on_stick) else {
            bail!("{}", tr!("{} needs the setup stick, which Recovery does not show", format_args!("{:?}", step)));
        };
        for attempt in 0..3 {
            self.send_command(&cmd)?;
            let v = self.wait_verdict(timeout);
            self.log(&format!("  {step:?} verdict: {v:?}"));
            if v != Verdict::Garbled || attempt == 2 {
                return Ok(v);
            }
            self.slow = if self.slow < 3 { 3 } else { 6 };
            self.log(&format!(
                "  typed line arrived garbled; typing {}x slower",
                self.slow
            ));
            self.io.sleep(2.0);
        }
        Ok(Verdict::Garbled)
    }

    /// Wait until the screen shows a drawn, unchanging interface (Recovery has started).
    pub fn wait_settled(&mut self, timeout: f64) -> bool {
        let start = self.io.now();
        let mut digest = None;
        let mut since = start;
        let mut last_wake = start;
        while self.io.now() - start < timeout {
            if let Some(f) = self.io.frame() {
                let d = frame_digest(&f);
                if digest != Some(d) {
                    digest = Some(d);
                    since = self.io.now();
                }
                let drawn = lit_fraction(&f) > 0.02 && colour_count(&f) >= 24;
                if drawn && self.io.now() - since >= 15.0 {
                    return true;
                }
                if !drawn && self.io.now() - last_wake >= 60.0 {
                    last_wake = self.io.now();
                    let _ = self.io.wake();
                }
            }
            self.io.sleep(2.0);
        }
        false
    }

    fn terminal_on_screen(&mut self) -> bool {
        self.io.frame().is_some_and(|f| terminal_visible(&f))
    }

    /// Whether Terminal's window appears within `limit` seconds.
    fn wait_terminal(&mut self, limit: f64) -> bool {
        let until = self.io.now() + limit;
        loop {
            if self.terminal_on_screen() {
                return true;
            }
            if self.io.now() >= until {
                return false;
            }
            self.io.sleep(1.0);
        }
    }

    /// Open Recovery's Terminal (Utilities > Terminal): its shortcut, else the menu; on later
    /// attempts Return first, which accepts the language picker Recovery may show. Confirmed by
    /// the window's colour, then by a green `true`.
    pub fn open_terminal(&mut self) -> bool {
        for attempt in 0..4 {
            if attempt >= 2 && !self.terminal_on_screen() {
                // Recovery's first screen can be the language picker: Return picks the
                // highlighted language. Never pressed while a Terminal could have the keyboard.
                let _ = self.io.chord(&["ret"]);
                self.io.sleep(10.0);
            }
            let _ = self.io.chord(&["esc"]);
            self.io.sleep(0.8);
            let _ = self.io.chord(&["shift", "meta_l", "t"]);
            if !self.wait_terminal(6.0) {
                // Utilities menu, then its Terminal item (fractions of the screen).
                let _ = self.io.click(0.14, 0.014);
                self.io.sleep(1.2);
                let _ = self.io.click(0.143, 0.098);
            }
            if self.wait_terminal(5.0) {
                // An interrupted command may have left the shell at a continuation prompt.
                let _ = self.io.chord(&["ctrl", "c"]);
                self.io.sleep(2.0);
                if matches!(self.run_step(Step::Probe, 30.0), Ok(Verdict::Green)) {
                    self.log("  Terminal confirmed");
                    return true;
                }
            }
            self.log(&format!(
                "  Terminal not confirmed (attempt {})",
                attempt + 1
            ));
            let _ = self.io.chord(&["esc"]);
            self.io.sleep(4.0);
        }
        false
    }

    /// Check whether the setup stick is visible to Recovery.
    fn detect_stick(&mut self) -> bool {
        let v = self
            .run_step(Step::StickPresent, 60.0)
            .unwrap_or(Verdict::None);
        self.on_stick = v == Verdict::Green;
        self.log(if self.on_stick {
            "  setup stick visible"
        } else {
            "  setup stick not visible; typing the steps instead"
        });
        self.on_stick
    }

    fn write_stick(&self, payload: Option<&FirstBootPayload>) -> Result<()> {
        let path = setup_state::setup_stick_path(&self.opts.data_dir);
        if let Some(dir) = path.parent() {
            wsm_core::create_private_dir(dir)?;
        }
        let img = payload::build_stick_image(&payload::stick_files(payload)?)?;
        wsm_integration::write_private_file(&path, &img)?;
        Ok(())
    }

    fn remove_stick(&self) {
        let _ = std::fs::remove_file(setup_state::setup_stick_path(&self.opts.data_dir));
    }

    /// Make the next start boot the recovery image instead of the installed macOS. `false`: this
    /// host has no recovery image (or boot disk) to use.
    fn write_recovery_boot(&self) -> bool {
        let Some(source) = &self.opts.recovery_boot else {
            return false;
        };
        let path = setup_state::recovery_boot_image_path(&self.opts.data_dir);
        match wsm_integration::opencore::write_recovery_boot_image(source, &path) {
            Ok(()) => true,
            Err(e) => {
                self.log(&format!("  no boot disk for the recovery image: {e:#}"));
                self.remove_recovery_boot();
                false
            }
        }
    }

    fn remove_recovery_boot(&self) {
        let _ = std::fs::remove_file(setup_state::recovery_boot_image_path(&self.opts.data_dir));
    }

    fn ensure_stopped(&mut self, quit: bool) -> Result<()> {
        if self.io.vm_running()? {
            self.log(&format!(
                "  stopping the VM ({})",
                if quit { "quit" } else { "shut down" }
            ));
            self.io.stop_vm(quit)?;
        }
        Ok(())
    }

    fn check_host_space(&mut self) -> Result<()> {
        if let Some(free) = self.io.host_free_bytes()
            && free < 2 * 1024 * 1024 * 1024
        {
            return Err(self.fail(&format!(
                "the drive holding the macOS disk is almost full ({} MiB free); free some space and run `wsm install-os` again",
                free / (1024 * 1024)
            )));
        }
        Ok(())
    }

    // ------------------------------------------------------------------ install stages

    /// Boot the recovery image and take Terminal.
    pub fn stage_boot_recovery(&mut self) -> Result<()> {
        self.enter(SetupStage::BootingRecovery);
        // A VM left running by an earlier attempt may sit at a half-typed line: start clean.
        self.ensure_stopped(true)?;
        self.write_stick(None)?;
        self.io.start_vm()?;
        self.progress(0.3, "waiting for Recovery to start");
        if !self.wait_settled(600.0) {
            return Err(self.fail("macOS Recovery did not finish starting within 10 minutes"));
        }
        self.progress(0.6, "opening Terminal in Recovery");
        if !self.open_terminal() {
            return Err(self.fail("could not open Terminal in macOS Recovery"));
        }
        self.detect_stick();
        Ok(())
    }

    pub fn stage_prepare_disk(&mut self) -> Result<()> {
        self.enter(SetupStage::PreparingDisk);
        self.progress(
            0.1,
            format!("erasing the {} GiB disk as Macintosh HD", self.opts.disk_gb),
        );
        match self.run_step(
            Step::PrepDisk {
                disk_gb: self.opts.disk_gb,
                erase: self.state.erase_disk,
            },
            300.0,
        )? {
            Verdict::Green => {}
            v => return Err(self.fail(&format!("the disk could not be prepared ({v:?})"))),
        }
        self.progress(0.7, "checking Macintosh HD");
        match self.run_step(Step::PickTarget, 60.0)? {
            Verdict::Green => Ok(()),
            v => Err(self.fail(&format!("Macintosh HD is not mounted and writable ({v:?})"))),
        }
    }

    /// Start `startosinstall`; fall back to the installer window when Recovery has none.
    pub fn stage_start_installer(&mut self) -> Result<()> {
        self.enter(SetupStage::StartingInstaller);
        self.stage_full_installer();
        self.progress(
            0.2,
            "running Apple's installer (licence accepted in wsm install-os)",
        );
        let cmd = guest_shell::step_command(Step::StartInstall, self.on_stick).expect("start");
        for attempt in 0..3 {
            self.send_command(&cmd)?;
            // startosinstall restarts the VM when it succeeds and paints nothing; a garbled,
            // refused or failed line paints at once.
            let v = self.wait_verdict(45.0);
            self.log(&format!("  StartInstall verdict: {v:?}"));
            match v {
                Verdict::None | Verdict::Green => {
                    self.state.installer_launched = true;
                    self.state.erase_disk = false;
                    self.save();
                    return Ok(());
                }
                Verdict::Garbled if attempt < 2 => {
                    self.slow = if self.slow < 3 { 3 } else { 6 };
                    self.io.sleep(2.0);
                }
                Verdict::Garbled => {
                    return Err(self.fail("typing into Recovery kept arriving garbled"));
                }
                Verdict::Blue | Verdict::Red => {
                    if v == Verdict::Red
                        && let Some(damaged) = self.check_installer()
                    {
                        return Err(self.fail_damaged(damaged));
                    }
                    let why = if v == Verdict::Blue {
                        "this Recovery has no command-line installer (startosinstall)"
                    } else {
                        "startosinstall refused to install (see the log on the saved screen)"
                    };
                    let screen = self.save_screen("installer-error-screen");
                    self.log(&format!("  {why}; screen {screen:?}"));
                    return self.guided_installer(why);
                }
            }
        }
        unreachable!("the loop returns")
    }

    /// Copy Apple's full installer from the package disk (downloaded on the host by `wsm
    /// install-os`) to Macintosh HD, so `startosinstall` needs no download. Any failure leaves
    /// Recovery's own installer, which downloads macOS through the VM instead.
    fn stage_full_installer(&mut self) {
        let Some((_, bytes)) = wsm_core::setup_state::installer_link(&self.opts.data_dir) else {
            return;
        };
        self.progress(
            0.05,
            format!("copying Apple's installer ({:.1} GiB) from the host", bytes as f64 / (1u64 << 30) as f64),
        );
        match self.run_step(Step::StageInstaller { bytes }, 1800.0) {
            Ok(Verdict::Green) => self.log("  the full installer is on Macintosh HD; macOS needs no download"),
            Ok(v) => {
                let screen = self.save_screen("installer-copy-screen");
                self.log(&format!(
                    "  copying the full installer failed ({v:?}, screen {screen:?}); Recovery downloads macOS instead"
                ));
                if v == Verdict::Red
                    && let Some(damaged) = self.check_installer()
                {
                    self.leave_out_damaged(damaged);
                }
            }
            Err(e) => self.log(&format!("  copying the full installer failed ({e:#}); Recovery downloads macOS instead")),
        }
    }

    /// After a failure that a damaged package explains: check the one this install used, once per
    /// run. `None` when it is intact, was not used, or cannot be checked.
    fn check_installer(&mut self) -> Option<DamagedInstaller> {
        if self.installer_checked || self.state.guided_installer {
            return None;
        }
        let (pkg, _) = setup_state::installer_link(&self.opts.data_dir)?;
        let release = MacOsRelease::parse(&self.state.macos).ok()?;
        self.installer_checked = true;
        self.progress(0.0, "checking Apple's installer for damage");
        self.print_progress(true);
        let supplied = setup_state::installer_link_is_supplied(&self.opts.data_dir);
        match self.io.installer_damage(&pkg, release, supplied) {
            Ok(Some(damaged)) => {
                self.log(&format!("  {} is damaged: {}", pkg.display(), damaged.reason));
                Some(damaged)
            }
            Ok(None) => {
                self.log(&format!("  {} is intact", pkg.display()));
                None
            }
            Err(e) => {
                self.log(&format!("  could not check {}: {e:#}", pkg.display()));
                None
            }
        }
    }

    /// Stop an installation that used a damaged package. macOS holds a copy of it, so the next run
    /// starts over on an erased disk.
    fn fail_damaged(&mut self, damaged: DamagedInstaller) -> anyhow::Error {
        let screen = self.save_screen("failure-screen");
        // On Windows nobody can delete the package while QEMU has it open.
        if let Err(e) = self.io.stop_vm(true) {
            self.log(&format!("  could not stop the VM: {e:#}"));
        }
        let mut discarded = Ok(());
        if damaged.is_own() {
            for attempt in 0..5 {
                if attempt > 0 {
                    self.io.sleep(2.0);
                }
                discarded = damaged.discard();
                if discarded.is_ok() {
                    break;
                }
            }
        }
        self.forget_installer_link();
        self.state.installer_launched = false;
        self.state.erase_disk = true;
        self.fail_with(&crate::setup_text::damaged_installer(&damaged, discarded), screen)
    }

    /// Go on without a damaged package: Recovery downloads macOS.
    fn leave_out_damaged(&mut self, damaged: DamagedInstaller) {
        self.forget_installer_link();
        let text = if damaged.is_own() {
            format!(
                "Apple's installer in Orchard's cache is damaged ({}). Recovery downloads macOS instead, and the next install gets a new copy",
                damaged.path().display()
            )
        } else {
            crate::setup_text::damaged_installer(&damaged, Ok(()))
        };
        self.log(&format!("  {text}"));
        if self.opts.verbose {
            println!("{}", crate::setup_text::display(&text));
        }
        if damaged.is_own() {
            self.leftover = Some(damaged);
            self.discard_leftover();
        }
    }

    /// Delete a damaged download. On Windows that works only once the VM has stopped.
    fn discard_leftover(&mut self) {
        let Some(damaged) = self.leftover.take() else {
            return;
        };
        match damaged.discard() {
            Ok(()) => self.log(&format!("  deleted {}", damaged.path().display())),
            Err(e) => {
                self.log(&format!("  damaged installer not deleted: {e:#}"));
                self.leftover = Some(damaged);
            }
        }
    }

    fn forget_installer_link(&self) {
        if let Err(e) = setup_state::set_installer_link(&self.opts.data_dir, None, false) {
            self.log(&format!("  could not forget the installer: {e}"));
        }
    }

    /// Fallback: open the installer window and let the user click through it; everything
    /// after the install stays automatic.
    fn guided_installer(&mut self, why: &str) -> Result<()> {
        if !self.on_stick || self.run_step(Step::OpenInstaller, 60.0)? != Verdict::Green {
            return Err(self.fail(&format!(
                "{why}, and the installer window could not be opened. Run `wsm install-os --manual` to install by hand"
            )));
        }
        self.state.guided_installer = true;
        self.state.installer_launched = true;
        self.state.erase_disk = false;
        self.save();
        if self.opts.verbose {
            println!(
                "{}", tr!("\n{}.\nOrchard opened Apple's installer in a window. In it: Continue, Agree, choose \"Macintosh HD\" (already prepared), Continue.\nOrchard takes over again when macOS has installed.\n", crate::setup_text::display(why)));
        }
        self.io.show_screen();
        Ok(())
    }

    /// From the installer to macOS waiting at its first-run setup.
    /// `resumed`: the installer was started by an earlier run. `false` when macOS restarted into
    /// Recovery instead and the installation has to start over.
    pub fn stage_install_wait(&mut self, resumed: bool) -> Result<bool> {
        self.enter(SetupStage::Installing);
        let mut watch = if resumed {
            InstallWatch::resumed(InstallLimits::default())
        } else {
            InstallWatch::new(InstallLimits::default())
        };
        let start = self.io.now();
        loop {
            let t = (self.io.now() - start) as u64;
            self.check_host_space()?;
            // A control-plane failure is not evidence that the VM powered off.
            let running = self.io.vm_running()?;
            let disk = self.io.disk_bytes();
            if let Some(total) = running.then(|| self.io.written_bytes()).flatten() {
                watch.wrote(total);
            }
            let mut facts = if running { self.facts() } else { None };
            if let Some(f) = facts.as_mut().filter(|_| self.state.guided_installer) {
                // The user works in Recovery themselves: its window says nothing.
                f.recovery = false;
            }
            if watch.wake_due(t, facts.as_ref()) {
                let _ = self.io.wake();
            }
            match watch.observe(t, running, disk, facts.as_ref()) {
                InstallAction::Wait { fraction, detail } => self.progress(fraction, detail),
                InstallAction::StartVm => {
                    self.log("  the VM powered off during the install; starting it again");
                    self.state.vm_restarts += 1;
                    self.io.start_vm()?;
                }
                InstallAction::Finished(why) => {
                    self.log(&format!("  install finished: {why}"));
                    return Ok(true);
                }
                InstallAction::BackInRecovery => {
                    let screen = self.save_screen("back-in-recovery-screen");
                    self.log(&format!("  the installation stopped: macOS restarted into Recovery (screen {screen:?})"));
                    if let Some(damaged) = self.check_installer() {
                        return Err(self.fail_damaged(damaged));
                    }
                    return Ok(false);
                }
                InstallAction::Failed(why) => {
                    if why == INSTALLER_ERROR
                        && let Some(damaged) = self.check_installer()
                    {
                        return Err(self.fail_damaged(damaged));
                    }
                    return Err(self.fail(&why));
                }
            }
            self.io.sleep(if t < 180 { 5.0 } else { 10.0 });
        }
    }

    // ------------------------------------------------------------------ first boot

    /// Reboot into the installed disk's Recovery with the payload stick and set up the account
    /// offline.
    pub fn stage_first_boot_setup(&mut self, account: &AccountFile) -> Result<()> {
        self.enter(SetupStage::FirstBootSetup);
        // A running macOS that answers is shut down properly; Setup Assistant and Recovery
        // ignore the power button, so those are paused and QEMU quits.
        let answers = matches!(self.io.agent(), AgentObservation::Answering { .. });
        self.ensure_stopped(!answers)?;
        self.discard_leftover();
        let payload = FirstBootPayload {
            user: account.user.clone(),
            password: account.password.clone(),
            agent_token: self.opts.agent_token.clone(),
            bridge_port: self.opts.bridge_port,
            agent_binary: self.opts.agent_binary.clone(),
            wsmhost: self.opts.wsmhost.clone(),
            did_see_keys: wsm_integration::guest_settings::SETUP_ASSISTANT_DID_SEE_KEYS
                .split_whitespace()
                .map(str::to_string)
                .collect(),
        };
        self.write_stick(Some(&payload))?;
        self.state.account_user = Some(account.user.clone());
        self.save();
        let result = self.first_boot_setup_inner();
        // The stick holds the password: never leave it behind. On Windows a running QEMU
        // keeps the image open and it cannot be deleted (a failed repair left it), so a
        // failed setup stops the VM first; the failure screen is already saved.
        if result.is_err() && self.io.vm_running().unwrap_or(false) {
            let _ = self.io.stop_vm(true);
        }
        self.remove_stick();
        self.remove_recovery_boot();
        result
    }

    fn first_boot_setup_inner(&mut self) -> Result<()> {
        let mut ready = false;
        for attempt in 0..4 {
            self.state.recovery_attempts += 1;
            self.save();
            self.progress(
                0.1 + attempt as f32 * 0.1,
                format!(
                    "starting the installed disk's Recovery (attempt {})",
                    attempt + 1
                ),
            );
            // The recovery image the install used starts without any key. Without it (`wsm
            // repair` after it was deleted), or if it did not come up, use the installed disk's
            // own Recovery.
            let own_boot = attempt == 0 && self.write_recovery_boot();
            self.io.start_vm()?;
            if !own_boot {
                // OpenCore only notices Cmd+R while it is held: tap it for 25 s from power-on.
                let until = self.io.now() + 25.0;
                while self.io.now() < until {
                    let _ = self.io.chord(&["meta_l", "r"]);
                    self.io.sleep(0.08);
                }
            }
            if self.wait_settled(600.0) && self.open_terminal() && self.detect_stick() {
                ready = true;
                break;
            }
            self.log("  not in Recovery with the setup stick; restarting");
            self.io.stop_vm(true)?;
            self.remove_recovery_boot();
            self.io.sleep(3.0);
        }
        if !ready {
            return Err(self.fail(
                "could not start the installed disk's Recovery (Cmd+R) with the setup stick",
            ));
        }
        self.progress(
            0.6,
            "creating the account, skipping Setup Assistant, installing orchard-agent",
        );
        match self.run_step(Step::OfflineSetup, 300.0)? {
            Verdict::Green => {}
            v => return Err(self.fail(&format!("the first-boot setup script failed ({v:?})"))),
        }
        // Let the writes reach the disk, then pause the vCPUs and let QEMU quit: it closes the
        // qcow2 image cleanly (killing QEMU could lose what was just written).
        self.io.sleep(10.0);
        self.io.stop_vm(true)?;
        self.log("  first-boot setup written");
        Ok(())
    }

    /// First boot of the set-up system until the agent answers from the desktop.
    pub fn stage_first_sign_in(&mut self, user: &str) -> Result<bool> {
        self.enter(SetupStage::FirstSignIn);
        let expect_agent = self.opts.agent_binary.is_some();
        let limits = SignInLimits::default();
        let mut watch = SignInWatch::new(
            limits,
            user,
            expect_agent,
            self.state.cold_restart_done,
            self.state.welcome_restart_done,
            self.state.reskips,
        );
        if !self.io.vm_running()? {
            self.io.start_vm()?;
        }
        let start = self.io.now();
        loop {
            self.io.sleep(10.0);
            let t = (self.io.now() - start) as u64;
            let running = self.io.vm_running()?;
            let agent = if running && expect_agent {
                self.io.agent()
            } else {
                AgentObservation::NotAnswering
            };
            let facts = if running { self.facts() } else { None };
            let action = watch.observe(t, running, &agent, facts.as_ref());
            self.state.cold_restart_done = watch.cold_done();
            self.state.welcome_restart_done = watch.stuck_done();
            self.state.reskips = watch.reskips();
            match action {
                SignInAction::Wait(d) => {
                    let detail = match &agent {
                        AgentObservation::Answering { console_user, finder, setup_assistant } => format!(
                            "{d} ({} min), orchard-agent online, expected session={}, Finder={}, Setup Assistant={}",
                            t / 60, console_user.as_deref() == Some(user), finder, setup_assistant
                        ),
                        AgentObservation::NotAnswering if expect_agent => format!("{d}, awaiting orchard-agent"),
                        AgentObservation::NotAnswering => d,
                    };
                    self.progress((t as f32 / limits.budget_secs as f32).min(0.9), detail);
                }
                SignInAction::StartVm => {
                    self.log("  the VM powered off; starting it again");
                    self.io.start_vm()?;
                }
                SignInAction::ColdRestart(why) => {
                    self.log(&format!("  {why}"));
                    self.save();
                    self.io.stop_vm(true)?;
                    self.io.start_vm()?;
                }
                SignInAction::GracefulRestart(why) => {
                    self.log(&format!("  {why}"));
                    self.save();
                    self.io.stop_vm(false)?;
                    self.io.start_vm()?;
                }
                SignInAction::Reskip => {
                    self.log("  Setup Assistant is up; marking its screens as seen again");
                    if let Err(e) = self.io.reskip() {
                        self.log(&format!("  re-skip failed: {e:#}"));
                    }
                }
                SignInAction::Ready => {
                    self.log(&format!("  orchard-agent confirmed sign-in and Finder after {t} s"));
                    return Ok(true);
                }
                SignInAction::ReadyUnverified => return Ok(false),
                SignInAction::Failed(why) => return Err(self.fail(&why)),
            }
        }
    }

    pub fn finish(&mut self) {
        self.remove_stick();
        self.remove_recovery_boot();
        self.enter(SetupStage::Ready);
    }

    /// Erase what an earlier installation left on the disk, from a boot disk that can only start the
    /// recovery image. Otherwise OpenCore may start the half-installed macOS instead. The boot disk
    /// is gone again before the next installation, whose restarts have to reach the macOS disk.
    fn erase_broken_install(&mut self) -> Result<()> {
        if self.io.disk_bytes() < 2 * 1024 * 1024 * 1024 || !self.write_recovery_boot() {
            return Ok(());
        }
        self.log("  erasing what an earlier installation left on the disk");
        let mut result = self.stage_boot_recovery().and_then(|()| self.stage_prepare_disk());
        if result.is_ok() || self.io.vm_running().unwrap_or(false) {
            result = result.and(self.io.stop_vm(true));
        }
        self.remove_recovery_boot();
        result
    }

    /// Run the stages from `self.state.resume_stage()` to the end. Returns whether the agent
    /// confirmed the sign-in.
    pub fn run(&mut self, from: SetupStage) -> Result<bool> {
        let account = load_or_create_account(&self.opts.data_dir)?;
        let mut from = from;
        let mut installs = 1;
        loop {
            if from <= SetupStage::StartingInstaller {
                self.erase_broken_install()?;
                self.stage_boot_recovery()?;
                self.stage_prepare_disk()?;
                self.stage_start_installer()?;
            }
            if from > SetupStage::Installing {
                break;
            }
            if !self.io.vm_running()? {
                self.io.start_vm()?;
            }
            if self.stage_install_wait(from == SetupStage::Installing)? {
                break;
            }
            // Nobody has used this disk yet, so it is erased and installed again.
            self.state.installer_launched = false;
            if installs == MAX_INSTALLS {
                return Err(self.fail("macOS kept restarting into Recovery instead of installing"));
            }
            installs += 1;
            self.log(&format!("  starting the installation again ({installs} of {MAX_INSTALLS})"));
            from = SetupStage::BootingRecovery;
        }
        if from <= SetupStage::FirstBootSetup {
            self.stage_first_boot_setup(&account)?;
        }
        let verified = self.stage_first_sign_in(&account.user)?;
        self.finish();
        Ok(verified)
    }
}

/// The real VM: wsmd for start/stop/state, QMP for the keyboard, VNC for the screen, the
/// agent for the session.
pub struct LiveGuest {
    config: wsm_core::WsmConfig,
    rt: tokio::runtime::Handle,
    qmp: Option<wsm_hypervisor::BlockingQmp>,
    agent: wsm_integration::agent::AgentClient,
    started: std::time::Instant,
    /// Spawns `wsm view` for the guided fallback.
    exe: Option<PathBuf>,
    /// This instance's `wsm.toml`, so `wsm view` opens this instance's screen.
    config_path: PathBuf,
}

impl LiveGuest {
    pub fn new(
        config: wsm_core::WsmConfig,
        config_path: &Path,
        rt: tokio::runtime::Handle,
        agent_token: String,
    ) -> Self {
        let agent = wsm_integration::agent::AgentClient::with_token(
            config.daemon.guest_agent_addr.clone(),
            Some(agent_token),
        );
        Self {
            config,
            rt,
            qmp: None,
            agent,
            started: std::time::Instant::now(),
            exe: std::env::current_exe().ok(),
            config_path: config_path.to_path_buf(),
        }
    }

    fn daemon(&self, req: wsm_daemon::DaemonRequest) -> Result<wsm_daemon::DaemonResponse> {
        let addr = self.config.daemon.control_addr.clone();
        self.rt
            .block_on(async move { wsm_daemon::send_daemon_request(&addr, &req).await })
    }

    /// QMP connection, reconnected after the VM restarted. Native socket first, then (on
    /// Windows) the WSL one, as in `wsm login`.
    fn qmp(&mut self) -> Result<&mut wsm_hypervisor::BlockingQmp> {
        if self.qmp.is_none() {
            let mut eps = vec![self.config.daemon.qmp_endpoint(false)];
            if cfg!(windows) && !matches!(eps[0], wsm_core::QmpEndpoint::Tcp(_)) {
                eps.push(self.config.daemon.qmp_endpoint(true));
            }
            let mut last = String::new();
            for ep in &eps {
                match wsm_hypervisor::BlockingQmp::connect(ep) {
                    Ok(c) => {
                        self.qmp = Some(c);
                        break;
                    }
                    Err(e) => last = format!("{ep:?}: {e}"),
                }
            }
            if self.qmp.is_none() {
                bail!("{}", tr!("cannot reach the QEMU control socket ({})", last));
            }
        }
        Ok(self.qmp.as_mut().expect("connected"))
    }

    /// Run `f` on the QMP connection; a broken connection is dropped and tried once more.
    fn with_qmp<T>(
        &mut self,
        mut f: impl FnMut(&mut wsm_hypervisor::BlockingQmp) -> Result<T, wsm_hypervisor::QmpError>,
    ) -> Result<T> {
        for attempt in 0..2 {
            let r = f(self.qmp()?);
            match r {
                Ok(v) => return Ok(v),
                Err(_) if attempt == 0 => self.qmp = None,
                Err(e) => return Err(e.into()),
            }
        }
        unreachable!()
    }
}

impl GuestIo for LiveGuest {
    fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }
    fn sleep(&mut self, secs: f64) {
        std::thread::sleep(std::time::Duration::from_secs_f64(secs.max(0.0)));
    }
    fn vm_running(&mut self) -> Result<bool> {
        match self.daemon(wsm_daemon::DaemonRequest::Status)? {
            wsm_daemon::DaemonResponse::Status(st) => Ok(matches!(
                st.state,
                wsm_hypervisor::VmState::Running
                    | wsm_hypervisor::VmState::Starting
                    | wsm_hypervisor::VmState::Paused
            )),
            other => bail!("{}", tr!("unexpected wsmd answer: {}", format_args!("{:?}", other))),
        }
    }
    fn start_vm(&mut self) -> Result<()> {
        self.qmp = None;
        match self.daemon(wsm_daemon::DaemonRequest::StartVm { gui: false })? {
            wsm_daemon::DaemonResponse::Error { message } => {
                bail!("{}", tr!("could not start the VM: {}", message))
            }
            _ => Ok(()),
        }
    }
    fn stop_vm(&mut self, quit: bool) -> Result<()> {
        self.qmp = None;
        match self.daemon(wsm_daemon::DaemonRequest::StopVm { force: quit, reads_cut_off: true })? {
            wsm_daemon::DaemonResponse::Error { message } => {
                bail!("{}", tr!("could not stop the VM: {}", message))
            }
            _ => Ok(()),
        }
    }
    fn frame(&mut self) -> Option<Frame> {
        let session = crate::rfb::connect(
            &self.config.daemon.vnc_addr,
            &crate::rfb::RfbOptions {
                auto_request: false,
                ..crate::rfb::RfbOptions::loopback()
            },
        )
        .ok()?;
        let fb = session
            .capture_frame(std::time::Duration::from_secs(10))
            .ok()?;
        Some(Frame::from_xrgb(fb.width, fb.height, &fb.pixels))
    }
    fn type_text(&mut self, text: &str, slow: u32) -> Result<()> {
        let pace = wsm_hypervisor::keys::TypingPace::default().slower(slow);
        // Typed in short pieces so a reconnect never retypes more than a few characters.
        for piece in text.as_bytes().chunks(64) {
            let piece = std::str::from_utf8(piece).expect("typed text is ASCII");
            self.with_qmp(|q| q.type_text(piece, pace))?;
        }
        Ok(())
    }
    fn chord(&mut self, keys: &[&str]) -> Result<()> {
        self.with_qmp(|q| q.key_chord(keys, std::time::Duration::from_millis(60)))
    }
    fn click(&mut self, fx: f64, fy: f64) -> Result<()> {
        self.with_qmp(|q| q.click(fx, fy))
    }
    fn wake(&mut self) -> Result<()> {
        self.with_qmp(|q| {
            q.pointer_move(0.03, 0.03)?;
            q.key_chord(&["shift"], std::time::Duration::from_millis(40))
        })
    }
    fn disk_bytes(&mut self) -> u64 {
        std::fs::metadata(&self.config.vm.disk_image)
            .map(|m| m.len())
            .unwrap_or(0)
    }
    fn written_bytes(&mut self) -> Option<u64> {
        let stats = self.with_qmp(|q| q.execute("query-blockstats", None)).ok()?;
        macos_disk_written(&stats)
    }
    fn host_free_bytes(&mut self) -> Option<u64> {
        let dir = self.config.vm.disk_image.parent()?.to_path_buf();
        wsm_core::preflight::volume_for(&dir).map(|(_, free)| free)
    }
    fn agent(&mut self) -> AgentObservation {
        match self
            .agent
            .exec_shell(SESSION_PROBE, std::time::Duration::from_secs(10))
        {
            Ok(r) if !r.timed_out => parse_session_probe(&r.stdout),
            _ => AgentObservation::NotAnswering,
        }
    }
    fn reskip(&mut self) -> Result<()> {
        // Forget the build the profile was applied for so the skip keys are written again,
        // then end the Setup Assistant that came back.
        let _ = self.agent.exec_shell(
            "rm -f \"$HOME/Library/Application Support/Orchard/setup-assistant-build\"",
            std::time::Duration::from_secs(10),
        );
        wsm_integration::guest_settings::apply_guest_profile(&self.agent, false, None)?;
        let _ = self.agent.exec_shell(
            "sudo -n killall 'Setup Assistant' 2>/dev/null; true",
            std::time::Duration::from_secs(15),
        );
        Ok(())
    }
    fn show_screen(&mut self) {
        if let Some(exe) = &self.exe {
            let _ = std::process::Command::new(exe)
                .arg("--config")
                .arg(&self.config_path)
                .args(["view", "--no-wait"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    }
    fn installer_damage(&mut self, pkg: &Path, release: MacOsRelease, supplied: bool) -> Result<Option<DamagedInstaller>> {
        let cache = crate::installer_cache_dir();
        self.rt.block_on(apple_installer::find_damage(pkg, release, &cache, supplied))
    }
}

/// Bytes written to the macOS disk in QEMU's `query-blockstats` answer.
fn macos_disk_written(stats: &serde_json::Value) -> Option<u64> {
    let disk = stats.as_array()?.iter().find(|d| d["device"] == "MacHDD")?;
    disk["stats"]["wr_bytes"].as_u64()
}

/// `YYYY-MM-DD HH:MM:SS UTC` for the log.
pub fn utc_stamp(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let secs = unix % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// Parse the agent's answer to [`SESSION_PROBE`].
pub fn parse_session_probe(stdout: &str) -> AgentObservation {
    let mut user = None;
    let (mut finder, mut sa) = (false, false);
    for line in stdout.lines().map(str::trim) {
        if let Some(u) = line.strip_prefix("USER ") {
            user = Some(u.to_string()).filter(|u| !u.is_empty() && u != "root");
        } else if line == "FINDER" {
            finder = true;
        } else if line == "SETUPASSISTANT" {
            sa = true;
        }
    }
    AgentObservation::Answering {
        console_user: user,
        finder,
        setup_assistant: sa,
    }
}

/// Asked through orchard-agent: who owns the console, is Finder up, is Setup Assistant up.
pub const SESSION_PROBE: &str = "echo \"USER $(stat -f %Su /dev/console)\"; \
pgrep -x Finder >/dev/null && echo FINDER; \
pgrep -f 'Setup Assistant.app/' >/dev/null && echo SETUPASSISTANT; true";

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use wsm_core::setup_state::SetupMode;
    use wsm_integration::provision::screen::Card;

    const GIB: u64 = 1024 * 1024 * 1024;

    /// What the fake VM is showing.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Show {
        Off,
        Booting,
        Recovery,
        Terminal,
        Verdict([u8; 3]),
        Installing,
        Dark,
        SetupCard,
        Desktop,
        /// Recovery's main window, after a restart that broke the installation off.
        RecoveryWindow,
    }

    fn render(show: Show) -> Frame {
        let (w, h) = (640u32, 400u32);
        match show {
            Show::Off | Show::Dark | Show::Booting => Frame::solid(w, h, [0, 0, 0]),
            Show::Recovery | Show::Desktop => {
                // A drawn interface: many colours.
                let mut f = Frame::solid(w, h, [120, 120, 120]);
                for i in 0..40u32 {
                    f.fill(i * 15, 0, 15, 20, [(i * 6) as u8, 80, (255 - i * 6) as u8]);
                }
                if show == Show::Desktop {
                    f.fill(0, 350, w, 50, [40, 40, 90]);
                }
                f
            }
            Show::RecoveryWindow => {
                let mut f = Frame::solid(1280, 800, [23, 23, 23]);
                wsm_integration::provision::screen::draw_recovery_window(&mut f, 1, 193, 4);
                f
            }
            Show::Terminal | Show::Installing => {
                let mut f = render(Show::Recovery);
                f.fill(100, 75, 400, 250, [38, 44, 56]);
                f
            }
            Show::Verdict(c) => {
                let mut f = render(Show::Terminal);
                f.fill(103, 88, 394, 235, c);
                f
            }
            Show::SetupCard => {
                let mut f = Frame::solid(w, h, [40, 60, 90]);
                let c = Card {
                    x: 160,
                    y: 80,
                    width: 320,
                    height: 240,
                };
                f.fill(c.x, c.y, c.width, c.height, [250, 250, 250]);
                f
            }
        }
    }

    const GREEN: [u8; 3] = [0, 187, 0];
    const RED: [u8; 3] = [194, 54, 33];
    const MAGENTA: [u8; 3] = [187, 0, 187];
    const BLUE: [u8; 3] = [0, 0, 187];

    /// Scripted fake VM: a clock, a screen, a disk and an agent that react to what the driver
    /// does, plus a record of everything typed.
    struct Fake {
        t: f64,
        running: bool,
        lose_status_at: Option<f64>,
        show: Show,
        ready_at: Option<f64>,
        disk: u64,
        installing_since: Option<f64>,
        install_secs: f64,
        /// How many installations end in Recovery half way.
        broken_installs: u32,
        in_installed_recovery: bool,
        after_install: bool,
        typed: Vec<(String, u32)>,
        /// Verdicts for successive commands that contain the key.
        replies: Vec<(&'static str, VecDeque<[u8; 3]>)>,
        agent_up_at: Option<f64>,
        boots: u32,
        stops: Vec<bool>,
        cmd_r: bool,
        cmd_r_taps: u32,
        /// The boot disk that starts the recovery image, used when this file exists.
        recovery_boot: PathBuf,
        /// The recovery image does not come up from that boot disk.
        recovery_boot_broken: bool,
        shown: bool,
        has_startosinstall: bool,
        /// Colour that `startosinstall` paints at once, or after this many seconds.
        start_fails: Option<f64>,
        /// The cache folder and Apple's integrity data for `installer_damage`. `None`: offline.
        integrity: Option<(PathBuf, wsm_integration::apple_recovery::Chunklist)>,
        damage_checks: u32,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                t: 0.0,
                running: false,
                lose_status_at: None,
                show: Show::Off,
                ready_at: None,
                disk: 200 * 1024 * 1024,
                installing_since: None,
                install_secs: 3600.0,
                broken_installs: 0,
                in_installed_recovery: false,
                after_install: false,
                typed: Vec::new(),
                replies: Vec::new(),
                agent_up_at: None,
                boots: 0,
                stops: Vec::new(),
                cmd_r: false,
                cmd_r_taps: 0,
                recovery_boot: PathBuf::new(),
                recovery_boot_broken: false,
                shown: false,
                has_startosinstall: true,
                start_fails: None,
                integrity: None,
                damage_checks: 0,
            }
        }
        fn reply(mut self, key: &'static str, colours: &[[u8; 3]]) -> Self {
            self.replies.push((key, colours.iter().copied().collect()));
            self
        }
        fn tick(&mut self) {
            if !self.running {
                self.show = Show::Off;
                return;
            }
            if self.show == Show::Booting && self.ready_at.is_some_and(|r| self.t >= r) {
                self.ready_at = None;
                self.show = if self.after_install && !self.cmd_r {
                    if self.agent_up_at.is_some() {
                        Show::Desktop
                    } else {
                        Show::SetupCard
                    }
                } else {
                    Show::Recovery
                };
                self.in_installed_recovery = self.after_install && self.cmd_r;
            }
            if let (Some(s), Some(after)) = (self.installing_since, self.start_fails)
                && self.t - s >= after
            {
                self.installing_since = None;
                self.show = Show::Verdict(RED);
            }
            if let Some(s) = self.installing_since {
                let p = ((self.t - s) / self.install_secs).min(1.0);
                self.disk = 2 * GIB + (p * 30.0 * GIB as f64) as u64;
                self.show = if p < 0.5 {
                    Show::Installing
                } else if p < 0.7 {
                    Show::Dark
                } else {
                    Show::SetupCard
                };
                if p >= 1.0 {
                    self.after_install = true;
                }
                if p >= 0.3 && self.broken_installs > 0 {
                    self.broken_installs -= 1;
                    self.installing_since = None;
                    self.show = Show::RecoveryWindow;
                }
            }
        }
    }

    impl GuestIo for &mut Fake {
        fn now(&self) -> f64 {
            self.t
        }
        fn sleep(&mut self, secs: f64) {
            self.t += secs;
            self.tick();
        }
        fn vm_running(&mut self) -> Result<bool> {
            if self.lose_status_at.is_some_and(|t| self.t >= t) {
                bail!("status unavailable");
            }
            Ok(self.running)
        }
        fn start_vm(&mut self) -> Result<()> {
            self.running = true;
            self.boots += 1;
            self.cmd_r = self.recovery_boot.is_file() && !self.recovery_boot_broken;
            self.show = Show::Booting;
            self.ready_at = Some(self.t + 40.0);
            if self.installing_since.is_some() {
                self.installing_since = None;
            }
            Ok(())
        }
        fn stop_vm(&mut self, quit: bool) -> Result<()> {
            self.running = false;
            self.stops.push(quit);
            self.show = Show::Off;
            Ok(())
        }
        fn frame(&mut self) -> Option<Frame> {
            self.running.then(|| render(self.show))
        }
        fn type_text(&mut self, text: &str, slow: u32) -> Result<()> {
            self.typed.push((text.to_string(), slow));
            self.t += text.len() as f64 * 0.03 * slow as f64;
            if text.contains("unset ORAN") {
                self.show = Show::Terminal;
                return Ok(());
            }
            if text.contains("orchard_start_install") || text.contains("--agreetolicense") {
                assert!(!self.recovery_boot.is_file(), "the installer's restarts would end in Recovery");
                if !self.has_startosinstall {
                    self.show = Show::Verdict(BLUE);
                    return Ok(());
                }
                self.show = Show::Installing;
                self.installing_since = Some(self.t);
                self.tick();
                return Ok(());
            }
            for (key, q) in &mut self.replies {
                if text.contains(*key)
                    && let Some(c) = q.pop_front()
                {
                    self.show = Show::Verdict(c);
                    return Ok(());
                }
            }
            if text.contains("orchard_offline_setup") {
                assert!(
                    self.in_installed_recovery,
                    "offline setup typed outside the installed Recovery"
                );
                self.agent_up_at = Some(f64::INFINITY);
            }
            self.show = Show::Verdict(GREEN);
            Ok(())
        }
        fn chord(&mut self, keys: &[&str]) -> Result<()> {
            if keys == ["meta_l", "r"] {
                self.cmd_r_taps += 1;
                if self.show == Show::Booting {
                    self.cmd_r = true;
                }
            }
            if keys == ["shift", "meta_l", "t"] && self.show == Show::Recovery {
                self.show = Show::Terminal;
            }
            Ok(())
        }
        fn click(&mut self, _: f64, _: f64) -> Result<()> {
            Ok(())
        }
        fn wake(&mut self) -> Result<()> {
            Ok(())
        }
        fn disk_bytes(&mut self) -> u64 {
            self.disk
        }
        fn written_bytes(&mut self) -> Option<u64> {
            Some(self.disk)
        }
        fn host_free_bytes(&mut self) -> Option<u64> {
            Some(500 * GIB)
        }
        fn agent(&mut self) -> AgentObservation {
            if self.running && self.show == Show::Desktop {
                if self.agent_up_at.is_some_and(|a| a.is_infinite()) {
                    self.agent_up_at = Some(self.t + 60.0);
                }
                if self.agent_up_at.is_some_and(|a| self.t >= a) {
                    return AgentObservation::Answering {
                        console_user: Some("orchard".into()),
                        finder: true,
                        setup_assistant: false,
                    };
                }
            }
            AgentObservation::NotAnswering
        }
        fn reskip(&mut self) -> Result<()> {
            Ok(())
        }
        fn show_screen(&mut self) {
            self.shown = true;
        }
        fn installer_damage(&mut self, pkg: &Path, _: MacOsRelease, supplied: bool) -> Result<Option<DamagedInstaller>> {
            self.damage_checks += 1;
            let Some((cache, list)) = &self.integrity else { bail!("offline") };
            apple_installer::compare(pkg, std::slice::from_ref(list), cache, supplied)
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wsm-prov-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn opts(dir: &Path, agent: bool) -> ProvisionOptions {
        ProvisionOptions {
            data_dir: dir.to_path_buf(),
            disk_gb: 80,
            agent_token: "tok".into(),
            bridge_port: 47905,
            agent_binary: agent.then(|| vec![0xCF, 0xFA, 0xED, 0xFE, 7, 0, 0, 1]),
            recovery_boot: None,
            wsmhost: b"py".to_vec(),
            verbose: false,
        }
    }

    fn state() -> SetupState {
        SetupState::new(SetupMode::Automatic, "sequoia", 80, setup_state::unix_now())
    }

    #[test]
    fn lost_status_during_sign_in_does_not_restart_the_vm() {
        let dir = tmp("sign-in-status");
        let mut fake = Fake::new();
        fake.running = true;
        fake.lose_status_at = Some(10.0);
        let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
        let err = p.stage_first_sign_in("orchard").unwrap_err();
        assert_eq!(err.to_string(), "status unavailable");
        assert_eq!(fake.boots, 0);
        assert!(fake.stops.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn first_sign_in_reports_a_delayed_agent_without_restarting() {
        let dir = tmp("sign-in-delay");
        let mut fake = Fake::new();
        fake.running = true;
        fake.show = Show::Desktop;
        fake.agent_up_at = Some(190.0);
        let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
        assert!(p.stage_first_sign_in("orchard").unwrap());
        let log = std::fs::read_to_string(setup_state::provision_log_path(&dir)).unwrap();
        assert!(log.contains("3 min") && log.contains("awaiting orchard-agent"), "{log}");
        assert!(log.contains("confirmed sign-in and Finder after 190 s"), "{log}");
        assert_eq!(fake.boots, 0);
        assert!(fake.stops.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_what_qemu_wrote_to_the_macos_disk() {
        let stats = serde_json::json!([
            {"device": "OpenCoreBoot", "stats": {"wr_bytes": 1}},
            {"device": "MacHDD", "stats": {"wr_bytes": 4096, "rd_bytes": 7}},
        ]);
        assert_eq!(macos_disk_written(&stats), Some(4096));
        assert_eq!(macos_disk_written(&serde_json::json!([])), None);
    }

    #[test]
    fn full_unattended_run_reaches_ready() {
        let dir = tmp("full");
        let mut fake = Fake::new();
        let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
        let verified = p.run(SetupStage::Preparing).unwrap();
        assert!(verified);
        assert_eq!(p.state.stage, SetupStage::Ready);
        assert!(p.state.installer_launched);
        assert_eq!(p.state.account_user.as_deref(), Some("orchard"));
        // Persisted, the stick (with the password) is gone, the account file exists.
        let saved = setup_state::load(&dir).unwrap().unwrap();
        assert!(saved.is_ready());
        assert!(!setup_state::setup_stick_path(&dir).exists());
        let acc = load_or_create_account(&dir).unwrap();
        assert_eq!(acc.user, "orchard");
        let log = std::fs::read_to_string(setup_state::provision_log_path(&dir)).unwrap();
        assert!(
            log.contains("[Installing]") && log.contains("install finished"),
            "{log}"
        );
        drop(p);
        // The stops after the install were clean QEMU quits, and no secret was ever typed.
        assert!(fake.stops.iter().all(|q| *q));
        assert!(fake.typed.iter().all(|(t, _)| !t.contains(&acc.password)));
        assert!(
            fake.typed
                .iter()
                .any(|(t, _)| t.contains("orchard_prep_disk 80"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn installation_that_ends_in_recovery_is_started_again() {
        let installs = |fake: &Fake| fake.typed.iter().filter(|(t, _)| t.contains("orchard_prep_disk 80")).count();
        let (dir, mut fake, o) = with_recovery_image("back-in-recovery-image");
        (fake.disk, fake.after_install, fake.running) = (200 * 1024 * 1024, false, false);
        fake.broken_installs = 2;
        let mut p = Provisioner::new(&mut fake, state(), o);
        assert!(p.run(SetupStage::Preparing).unwrap());
        drop(p);
        // Each retry erases the disk once more, from the boot disk for Recovery alone.
        assert_eq!(installs(&fake), 5);
        assert!(!fake.recovery_boot.exists());
        let _ = std::fs::remove_dir_all(&dir);

        // Without that boot disk.
        let dir = tmp("back-in-recovery");
        let mut fake = Fake::new();
        fake.broken_installs = 2;
        let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
        assert!(p.run(SetupStage::Preparing).unwrap());
        assert_eq!(p.state.stage, SetupStage::Ready);
        drop(p);
        assert_eq!(installs(&fake), 3);

        let mut fake = Fake::new();
        fake.broken_installs = 9;
        let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
        let err = p.run(SetupStage::Preparing).unwrap_err();
        assert!(err.to_string().contains("restarting into Recovery"), "{err}");
        assert!(!p.state.installer_launched, "the next run must not wait for this installation");
        drop(p);
        assert_eq!(installs(&fake), 3);
        // Found by the 2 minute rule, not by the 4 hour limit.
        assert!(fake.t < 3.0 * 2400.0, "{}", fake.t);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn garbled_line_is_typed_again_slower() {
        let dir = tmp("garbled");
        let mut fake = Fake::new().reply("orchard_pick_target", &[MAGENTA, MAGENTA, GREEN]);
        fake.running = true;
        fake.show = Show::Terminal;
        let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
        p.on_stick = true;
        assert_eq!(p.run_step(Step::PickTarget, 30.0).unwrap(), Verdict::Green);
        drop(p);
        let slows: Vec<u32> = fake
            .typed
            .iter()
            .filter(|(t, _)| t.contains("orchard_pick_target"))
            .map(|(_, s)| *s)
            .collect();
        assert_eq!(slows, vec![1, 3, 6]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_step_records_error_and_screen() {
        let dir = tmp("red");
        let mut fake = Fake::new().reply("orchard_prep_disk", &[RED]);
        fake.running = true;
        fake.show = Show::Terminal;
        let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
        p.on_stick = true;
        let err = p.stage_prepare_disk().unwrap_err().to_string();
        assert!(err.contains(&crate::setup_text::display("the disk could not be prepared (Red)")), "{err}");
        assert!(err.contains("wsm install-os --manual"));
        let saved = setup_state::load(&dir).unwrap().unwrap();
        assert_eq!(saved.stage, SetupStage::PreparingDisk);
        assert_eq!(saved.error.as_deref(), Some("the disk could not be prepared (Red)"));
        let png = saved.error_screen.unwrap();
        assert!(std::fs::read(png).unwrap().starts_with(b"\x89PNG"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cached_installer_is_copied_before_startosinstall() {
        let dir = tmp("cached-installer");
        let pkg = dir.join("InstallAssistant.pkg");
        std::fs::write(&pkg, b"pkg-bytes").unwrap();
        setup_state::set_installer_link(&dir, Some((&pkg, 9)), false).unwrap();
        let mut fake = Fake::new();
        let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
        p.run(SetupStage::Preparing).unwrap();
        let typed: Vec<&str> = fake.typed.iter().map(|(t, _)| t.as_str()).collect();
        let stage = typed.iter().position(|t| t.contains("orchard_stage_installer 9")).expect("staged");
        let start = typed.iter().position(|t| t.contains("orchard_start_install")).expect("started");
        assert!(stage < start);
    }

    #[test]
    fn failed_installer_copy_falls_back_to_recovery_download() {
        let dir = tmp("cached-installer-fails");
        let pkg = dir.join("InstallAssistant.pkg");
        std::fs::write(&pkg, b"pkg-bytes").unwrap();
        setup_state::set_installer_link(&dir, Some((&pkg, 9)), false).unwrap();
        let mut fake = Fake::new().reply("orchard_stage_installer", &[RED]);
        let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
        p.run(SetupStage::Preparing).unwrap();
        assert!(fake.typed.iter().any(|(t, _)| t.contains("orchard_start_install")));
        // Without a link nothing is staged.
        let dir = tmp("no-cached-installer");
        let mut fake = Fake::new();
        Provisioner::new(&mut fake, state(), opts(&dir, true)).run(SetupStage::Preparing).unwrap();
        assert!(!fake.typed.iter().any(|(t, _)| t.contains("orchard_stage_installer")));
    }

    const PKG: &[u8] = b"pkg-bytes";

    /// An install that uses Orchard's own download, which holds `content` where Apple published
    /// [`PKG`]. Returns the instance's folder, the package and the fake VM.
    fn with_download(name: &str, content: &[u8]) -> (PathBuf, PathBuf, Fake) {
        use sha2::{Digest, Sha256};
        let dir = tmp(name);
        let cache = dir.join("macos-installers");
        std::fs::create_dir_all(&cache).unwrap();
        let installer = apple_installer::FullInstaller {
            product_id: "1".into(),
            version: "15.8.3".into(),
            build: "24H241".into(),
            url: String::new(),
            size: PKG.len() as u64,
            integrity_url: String::new(),
            post_date: String::new(),
        };
        let pkg = cache.join(installer.file_name());
        std::fs::write(&pkg, content).unwrap();
        let meta = apple_installer::CachedInstaller { release: MacOsRelease::Sequoia, installer };
        std::fs::write(pkg.with_extension("json"), serde_json::to_vec(&meta).unwrap()).unwrap();
        setup_state::set_installer_link(&dir, Some((&pkg, PKG.len() as u64)), false).unwrap();
        // Apple's integrity data, with one chunk.
        let mut raw = b"CNKL".to_vec();
        raw.extend_from_slice(&36u32.to_le_bytes());
        raw.extend_from_slice(&[1, 1, 2, 0]);
        for n in [1u64, 36, 72] {
            raw.extend_from_slice(&n.to_le_bytes());
        }
        raw.extend_from_slice(&(PKG.len() as u32).to_le_bytes());
        raw.extend_from_slice(&Sha256::digest(PKG));
        let digest = Sha256::digest(&raw);
        raw.extend_from_slice(&digest);
        let mut fake = Fake::new();
        fake.integrity = Some((cache, wsm_integration::apple_recovery::Chunklist::parse(&raw).unwrap()));
        (dir, pkg, fake)
    }

    #[test]
    fn a_damaged_download_is_deleted_and_the_next_run_starts_over() {
        // `startosinstall` refuses it at once, or only after it has read the image.
        for after in [0.0, 300.0] {
            let (dir, pkg, mut fake) = with_download("damaged-own", b"pkg-bytez");
            fake.start_fails = Some(after);
            let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
            let err = p.run(SetupStage::Preparing).unwrap_err().to_string();
            drop(p);
            let saved = setup_state::load(&dir).unwrap().unwrap();
            let why = saved.error.clone().unwrap();
            assert!(why.contains("was damaged and has been deleted"), "{why}");
            assert!(err.contains(&crate::setup_text::display(&why)), "{err}");
            assert!(saved.error_screen.as_ref().is_some_and(|s| s.is_file()));
            assert!(!pkg.exists() && !pkg.with_extension("json").exists());
            assert!(!fake.running && !fake.shown, "nobody has to click through an installer");
            assert_eq!(fake.damage_checks, 1);

            // The next run downloads a new one, and erases the disk with the damaged copy.
            assert_eq!(saved.resume_stage(), SetupStage::BootingRecovery);
            assert!(saved.erase_disk && !saved.installer_launched);
            fake.start_fails = None;
            fake.typed.clear();
            let mut p = Provisioner::new(&mut fake, saved.clone(), opts(&dir, true));
            assert!(p.run(saved.resume_stage()).unwrap());
            assert!(!p.state.erase_disk);
            drop(p);
            let prepared: Vec<_> = fake.typed.iter().filter(|(t, _)| t.contains("orchard_prep_disk")).collect();
            assert!(prepared.len() == 1 && prepared[0].0.contains("orchard_prep_disk 80 erase"), "{prepared:?}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_damaged_installer_of_the_users_is_kept() {
        let (dir, pkg, mut fake) = with_download("damaged-user", b"pkg-bytez");
        setup_state::set_installer_link(&dir, Some((&pkg, PKG.len() as u64)), true).unwrap();
        fake.start_fails = Some(0.0);
        let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
        p.run(SetupStage::Preparing).unwrap_err();
        drop(p);
        let why = setup_state::load(&dir).unwrap().unwrap().error.unwrap();
        assert!(why.starts_with("your own installer ") && why.contains(&pkg.display().to_string()), "{why}");
        assert_eq!(std::fs::read(&pkg).unwrap(), b"pkg-bytez");
        assert!(pkg.with_extension("json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_intact_or_unchecked_installer_changes_nothing() {
        for offline in [false, true] {
            let (dir, pkg, mut fake) = with_download("intact", PKG);
            if offline {
                std::fs::write(&pkg, b"pkg-bytez").unwrap();
                fake.integrity = None;
            }
            fake.start_fails = Some(0.0);
            fake.running = true;
            fake.show = Show::Terminal;
            let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
            p.on_stick = true;
            // As before: the user clicks through Recovery's own installer.
            p.stage_start_installer().unwrap();
            assert!(p.state.guided_installer && !p.state.erase_disk);
            assert!(p.check_installer().is_none());
            drop(p);
            assert!(fake.shown && fake.running && pkg.exists());
            assert_eq!(fake.damage_checks, 1, "15 GB are read once, and only after the failure");
            let _ = std::fs::remove_dir_all(&dir);
        }
        // A successful install never checks it.
        let (dir, _, mut fake) = with_download("unchecked", b"pkg-bytez");
        Provisioner::new(&mut fake, state(), opts(&dir, true)).run(SetupStage::Preparing).unwrap();
        assert_eq!(fake.damage_checks, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_copy_of_a_damaged_download_goes_on_without_it() {
        for supplied in [false, true] {
            let (dir, pkg, fake) = with_download("damaged-copy", b"pkg-bytez");
            setup_state::set_installer_link(&dir, Some((&pkg, PKG.len() as u64)), supplied).unwrap();
            let mut fake = fake.reply("orchard_stage_installer", &[RED]);
            let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
            assert!(p.run(SetupStage::Preparing).unwrap());
            drop(p);
            assert_eq!(pkg.exists(), supplied);
            assert!(setup_state::installer_link(&dir).is_none());
            let log = std::fs::read_to_string(setup_state::provision_log_path(&dir)).unwrap();
            assert!(log.contains(if supplied { "your own installer" } else { "Recovery downloads macOS instead, and" }), "{log}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_return_to_recovery_checks_the_installer() {
        let (dir, pkg, mut fake) = with_download("damaged-recovery", b"pkg-bytez");
        fake.broken_installs = 9;
        let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
        p.run(SetupStage::Preparing).unwrap_err();
        drop(p);
        assert!(!pkg.exists());
        // An intact one is checked once, in the first of the three attempts.
        let (dir2, pkg, mut fake) = with_download("intact-recovery", PKG);
        fake.broken_installs = 2;
        let mut p = Provisioner::new(&mut fake, state(), opts(&dir2, true));
        assert!(p.run(SetupStage::Preparing).unwrap());
        drop(p);
        assert!(pkg.exists());
        assert_eq!(fake.damage_checks, 1);
        for d in [dir, dir2] {
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn missing_startosinstall_opens_the_installer_for_the_user() {
        let dir = tmp("guided");
        let mut fake = Fake::new();
        fake.has_startosinstall = false;
        fake.running = true;
        fake.show = Show::Terminal;
        let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
        p.on_stick = true;
        p.stage_start_installer().unwrap();
        assert!(p.state.guided_installer && p.state.installer_launched);
        drop(p);
        assert!(fake.shown);
        assert!(
            fake.typed
                .iter()
                .any(|(t, _)| t.contains("orchard_open_installer"))
        );
        // Without the stick the fallback cannot open the window: clear failure.
        let mut fake = Fake::new();
        fake.has_startosinstall = false;
        fake.running = true;
        fake.show = Show::Terminal;
        let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
        let err = p.stage_start_installer().unwrap_err().to_string();
        assert!(
            err.contains("startosinstall") && err.contains("--manual"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn typed_fallback_when_the_stick_is_missing() {
        let dir = tmp("nostick");
        let mut fake = Fake::new().reply("ls /Volumes/*/orchard-setup.sh", &[RED]);
        fake.running = true;
        fake.show = Show::Terminal;
        let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
        assert!(!p.detect_stick());
        p.stage_prepare_disk().unwrap();
        drop(p);
        assert!(
            fake.typed
                .iter()
                .any(|(t, _)| t.contains("diskutil eraseDisk APFS '\\''Macintosh HD'\\'' GPT $T"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A failed first-boot setup must not leave the stick (with the password) behind: on
    /// Windows the running QEMU keeps it open, so the VM is stopped first.
    #[test]
    fn failed_first_boot_setup_stops_the_vm_and_removes_the_stick() {
        let dir = tmp("fbfail");
        let mut fake = Fake::new().reply("orchard_offline_setup", &[RED]);
        fake.disk = 34 * GIB;
        fake.after_install = true;
        fake.running = true;
        let account = load_or_create_account(&dir).unwrap();
        let mut p = Provisioner::new(&mut fake, state(), opts(&dir, true));
        let err = p.stage_first_boot_setup(&account).unwrap_err().to_string();
        assert!(err.contains(&crate::setup_text::display("the first-boot setup script failed (Red)")), "{err}");
        drop(p);
        assert!(!fake.running);
        assert!(!setup_state::setup_stick_path(&dir).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Options and a fake VM for a first-boot setup that still has the recovery image.
    fn with_recovery_image(name: &str) -> (PathBuf, Fake, ProvisionOptions) {
        let dir = tmp(name);
        let config = b"<plist version=\"1.0\"><dict><key>Misc</key><dict><key>Security</key><dict/></dict></dict></plist>";
        let files = [("EFI/OC/config.plist".to_string(), config.to_vec())];
        let source = dir.join("OpenCore.img");
        std::fs::write(&source, wsm_integration::efi_image::build_esp_image(40 << 20, "OPENCORE", &files).unwrap()).unwrap();
        let mut fake = Fake::new();
        fake.disk = 34 * GIB;
        fake.after_install = true;
        fake.running = true;
        fake.recovery_boot = setup_state::recovery_boot_image_path(&dir);
        let mut o = opts(&dir, true);
        o.recovery_boot = Some(source);
        (dir, fake, o)
    }

    #[test]
    fn first_boot_setup_starts_the_recovery_image_without_a_key() {
        let (dir, mut fake, o) = with_recovery_image("fbrecovery");
        let account = load_or_create_account(&dir).unwrap();
        let mut p = Provisioner::new(&mut fake, state(), o);
        p.stage_first_boot_setup(&account).unwrap();
        assert_eq!(p.state.recovery_attempts, 1);
        drop(p);
        assert_eq!((fake.boots, fake.cmd_r_taps), (1, 0));
        assert!(!fake.recovery_boot.exists(), "the next start must boot macOS");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn first_boot_setup_falls_back_to_the_installed_recovery() {
        let (dir, mut fake, o) = with_recovery_image("fbfallback");
        fake.recovery_boot_broken = true;
        let account = load_or_create_account(&dir).unwrap();
        let mut p = Provisioner::new(&mut fake, state(), o);
        p.stage_first_boot_setup(&account).unwrap();
        assert_eq!(p.state.recovery_attempts, 2);
        drop(p);
        assert!(fake.cmd_r_taps > 0);
        assert!(!fake.recovery_boot.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_after_install_skips_disk_preparation() {
        let dir = tmp("resume");
        let mut fake = Fake::new();
        fake.disk = 34 * GIB;
        fake.after_install = true;
        fake.running = true;
        fake.show = Show::SetupCard;
        let mut st = state();
        st.enter(SetupStage::Installing, 1);
        st.installer_launched = true;
        let mut p = Provisioner::new(&mut fake, st.clone(), opts(&dir, true));
        assert!(p.run(st.resume_stage()).unwrap());
        drop(p);
        assert!(
            !fake
                .typed
                .iter()
                .any(|(t, _)| t.contains("orchard_prep_disk") || t.contains("eraseDisk"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn without_agent_finishes_unverified() {
        let dir = tmp("noagent");
        let mut fake = Fake::new();
        fake.after_install = true;
        fake.agent_up_at = Some(f64::INFINITY); // desktop shows after boot
        let mut st = state();
        st.enter(SetupStage::FirstSignIn, 1);
        let mut p = Provisioner::new(&mut fake, st, opts(&dir, false));
        assert!(!p.stage_first_sign_in("orchard").unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn login_lookup_never_provisions_or_replaces_an_account() {
        let dir = tmp("read-account");
        let path = setup_state::account_file_path(&dir);
        assert!(load_account(&dir).is_none());
        assert!(!path.exists());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for bad in ["{", r#"{"user":"orchard","password":""}"#, r#"{"user":"-","password":"test"}"#] {
            std::fs::write(&path, bad).unwrap();
            assert!(load_account(&dir).is_none());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn account_is_created_once_and_kept() {
        let dir = tmp("account");
        let a = load_or_create_account(&dir).unwrap();
        let b = load_or_create_account(&dir).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.user, "orchard");
        assert_eq!(a.password.len(), 20);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_the_session_probe() {
        assert_eq!(
            parse_session_probe("USER orchard\nFINDER\n"),
            AgentObservation::Answering {
                console_user: Some("orchard".into()),
                finder: true,
                setup_assistant: false
            }
        );
        assert_eq!(
            parse_session_probe("USER root\nSETUPASSISTANT\n"),
            AgentObservation::Answering {
                console_user: None,
                finder: false,
                setup_assistant: true
            }
        );
    }

    #[test]
    fn utc_stamps() {
        assert_eq!(utc_stamp(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(utc_stamp(1_796_947_200 + 3661), "2026-12-11 01:01:01 UTC");
    }
}
