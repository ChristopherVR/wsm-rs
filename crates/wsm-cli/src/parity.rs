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
use wsm_core::{WsmConfig, default_data_dir, detect_host_capabilities};
use wsm_gpu::probe_vulkan;
use wsm_hypervisor::build_macos_qemu_command;

use crate::agent_client::AgentClient;

/// Apple's standard 11-byte XOR key used by macOS `loginwindow` for `/etc/kcpassword`.
const KCPASSWORD_KEY: [u8; 11] = [0x7D, 0x89, 0x52, 0x23, 0xD2, 0xBC, 0xDD, 0xEA, 0xA3, 0xB9, 0x1F];

/// Encode a macOS user password into the binary format expected by `/etc/kcpassword`.
pub fn encode_kcpassword(password: &str) -> Vec<u8> {
    let raw = password.as_bytes();
    let padded_len = ((raw.len() + 12) / 12) * 12;
    let mut out = Vec::with_capacity(padded_len);
    for i in 0..padded_len {
        let b = if i < raw.len() { raw[i] } else { 0u8 };
        out.push(b ^ KCPASSWORD_KEY[i % KCPASSWORD_KEY.len()]);
    }
    out
}

/// Redact sensitive host username and profile directory paths from diagnostic text.
pub fn redact_diagnostic_text(text: &str, username: &str, userprofile: &str) -> String {
    let mut out = text.to_string();
    for needle in [userprofile, username] {
        if needle.len() >= 2 {
            out = out.replace(needle, "<redacted>");
        }
    }
    out
}

/// Validate requested guest vCPU and memory bounds against host hardware.
pub fn validate_resource_limits(
    cpus: u32,
    memory_mb: u64,
    host_cpus: usize,
    host_memory_mb: u64,
) -> Result<(u32, u64)> {
    let max_cpus = (host_cpus as u32).clamp(2, 16);
    if cpus < 2 || cpus > max_cpus {
        bail!("choose between 2 and {max_cpus} vCPU cores (host has {host_cpus} logical CPUs)");
    }
    let reserve = (host_memory_mb / 3).max(4096);
    let max_mb = host_memory_mb
        .saturating_sub(reserve)
        .min(65536)
        .max(4096);
    if memory_mb < 4096 || memory_mb > max_mb {
        bail!(
            "choose between 4096 MB and {max_mb} MB of RAM (host has {host_memory_mb} MB total)"
        );
    }
    let aligned_mb = (memory_mb / 256) * 256;
    Ok((cpus, aligned_mb.max(4096)))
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
        println!("Orchard macOS Runtime Resources ({}):", cfg_path.display());
        println!("  vCPUs:              {} (host: {})", config.vm.vcpus, caps.logical_cpus);
        println!(
            "  Memory:             {} MB (host: {} MB, balloon min: {} MB)",
            config.vm.memory_mb, caps.total_memory_mb, config.vm.balloon_min_mb
        );
        println!("  Display Resolution: {}", config.vm.display_resolution);
        println!("  UI Scale:           {}", config.compositor.ui_scale);
        println!("  Idle Auto-Pause:    {}s", config.vm.idle_pause_secs);
        println!("  Idle Shutdown:      {}s", config.vm.idle_shutdown_secs);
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
        let parts: Vec<&str> = res.split('x').collect();
        if parts.len() != 2
            || parts[0].parse::<u32>().unwrap_or(0) < 800
            || parts[1].parse::<u32>().unwrap_or(0) < 600
        {
            bail!("invalid resolution '{res}' (expected WxH such as 1920x1080 or 2560x1440)");
        }
        config.vm.display_resolution = res;
    }

    if let Some(scale) = ui_scale {
        let norm = scale.trim().to_ascii_lowercase();
        let valid = norm == "auto"
            || norm
                .parse::<u32>()
                .map(|p| (100..=300).contains(&p) && p % 25 == 0)
                .unwrap_or(false);
        if !valid {
            bail!("invalid ui-scale '{scale}' (use 'auto' or 100..300 in steps of 25)");
        }
        config.compositor.ui_scale = norm;
    }

    config.save(cfg_path)?;
    println!("Updated runtime resources in {}:", cfg_path.display());
    println!("  vCPUs:              {}", config.vm.vcpus);
    println!("  Memory:             {} MB", config.vm.memory_mb);
    println!("  Display Resolution: {}", config.vm.display_resolution);
    println!("  UI Scale:           {}", config.compositor.ui_scale);
    println!("Restart the macOS runtime (`wsm stop && wsm start`) to apply VM hardware changes.");
    Ok(())
}

/// Apply the WSM v10 guest runtime profile inside macOS: disables ~95 heavy background
/// daemons (including PerfPowerServices, Spotlight indexing, Siri, Tips, notification banners,
/// desktop widgets, hot corners, startup chime) while preserving App Store, Apple ID, CoreAudio,
/// and Keychain.
pub fn cmd_trim(config: &WsmConfig, sudo_password: Option<String>, force: bool) -> Result<()> {
    let agent = AgentClient::new(&config.daemon.guest_agent_addr);
    if !agent.ping() {
        bail!("orchard-agent is not reachable at {}. Start and sign in to macOS first.", config.daemon.guest_agent_addr);
    }

    let script = build_guest_trim_script(sudo_password.as_deref(), force);
    let b64 = b64_encode(script.as_bytes());
    let run_cmd = format!(
        "printf '%s' '{b64}' | base64 -D > /tmp/orchard-trim.zsh && zsh /tmp/orchard-trim.zsh; rc=$?; rm -f /tmp/orchard-trim.zsh; exit $rc"
    );

    println!("Applying Orchard / WSM guest performance profile inside macOS...");
    let (code, stdout, stderr) = exec_agent_long(&agent, &run_cmd, Duration::from_secs(90))?;
    if !stdout.is_empty() {
        print!("{stdout}");
    }
    if !stderr.is_empty() {
        eprint!("{stderr}");
    }
    if code != 0 {
        bail!("guest trim script exited with code {code}");
    }
    Ok(())
}

/// Tune booted iOS Simulator devices for lighter CPU usage (WSM `wsm-sim-tune.sh` parity).
pub fn cmd_sim_tune(config: &WsmConfig) -> Result<()> {
    let agent = AgentClient::new(&config.daemon.guest_agent_addr);
    if !agent.ping() {
        bail!("orchard-agent is not reachable at {}.", config.daemon.guest_agent_addr);
    }

    let script = r#"#!/bin/zsh
devices=~/Library/Developer/CoreSimulator/Devices
defaults write com.apple.iphonesimulator ShowChrome -bool false
count=0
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
    echo "TUNED $udid"
    count=$((count + 1))
done
echo "Simulator chrome disabled; tuned $count booted device(s)."
"#;
    let b64 = b64_encode(script.as_bytes());
    let run_cmd = format!(
        "printf '%s' '{b64}' | base64 -D > /tmp/orchard-sim-tune.zsh && zsh /tmp/orchard-sim-tune.zsh; rc=$?; rm -f /tmp/orchard-sim-tune.zsh; exit $rc"
    );
    let (code, stdout, stderr) = exec_agent_long(&agent, &run_cmd, Duration::from_secs(60))?;
    if !stdout.is_empty() {
        print!("{stdout}");
    }
    if !stderr.is_empty() {
        eprint!("{stderr}");
    }
    if code != 0 {
        bail!("simulator tuning exited with code {code}");
    }
    Ok(())
}

/// Real in-guest `.dmg`, `.pkg`, `.mpkg`, `.zip`, `.xip`, `.tar.*`, or `.app` installer
/// matching `mxhm11cr/WSM`'s `wsm-install.sh`, including automatic Xcode first-launch setup.
pub fn cmd_install_live(config: &WsmConfig, host_path: &Path) -> Result<()> {
    let agent = AgentClient::new(&config.daemon.guest_agent_addr);
    if !agent.ping() {
        bail!(
            "orchard-agent is not reachable at {}. Run `wsm start` and `wsm login` first.",
            config.daemon.guest_agent_addr
        );
    }

    let abs = std::fs::canonicalize(host_path)
        .with_context(|| format!("file not found: {}", host_path.display()))?;
    let file_name = abs
        .file_name()
        .and_then(|s| s.to_str())
        .context("invalid file name")?
        .to_string();

    // Stage file into drops/to-macos so macOS fetches it over 10.0.2.2:47905 (or via /Volumes/Host)
    let drops_dir = default_data_dir().join("drops").join("to-macos");
    std::fs::create_dir_all(&drops_dir)?;
    let staged = drops_dir.join(&file_name);
    if abs != staged {
        if abs.is_dir() {
            bail!("directory bundle install: zip '{}' first or pass .dmg/.pkg/.zip/.xip", abs.display());
        }
        println!("Staging '{}' to host bridge...", file_name);
        std::fs::copy(&abs, &staged)
            .with_context(|| format!("failed to copy {} to {}", abs.display(), staged.display()))?;
    }

    let script = build_guest_install_script(&file_name);
    let b64 = b64_encode(script.as_bytes());
    let run_cmd = format!(
        "printf '%s' '{b64}' | base64 -D > /tmp/orchard-install.zsh && zsh /tmp/orchard-install.zsh; rc=$?; rm -f /tmp/orchard-install.zsh; exit $rc"
    );

    println!("Installing '{}' inside macOS...", file_name);
    let (code, stdout, stderr) = exec_agent_long(&agent, &run_cmd, Duration::from_secs(600))?;
    if !stdout.is_empty() {
        print!("{stdout}");
    }
    if !stderr.is_empty() {
        eprint!("{stderr}");
    }
    if code != 0 {
        bail!("in-guest installation failed with exit code {code}");
    }
    Ok(())
}

/// Register HKCU Windows Explorer double-click handlers for `.dmg`, `.pkg`, and `.app`.
pub fn cmd_register_shell() -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        let exe = std::env::current_exe().context("cannot resolve current wsm.exe path")?;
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
        println!("Registered Windows Explorer double-click handlers (HKCU) for .dmg, .pkg, and .app.");
        println!("  Handler: \"{exe_str}\" install \"%1\"");
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        println!("Shell file associations on Linux are managed via XDG .desktop entries (`wsm apps --sync-shortcuts`).");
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
            bail!("failed to create HKCU\\{subkey}: {rc:?}");
        }
        let name_ptr = if value_name.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(val_w.as_ptr())
        };
        let set_rc = RegSetValueExW(hkey, name_ptr, None, REG_SZ, Some(data_bytes));
        let _ = RegCloseKey(hkey);
        if set_rc.is_err() {
            bail!("failed to write HKCU\\{subkey}: {set_rc:?}");
        }
    }
    Ok(())
}

/// Compact `macos.qcow2` with zstd compression while the VM is stopped (WSM `RuntimeHost::compact` parity).
pub fn cmd_compact(config: &WsmConfig) -> Result<()> {
    let agent = AgentClient::new(&config.daemon.guest_agent_addr);
    if agent.ping() {
        bail!("the macOS runtime is still running. Run `wsm stop` before `wsm compact`.");
    }

    let disk = &config.vm.disk_image;
    if !disk.is_file() {
        bail!("macOS disk image not found at {}", disk.display());
    }
    let before = std::fs::metadata(disk)?.len();
    let qimg = find_qemu_img(config)?;

    let tmp = disk.with_extension("compact.qcow2");
    let old = disk.with_extension("old.qcow2");
    let _ = std::fs::remove_file(&tmp);

    println!(
        "Compacting {} ({:.2} GiB) with zstd compression via {}...",
        disk.display(),
        before as f64 / (1024.0 * 1024.0 * 1024.0),
        qimg.display()
    );

    let status = std::process::Command::new(&qimg)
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
        .arg(disk)
        .arg(&tmp)
        .status()
        .context("failed to run qemu-img convert")?;

    if !status.success() {
        let _ = std::fs::remove_file(&tmp);
        bail!("qemu-img convert failed with {status}");
    }

    let check = std::process::Command::new(&qimg)
        .args(["check", "-q"])
        .arg(&tmp)
        .status()
        .context("failed to run qemu-img check")?;
    if !check.success() {
        let _ = std::fs::remove_file(&tmp);
        bail!("compacted image failed integrity check");
    }

    let _ = std::fs::remove_file(&old);
    std::fs::rename(disk, &old).context("failed to move original disk aside (is it in use?)")?;
    if let Err(e) = std::fs::rename(&tmp, disk) {
        let _ = std::fs::rename(&old, disk);
        bail!("failed to put compacted disk into place: {e}");
    }
    let _ = std::fs::remove_file(&old);

    let after = std::fs::metadata(disk)?.len();
    println!(
        "Compaction complete: {:.2} GiB -> {:.2} GiB (saved {:.2} GiB).",
        before as f64 / (1024.0 * 1024.0 * 1024.0),
        after as f64 / (1024.0 * 1024.0 * 1024.0),
        before.saturating_sub(after) as f64 / (1024.0 * 1024.0 * 1024.0)
    );
    Ok(())
}

/// Export a redacted diagnostic report to Desktop / logs directory (WSM `export_diagnostics` parity).
pub fn cmd_diagnostics(config: &WsmConfig, cfg_path: &Path) -> Result<()> {
    let caps = detect_host_capabilities();
    let vk = probe_vulkan();
    let data_dir = default_data_dir();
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

    report.push_str("\n== wsm.toml ==\n");
    report.push_str(&read_tail(cfg_path, 16 * 1024));

    for log_name in ["qemu.log", "reims60-qemu.log", "reims-qemu.log", "reims60-serial.log"] {
        let p = logs_dir.join(log_name);
        if p.is_file() {
            report.push_str(&format!("\n== {log_name} (tail) ==\n"));
            report.push_str(&read_tail(&p, 32 * 1024));
        }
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
    let clean = redact_diagnostic_text(&report, &username, &profile);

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
    println!("Exported redacted diagnostic report to {}", out_path.display());
    Ok(())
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
        bail!("orchard-agent is not reachable at {}. Sign in to macOS first.", config.daemon.guest_agent_addr);
    }

    let pw_esc = password.replace('\'', "'\\''");
    let cmd = if disable {
        format!(
            "printf '%s\\n' '{pw_esc}' | sudo -S -p '' defaults delete /Library/Preferences/com.apple.loginwindow autoLoginUser 2>/dev/null || true; \
             printf '%s\\n' '{pw_esc}' | sudo -S -p '' rm -f /etc/kcpassword; \
             echo 'Automatic login disabled.'"
        )
    } else {
        let kc = encode_kcpassword(password);
        let kc_b64 = b64_encode(&kc);
        let user_esc = user.replace('\'', "'\\''");
        format!(
            "printf '%s' '{kc_b64}' | base64 -D > /tmp/orchard.kc && \
             printf '%s\\n' '{pw_esc}' | sudo -S -p '' mv /tmp/orchard.kc /etc/kcpassword && \
             printf '%s\\n' '{pw_esc}' | sudo -S -p '' chmod 600 /etc/kcpassword && \
             printf '%s\\n' '{pw_esc}' | sudo -S -p '' chown root:wheel /etc/kcpassword && \
             printf '%s\\n' '{pw_esc}' | sudo -S -p '' defaults write /Library/Preferences/com.apple.loginwindow autoLoginUser -string '{user_esc}' && \
             printf '%s\\n' '{pw_esc}' | sudo -S -p '' defaults write /Library/Preferences/com.apple.loginwindow DisableScreenLock -bool true && \
             echo 'Automatic login enabled for {user_esc}.'"
        )
    };

    let (code, stdout, stderr) = exec_agent_long(&agent, &cmd, Duration::from_secs(30))?;
    if !stdout.is_empty() {
        print!("{stdout}");
    }
    if !stderr.is_empty() {
        eprint!("{stderr}");
    }
    if code != 0 {
        bail!("failed to configure macOS automatic login (exit {code})");
    }
    Ok(())
}

/// List or trigger an official Apple macOS 26 Tahoe full installer upgrade inside the guest.
pub fn cmd_upgrade_macos(config: &WsmConfig, version: Option<String>, fetch: bool) -> Result<()> {
    let agent = AgentClient::new(&config.daemon.guest_agent_addr);
    if !agent.ping() {
        bail!("orchard-agent is not reachable at {}.", config.daemon.guest_agent_addr);
    }

    if !fetch {
        println!("Querying Apple Software Update for available full macOS installers...");
        let (code, stdout, stderr) = exec_agent_long(
            &agent,
            "sw_vers; softwareupdate --list-full-installers 2>&1",
            Duration::from_secs(60),
        )?;
        print!("{stdout}");
        if !stderr.is_empty() {
            eprint!("{stderr}");
        }
        if code != 0 {
            bail!("softwareupdate exited with code {code}");
        }
        println!();
        println!("To download macOS 26 Tahoe (required for Xcode 26 / Apple Developer App), run:");
        println!("  wsm upgrade-macos --version 26.7.3 --fetch");
        return Ok(());
    }

    let ver = version.unwrap_or_else(|| "26.7.3".to_string());
    println!("Downloading macOS {ver} full installer from Apple (~17.5 GB)...");
    let cmd = format!(
        "softwareupdate --fetch-full-installer --full-installer-version '{}' 2>&1",
        ver.replace('\'', "")
    );
    let (code, stdout, stderr) = exec_agent_long(&agent, &cmd, Duration::from_secs(3600))?;
    print!("{stdout}");
    if !stderr.is_empty() {
        eprint!("{stderr}");
    }
    if code != 0 {
        bail!("failed to fetch macOS {ver} installer (exit {code})");
    }
    println!(
        "Downloaded! Start the upgrade inside macOS with:\n  wsm exec \"echo orchard | sudo -S '/Applications/Install macOS Tahoe.app/Contents/Resources/startosinstall' --agreetolicense --nointeraction --passprompt\""
    );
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

fn find_qemu_img(config: &WsmConfig) -> Result<PathBuf> {
    let exe = if cfg!(target_os = "windows") {
        "qemu-img.exe"
    } else {
        "qemu-img"
    };
    if let Some(q) = &config.vm.qemu_binary {
        if let Some(dir) = q.parent() {
            let cand = dir.join(exe);
            if cand.is_file() {
                return Ok(cand);
            }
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
    match std::fs::read(path) {
        Ok(bytes) => {
            let start = bytes.len().saturating_sub(max_bytes);
            String::from_utf8_lossy(&bytes[start..]).into_owned()
        }
        Err(_) => "(missing)\n".to_string(),
    }
}

fn exec_agent_long(
    agent: &AgentClient,
    script: &str,
    timeout: Duration,
) -> Result<(i32, String, String)> {
    let v = agent.request_with_timeout(
        serde_json::json!({
            "cmd": "exec",
            "command": script,
            "args": [],
        }),
        timeout,
    )?;
    let code = v.get("exit_code").and_then(|c| c.as_i64()).unwrap_or(1) as i32;
    let stdout = v
        .get("stdout")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let stderr = v
        .get("stderr")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    Ok((code, stdout, stderr))
}

fn build_guest_trim_script(sudo_password: Option<&str>, force: bool) -> String {
    let sudo_prefix = match sudo_password {
        Some(pw) => {
            let esc = pw.replace('\'', "'\\''");
            format!("S() {{ printf '%s\\n' '{esc}' | sudo -S -p '' \"$@\" 2>/dev/null; }}")
        }
        None => "S() { sudo -n \"$@\" 2>/dev/null; }".to_string(),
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
for j in com.apple.appstoreagent com.apple.appstorecomponentsd com.apple.commerce com.apple.amsaccountsd com.apple.identityservicesd; do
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

fn build_guest_install_script(file_name: &str) -> String {
    let safe = file_name.replace('\'', "'\\''");
    format!(
        r#"#!/bin/zsh
setopt NULL_GLOB
work=$(mktemp -d /tmp/orchard-install.XXXXXX)
mounts=()
cleanup() {{ for m in $mounts; do hdiutil detach "$m" -force -quiet 2>/dev/null; done; rm -rf "$work"; }}
trap cleanup EXIT

src="$work/{safe}"
curl -fLsS "http://10.0.2.2:47905/to-macos/{safe}" -o "$src" || {{ echo "ERROR: failed to download {safe} from host bridge" >&2; exit 1; }}

typeset -a installed

fixup_app() {{
  local a="$1" plist="$1/Contents/Info.plist" exe bin archs bid
  [[ -f "$plist" ]] || return 0
  xattr -dr com.apple.quarantine "$a" 2>/dev/null || true
  xattr -dr com.apple.provenance "$a" 2>/dev/null || true
  exe=$(/usr/libexec/PlistBuddy -c "Print :CFBundleExecutable" "$plist" 2>/dev/null)
  bin="$a/Contents/MacOS/$exe"
  if [[ -n "$exe" && -f "$bin" ]]; then
    archs=$(lipo -archs "$bin" 2>/dev/null)
    if [[ -n "$archs" && "$archs" != *x86_64* ]]; then
      echo "ERROR: ${{a:t:r}} is Apple Silicon only ($archs) and cannot run on x86_64 macOS" >&2
      return 2
    fi
  fi
  bid=$(/usr/libexec/PlistBuddy -c "Print :CFBundleIdentifier" "$plist" 2>/dev/null)
  if [[ "$bid" != com.apple.* ]] && ! codesign --verify --deep --strict "$a" >/dev/null 2>&1; then
    codesign --force --deep --sign - "$a" >/dev/null 2>&1 || true
  fi
  if [[ "$bid" == com.apple.dt.Xcode ]]; then
    local dev="$a/Contents/Developer"
    sudo -n xcode-select -s "$dev" 2>/dev/null || true
    sudo -n "$dev/usr/bin/xcodebuild" -license accept 2>/dev/null || true
    sudo -n "$dev/usr/bin/xcodebuild" -runFirstLaunch 2>&1 || true
    sudo -n /usr/sbin/DevToolsSecurity -enable 2>/dev/null || true
    sudo -n dseditgroup -o edit -a "$(whoami)" -t user _developer 2>/dev/null || true
  fi
  /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$a" >/dev/null 2>&1 || true
  echo "INSTALLED: $a ($bid)"
}}

install_app() {{
  local s="$1" dst="/Applications/${{1:t}}"
  rm -rf "$dst" 2>/dev/null || sudo -n rm -rf "$dst" 2>/dev/null
  ditto "$s" "$dst" || sudo -n ditto "$s" "$dst" || {{ echo "ERROR: could not copy ${{1:t}}" >&2; exit 1; }}
  installed+=("$dst")
}}

handle_dir() {{
  local d="$1" found=0
  for a in "$d"/*.app "$d"/*/*.app; do
    [[ -L "$a" || -L "${{a:h}}" ]] && continue
    install_app "$a"; found=1
  done
  (( found )) && return 0
  for p in "$d"/*.pkg "$d"/*.mpkg; do
    [[ -L "$p" ]] && continue
    sudo -n installer -pkg "$p" -target / || {{ echo "ERROR: installer failed for ${{p:t}}" >&2; exit 1; }}
    found=1
  done
  (( found )) || {{ echo "ERROR: no .app or .pkg found inside archive" >&2; exit 1; }}
}}

case "${{src:l}}" in
  *.dmg)
    mp="$work/mnt"
    mkdir -p "$mp"
    yes | hdiutil attach -nobrowse -readonly -noautoopen -noverify -mountpoint "$mp" "$src" >/dev/null 2>&1 || {{ echo "ERROR: failed to mount dmg" >&2; exit 1; }}
    mounts+=("$mp")
    handle_dir "$mp" ;;
  *.pkg|*.mpkg)
    sudo -n installer -pkg "$src" -target / || {{ echo "ERROR: package installer failed" >&2; exit 1; }} ;;
  *.zip)
    out="$work/zip"; mkdir -p "$out"
    ditto -x -k "$src" "$out" || {{ echo "ERROR: unzip failed" >&2; exit 1; }}
    rm -rf "$out/__MACOSX"
    handle_dir "$out" ;;
  *.xip)
    out="$work/xip"; mkdir -p "$out"
    ( cd "$out" && xip --expand "$src" ) || {{ echo "ERROR: xip expand failed" >&2; exit 1; }}
    handle_dir "$out" ;;
  *.tar|*.tar.gz|*.tgz|*.tar.xz|*.tar.bz2)
    out="$work/tar"; mkdir -p "$out"
    tar -xf "$src" -C "$out" || {{ echo "ERROR: tar extract failed" >&2; exit 1; }}
    handle_dir "$out" ;;
  *)
    echo "ERROR: unsupported installer format: {safe}" >&2; exit 1 ;;
esac

for a in ${{(u)installed}}; do
  fixup_app "$a"
done
"#
    )
}

#[cfg(test)]
mod tests {
    use super::{encode_kcpassword, redact_diagnostic_text, validate_resource_limits};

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
    fn redacts_username_and_profile_from_diagnostics() {
        let raw = r"Path: C:\Users\Alice\AppData\Local\wsm-rs\Alice.log";
        let out = redact_diagnostic_text(raw, "Alice", r"C:\Users\Alice");
        assert!(!out.contains("Alice"));
        assert!(out.contains("<redacted>"));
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
