//! `wsm devices` and `wsm doctor` support for USB passthrough (iPhone, iPad and other devices):
//! talks to a running wsmd for live attach / detach and checks host prerequisites.

use std::time::Duration;

use wsm_core::{HostCapabilities, HostOs, HypervisorKind, WsmConfig};
use wsm_daemon::{DaemonRequest, DaemonResponse, send_daemon_request};
use wsm_hypervisor::usb::{UsbDeviceStatus, UsbId, is_apple_restore_mode, is_ios_device, usbdk_installed};

/// Ask an already running wsmd (never starts one). `None` when no daemon answers.
pub async fn ask_running_daemon(config: &WsmConfig, req: &DaemonRequest) -> Option<DaemonResponse> {
    tokio::time::timeout(
        Duration::from_secs(20),
        send_daemon_request(&config.daemon.control_addr, req),
    )
    .await
    .ok()?
    .ok()
}

/// One line per device for `wsm devices list`.
pub fn format_usb_device(s: &UsbDeviceStatus) -> String {
    let d = &s.device;
    let kind = if is_ios_device(d.id) {
        "iPhone/iPad"
    } else if is_apple_restore_mode(d.id) {
        tr!("Apple device in recovery/DFU")
    } else {
        ""
    };
    let name = d.name.as_deref().filter(|n| !n.is_empty()).unwrap_or(kind);
    let place = match &d.port {
        Some(p) => tr!("bus {} port {}", d.bus, p),
        None => tr!("bus {} addr {}", d.bus, d.addr),
    };
    let mut state = if s.attached {
        tr!("attached to macOS").to_string()
    } else if s.kept_on_host {
        tr!("kept on host until unplugged").to_string()
    } else {
        tr!("on host").to_string()
    };
    if s.auto {
        state.push_str(tr!(", auto-attach"));
    }
    if let Some(e) = &s.last_error {
        state.push_str(&tr!(", last error: {}", e));
    }
    format!("    {}  {place:<16} {name:<28} [{state}]", d.id)
}

/// Print what the running VM sees on the host USB bus. Returns false if no VM answered.
pub async fn print_live_usb(config: &WsmConfig) -> bool {
    match ask_running_daemon(config, &DaemonRequest::UsbList).await {
        Some(DaemonResponse::Usb { devices, notes }) => {
            if devices.is_empty() {
                println!("{}", crate::i18n::translate("  [USB devices QEMU can see]: none (macOS not running, or QEMU sees no USB devices)"));
            } else {
                println!("{}", crate::i18n::translate("  [USB devices QEMU can see]"));
                for d in &devices {
                    println!("{}", format_usb_device(d));
                }
            }
            for n in notes {
                println!("{}", tr!("  Note: {}", n));
            }
            true
        }
        _ => false,
    }
}

/// Apply an attach to the running VM, if there is one. Returns the daemon's message.
pub async fn live_attach(config: &WsmConfig, id: UsbId) -> Option<Result<String, String>> {
    match ask_running_daemon(config, &DaemonRequest::UsbAttach { id: id.to_string() }).await? {
        DaemonResponse::Ok { message } => Some(Ok(message)),
        DaemonResponse::Error { message } => Some(Err(message)),
        _ => None,
    }
}

pub async fn live_detach(config: &WsmConfig, id: UsbId) -> Option<Result<String, String>> {
    match ask_running_daemon(config, &DaemonRequest::UsbDetach { id: id.to_string() }).await? {
        DaemonResponse::Ok { message } => Some(Ok(message)),
        DaemonResponse::Error { message } => Some(Err(message)),
        _ => None,
    }
}

/// Whether a daemon error only means "no VM to change right now".
pub fn is_not_running(message: &str) -> bool {
    message.starts_with("macOS is not running") || message.contains("simulator mode")
}

/// `wsm doctor` section for USB passthrough.
pub fn print_usb_doctor(config: &WsmConfig, caps: &HostCapabilities) {
    println!(
        "{}", tr!("  iPhone/iPad USB:    auto-attach {}{}", if config.devices.auto_attach_ios { tr!("ON") } else { tr!("OFF") }, if config.devices.keep_on_host.is_empty() {
            String::new()
        } else {
            tr!(" (kept on host: {})", config.devices.keep_on_host.join(", "))
        }));
    match caps.os {
        HostOs::Windows => print_windows_usb(caps),
        HostOs::Linux => print_linux_usb(),
        _ => {}
    }
}

fn print_windows_usb(caps: &HostCapabilities) {
    let wsl = caps.hypervisor == HypervisorKind::WslKvm;
    if wsl {
        let usbipd = std::process::Command::new("usbipd")
            .arg("--version")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
        match usbipd {
            Some(v) => println!(
                "{}", tr!("  usbipd-win:         READY ({}). Share a device once as administrator: `usbipd bind --busid <BUSID>` (`usbipd list` shows it); wsmd then forwards it with --auto-attach", v)),
            None => println!(
                "{}", crate::i18n::translate("  usbipd-win:         MISSING. QEMU runs inside WSL2, so USB devices reach it through usbipd-win: `winget install dorssel.usbipd-win`")),
        }
    } else if usbdk_installed() {
        println!("{}", crate::i18n::translate("  UsbDk driver:       READY (QEMU for Windows can open USB devices)"));
    } else {
        println!(
            "{}", crate::i18n::translate("  UsbDk driver:       MISSING. QEMU for Windows needs UsbDk for USB passthrough (iPhone, iPad): install the x64 MSI from https://github.com/daynix/UsbDk/releases and reboot"));
    }
    let amds_running = std::process::Command::new("sc")
        .args(["query", "Apple Mobile Device Service"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("RUNNING"))
        .unwrap_or(false);
    if amds_running {
        println!(
            "{}", crate::i18n::translate("  Apple Mobile Device Service: RUNNING. Close Apple Devices / iTunes before giving an iPhone to macOS; if QEMU still cannot take it, stop the service as administrator (`sc stop \"Apple Mobile Device Service\"`)"));
    }
}

fn print_linux_usb() {
    let rule_installed = [
        "/etc/udev/rules.d/99-orchard-usb.rules",
        "/usr/lib/udev/rules.d/99-orchard-usb.rules",
        "/lib/udev/rules.d/99-orchard-usb.rules",
    ]
    .iter()
    .any(|p| std::path::Path::new(p).is_file());
    if rule_installed {
        println!("{}", crate::i18n::translate("  USB udev rule:      READY (99-orchard-usb.rules)"));
    } else {
        println!(
            "{}", crate::i18n::translate("  USB udev rule:      MISSING. Let QEMU open iPhones and iPads: `wsm devices udev-rule | sudo tee /etc/udev/rules.d/99-orchard-usb.rules && sudo udevadm control --reload && sudo udevadm trigger`"));
    }
    if process_running("usbmuxd") {
        println!(
            "{}", crate::i18n::translate("  usbmuxd:            RUNNING. It holds iPhones on the host so QEMU cannot claim them: `sudo systemctl stop usbmuxd && sudo systemctl mask --runtime usbmuxd` while macOS uses the phone (`sudo systemctl unmask --runtime usbmuxd` to undo)"));
    }
    for (id, node) in linux_apple_devices() {
        let ok = std::fs::OpenOptions::new().read(true).write(true).open(&node).is_ok();
        println!(
            "{}", tr!("  Apple USB device:   {} at {} [{}]", id, node, if ok { tr!("accessible") } else { tr!("NO ACCESS: install the udev rule above and replug") }));
    }
}

fn process_running(name: &str) -> bool {
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return false;
    };
    dir.flatten().any(|e| {
        std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == name)
    })
}

/// Apple devices on a Linux host, with their `/dev/bus/usb` node.
fn linux_apple_devices() -> Vec<(UsbId, String)> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/sys/bus/usb/devices") else {
        return out;
    };
    for e in dir.flatten() {
        let read = |f: &str| std::fs::read_to_string(e.path().join(f)).ok().map(|s| s.trim().to_string());
        let (Some(v), Some(p), Some(bus), Some(dev)) =
            (read("idVendor"), read("idProduct"), read("busnum"), read("devnum"))
        else {
            continue;
        };
        let Some(id) = UsbId::parse(&format!("{v}:{p}")) else {
            continue;
        };
        if !(is_ios_device(id) || is_apple_restore_mode(id)) {
            continue;
        }
        let (Ok(bus), Ok(dev)) = (bus.parse::<u32>(), dev.parse::<u32>()) else {
            continue;
        };
        out.push((id, format!("/dev/bus/usb/{bus:03}/{dev:03}")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use wsm_hypervisor::usb::HostUsbDevice;

    #[test]
    fn formats_device_lines() {
        let s = UsbDeviceStatus {
            device: HostUsbDevice {
                id: UsbId::new(0x05ac, 0x12a8),
                bus: 1,
                addr: 7,
                port: Some("2".into()),
                speed: None,
                class: None,
                name: None,
            },
            attached: true,
            auto: true,
            kept_on_host: false,
            last_error: None,
        };
        let line = format_usb_device(&s);
        assert!(line.contains("05ac:12a8"), "{line}");
        assert!(line.contains("iPhone/iPad"));
        assert!(line.contains(tr!("attached to macOS")));
        assert!(line.contains(tr!(", auto-attach")));
        assert!(is_not_running("macOS is not running (VM is Stopped)"));
        assert!(!is_not_running("QEMU could not take 05ac:12a8"));
    }
}
