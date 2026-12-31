//! Feature-parity commands and runtime utilities matching `mxhm11cr/WSM` v0.2.6:
//! - Guest runtime optimization profile (`wsm trim`) & iOS Simulator tuning (`wsm sim-tune`)
//! - Live in-guest `.dmg` / `.pkg` / `.zip` / `.xip` / `.app` installer with Xcode first-launch automation
//! - Windows Explorer HKCU shell file associations (`wsm register-shell`)
//! - Guest CPU / RAM / display / UI-scale management (`wsm resources`)
//! - Disk image compaction via zstd qcow2 (`wsm compact`)
//! - Redacted diagnostic report export (`wsm diagnostics`)
//! - Hands-free macOS automatic login (`wsm autologin` via Apple `kcpassword`)
//! - macOS 26 Tahoe upgrade helper (`wsm upgrade-macos`)

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use wsm_core::config::rename_held;
use wsm_core::{HypervisorKind, WsmConfig, default_data_dir, detect_host_capabilities};
use wsm_gpu::probe_vulkan;
use wsm_hypervisor::build_macos_qemu_command;

use crate::agent_client::AgentClient;

/// Encode a macOS user password into the binary format expected by `/etc/kcpassword`.
pub use wsm_integration::provision::payload::encode_kcpassword;

/// Validate requested guest vCPU and memory bounds against host hardware.
pub fn validate_resource_limits(
    cpus: u32,
    memory_mb: u64,
    host_cpus: usize,
    host_memory_mb: u64,
) -> Result<(u32, u64)> {
    let max_cpus = (host_cpus as u32).clamp(2, 16);
    if cpus < 2 || cpus > max_cpus {
        bail!("{}", tr!("choose between 2 and {} vCPU cores (host has {} logical CPUs)", max_cpus, host_cpus));
    }
    let reserve = (host_memory_mb / 3).max(4096);
    let max_mb = host_memory_mb.saturating_sub(reserve).clamp(4096, 65536);
    if memory_mb < 4096 || memory_mb > max_mb {
        bail!(
            "{}", tr!("choose between 4096 MB and {} MB of RAM (host has {} MB total)", max_mb, host_memory_mb));
    }
    let aligned_mb = (memory_mb / 256) * 256;
    Ok((cpus, aligned_mb.max(4096)))
}

/// What a PC should keep beside macOS's memory, for its other programs and for QEMU and its graphics.
const LEAVE_MB: u64 = 16 * 1024;

/// What `memory_mb` for macOS leaves of the PC's memory, where that is little: a PC with 32 GB
/// swapped with a VM of 16 (reims-vgpu's report). Never for half of the PC's memory up to 16 GB, or
/// for Orchard's default.
fn memory_left_if_short(memory_mb: u64, host_memory_mb: u64) -> Option<u64> {
    let usual = (host_memory_mb / 2 / 1024 * 1024).clamp(WsmConfig::default().vm.memory_mb, 16 * 1024);
    let left = host_memory_mb.saturating_sub(memory_mb);
    (memory_mb > usual && left < LEAVE_MB).then_some(left)
}

/// Print the exact configured QEMU command line (matching `wsm vm-cmd`).
pub fn cmd_vm_cmd(config: &WsmConfig) -> Result<()> {
    let caps = detect_host_capabilities();
    let spec = build_macos_qemu_command(config, caps.os, caps.hypervisor);
    println!("{}", spec.to_command_line());
    Ok(())
}

/// View or update guest vCPUs, memory, display resolution, and UI scale in `wsm.toml`.
pub fn cmd_resources(
    mut config: WsmConfig,
    cfg_path: &Path,
    cpus: Option<u32>,
    memory_mb: Option<u64>,
    resolution: Option<String>,
    ui_scale: Option<String>,
) -> Result<()> {
    let caps = detect_host_capabilities();
    if cpus.is_none() && memory_mb.is_none() && resolution.is_none() && ui_scale.is_none() {
        println!("{}", tr!("Orchard macOS Runtime Resources ({}):", cfg_path.display()));
        println!("{}", tr!("  vCPUs:              {} (host: {})", config.vm.vcpus, caps.logical_cpus));
        println!(
            "{}", tr!("  Memory:             {} MB (host: {} MB)", config.vm.memory_mb, caps.total_memory_mb));
        println!("{}", tr!("  Display Resolution: {}", config.vm.display_resolution));
        println!("{}", tr!("  UI Scale:           {}", config.compositor.ui_scale));
        println!("{}", tr!("  Idle Auto-Pause:    {}s", config.vm.idle_pause_secs));
        println!("{}", tr!("  Idle Shutdown:      {}s", config.vm.idle_shutdown_secs));
        return Ok(());
    }

    let next_cpus = cpus.unwrap_or(config.vm.vcpus);
    let next_mem = memory_mb.unwrap_or(config.vm.memory_mb);
    let (valid_cpus, valid_mem) = validate_resource_limits(
        next_cpus,
        next_mem,
        caps.logical_cpus,
        caps.total_memory_mb,
    )?;
    config.vm.vcpus = valid_cpus;
    config.vm.memory_mb = valid_mem;

    if let Some(res) = resolution {
        let res = res.trim().to_ascii_lowercase();
        let parts: Vec<&str> = res.split('x').collect();
        if res != "native"
            && (parts.len() != 2
                || parts[0].parse::<u32>().unwrap_or(0) < 800
                || parts[1].parse::<u32>().unwrap_or(0) < 600)
        {
            bail!("{}", tr!("invalid resolution '{}' (expected native, or WxH such as 1920x1080 or 2560x1440)", res));
        }
        config.vm.display_resolution = res;
        if config.vm.reims_rom.is_none() {
            println!("{}", tr!("Note: only reims-vgpu graphics use this resolution. With basic graphics macOS keeps the size the firmware sets at boot."));
        }
    }

    if let Some(scale) = ui_scale {
        let norm = scale.trim().to_ascii_lowercase();
        let valid = norm == "auto"
            || norm
                .parse::<u32>()
                .map(|p| (100..=300).contains(&p) && p % 25 == 0)
                .unwrap_or(false);
        if !valid {
            bail!("{}", tr!("invalid ui-scale '{}' (use 'auto' or 100..300 in steps of 25)", scale));
        }
        config.compositor.ui_scale = norm;
    }

    config.save(cfg_path)?;
    println!("{}", tr!("Updated runtime resources in {}:", cfg_path.display()));
    println!("  vCPUs:              {}", config.vm.vcpus);
    println!("{}", tr!("  Memory:             {} MB", config.vm.memory_mb));
    println!("{}", tr!("  Display Resolution: {}", config.vm.display_resolution));
    println!("{}", tr!("  UI Scale:           {}", config.compositor.ui_scale));
    if let Some(left) = memory_mb.and_then(|_| memory_left_if_short(config.vm.memory_mb, caps.total_memory_mb)) {
        println!(
            "{}", tr!("Note: {} MB for macOS leaves {} MB for everything else on this PC. If your PC or macOS gets slow, give macOS less with `wsm resources --memory`.", config.vm.memory_mb, left));
    }
    println!("{}", tr!("Run `wsm --shutdown` to apply the changes; the next command starts macOS with them."));
    Ok(())
}

/// Apply the WSM v10 guest runtime profile inside macOS: disables ~95 heavy background
/// daemons (including PerfPowerServices, Spotlight indexing, Siri, Tips, notification banners,
/// desktop widgets, hot corners, startup chime) while preserving App Store, Apple ID, CoreAudio,
/// and Keychain.
pub fn cmd_trim(config: &WsmConfig, sudo_password: Option<String>, force: bool) -> Result<()> {
    let agent = AgentClient::new(&config.daemon.guest_agent_addr);
    if !agent.ping() {
        bail!("{}", tr!("orchard-agent is not reachable at {}. Start and sign in to macOS first.", config.daemon.guest_agent_addr));
    }

    let script = build_guest_trim_script(sudo_password.as_deref(), force);
    let b64 = b64_encode(script.as_bytes());
    let run_cmd = format!(
        "f=$(mktemp /tmp/orchard-trim.XXXXXX) && printf '%s' '{b64}' | base64 -D > \"$f\" && zsh \"$f\"; rc=$?; rm -f \"$f\"; exit $rc"
    );

    println!("{}", tr!("Applying Orchard guest performance profile inside macOS..."));
    let env: Vec<(&str, &str)> = sudo_password
        .as_deref()
        .map(|pw| vec![("ORCHARD_SUDO_PW", pw)])
        .unwrap_or_default();
    let (code, stdout, stderr) =
        exec_agent_long_env(&agent, &run_cmd, &env, Duration::from_secs(300))?;
    if !stdout.is_empty() {
        print!("{stdout}");
    }
    if !stderr.is_empty() {
        eprint!("{stderr}");
    }
    if code != 0 {
        bail!("{}", tr!("guest trim script exited with code {}", code));
    }
    apply_guest_settings(config, &agent, sudo_password.as_deref(), force);
    Ok(())
}

/// Apply the guest profile (scroll direction, no screensaver or display sleep, Setup Assistant
/// keys) and, with `[guest] sync_time_zone`, the host's time zone. wsmd does the same on its
/// own once per macOS session; this runs it now, optionally with the sudo password for the
/// steps that need administrator rights. Problems are reported, never fatal.
fn apply_guest_settings(
    config: &WsmConfig,
    agent: &AgentClient,
    sudo_password: Option<&str>,
    force_zone: bool,
) {
    use wsm_integration::guest_settings::{
        TimeZoneOutcome, apply_guest_profile, apply_time_zone, host_time_zone,
    };
    match apply_guest_profile(agent, config.input.natural_scrolling, sudo_password) {
        Ok(summary) if summary.contains("admin=0") => println!(
            "{}", tr!("macOS settings applied (scroll direction, no screensaver, Setup Assistant keys). \
             Display sleep and the screen lock need administrator rights: run `wsm trim --password`.")),
        Ok(_) => println!(
            "{}", tr!("macOS settings applied (scroll direction, no screensaver or display sleep, Setup Assistant keys).")),
        Err(e) => eprintln!("{}", tr!("warning: could not apply macOS settings: {}", format_args!("{:#}", e))),
    }
    if !config.guest.sync_time_zone {
        return;
    }
    let Some(zone) = host_time_zone() else {
        eprintln!("{}", tr!("warning: could not read this computer's time zone; macOS keeps its own."));
        return;
    };
    match apply_time_zone(agent, &zone, sudo_password, force_zone) {
        Ok(TimeZoneOutcome::Set) => println!("{}", tr!("macOS time zone set to {}.", zone)),
        Ok(TimeZoneOutcome::Unchanged) => println!("{}", tr!("macOS time zone: {}.", zone)),
        Ok(TimeZoneOutcome::KeptUserChoice) => println!(
            "{}", tr!("macOS time zone left as chosen in macOS (host: {}; `wsm trim --force` applies it).", zone)),
        Ok(TimeZoneOutcome::NeedsAdmin) => println!(
            "{}", tr!("macOS needs an administrator password to set its time zone to {}: run `wsm trim --password`.", zone)),
        Ok(TimeZoneOutcome::UnknownZone) => {
            eprintln!("{}", tr!("warning: macOS does not know the time zone {}.", zone))
        }
        Err(e) => eprintln!("{}", tr!("warning: {}", format_args!("{:#}", e))),
    }
}

/// Whether a `wsm run` target names Xcode (`Xcode`, `Xcode.app`, `Xcode-16.4.0`, the bundle id,
/// or a path to an Xcode bundle).
pub fn is_xcode_target(target: &str) -> bool {
    let t = target.trim().trim_end_matches(['/', '\\']).to_ascii_lowercase();
    let name = t.rsplit(['/', '\\']).next().unwrap_or(&t);
    let name = name.strip_suffix(".app").unwrap_or(name);
    name == "xcode"
        || name == "com.apple.dt.xcode"
        || name == "xcode-beta"
        || name
            .strip_prefix("xcode-")
            .and_then(|v| v.chars().next())
            .is_some_and(|c| c.is_ascii_digit())
}

/// Memory below which Xcode runs out of room while indexing or building (WSM uses the same
/// 8 GB guidance).
pub const XCODE_MIN_MEMORY_MB: u64 = 8192;

/// Xcode presents its own license and component dialogs, including after an update.
pub fn prepare_xcode_launch(config: &WsmConfig) {
    if config.vm.memory_mb < XCODE_MIN_MEMORY_MB {
        eprintln!(
            "{}", tr!("warning: macOS has {} MB of memory; Xcode works best with at least {} MB. Change it with `wsm resources --memory {}` and restart macOS (`wsm --shutdown`).", config.vm.memory_mb, XCODE_MIN_MEMORY_MB, XCODE_MIN_MEMORY_MB));
    }
}

/// Tune booted iOS Simulator devices for lighter CPU usage (WSM `wsm-sim-tune.sh` parity).
pub fn cmd_sim_tune(config: &WsmConfig) -> Result<()> {
    let agent = AgentClient::new(&config.daemon.guest_agent_addr);
    if !agent.ping() {
        bail!("{}", tr!("orchard-agent is not reachable at {}.", config.daemon.guest_agent_addr));
    }

    tune_simulators(&agent)
}

pub fn tune_simulators(agent: &AgentClient) -> Result<()> {
    let script = r#"#!/bin/zsh
devices=~/Library/Developer/CoreSimulator/Devices
defaults write com.apple.iphonesimulator ShowChrome -bool false
xcrun simctl list devices booted 2>/dev/null | sed -nE 's/.*\(([0-9A-F-]{36})\) \(Booted\).*/\1/p' | while read -r udid; do
    run() { xcrun simctl spawn "$udid" "$@" >/dev/null 2>&1; }
    run defaults write com.apple.Accessibility ReduceMotionEnabled -bool true
    run defaults write com.apple.Accessibility ReduceTransparencyEnabled -bool true
    run defaults write com.apple.Accessibility EnhancedBackgroundContrastEnabled -bool true
    for s in searchd mediaanalysisd mediaanalysisd.service photoanalysisd suggestd siriknowledged \
             spotlightknowledged spotlightknowledged.updater biomesyncd knowledgeconstructiond \
             intelligenceplatformd intelligencetasksd intelligenceflowd intelligencecontextd callintelligenced; do
        run launchctl disable "system/com.apple.$s"
        run launchctl bootout "system/com.apple.$s"
    done
    # Same marker orchard-agent uses, so it does not tune this device again.
    touch "$devices/$udid/data/Library/Preferences/.orchard-tuned" 2>/dev/null
    echo "TUNED $udid"
done
"#;
    let (code, stdout, stderr) = exec_agent_long(agent, script, Duration::from_secs(60))?;
    let mut count = 0;
    for line in stdout.lines() {
        if let Some(udid) = line.strip_prefix("TUNED ") {
            println!("{}", tr!("Simulator settings updated for {}", udid));
            count += 1;
        } else {
            println!("{line}");
        }
    }
    if !stderr.is_empty() {
        eprint!("{stderr}");
    }
    if code != 0 {
        bail!("{}", tr!("simulator tuning exited with code {}", code));
    }
    println!("{}", tr!("Simulator device frame hidden. Booted devices tuned: {}.", count));
    Ok(())
}

/// Real in-guest `.dmg`, `.pkg`, `.mpkg`, `.zip`, `.xip`, `.tar.*`, or `.app` installer
/// matching `mxhm11cr/WSM`'s `wsm-install.sh`, including optional Xcode first-launch setup.
pub fn cmd_install_live(config: &WsmConfig, host_path: &Path, accept_xcode_license: bool) -> Result<()> {
    let agent = AgentClient::new(&config.daemon.guest_agent_addr);
    if !agent.ping() {
        bail!(
            "{}", tr!("orchard-agent is not reachable at {}. Run `wsm start` and `wsm login` first.", config.daemon.guest_agent_addr));
    }

    let abs = std::fs::canonicalize(host_path)
        .with_context(|| tr!("file not found: {}", host_path.display()))?;
    let file_name = abs
        .file_name()
        .and_then(|s| s.to_str())
        .context(tr!("invalid file name"))?
        .to_string();

    // Stage the file into drops/to-macos under a random ASCII name (so no file name can break
    // the URL); macOS downloads it from wsmd's host bridge at 10.0.2.2:47905.
    let drops_dir = default_data_dir().join("drops").join("to-macos");
    std::fs::create_dir_all(&drops_dir)?;
    let token = wsm_integration::agent::load_or_create_agent_token()?;
    let stage_id = format!("install-{}", wsm_integration::random_token_hex(12)?);
    let staged = drops_dir.join(&stage_id);
    let pkg_name = if abs.is_dir() {
        // A host-side `.app` folder: pack it (tar ships with Windows 10+ and every Linux) so
        // it reaches macOS intact; the guest script unpacks .tar.gz archives.
        println!("{}", tr!("Packing '{}' for transfer...", file_name));
        let parent = abs.parent().context(tr!("bundle has no parent directory"))?;
        let status = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&staged)
            .arg("-C")
            .arg(parent)
            .arg(&file_name)
            .status()
            .context(tr!("failed to run `tar` to pack the bundle"))?;
        if !status.success() {
            bail!("{}", tr!("`tar` could not pack {}", abs.display()));
        }
        format!("{file_name}.tar.gz")
    } else {
        println!("{}", tr!("Staging '{}' to the host bridge...", file_name));
        std::fs::copy(&abs, &staged)
            .with_context(|| tr!("failed to copy {} to {}", abs.display(), staged.display()))?;
        file_name.clone()
    };
    let url = format!(
        "http://10.0.2.2:{}/{token}/to-macos/{stage_id}",
        config.daemon.bridge_drops_port
    );

    let script = build_guest_install_script(accept_xcode_license);
    let b64 = b64_encode(script.as_bytes());
    let run_cmd = format!(
        "f=$(mktemp /tmp/orchard-install.XXXXXX) && printf '%s' '{b64}' | base64 -D > \"$f\" && zsh \"$f\"; rc=$?; rm -f \"$f\"; exit $rc"
    );

    println!("{}", tr!("Installing '{}' inside macOS...", file_name));
    let result = exec_agent_long_env(
        &agent,
        &run_cmd,
        &[("ORCHARD_PKG_NAME", pkg_name.as_str()), ("ORCHARD_PKG_URL", url.as_str())],
        Duration::from_secs(1800),
    );
    let _ = std::fs::remove_file(&staged);
    let (code, stdout, stderr) = result?;
    if !stdout.is_empty() {
        print!("{stdout}");
    }
    if !stderr.is_empty() {
        eprint!("{stderr}");
    }
    if code != 0 {
        bail!("{}", tr!("in-guest installation failed with exit code {}", code));
    }
    Ok(())
}

/// Register HKCU Windows Explorer double-click handlers for `.dmg`, `.pkg`, and `.app`.
pub fn cmd_register_shell() -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        let exe = std::env::current_exe().context(tr!("cannot resolve current wsm.exe path"))?;
        let exe_str = exe.display().to_string();
        let assocs = [
            (".dmg", "Orchard.MacDiskImage", "macOS Disk Image (Orchard)"),
            (".pkg", "Orchard.MacPackage", "macOS Installer Package (Orchard)"),
            (".app", "Orchard.MacAppBundle", "macOS Application Bundle (Orchard)"),
        ];

        for (ext, prog_id, desc) in assocs {
            reg_set_hkcu(&format!("Software\\Classes\\{ext}"), "", prog_id)?;
            reg_set_hkcu(&format!("Software\\Classes\\{prog_id}"), "", desc)?;
            reg_set_hkcu(
                &format!("Software\\Classes\\{prog_id}\\shell\\open\\command"),
                "",
                &format!("\"{exe_str}\" install \"%1\""),
            )?;
            reg_set_hkcu(
                &format!("Software\\Classes\\{prog_id}\\DefaultIcon"),
                "",
                &format!("\"{exe_str}\",0"),
            )?;
        }

        // Notify Explorer shell of updated file associations
        unsafe {
            use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        }
        println!("{}", tr!("Registered Windows Explorer double-click handlers (HKCU) for .dmg, .pkg, and .app."));
        println!("{}", tr!("  Handler: \"{}\" install \"%1\"", exe_str));
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        println!("{}", tr!("Shell file associations on Linux are managed via XDG .desktop entries (`wsm apps --sync-shortcuts`)."));
        Ok(())
    }
}

#[cfg(target_os = "windows")]
fn reg_set_hkcu(subkey: &str, value_name: &str, data: &str) -> Result<()> {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, REG_SZ, RegCloseKey, RegCreateKeyW, RegSetValueExW,
    };
    use windows::core::PCWSTR;

    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val_w: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
    let data_w: Vec<u16> = data.encode_utf16().chain(std::iter::once(0)).collect();
    let data_bytes = unsafe {
        std::slice::from_raw_parts(data_w.as_ptr() as *const u8, data_w.len() * 2)
    };

    unsafe {
        let mut hkey = HKEY::default();
        let rc = RegCreateKeyW(HKEY_CURRENT_USER, PCWSTR(subkey_w.as_ptr()), &mut hkey);
        if rc.is_err() {
            bail!("{}", tr!("failed to create HKCU\\{}: {}", subkey, format_args!("{:?}", rc)));
        }
        let name_ptr = if value_name.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(val_w.as_ptr())
        };
        let set_rc = RegSetValueExW(hkey, name_ptr, None, REG_SZ, Some(data_bytes));
        let _ = RegCloseKey(hkey);
        if set_rc.is_err() {
            bail!("{}", tr!("failed to write HKCU\\{}: {}", subkey, format_args!("{:?}", set_rc)));
        }
    }
    Ok(())
}

/// Fail unless macOS is shut down.
fn ensure_stopped_for_compact(config: &WsmConfig) -> Result<()> {
    // The agent does not answer while macOS is paused or booting, so ask wsmd for the real VM
    // state too.
    if let Some(state) = daemon_vm_state(&config.daemon.control_addr)
        && state != "Stopped"
        && state != "Error"
    {
        bail!("{}", tr!("the macOS VM is {}. Run `wsm stop` before `wsm compact`.", state));
    }
    let agent = AgentClient::new(&config.daemon.guest_agent_addr);
    if agent.ping() {
        bail!("{}", tr!("the macOS runtime is still running. Run `wsm stop` before `wsm compact`."));
    }
    Ok(())
}

/// Compact `macos.qcow2` with zstd compression while the VM is stopped (WSM `RuntimeHost::compact` parity).
pub fn cmd_compact(config: &WsmConfig) -> Result<()> {
    ensure_stopped_for_compact(config)?;
    let disk = &config.vm.disk_image;
    if !disk.is_file() {
        bail!("{}", tr!("macOS disk image not found at {}", disk.display()));
    }
    let hold = hold_disk(disk)?;
    let unchanged = disk_stamp(disk)?;
    let _awake = crate::awake::hold();
    // A sparse image takes less room on the drive than its length says.
    let before = wsm_hypervisor::qcow2::size_on_drive(disk)?;
    let qimg = find_qemu_img(config)?;

    let tmp = disk.with_extension("compact.qcow2");
    let old = disk.with_extension("old.qcow2");
    let _ = std::fs::remove_file(&tmp);

    println!(
        "{}", tr!("Compacting {} ({} GiB) with zstd compression via {}...", disk.display(), format_args!("{:.2}", before as f64 / (1024.0 * 1024.0 * 1024.0)), qimg.display()));

    let status = std::process::Command::new(wsm_core::qemu_path(&qimg))
        .args([
            "convert",
            "-c",
            "-m",
            "8",
            "-W",
            "-O",
            "qcow2",
            "-o",
            "compression_type=zstd",
        ])
        .arg(wsm_core::qemu_path(disk))
        .arg(wsm_core::qemu_path(&tmp))
        .status()
        .context(tr!("failed to run qemu-img convert"))?;

    if !status.success() {
        let _ = std::fs::remove_file(&tmp);
        bail!("{}", tr!("qemu-img convert failed with {}", status));
    }

    let check = std::process::Command::new(wsm_core::qemu_path(&qimg))
        .args(["check", "-q"])
        .arg(wsm_core::qemu_path(&tmp))
        .status()
        .context(tr!("failed to run qemu-img check"))?;
    if !check.success() {
        let _ = std::fs::remove_file(&tmp);
        bail!("{}", tr!("compacted image failed integrity check"));
    }

    // qemu-img leaves its output in the PC's memory. The original goes only once the new disk is
    // on the drive, or a power cut could leave neither.
    println!("{}", tr!("Writing the compacted disk to the drive..."));
    if let Err(e) = flush_to_drive(&tmp) {
        let _ = std::fs::remove_file(&tmp);
        bail!("{}", tr!("could not write the compacted disk to the drive, so the original stays: {}", e));
    }
    // The hold does not reach a QEMU on Linux or in WSL.
    if disk_stamp(disk)? != unchanged {
        let _ = std::fs::remove_file(&tmp);
        bail!("{}", tr!("the macOS disk changed while it was compacted, so it was not replaced. Shut macOS down and try again."));
    }
    // Nor does the stamp tell of a macOS that started during the check above and wrote nothing
    // yet. It would go on with the file that is deleted below.
    if let Err(e) = ensure_stopped_for_compact(config) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }

    let _ = std::fs::remove_file(&old);
    rename_held(disk, &old).context(tr!("failed to move original disk aside (is it in use?)"))?;
    if let Err(e) = rename_held(&tmp, disk) {
        if rename_held(&old, disk).is_err() {
            bail!("{}", tr!("failed to put compacted disk into place: {}. The original disk is now {}: rename it to {}.", e, old.display(), disk.display()));
        }
        bail!("{}", tr!("failed to put compacted disk into place: {}", e));
    }
    #[cfg(unix)]
    if let Some(dir) = disk.parent() {
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    }
    drop(hold);
    let _ = std::fs::remove_file(&old);

    let after = wsm_hypervisor::qcow2::size_on_drive(disk)?;
    println!(
        "{}", tr!("Compaction complete: {} GiB -> {} GiB (saved {} GiB).", format_args!("{:.2}", before as f64 / (1024.0 * 1024.0 * 1024.0)), format_args!("{:.2}", after as f64 / (1024.0 * 1024.0 * 1024.0)), format_args!("{:.2}", before.saturating_sub(after) as f64 / (1024.0 * 1024.0 * 1024.0))));
    print_kept_installers();
    Ok(())
}

/// Wait until everything written to `path` is on the drive itself.
fn flush_to_drive(path: &Path) -> std::io::Result<()> {
    // Windows flushes only a file that is open for writing.
    std::fs::File::options().write(true).open(path)?.sync_all()
}

/// The length and the time of the last change of `disk`.
fn disk_stamp(disk: &Path) -> std::io::Result<(u64, std::time::SystemTime)> {
    let meta = std::fs::metadata(disk)?;
    Ok((meta.len(), meta.modified()?))
}

/// Keep `disk` for this command until the file is dropped: on Windows no program can open it for
/// writing, and nowhere can a second `wsm compact` hold it. It can still be read and renamed. On
/// Linux, QEMU's own locks keep macOS off a disk that qemu-img reads.
pub fn hold_disk(disk: &Path) -> Result<std::fs::File> {
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
        options.share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0);
    }
    const SHARING_VIOLATION: i32 = 32;
    let file = match options.open(disk) {
        Err(e) if cfg!(windows) && e.raw_os_error() == Some(SHARING_VIOLATION) => None,
        opened => Some(opened.with_context(|| tr!("failed to read {}", disk.display()))?),
    };
    file.filter(lock_for_compact)
        .with_context(|| tr!("{} is in use, by macOS or another `wsm compact`. Try again when it has stopped.", disk.display()))
}

/// `false` when another `wsm compact` has the lock. A file system without locks does without.
#[cfg(unix)]
fn lock_for_compact(file: &std::fs::File) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor is open for as long as `file` is borrowed.
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    locked == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::WouldBlock
}

#[cfg(windows)]
fn lock_for_compact(file: &std::fs::File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{ERROR_LOCK_VIOLATION, HANDLE};
    use windows::Win32::Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx};
    use windows::Win32::System::IO::OVERLAPPED;
    // One byte far behind the end of any image: nobody can read a locked byte.
    let mut at = OVERLAPPED::default();
    at.Anonymous.Anonymous.OffsetHigh = i32::MAX as u32;
    // SAFETY: the handle is open for as long as `file` is borrowed, and the call does not wait.
    let locked = unsafe {
        LockFileEx(HANDLE(file.as_raw_handle()), LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY, None, 1, 0, &mut at)
    };
    !locked.is_err_and(|e| e.code() == ERROR_LOCK_VIOLATION.to_hresult())
}

/// What to run in macOS for it to use the space its disk grew by (after reims-ctl's `resize`).
/// No comments: macOS's zsh takes none in a command that is typed. The disk's number changes
/// between starts.
const USE_GROWN_DISK: &str = "  D=$(diskutil info / | awk '/Physical Store/ {print $NF}'); echo $D
  diskutil repairDisk ${D%s*}
  diskutil apfs resizeContainer $D 0";

/// `wsm resources --disk-gb`: make the disk image larger. It never gets smaller, as that would cut
/// off the end of macOS's volume.
pub async fn cmd_grow_disk(config: &WsmConfig, disk_gb: u64) -> Result<()> {
    use wsm_hypervisor::VmState;
    let disk = &config.vm.disk_image;
    if !disk.is_file() {
        bail!("{}", tr!("macOS disk image not found at {}", disk.display()));
    }
    if !matches!(crate::wsl::instance_state(config).await, VmState::Stopped | VmState::Error)
        || AgentClient::new(&config.daemon.guest_agent_addr).ping()
    {
        bail!("{}", tr!("shut macOS down first (`wsm --shutdown`)"));
    }
    let (from, to) = grow_disk(&find_qemu_img(config)?, disk, disk_gb)?;
    println!("{}", tr!("The macOS disk grew from {} to {} GiB. To let macOS use the space, run these commands in one Terminal window in macOS, one at a time:", from, to));
    println!("{USE_GROWN_DISK}");
    println!("{}", tr!("The first finds the partition that macOS is on. The second fits the partition map to the new size: it warns that it may erase a small partition, answer y. The third gives macOS the space. Without the second, it changes nothing, although it says that it finished."));
    Ok(())
}

/// Grow the image to `disk_gb` GiB. Returns the old and the new size in GiB.
fn grow_disk(qemu_img: &Path, disk: &Path, disk_gb: u64) -> Result<(u64, u64)> {
    const LARGEST_GB: u64 = 8192;
    let now = wsm_hypervisor::qcow2::virtual_size(disk)
        .with_context(|| tr!("failed to read {}", disk.display()))?;
    if disk_gb > LARGEST_GB || disk_gb << 30 <= now {
        bail!("{}", tr!("the macOS disk has {} GiB and can only grow, up to {} GiB", now >> 30, LARGEST_GB));
    }
    let out = std::process::Command::new(wsm_core::qemu_path(qemu_img))
        .args(["resize", "-q", "-f", "qcow2"])
        .arg(wsm_core::qemu_path(disk))
        .arg((disk_gb << 30).to_string())
        .output()
        .with_context(|| tr!("could not make the macOS disk larger"))?;
    if !out.status.success() {
        bail!("{}: {}", tr!("could not make the macOS disk larger"), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok((now >> 30, disk_gb))
}

/// `wsm compact --free-space`: have macOS name every block it does not use, so that the disk image
/// can give them up. macOS does this by itself for files deleted now, but not for those deleted
/// before the disk supported it.
pub fn cmd_free_space(config: &WsmConfig) -> Result<()> {
    let agent = AgentClient::new(&config.daemon.guest_agent_addr);
    if !agent.ping() {
        bail!("{}", tr!("orchard-agent is not reachable at {}. Start and sign in to macOS first.", config.daemon.guest_agent_addr));
    }
    let script = b64_encode(include_bytes!("free_space.pl"));
    let command = format!("printf '%s' '{script}' | base64 -D | /usr/bin/perl; rc=$?; sync; sleep 3; exit $rc");
    let (code, stdout, stderr) = exec_agent_long_env(&agent, &command, &[], Duration::from_secs(300))?;
    let freed: u64 = stdout.trim().parse().unwrap_or(0);
    if code != 0 || freed == 0 {
        bail!("{}", tr!("macOS could not free its unused space: {}", if stderr.trim().is_empty() { "less than 5 GiB is free" } else { stderr.trim() }));
    }
    println!("{}", tr!("Freed the {} GiB that macOS does not use. The disk image gets smaller by the next time macOS stops (`wsm stop`).", gib(freed)));
    Ok(())
}

/// The files of Apple's full installers in `dir`: the packages, their descriptions and unfinished
/// downloads. Nothing else that is in the folder.
fn installer_files(dir: &Path) -> Vec<(PathBuf, u64)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    rd.flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("InstallAssistant-")
                && [".pkg", ".json", ".part", ".done"].iter().any(|end| name.ends_with(end))
        })
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            m.is_file().then(|| (e.path(), m.len()))
        })
        .collect()
}

fn gib(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1u64 << 30) as f64)
}

/// Say how much room the kept installers take, if there are any.
pub fn print_kept_installers() {
    let bytes: u64 = installer_files(&crate::installer_cache_dir()).iter().map(|(_, n)| n).sum();
    if bytes >= 1 << 30 {
        println!("{}", tr!("Apple's macOS installer is kept for later installs and takes {} GiB. `wsm compact --installers` deletes it.", gib(bytes)));
    }
}

/// `wsm compact --installers`: delete the downloaded full installers. A later install downloads
/// the one it needs again.
pub fn cmd_delete_installers(config: &WsmConfig) -> Result<()> {
    if wsm_core::setup_state::setup_in_progress(&config.data_dir()) {
        bail!("{}", tr!("a macOS install is running and may need the installer. Try again when it has finished."));
    }
    let dir = crate::installer_cache_dir();
    let mut freed = 0;
    for (path, bytes) in installer_files(&dir) {
        std::fs::remove_file(&path).with_context(|| tr!("could not delete {}", path.display()).to_string())?;
        freed += bytes;
    }
    println!("{}", tr!("Deleted {} GiB of macOS installers from {}.", gib(freed), dir.display()));
    Ok(())
}

/// Export a redacted diagnostic report to Desktop / logs directory (WSM `export_diagnostics` parity).
pub fn cmd_diagnostics(config: &WsmConfig, cfg_path: &Path) -> Result<()> {
    let caps = detect_host_capabilities();
    let vk = probe_vulkan();
    let data_dir = config.data_dir();
    let logs_dir = data_dir.join("logs");
    std::fs::create_dir_all(&logs_dir)?;

    let mut report = String::new();
    report.push_str("Orchard (wsm-rs) Diagnostic Report\n\n");
    report.push_str(&format!("OS:                {} ({})\n", caps.os_version, caps.arch));
    report.push_str(&format!("Logical CPUs:      {}\n", caps.logical_cpus));
    report.push_str(&format!(
        "Host RAM:          {} MB total, {} MB available\n",
        caps.total_memory_mb, caps.available_memory_mb
    ));
    report.push_str(&format!(
        "Hypervisor:        {:?} (available={})\n",
        caps.hypervisor, caps.hypervisor_available
    ));
    report.push_str(&format!(
        "reims-vgpu:        available={} rom={:?}\n",
        caps.reims_vgpu_available, caps.reims_rom_path
    ));
    report.push_str(&format!(
        "Vulkan:            loader={} api={:?} hw_ready={}\n",
        vk.loader_found, vk.instance_api_version, vk.hardware_acceleration_ready
    ));
    report.push_str(&format!("QEMU Path:         {:?}\n", caps.qemu_path));
    report.push_str(&format!("Display Server:    {}\n", caps.display_server));
    report.push_str(&format!("Audio Backend:     {}\n", caps.audio_backend));

    if let Some(clock) = wsm_core::preflight::clock_source() {
        report.push_str(&format!("Clock source:      {clock}\n"));
    }
    if let Some(interrupts) = wsm_core::preflight::kvm_interrupts() {
        report.push_str(&format!("KVM interrupts:    {interrupts}\n"));
    }

    report.push_str("\n== wsm.toml ==\n");
    report.push_str(&read_tail(cfg_path, 16 * 1024));

    for log_name in ["qemu.log", "qemu-previous.log", "reims60-qemu.log", "reims-qemu.log", "reims60-serial.log"] {
        let p = logs_dir.join(log_name);
        if p.is_file() {
            report.push_str(&format!("\n== {log_name} (tail) ==\n"));
            report.push_str(&read_tail(&p, 32 * 1024));
        }
    }

    // On WSL's KVM, macOS does not run on reims-vgpu.
    if let Some(check) = crate::gpu_check::command(config, caps.hypervisor == HypervisorKind::WslKvm) {
        println!("{}", tr!("Checking that the GPU computes and decodes correctly. This takes some seconds, 90 at most..."));
        report.push_str("\n== GPU check ==\n");
        report.push_str(&crate::gpu_check::report(check));
    }

    #[cfg(windows)]
    if let Some(data) = std::env::var_os("ProgramData") {
        report.push_str("\n== GPU hangs reported by Windows (LiveKernelEvent 141 and 117) ==\n");
        report.push_str(&gpu_hang_reports(&Path::new(&data).join(r"Microsoft\Windows\WER")));
    }

    // The file does not say when the panic was.
    if let Some(panic) = wsm_core::firmware_vars::last_panic_in(&config.vm.ovmf_vars) {
        report.push_str(&format!("\n== macOS kernel panic (the last one, maybe from an earlier start) ==\n{panic}\n"));
    }

    let agent = AgentClient::new(&config.daemon.guest_agent_addr);
    report.push_str("\n== Guest Agent ==\n");
    if agent.ping() {
        let apps = agent.list_installed_apps().unwrap_or_default();
        let wins = agent.list_windows().unwrap_or_default();
        report.push_str(&format!(
            "Status: ONLINE (apps={}, open_windows={})\n",
            apps.len(),
            wins.len()
        ));
    } else {
        report.push_str("Status: OFFLINE\n");
    }

    let username = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default();
    let profile = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default();
    let apple_accounts = config.apple_id.account.clone().into_iter().chain(std::env::var("WSM_APPLE_ID").ok()).collect();
    let clean = crate::redact::Private { username, profile, apple_accounts }.redact(&report);

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let fname = format!("Orchard-diagnostics-{stamp}.txt");
    let out_path = directories::UserDirs::new()
        .and_then(|u| u.desktop_dir().map(|d| d.join(&fname)))
        .filter(|p| p.parent().map(|d| d.is_dir()).unwrap_or(false))
        .unwrap_or_else(|| logs_dir.join(&fname));

    std::fs::write(&out_path, clean)?;
    println!("{}", tr!("Exported redacted diagnostic report to {}", out_path.display()));
    Ok(())
}

/// The newest reports Windows keeps under `wer` of a GPU engine (141) or a whole GPU (117) that
/// hung: it resets the GPU and says nothing to the program. A report that was sent moves from the
/// queue to the archive, so its folder's creation time is when the GPU hung.
#[cfg(any(windows, test))]
fn gpu_hang_reports(wer: &Path) -> String {
    let mut found = Vec::new();
    let mut unreadable = String::new();
    for folder in ["ReportQueue", "ReportArchive"] {
        let entries = match std::fs::read_dir(wer.join(folder)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                unreadable.push_str(&format!("{folder} could not be read: {e}\n"));
                continue;
            }
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("Kernel_141_") || name.starts_with("Kernel_117_") {
                let when = entry
                    .metadata()
                    .and_then(|m| m.created().or_else(|_| m.modified()))
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs());
                found.push((when, name));
            }
        }
    }
    found.sort_by(|a, b| b.cmp(a));
    let mut text: String = found
        .iter()
        .take(20)
        .map(|(when, name)| format!("{}  {name}\n", crate::provision::utc_stamp(*when)))
        .collect();
    if found.is_empty() && unreadable.is_empty() {
        text.push_str("none\n");
    }
    text + &unreadable
}

/// What `wsm autologin` runs in macOS. The preferences stay readable for everyone (macOS's own
/// mode): loginwindow cannot use the automatic login in a file only root can read, and with the
/// `umask` for the password file `defaults` may create one (after WSM PR #344).
fn autologin_script(disable: bool) -> &'static str {
    if disable {
        "S() { printf '%s\\n' \"$ORCHARD_PW\" | sudo -S -p '' \"$@\"; }; \
         S defaults delete /Library/Preferences/com.apple.loginwindow autoLoginUser 2>/dev/null || true; \
         S rm -f /etc/kcpassword && echo 'Automatic login disabled.'"
    } else {
        "set -e; umask 077; S() { printf '%s\\n' \"$ORCHARD_PW\" | sudo -S -p '' \"$@\"; }; \
         kc=$(mktemp /tmp/orchard.kc.XXXXXX); printf '%s' \"$ORCHARD_KC_B64\" | base64 -D > \"$kc\"; \
         S mv \"$kc\" /etc/kcpassword; S chmod 600 /etc/kcpassword; S chown root:wheel /etc/kcpassword; \
         S defaults write /Library/Preferences/com.apple.loginwindow autoLoginUser -string \"$ORCHARD_USER\"; \
         S defaults write /Library/Preferences/com.apple.loginwindow DisableScreenLock -bool true; \
         S chmod 644 /Library/Preferences/com.apple.loginwindow.plist; \
         echo \"Automatic login enabled for $ORCHARD_USER.\""
    }
}

/// Configure hands-free macOS automatic login (`/etc/kcpassword` + `autoLoginUser`).
pub fn cmd_autologin(
    config: &WsmConfig,
    user: &str,
    password: &str,
    disable: bool,
) -> Result<()> {
    let agent = AgentClient::new(&config.daemon.guest_agent_addr);
    if !agent.ping() {
        bail!("{}", tr!("orchard-agent is not reachable at {}. Sign in to macOS first.", config.daemon.guest_agent_addr));
    }

    // Secrets travel in the exec environment ($ORCHARD_PW, $ORCHARD_KC_B64), never in a
    // command line other macOS users could see with `ps`.
    let kc_b64 = b64_encode(&encode_kcpassword(password));
    let cmd = autologin_script(disable);
    let env = [
        ("ORCHARD_PW", password),
        ("ORCHARD_KC_B64", kc_b64.as_str()),
        ("ORCHARD_USER", user),
    ];
    let (code, stdout, stderr) = exec_agent_long_env(&agent, cmd, &env, Duration::from_secs(60))?;
    if !stdout.is_empty() {
        print!("{stdout}");
    }
    if !stderr.is_empty() {
        eprint!("{stderr}");
    }
    if code != 0 {
        bail!("{}", tr!("failed to configure macOS automatic login (exit {})", code));
    }
    Ok(())
}

/// macOS major version Orchard upgrades to by default: 26 Tahoe, the newest release an Intel
/// (x86_64) Mac runs.
const UPGRADE_MAJOR: u32 = 26;

/// The newest version of `major` in `softwareupdate --list-full-installers` output, whose
/// lines read `* Title: macOS Tahoe, Version: 26.2, Size: 17021340KiB, Build: 25C56, ...`.
fn newest_full_installer(list: &str, major: u32) -> Option<String> {
    list.lines()
        .filter_map(|l| l.split("Version: ").nth(1)?.split(',').next())
        .map(str::trim)
        .filter_map(|v| {
            let parts: Vec<u32> = v.split('.').map(str::parse).collect::<Result<_, _>>().ok()?;
            (parts.first() == Some(&major)).then(|| (parts, v.to_string()))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, v)| v)
}

/// The name Apple gives the installer app of a major version (`Install macOS <name>.app`).
fn installer_app_name(major: u32) -> Option<&'static str> {
    Some(match major {
        26 => "Tahoe",
        15 => "Sequoia",
        14 => "Sonoma",
        13 => "Ventura",
        12 => "Monterey",
        _ => return None,
    })
}

fn major_of(version: &str) -> Option<u32> {
    version.trim().split('.').next()?.parse().ok()
}

/// `sudo` for scripts run through orchard-agent: with the account password `wsm install-os`
/// created (read from `$ORCHARD_SUDO_PW`, never from the script or a command line) when it is on
/// the host, else passwordless sudo (which install-os also sets up).
fn guest_sudo(config: &WsmConfig) -> (Option<String>, &'static str) {
    let password = std::fs::read_to_string(wsm_core::setup_state::account_file_path(&config.data_dir()))
        .ok()
        .and_then(|t| serde_json::from_str::<crate::provision::AccountFile>(&t).ok())
        .map(|a| a.password);
    let sudo = if password.is_some() { "printf '%s\\n' \"$ORCHARD_SUDO_PW\" | sudo -S -p ''" } else { "sudo -n" };
    (password, sudo)
}

/// QMP ids of the installer disk `wsm upgrade-macos` plugs into the running VM.
const UPGRADE_NODE: &str = "orchard-upgrade";

fn unplug_upgrade_disk(qmp: &mut wsm_hypervisor::BlockingQmp) {
    let _ = qmp.execute("device_del", Some(serde_json::json!({ "id": UPGRADE_NODE })));
    for _ in 0..20 {
        if qmp.execute("blockdev-del", Some(serde_json::json!({ "node-name": UPGRADE_NODE }))).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Shell script for macOS: find the plugged-in disk of exactly `size` bytes (rounded up to a
/// sector), copy the package off it, eject it, and expand the package into `app` like
/// `orchard_stage_installer` does in Recovery.
fn stage_installer_script(sudo: &str, size: u64, app: &str) -> String {
    format!(
        r#"S() {{ {sudo} "$@"; }}
N={size}; D=; i=0
while [ -z "$D" ] && [ $i -lt 30 ]; do
  for d in $(diskutil list | grep '^/dev/disk' | cut -d' ' -f1); do
    b=$(diskutil info -plist "$d" 2>/dev/null | plutil -extract TotalSize raw -o - - 2>/dev/null)
    [ -n "$b" ] && [ "$b" -ge "$N" ] && [ "$b" -lt $((N + 512)) ] && D=$d
  done
  [ -n "$D" ] || {{ sleep 2; i=$((i + 1)); }}
done
[ -n "$D" ] || {{ echo "the installer disk did not appear in macOS"; exit 3; }}
P=/Users/Shared/OrchardInstallAssistant.pkg
rm -f "$P"
S dd if="/dev/r${{D#/dev/}}" bs=8m 2>/dev/null | head -c "$N" > "$P"
G=$(stat -f %z "$P" 2>/dev/null)
S diskutil eject "$D" >/dev/null 2>&1
[ "$G" = "$N" ] || {{ echo "copied ${{G:-0}} of $N bytes"; rm -f "$P"; exit 1; }}
S installer -pkg "$P" -target / >/tmp/orchard-installer.log 2>&1 || {{ cat /tmp/orchard-installer.log; rm -f "$P"; exit 1; }}
A='{app}'
[ -x "$A/Contents/Resources/startosinstall" ] || {{ echo "the package did not write $A"; rm -f "$P"; exit 1; }}
SS="$A/Contents/SharedSupport"
if [ ! -s "$SS/SharedSupport.dmg" ]; then
  S mkdir -p "$SS" && S ln -f "$P" "$SS/SharedSupport.dmg" && S chmod 644 "$SS/SharedSupport.dmg" || {{ rm -f "$P"; exit 1; }}
fi
rm -f "$P"
[ "$(stat -f %z "$SS/SharedSupport.dmg")" = "$N" ] || {{ echo "SharedSupport.dmg has the wrong size"; exit 1; }}
echo ready"#
    )
}

/// Get Apple's newest macOS 26 installer on the host (downloaded over several connections,
/// checked against Apple's integrity data and kept for later, like `wsm install-os`), plug it
/// into the running VM as a read-only USB disk and expand it into `app` inside macOS. This
/// avoids downloading 17 GB through the VM's slower network. Returns the installer's version.
async fn stage_host_installer(
    config: &WsmConfig,
    agent: &AgentClient,
    sudo: &str,
    env: &[(&str, &str)],
    app: &str,
) -> Result<String> {
    use wsm_integration::apple_recovery::MacOsRelease;
    let release = MacOsRelease::Tahoe;
    let (pkg, size) = crate::prepare_full_installer(release)
        .await
        .ok_or_else(|| anyhow::anyhow!("{}", tr!("Apple's installer could not be downloaded on this PC")))?;
    let version = wsm_integration::apple_installer::cached(&crate::installer_cache_dir(), release)
        .into_iter()
        .find(|(p, _)| *p == pkg)
        .map_or_else(|| UPGRADE_MAJOR.to_string(), |(_, m)| m.installer.version);

    // QEMU inside WSL 2 reads the Windows file through /mnt/<drive>.
    let in_wsl = matches!(
        wsm_daemon::send_daemon_request(&config.daemon.control_addr, &wsm_daemon::DaemonRequest::Status).await,
        Ok(wsm_daemon::DaemonResponse::Status(st)) if st.backend == wsm_hypervisor::VmBackendKind::QemuWslKvm
    );
    let file = if in_wsl { wsm_core::wsl::linux_path(&pkg) } else { pkg.display().to_string() };

    println!("{}", tr!("Plugging the installer into macOS as a disk and copying it (no download inside macOS)..."));
    {
        let mut qmp = crate::apple_id::connect_qmp(config)?;
        unplug_upgrade_disk(&mut qmp);
        qmp.execute(
            "blockdev-add",
            Some(serde_json::json!({
                "driver": "raw", "node-name": UPGRADE_NODE, "read-only": true,
                "file": { "driver": "file", "filename": file, "read-only": true }
            })),
        )
        .map_err(|e| anyhow::anyhow!("{}", tr!("QEMU could not open {}: {}", file, e)))?;
        if let Err(e) = qmp.execute(
            "device_add",
            Some(serde_json::json!({ "driver": "usb-storage", "id": UPGRADE_NODE, "drive": UPGRADE_NODE, "bus": "xhci.0" })),
        ) {
            unplug_upgrade_disk(&mut qmp);
            bail!("{}", tr!("QEMU could not plug in the installer disk: {}", e));
        }
    }
    let started = std::time::Instant::now();
    let result = exec_agent_long_env(agent, &stage_installer_script(sudo, size, app), env, Duration::from_secs(7200));
    if let Ok(mut qmp) = crate::apple_id::connect_qmp(config) {
        unplug_upgrade_disk(&mut qmp);
    }
    let (code, stdout, stderr) = result?;
    if code != 0 {
        bail!("{} {}", stdout.trim(), stderr.trim());
    }
    println!(
        "{}", tr!("      {} is ready ({} GiB in {} s).", app, format_args!("{:.1}", size as f64 / (1u64 << 30) as f64), started.elapsed().as_secs()));
    Ok(version)
}

/// `wsm upgrade-macos`: put Apple's full installer for the newest macOS 26 (or `--version`) into
/// macOS and start the in-place upgrade. `--list` only lists, `--fetch` only downloads.
pub async fn cmd_upgrade_macos(
    config: &WsmConfig,
    version: Option<String>,
    fetch_only: bool,
    list_only: bool,
    accept_license: bool,
) -> Result<()> {
    if let Some(v) = version.as_deref()
        && wsm_integration::apple_recovery::is_apple_silicon_only(v)
    {
        bail!("{}", wsm_integration::apple_recovery::APPLE_SILICON_ONLY);
    }
    let agent = AgentClient::new(&config.daemon.guest_agent_addr);
    if !agent.ping() {
        bail!(
            "{}", tr!("orchard-agent is not reachable at {}. Start and sign in to macOS first.", config.daemon.guest_agent_addr));
    }

    let (_, current, _) = exec_agent_long(&agent, "sw_vers -productVersion", Duration::from_secs(30))?;
    let current = current.trim().to_string();
    if version.is_none() && !list_only && major_of(&current).is_some_and(|m| m >= UPGRADE_MAJOR) {
        println!("{}", tr!("macOS {} is already installed; nothing to upgrade.", current));
        return Ok(());
    }
    if list_only {
        let (code, listing, stderr) =
            exec_agent_long(&agent, "softwareupdate --list-full-installers 2>&1", Duration::from_secs(120))?;
        print!("{listing}");
        if !stderr.is_empty() {
            eprint!("{stderr}");
        }
        if code != 0 {
            bail!("{}", tr!("softwareupdate exited with code {}", code));
        }
        return Ok(());
    }
    println!("{}", tr!("macOS {} is installed.", current));

    // The installer (about 17.5 GB) and the upgrade itself need room on the system volume.
    let (_, free, _) = exec_agent_long(&agent, "df -g / | awk 'NR==2 {print $4}'", Duration::from_secs(30))?;
    if let Ok(gb) = free.trim().parse::<u64>()
        && gb < 40
    {
        bail!(
            "{}", tr!("macOS has {} GB free; the upgrade needs about 40 GB. Free some space in macOS and run `wsm upgrade-macos` again.", gb));
    }

    let (password, sudo) = guest_sudo(config);
    let env: Vec<(&str, &str)> = password.as_deref().map(|p| vec![("ORCHARD_SUDO_PW", p)]).unwrap_or_default();
    let has_app = |app: &str| -> Result<bool> {
        let (c, _, _) = exec_agent_long(&agent, &format!("test -x '{app}/Contents/Resources/startosinstall'"), Duration::from_secs(30))?;
        Ok(c == 0)
    };

    // Default: the newest macOS 26, fetched on the host and handed to macOS as a disk. A chosen
    // --version, or a failure on that path, uses Software Update inside macOS instead.
    let mut ready: Option<(String, String)> = None; // (version, app)
    if version.is_none() {
        let app = format!("/Applications/Install macOS {}.app", installer_app_name(UPGRADE_MAJOR).unwrap_or("Tahoe"));
        if has_app(&app)? {
            println!("{}", tr!("{} is already in macOS; using it.", app));
            ready = Some((UPGRADE_MAJOR.to_string(), app));
        } else {
            match stage_host_installer(config, &agent, sudo, &env, &app).await {
                Ok(v) => ready = Some((v, app)),
                Err(e) => println!("{}", tr!("      Could not hand the installer to macOS ({}); downloading it inside macOS instead.", format_args!("{:#}", e))),
            }
        }
    }
    let (target, app) = match ready {
        Some(r) => r,
        None => {
            println!("{}", tr!("Asking Apple Software Update for full installers..."));
            let (_, listing, _) =
                exec_agent_long(&agent, "softwareupdate --list-full-installers 2>&1", Duration::from_secs(120))?;
            let target = match version {
                Some(v) => v.trim().to_string(),
                None => newest_full_installer(&listing, UPGRADE_MAJOR).ok_or_else(|| {
                    anyhow::anyhow!("{}", tr!("Apple Software Update offered no macOS {} installer to this Mac:\n{}", UPGRADE_MAJOR, listing))
                })?,
            };
            let major = major_of(&target).ok_or_else(|| anyhow::anyhow!("{}", tr!("'{}' is not a macOS version", target)))?;
            let app_name =
                installer_app_name(major).ok_or_else(|| anyhow::anyhow!("{}", tr!("Orchard cannot upgrade to macOS {}", major)))?;
            let app = format!("/Applications/Install macOS {app_name}.app");
            if has_app(&app)? {
                println!("{}", tr!("{} is already in macOS; using it.", app));
            } else {
                println!("{}", tr!("Downloading macOS {} from Apple inside macOS (about 17.5 GB; this can take a while)...", target));
                let cmd = format!(
                    "softwareupdate --fetch-full-installer --full-installer-version '{}' 2>&1",
                    target.replace('\'', "")
                );
                // 7200 s is the longest command orchard-agent runs.
                let (code, stdout, stderr) = exec_agent_long(&agent, &cmd, Duration::from_secs(7200))?;
                print!("{stdout}");
                if !stderr.is_empty() {
                    eprint!("{stderr}");
                }
                if code != 0 {
                    bail!("{}", tr!("downloading the macOS {} installer failed (exit {})", target, code));
                }
            }
            (target, app)
        }
    };
    if fetch_only {
        println!("{}", tr!("{} is ready. Run `wsm upgrade-macos` to install it.", app));
        return Ok(());
    }

    // startosinstall --agreetolicense accepts Apple's licence on the user's behalf.
    let major = major_of(&target).unwrap_or(UPGRADE_MAJOR);
    let release = wsm_integration::apple_recovery::MacOsRelease::parse(&major.to_string())?;
    crate::ensure_macos_license_accepted(&config.data_dir(), release.slug(), accept_license)?;

    let script = format!(
        "{sudo} -b '{app}/Contents/Resources/startosinstall' --agreetolicense --nointeraction --forcequitapps \
         >/tmp/orchard-upgrade.log 2>&1 || exit $?; sleep 20; \
         if pgrep -x startosinstall >/dev/null; then echo started; else cat /tmp/orchard-upgrade.log; exit 1; fi"
    );
    let (code, stdout, stderr) = exec_agent_long_env(&agent, &script, &env, Duration::from_secs(120))?;
    if code != 0 {
        bail!(
            "{}", tr!("the macOS installer did not start (exit {}):\n{}{}", code, stdout.trim(), stderr.trim()));
    }
    println!(
        "{}", tr!("The upgrade to macOS {} has started. macOS prepares it, restarts on its own and installs;\nthis usually takes 30 to 60 minutes. Leave the VM running. Check progress with `wsm view`, and\nafterwards `wsm exec sw_vers` should report {}.", target, target));
    Ok(())
}

fn b64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub(crate) fn find_qemu_img(config: &WsmConfig) -> Result<PathBuf> {
    let exe = if cfg!(target_os = "windows") {
        "qemu-img.exe"
    } else {
        "qemu-img"
    };
    if let Some(q) = &config.vm.qemu_binary
        && let Some(dir) = q.parent() {
            let cand = dir.join(exe);
            if cand.is_file() {
                return Ok(cand);
            }
        }
    let data_rt = default_data_dir().join("runtime");
    for cand in [
        data_rt.join("reims-vgpu").join("qemu").join("bin").join(exe),
        PathBuf::from(exe),
    ] {
        if cand.is_file() {
            return Ok(cand);
        }
    }
    Ok(PathBuf::from(exe))
}

fn read_tail(path: &Path, max_bytes: usize) -> String {
    std::fs::File::open(path)
        .and_then(|f| read_suffix(f, max_bytes as u64))
        .unwrap_or_else(|_| "(missing)\n".to_string())
}

fn read_suffix(mut file: impl std::io::Read + std::io::Seek, limit: u64) -> std::io::Result<String> {
    use std::io::{Read, SeekFrom};
    let len = file.seek(SeekFrom::End(0))?;
    let size = len.min(limit);
    file.seek(SeekFrom::Start(len - size))?;
    let mut bytes = Vec::new();
    file.take(size).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[test]
fn diagnostics_read_only_the_requested_suffix() {
    use std::io::Cursor;
    let data = b"0123456789";
    assert_eq!(read_suffix(Cursor::new(data), 4).unwrap(), "6789");
    assert_eq!(read_suffix(Cursor::new(data), 0).unwrap(), "");
    assert_eq!(read_suffix(Cursor::new(data), 64).unwrap(), "0123456789");
}

#[test]
fn diagnostics_list_only_gpu_hang_reports() {
    let wer = std::env::temp_dir().join(format!("wsm-wer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&wer);
    assert_eq!(gpu_hang_reports(&wer), "none\n");
    for folder in [
        "ReportQueue/Kernel_141_abc",
        "ReportArchive/Kernel_117_def",
        "ReportArchive/Kernel_1a8_ghi",
        "ReportQueue/AppCrash_jkl",
    ] {
        std::fs::create_dir_all(wer.join(folder)).unwrap();
    }
    let text = gpu_hang_reports(&wer);
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(text.contains("  Kernel_141_abc\n") && text.contains("  Kernel_117_def\n"), "{text}");
    let _ = std::fs::remove_dir_all(&wer);
}

fn exec_agent_long(
    agent: &AgentClient,
    script: &str,
    timeout: Duration,
) -> Result<(i32, String, String)> {
    exec_agent_long_env(agent, script, &[], timeout)
}

fn exec_agent_long_env(
    agent: &AgentClient,
    script: &str,
    env: &[(&str, &str)],
    timeout: Duration,
) -> Result<(i32, String, String)> {
    let r = agent.exec_shell_env(script, env, timeout)?;
    if r.timed_out {
        bail!("{}", tr!("macOS command timed out after {}s", timeout.as_secs()));
    }
    Ok((r.exit_code, r.stdout, r.stderr))
}

fn build_guest_trim_script(sudo_password: Option<&str>, force: bool) -> String {
    // The password (if any) arrives in $ORCHARD_SUDO_PW from the exec environment, so it is
    // never written into this script file or into any process's arguments.
    let sudo_prefix = if sudo_password.is_some() {
        "S() { printf '%s\\n' \"$ORCHARD_SUDO_PW\" | sudo -S -p '' \"$@\" 2>/dev/null; }".to_string()
    } else {
        "S() { sudo -n \"$@\" 2>/dev/null; }".to_string()
    };
    let force_flag = if force { "1" } else { "0" };
    format!(
        r#"#!/bin/zsh
{sudo_prefix}
FORCE={force_flag}
U=$(id -u)

# Keep Dock hidden out of captured app window pixels
defaults write com.apple.dock autohide -bool true
defaults write com.apple.dock autohide-delay -float 86400
defaults write com.apple.dock autohide-time-modifier -float 0
defaults write com.apple.dock no-bouncing -bool true
defaults write com.apple.dock launchanim -bool false
defaults write com.apple.dock show-recents -bool false
defaults write com.apple.dock mineffect -string scale
for c in tl tr bl br; do
  defaults write com.apple.dock wvous-$c-corner -int 1
  defaults write com.apple.dock wvous-$c-modifier -int 0
done

# Suppress Setup Assistant / MiniBuddy overlays after updates
SA_V=$(sw_vers -productVersion 2>/dev/null)
SA_B=$(sw_vers -buildVersion 2>/dev/null)
if [[ -n "$SA_V" && -n "$SA_B" ]]; then
  for k in LastSeenCloudProductVersion LastSeenSyncProductVersion LastSeenDiagnosticsProductVersion \
           LastSeenSiriProductVersion DidSeeNewFeaturesProductVersion; do
    defaults write com.apple.SetupAssistant $k -string "$SA_V"
  done
  defaults write com.apple.SetupAssistant LastSeenBuddyBuildVersion -string "$SA_B"
  defaults write com.apple.SetupAssistant MiniBuddyLaunchReason -int 0
  defaults write com.apple.SetupAssistant MiniBuddyShouldLaunchToResumeSetup -bool false
fi
defaults delete com.apple.loginwindow MiniBuddyLaunch 2>/dev/null || true

# Seamless window behavior: no window zoom animation, no desktop icons/widgets, no click-to-reveal-desktop
defaults write NSGlobalDomain NSAutomaticWindowAnimationsEnabled -bool false
defaults write NSGlobalDomain NSWindowResizeTime -float 0.001
defaults write NSGlobalDomain NSQuitAlwaysKeepsWindows -bool false
defaults write NSGlobalDomain NSUserKeyEquivalents -dict-add "Enter Full Screen" "@^f" "Exit Full Screen" "@^f"
defaults write com.apple.WindowManager StandardHideWidgets -bool true
defaults write com.apple.WindowManager StageManagerHideWidgets -bool true
defaults write com.apple.WindowManager EnableStandardClickToShowDesktop -bool false
defaults write com.apple.WindowManager GloballyEnabled -bool false
defaults write com.apple.WindowManager EnableTilingByEdgeDrag -bool false
defaults write com.apple.WindowManager EnableTopTilingByEdgeDrag -bool false
defaults write com.apple.finder CreateDesktop -bool false
defaults write com.apple.loginwindow TALLogoutSavesState -bool false
defaults write com.apple.loginwindow LoginwindowLaunchesRelaunchApps -bool false

# Keep display & runtime awake; silence startup chime; disable Spotlight indexing
S pmset -a displaysleep 0 sleep 0 disksleep 0 powernap 0
S nvram StartupMute=%01
S mdutil -a -i off
S defaults write /Library/Preferences/com.apple.SoftwareUpdate AutomaticCheckEnabled -bool false
S defaults write /Library/Preferences/com.apple.SoftwareUpdate AutomaticDownload -bool false
S defaults write /Library/Preferences/com.apple.TimeMachine DoNotOfferNewDisksForBackup -bool true

# Disable high-CPU / irrelevant background daemons while keeping App Store & Apple ID working
user_jobs=(
  com.apple.assistantd com.apple.assistant_service com.apple.siriactionsd com.apple.siriinferenced
  com.apple.siriknowledged com.apple.suggestd com.apple.duetexpertd com.apple.parsecd com.apple.triald
  com.apple.knowledge-agent com.apple.spotlightknowledged com.apple.corespotlightd com.apple.Spotlight
  com.apple.photoanalysisd com.apple.photolibraryd com.apple.mediaanalysisd com.apple.chronod
  com.apple.newsd com.apple.weatherd com.apple.tipsd com.apple.gamed com.apple.homed
  com.apple.notificationcenterui.agent com.apple.ReportCrash com.apple.spindump_agent com.apple.helpd
)
system_jobs=(
  com.apple.PerfPowerServices com.apple.PerfPowerServicesExtended com.apple.perfpowermetricd
  com.apple.analyticsd com.apple.audioanalyticsd com.apple.osanalytics.osanalyticshelper
  com.apple.systemstats.analysis com.apple.systemstats.daily com.apple.spindump
  com.apple.metadata.mds.spindump com.apple.backupd com.apple.backupd-helper
)

ok=0
for j in $user_jobs; do
  launchctl disable gui/$U/$j 2>/dev/null
  launchctl bootout gui/$U/$j 2>/dev/null
  ok=$((ok + 1))
done
for j in $system_jobs; do
  S launchctl disable system/$j && ok=$((ok + 1))
  S launchctl bootout system/$j
done

# Ensure App Store & Apple ID services remain enabled
for j in com.apple.appstoreagent com.apple.appstorecomponentsd com.apple.commerce com.apple.amsaccountsd com.apple.identityservicesd com.apple.SecureBackupDaemon com.apple.syncdefaultsd com.apple.transparencyd; do
  launchctl enable gui/$U/$j 2>/dev/null
done
S launchctl enable system/com.apple.appstored
S launchctl enable system/com.apple.mds

killall Dock NotificationCenter WindowManager tipsd chronod Spotlight corespotlightd duetexpertd photoanalysisd mediaanalysisd suggestd triald 2>/dev/null || true
sync
echo "Orchard guest trim applied ($ok background jobs trimmed, force=$FORCE)."
"#
    )
}

/// The in-guest installer script. The package name and download URL arrive in the exec
/// environment (`$ORCHARD_PKG_NAME`, `$ORCHARD_PKG_URL`) and are only ever expanded inside
/// double quotes, so no file name can inject shell code.
fn build_guest_install_script(accept_xcode_license: bool) -> String {
    // Leave the acceptance command out of the guest script unless this install opted in.
    let xcode_setup = if accept_xcode_license {
        r#"local dev="$a/Contents/Developer"
    sudo -n xcode-select -s "$dev" 2>/dev/null || true
    sudo -n "$dev/usr/bin/xcodebuild" -license accept || { echo "Xcode license acceptance failed. Open Xcode to finish setup." >&2; return 1; }
    sudo -n "$dev/usr/bin/xcodebuild" -runFirstLaunch || { echo "Open Xcode to finish component setup." >&2; return 1; }
    sudo -n /usr/sbin/DevToolsSecurity -enable 2>/dev/null || true
    sudo -n dseditgroup -o edit -a "$(whoami)" -t user _developer 2>/dev/null || true"#
    } else {
        r#"echo "Open Xcode to review its license and finish first-launch setup.""#
    };
    r#"#!/bin/zsh
setopt NULL_GLOB
work=$(mktemp -d /tmp/orchard-install.XXXXXX)
mounts=()
cleanup() { for m in $mounts; do hdiutil detach "$m" -force -quiet 2>/dev/null; done; rm -rf "$work"; }
trap cleanup EXIT

src="$work/${ORCHARD_PKG_NAME:t}"
printf 'url = "%s"\n' "$ORCHARD_PKG_URL" | curl -fLsS -K - -o "$src" || { echo "ERROR: failed to download $ORCHARD_PKG_NAME from the host bridge (is wsmd running?)" >&2; exit 1; }

typeset -a installed

fixup_app() {
  local a="$1" plist="$1/Contents/Info.plist" exe bin archs bid
  [[ -f "$plist" ]] || return 0
  xattr -dr com.apple.quarantine "$a" 2>/dev/null || true
  xattr -dr com.apple.provenance "$a" 2>/dev/null || true
  exe=$(/usr/libexec/PlistBuddy -c "Print :CFBundleExecutable" "$plist" 2>/dev/null)
  bin="$a/Contents/MacOS/$exe"
  if [[ -n "$exe" && -f "$bin" ]]; then
    # `file` is part of macOS; `lipo` is a stub that asks to install the developer tools.
    archs=$(file -b "$bin" 2>/dev/null | grep -oE 'x86_64|arm64e?' | sort -u | tr '\n' ' ')
    archs=${archs% }
    # The experimental macOS 27 build translates Apple Silicon apps.
    if [[ -n "$archs" && "$archs" != *x86_64* && $(sw_vers -productVersion | cut -d. -f1) -lt 27 ]]; then
      echo "ERROR: ${a:t:r} is Apple Silicon only ($archs) and cannot run on x86_64 macOS" >&2
      return 2
    fi
  fi
  bid=$(/usr/libexec/PlistBuddy -c "Print :CFBundleIdentifier" "$plist" 2>/dev/null)
  if [[ "$bid" != com.apple.* ]] && ! codesign --verify --deep --strict "$a" >/dev/null 2>&1; then
    codesign --force --deep --sign - "$a" >/dev/null 2>&1 || true
  fi
  if [[ "$bid" == com.apple.dt.Xcode ]]; then
    @XCODE_SETUP@
  fi
  /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$a" >/dev/null 2>&1 || true
  echo "INSTALLED: $a ($bid)"
}

install_app() {
  local s="$1" dst="/Applications/${1:t}"
  rm -rf "$dst" 2>/dev/null || sudo -n rm -rf "$dst" 2>/dev/null
  ditto "$s" "$dst" || sudo -n ditto "$s" "$dst" || { echo "ERROR: could not copy ${1:t}" >&2; exit 1; }
  installed+=("$dst")
}

handle_dir() {
  local d="$1" found=0
  for a in "$d"/*.app "$d"/*/*.app; do
    [[ -L "$a" || -L "${a:h}" ]] && continue
    install_app "$a"; found=1
  done
  (( found )) && return 0
  for p in "$d"/*.pkg "$d"/*.mpkg; do
    [[ -L "$p" ]] && continue
    sudo -n installer -pkg "$p" -target / || { echo "ERROR: installer failed for ${p:t}" >&2; exit 1; }
    found=1
  done
  (( found )) || { echo "ERROR: no .app or .pkg found inside archive" >&2; exit 1; }
}

case "${src:l}" in
  *.dmg)
    mp="$work/mnt"
    mkdir -p "$mp"
    yes | hdiutil attach -nobrowse -readonly -noautoopen -noverify -mountpoint "$mp" "$src" >/dev/null 2>&1 || { echo "ERROR: failed to mount dmg" >&2; exit 1; }
    mounts+=("$mp")
    handle_dir "$mp" ;;
  *.pkg|*.mpkg)
    sudo -n installer -pkg "$src" -target / || { echo "ERROR: package installer failed" >&2; exit 1; } ;;
  *.zip)
    out="$work/zip"; mkdir -p "$out"
    ditto -x -k "$src" "$out" || { echo "ERROR: unzip failed" >&2; exit 1; }
    rm -rf "$out/__MACOSX"
    handle_dir "$out" ;;
  *.xip)
    out="$work/xip"; mkdir -p "$out"
    ( cd "$out" && xip --expand "$src" ) || { echo "ERROR: xip expand failed" >&2; exit 1; }
    handle_dir "$out" ;;
  *.tar|*.tar.gz|*.tgz|*.tar.xz|*.tar.bz2)
    out="$work/tar"; mkdir -p "$out"
    tar -xf "$src" -C "$out" || { echo "ERROR: tar extract failed" >&2; exit 1; }
    handle_dir "$out" ;;
  *)
    echo "ERROR: unsupported installer format: $ORCHARD_PKG_NAME" >&2; exit 1 ;;
esac

for a in ${(u)installed}; do
  fixup_app "$a" || exit $?
done
"#.replace("@XCODE_SETUP@", xcode_setup)
}

/// orchard-agent source and its in-guest installer, embedded so `wsm` can always deploy the
/// agent version it was built with.
pub const AGENT_SOURCE: &str = include_str!("../../../scripts/orchard-agent.swift");
pub const AGENT_INSTALLER: &str = include_str!("../../../scripts/install-agent.sh");
pub const WSMHOST_SHIM: &str = include_str!("../../../scripts/wsmhost.py");
/// Orchard Audio: the Core Audio plug-in that gives macOS the host microphone and speakers.
pub const AUDIO_SOURCE: &str = include_str!("../../../scripts/orchard-audio/OrchardAudio.c");
pub const AUDIO_PLIST: &str = include_str!("../../../scripts/orchard-audio/Info.plist");
pub const AUDIO_INSTALLER: &str = include_str!("../../../scripts/install-audio.sh");

/// Upload `data` to `guest_path` through the running agent in base64 chunks. Chunks stay well
/// under the 64 KiB request-line limit of agent versions before 2.0.
pub(crate) fn push_guest_file(agent: &AgentClient, data: &[u8], guest_path: &str) -> Result<()> {
    let b64 = b64_encode(data);
    let q = crate::mcp::sh_quote(guest_path);
    let first = agent.exec_shell(&format!("umask 077; : > {q}.b64"), Duration::from_secs(30))?;
    if first.exit_code != 0 {
        bail!("{}", tr!("could not write {} in macOS: {}", guest_path, first.stderr.trim()));
    }
    for chunk in b64.as_bytes().chunks(40_000) {
        let chunk = std::str::from_utf8(chunk).expect("base64 is ASCII");
        let r = agent.exec_shell(
            &format!("printf '%s' '{chunk}' >> {q}.b64"),
            Duration::from_secs(30),
        )?;
        if r.exit_code != 0 {
            bail!("{}", tr!("upload to {} failed: {}", guest_path, r.stderr.trim()));
        }
    }
    let r = agent.exec_shell(
        &format!("base64 -D -i {q}.b64 -o {q} && rm -f {q}.b64"),
        Duration::from_secs(30),
    )?;
    if r.exit_code != 0 {
        bail!("{}", tr!("decoding {} failed: {}", guest_path, r.stderr.trim()));
    }
    Ok(())
}

/// Keep local builds on developer Macs. A fresh Mac can update without installing
/// a compiler, using the same verified release asset as the initial installation.
pub async fn cmd_agent_install(config: &WsmConfig) -> Result<()> {
    let addr = config.daemon.guest_agent_addr.clone();
    let compile = tokio::task::spawn_blocking(move || {
        let agent = AgentClient::new(&addr);
        if !agent.ping() {
            bail!(
                "{}", tr!("orchard-agent is not reachable at {}. For a first install, run `wsm agent bootstrap` (see https://christophervr.github.io/wsm-rs/install/install/).", addr));
        }
        let r = agent.exec_shell(
            "/usr/bin/xcode-select -p >/dev/null 2>&1 && /usr/bin/xcrun --find swiftc >/dev/null 2>&1",
            Duration::from_secs(15),
        )?;
        Ok(r.exit_code == 0 && !r.timed_out)
    }).await??;
    let binary = if compile {
        None
    } else {
        Some(crate::prebuilt_agent(&config.data_dir()).await.map_err(|e| {
            anyhow::anyhow!("{}", tr!("Could not download orchard-agent ({}). Check the connection or install the Command Line Tools in macOS.", e))
        })?)
    };
    let audio = audio_wanted(config).then_some(());
    let audio_binary = match audio {
        Some(()) if !compile => match prebuilt_audio(&config.data_dir()).await {
            Ok(b) => Some(Some(b)),
            Err(e) => {
                println!("{}", tr!("Skipping Orchard Audio (host microphone and speakers): {}", e));
                None
            }
        },
        Some(()) => Some(None),
        None => None,
    };
    let config = config.clone();
    tokio::task::spawn_blocking(move || {
        install_agent(&config, binary)?;
        if let Some(prebuilt) = audio_binary
            && let Err(e) = install_audio(&config, prebuilt)
        {
            println!("{}", tr!("Orchard Audio (host microphone and speakers) was not installed: {}", format!("{e:#}")));
        }
        Ok(())
    })
    .await?
}

/// Whether macOS should get the host microphone or speakers (`[audio]` and `[devices]`).
fn audio_wanted(config: &WsmConfig) -> bool {
    config.audio.enabled && (config.devices.audio_input || config.devices.audio_output)
}

async fn prebuilt_audio(
    data_dir: &std::path::Path,
) -> std::result::Result<wsm_integration::provision::agent_asset::AgentBinary, String> {
    use wsm_integration::provision::agent_asset;
    match agent_asset::binary_from_env(agent_asset::AUDIO_BINARY_ENV) {
        Ok(Some(b)) => return Ok(b),
        Ok(None) => {}
        Err(e) => return Err(format!("{e:#}")),
    }
    let cache = data_dir.join("cache").join("orchard-audio");
    agent_asset::fetch_release_binary(env!("CARGO_PKG_VERSION"), &cache, agent_asset::AUDIO_ASSET_NAME)
        .await
        .map_err(|e| e.to_string())
}

/// Install or update the Orchard Audio plug-in in macOS: compiled there when the Command
/// Line Tools exist, else the verified release binary `prebuilt`.
fn install_audio(
    config: &WsmConfig,
    prebuilt: Option<wsm_integration::provision::agent_asset::AgentBinary>,
) -> Result<()> {
    let token = wsm_integration::agent::load_or_create_agent_token()?;
    let agent = AgentClient::with_token(config.daemon.guest_agent_addr.clone(), Some(token.clone()));
    println!("{}", tr!("Installing Orchard Audio (host microphone and speakers for macOS)..."));
    let work = agent.exec_shell(
        "mkdir -p \"$HOME/.orchard\" && mktemp -d \"$HOME/.orchard/audio.XXXXXXXX\"",
        Duration::from_secs(30),
    )?;
    let dir = work.stdout.trim().to_string();
    if work.exit_code != 0 || dir.is_empty() {
        bail!("{}", tr!("could not create a staging folder in macOS: {}", work.stderr.trim()));
    }
    push_guest_file(&agent, AUDIO_SOURCE.as_bytes(), &format!("{dir}/OrchardAudio.c"))?;
    push_guest_file(&agent, AUDIO_PLIST.as_bytes(), &format!("{dir}/Info.plist"))?;
    push_guest_file(&agent, AUDIO_INSTALLER.as_bytes(), &format!("{dir}/install-audio.sh"))?;
    let checksum = match prebuilt {
        Some(b) => {
            push_guest_file(&agent, &b.bytes, &format!("{dir}/orchard-audio-macos-x86_64"))?;
            b.sha256
        }
        None => String::new(),
    };
    push_guest_file(&agent, token.as_bytes(), &format!("{dir}/agent-token"))?;
    let q = crate::mcp::sh_quote(&dir);
    let r = agent.exec_shell(
        &format!(
            "cd {q} && zsh ./install-audio.sh . ./agent-token 47901 {checksum} 2>./install.err; rc=$?; cat ./install.err >&2; cd /; rm -rf {q}; exit $rc"
        ),
        Duration::from_secs(300),
    )?;
    if r.exit_code != 0 {
        bail!("{}", tr!("installing Orchard Audio failed (exit {}):\n{}", r.exit_code, r.stderr.trim()));
    }
    println!("{}", r.stdout.trim());
    Ok(())
}

fn install_agent(
    config: &WsmConfig,
    binary: Option<wsm_integration::provision::agent_asset::AgentBinary>,
) -> Result<()> {
    let addr = &config.daemon.guest_agent_addr;
    let token = wsm_integration::agent::load_or_create_agent_token()?;
    // An agent that predates tokens ignores the field; a current one must already know it.
    let agent = AgentClient::new(addr);
    let before = agent.version().ok();
    println!("{}", tr!("Uploading orchard-agent to macOS..."));
    let work = agent.exec_shell(
        "mkdir -p \"$HOME/.orchard\" && mktemp -d \"$HOME/.orchard/install.XXXXXXXX\"",
        Duration::from_secs(30),
    )?;
    let dir = work.stdout.trim().to_string();
    if work.exit_code != 0 || dir.is_empty() {
        bail!("{}", tr!("could not create a staging folder in macOS: {}", work.stderr.trim()));
    }
    push_guest_file(&agent, AGENT_SOURCE.as_bytes(), &format!("{dir}/orchard-agent.swift"))?;
    push_guest_file(&agent, AGENT_INSTALLER.as_bytes(), &format!("{dir}/install-agent.sh"))?;
    push_guest_file(&agent, WSMHOST_SHIM.as_bytes(), &format!("{dir}/wsmhost.py"))?;

    let checksum = if let Some(binary) = binary {
        push_guest_file(&agent, &binary.bytes, &format!("{dir}/orchard-agent-macos-x86_64"))?;
        binary.sha256
    } else {
        println!("{}", tr!("Compiling orchard-agent inside macOS (about a minute)..."));
        String::new()
    };
    push_guest_file(&agent, token.as_bytes(), &format!("{dir}/agent-token"))?;
    let q = crate::mcp::sh_quote(&dir);
    let port = config.daemon.bridge_drops_port;
    let r = agent.exec_shell(
        &format!(
            "cd {q} && zsh ./install-agent.sh ./orchard-agent.swift ./agent-token {port} ./wsmhost.py {checksum} >/dev/null 2>./install.err; rc=$?; cat ./install.err >&2; cd /; rm -rf {q}; exit $rc"
        ),
        Duration::from_secs(900),
    )?;
    if r.exit_code != 0 {
        bail!("{}", tr!("installing orchard-agent failed (exit {}):\n{}", r.exit_code, r.stderr.trim()));
    }

    // Wait for the restarted agent to answer with the new protocol and the host token.
    let fresh = AgentClient::with_token(addr.clone(), Some(token));
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    std::thread::sleep(Duration::from_secs(2));
    loop {
        if let Ok(v) = fresh.version()
            && v.get("protocol").and_then(serde_json::Value::as_u64).unwrap_or(0) >= 2
            && before.as_ref().and_then(|old| old.get("started")).is_none_or(|t| v.get("started") != Some(t))
        {
            println!(
                "{}", tr!("orchard-agent {} is running (was {}).", v.get("version").and_then(serde_json::Value::as_str).unwrap_or("?"), before
                    .as_ref()
                    .and_then(|b| b.get("version").and_then(serde_json::Value::as_str))
                    .unwrap_or("1.x")));
            request_guest_permissions(config, &fresh);
            apply_guest_settings(config, &fresh, None, false);
            return Ok(());
        }
        if std::time::Instant::now() > deadline {
            bail!("{}", tr!("orchard-agent was installed but did not come back within 60s; see /tmp/orchard-agent.log in macOS"));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Script touching everything macOS guards with a privacy prompt that Orchard needs: the host
/// drives (network volume) and the user folders commands commonly use.
/// Prints `missing` if any of them is still blocked (prompt pending or denied).
const PERMISSION_PROBE: &str = "m=0; for d in /Volumes/Host ~/Desktop ~/Documents ~/Downloads; do \
     ls \"$d\" >/dev/null 2>&1 || m=1; done; [ $m = 0 ] && echo granted || echo missing";

/// Ask macOS for the agent's privacy permissions right after installing it, while the user is
/// watching. In seamless mode macOS's permission dialogs are not visible, so a command that
/// first touches /Volumes/Host or ~/Downloads would otherwise hang behind a hidden prompt.
/// The agent is signed with a stable identity, so this is needed only once per Mac.
fn request_guest_permissions(config: &WsmConfig, agent: &AgentClient) {
    let _ = agent.setup_host_integration(config.daemon.bridge_webdav_port);
    let granted = |secs| {
        agent
            .exec_shell(PERMISSION_PROBE, Duration::from_secs(secs))
            .map(|r| !r.timed_out && r.stdout.trim() == "granted")
    };
    match granted(8) {
        Ok(true) | Err(_) => return,
        Ok(false) => {}
    }
    println!(
        "{}", tr!("macOS is asking whether orchard-agent may use the host drives and your folders.\n\
         Opening the macOS desktop: click Allow on each prompt (this is needed only once)."));
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe)
            .arg("view")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(300);
    while std::time::Instant::now() < deadline {
        if matches!(granted(20), Ok(true)) {
            println!("{}", tr!("Permissions granted. You can close the macOS desktop window."));
            return;
        }
        // A denied (not pending) folder or a briefly unreachable agent answers at once:
        // do not spin.
        std::thread::sleep(Duration::from_secs(2));
    }
    println!(
        "{}", tr!("Some folders are still blocked. Run `wsm view` and click Allow, or allow orchard-agent in \
         macOS System Settings > Privacy & Security > Files and Folders."));
}

/// `wsm agent bootstrap`: first-time install when no agent runs in macOS yet. Stages the agent
/// source, installer, and token on the host bridge and prints the one command to paste into
/// macOS Terminal.
pub fn cmd_agent_bootstrap(config: &WsmConfig) -> Result<()> {
    let token = wsm_integration::agent::load_or_create_agent_token()?;
    let drops = default_data_dir().join("drops").join("to-macos");
    std::fs::create_dir_all(&drops)?;
    let id = wsm_integration::random_token_hex(6)?;
    let files = [
        (format!("agent-{id}.swift"), AGENT_SOURCE.as_bytes()),
        (format!("agent-{id}.sh"), AGENT_INSTALLER.as_bytes()),
        (format!("agent-{id}.token"), token.as_bytes()),
        (format!("agent-{id}.py"), WSMHOST_SHIM.as_bytes()),
    ];
    for (name, data) in &files {
        wsm_integration::write_private_file(&drops.join(name), data)?;
    }
    let port = config.daemon.bridge_drops_port;
    let base = format!("http://10.0.2.2:{port}/{token}/to-macos");
    println!("{}", tr!("Staged orchard-agent on the host bridge (wsmd must be running: `wsm start`)."));
    println!("{}", tr!("In macOS, open Terminal and run this one line:\n"));
    println!(
        "  mkdir -p ~/.orchard/install && cd ~/.orchard/install && for f in swift sh token py; do curl -fsS -o a.$f {base}/agent-{id}.$f || break; done && zsh a.sh a.swift a.token {port} a.py && cd && rm -rf ~/.orchard/install\n"
    );
    println!("{}", tr!("The Command Line Tools are needed to compile it (`xcode-select --install`)."));
    println!("{}", tr!("Then check it with `wsm agent status`."));
    Ok(())
}

/// VM state as reported by a running wsmd (`None` when no daemon is listening).
fn daemon_vm_state(control_addr: &str) -> Option<String> {
    use std::io::{BufRead, Write};
    let addr = control_addr.parse().ok()?;
    let mut stream = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(500)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let req = wsm_daemon::request_line(&wsm_daemon::DaemonRequest::Status).ok()?;
    stream.write_all(req.as_bytes()).ok()?;
    let mut line = String::new();
    std::io::BufReader::new(stream).read_line(&mut line).ok()?;
    let v: serde_json::Value = serde_json::from_str(&line).ok()?;
    v.pointer("/Status/state")?.as_str().map(str::to_string)
}

#[cfg(test)]
mod tests {
    /// Runs qemu-img where there is one (`QEMU_IMG`, else on PATH).
    #[test]
    fn a_disk_grows_and_never_shrinks() {
        let img = std::path::PathBuf::from(std::env::var_os("QEMU_IMG").unwrap_or("qemu-img".into()));
        let dir = std::env::temp_dir().join(format!("wsm-grow-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let disk = dir.join("macos.qcow2");
        let made = std::process::Command::new(&img)
            .args(["create", "-q", "-f", "qcow2"])
            .arg(&disk)
            .arg("64G")
            .status();
        if made.is_ok_and(|s| s.success()) {
            let size = || wsm_hypervisor::qcow2::virtual_size(&disk).unwrap() >> 30;
            assert_eq!(size(), 64);
            assert_eq!(super::grow_disk(&img, &disk, 100).unwrap(), (64, 100));
            for refused in [0, 64, 100, 8193, u64::MAX] {
                assert!(super::grow_disk(&img, &disk, refused).is_err(), "{refused}");
            }
            assert_eq!(size(), 100);
        } else {
            eprintln!("skipped: no qemu-img");
        }
        std::fs::write(&disk, b"no qcow2 image, but longer than its header would be").unwrap();
        assert!(super::grow_disk(&img, &disk, 100).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_held_disk_can_be_read_and_moved_but_not_changed() {
        use std::fs::File;
        let dir = std::env::temp_dir().join(format!("wsm-hold-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (disk, old) = (dir.join("macos.qcow2"), dir.join("macos.old.qcow2"));
        assert!(super::hold_disk(&disk).is_err());
        assert!(super::flush_to_drive(&disk).is_err());
        std::fs::write(&disk, b"disk").unwrap();
        super::flush_to_drive(&disk).unwrap();

        // A QEMU that runs shares its disk with every other program.
        let qemu = File::options().read(true).write(true).open(&disk).unwrap();
        assert_eq!(super::hold_disk(&disk).is_err(), cfg!(windows));
        drop(qemu);

        let hold = super::hold_disk(&disk).unwrap();
        assert!(super::hold_disk(&disk).is_err(), "a second `wsm compact`");
        assert_eq!(std::fs::read(&disk).unwrap(), b"disk");
        assert_eq!(File::options().write(true).open(&disk).is_err(), cfg!(windows));
        super::rename_held(&disk, &old).unwrap();
        std::fs::write(&disk, b"new").unwrap();
        drop(hold);
        std::fs::remove_file(&old).unwrap();
        drop(super::hold_disk(&disk).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_changed_disk_has_another_stamp() {
        let disk = std::env::temp_dir().join(format!("wsm-stamp-{}.qcow2", std::process::id()));
        std::fs::write(&disk, b"disk").unwrap();
        let before = super::disk_stamp(&disk).unwrap();
        assert_eq!(super::disk_stamp(&disk).unwrap(), before);
        let file = std::fs::File::options().write(true).open(&disk).unwrap();
        file.set_modified(before.1 + std::time::Duration::from_secs(1)).unwrap();
        assert_ne!(super::disk_stamp(&disk).unwrap(), before);
        file.set_len(5).unwrap();
        file.set_modified(before.1).unwrap();
        assert_ne!(super::disk_stamp(&disk).unwrap(), before);
        drop(file);
        std::fs::remove_file(&disk).unwrap();
    }

    /// Runs qemu-img where there is one, against a daemon address that nobody listens on.
    #[test]
    fn compacting_replaces_the_disk() {
        let img = std::path::PathBuf::from(std::env::var_os("QEMU_IMG").unwrap_or("qemu-img".into()));
        let dir = std::env::temp_dir().join(format!("wsm-compact-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = super::WsmConfig::default();
        config.vm.disk_image = dir.join("macos.qcow2");
        config.vm.qemu_binary = Some(img.with_file_name("qemu-system-x86_64"));
        config.daemon.control_addr = "127.0.0.1:1".into();
        config.daemon.guest_agent_addr = "127.0.0.1:1".into();
        let made = std::process::Command::new(&img)
            .args(["create", "-q", "-f", "qcow2"])
            .arg(&config.vm.disk_image)
            .arg("1G")
            .status();
        if made.is_ok_and(|s| s.success()) {
            super::cmd_compact(&config).unwrap();
            assert_eq!(wsm_hypervisor::qcow2::virtual_size(&config.vm.disk_image).unwrap(), 1 << 30);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no copy stays behind");

            // macOS starts while qemu-img works, and has not written anything yet.
            let wsmd = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            config.daemon.control_addr = wsmd.local_addr().unwrap().to_string();
            let answers = std::thread::spawn(move || {
                use std::io::{BufRead, Write};
                for state in ["Stopped", "Starting"] {
                    let mut client = wsmd.accept().unwrap().0;
                    std::io::BufReader::new(&client).read_line(&mut String::new()).unwrap();
                    writeln!(client, "{{\"Status\":{{\"state\":\"{state}\"}}}}").unwrap();
                }
            });
            let before = std::fs::read(&config.vm.disk_image).unwrap();
            let err = super::cmd_compact(&config).unwrap_err().to_string();
            answers.join().unwrap();
            assert!(err.contains("Starting"), "{err}");
            assert_eq!(std::fs::read(&config.vm.disk_image).unwrap(), before);
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no copy stays behind");
        } else {
            eprintln!("skipped: no qemu-img");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn commands_for_a_grown_disk_can_be_pasted() {
        for line in super::USE_GROWN_DISK.lines() {
            // zsh takes a comment for more arguments, and an apostrophe in it opens a quote.
            assert!(!line.contains('#') && line.matches('\'').count() % 2 == 0, "{line}");
            assert!(!line.contains("disk0"), "{line}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn commands_for_a_grown_disk_find_its_partition() {
        let script = format!(
            "diskutil() {{ if [ \"$1\" = info ]; then echo '   APFS Physical Store:       disk1s2'; else echo \"$@\"; fi; }}\n{}",
            super::USE_GROWN_DISK
        );
        let out = std::process::Command::new("sh").arg("-c").arg(script).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "disk1s2\nrepairDisk disk1\napfs resizeContainer disk1s2 0\n");
    }

    #[test]
    fn only_installer_files_are_deleted() {
        let dir = std::env::temp_dir().join(format!("wsm-installer-files-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("InstallAssistant-folder.pkg")).unwrap();
        for name in ["InstallAssistant-15.8-24H1.pkg", "InstallAssistant-15.8-24H1.json", "InstallAssistant-26.7-25G1.pkg.part", "notes.pkg", "InstallAssistant-notes.txt"] {
            std::fs::write(dir.join(name), b"12345").unwrap();
        }
        let mut found: Vec<_> = super::installer_files(&dir)
            .into_iter()
            .map(|(p, n)| (p.file_name().unwrap().to_string_lossy().into_owned(), n))
            .collect();
        found.sort();
        assert_eq!(found, [
            ("InstallAssistant-15.8-24H1.json".to_string(), 5),
            ("InstallAssistant-15.8-24H1.pkg".to_string(), 5),
            ("InstallAssistant-26.7-25G1.pkg.part".to_string(), 5),
        ]);
        assert!(super::installer_files(&dir.join("missing")).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    use super::{
        encode_kcpassword, installer_app_name, is_xcode_target, newest_full_installer, stage_installer_script,
        memory_left_if_short, validate_resource_limits,
    };

    #[test]
    fn staging_script_finds_the_disk_by_size_and_keeps_the_password_out() {
        let s = stage_installer_script("sudo -n", 17_000_000_001, "/Applications/Install macOS Tahoe.app");
        assert!(s.starts_with("S() { sudo -n \"$@\"; }"));
        assert!(s.contains("N=17000000001;"));
        assert!(s.contains("[ \"$b\" -lt $((N + 512)) ]"), "a raw disk is the package rounded up to a sector");
        assert!(s.contains("A='/Applications/Install macOS Tahoe.app'"));
        assert!(s.contains("/dev/r${D#/dev/}"));
        assert!(!s.contains("ORCHARD_SUDO_PW") || s.contains("\"$ORCHARD_SUDO_PW\""));
        assert!(s.trim_end().ends_with("echo ready"));
    }

    #[test]
    fn picks_the_newest_tahoe_installer() {
        let list = "Finding available software\n\
Software Update found the following full installers:\n\
* Title: macOS Tahoe, Version: 26.1, Size: 16884392KiB, Build: 25B78, Deferred: NO\n\
* Title: macOS Tahoe, Version: 26.10, Size: 17021340KiB, Build: 25K10, Deferred: NO\n\
* Title: macOS Tahoe, Version: 26.2, Size: 17021340KiB, Build: 25C56, Deferred: NO\n\
* Title: macOS Sequoia, Version: 15.8.3, Size: 15300000KiB, Build: 24H241, Deferred: NO\n";
        assert_eq!(newest_full_installer(list, 26).as_deref(), Some("26.10"));
        assert_eq!(newest_full_installer(list, 15).as_deref(), Some("15.8.3"));
        assert_eq!(newest_full_installer(list, 14), None);
        assert_eq!(newest_full_installer("No full installers found.", 26), None);
        assert_eq!(installer_app_name(26), Some("Tahoe"));
        assert_eq!(installer_app_name(27), None);
    }

    #[test]
    fn xcode_install_defaults_to_interactive_consent() {
        for consent in [false, true] {
            let script = super::build_guest_install_script(consent);
            for operation in ["-license accept", "-runFirstLaunch", "DevToolsSecurity -enable"] {
                assert_eq!(script.contains(operation), consent, "{operation}");
            }
            assert_eq!(script.contains("review its license"), !consent);
        }
    }

    #[test]
    fn recognizes_xcode_targets() {
        for t in [
            "Xcode",
            "xcode.app",
            "Xcode-16.4.0",
            "Xcode-16.4.0.app",
            "Xcode-beta",
            "com.apple.dt.Xcode",
            "/Applications/Xcode.app",
            "/Applications/Xcode-26.0.app/",
        ] {
            assert!(is_xcode_target(t), "{t}");
        }
        for t in ["Safari", "XcodeHelper", "Xcodes", "xcode-select", "Instruments", ""] {
            assert!(!is_xcode_target(t), "{t}");
        }
    }

    #[test]
    fn autologin_leaves_the_login_preferences_readable() {
        let script = super::autologin_script(false);
        let readable = script.find("chmod 644 /Library/Preferences/com.apple.loginwindow.plist").unwrap();
        assert!(script.rfind("defaults write").unwrap() < readable, "defaults may replace the file");
        assert!(script.contains("chmod 600 /etc/kcpassword"));
        assert!(!super::autologin_script(true).contains("chmod"));
    }

    #[test]
    fn encodes_apple_kcpassword_with_12_byte_padding_and_xor_table() {
        let enc = encode_kcpassword("orchard");
        assert_eq!(enc.len(), 12);
        // First byte 'o' (0x6F) ^ 0x7D == 0x12
        assert_eq!(enc[0], b'o' ^ 0x7D);
        // Byte 7 is null terminator 0x00 ^ 0xEA == 0xEA
        assert_eq!(enc[7], 0xEA);
        // 12-char password pads to 24 bytes so null terminator is always included
        assert_eq!(encode_kcpassword("123456789012").len(), 24);
    }

    #[test]
    fn notes_memory_that_leaves_the_pc_little() {
        for (host_mb, memory_mb, left_mb) in [
            // Orchard's default on a PC with 16 GB, some of which the firmware keeps.
            (15_900, 8192, None),
            (15_900, 10_240, Some(5660)),
            // The report: 16 GB of 32 made the PC swap.
            (31_950, 15_360, None),
            (31_950, 16_384, Some(15_566)),
            (32_768, 16_384, None),
            (65_536, 40_960, None),
        ] {
            assert_eq!(memory_left_if_short(memory_mb, host_mb), left_mb, "{memory_mb} of {host_mb}");
        }
    }

    #[test]
    fn validates_resource_limits_against_host_hardware() {
        assert_eq!(validate_resource_limits(8, 8192, 16, 65536).unwrap(), (8, 8192));
        // Aligns to 256 MB boundary
        assert_eq!(validate_resource_limits(4, 5000, 16, 32768).unwrap(), (4, 4864));
        // Rejects < 2 CPUs or < 4096 MB RAM
        assert!(validate_resource_limits(1, 8192, 16, 65536).is_err());
        assert!(validate_resource_limits(4, 2048, 16, 65536).is_err());
        // Rejects exceeding host CPUs
        assert!(validate_resource_limits(16, 8192, 8, 32768).is_err());
    }
}
