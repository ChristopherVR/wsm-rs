//! WSL-compatible command surface.
//!
//! `wsm` accepts the same top-level forms as `wsl.exe`, so muscle memory and scripts carry over:
//!
//! | WSL                                   | Orchard                                  |
//! |---------------------------------------|------------------------------------------|
//! | `wsl`                                 | `wsm` (interactive macOS shell)          |
//! | `wsl ls -la` / `wsl -- ls` / `wsl -e` | `wsm ls -la` / `wsm -- ls` / `wsm -e ls` |
//! | `wsl -d <distro>` / `-u <user>`       | `wsm -d <instance>` / `-u <user>`        |
//! | `wsl --cd <dir>`                      | `wsm --cd <dir>` (host paths translated) |
//! | `wsl -l -v` / `--running` / `-o`      | `wsm -l -v` / `--running` / `-o`         |
//! | `wsl --shutdown` / `-t <distro>`      | `wsm --shutdown` / `-t <instance>`       |
//! | `wsl --export` / `--import`           | `wsm --export` / `--import`              |
//! | `wsl --unregister` / `-s`             | `wsm --unregister` / `-s`                |
//! | `wsl --install` / `--status`          | `wsm --install` / `--status`             |
//! | `wsl --mount` / `--update`            | `wsm --mount` / `--update`               |
//!
//! An *instance* is one macOS VM with its own disk, config, and port block (like a WSL
//! distribution). The built-in instance is called `macOS` and uses the default `wsm.toml`.
//! Imported instances live under `<config dir>/instances/<name>/wsm.toml`.

use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use wsm_core::{DaemonConfig, WsmConfig, default_config_path};
use wsm_daemon::{DaemonRequest, DaemonResponse, send_daemon_request};
use wsm_hypervisor::VmState;

/// Name of the instance backed by the default `wsm.toml`.
pub const DEFAULT_INSTANCE: &str = "macOS";

/// Rewrite WSL-style arguments into `wsm` subcommands. The parser knows all names and aliases,
/// so an argument that is one of them is left alone; any other leading word is a program to run
/// inside macOS, exactly like `wsl <program> [args]`.
pub fn translate_args(raw: Vec<OsString>, command: &clap::Command) -> Vec<OsString> {
    let mut it = raw.into_iter();
    let mut out: Vec<OsString> = it.next().into_iter().collect(); // argv[0]
    let rest: Vec<OsString> = it.collect();

    let mut guest_options = Vec::new();
    let mut i = 0;
    // Leading global options (WSL accepts them before the command).
    while i < rest.len() {
        // Keep paths in their original encoding, including a non-UTF-8 --config=PATH.
        if rest[i].as_encoded_bytes().starts_with(b"--config=")
            || rest[i].as_encoded_bytes().starts_with(b"--instance=")
        {
            out.push(rest[i].clone());
            i += 1;
            continue;
        }
        let Some(arg) = rest[i].to_str() else { break };
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
        if !matches!(
            name,
            "-d" | "--distribution" | "--instance" | "-u" | "--user" | "--cd" | "--config"
        ) {
            break;
        }
        let value = if let Some(value) = inline {
            OsString::from(value)
        } else {
            let Some(value) = rest.get(i + 1) else { break };
            // Never eat an option as a username and then open a shell.
            if value.as_encoded_bytes().starts_with(b"-") && value != "-" {
                if matches!(value.to_str(), Some("--help" | "-h" | "--version" | "-V")) {
                    out.push(value.clone());
                    return out;
                }
                break;
            }
            i += 1;
            value.clone()
        };
        match name {
            "-d" | "--distribution" | "--instance" => {
                out.push("--instance".into());
                out.push(value);
            }
            "-u" | "--user" => guest_options.push(("--user", value)),
            "--cd" => guest_options.push(("--cd", value)),
            _ => {
                out.push("--config".into());
                out.push(value);
            }
        }
        i += 1;
    }
    let rest = &rest[i..];
    let s = |k: usize| rest.get(k).map(|a| a.to_string_lossy().into_owned());

    // Let Clap diagnose duplicates and unsupported options (notably --user
    // for an interactive shell) instead of silently running as another user.
    let append_guest_options = |out: &mut Vec<OsString>, subcommand: &str| {
        for (name, value) in &guest_options {
            out.push(if subcommand == "exec" && *name == "--cd" {
                "--cwd".into()
            } else {
                (*name).into()
            });
            out.push(value.clone());
        }
    };
    let exec_prefix = |out: &mut Vec<OsString>| {
        out.push("exec".into());
        out.push("--wsl".into());
        append_guest_options(out, "exec");
        out.push("--".into());
    };

    let Some(first) = s(0) else {
        out.push("shell".into());
        append_guest_options(&mut out, "shell");
        return out;
    };
    let tail = || rest[1..].iter().cloned();
    let sub = command.find_subcommand(&first);
    if let Some(name @ ("exec" | "shell")) = sub.map(clap::Command::get_name) {
        out.push(rest[0].clone());
        append_guest_options(&mut out, name);
        out.extend(tail());
        return out;
    }
    let mapped: Option<&str> = match first.as_str() {
        "--" | "-e" | "--exec" => {
            exec_prefix(&mut out);
            out.extend(tail());
            return out;
        }
        "-l" | "--list" => {
            out.push("list".into());
            for a in tail() {
                let m = match a.to_string_lossy().as_ref() {
                    "-v" | "--verbose" => "--verbose".into(),
                    "-o" | "--online" => "--online".into(),
                    "-q" | "--quiet" => "--quiet".into(),
                    "--all" => "--all".into(),
                    "--running" => "--running".into(),
                    _ => a,
                };
                out.push(m);
            }
            return out;
        }
        "-t" | "--terminate" => {
            if matches!(s(1).as_deref(), Some("-h" | "--help"))
                || matches!(s(2).as_deref(), Some("-h" | "--help"))
            {
                out.push("stop".into());
                out.push("--help".into());
                return out;
            }
            // Only rewrite a standalone terminate request. A global --config
            // or a second --instance after stop would override the actual target.
            // Leave ambiguous invocations for Clap to reject before dispatch.
            if out.len() > 1 || !guest_options.is_empty() || rest.len() > 2 {
                out.extend(rest.iter().cloned());
                return out;
            }
            out.push("--instance".into());
            if let Some(name) = rest.get(1) {
                out.push(name.clone());
                out.push("stop".into());
                out.push("--force".into());
            }
            return out;
        }
        "-s" | "--set-default" | "--set-default-distro" => Some("set-default"),
        "--shutdown" => Some("shutdown"),
        "--export" => Some("export"),
        "--import" => Some("import"),
        "--unregister" => Some("unregister"),
        "--status" => Some("status"),
        "--install" => Some("install-os"),
        "--update" => Some("update"),
        "--mount" => Some("mount-host"),
        "--manage" => Some("resources"),
        _ => None,
    };
    if let Some(sub) = mapped {
        out.push(sub.into());
        out.extend(tail());
        return out;
    }
    // Clap adds its help command when parsing, after this lookup.
    // Keep `wsm help <command>` local. Explicit `wsm -- help` still runs in macOS.
    if first.starts_with('-') || first == "help" || sub.is_some() {
        out.extend(rest.iter().cloned());
        return out;
    }
    // `wsm <program> [args...]`: run it inside macOS.
    exec_prefix(&mut out);
    out.extend(rest.iter().cloned());
    out
}

fn config_dir() -> PathBuf {
    default_config_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn instances_dir() -> PathBuf {
    config_dir().join("instances")
}

fn default_marker() -> PathBuf {
    config_dir().join("default-instance")
}

fn valid_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        || name.starts_with('.')
    {
        bail!("{}", tr!("invalid instance name '{}': use letters, digits, '-', '_' or '.'", name));
    }
    Ok(())
}

pub(crate) fn instance_config_path(name: &str) -> PathBuf {
    if name.eq_ignore_ascii_case(DEFAULT_INSTANCE) {
        default_config_path()
    } else {
        instances_dir().join(name).join("wsm.toml")
    }
}

/// The name of the default instance (`wsm -s <name>` changes it).
pub fn default_instance() -> String {
    std::fs::read_to_string(default_marker())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && instance_config_path(s).is_file())
        .unwrap_or_else(|| DEFAULT_INSTANCE.to_string())
}

/// Config file for `--instance` (or the default instance when none was given).
pub fn resolve_config_path(instance: Option<&str>) -> Result<PathBuf> {
    let name = match instance {
        Some(n) => n.to_string(),
        None => default_instance(),
    };
    if name.eq_ignore_ascii_case(DEFAULT_INSTANCE) {
        return Ok(default_config_path());
    }
    valid_name(&name)?;
    let path = instance_config_path(&name);
    if !path.is_file() {
        bail!("{}", tr!("there is no macOS instance named '{}'. See `wsm --list`.", name));
    }
    // An instance imported before the firmware existed still points at the shared files;
    // give it private copies now, before anything can start it.
    if let Err(e) = isolate_instance_config_firmware(&path) {
        eprintln!("{}", tr!("warning: could not give {} its own firmware copies: {}", name, format_args!("{:#}", e)));
    }
    Ok(path)
}

/// Point `cfg` at private copies (inside `dir`) of the firmware files QEMU opens read-write:
/// the UEFI variable store (`OVMF_VARS`) and the OpenCore boot disk. Sharing them between
/// instances would let two VMs write the same NVRAM and EFI image (or make QEMU refuse to
/// start the second one on the image lock). A source that does not exist yet is left as is
/// and copied on a later call. Returns whether `cfg` changed.
fn isolate_instance_firmware(cfg: &mut WsmConfig, dir: &Path) -> Result<bool> {
    let mut changed = false;
    for path in [&mut cfg.vm.ovmf_vars, &mut cfg.vm.opencore_image] {
        if path.parent() == Some(dir) {
            continue;
        }
        let Some(file_name) = path.file_name() else {
            continue;
        };
        let private = dir.join(file_name);
        // The config points outside the instance: either the import ran before the firmware
        // existed, or the user chose a new file (`wsm -d <i> setup --opencore ...`). Either
        // way the configured file is the one to use, so (re)copy it over any older private copy.
        if !path.is_file() {
            continue; // not installed yet; copied once it exists
        }
        std::fs::create_dir_all(dir)?;
        // Copy under a temporary name unique to this process, then rename into place: a
        // failed copy never leaves a truncated image, and two `wsm` processes doing this at
        // once never write the same temporary file.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let partial = dir.join(format!(
            "{}.{}-{nanos}.partial",
            file_name.to_string_lossy(),
            std::process::id()
        ));
        if let Err(e) = std::fs::copy(&*path, &partial) {
            let _ = std::fs::remove_file(&partial);
            return Err(e).with_context(|| {
                tr!("failed to copy {} to {}", path.display(), partial.display())
            });
        }
        if let Err(e) = std::fs::rename(&partial, &private) {
            let _ = std::fs::remove_file(&partial);
            // Typically the instance is running and holds its current copy open.
            return Err(e).with_context(|| {
                tr!("could not replace {} (is this instance running?)", private.display())
            });
        }
        *path = private;
        changed = true;
    }
    Ok(changed)
}

/// [`isolate_instance_firmware`] for the instance config at `cfg_path`, saving it if needed.
fn isolate_instance_config_firmware(cfg_path: &Path) -> Result<()> {
    let dir = cfg_path.parent().context(tr!("bad instance path"))?;
    let mut cfg = WsmConfig::load_or_default(cfg_path)?;
    if isolate_instance_firmware(&mut cfg, dir)? {
        cfg.save(cfg_path)?;
    }
    Ok(())
}

/// All registered instances, default first.
pub fn list_instances() -> Vec<String> {
    let mut names = vec![DEFAULT_INSTANCE.to_string()];
    if let Ok(rd) = std::fs::read_dir(instances_dir()) {
        let mut extra: Vec<String> = rd
            .flatten()
            .filter(|e| e.path().join("wsm.toml").is_file())
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .collect();
        extra.sort();
        names.extend(extra);
    }
    names
}

/// Host ports every other instance is configured with (so a moved port never takes one).
pub fn other_instance_ports(current_cfg: &Path) -> std::collections::BTreeSet<u16> {
    let mut out = std::collections::BTreeSet::new();
    for name in list_instances() {
        let path = instance_config_path(&name);
        if path == current_cfg || !path.is_file() {
            continue;
        }
        if let Ok(cfg) = WsmConfig::load_or_default(&path) {
            out.extend(
                wsm_core::ports::instance_ports(&cfg.daemon)
                    .into_iter()
                    .map(|(_, p)| p),
            );
        }
    }
    out
}

pub(crate) async fn instance_state(config: &WsmConfig) -> VmState {
    match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        send_daemon_request(&config.daemon.control_addr, &DaemonRequest::Status),
    )
    .await
    {
        Ok(Ok(DaemonResponse::Status(st))) => st.state,
        _ => VmState::Stopped,
    }
}

fn state_label(st: VmState) -> &'static str {
    match st {
        VmState::Running => tr!("Running"),
        VmState::Paused => tr!("Paused"),
        VmState::Starting => tr!("Starting"),
        VmState::Stopping => tr!("Stopping"),
        VmState::Stopped => tr!("Stopped"),
        VmState::Error => tr!("Error"),
    }
}

/// `wsm --list [--verbose] [--running] [--quiet] [--online]`.
pub async fn cmd_list(verbose: bool, running: bool, quiet: bool, online: bool) -> Result<()> {
    if online {
        println!("{}", tr!("macOS releases that `wsm --install --macos <NAME>` can download from Apple:\n"));
        println!("  {:<10} {}", tr!("NAME"), tr!("VERSION"));
        for (name, ver) in [
            ("tahoe", tr!("macOS 26 (default)")),
            ("sequoia", "macOS 15"),
            ("sonoma", "macOS 14"),
            ("ventura", "macOS 13"),
            ("monterey", "macOS 12"),
        ] {
            println!("  {name:<10} {ver}");
        }
        return Ok(());
    }
    let default = default_instance();
    let mut rows = Vec::new();
    for name in list_instances() {
        let path = instance_config_path(&name);
        let Ok(cfg) = WsmConfig::load_or_default(&path) else {
            continue;
        };
        if name != DEFAULT_INSTANCE || path.is_file() || cfg.vm.disk_image.is_file() {
            let st = instance_state(&cfg).await;
            if running && !matches!(st, VmState::Running | VmState::Paused) {
                continue;
            }
            rows.push((name, st, cfg));
        }
    }
    if quiet {
        for (name, _, _) in rows {
            println!("{name}");
        }
        return Ok(());
    }
    if rows.is_empty() {
        let reason = if running {
            tr!("No macOS instances are running.")
        } else {
            tr!("No macOS instances are installed. Install one with `wsm --install`.")
        };
        println!("{reason}");
        return Ok(());
    }
    if verbose {
        println!("  {:<16} {:<9} {:<7} {:<6} {}", tr!("NAME"), tr!("STATE"), "VCPUS", "RAM", tr!("DISK"));
        for (name, st, cfg) in rows {
            let mark = if name == default { '*' } else { ' ' };
            println!(
                "{mark} {:<16} {:<9} {:<7} {:<6} {}",
                name,
                state_label(st),
                cfg.vm.vcpus,
                format!("{}G", cfg.vm.memory_mb / 1024),
                cfg.vm.disk_image.display()
            );
        }
    } else {
        println!("{}", tr!("Orchard macOS instances:"));
        for (name, _, _) in rows {
            if name == default {
                println!("{}", tr!("{} (Default)", name));
            } else {
                println!("{name}");
            }
        }
    }
    Ok(())
}

/// `wsm --shutdown`: gracefully stop every running instance.
/// Stops every instance's VM and its `wsmd`, so the next command starts fresh daemons that
/// read `wsm.toml` again (like `wsl --shutdown`, which is how WSL applies `.wslconfig`).
pub async fn cmd_shutdown() -> Result<()> {
    let mut stopped = 0;
    let mut failures = Vec::new();
    for name in list_instances() {
        let Ok(cfg) = WsmConfig::load_or_default(&instance_config_path(&name)) else {
            continue;
        };
        let state = instance_state(&cfg).await;
        if matches!(state, VmState::Running | VmState::Paused) {
            println!("{}", tr!("Shutting down {}...", name));
            stopped += 1;
        }
        // Every reachable daemon exits, also with the VM already stopped, so config edits
        // apply on the next start. An unreachable daemon is simply not running.
        match send_daemon_request(&cfg.daemon.control_addr, &DaemonRequest::Shutdown).await {
            Ok(DaemonResponse::Error { message }) => {
                failures.push(tr!("could not shut down {}: {}", name, message));
            }
            Ok(DaemonResponse::CutOff { message }) => eprintln!("{name}: {message}"),
            _ => {}
        }
    }
    if !failures.is_empty() {
        bail!("{}", failures.join("\n"));
    }
    if stopped == 0 {
        println!("{}", tr!("No macOS instance is running."));
    }
    Ok(())
}

async fn require_stopped(name: &str, cfg: &WsmConfig) -> Result<()> {
    let st = instance_state(cfg).await;
    if st != VmState::Stopped && st != VmState::Error {
        bail!("{}", tr!("{} is {}. Stop it first: wsm --terminate {}", name, state_label(st), name));
    }
    Ok(())
}

fn run_tar(args: &[&std::ffi::OsStr]) -> Result<()> {
    let status = std::process::Command::new("tar")
        .args(args)
        .status()
        .context(tr!("failed to run `tar` (ships with Windows 10+ and every Linux distribution)"))?;
    if !status.success() {
        bail!("{}", tr!("`tar` failed ({})", status));
    }
    Ok(())
}

/// `std::fs::canonicalize` without the Windows `\\?\` verbatim prefix, which QEMU and many
/// tools do not accept.
fn absolute(p: &Path) -> Result<PathBuf> {
    let c = std::fs::canonicalize(p).with_context(|| format!("{} does not exist", p.display()))?;
    let s = c.to_string_lossy().into_owned();
    Ok(match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => c,
    })
}

fn is_disk_image(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("qcow2"))
}

/// `wsm --export <instance> <file>`: a `.qcow2` file name exports only the disk; anything else
/// writes a tar archive with the disk and the instance's `wsm.toml`.
pub async fn cmd_export(name: &str, file: &Path) -> Result<()> {
    let cfg_path = resolve_config_path(Some(name))?;
    let cfg = WsmConfig::load_or_default(&cfg_path)?;
    require_stopped(name, &cfg).await?;
    let disk = &cfg.vm.disk_image;
    if !disk.is_file() {
        bail!("{}", tr!("{} has no disk image at {}", name, disk.display()));
    }
    println!("{}", tr!("Exporting {} to {} (this can take a while)...", name, file.display()));
    if is_disk_image(file) {
        std::fs::copy(disk, file)
            .with_context(|| tr!("failed to copy {} to {}", disk.display(), file.display()))?;
    } else {
        let staging = std::env::temp_dir().join(format!(
            "wsm-export-{}",
            wsm_integration::random_token_hex(8)?
        ));
        std::fs::create_dir_all(&staging)?;
        let manifest = staging.join("wsm.toml");
        cfg.save(&manifest)?;
        let disk_dir = disk.parent().context(tr!("disk image has no parent folder"))?;
        let disk_name = disk.file_name().context(tr!("disk image has no file name"))?;
        let result = run_tar(&[
            "-cf".as_ref(),
            file.as_os_str(),
            "-C".as_ref(),
            staging.as_os_str(),
            "wsm.toml".as_ref(),
            "-C".as_ref(),
            disk_dir.as_os_str(),
            disk_name,
        ]);
        let _ = std::fs::remove_dir_all(&staging);
        result?;
    }
    println!("{}", tr!("Export complete."));
    Ok(())
}

fn next_instance_index() -> Result<u16> {
    let mut used = vec![0u16];
    for name in list_instances() {
        if let Ok(cfg) = WsmConfig::load_or_default(&instance_config_path(&name))
            && let Some(port) = cfg
                .daemon
                .control_addr
                .rsplit_once(':')
                .and_then(|(_, p)| p.parse::<u16>().ok())
            && port >= 47900
        {
            used.push((port - 47900) / 10);
        }
    }
    (1..=99)
        .find(|i| !used.contains(i))
        .context(tr!("too many instances (99 maximum)"))
}

/// `wsm --import <instance> <install dir> <file> [--in-place]`.
pub async fn cmd_import(name: &str, install_dir: &Path, file: &Path, in_place: bool) -> Result<()> {
    valid_name(name)?;
    if name.eq_ignore_ascii_case(DEFAULT_INSTANCE) || instance_config_path(name).is_file() {
        bail!("{}", tr!("an instance named '{}' already exists", name));
    }
    if !file.is_file() {
        bail!("{}", tr!("{} does not exist", file.display()));
    }
    let mut cfg = WsmConfig::default();
    let disk = if in_place {
        if !is_disk_image(file) {
            bail!("{}", tr!("--in-place needs a .qcow2 disk image"));
        }
        absolute(file)?
    } else {
        std::fs::create_dir_all(install_dir)
            .with_context(|| tr!("cannot create {}", install_dir.display()))?;
        let install_dir = absolute(install_dir)?;
        println!("{}", tr!("Importing {} into {} (this can take a while)...", name, install_dir.display()));
        if is_disk_image(file) {
            let dst = install_dir.join("macos.qcow2");
            std::fs::copy(file, &dst)?;
            dst
        } else {
            run_tar(&["-xf".as_ref(), file.as_os_str(), "-C".as_ref(), install_dir.as_os_str()])?;
            let manifest = install_dir.join("wsm.toml");
            if manifest.is_file() {
                if let Ok(exported) = WsmConfig::load_or_default(&manifest) {
                    // Keep the exported VM's hardware settings; paths and ports are local.
                    cfg.vm.vcpus = exported.vm.vcpus;
                    cfg.vm.memory_mb = exported.vm.memory_mb;
                    cfg.vm.display_resolution = exported.vm.display_resolution;
                    cfg.vm.network_mode = exported.vm.network_mode;
                    cfg.vm.mac_address = exported.vm.mac_address;
                    cfg.compositor = exported.compositor;
                }
                let _ = std::fs::remove_file(&manifest);
            }
            std::fs::read_dir(&install_dir)?
                .flatten()
                .map(|e| e.path())
                .find(|p| is_disk_image(p))
                .context(tr!("the archive does not contain a .qcow2 disk image"))?
        }
    };
    cfg.vm.name = name.to_string();
    cfg.vm.disk_image = disk;
    // The instance's own install-time files (`wsm -d <name> install-os` keeps its recovery
    // image, setup state and account there), never the built-in instance's data folder.
    std::fs::create_dir_all(install_dir)
        .with_context(|| tr!("cannot create {}", install_dir.display()))?;
    cfg.vm.data_dir = Some(absolute(install_dir)?);
    cfg.vm.install_media = None;
    cfg.daemon = DaemonConfig::for_instance(next_instance_index()?);
    // Copy the firmware the default instance boots from (it may have been customized with
    // `wsm setup --opencore`), never share it.
    if let Ok(default_cfg) = WsmConfig::load_or_default(&default_config_path()) {
        cfg.vm.ovmf_code = default_cfg.vm.ovmf_code;
        cfg.vm.ovmf_vars = default_cfg.vm.ovmf_vars;
        cfg.vm.opencore_image = default_cfg.vm.opencore_image;
    }
    let path = instance_config_path(name);
    let instance_dir = path.parent().context(tr!("bad instance path"))?;
    std::fs::create_dir_all(instance_dir)?;
    isolate_instance_firmware(&mut cfg, instance_dir)?;
    cfg.save(&path)?;
    println!(
        "{}", tr!("Imported {}. Start it with `wsm -d {}` (ports: control {}, VNC {}).", name, name, cfg.daemon.control_addr, cfg.daemon.vnc_addr));
    Ok(())
}

/// `wsm --unregister <instance> [--yes]`: delete the instance and its disk.
pub async fn cmd_unregister(name: &str, yes: bool) -> Result<()> {
    let cfg_path = resolve_config_path(Some(name))?;
    let cfg = WsmConfig::load_or_default(&cfg_path)?;
    require_stopped(name, &cfg).await?;
    if !yes {
        if !std::io::stdin().is_terminal() {
            bail!("{}", tr!("refusing to delete {} without confirmation; pass --yes", name));
        }
        eprint!(
            "{}", tr!("This permanently deletes {} and its disk {}. Type the instance name to confirm: ", name, cfg.vm.disk_image.display()));
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if line.trim() != name {
            bail!("{}", tr!("not confirmed; nothing was deleted"));
        }
    }
    if cfg.vm.disk_image.is_file() {
        std::fs::remove_file(&cfg.vm.disk_image)
            .with_context(|| tr!("could not delete {}", cfg.vm.disk_image.display()))?;
    }
    let _ = std::fs::remove_file(wsm_hypervisor::qemu::starts_list(&cfg.vm.disk_image));
    if name.eq_ignore_ascii_case(DEFAULT_INSTANCE) {
        println!("{}", tr!("Deleted the {} disk. Reinstall with `wsm --install`.", DEFAULT_INSTANCE));
    } else {
        std::fs::remove_dir_all(cfg_path.parent().context(tr!("bad instance path"))?)?;
        if default_instance() == name {
            let _ = std::fs::remove_file(default_marker());
        }
        println!("{}", tr!("Unregistered {}.", name));
    }
    Ok(())
}

/// `wsm --set-default <instance>`.
pub fn cmd_set_default(name: &str) -> Result<()> {
    resolve_config_path(Some(name))?;
    std::fs::create_dir_all(config_dir())?;
    std::fs::write(default_marker(), name)?;
    println!("{}", tr!("{} is now the default instance.", name));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{CommandFactory, Parser};

    fn t(args: &[&str]) -> Vec<String> {
        let mut raw = vec![OsString::from("wsm")];
        raw.extend(args.iter().map(OsString::from));
        translate_args(raw, &crate::Cli::command())
            .into_iter()
            .skip(1)
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    fn parse(args: &[&str]) -> Result<crate::Cli, clap::Error> {
        crate::Cli::try_parse_from(std::iter::once("wsm".to_owned()).chain(t(args)))
    }

    #[test]
    fn bare_wsm_opens_a_shell() {
        assert_eq!(t(&[]), ["shell"]);
        assert_eq!(t(&["--cd", "~"]), ["shell", "--cd", "~"]);
    }

    #[test]
    fn unknown_word_runs_a_program_like_wsl() {
        assert_eq!(t(&["ls", "-la", "/tmp"]), ["exec", "--wsl", "--", "ls", "-la", "/tmp"]);
        assert_eq!(t(&["--", "start", "x"]), ["exec", "--wsl", "--", "start", "x"]);
        assert_eq!(t(&["-e", "uname"]), ["exec", "--wsl", "--", "uname"]);
    }

    #[test]
    fn global_options_carry_through() {
        assert_eq!(
            t(&["-d", "dev", "-u", "root", "--cd", "C:\\src", "whoami"]),
            ["--instance", "dev", "exec", "--wsl", "--user", "root", "--cwd", "C:\\src", "--", "whoami"]
        );
        assert_eq!(t(&["-d", "dev"]), ["--instance", "dev", "shell"]);
    }

    #[test]
    fn inline_global_values_keep_wsl_and_guest_routing() {
        let cli = parse(&["--config=path with spaces=a.toml", "--list", "-v"]).unwrap();
        assert_eq!(cli.config, Some(PathBuf::from("path with spaces=a.toml")));
        assert!(matches!(cli.command, crate::Commands::List { verbose: true, .. }));
        for selector in ["--instance=dev", "--distribution=dev"] {
            let cli = parse(&[selector, "--status"]).unwrap();
            assert_eq!(cli.instance.as_deref(), Some("dev"));
            assert!(matches!(cli.command, crate::Commands::Status { .. }));
        }
        assert_eq!(
            t(&["--instance=dev", "--user=alex", "--cd=/a=b", "pwd", "--help"]),
            ["--instance=dev", "exec", "--wsl", "--user", "alex", "--cwd", "/a=b", "--", "pwd", "--help"]
        );
    }

    #[test]
    fn explicit_exec_and_shell_aliases_keep_leading_guest_options() {
        let cli = parse(&["-u", "alex", "--cd", "/tmp", "exec", "--", "pwd"]).unwrap();
        let crate::Commands::Exec { user, cwd, wsl, command, .. } = cli.command else {
            panic!("expected explicit exec");
        };
        assert_eq!(user.as_deref(), Some("alex"));
        assert_eq!(cwd.as_deref(), Some("/tmp"));
        assert_eq!(command, ["pwd"]);
        assert!(!wsl);
        for alias in ["shell", "term", "terminal"] {
            let cli = parse(&["--cd=/tmp", alias]).unwrap();
            assert!(matches!(cli.command, crate::Commands::Shell { cd: Some(d), .. } if d == "/tmp"));
        }
    }

    #[test]
    fn missing_and_unsupported_guest_options_never_launch_a_shell_by_accident() {
        use clap::error::ErrorKind;
        for flag in ["-u", "--user", "--cd"] {
            assert_eq!(parse(&[flag, "--help"]).unwrap_err().kind(), ErrorKind::DisplayHelp);
            assert_eq!(parse(&[flag, "--version"]).unwrap_err().kind(), ErrorKind::DisplayVersion);
            assert_eq!(parse(&[flag, "--invalid"]).unwrap_err().exit_code(), 2);
        }
        for args in [
            &["-u", "alex"][..],
            &["--user=alex", "shell"],
            &["-u", "alex", "term"],
            &["-u", "alex", "exec", "--user", "other", "pwd"],
            &["--cd", "/tmp", "shell", "--cd", "/other"],
        ] {
            assert_eq!(parse(args).unwrap_err().exit_code(), 2, "{args:?}");
        }
    }

    #[test]
    fn wsl_management_flags_map_to_subcommands() {
        assert_eq!(t(&["-l", "-v"]), ["list", "--verbose"]);
        assert_eq!(t(&["--list", "--running", "-q"]), ["list", "--running", "--quiet"]);
        assert_eq!(t(&["--shutdown"]), ["shutdown"]);
        assert_eq!(t(&["-t", "dev"]), ["--instance", "dev", "stop", "--force"]);
        assert_eq!(t(&["--export", "dev", "a.tar"]), ["export", "dev", "a.tar"]);
        assert_eq!(t(&["--import", "x", "D:\\vm", "a.tar"]), ["import", "x", "D:\\vm", "a.tar"]);
        assert_eq!(t(&["-s", "dev"]), ["set-default", "dev"]);
        assert_eq!(t(&["--install"]), ["install-os"]);
        assert_eq!(t(&["--mount"]), ["mount-host"]);
    }

    #[test]
    fn terminate_needs_an_instance_and_never_swallows_help_or_bad_arguments() {
        for args in [
            &["-t"][..], &["--terminate"], &["-t", "dev", "extra"], &["-t", "--force"],
            &["--terminate", "dev", "--instance", "other"],
            &["--terminate", "dev", "--config=other.toml"],
            &["--config", "other.toml", "-t", "dev"],
            &["--instance=other", "-t", "dev"],
            &["-u", "alex", "-t", "dev"],
        ] {
            assert_eq!(parse(args).unwrap_err().exit_code(), 2, "{args:?}");
        }
        for args in [&["-t", "-h"][..], &["--terminate", "dev", "--help"]] {
            let err = parse(args).unwrap_err();
            assert_eq!(err.kind(), clap::error::ErrorKind::DisplayHelp);
        }
        let cli = parse(&["--terminate", "dev"]).unwrap();
        assert_eq!(cli.instance.as_deref(), Some("dev"));
        assert!(matches!(cli.command, crate::Commands::Stop { force: true }));
    }

    #[test]
    fn real_subcommands_and_flags_are_untouched() {
        assert_eq!(t(&["status"]), ["status"]);
        assert_eq!(t(&["start", "--gui"]), ["start", "--gui"]);
        assert_eq!(t(&["--version"]), ["--version"]);
        assert_eq!(t(&["--help"]), ["--help"]);
        assert_eq!(t(&["term", "--gui"]), ["term", "--gui"]);
        assert_eq!(t(&["help", "macos27", "startup"]), ["help", "macos27", "startup"]);
        assert_eq!(t(&["-d", "dev", "help", "ios"]), ["--instance", "dev", "help", "ios"]);
        assert_eq!(t(&["--", "help"]), ["exec", "--wsl", "--", "help"]);
    }

    #[test]
    fn instance_names_are_validated() {
        assert!(valid_name("dev-15.1").is_ok());
        assert!(valid_name("../x").is_err());
        assert!(valid_name("a b").is_err());
        assert!(valid_name("").is_err());
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wsm-wsl-test-{tag}-{}",
            wsm_integration::random_token_hex(6).unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn imported_instances_get_private_firmware_copies() {
        let root = scratch_dir("fw");
        let shared = root.join("firmware");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join("OVMF_VARS.fd"), b"vars").unwrap();
        std::fs::write(shared.join("OpenCore.qcow2"), b"oc").unwrap();
        let mut cfg = WsmConfig::default();
        cfg.vm.ovmf_vars = shared.join("OVMF_VARS.fd");
        cfg.vm.opencore_image = shared.join("OpenCore.qcow2");
        cfg.vm.ovmf_code = shared.join("OVMF_CODE.fd");

        let inst = root.join("instances").join("dev");
        assert!(isolate_instance_firmware(&mut cfg, &inst).unwrap());
        assert_eq!(cfg.vm.ovmf_vars, inst.join("OVMF_VARS.fd"));
        assert_eq!(cfg.vm.opencore_image, inst.join("OpenCore.qcow2"));
        // Read-only OVMF_CODE stays shared.
        assert_eq!(cfg.vm.ovmf_code, shared.join("OVMF_CODE.fd"));
        assert_eq!(std::fs::read(&cfg.vm.ovmf_vars).unwrap(), b"vars");
        assert_eq!(std::fs::read(&cfg.vm.opencore_image).unwrap(), b"oc");
        // The instance writing its NVRAM never touches the shared file.
        std::fs::write(&cfg.vm.ovmf_vars, b"mine").unwrap();
        assert_eq!(std::fs::read(shared.join("OVMF_VARS.fd")).unwrap(), b"vars");
        // Idempotent.
        assert!(!isolate_instance_firmware(&mut cfg, &inst).unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_newly_configured_firmware_file_replaces_the_private_copy() {
        let root = scratch_dir("refresh");
        let shared = root.join("firmware");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join("OVMF_VARS.fd"), b"vars").unwrap();
        std::fs::write(shared.join("OpenCore.qcow2"), b"old").unwrap();
        let mut cfg = WsmConfig::default();
        cfg.vm.ovmf_vars = shared.join("OVMF_VARS.fd");
        cfg.vm.opencore_image = shared.join("OpenCore.qcow2");
        let inst = root.join("instances").join("dev");
        assert!(isolate_instance_firmware(&mut cfg, &inst).unwrap());

        // `wsm -d dev setup --opencore <new file>` points the config at a new image.
        let downloads = root.join("downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        std::fs::write(downloads.join("OpenCore.qcow2"), b"new").unwrap();
        cfg.vm.opencore_image = downloads.join("OpenCore.qcow2");
        assert!(isolate_instance_firmware(&mut cfg, &inst).unwrap());
        assert_eq!(cfg.vm.opencore_image, inst.join("OpenCore.qcow2"));
        assert_eq!(std::fs::read(&cfg.vm.opencore_image).unwrap(), b"new");
        // The instance's own NVRAM copy is untouched.
        assert_eq!(cfg.vm.ovmf_vars, inst.join("OVMF_VARS.fd"));
        let leftovers = std::fs::read_dir(&inst)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".partial"))
            .count();
        assert_eq!(leftovers, 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_firmware_is_copied_once_it_exists() {
        let root = scratch_dir("lazy");
        let shared = root.join("firmware");
        let inst = root.join("instances").join("dev");
        std::fs::create_dir_all(&inst).unwrap();
        let cfg_path = inst.join("wsm.toml");
        let mut cfg = WsmConfig::default();
        cfg.vm.ovmf_vars = shared.join("OVMF_VARS.fd");
        cfg.vm.opencore_image = shared.join("OpenCore.qcow2");
        // Nothing installed yet: paths stay, nothing is created.
        assert!(!isolate_instance_firmware(&mut cfg, &inst).unwrap());
        assert!(!inst.join("OVMF_VARS.fd").exists());
        cfg.save(&cfg_path).unwrap();

        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join("OVMF_VARS.fd"), b"vars").unwrap();
        std::fs::write(shared.join("OpenCore.qcow2"), b"oc").unwrap();
        isolate_instance_config_firmware(&cfg_path).unwrap();
        let saved = WsmConfig::load_or_default(&cfg_path).unwrap();
        assert_eq!(saved.vm.ovmf_vars, inst.join("OVMF_VARS.fd"));
        assert_eq!(saved.vm.opencore_image, inst.join("OpenCore.qcow2"));
        assert!(saved.vm.ovmf_vars.is_file() && saved.vm.opencore_image.is_file());
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(all(test, windows))]
mod windows_path_tests {
    #[test]
    fn absolute_paths_have_no_verbatim_prefix() {
        let p = super::absolute(&std::env::temp_dir()).unwrap();
        assert!(!p.to_string_lossy().starts_with(r"\\?\"), "{}", p.display());
    }
}
