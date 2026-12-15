//! `wsm ios`: drive Apple's iOS Simulator inside macOS from the host.
//!
//! The Simulator ships with full Xcode (not the Command Line Tools), and each iOS version is a
//! separate runtime download. Everything here runs `xcrun simctl` in macOS through
//! orchard-agent; `wsm ios boot` then shows Simulator.app as a native host window.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::agent_client::{AgentClient, ExecResult};
use crate::mcp::sh_quote;

/// Exit codes of [`PREFLIGHT`].
const NO_XCODE: i32 = 3;
const NO_RUNTIME: i32 = 4;

/// Only a recognized runtime list can authorize a download. A tool warning
/// on stdout, even with a successful exit code, is not an empty runtime list.
const PREFLIGHT: &str = "xcrun --find simctl >/dev/null 2>&1 || exit 3; \
     runtimes=$(xcrun simctl list runtimes) || exit 1; \
     printf '%s\\n' \"$runtimes\" | awk '\
         /^== Runtimes ==/ {listed=1} \
         /^iOS [0-9]/ {listed=1; if (!/unavailable/) found=1} \
         END {if (!listed) exit 1; if (!found) exit 4}' || exit $?";

// The agent runs /bin/zsh. Preserve xcodebuild's exit code while keeping the output bounded.
const DOWNLOAD: &str = "set -o pipefail; xcodebuild -downloadPlatform iOS 2>&1 | tail -5";
const CHECK_TIMEOUT: Duration = Duration::from_secs(60);

pub const NEEDS_XCODE: &str = "The iOS Simulator needs full Xcode. The active developer tools cannot find simctl.\n\
  1. Download Xcode (.xip) from https://developer.apple.com/download/all/ with your Apple ID.\n\
  2. wsm install Xcode_<version>.xip      (installs Xcode)\n\
  3. wsm run Xcode                        (review the license and finish setup)\n\
  4. wsm ios setup                        (downloads the iOS Simulator runtime)";

pub const NEEDS_RUNTIME: &str = "Xcode is installed, but no iOS Simulator runtime is. Run `wsm ios setup` \
to download it (about 8 GB).";

/// Interpret the reserved exit codes only for checks that ran the preflight.
fn command_output(r: ExecResult, timeout: Duration, checked: bool) -> Result<String> {
    if r.timed_out {
        bail!("{}", tr!("the simulator command timed out after {}s", timeout.as_secs()));
    }
    match r.exit_code {
        0 => Ok(r.stdout),
        NO_XCODE if checked => bail!("{}", crate::i18n::translate(NEEDS_XCODE)),
        NO_RUNTIME if checked => bail!("{}", crate::i18n::translate(NEEDS_RUNTIME)),
        code => bail!(
            "{}", tr!("simctl failed (exit {}): {}", code, if r.stderr.trim().is_empty() { r.stdout.trim() } else { r.stderr.trim() })),
    }
}

fn run(agent: &AgentClient, script: &str, timeout: Duration) -> Result<String> {
    let r = agent.exec_shell(&format!("{PREFLIGHT}; {script}"), timeout)?;
    command_output(r, timeout, true)
}

fn needs_download(check: ExecResult) -> Result<bool> {
    if !check.timed_out && check.exit_code == NO_RUNTIME {
        return Ok(true);
    }
    command_output(check, CHECK_TIMEOUT, true)?;
    Ok(false)
}

/// Make sure Xcode is ready and an iOS runtime is installed.
pub fn setup(agent: &AgentClient) -> Result<()> {
    if needs_download(agent.exec_shell(PREFLIGHT, CHECK_TIMEOUT)?)? {
        println!("{}", tr!("Downloading the iOS Simulator runtime with xcodebuild (about 8 GB; this takes a while)..."));
        let r = agent.exec_shell(DOWNLOAD, Duration::from_secs(3 * 3600))?;
        print!("{}", r.stdout);
        if r.timed_out || r.exit_code != 0 {
            bail!("{}", tr!("downloading the iOS runtime did not finish (exit {})", r.exit_code));
        }
    } else {
        println!("{}", tr!("Xcode and an iOS Simulator runtime are installed."));
    }
    let out = agent.exec_shell(LIST_DEVICES, CHECK_TIMEOUT)?;
    print_devices(&command_output(out, CHECK_TIMEOUT, false)?)
}

#[derive(Debug, Deserialize)]
struct DeviceList {
    devices: std::collections::BTreeMap<String, Vec<Device>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Device {
    pub name: String,
    pub udid: String,
    pub state: String,
    #[serde(rename = "isAvailable", default = "yes")]
    pub is_available: bool,
}

fn yes() -> bool {
    true
}

/// (iOS version, device) for every available iOS device, newest runtime first.
fn ios_devices(json: &str) -> Result<Vec<((u32, u32), Device)>> {
    let list: DeviceList = serde_json::from_str(json).context(tr!("unexpected `simctl list` output"))?;
    let mut out = Vec::new();
    for (runtime, devices) in list.devices {
        // e.g. com.apple.CoreSimulator.SimRuntime.iOS-26-0
        let Some(ver) = runtime.rsplit('.').next().and_then(|v| v.strip_prefix("iOS-")) else {
            continue;
        };
        let mut parts = ver.split('-').map(|p| p.parse::<u32>().unwrap_or(0));
        let version = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
        out.extend(devices.into_iter().filter(|d| d.is_available).map(|d| (version, d)));
    }
    out.sort_by_key(|(version, _)| std::cmp::Reverse(*version));
    Ok(out)
}

/// The device to boot: by name or UDID when given, else an already-booted device, else the
/// first iPhone on the newest runtime.
pub fn choose_device(devices: &[((u32, u32), Device)], wanted: Option<&str>) -> Option<Device> {
    if let Some(w) = wanted {
        let w = w.to_ascii_lowercase();
        return devices
            .iter()
            .find(|(_, d)| d.udid.to_ascii_lowercase() == w || d.name.to_ascii_lowercase() == w)
            .or_else(|| devices.iter().find(|(_, d)| d.name.to_ascii_lowercase().contains(&w)))
            .map(|(_, d)| d.clone());
    }
    devices
        .iter()
        .find(|(_, d)| d.state == "Booted")
        .or_else(|| devices.iter().find(|(_, d)| d.name.starts_with("iPhone")))
        .or_else(|| devices.first())
        .map(|(_, d)| d.clone())
}

/// `wsm ios list`
pub fn list(agent: &AgentClient) -> Result<()> {
    print_devices(&run(agent, LIST_DEVICES, CHECK_TIMEOUT)?)
}

const LIST_DEVICES: &str = "xcrun simctl list devices available -j";

fn print_devices(json: &str) -> Result<()> {
    let devices = ios_devices(json)?;
    if devices.is_empty() {
        bail!("{}", crate::i18n::translate(NEEDS_RUNTIME));
    }
    for ((major, minor), d) in &devices {
        println!("{}", tr!(
            "iOS {}.{} {} {}  {}", major, format_args!("{:<3}", minor),
            format_args!("{:<34}", d.name), d.udid, crate::i18n::translate(&d.state),
        ));
    }
    Ok(())
}

/// `wsm ios boot`: boot a device and wait until it is ready. The caller then shows
/// Simulator.app as a native window.
pub fn boot(agent: &AgentClient, wanted: Option<&str>) -> Result<Device> {
    let json = run(agent, LIST_DEVICES, CHECK_TIMEOUT)?;
    let devices = ios_devices(&json)?;
    let device = choose_device(&devices, wanted).with_context(|| match wanted {
        Some(w) => tr!("no simulator device matches '{}' (see `wsm ios list`)", w),
        None => crate::i18n::translate(NEEDS_RUNTIME).to_string(),
    })?;
    if device.state != "Booted" {
        println!("{}", tr!("Booting {} ({})...", device.name, device.udid));
        // `bootstatus -b` boots the device if needed and waits until it has finished booting.
        let timeout = Duration::from_secs(600);
        let script = format!("xcrun simctl bootstatus {} -b >/dev/null", sh_quote(&device.udid));
        command_output(agent.exec_shell(&script, timeout)?, timeout, false)?;
    }
    // Lighter on a virtual GPU: no device bezel, reduced motion and transparency.
    let _ = crate::parity::tune_simulators(agent);
    Ok(device)
}

/// `wsm ios open <url>`: open a URL in Mobile Safari on the booted device.
pub fn open_url(agent: &AgentClient, url: &str) -> Result<()> {
    run(agent, &format!("xcrun simctl openurl booted {}", sh_quote(url)), Duration::from_secs(60))?;
    println!("{}", tr!("Opened {} in the iOS Simulator.", url));
    Ok(())
}

/// `wsm ios install <App.app>`: install a simulator build (a host path, through /Volumes/Host).
pub fn install(agent: &AgentClient, guest_path: &str) -> Result<()> {
    run(
        agent,
        &format!("xcrun simctl install booted {}", sh_quote(guest_path)),
        Duration::from_secs(600),
    )?;
    println!("{}", tr!("Installed {} on the booted simulator.", guest_path));
    Ok(())
}

/// `wsm ios launch <bundle-id>`
pub fn launch(agent: &AgentClient, bundle_id: &str) -> Result<()> {
    let out = run(
        agent,
        &format!("xcrun simctl launch booted {}", sh_quote(bundle_id)),
        Duration::from_secs(120),
    )?;
    print!("{out}");
    Ok(())
}

/// `wsm ios screenshot <file.png>`: save a screenshot of the booted device on the host.
pub fn screenshot(agent: &AgentClient, host_file: &Path) -> Result<()> {
    let b64 = run(
        agent,
        "dir=$(mktemp -d -t orchard-sim) || exit 1; f=\"$dir/screenshot.png\"; xcrun simctl io booted screenshot \"$f\" >/dev/null 2>&1 \
         && base64 -i \"$f\"; rc=$?; rm -f \"$f\"; rmdir \"$dir\"; exit $rc",
        Duration::from_secs(120),
    )?;
    let bytes = decode_base64(&b64).context(tr!("screenshot data was not valid base64"))?;
    std::fs::write(host_file, &bytes).with_context(|| host_file.display().to_string())?;
    println!("{}", tr!("Saved {} ({} KB).", host_file.display(), bytes.len() / 1024));
    Ok(())
}

/// `wsm ios shutdown`
pub fn shutdown(agent: &AgentClient) -> Result<()> {
    run(agent, "xcrun simctl shutdown all", Duration::from_secs(120))?;
    let _ = agent.exec_shell("osascript -e 'quit app \"Simulator\"'", Duration::from_secs(20));
    println!("{}", tr!("All iOS simulators shut down."));
    Ok(())
}

fn decode_base64(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    }
    let clean: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=').collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        let mut acc = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            acc |= val(c)? << (18 - 6 * i);
        }
        let bytes = acc.to_be_bytes();
        out.extend_from_slice(&bytes[1..chunk.len()]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_downloads_only_for_an_explicit_missing_runtime() {
        let result = |exit_code, timed_out| ExecResult {
            exit_code, timed_out, stdout: String::new(), stderr: "simctl error".into(),
        };
        assert!(needs_download(result(NO_RUNTIME, false)).unwrap());
        assert!(!needs_download(result(0, false)).unwrap());
        for code in [NO_XCODE, 1, -1, 127] {
            assert!(needs_download(result(code, false)).is_err());
        }
        for code in [0, NO_RUNTIME] {
            assert!(needs_download(result(code, true)).is_err());
        }
        let err = command_output(result(NO_RUNTIME, false), CHECK_TIMEOUT, false).unwrap_err();
        assert!(err.to_string().contains("simctl error"));
    }

    #[cfg(unix)]
    #[test]
    fn runtime_probe_and_download_preserve_tool_failures() {
        let shell = |script: &str| std::process::Command::new("bash")
            .args(["-c", script]).output().unwrap().status.code().unwrap();
        for (mock, expected) in [
            ("return 1", 1),
            ("return 0", 1),
            ("echo 'CoreSimulator service unavailable'", 1),
            ("echo '== Runtimes =='", NO_RUNTIME),
            ("echo 'iOS 26 (unavailable, runtime profile not found)'", NO_RUNTIME),
            ("echo 'iOS 26.0 (26.0 - 23A)'; echo 'tvOS 26.0'", 0),
        ] {
            let mock = format!("xcrun() {{ if [ \"$1\" = --find ]; then return 0; fi; {mock}; }}; {PREFLIGHT}; exit 0");
            assert_eq!(shell(&mock), expected, "{mock}");
        }
        assert_eq!(shell(&format!("xcrun() {{ return 1; }}; {PREFLIGHT}")), NO_XCODE);
        assert_eq!(shell(&format!("xcodebuild() {{ echo failed; return 17; }}; {DOWNLOAD}")), 17);
    }

    const SAMPLE: &str = r#"{"devices":{
      "com.apple.CoreSimulator.SimRuntime.iOS-18-4":[
        {"name":"iPhone 16","udid":"AAAA","state":"Shutdown","isAvailable":true}],
      "com.apple.CoreSimulator.SimRuntime.iOS-26-0":[
        {"name":"iPad Pro 13-inch (M5)","udid":"BBBB","state":"Shutdown","isAvailable":true},
        {"name":"iPhone 17 Pro","udid":"CCCC","state":"Shutdown","isAvailable":true},
        {"name":"iPhone 17","udid":"DDDD","state":"Shutdown","isAvailable":false}],
      "com.apple.CoreSimulator.SimRuntime.watchOS-26-0":[
        {"name":"Apple Watch","udid":"EEEE","state":"Shutdown","isAvailable":true}]}}"#;

    #[test]
    fn picks_first_iphone_on_newest_runtime() {
        let devices = ios_devices(SAMPLE).unwrap();
        assert!(devices.iter().all(|(_, d)| d.udid != "EEEE"), "watchOS excluded");
        assert!(devices.iter().all(|(_, d)| d.udid != "DDDD"), "unavailable excluded");
        assert_eq!(choose_device(&devices, None).unwrap().udid, "CCCC");
    }

    #[test]
    fn prefers_booted_and_matches_by_name_or_udid() {
        let json = SAMPLE.replace(r#""udid":"AAAA","state":"Shutdown""#, r#""udid":"AAAA","state":"Booted""#);
        let devices = ios_devices(&json).unwrap();
        assert_eq!(choose_device(&devices, None).unwrap().udid, "AAAA");
        assert_eq!(choose_device(&devices, Some("bbbb")).unwrap().udid, "BBBB");
        assert_eq!(choose_device(&devices, Some("iPad")).unwrap().udid, "BBBB");
        assert!(choose_device(&devices, Some("Vision Pro")).is_none());
    }

    #[test]
    fn decodes_base64() {
        assert_eq!(decode_base64("aGVsbG8=\n").unwrap(), b"hello");
        assert_eq!(decode_base64("aGk=").unwrap(), b"hi");
        assert!(decode_base64("a$==").is_none());
    }
}
