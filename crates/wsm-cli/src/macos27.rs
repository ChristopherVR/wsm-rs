//! `wsm macos27 build|status|remove-26`: the experimental macOS 27 path.
//!
//! macOS 27 runs only on Apple silicon, so it cannot be installed directly. This module converts
//! a working macOS 26 runtime (Windows host with the reims-vgpu GPU runtime only) with the
//! third-party Liberator kit by nullmoth (PolyForm Noncommercial 1.0.0), which is downloaded
//! inside macOS from its official release and never included in Orchard. The work runs inside
//! macOS through orchard-agent, one step at a time (`scripts/macos27/orchard27-build.sh`), and
//! the step reached is saved next to the disk image, so running `wsm macos27 build` again
//! carries on where it stopped.
//!
//! Adapted from WSM (https://github.com/mxhm11cr/WSM), commit 458e134, Copyright 2026 mxhm11cr
//! and WSM contributors, licensed under Apache-2.0: the step table, the output parsers and the
//! build state machine follow `src/wsm-runtime/include/wsm/macos27.hpp` and
//! `src/wsm-runtime/src/macos27_build.cpp`. Modified by Orchard contributors: a CLI command
//! instead of a GUI, orchard-agent instead of SSH, a KDK supplied by the user, Orchard's
//! configuration and file layout.

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use wsm_core::{HypervisorKind, WsmConfig, detect_host_capabilities};
use wsm_daemon::{DaemonRequest, DaemonResponse, send_daemon_request};
use wsm_hypervisor::{VmState, VmStatusReport};

use crate::agent_client::{AgentClient, Probe, ReadyGuest};

/// `wsm macos27` subcommands.
#[derive(Subcommand, Debug)]
pub enum Macos27Command {
    /// Build macOS 27 from this macOS 26 runtime with the third-party Liberator kit (several
    /// hours; noncommercial license; lowers SIP). Run it again to resume.
    Build {
        /// Apple's macOS 27.2 Kernel Debug Kit (Kernel_Debug_Kit_27.2_build_26B123.dmg) that you
        /// downloaded from developer.apple.com. Checked against its pinned SHA-256.
        #[arg(long, value_name = "FILE")]
        kdk: Option<PathBuf>,
        /// Accept Liberator's PolyForm Noncommercial 1.0.0 license and the security trade-offs
        /// without the interactive prompt.
        #[arg(long, default_value_t = false)]
        accept_liberator_license: bool,
        /// macOS administrator password for sudo inside macOS (omit to type it with hidden echo).
        #[arg(long)]
        password: Option<String>,
    },
    /// Show the build's step progress and what it needs.
    Status,
    /// Time startup to orchard-agent readiness and optionally configure app restoration.
    Startup {
        /// Reopen the last session's apps at sign-in. Omit to leave the settings alone.
        #[arg(long, value_enum)]
        reopen_apps: Option<ReopenApps>,
    },
    /// Select a saved OpenCore image for the next start, after wsm --shutdown.
    BootImage {
        #[arg(value_enum)]
        image: BootImage,
    },
    /// Delete macOS 26 from the disk once macOS 27 works (about 60 GB; keeps 26's Recovery).
    #[command(name = "remove-26")]
    Remove26 {
        /// Do not ask for confirmation.
        #[arg(long, default_value_t = false)]
        yes: bool,
        /// macOS administrator password for sudo inside macOS (omit to type it with hidden echo).
        #[arg(long)]
        password: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum BootImage {
    System,
    Recovery,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum ReopenApps {
    On,
    Off,
}

// ---- Pinned values (from WSM 0.2.7 `wsm27-build.sh`) ---------------------------------------

/// Liberator's license.
pub const LIBERATOR_LICENSE_URL: &str = "https://github.com/nullmoth/liberator/blob/main/LICENSE";
/// The pinned Liberator release (downloaded inside macOS by the build script).
pub const LIBERATOR_RELEASE_URL: &str =
    "https://github.com/nullmoth/liberator/releases/tag/v3.0.0-beta.12";
/// The Kernel Debug Kit the build needs, as Apple names it.
pub const KDK_FILE: &str = "Kernel_Debug_Kit_27.2_build_26B123.dmg";
/// SHA-256 of [`KDK_FILE`].
pub const KDK_SHA256: &str = "c582c072188a15d8dbe0b878ab84563af8fb2baa25da2ea9565140de3df2228c";
/// Free space the build needs on the drive holding the disk image (IPSW, unpacked OS, 27's
/// volumes, the work disk).
pub const BUILD_FREE_GIB: u64 = 100;
/// Size of the sparse work disk.
pub const WORK_DISK_GIB: u64 = 120;
/// Free space macOS 26's disk needs for macOS 27's volumes (they go into the same container).
pub const GUEST_FREE_GIB: u64 = 40;
/// Online documentation.
pub const DOCS_URL: &str = "https://christophervr.github.io/wsm-rs/install/macos-27/";

// ---- Guest scripts ---------------------------------------------------------------------------

const GUEST_DIR: &str = ".orchard/macos27";
const BUILD_SCRIPT: &str = "orchard27-build.sh";
const REMOVE_SCRIPT: &str = "orchard27-remove-26.sh";
const TUNE_SCRIPT: &str = "orchard27-tune.sh";
const SESSION_SCRIPT: &str = include_str!("../../../scripts/macos27/orchard27-session.sh");
const GUEST_FILES: [(&str, &str); 5] = [
    (BUILD_SCRIPT, include_str!("../../../scripts/macos27/orchard27-build.sh")),
    (REMOVE_SCRIPT, include_str!("../../../scripts/macos27/orchard27-remove-26.sh")),
    (TUNE_SCRIPT, include_str!("../../../scripts/macos27/orchard27-tune.sh")),
    (
        "orchard27-first-login.sh",
        include_str!("../../../scripts/macos27/orchard27-first-login.sh"),
    ),
    (
        "dev.orchard.firstlogin27.plist",
        include_str!("../../../scripts/macos27/dev.orchard.firstlogin27.plist"),
    ),
];

// ---- Steps -----------------------------------------------------------------------------------

/// Where a step runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    /// On the host (`wsm` itself).
    Host,
    /// `orchard27-build.sh <step>` inside macOS; finishes within the call.
    Guest,
    /// Started inside macOS in the background, then polled with `status <step>`.
    GuestBackground,
}

/// One build step.
#[derive(Debug, Clone, Copy)]
pub struct Step {
    pub id: &'static str,
    pub label: &'static str,
    pub kind: StepKind,
    /// Give up after this long.
    pub minutes: u64,
}

const fn step(id: &'static str, label: &'static str, kind: StepKind, minutes: u64) -> Step {
    Step { id, label, kind, minutes }
}

/// The build steps, in order.
pub const STEPS: [Step; 15] = [
    step("preflight", "Checking this PC and macOS 26", StepKind::Host, 30),
    step("workdisk", "Adding a temporary work disk", StepKind::Host, 45),
    step("prepare", "Preparing macOS 26", StepKind::Guest, 15),
    step("sip", "Changing macOS 26's start-up settings", StepKind::Guest, 30),
    step("fetch", "Downloading Liberator", StepKind::GuestBackground, 180),
    step("kdk", "Copying your Kernel Debug Kit into macOS", StepKind::GuestBackground, 60),
    step("collections", "Building macOS 27's kernel files", StepKind::GuestBackground, 360),
    step("stage", "Preparing macOS 27's start-up files", StepKind::Guest, 30),
    step("laydown", "Downloading and installing macOS 27 (27 GB)", StepKind::GuestBackground, 900),
    step("install", "Installing Liberator into macOS 27", StepKind::GuestBackground, 180),
    step("fixconfig", "Setting up reims-vgpu graphics for macOS 27", StepKind::Guest, 15),
    step("data", "Setting up sign-in and orchard-agent for macOS 27", StepKind::Guest, 30),
    step("activate", "Switching the start-up disk to macOS 27", StepKind::Guest, 15),
    step("firstboot", "Starting macOS 27 for the first time", StepKind::Host, 90),
    step("finish", "Finishing", StepKind::Host, 60),
];

/// Index of a step by id.
pub fn step_index(id: &str) -> Option<usize> {
    STEPS.iter().position(|s| s.id == id)
}

// ---- Saved state -----------------------------------------------------------------------------

/// Where the saved build is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunState {
    #[default]
    NotStarted,
    Running,
    Failed,
    Done,
}

/// `build.json` next to the disk image: the step reached and what the build needs again when
/// it resumes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BuildState {
    pub step: String,
    pub state: RunState,
    pub error: String,
    pub license_accepted: bool,
    pub kdk: Option<PathBuf>,
    /// `vm.opencore_image` before the build switched it to its working copy.
    pub original_opencore: Option<PathBuf>,
    /// The macOS 27 version once it booted.
    pub macos27_version: Option<String>,
}

impl BuildState {
    /// Index of the step a (re)run starts at.
    pub fn resume_from(&self) -> std::result::Result<usize, String> {
        match self.state {
            RunState::Done => Err(format!(
                "macOS 27 is already built{}.",
                self.macos27_version
                    .as_deref()
                    .map(|v| format!(" ({v})"))
                    .unwrap_or_default()
            )),
            RunState::NotStarted => Ok(0),
            RunState::Running | RunState::Failed => Ok(step_index(&self.step).unwrap_or(0)),
        }
    }

    /// Whether step `i` finished in this saved build.
    pub fn step_done(&self, i: usize) -> bool {
        match self.state {
            RunState::Done => true,
            RunState::NotStarted => false,
            RunState::Running | RunState::Failed => step_index(&self.step).is_some_and(|c| i < c),
        }
    }

    fn load(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| tr!("{} is damaged; delete it to start over", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
    }
}

// ---- Script output ---------------------------------------------------------------------------

/// Kind of an `ORCHARD27-BUILD:` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Ok,
    Started,
    Running,
    Fail,
}

/// The last `ORCHARD27-BUILD:` line about one step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildLine {
    pub kind: LineKind,
    /// `OK <step> REBOOT`: macOS has to restart before the step runs again.
    pub reboot: bool,
    pub detail: String,
}

/// The last `ORCHARD27-BUILD: <KIND> <step> [detail]` line about `step` in a script's output.
pub fn parse_build_output(out: &str, step: &str) -> Option<BuildLine> {
    const TAG: &str = "ORCHARD27-BUILD: ";
    let mut last = None;
    for line in out.lines() {
        let line = line.trim_end_matches('\r');
        let Some(at) = line.find(TAG) else { continue };
        let body = &line[at + TAG.len()..];
        let mut words = body.splitn(3, ' ');
        let (Some(kind), Some(id)) = (words.next(), words.next()) else { continue };
        if id != step {
            continue;
        }
        let kind = match kind {
            "OK" => LineKind::Ok,
            "STARTED" => LineKind::Started,
            "RUNNING" => LineKind::Running,
            "FAIL" => LineKind::Fail,
            _ => continue,
        };
        let detail = words.next().unwrap_or("").to_string();
        let reboot = kind == LineKind::Ok && (detail == "REBOOT" || detail.starts_with("REBOOT "));
        last = Some(BuildLine { kind, reboot, detail });
    }
    last
}

/// What to do after running a step's script once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AfterRun {
    /// The step finished.
    Done,
    /// Restart macOS, then run the step again (`sip`).
    RebootAndRepeat,
    /// It runs in the background: poll it.
    Poll,
    /// No answer from the script: wait, then try again.
    RetryLater,
    Fail(String),
}

/// Decide what follows a step's run. `attempt` counts runs without an answer so far, `reboots`
/// the restarts this step already asked for.
pub fn after_run(line: Option<&BuildLine>, attempt: u32, reboots: u32) -> AfterRun {
    match line {
        None if attempt >= 3 => {
            AfterRun::Fail("macOS did not run Orchard's build script.".into())
        }
        None => AfterRun::RetryLater,
        Some(l) => match l.kind {
            LineKind::Fail => AfterRun::Fail(if l.detail.is_empty() {
                "the step failed without a reason".into()
            } else {
                l.detail.clone()
            }),
            LineKind::Ok if l.reboot && reboots >= 2 => {
                AfterRun::Fail("macOS kept the old start-up setting after a restart.".into())
            }
            LineKind::Ok if l.reboot => AfterRun::RebootAndRepeat,
            LineKind::Ok => AfterRun::Done,
            LineKind::Started | LineKind::Running => AfterRun::Poll,
        },
    }
}

/// What to do after polling a background step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AfterPoll {
    Done,
    /// Still running (with the last log line, if any).
    Wait(String),
    /// It stopped without a result (macOS restarted under it): run the step once more, it
    /// carries on from its own files.
    RerunOnce,
    Fail(String),
}

/// Decide what follows a `status <step>` poll.
pub fn after_poll(line: Option<&BuildLine>, rerun_used: bool) -> AfterPoll {
    match line {
        None => AfterPoll::Wait("waiting for macOS to answer".into()),
        Some(l) => match l.kind {
            LineKind::Ok => AfterPoll::Done,
            LineKind::Started | LineKind::Running => AfterPoll::Wait(l.detail.clone()),
            LineKind::Fail if !rerun_used && l.detail.contains("without a result") => {
                AfterPoll::RerunOnce
            }
            LineKind::Fail => AfterPoll::Fail(l.detail.clone()),
        },
    }
}

/// Result of `orchard27-remove-26.sh`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Remove26Report {
    /// DONE, or NOTHING (26 was already gone), or a dry run that listed volumes.
    pub ok: bool,
    pub nothing: bool,
    pub dry_run: bool,
    /// 26's Recovery folder was put back.
    pub recovery_kept: bool,
    pub frees_mb: u64,
    pub volumes: Vec<String>,
    pub error: String,
}

fn first_number(s: &str) -> u64 {
    s.split(|c: char| !c.is_ascii_digit())
        .find(|w| !w.is_empty())
        .and_then(|w| w.parse().ok())
        .unwrap_or(0)
}

/// Parse the `ORCHARD27-REMOVE26:` lines.
pub fn parse_remove26_output(out: &str) -> Remove26Report {
    const TAG: &str = "ORCHARD27-REMOVE26: ";
    let mut r = Remove26Report::default();
    let (mut done, mut any) = (false, false);
    for line in out.lines() {
        let line = line.trim_end_matches('\r');
        let Some(at) = line.find(TAG) else { continue };
        any = true;
        let body = &line[at + TAG.len()..];
        if let Some(rest) = body.strip_prefix("FAIL") {
            let rest = rest.trim();
            r.error = if rest.is_empty() { "macOS 26 could not be removed.".into() } else { rest.into() };
        } else if body.starts_with("NOTHING") {
            r.nothing = true;
        } else if let Some(v) = body.strip_prefix("VOLUME ") {
            r.volumes.push(v.to_string());
        } else if body.starts_with("GROUP ") {
            if let Some(f) = body.find(" frees ") {
                r.frees_mb = first_number(&body[f + 7..]);
            }
        } else if body.starts_with("DRYRUN") {
            r.dry_run = true;
        } else if body.starts_with("RECOVERY restored") {
            r.recovery_kept = true;
        } else if body.starts_with("DONE") {
            done = true;
            if let Some(f) = body.find("freed ") {
                r.frees_mb = first_number(&body[f + 6..]);
            }
        }
    }
    if !r.error.is_empty() {
        return r;
    }
    if !any {
        r.error = "macOS did not run Orchard's removal script.".into();
        return r;
    }
    r.ok = r.nothing || done || (r.dry_run && !r.volumes.is_empty());
    if !r.ok {
        r.error = "The removal stopped before it finished.".into();
    }
    r
}

/// `sw_vers -productVersion` output that is macOS 27 or later.
pub fn is_macos27_or_later(version: &str) -> bool {
    let v = version.trim();
    let major: String = v.chars().take_while(char::is_ascii_digit).collect();
    !major.is_empty() && major.len() <= 4 && major.parse::<u32>().is_ok_and(|m| m >= 27)
}

// ---- Requirements and the license gate --------------------------------------------------------

/// The Kernel Debug Kit the user supplied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KdkCheck {
    /// Not needed any more (that step is done).
    NotNeeded,
    NotGiven,
    Missing(PathBuf),
    Mismatch { path: PathBuf, sha256: String },
    Verified(PathBuf),
    /// Given but not hashed (status only).
    Unchecked(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    Ready,
    Paused,
    Unavailable,
}

/// What the build checks before it starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requirements {
    pub windows_host: bool,
    pub reims_vgpu: bool,
    pub host_free_gib: Option<u64>,
    pub agent: AgentState,
    pub macos_version: Option<String>,
    pub guest_free_gib: Option<u64>,
    pub autologin: Option<bool>,
    pub kdk: KdkCheck,
}

/// One line of a requirement check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub ok: bool,
    pub text: String,
}

fn check(ok: bool, text: impl Into<String>) -> Check {
    Check { ok, text: text.into() }
}

/// Every requirement, met or not, in the order they are reported.
pub fn check_requirements(r: &Requirements) -> Vec<Check> {
    let mut out = vec![
        check(
            r.windows_host,
            if r.windows_host {
                tr!("Windows host")
            } else {
                tr!("Windows host: macOS 27 needs the reims-vgpu GPU runtime, which Orchard supports on Windows (WHPX) only")
            },
        ),
        check(
            r.reims_vgpu,
            if r.reims_vgpu {
                tr!("reims-vgpu GPU runtime")
            } else {
                tr!("reims-vgpu GPU runtime: not active (vm.reims_rom). macOS 27 needs GPU acceleration; the vmware-svga display cannot run it")
            },
        ),
    ];
    out.push(match r.host_free_gib {
        Some(g) if g >= BUILD_FREE_GIB => check(true, tr!("{} GB free on this PC", g)),
        Some(g) => check(
            false,
            tr!("{} GB free on this PC: the build needs about {} GB on the drive holding the disk image", g, BUILD_FREE_GIB),
        ),
        None => check(false, tr!("free space on this PC could not be read")),
    });
    out.push(match r.agent {
        AgentState::Ready => check(true, tr!("orchard-agent answers")),
        AgentState::Paused => check(false, format!("{} (wsm resume)", tr!("Paused"))),
        AgentState::Unavailable => check(false, tr!("orchard-agent does not answer: start macOS 26 and sign in (`wsm start`)")),
    });
    if r.agent == AgentState::Ready {
        out.push(match r.macos_version.as_deref() {
            Some(v) if v.starts_with("26.") => check(true, format!("macOS {v}")),
            Some(v) if is_macos27_or_later(v) => {
                check(false, tr!("this runtime already runs macOS {}", v))
            }
            Some(v) => check(false, tr!("macOS 27 is built from macOS 26; this runtime runs macOS {}", v)),
            None => check(false, tr!("the macOS version could not be read")),
        });
        if let Some(g) = r.guest_free_gib {
            out.push(if g >= GUEST_FREE_GIB {
                check(true, tr!("{} GB free in macOS 26", g))
            } else {
                check(
                    false,
                    tr!("{} GB free in macOS 26: macOS 27's volumes need about {} GB in the same disk (grow it with `qemu-img resize` and `diskutil apfs resizeContainer`)", g, GUEST_FREE_GIB),
                )
            });
        }
        if let Some(a) = r.autologin {
            out.push(check(
                a,
                if a {
                    tr!("automatic login is on")
                } else {
                    tr!("automatic login is off: run `wsm autologin` first (macOS 27 reuses it)")
                },
            ));
        }
    }
    out.extend(kdk_check(&r.kdk));
    out
}

/// The requirement line for the Kernel Debug Kit (none once it is not needed any more).
pub fn kdk_check(kdk: &KdkCheck) -> Option<Check> {
    Some(match kdk {
        KdkCheck::NotNeeded => return None,
        KdkCheck::NotGiven => check(
            false,
            tr!("no Kernel Debug Kit: download {} from https://developer.apple.com/download/all/ and pass --kdk <file>", KDK_FILE),
        ),
        KdkCheck::Missing(p) => check(false, tr!("Kernel Debug Kit not found: {}", p.display())),
        KdkCheck::Mismatch { path, sha256 } => check(
            false,
            tr!("{} is not {} (SHA-256 {}, expected {})", path.display(), KDK_FILE, sha256, KDK_SHA256),
        ),
        KdkCheck::Verified(p) => check(true, tr!("Kernel Debug Kit {} (SHA-256 checked)", p.display())),
        KdkCheck::Unchecked(p) => check(true, tr!("Kernel Debug Kit {}", p.display())),
    })
}

/// The first unmet requirement, if any.
pub fn first_problem(r: &Requirements) -> Option<String> {
    check_requirements(r).into_iter().find(|c| !c.ok).map(|c| c.text)
}

/// The warning shown before a build, which the user must accept.
pub const LIBERATOR_NOTICE: &str = "\
EXPERIMENTAL: build macOS 27 from this macOS 26 runtime

macOS 27 runs only on Apple silicon. This command converts a working macOS 26 runtime with
Liberator, a third-party kit by nullmoth (https://github.com/nullmoth/liberator), which builds
x86_64 kernel files from Apple's Kernel Debug Kit and runs macOS 27's arm64 programs through a
binary translator. Read this before you continue:

- License: Liberator is licensed under PolyForm Noncommercial 1.0.0
  (https://github.com/nullmoth/liberator/blob/main/LICENSE). Noncommercial use only, even though
  Orchard itself allows commercial use. Orchard does not include Liberator: it is downloaded
  inside macOS from its official release and checked against pinned SHA-256 values.
- Security: SIP is lowered (csr-active-config 0x00000A03) and code-signing enforcement is off in
  macOS 27. Treat it as a test system; Safari and WebKit results may differ from a real Mac.
- Cost: several hours of CPU and disk work, about 100 GB free on this PC, a temporary 120 GB work
  disk and a 27 GB download from Apple. Sign-in can be slow. App launches allow up to 35 minutes
  for a cold start of macOS 27.
- Known gaps (from Liberator): Spotlight, Books, Journal, Maps, Reminders and Voice Memos do not
  work. It is a beta, tested upstream on one NVIDIA PC only.
- FileVault: leave it off in macOS 27. With it on, macOS 27 may not start again, because
  Liberator's start-up path cannot read an encrypted data volume.
- macOS 26 stays installed next to 27 until you run `wsm macos27 remove-26`. Your apps and files
  stay in macOS 26: they are not copied to 27, and remove-26 deletes them.
";

/// Whether an answer to the license prompt accepts it.
pub fn answer_accepts(answer: &str) -> bool {
    answer.trim().eq_ignore_ascii_case("accept")
}

/// The license gate: how the user accepted, or why the build cannot go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LicenseGate {
    /// `--accept-liberator-license`, or accepted in an earlier run of this build.
    Accepted,
    /// Show [`LIBERATOR_NOTICE`] and ask.
    Ask,
    /// No flag and nobody to ask (stdin is not a terminal).
    Refused,
}

/// Decide the license gate.
pub fn license_gate(flag: bool, accepted_before: bool, interactive: bool) -> LicenseGate {
    if flag || accepted_before {
        LicenseGate::Accepted
    } else if interactive {
        LicenseGate::Ask
    } else {
        LicenseGate::Refused
    }
}

// ---- Files on the host -----------------------------------------------------------------------

/// The build's files: a folder next to the disk image (`<image>-macos27`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildPaths {
    pub dir: PathBuf,
    pub state: PathBuf,
    pub work_disk: PathBuf,
    /// Unchanged copy of macOS 26's OpenCore image, for Recovery.
    pub recovery_opencore: PathBuf,
    /// The OpenCore image the build changes (it becomes macOS 27's).
    pub working_opencore: PathBuf,
    pub lock: PathBuf,
}

/// The build's files for a configuration.
pub fn build_paths(config: &WsmConfig) -> BuildPaths {
    let dir = config.macos27_dir();
    let ext = config
        .vm
        .opencore_image
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("qcow2")
        .to_string();
    BuildPaths {
        state: dir.join("build.json"),
        work_disk: dir.join("work.qcow2"),
        recovery_opencore: dir.join(format!("OpenCore-macos26-recovery.{ext}")),
        working_opencore: dir.join(format!("OpenCore-macos27.{ext}")),
        lock: dir.join("build.lock"),
        dir,
    }
}

/// SHA-256 of a file, as lowercase hex.
fn sha256_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn check_kdk(path: &Path) -> KdkCheck {
    if !path.is_file() {
        return KdkCheck::Missing(path.to_path_buf());
    }
    match sha256_file(path) {
        Ok(h) if h == KDK_SHA256 => KdkCheck::Verified(path.to_path_buf()),
        Ok(h) => KdkCheck::Mismatch { path: path.to_path_buf(), sha256: h },
        Err(_) => KdkCheck::Missing(path.to_path_buf()),
    }
}

/// Free space (GiB) on the drive holding `path`.
fn free_gib(path: &Path) -> Option<u64> {
    let mut p = path.to_path_buf();
    while !p.exists() {
        p = p.parent()?.to_path_buf();
    }
    let p = std::fs::canonicalize(&p).unwrap_or(p);
    let p = PathBuf::from(p.to_string_lossy().trim_start_matches(r"\\?\"));
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .iter()
        .filter(|d| p.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| d.available_space() >> 30)
}

fn reims_vgpu_active(config: &WsmConfig) -> bool {
    config.vm.reims_rom.as_deref().is_some_and(Path::is_file)
        && config.gpu.backend != wsm_core::GpuBackendKind::Basic
        && (config.gpu.backend == wsm_core::GpuBackendKind::Reims
            || wsm_core::gpu_fallback::GpuFallbackState::load(&config.gpu_state_path()).fallback.is_none())
        && detect_host_capabilities().hypervisor != HypervisorKind::WslKvm
}

/// Refuses on hosts where the macOS 27 path cannot work.
fn require_supported_host(config: &WsmConfig) -> Result<()> {
    if !cfg!(windows) {
        bail!(
            "{}", tr!("`wsm macos27` works only on Windows hosts with the reims-vgpu GPU runtime: macOS 27 needs GPU acceleration, which Orchard provides through reims-vgpu on Windows (WHPX) only. See {}", DOCS_URL));
    }
    if !reims_vgpu_active(config) {
        bail!(
            "{}", tr!("`wsm macos27` needs the reims-vgpu GPU runtime (vm.reims_rom), and macOS 26 running on it. The vmware-svga display cannot run macOS 27. See {}", DOCS_URL));
    }
    Ok(())
}

/// Removes the lock file when a command ends.
struct BuildLock(PathBuf);

impl BuildLock {
    fn take(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(mut f) => {
                let _ = writeln!(f, "{}", std::process::id());
                Ok(Self(path.to_path_buf()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => bail!(
                "{}", tr!("another `wsm macos27` command is running (delete {} if none is)", path.display())),
            Err(e) => Err(e).with_context(|| tr!("creating {}", path.display())),
        }
    }
}

impl Drop for BuildLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// ---- macOS -----------------------------------------------------------------------------------

/// The bundled scripts fit in one agent request. Stage under the destination
/// directory so an interrupted transfer cannot leave a partially written script.
fn upload_command() -> String {
    let mut cmd = format!(
        r#"set -eu
umask 077
mkdir -p "$HOME/{GUEST_DIR}"
cd "$HOME/{GUEST_DIR}"
chmod 700 .
stage=$(mktemp -d .upload.XXXXXXXX)
trap 'rm -f "$stage"/*; rmdir "$stage"' EXIT
"#
    );
    for (name, contents) in GUEST_FILES {
        cmd.push_str(&format!(
            "printf '%s' {} > \"$stage/{name}\"\n",
            crate::mcp::sh_quote(contents)
        ));
    }
    cmd.push_str("mv -f \"$stage\"/* .\ntrap - EXIT\nrmdir \"$stage\"\n");
    cmd
}

/// orchard-agent plus the macOS administrator password sudo needs.
struct Guest {
    agent: AgentClient,
    password: String,
}

impl Guest {
    fn new(config: &WsmConfig, password: String) -> Self {
        Self { agent: AgentClient::new(&config.daemon.guest_agent_addr), password }
    }

    /// Run one of Orchard's macOS 27 scripts as root. `args` must be shell-safe.
    fn run_script(
        &self,
        script: &str,
        args: &str,
        extra_env: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<String> {
        let cmd = format!(
            "printf '%s\\n' \"$ORCHARD_SUDO_PW\" | sudo -S -p '' /usr/bin/env ORCHARD27_USER=\"$(id -un)\" \
             ORCHARD27_HOME=\"$HOME\" ORCHARD27_KDK_URL=\"${{ORCHARD27_KDK_URL:-}}\" \
             /bin/bash \"$HOME/{GUEST_DIR}/{script}\" {args} 2>&1"
        );
        let mut env = vec![("ORCHARD_SUDO_PW", self.password.as_str())];
        env.extend_from_slice(extra_env);
        let r = self.agent.exec_shell_env(&cmd, &env, timeout)?;
        if r.timed_out {
            bail!("{}", tr!("{} timed out after {} seconds", script, timeout.as_secs()));
        }
        if r.exit_code != 0 && !r.stdout.contains("ORCHARD27-BUILD: FAIL") && script != REMOVE_SCRIPT {
            bail!("{}", tr!("{} exited with code {}: {} {}", script, r.exit_code, r.stdout.trim(), r.stderr.trim()));
        }
        Ok(r.stdout)
    }

    fn push_scripts(&self) -> Result<()> {
        let r = self.agent.exec_shell(&upload_command(), Duration::from_secs(60))?;
        if r.exit_code != 0 || r.timed_out {
            bail!("{}", tr!("could not stage {} in macOS: {}", GUEST_DIR, r.stderr.trim()));
        }
        Ok(())
    }

    fn configure_reopen(&self, mode: &str) -> Result<()> {
        let args = ["-c".into(), SESSION_SCRIPT.into(), "orchard27-session".into(), mode.into()];
        let r = self.agent.exec_argv("/bin/bash", &args, Duration::from_secs(30))?;
        if r.timed_out || r.exit_code != 0 {
            bail!("{}", tr!("could not update session preferences: {}", r.stderr.trim()));
        }
        println!("{}", r.stdout.trim());
        Ok(())
    }

    fn check_sudo(&self) -> Result<()> {
        let r = self.agent.exec_shell_env(
            "printf '%s\\n' \"$ORCHARD_SUDO_PW\" | sudo -S -p '' true",
            &[("ORCHARD_SUDO_PW", self.password.as_str())],
            Duration::from_secs(30),
        )?;
        if r.exit_code != 0 {
            bail!("{}", tr!("sudo in macOS refused the password (is this user an administrator?)"));
        }
        Ok(())
    }

    fn version(&self) -> Option<String> {
        Self::probe_version(&self.agent)
    }

    fn probe_version(agent: &AgentClient) -> Option<String> {
        let r = agent.exec_shell("sw_vers -productVersion", Duration::from_secs(20)).ok()?;
        let v = r.stdout.trim().to_string();
        (r.exit_code == 0 && !v.is_empty()).then_some(v)
    }
}

/// Foundation returns a localized string such as "Version 27.2 (Build 26B123)".
/// Only accept an unambiguous dotted version. Older agents can use sw_vers.
fn ping_version(text: &str) -> Option<&str> {
    let mut versions = text.split_whitespace().filter(|token| {
        let mut parts = token.split('.');
        let Some(major) = parts.next() else { return false };
        (1..=2).contains(&parts.clone().count())
            && major.len() == 2
            && major.bytes().all(|b| b.is_ascii_digit())
            && parts.all(|n| !n.is_empty() && n.len() <= 3 && n.bytes().all(|b| b.is_ascii_digit()))
    });
    let version = versions.next()?;
    versions.next().is_none().then_some(version)
}

async fn version_from_reply(reply: ReadyGuest) -> Option<String> {
    if let Some(version) = reply.macos.as_deref().and_then(ping_version) {
        return Some(version.to_owned());
    }
    tokio::task::spawn_blocking(move || Guest::probe_version(&reply.agent)).await.ok()?
}

/// Wait up to `minutes` for orchard-agent to answer; returns the macOS version.
async fn wait_for_macos(guest: &Guest, minutes: u64) -> Option<String> {
    wait_for_version(&guest.agent, minutes, None).await
}

async fn wait_for_version(agent: &AgentClient, minutes: u64, mut initial: Option<ReadyGuest>) -> Option<String> {
    let start = Instant::now();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(minutes * 60);
    let mut reported = 0;
    loop {
        let reply = match initial.take() {
            Some(reply) => Some(reply),
            None => tokio::time::timeout_at(deadline, ReadyGuest::probe(agent, Probe::Agent)).await.ok()?,
        };
        let online = reply.is_some();
        if let Some(reply) = reply
            && let Some(v) = tokio::time::timeout_at(deadline, version_from_reply(reply)).await.ok()?
        {
            eprintln!("{}", tr!("  orchard-agent reported macOS {} after {} s", v, start.elapsed().as_secs()));
            return Some(v);
        }
        let elapsed = start.elapsed().as_secs() / 60;
        if elapsed > reported {
            let pending = if online { tr!("macOS version") } else { "orchard-agent" };
            eprintln!("{}", tr!("  Waiting for {} ({}/{} min)", pending, elapsed, minutes));
            reported = elapsed;
        }
        // Keep short reboots responsive without spinning during long conversions.
        let delay = if online || elapsed == 0 { 1 } else { 3 };
        tokio::time::timeout_at(deadline, tokio::time::sleep(Duration::from_secs(delay))).await.ok()?;
    }
}

async fn vm_state(config: &WsmConfig) -> Option<VmState> {
    match send_daemon_request(&config.daemon.control_addr, &DaemonRequest::Status).await {
        Ok(DaemonResponse::Status(st)) => Some(st.state),
        _ => None,
    }
}

async fn start_vm(config: &WsmConfig) -> Result<()> {
    if let DaemonResponse::Error { message } =
        crate::send_or_autostart(config, &DaemonRequest::StartVm { gui: false }).await?
    {
        bail!("{}", tr!("could not start macOS: {}", message));
    }
    Ok(())
}

/// Stop the VM and wsmd, so the next start reads `wsm.toml` again (like `wsm --shutdown`).
async fn shutdown_daemon(config: &WsmConfig) -> Result<()> {
    if vm_state(config).await.is_none() {
        return Ok(());
    }
    if let Ok(DaemonResponse::Error { message }) =
        send_daemon_request(&config.daemon.control_addr, &DaemonRequest::Shutdown).await
    {
        bail!("{}", tr!("could not stop the VM: {}", message));
    }
    let deadline = Instant::now() + Duration::from_secs(300);
    while vm_state(config).await.is_some() {
        if Instant::now() > deadline {
            bail!("{}", tr!("macOS did not shut down within 5 minutes; run `wsm --shutdown` and try again"));
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    Ok(())
}

/// Restart macOS (graceful stop, then start).
async fn restart_vm(config: &WsmConfig) -> Result<()> {
    println!("{}", tr!("  Restarting macOS..."));
    let stop = |force| DaemonRequest::StopVm { force, reads_cut_off: true };
    // It fails when nothing could ask macOS to shut down: do not cut its power later instead.
    if let Ok(DaemonResponse::Error { message }) =
        send_daemon_request(&config.daemon.control_addr, &stop(false)).await
    {
        bail!("{}", tr!("could not stop the VM: {}", message));
    }
    let deadline = Instant::now() + Duration::from_secs(300);
    let mut forced = false;
    loop {
        match vm_state(config).await {
            Some(VmState::Stopped | VmState::Error) | None => break,
            _ if Instant::now() > deadline && !forced => {
                forced = true;
                let _ = send_daemon_request(&config.daemon.control_addr, &stop(true)).await;
            }
            _ if Instant::now() > deadline + Duration::from_secs(60) => {
                bail!("{}", tr!("macOS did not stop for the restart"));
            }
            _ => {}
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    start_vm(config).await
}

fn ask_line(prompt: &str) -> Result<String> {
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line)
}

fn admin_password(given: Option<String>) -> Result<String> {
    match given {
        Some(p) => Ok(p),
        None if std::io::stdin().is_terminal() => crate::read_password_masked(tr!("macOS administrator password: ")),
        None => bail!("{}", tr!("pass --password: sudo inside macOS needs the administrator password")),
    }
}

// ---- Commands --------------------------------------------------------------------------------

/// Run a `wsm macos27` command.
pub async fn run(
    config: WsmConfig,
    cfg_path: &Path,
    cmd: Macos27Command,
    initial_status: Option<VmStatusReport>,
) -> Result<()> {
    match cmd {
        Macos27Command::Status => status(&config).await,
        Macos27Command::Startup { reopen_apps } => startup(&config, reopen_apps, initial_status).await,
        Macos27Command::BootImage { image } => {
            let paths = build_paths(&config);
            let _lock = BuildLock::take(&paths.lock)?;
            if vm_state(&config).await.is_some() || AgentClient::new(&config.daemon.guest_agent_addr).ping()
                || crate::instance_qmp_alive(&config.daemon)
            {
                bail!("{}", tr!("run 'wsm --shutdown' before switching boot images"));
            }
            let mut config = config;
            select_image(&mut config, &paths, image)?;
            config.save(cfg_path)?;
            println!("{}", tr!("Next boot uses {}. Run 'wsm start' when ready.", config.vm.opencore_image.display()));
            Ok(())
        }
        Macos27Command::Build { kdk, accept_liberator_license, password } => {
            build(config, cfg_path, kdk, accept_liberator_license, password).await
        }
        Macos27Command::Remove26 { yes, password } => remove_26(&config, yes, password).await,
    }
}

async fn startup(config: &WsmConfig, reopen_apps: Option<ReopenApps>, initial_status: Option<VmStatusReport>) -> Result<()> {
    if !config.uses_macos27() {
        bail!("{}", tr!("Select the macOS 27 system image before measuring startup."));
    }
    let status = match initial_status {
        Some(st) => st,
        None => crate::guest_status(config).await?,
    };
    let state = status.state;
    let start = Instant::now();
    let Some(reply) = crate::wait_for_guest_reply(config, Probe::Agent, Some(status)).await? else {
        bail!("{}", tr!("Startup measurement requires a macOS guest."));
    };
    let elapsed = start.elapsed();
    let version = version_from_reply(reply).await.filter(|v| is_macos27_or_later(v))
        .context(tr!("Could not confirm a running macOS 27 guest."))?;
    let kind = match state {
        VmState::Stopped => tr!("cold start"),
        VmState::Paused => tr!("resume"),
        VmState::Starting => tr!("already starting"),
        _ => tr!("already running"),
    };
    println!("{}", tr!("macOS {} ({}), time to orchard-agent response: {} s", version, kind, format_args!("{:.3}", elapsed.as_secs_f64())));
    if let Some(setting) = reopen_apps {
        let guest = Guest::new(config, String::new());
        guest.configure_reopen(match setting {
            ReopenApps::On => "on",
            ReopenApps::Off => "off",
        })?;
    }
    Ok(())
}

fn select_image(config: &mut WsmConfig, paths: &BuildPaths, image: BootImage) -> Result<()> {
    let selected = match image {
        BootImage::System => &paths.working_opencore,
        BootImage::Recovery => &paths.recovery_opencore,
    };
    if !selected.is_file() || selected.metadata()?.len() == 0 {
        bail!("{}", tr!("no usable saved boot image at {}", selected.display()));
    }
    config.vm.opencore_image = selected.clone();
    Ok(())
}

/// A paused guest can accept a TCP connection but cannot answer the agent request.
async fn status_agent(state: Option<VmState>, client: &AgentClient) -> (AgentState, Option<String>) {
    if state == Some(VmState::Paused) {
        return (AgentState::Paused, None);
    }
    match ReadyGuest::probe(client, Probe::Agent).await {
        Some(reply) => (AgentState::Ready, version_from_reply(reply).await),
        None => (AgentState::Unavailable, None),
    }
}

async fn status(config: &WsmConfig) -> Result<()> {
    let paths = build_paths(config);
    let state = BuildState::load(&paths.state)?;
    println!("{}", tr!("macOS 27 build (experimental; see {})", DOCS_URL));
    let state_text = match state.state {
        RunState::NotStarted => tr!("not started").to_string(),
        RunState::Running => tr!("running or interrupted at \"{}\"", state.step),
        RunState::Failed => tr!("failed at \"{}\": {}", state.step, crate::i18n::translate(&state.error)),
        RunState::Done => tr!(
            "done{}",
            state.macos27_version.as_deref().map(|v| format!(", macOS {v}")).unwrap_or_default()
        ),
    };
    println!("{}", tr!("  State: {}", state_text));
    println!("{}", tr!("  Selected boot image: {}", config.vm.opencore_image.display()));
    let gpu = wsm_core::gpu_fallback::GpuFallbackState::load(&config.gpu_state_path());
    if gpu.fallback.is_some() || config.gpu.backend == wsm_core::GpuBackendKind::Basic {
        println!("{}", tr!("  Basic graphics cannot boot macOS 27. Check 'wsm doctor' and the GPU backend."));
    }
    println!("{}", tr!("  Recorded GPU losses: {}", gpu.device_losses));
    println!("{}", tr!("  Liberator: {} (PolyForm Noncommercial 1.0.0, downloaded inside macOS)", LIBERATOR_RELEASE_URL));
    println!("{}", tr!("  Kernel Debug Kit: {}, SHA-256 {}", KDK_FILE, KDK_SHA256));
    println!("{}", tr!("\nSteps:"));
    let current = step_index(&state.step);
    for (i, s) in STEPS.iter().enumerate() {
        let mark = if state.step_done(i) {
            tr!("done")
        } else if Some(i) == current && state.state == RunState::Failed {
            tr!("FAILED")
        } else if Some(i) == current && state.state == RunState::Running {
            tr!("current")
        } else {
            ""
        };
        println!("  {:>2}. {:<12} {:<52} {mark}", i + 1, s.id, crate::i18n::translate(s.label));
    }

    let client = AgentClient::new(&config.daemon.guest_agent_addr);
    // This is a passive check. A guest started without wsmd may still answer.
    let vm = tokio::time::timeout(Duration::from_millis(300), vm_state(config)).await.ok().flatten();
    let (agent, version) = status_agent(vm, &client).await;
    let kdk_done = step_index("kdk").is_some_and(|i| state.step_done(i));
    let req = Requirements {
        windows_host: cfg!(windows),
        reims_vgpu: reims_vgpu_active(config),
        host_free_gib: free_gib(&paths.dir),
        agent,
        macos_version: version,
        guest_free_gib: None,
        autologin: None,
        kdk: match &state.kdk {
            _ if kdk_done => KdkCheck::NotNeeded,
            Some(p) if p.is_file() => KdkCheck::Unchecked(p.clone()),
            Some(p) => KdkCheck::Missing(p.clone()),
            None => KdkCheck::NotGiven,
        },
    };
    let version = match agent {
        AgentState::Paused => tr!("Paused"),
        AgentState::Ready => req.macos_version.as_deref().unwrap_or(tr!("the macOS version could not be read")),
        AgentState::Unavailable => tr!("agent unavailable"),
    };
    println!("{}", tr!("  Running macOS: {}", version));
    if state.state != RunState::Done {
        println!("{}", tr!("\nBuild requirements:"));
        for c in check_requirements(&req) {
            println!("  [{}] {}", if c.ok { "ok" } else { "--" }, c.text);
        }
    }
    if state.state == RunState::Done && req.macos_version.as_deref().is_some_and(|v| v.starts_with("26.")) {
        println!("{}", tr!("  Note: macOS 26 is running although the build is done (Recovery image in use?)."));
    }

    println!("{}", tr!("\nFiles:"));
    let show = |label: &str, p: &Path| {
        println!("  {label:<22} {} {}", p.display(), if p.exists() { "" } else { tr!("(not there)") });
    };
    show(tr!("Build state"), &paths.state);
    show(tr!("Work disk"), &paths.work_disk);
    show("macOS 27 OpenCore", &paths.working_opencore);
    show("macOS 26 Recovery", &paths.recovery_opencore);
    if let Some(o) = &state.original_opencore {
        show(tr!("OpenCore before build"), o);
    }
    if paths.recovery_opencore.is_file() {
        println!("{}", tr!("After 'wsm --shutdown', select 'wsm macos27 boot-image recovery' for macOS 26 Recovery or 'wsm macos27 boot-image system' to return."));
    }
    Ok(())
}

async fn build(
    mut config: WsmConfig,
    cfg_path: &Path,
    kdk: Option<PathBuf>,
    accept_flag: bool,
    password: Option<String>,
) -> Result<()> {
    require_supported_host(&config)?;
    let paths = build_paths(&config);
    let _lock = BuildLock::take(&paths.lock)?;
    let mut state = BuildState::load(&paths.state)?;
    let start = state.resume_from().map_err(|m| anyhow::anyhow!("{}", tr!("{} See `wsm macos27 status`.", m)))?;

    match license_gate(accept_flag, state.license_accepted, std::io::stdin().is_terminal()) {
        LicenseGate::Accepted => {}
        LicenseGate::Refused => bail!(
            "{}", tr!("the macOS 27 build needs you to accept Liberator's license ({}) and its security trade-offs: run it in a terminal, or pass --accept-liberator-license", LIBERATOR_LICENSE_URL)),
        LicenseGate::Ask => {
            eprintln!("{LIBERATOR_NOTICE}");
            let answer = ask_line(
                tr!("Type \"accept\" to accept Liberator's license and these trade-offs, or anything else to stop: "),
            )?;
            if !answer_accepts(&answer) {
                bail!("{}", tr!("stopped: Liberator's license and the trade-offs were not accepted"));
            }
        }
    }
    state.license_accepted = true;
    if let Some(k) = kdk {
        state.kdk = Some(std::fs::canonicalize(&k).unwrap_or(k));
    }
    state.save(&paths.state)?;

    let guest = Guest::new(&config, admin_password(password)?);
    let _awake = crate::awake::hold();
    if start > 0 && config.vm.opencore_image == paths.recovery_opencore {
        bail!("{}", tr!("select 'wsm macos27 boot-image system' before resuming the build"));
    }
    if start > 0 && STEPS[start].id != "firstboot" {
        // A resumed step may be waiting on a stopped or auto-paused VM.
        start_vm(&config).await?;
    }
    if start > 0 && guest.agent.ping() {
        // Catch a wrong password now rather than as a script that never answers.
        guest.check_sudo()?;
    }
    if start > 0 {
        println!("{}", tr!("Resuming the macOS 27 build at step {} of {}: {}.", start + 1, STEPS.len(), crate::i18n::translate(STEPS[start].label)));
    }
    for (i, s) in STEPS.iter().enumerate().skip(start) {
        println!("[{}/{}] {}...", i + 1, STEPS.len(), crate::i18n::translate(s.label));
        state.step = s.id.to_string();
        state.state = RunState::Running;
        state.error.clear();
        state.save(&paths.state)?;
        let res = match s.kind {
            StepKind::Host => host_step(s, &mut config, cfg_path, &paths, &mut state, &guest).await,
            StepKind::Guest | StepKind::GuestBackground => {
                guest_step(s, &config, &state, &guest).await
            }
        };
        if let Err(e) = res {
            state.state = RunState::Failed;
            state.error = format!("{e:#}");
            state.save(&paths.state)?;
            bail!(
                "{}", tr!("macOS 27 build step \"{}\" failed: {}\nFix the cause and run `wsm macos27 build` again: it resumes at this step.", s.id, format_args!("{:#}", e)));
        }
    }
    state.state = RunState::Done;
    state.step = STEPS[STEPS.len() - 1].id.to_string();
    state.save(&paths.state)?;
    println!(
        "{}", tr!("macOS 27 is built ({}). Your apps and files were not copied: they are still in macOS 26. Copy what you want to keep, and once macOS 27 works for you, reclaim about 60 GB with\n  wsm macos27 remove-26", state.macos27_version.as_deref().unwrap_or("27")));
    println!("{}", tr!("Leave FileVault off in macOS 27: with it on, macOS 27 may not start again."));
    Ok(())
}

async fn host_step(
    s: &Step,
    config: &mut WsmConfig,
    cfg_path: &Path,
    paths: &BuildPaths,
    state: &mut BuildState,
    guest: &Guest,
) -> Result<()> {
    match s.id {
        "preflight" => preflight(config, paths, state, guest).await,
        "workdisk" => workdisk(config, cfg_path, paths, state, guest).await,
        "firstboot" => {
            if let Some(v) = guest.version().filter(|v| is_macos27_or_later(v)) {
                state.macos27_version = Some(v);
                return Ok(());
            }
            restart_vm(config).await?;
            println!("{}", tr!("  Waiting up to {} minutes for macOS 27 to finish its first sign-in...", s.minutes));
            let Some(v) = wait_for_macos(guest, s.minutes).await else {
                bail!(
                    "{}", tr!("macOS 27 did not answer through orchard-agent within {} minutes. Look at the desktop with `wsm view --no-wait`. If macOS 27 is at its desktop but orchard-agent does not run there, install it (`wsm agent bootstrap`), then run `wsm macos27 build` again", s.minutes));
            };
            if !is_macos27_or_later(&v) {
                bail!("{}", tr!("macOS {} started instead of macOS 27; macOS 26 still works. See `wsm macos27 status`", v));
            }
            state.macos27_version = Some(v);
            Ok(())
        }
        "finish" => finish(config, cfg_path, paths, state, guest).await,
        other => bail!("{}", tr!("unknown host step {}", other)),
    }
}

async fn preflight(config: &WsmConfig, paths: &BuildPaths, state: &BuildState, guest: &Guest) -> Result<()> {
    let mut req = Requirements {
        windows_host: cfg!(windows),
        reims_vgpu: reims_vgpu_active(config),
        host_free_gib: free_gib(&paths.dir).map(|g| {
            // A work disk left by an earlier try is part of the space the build may use.
            g + std::fs::metadata(&paths.work_disk).map(|m| m.len() >> 30).unwrap_or(0)
        }),
        agent: AgentState::Unavailable,
        macos_version: None,
        guest_free_gib: None,
        autologin: None,
        kdk: state.kdk.as_deref().map(check_kdk).unwrap_or(KdkCheck::NotGiven),
    };
    if let Some(reply) = crate::ensure_guest_reply(config, None).await {
        req.agent = AgentState::Ready;
        req.macos_version = wait_for_version(&guest.agent, 5, Some(reply)).await;
        guest.check_sudo()?;
        let probe = guest.agent.exec_shell(
            "df -g / | awk 'NR==2 {print $4}'; [ -f /private/etc/kcpassword ] && echo autologin-on || echo autologin-off",
            Duration::from_secs(30),
        )?;
        let mut lines = probe.stdout.lines();
        req.guest_free_gib = lines.next().and_then(|l| l.trim().parse().ok());
        req.autologin = lines.next().map(|l| l.trim() == "autologin-on");
    }
    for c in check_requirements(&req) {
        println!("  [{}] {}", if c.ok { "ok" } else { "--" }, c.text);
    }
    if let Some(p) = first_problem(&req) {
        bail!("{p}");
    }
    Ok(())
}

async fn workdisk(
    config: &mut WsmConfig,
    cfg_path: &Path,
    paths: &BuildPaths,
    state: &mut BuildState,
    guest: &Guest,
) -> Result<()> {
    let attached = config.vm.work_disk.as_deref() == Some(paths.work_disk.as_path())
        && paths.work_disk.is_file()
        && config.vm.opencore_image == paths.working_opencore;
    if !attached {
        println!("{}", tr!("  Shutting down macOS to attach the work disk..."));
        shutdown_daemon(config).await?;
        std::fs::create_dir_all(&paths.dir)?;
        if config.vm.opencore_image != paths.working_opencore {
            let current = config.vm.opencore_image.clone();
            if !current.is_file() {
                bail!("{}", tr!("the OpenCore image {} is missing", current.display()));
            }
            // macOS 26's OpenCore configuration, kept unchanged for Recovery: activation makes
            // macOS 27's the active one in the working copy.
            if !paths.recovery_opencore.is_file() {
                std::fs::copy(&current, &paths.recovery_opencore)
                    .context(tr!("could not keep a copy of macOS 26's OpenCore image"))?;
            }
            if !paths.working_opencore.is_file() {
                std::fs::copy(&current, &paths.working_opencore)
                    .context(tr!("could not copy the OpenCore image"))?;
            }
            state.original_opencore.get_or_insert(current);
            state.save(&paths.state)?;
        }
        if !paths.work_disk.is_file() {
            let qimg = crate::parity::find_qemu_img(config)?;
            let st = std::process::Command::new(wsm_core::qemu_path(&qimg))
                .args(["create", "-q", "-f", "qcow2", "-o", "cluster_size=2M"])
                .arg(wsm_core::qemu_path(&paths.work_disk))
                .arg(format!("{WORK_DISK_GIB}G"))
                .status()
                .with_context(|| tr!("running {}", qimg.display()))?;
            if !st.success() {
                let _ = std::fs::remove_file(&paths.work_disk);
                bail!("{}", tr!("qemu-img could not create the work disk ({})", st));
            }
        }
        config.vm.opencore_image = paths.working_opencore.clone();
        config.vm.work_disk = Some(paths.work_disk.clone());
        config.save(cfg_path)?;
        start_vm(config).await?;
    }
    if wait_for_macos(guest, 30).await.is_none() {
        bail!("{}", tr!("macOS did not come back with the work disk"));
    }
    Ok(())
}

async fn finish(
    config: &mut WsmConfig,
    cfg_path: &Path,
    paths: &BuildPaths,
    state: &mut BuildState,
    guest: &Guest,
) -> Result<()> {
    if config.vm.work_disk.is_none() {
        // Finished already (interrupted after the work disk was removed).
        let v = wait_for_macos(guest, 30).await.filter(|v| is_macos27_or_later(v))
            .context(tr!("cannot confirm macOS 27 after detaching the work disk"))?;
        state.macos27_version = Some(v);
        return Ok(());
    }
    match wait_for_macos(guest, 30).await {
        Some(v) if is_macos27_or_later(&v) => state.macos27_version = Some(v),
        Some(v) => bail!("{}", tr!("macOS 27 is not running (macOS {} is)", v)),
        None => bail!("{}", tr!("macOS 27 does not answer through orchard-agent")),
    }
    println!("{}", tr!("  Applying the macOS 27 performance profile..."));
    guest.push_scripts()?;
    let out = guest.run_script(TUNE_SCRIPT, "\"$(id -un)\"", &[], Duration::from_secs(30 * 60))?;
    let _ = std::fs::write(paths.dir.join("tune.log"), &out);
    if let Err(err) = guest.configure_reopen("default") {
        eprintln!("{}", tr!("  Could not configure session restoration: {}", err));
    }
    println!("{}", tr!("  Removing the work disk..."));
    shutdown_daemon(config).await?;
    config.vm.work_disk = None;
    config.save(cfg_path)?;
    let _ = std::fs::remove_file(&paths.work_disk);
    start_vm(config).await
}

/// Serves the user's KDK on the host bridge for the `kdk` step, and removes it afterwards.
struct StagedKdk(PathBuf);

impl StagedKdk {
    fn new(kdk: &Path) -> Result<(Self, String)> {
        let drops = wsm_core::default_data_dir().join("drops").join("to-macos");
        std::fs::create_dir_all(&drops)?;
        let name = format!("orchard27-kdk-{}.dmg", wsm_integration::random_token_hex(8)?);
        let dest = drops.join(&name);
        if std::fs::hard_link(kdk, &dest).is_err() {
            std::fs::copy(kdk, &dest).context(tr!("could not stage the Kernel Debug Kit for macOS"))?;
        }
        Ok((Self(dest), name))
    }
}

impl Drop for StagedKdk {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn guest_step(s: &Step, config: &WsmConfig, state: &BuildState, guest: &Guest) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(s.minutes * 60);
    let Some(version) = wait_for_macos(guest, 15).await else {
        bail!("{}", tr!("macOS did not answer through orchard-agent"));
    };
    if !version.starts_with("26.") {
        bail!("{}", tr!("this step runs in macOS 26; macOS {} is running", version));
    }
    guest.push_scripts()?;

    // The kdk step fetches the user's KDK from the host bridge, never from the internet.
    let (_staged, kdk_url) = if s.id == "kdk" {
        let kdk = state.kdk.as_deref().context(tr!("no Kernel Debug Kit: pass --kdk <file>"))?;
        if let Some(c) = kdk_check(&check_kdk(kdk)).filter(|c| !c.ok) {
            bail!("{}", c.text);
        }
        let (staged, name) = StagedKdk::new(kdk)?;
        let token = wsm_integration::agent::load_or_create_agent_token()?;
        let url = format!("http://10.0.2.2:{}/{token}/to-macos/{name}", config.daemon.bridge_drops_port);
        (Some(staged), url)
    } else {
        (None, String::new())
    };
    let env: Vec<(&str, &str)> =
        if kdk_url.is_empty() { Vec::new() } else { vec![("ORCHARD27_KDK_URL", kdk_url.as_str())] };

    let call_timeout = match s.kind {
        StepKind::GuestBackground => Duration::from_secs(120),
        _ => Duration::from_secs(s.minutes * 60),
    };
    let (mut attempt, mut reboots, mut rerun_used) = (0u32, 0u32, false);
    loop {
        let out = match guest.run_script(BUILD_SCRIPT, s.id, &env, call_timeout) {
            Ok(out) => out,
            Err(e) if attempt >= 3 => return Err(e.context(tr!("running {}", s.id))),
            Err(e) => {
                eprintln!("{}", tr!("  {} did not answer: {}", s.id, e));
                String::new()
            }
        };
        match after_run(parse_build_output(&out, s.id).as_ref(), attempt, reboots) {
            AfterRun::Done => return Ok(()),
            AfterRun::Fail(m) => bail!("{}", crate::i18n::translate(&m)),
            AfterRun::RetryLater => {
                if Instant::now() > deadline {
                    bail!("{}", tr!("macOS did not run Orchard's build script"));
                }
                attempt += 1;
                tokio::time::sleep(Duration::from_secs(30)).await;
                wait_for_macos(guest, 15).await;
            }
            AfterRun::RebootAndRepeat => {
                reboots += 1;
                restart_vm(config).await?;
                if wait_for_macos(guest, 30).await.is_none() {
                    bail!("{}", tr!("macOS did not come back after the restart"));
                }
                guest.push_scripts()?;
            }
            AfterRun::Poll => {
                let mut last = String::new();
                loop {
                    if Instant::now() > deadline {
                        bail!("{}", tr!("the step took far longer than expected ({} minutes)", s.minutes));
                    }
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    let out = guest
                        .run_script(BUILD_SCRIPT, &format!("status {}", s.id), &[], Duration::from_secs(60))
                        .unwrap_or_default();
                    match after_poll(parse_build_output(&out, s.id).as_ref(), rerun_used) {
                        AfterPoll::Done => return Ok(()),
                        AfterPoll::Wait(d) => {
                            if !d.is_empty() && d != last {
                                println!("  {}", crate::i18n::translate(&d));
                                last = d;
                            }
                        }
                        AfterPoll::RerunOnce => {
                            rerun_used = true;
                            break;
                        }
                        AfterPoll::Fail(m) => bail!("{m}"),
                    }
                }
            }
        }
    }
}

/// What `remove-26` shows before it deletes anything.
fn removal_notice(dry: &Remove26Report) -> String {
    let mut lines = vec![tr!("These macOS 26 volumes would be deleted (about {} GB):", dry.frees_mb / 1000)];
    lines.extend(dry.volumes.iter().map(|v| format!("  {v}")));
    lines.push(tr!("macOS 26's Recovery is kept (re-homed under macOS 27).").into());
    lines.push(tr!("Your apps, documents and settings in macOS 26 are on these volumes and are deleted with them. The build did not copy them to macOS 27. Copy what you want to keep first.").into());
    lines.join("\n")
}

async fn remove_26(config: &WsmConfig, yes: bool, password: Option<String>) -> Result<()> {
    require_supported_host(config)?;
    let paths = build_paths(config);
    let _lock = BuildLock::take(&paths.lock)?;
    if !paths.recovery_opencore.is_file() {
        bail!(
            "{}", tr!("macOS 26's OpenCore image for Recovery ({}) is missing; Orchard keeps 26 so Recovery still has a working configuration", paths.recovery_opencore.display()));
    }
    if !crate::ensure_guest_ready(config).await {
        bail!("{}", tr!("orchard-agent does not answer: start macOS 27 and sign in first"));
    }
    let guest = Guest::new(config, admin_password(password)?);
    match guest.version() {
        Some(v) if is_macos27_or_later(&v) => {}
        Some(v) => bail!("{}", tr!("macOS 26 can only be removed from a running macOS 27 (this is macOS {})", v)),
        None => bail!("{}", tr!("the macOS version could not be read")),
    }
    guest.check_sudo()?;
    guest.push_scripts()?;
    let dry = parse_remove26_output(&guest.run_script(REMOVE_SCRIPT, "", &[], Duration::from_secs(300))?);
    if !dry.error.is_empty() {
        bail!("{}", crate::i18n::translate(&dry.error));
    }
    if dry.nothing {
        println!("{}", tr!("macOS 26 is already gone."));
        return Ok(());
    }
    println!("{}", removal_notice(&dry));
    if !yes {
        if !std::io::stdin().is_terminal() {
            bail!("{}", tr!("pass --yes to delete macOS 26 without a prompt"));
        }
        let a = ask_line(tr!("Delete macOS 26 now? This cannot be undone. Type \"yes\" to continue: "))?;
        if !a.trim().eq_ignore_ascii_case("yes") {
            println!("{}", tr!("Nothing was deleted."));
            return Ok(());
        }
    }
    let done = parse_remove26_output(&guest.run_script(REMOVE_SCRIPT, "--apply", &[], Duration::from_secs(1800))?);
    if !done.ok {
        bail!("{}", crate::i18n::translate(&done.error));
    }
    println!(
        "{}", tr!("macOS 26 is removed: about {} GB freed inside macOS{}.", done.frees_mb / 1000, if done.recovery_kept { tr!("; Recovery kept") } else { "" }));
    println!("{}", tr!("Run `wsm compact` while macOS is stopped to give the space back to this PC."));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// A loopback agent records every RPC until the readiness path returns.
    async fn readiness_requests(purpose: Probe, ping: Value) -> Vec<Value> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let agent = AgentClient::with_token(listener.local_addr().unwrap().to_string(), None);
        let check = async {
            let reply = ReadyGuest::probe(&agent, purpose).await;
            if ping["ok"] != true {
                assert!(reply.is_none());
            } else if purpose == Probe::Window {
                reply.unwrap().wake_display_if_needed().await.unwrap();
            } else {
                let version = wait_for_version(&agent, 1, reply).await;
                assert_eq!(version.as_deref(), Some("27.2"));
            }
        };
        tokio::pin!(check);
        let mut requests = Vec::new();
        loop {
            tokio::select! {
                () = &mut check => return requests,
                connection = listener.accept() => {
                    let (mut socket, _) = connection.unwrap();
                    let mut line = String::new();
                    BufReader::new(&mut socket).read_line(&mut line).await.unwrap();
                    let request: Value = serde_json::from_str(&line).unwrap();
                    let reply = match request["cmd"].as_str() {
                        Some("ping") => ping.clone(),
                        Some("exec") => json!({"ok": true, "exit_code": 0, "stdout": "27.2\n"}),
                        _ => panic!("unexpected request: {request}"),
                    };
                    requests.push(request);
                    assert!(requests.len() <= 2);
                    socket.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
                }
            }
        }
    }

    #[tokio::test]
    async fn build_reuses_readiness_ping_without_touching_the_display() {
        let ping = json!({"ok": true, "macos": "Version 27.2 (Build 26B123)"});
        let requests = readiness_requests(Probe::Agent, ping).await;
        assert_eq!(requests, [json!({"cmd": "ping"})]);
        let fallback = readiness_requests(Probe::Agent, json!({"ok": true})).await;
        assert_eq!(fallback[0], json!({"cmd": "ping"}));
        assert_eq!(fallback[1]["command"], "sw_vers -productVersion");
    }

    #[tokio::test]
    async fn window_launch_only_skips_wake_for_a_confirmed_active_display() {
        let query = json!({"cmd": "ping", "check_display": true});
        let awake = json!({"ok": true, "display_awake": true});
        assert_eq!(readiness_requests(Probe::Window, awake).await, std::slice::from_ref(&query));
        for reply in [
            json!({"ok": true}),
            json!({"ok": true, "display_awake": false}),
            json!({"ok": true, "display_awake": "true"}),
        ] {
            let requests = readiness_requests(Probe::Window, reply).await;
            assert_eq!(requests[0], query);
            assert_eq!(requests[1]["command"], "caffeinate");
            assert_eq!(requests[1]["args"], json!(["-u", "-t", "1"]));
        }
        let failure = json!({"ok": false, "display_awake": false});
        assert_eq!(readiness_requests(Probe::Window, failure).await, [query]);
    }

    #[test]
    fn steps_are_in_upstream_order() {
        assert_eq!(step_index("preflight"), Some(0));
        assert_eq!(step_index("finish"), Some(STEPS.len() - 1));
        let i = |id| step_index(id).unwrap();
        assert!(i("workdisk") < i("prepare") && i("prepare") < i("sip") && i("sip") < i("fetch"));
        assert!(i("fetch") < i("kdk") && i("kdk") < i("collections") && i("collections") < i("laydown"));
        assert!(i("fixconfig") < i("data") && i("data") < i("activate") && i("activate") < i("firstboot"));
        assert_eq!(step_index("nope"), None);
        let mut ids: Vec<_> = STEPS.iter().map(|s| s.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), STEPS.len());
    }

    #[test]
    fn version_from_agent_ping_skips_build_numbers_and_ambiguous_values() {
        for (response, version) in [
            ("Version 27.2 (Build 26B123)", "27.2"),
            ("Versión 26.7.3 (compilación 25H132)", "26.7.3"),
            ("27.0", "27.0"),
        ] {
            assert_eq!(ping_version(response), Some(version));
        }
        for response in ["", "Build 26B123", "27.2 beta 26.0", "27.2b1", "26..3", "27."] {
            assert_eq!(ping_version(response), None);
        }
    }

    #[test]
    fn bundled_scripts_fit_one_shell_command() {
        let command = upload_command();
        assert!(command.len() < 64 * 1024);
        assert!(!command.contains('\0'));
    }

    #[cfg(unix)]
    #[test]
    fn script_batch_preserves_all_bytes_and_replaces_previous_files() {
        let home = std::env::temp_dir().join(format!("orchard-27-upload-{}", std::process::id()));
        let dir = home.join(GUEST_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(TUNE_SCRIPT), "old").unwrap();
        let shell = if cfg!(target_os = "macos") { "zsh" } else { "bash" };
        let result = std::process::Command::new(shell)
            .arg("-c").arg(upload_command()).env("HOME", &home).status().unwrap();
        assert!(result.success());
        for (name, contents) in GUEST_FILES {
            assert_eq!(std::fs::read(dir.join(name)).unwrap(), contents.as_bytes(), "{name}");
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), GUEST_FILES.len());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn every_guest_step_is_in_the_build_script() {
        let script = GUEST_FILES[0].1;
        for s in STEPS.iter().filter(|s| s.kind != StepKind::Host) {
            assert!(script.contains(&format!("\n{})", s.id)), "{}", s.id);
            assert_eq!(
                s.kind == StepKind::GuestBackground,
                script.contains(&format!("background do_{}", s.id)),
                "{}",
                s.id
            );
        }
        assert!(script.contains(KDK_SHA256) && script.contains(KDK_FILE));
        assert!(script.contains("ORCHARD27-BUILD:"));
    }

    #[test]
    fn scripts_carry_the_apache_attribution() {
        for (name, text) in GUEST_FILES {
            assert!(text.contains("mxhm11cr"), "{name}");
            assert!(text.contains("Apache-2.0"), "{name}");
            assert!(!text.contains('\r'), "{name} must keep LF line endings");
        }
    }

    #[test]
    fn resume_starts_at_the_saved_step() {
        let mut s = BuildState::default();
        assert_eq!(s.resume_from(), Ok(0));
        assert!(!s.step_done(0));
        s.step = "laydown".into();
        s.state = RunState::Failed;
        let at = step_index("laydown").unwrap();
        assert_eq!(s.resume_from(), Ok(at));
        assert!(s.step_done(at - 1) && !s.step_done(at));
        s.state = RunState::Running;
        assert_eq!(s.resume_from(), Ok(at));
        s.step = "renamed-step".into();
        assert_eq!(s.resume_from(), Ok(0));
        s.state = RunState::Done;
        s.macos27_version = Some("27.2".into());
        assert!(s.resume_from().unwrap_err().contains("27.2"));
        assert!(s.step_done(STEPS.len() - 1));
    }

    #[test]
    fn state_round_trips_and_tolerates_missing_fields() {
        let dir = std::env::temp_dir().join(format!("orchard-m27-state-{}", std::process::id()));
        let path = dir.join("build.json");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(BuildState::load(&path).unwrap(), BuildState::default());
        let s = BuildState {
            step: "sip".into(),
            state: RunState::Failed,
            error: "SHA \"x\"\nline2".into(),
            license_accepted: true,
            kdk: Some(PathBuf::from("C:/KDK.dmg")),
            original_opencore: None,
            macos27_version: None,
        };
        s.save(&path).unwrap();
        assert_eq!(BuildState::load(&path).unwrap(), s);
        std::fs::write(&path, br#"{"step":"fetch","state":"running"}"#).unwrap();
        let old = BuildState::load(&path).unwrap();
        assert_eq!((old.step.as_str(), old.state, old.license_accepted), ("fetch", RunState::Running, false));
        std::fs::write(&path, b"{not json").unwrap();
        assert!(BuildState::load(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_build_lines() {
        let b = parse_build_output("x\nORCHARD27-BUILD: STARTED fetch\n", "fetch").unwrap();
        assert_eq!(b.kind, LineKind::Started);
        let b = parse_build_output("ORCHARD27-BUILD: OK sip REBOOT\r\n", "sip").unwrap();
        assert!(b.kind == LineKind::Ok && b.reboot);
        let b = parse_build_output("ORCHARD27-BUILD: OK sip\n", "sip").unwrap();
        assert!(b.kind == LineKind::Ok && !b.reboot);
        let b = parse_build_output(
            "ORCHARD27-BUILD: RUNNING laydown copying system\nORCHARD27-BUILD: FAIL laydown exit 3: no space\n",
            "laydown",
        )
        .unwrap();
        assert_eq!((b.kind, b.detail.as_str()), (LineKind::Fail, "exit 3: no space"));
        assert_eq!(parse_build_output("ORCHARD27-BUILD: OK fetch\n", "stage"), None);
        assert_eq!(parse_build_output("ORCHARD27-BUILD: MAYBE stage\n", "stage"), None);
        assert_eq!(parse_build_output("WSM27-BUILD: OK stage\n", "stage"), None);
    }

    #[test]
    fn state_machine_transitions() {
        let line = |kind, detail: &str| BuildLine {
            kind,
            reboot: kind == LineKind::Ok && detail == "REBOOT",
            detail: detail.into(),
        };
        assert_eq!(after_run(None, 0, 0), AfterRun::RetryLater);
        assert!(matches!(after_run(None, 3, 0), AfterRun::Fail(_)));
        assert_eq!(after_run(Some(&line(LineKind::Ok, "")), 0, 0), AfterRun::Done);
        assert_eq!(after_run(Some(&line(LineKind::Ok, "REBOOT")), 0, 0), AfterRun::RebootAndRepeat);
        assert_eq!(after_run(Some(&line(LineKind::Ok, "REBOOT")), 0, 1), AfterRun::RebootAndRepeat);
        assert!(matches!(after_run(Some(&line(LineKind::Ok, "REBOOT")), 0, 2), AfterRun::Fail(_)));
        assert_eq!(after_run(Some(&line(LineKind::Started, "")), 0, 0), AfterRun::Poll);
        assert_eq!(after_run(Some(&line(LineKind::Running, "")), 0, 0), AfterRun::Poll);
        assert_eq!(
            after_run(Some(&line(LineKind::Fail, "no work disk")), 0, 0),
            AfterRun::Fail("no work disk".into())
        );

        assert_eq!(after_poll(Some(&line(LineKind::Ok, "")), false), AfterPoll::Done);
        assert_eq!(
            after_poll(Some(&line(LineKind::Running, "12% done")), false),
            AfterPoll::Wait("12% done".into())
        );
        assert!(matches!(after_poll(None, false), AfterPoll::Wait(_)));
        let lost = line(LineKind::Fail, "stopped without a result (macOS restarted?)");
        assert_eq!(after_poll(Some(&lost), false), AfterPoll::RerunOnce);
        assert!(matches!(after_poll(Some(&lost), true), AfterPoll::Fail(_)));
        assert_eq!(
            after_poll(Some(&line(LineKind::Fail, "exit 3: SHA-256 mismatch")), false),
            AfterPoll::Fail("exit 3: SHA-256 mismatch".into())
        );
    }

    #[test]
    fn parses_remove26_reports() {
        // Upstream's recorded output from its test VM, with Orchard's tag.
        let dry = parse_remove26_output(
            "ORCHARD27-REMOVE26: VOLUME Data disk3s1 \"MacintoshHD - Data\" 94C4432F 48444 MB\n\
             ORCHARD27-REMOVE26: VOLUME System disk3s4 \"MacintoshHD\" 59BA0DCD 12637 MB\n\
             ORCHARD27-REMOVE26: GROUP 94C4432F frees 61081 MB\n\
             ORCHARD27-REMOVE26: DRYRUN pass --apply to delete\n",
        );
        assert!(dry.ok && dry.dry_run && !dry.nothing && dry.frees_mb == 61081 && dry.volumes.len() == 2);
        // Before it deletes them, the user sees which volumes go, and what is on them.
        let notice = removal_notice(&dry);
        assert!(notice.contains("disk3s1") && notice.contains("disk3s4") && notice.contains("about 61 GB"), "{notice}");
        assert!(notice.contains("apps, documents and settings") && notice.contains("are deleted with them"), "{notice}");
        let done = parse_remove26_output(
            "ORCHARD27-REMOVE26: GROUP 94C4 frees 61081 MB\r\n\
             ORCHARD27-REMOVE26: RECOVERY kept 1409 MB\r\n\
             ORCHARD27-REMOVE26: RECOVERY restored\r\n\
             ORCHARD27-REMOVE26: DONE freed 61081 MB\r\n",
        );
        assert!(done.ok && !done.dry_run && done.recovery_kept && done.frees_mb == 61081 && done.error.is_empty());
        let gone = parse_remove26_output("ORCHARD27-REMOVE26: NOTHING macOS 26 is already gone\n");
        assert!(gone.ok && gone.nothing);
        let fail = parse_remove26_output("ORCHARD27-REMOVE26: FAIL not running macOS 27 (found 26.7.3)\n");
        assert!(!fail.ok && fail.error == "not running macOS 27 (found 26.7.3)");
        let cut = parse_remove26_output("ORCHARD27-REMOVE26: GROUP X frees 10 MB\n");
        assert!(!cut.ok && !cut.error.is_empty());
        assert!(!parse_remove26_output("zsh: command not found\n").ok);
    }

    #[test]
    fn recognizes_macos27_versions() {
        assert!(is_macos27_or_later("27.2\n") && is_macos27_or_later("28.0"));
        assert!(!is_macos27_or_later("26.7.3") && !is_macos27_or_later("") && !is_macos27_or_later("x27"));
        assert!(!is_macos27_or_later("99999999999"));
    }

    fn ready() -> Requirements {
        Requirements {
            windows_host: true,
            reims_vgpu: true,
            host_free_gib: Some(150),
            agent: AgentState::Ready,
            macos_version: Some("26.7.3".into()),
            guest_free_gib: Some(80),
            autologin: Some(true),
            kdk: KdkCheck::Verified(PathBuf::from("KDK.dmg")),
        }
    }

    #[tokio::test]
    async fn paused_status_never_connects_to_the_agent() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = AgentClient::with_token(listener.local_addr().unwrap().to_string(), None);
        let (agent, version) = status_agent(Some(VmState::Paused), &client).await;
        assert_eq!(agent, AgentState::Paused);
        assert!(version.is_none());
        assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        let mut r = ready();
        r.agent = agent;
        r.macos_version = version;
        assert!(first_problem(&r).unwrap().contains("wsm resume"));
    }

    #[test]
    fn requirement_checks() {
        assert_eq!(first_problem(&ready()), None);
        let with = |f: &dyn Fn(&mut Requirements)| {
            let mut r = ready();
            f(&mut r);
            first_problem(&r).unwrap_or_default()
        };
        assert!(with(&|r| r.windows_host = false).contains("Windows"));
        assert!(with(&|r| r.reims_vgpu = false).contains("reims-vgpu"));
        assert!(with(&|r| r.host_free_gib = Some(99)).contains(&BUILD_FREE_GIB.to_string()));
        assert_eq!(with(&|r| r.host_free_gib = None), tr!("free space on this PC could not be read"));
        assert!(with(&|r| r.agent = AgentState::Unavailable).contains("orchard-agent"));
        assert!(with(&|r| r.macos_version = Some("27.2".into())).contains("27.2"));
        assert!(with(&|r| r.macos_version = Some("15.7".into())).contains("15.7"));
        assert!(with(&|r| r.guest_free_gib = Some(10)).contains(&GUEST_FREE_GIB.to_string()));
        assert!(with(&|r| r.autologin = Some(false)).contains("wsm autologin"));
        assert!(with(&|r| r.kdk = KdkCheck::NotGiven).contains("--kdk"));
        assert!(with(&|r| r.kdk = KdkCheck::Missing("k.dmg".into())).contains("k.dmg"));
        assert!(
            with(&|r| r.kdk = KdkCheck::Mismatch { path: "k.dmg".into(), sha256: "00".into() })
                .contains(KDK_SHA256)
        );
        assert_eq!(with(&|r| r.kdk = KdkCheck::NotNeeded), "");
        // Without the agent the version checks are not reported at all.
        let mut r = ready();
        r.agent = AgentState::Unavailable;
        r.macos_version = None;
        assert_eq!(check_requirements(&r).iter().filter(|c| !c.ok).count(), 1);
    }

    #[test]
    fn verifies_the_kdk_hash() {
        let dir = std::env::temp_dir().join(format!("orchard-m27-kdk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("kdk.dmg");
        std::fs::write(&f, b"abc").unwrap();
        // SHA-256("abc")
        assert_eq!(
            sha256_file(&f).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(matches!(check_kdk(&f), KdkCheck::Mismatch { .. }));
        assert!(matches!(check_kdk(&dir.join("none.dmg")), KdkCheck::Missing(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn license_gate_needs_explicit_acceptance() {
        assert_eq!(license_gate(true, false, false), LicenseGate::Accepted);
        assert_eq!(license_gate(false, true, false), LicenseGate::Accepted);
        assert_eq!(license_gate(false, false, true), LicenseGate::Ask);
        assert_eq!(license_gate(false, false, false), LicenseGate::Refused);
        assert!(answer_accepts("accept\r\n") && answer_accepts("  ACCEPT "));
        for no in ["", "y", "yes", "no", "accepted", "I accept"] {
            assert!(!answer_accepts(no), "{no}");
        }
        assert!(LIBERATOR_NOTICE.contains("PolyForm Noncommercial 1.0.0"));
        assert!(LIBERATOR_NOTICE.contains(LIBERATOR_LICENSE_URL));
        assert!(LIBERATOR_NOTICE.contains("0x00000A03") && LIBERATOR_NOTICE.contains("code-signing"));
        assert!(LIBERATOR_NOTICE.contains("FileVault") && LIBERATOR_NOTICE.contains("remove-26 deletes them"));
    }

    #[test]
    fn build_files_sit_next_to_the_disk_image() {
        let mut cfg = WsmConfig::default();
        cfg.vm.disk_image = PathBuf::from("D:/vm/images/macos.qcow2");
        cfg.vm.opencore_image = PathBuf::from("D:/reims/OpenCore-reims60.qcow2");
        let p = build_paths(&cfg);
        assert_eq!(p.dir, PathBuf::from("D:/vm/images/macos-macos27"));
        assert_eq!(p.work_disk, p.dir.join("work.qcow2"));
        assert_eq!(p.recovery_opencore, p.dir.join("OpenCore-macos26-recovery.qcow2"));
        assert_eq!(p.working_opencore, p.dir.join("OpenCore-macos27.qcow2"));
        cfg.vm.opencore_image = PathBuf::from("OpenCore.img");
        assert_eq!(build_paths(&cfg).working_opencore, p.dir.join("OpenCore-macos27.img"));
    }

    #[test]
    fn recovery_switch_preserves_disk_and_refuses_missing_image() {
        let dir = std::env::temp_dir().join(format!("orchard-images-{}", std::process::id()));
        let mut config = WsmConfig::default();
        config.vm.disk_image = dir.join("test.qcow2");
        let paths = build_paths(&config);
        std::fs::create_dir_all(&paths.dir).unwrap();
        assert!(select_image(&mut config, &paths, BootImage::Recovery).is_err());
        std::fs::write(&paths.working_opencore, b"system").unwrap();
        std::fs::write(&paths.recovery_opencore, b"recovery").unwrap();
        select_image(&mut config, &paths, BootImage::System).unwrap();
        assert!(config.uses_macos27());
        select_image(&mut config, &paths, BootImage::Recovery).unwrap();
        assert!(!config.uses_macos27());
        assert_eq!(config.vm.disk_image, dir.join("test.qcow2"));
        assert_eq!(std::fs::read(&paths.working_opencore).unwrap(), b"system");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lock_is_exclusive_and_released() {
        let dir = std::env::temp_dir().join(format!("orchard-m27-lock-{}", std::process::id()));
        let path = dir.join("build.lock");
        let _ = std::fs::remove_dir_all(&dir);
        let a = BuildLock::take(&path).unwrap();
        assert!(BuildLock::take(&path).is_err());
        drop(a);
        assert!(BuildLock::take(&path).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
