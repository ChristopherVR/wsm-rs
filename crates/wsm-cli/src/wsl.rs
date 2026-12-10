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

/// Rewrite WSL-style arguments into `wsm` subcommands. `subcommands` are the names clap knows,
/// so an argument that is one of them is left alone; any other leading word is a program to run
/// inside macOS, exactly like `wsl <program> [args]`.
pub fn translate_args(raw: Vec<OsString>, subcommands: &[String]) -> Vec<OsString> {
    let mut it = raw.into_iter();
    let mut out: Vec<OsString> = it.next().into_iter().collect(); // argv[0]
    let rest: Vec<OsString> = it.collect();

    let mut user: Option<OsString> = None;
    let mut cd: Option<OsString> = None;
    let mut i = 0;
    // Leading global options (WSL accepts them before the command).
    while i < rest.len() {
        let a = rest[i].to_string_lossy().into_owned();
        let takes_value = matches!(
            a.as_str(),
            "-d" | "--distribution" | "--instance" | "-u" | "--user" | "--cd" | "--config"
        );
        if !takes_value || i + 1 >= rest.len() {
            break;
        }
        let v = rest[i + 1].clone();
        match a.as_str() {
            "-d" | "--distribution" | "--instance" => {
                out.push("--instance".into());
                out.push(v);
            }
            "-u" | "--user" => user = Some(v),
            "--cd" => cd = Some(v),
            _ => {
                out.push(rest[i].clone());
                out.push(v);
            }
        }
        i += 2;
    }
    let rest = &rest[i..];
    let s = |k: usize| rest.get(k).map(|a| a.to_string_lossy().into_owned());

    let exec_prefix = |out: &mut Vec<OsString>| {
        out.push("exec".into());
        out.push("--wsl".into());
        if let Some(u) = &user {
            out.push("--user".into());
            out.push(u.clone());
        }
        if let Some(d) = &cd {
            out.push("--cwd".into());
            out.push(d.clone());
        }
        out.push("--".into());
    };

    let Some(first) = s(0) else {
        out.push("shell".into());
        if let Some(d) = &cd {
            out.push("--cd".into());
            out.push(d.clone());
        }
        return out;
    };
    let tail = || rest[1..].iter().cloned();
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
            if let Some(name) = rest.get(1) {
                out.push("--instance".into());
                out.push(name.clone());
            }
            out.push("stop".into());
            out.push("--force".into());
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
    if first.starts_with('-') || subcommands.contains(&first) {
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
        bail!("invalid instance name '{name}': use letters, digits, '-', '_' or '.'");
    }
    Ok(())
}

fn instance_config_path(name: &str) -> PathBuf {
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
        bail!("there is no macOS instance named '{name}'. See `wsm --list`.");
    }
    Ok(path)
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

async fn instance_state(config: &WsmConfig) -> VmState {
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
        VmState::Running => "Running",
        VmState::Paused => "Paused",
        VmState::Starting => "Starting",
        VmState::Stopping => "Stopping",
        VmState::Stopped => "Stopped",
        VmState::Error => "Error",
    }
}

/// `wsm --list [--verbose] [--running] [--quiet] [--online]`.
pub async fn cmd_list(verbose: bool, running: bool, quiet: bool, online: bool) -> Result<()> {
    if online {
        println!("macOS releases that `wsm --install --macos <NAME>` can download from Apple:\n");
        println!("  NAME       VERSION");
        for (name, ver) in [
            ("tahoe", "macOS 26"),
            ("sequoia", "macOS 15 (default)"),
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
        println!(
            "No macOS instances{}. Install one with `wsm --install`.",
            if running { " are running" } else { " are installed" }
        );
        return Ok(());
    }
    if verbose {
        println!("  {:<16} {:<9} {:<7} {:<6} DISK", "NAME", "STATE", "VCPUS", "RAM");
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
        println!("Orchard macOS instances:");
        for (name, _, _) in rows {
            if name == default {
                println!("{name} (Default)");
            } else {
                println!("{name}");
            }
        }
    }
    Ok(())
}

/// `wsm --shutdown`: gracefully stop every running instance.
pub async fn cmd_shutdown() -> Result<()> {
    let mut stopped = 0;
    for name in list_instances() {
        let Ok(cfg) = WsmConfig::load_or_default(&instance_config_path(&name)) else {
            continue;
        };
        if matches!(instance_state(&cfg).await, VmState::Running | VmState::Paused) {
            println!("Shutting down {name}...");
            send_daemon_request(&cfg.daemon.control_addr, &DaemonRequest::StopVm { force: false })
                .await
                .with_context(|| format!("could not stop {name}"))?;
            stopped += 1;
        }
    }
    if stopped == 0 {
        println!("No macOS instance is running.");
    }
    Ok(())
}

async fn require_stopped(name: &str, cfg: &WsmConfig) -> Result<()> {
    let st = instance_state(cfg).await;
    if st != VmState::Stopped && st != VmState::Error {
        bail!("{name} is {}. Stop it first: wsm --terminate {name}", state_label(st));
    }
    Ok(())
}

fn run_tar(args: &[&std::ffi::OsStr]) -> Result<()> {
    let status = std::process::Command::new("tar")
        .args(args)
        .status()
        .context("failed to run `tar` (ships with Windows 10+ and every Linux distribution)")?;
    if !status.success() {
        bail!("`tar` failed ({status})");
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
        bail!("{name} has no disk image at {}", disk.display());
    }
    println!("Exporting {name} to {} (this can take a while)...", file.display());
    if is_disk_image(file) {
        std::fs::copy(disk, file)
            .with_context(|| format!("failed to copy {} to {}", disk.display(), file.display()))?;
    } else {
        let staging = std::env::temp_dir().join(format!(
            "wsm-export-{}",
            wsm_integration::random_token_hex(8)?
        ));
        std::fs::create_dir_all(&staging)?;
        let manifest = staging.join("wsm.toml");
        cfg.save(&manifest)?;
        let disk_dir = disk.parent().context("disk image has no parent folder")?;
        let disk_name = disk.file_name().context("disk image has no file name")?;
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
    println!("Export complete.");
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
        .context("too many instances (99 maximum)")
}

/// `wsm --import <instance> <install dir> <file> [--in-place]`.
pub async fn cmd_import(name: &str, install_dir: &Path, file: &Path, in_place: bool) -> Result<()> {
    valid_name(name)?;
    if name.eq_ignore_ascii_case(DEFAULT_INSTANCE) || instance_config_path(name).is_file() {
        bail!("an instance named '{name}' already exists");
    }
    if !file.is_file() {
        bail!("{} does not exist", file.display());
    }
    let mut cfg = WsmConfig::default();
    let disk = if in_place {
        if !is_disk_image(file) {
            bail!("--in-place needs a .qcow2 disk image");
        }
        absolute(file)?
    } else {
        std::fs::create_dir_all(install_dir)
            .with_context(|| format!("cannot create {}", install_dir.display()))?;
        let install_dir = absolute(install_dir)?;
        println!("Importing {name} into {} (this can take a while)...", install_dir.display());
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
                    cfg.compositor = exported.compositor;
                }
                let _ = std::fs::remove_file(&manifest);
            }
            std::fs::read_dir(&install_dir)?
                .flatten()
                .map(|e| e.path())
                .find(|p| is_disk_image(p))
                .context("the archive does not contain a .qcow2 disk image")?
        }
    };
    cfg.vm.name = name.to_string();
    cfg.vm.disk_image = disk;
    cfg.vm.install_media = None;
    cfg.daemon = DaemonConfig::for_instance(next_instance_index()?);
    let path = instance_config_path(name);
    std::fs::create_dir_all(path.parent().context("bad instance path")?)?;
    cfg.save(&path)?;
    println!(
        "Imported {name}. Start it with `wsm -d {name}` (ports: control {}, VNC {}).",
        cfg.daemon.control_addr, cfg.daemon.vnc_addr
    );
    Ok(())
}

/// `wsm --unregister <instance> [--yes]`: delete the instance and its disk.
pub async fn cmd_unregister(name: &str, yes: bool) -> Result<()> {
    let cfg_path = resolve_config_path(Some(name))?;
    let cfg = WsmConfig::load_or_default(&cfg_path)?;
    require_stopped(name, &cfg).await?;
    if !yes {
        if !std::io::stdin().is_terminal() {
            bail!("refusing to delete {name} without confirmation; pass --yes");
        }
        eprint!(
            "This permanently deletes {name} and its disk {}. Type the instance name to confirm: ",
            cfg.vm.disk_image.display()
        );
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if line.trim() != name {
            bail!("not confirmed; nothing was deleted");
        }
    }
    if cfg.vm.disk_image.is_file() {
        std::fs::remove_file(&cfg.vm.disk_image)
            .with_context(|| format!("could not delete {}", cfg.vm.disk_image.display()))?;
    }
    if name.eq_ignore_ascii_case(DEFAULT_INSTANCE) {
        println!("Deleted the {DEFAULT_INSTANCE} disk. Reinstall with `wsm --install`.");
    } else {
        std::fs::remove_dir_all(cfg_path.parent().context("bad instance path")?)?;
        if default_instance() == name {
            let _ = std::fs::remove_file(default_marker());
        }
        println!("Unregistered {name}.");
    }
    Ok(())
}

/// `wsm --set-default <instance>`.
pub fn cmd_set_default(name: &str) -> Result<()> {
    resolve_config_path(Some(name))?;
    std::fs::create_dir_all(config_dir())?;
    std::fs::write(default_marker(), name)?;
    println!("{name} is now the default instance.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(args: &[&str]) -> Vec<String> {
        let subs: Vec<String> = ["shell", "exec", "start", "status", "list", "install"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut raw = vec![OsString::from("wsm")];
        raw.extend(args.iter().map(OsString::from));
        translate_args(raw, &subs)
            .into_iter()
            .skip(1)
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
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
    fn real_subcommands_and_flags_are_untouched() {
        assert_eq!(t(&["status"]), ["status"]);
        assert_eq!(t(&["start", "--gui"]), ["start", "--gui"]);
        assert_eq!(t(&["--version"]), ["--version"]);
        assert_eq!(t(&["--help"]), ["--help"]);
    }

    #[test]
    fn instance_names_are_validated() {
        assert!(valid_name("dev-15.1").is_ok());
        assert!(valid_name("../x").is_err());
        assert!(valid_name("a b").is_err());
        assert!(valid_name("").is_err());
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
