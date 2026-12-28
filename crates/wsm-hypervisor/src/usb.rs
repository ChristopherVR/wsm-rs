//! Host USB passthrough: iPhone and iPad auto-attach, live attach and detach over QMP, and
//! usbipd-win supervision for the WSL2 backend.
//!
//! Partly adapted from WSM (mxhm11cr/WSM), Apache-2.0, `src/wsm-runtime/include/wsm/usb_bridge.hpp`:
//! the iPhone / iPad product ID range, attaching by vendor and product ID so QEMU follows a phone
//! that re-enumerates (pairing, unlock, usbmuxd configuration switch), keeping a device the user
//! took back on the host until it is unplugged, a bounded number of attach attempts per device,
//! and forgetting QMP-added devices when QEMU restarts. Modified for Orchard: rewritten in Rust as
//! pure planning code, duplicate devices are told apart by physical port instead of address,
//! failures reset after the device is unplugged, short disconnects are debounced, discovery uses
//! QEMU's own `info usbhost`, and usbipd-win forwarding is added for QEMU inside WSL2.
//!
//! Everything that decides what to do is pure and unit-tested; the QMP helpers at the bottom
//! take a connected [`QmpClient`] so the transport can change without touching this module.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wsm_core::config::DevicesConfig;

use crate::qmp::{QmpClient, QmpError};

/// Apple's USB vendor ID.
pub const APPLE_VENDOR_ID: u16 = 0x05ac;
/// Apple product IDs of an iPhone, iPad or iPod touch in normal mode (the range of usbmuxd's
/// udev rule).
pub const IOS_PRODUCT_IDS: std::ops::RangeInclusive<u16> = 0x1290..=0x12bf;
/// Apple product IDs of a device in recovery mode (0x1281) or DFU mode (0x1227).
pub const APPLE_RESTORE_PRODUCT_IDS: [u16; 2] = [0x1281, 0x1227];
/// Attach attempts per device and QEMU process before giving up until the device is replugged.
pub const MAX_ATTACH_FAILURES: u8 = 3;
/// Ticks a device must be missing before it counts as unplugged. A phone disappears for a
/// second or two while it re-enumerates, which must not clear "keep on host" or the retry count.
pub const FORGET_AFTER_MISSING_TICKS: u8 = 3;
/// The xHCI controller every passed-through device is plugged into.
pub const XHCI_BUS: &str = "xhci.0";

/// A USB vendor and product ID pair (`05ac:12a8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UsbId {
    pub vendor: u16,
    pub product: u16,
}

impl UsbId {
    pub const fn new(vendor: u16, product: u16) -> Self {
        Self { vendor, product }
    }

    /// Parse `vid:pid` with four hex digits each; a `0x` prefix is accepted.
    pub fn parse(spec: &str) -> Option<Self> {
        let (v, p) = spec.trim().split_once(':')?;
        Some(Self {
            vendor: parse_hex4(v)?,
            product: parse_hex4(p)?,
        })
    }

    /// The QEMU device id used for this device when it is matched by vendor and product only.
    pub fn qdev_id(&self) -> String {
        format!("usb-{:04x}-{:04x}", self.vendor, self.product)
    }
}

impl fmt::Display for UsbId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04x}:{:04x}", self.vendor, self.product)
    }
}

fn parse_hex4(s: &str) -> Option<u16> {
    let s = s.trim();
    let s = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    if s.len() == 4 && s.chars().all(|c| c.is_ascii_hexdigit()) {
        u16::from_str_radix(s, 16).ok()
    } else {
        None
    }
}

/// iPhone, iPad or iPod touch in normal mode.
pub fn is_ios_device(id: UsbId) -> bool {
    id.vendor == APPLE_VENDOR_ID && IOS_PRODUCT_IDS.contains(&id.product)
}

/// Apple device in recovery or DFU mode (seen during a restore or update from Finder).
pub fn is_apple_restore_mode(id: UsbId) -> bool {
    id.vendor == APPLE_VENDOR_ID && APPLE_RESTORE_PRODUCT_IDS.contains(&id.product)
}

/// Parse a list of `vid:pid` strings, dropping invalid entries and duplicates (keeps order).
pub fn parse_usb_ids<'a>(specs: impl IntoIterator<Item = &'a str>) -> Vec<UsbId> {
    let mut out: Vec<UsbId> = Vec::new();
    for id in specs.into_iter().filter_map(UsbId::parse) {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// USB devices placed on the QEMU command line at boot: the Bluetooth adapter and webcam when
/// enabled, then `usb_passthrough`. Invalid and duplicate IDs are left out (two devices with
/// the same `id=` would stop QEMU from starting).
pub fn boot_usb_ids(devices: &DevicesConfig) -> Vec<UsbId> {
    let mut specs: Vec<&str> = Vec::new();
    if devices.bluetooth_passthrough
        && let Some(id) = devices.bluetooth_usb.as_deref()
    {
        specs.push(id);
    }
    if devices.webcam_passthrough
        && let Some(id) = devices.webcam_usb.as_deref()
    {
        specs.push(id);
    }
    specs.extend(devices.usb_passthrough.iter().map(String::as_str));
    parse_usb_ids(specs)
}

/// `-device` value for a USB device given to QEMU at boot, with a stable `id` so it can be
/// detached later with `device_del`.
pub fn boot_usb_host_device(id: UsbId) -> String {
    format!(
        "usb-host,id={},bus={XHCI_BUS},vendorid=0x{:04x},productid=0x{:04x}",
        id.qdev_id(),
        id.vendor,
        id.product
    )
}

/// One host USB device as QEMU's `info usbhost` reports it (QEMU's own numbering, which on
/// Windows is UsbDk's and inside WSL2 the Linux one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostUsbDevice {
    pub id: UsbId,
    pub bus: u32,
    pub addr: u32,
    /// Physical port path ("1.2"); survives re-enumeration, unlike the address.
    pub port: Option<String>,
    pub speed: Option<String>,
    pub class: Option<String>,
    pub name: Option<String>,
}

impl HostUsbDevice {
    pub fn location(&self) -> HostLocation {
        HostLocation {
            bus: self.bus,
            port: self.port.clone(),
            addr: self.addr,
        }
    }
}

/// Parse the text of HMP `info usbhost`:
///
/// ```text
///   Bus 1, Addr 7, Port 2.1, Speed 480 Mb/s
///     Class 00: USB device 05ac:12a8, iPhone
/// ```
pub fn parse_info_usbhost(text: &str) -> Vec<HostUsbDevice> {
    let mut out = Vec::new();
    let mut pending: Option<(u32, u32, Option<String>, Option<String>)> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("Bus ") {
            let (mut bus, mut addr, mut port, mut speed) = (None, None, None, None);
            for field in line.split(", ") {
                if let Some(v) = field.strip_prefix("Bus ") {
                    bus = v.trim().parse().ok();
                } else if let Some(v) = field.strip_prefix("Addr ") {
                    addr = v.trim().parse().ok();
                } else if let Some(v) = field.strip_prefix("Port ") {
                    let v = v.trim();
                    port = (!v.is_empty() && v != "?").then(|| v.to_string());
                } else if let Some(v) = field.strip_prefix("Speed ") {
                    speed = Some(v.trim().to_string());
                }
            }
            pending = match (bus, addr) {
                (Some(b), Some(a)) => Some((b, a, port, speed)),
                _ => None,
            };
        } else if let Some(i) = line.find("USB device ") {
            let Some((bus, addr, port, speed)) = pending.take() else {
                continue;
            };
            let rest = &line[i + "USB device ".len()..];
            let (ids, name) = match rest.split_once(',') {
                Some((ids, name)) => (ids, Some(name.trim().to_string()).filter(|n| !n.is_empty())),
                None => (rest, None),
            };
            let class = line[..i]
                .trim()
                .trim_end_matches(':')
                .trim()
                .to_string();
            if let Some(id) = UsbId::parse(ids) {
                out.push(HostUsbDevice {
                    id,
                    bus,
                    addr,
                    port,
                    speed,
                    class: (!class.is_empty()).then_some(class),
                    name,
                });
            }
        }
    }
    out
}

/// Where a device sits on the host, used only to tell two identical devices apart.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HostLocation {
    pub bus: u32,
    pub port: Option<String>,
    pub addr: u32,
}

impl HostLocation {
    /// Same physical place: by port when both sides know it, else by address.
    fn same_place(&self, other: &HostLocation) -> bool {
        self.bus == other.bus
            && match (&self.port, &other.port) {
                (Some(a), Some(b)) => a == b,
                _ => self.addr == other.addr,
            }
    }
}

/// A `usb-host` device to add over QMP.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbAttachSpec {
    pub qdev_id: String,
    pub id: UsbId,
    /// `None`: match by vendor and product only, so QEMU follows the device to any address.
    pub host: Option<HostLocation>,
}

impl UsbAttachSpec {
    pub fn by_id(id: UsbId) -> Self {
        Self {
            qdev_id: id.qdev_id(),
            id,
            host: None,
        }
    }

    pub fn at(id: UsbId, host: HostLocation) -> Self {
        let place = match &host.port {
            Some(p) => format!("{}-{p}", host.bus),
            None => format!("{}-a{}", host.bus, host.addr),
        };
        Self {
            qdev_id: format!("{}-{place}", id.qdev_id()),
            id,
            host: Some(host),
        }
    }

    /// Arguments of QMP `device_add`.
    pub fn device_add_arguments(&self) -> Value {
        let mut args = json!({
            "driver": "usb-host",
            "id": self.qdev_id,
            "bus": XHCI_BUS,
            "vendorid": self.id.vendor,
            "productid": self.id.product,
        });
        if let Some(h) = &self.host {
            args["hostbus"] = json!(h.bus);
            match &h.port {
                Some(p) => args["hostport"] = json!(p),
                None => args["hostaddr"] = json!(h.addr),
            }
        }
        args
    }
}

/// Which devices the daemon attaches on its own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoAttachPolicy {
    pub ios: bool,
    pub restore_mode: bool,
    pub keep_on_host: Vec<UsbId>,
}

impl AutoAttachPolicy {
    pub fn from_config(devices: &DevicesConfig) -> Self {
        Self {
            ios: devices.auto_attach_ios,
            restore_mode: devices.auto_attach_ios && devices.auto_attach_ios_recovery,
            keep_on_host: parse_usb_ids(devices.keep_on_host.iter().map(String::as_str)),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.ios || self.restore_mode
    }

    /// Whether `id` is attached automatically (before any "keep on host" choice made at runtime).
    pub fn wants(&self, id: UsbId) -> bool {
        !self.keep_on_host.contains(&id)
            && ((self.ios && is_ios_device(id)) || (self.restore_mode && is_apple_restore_mode(id)))
    }
}

#[derive(Debug, Clone, Default)]
struct Failure {
    count: u8,
    missing: u8,
    last_error: String,
}

/// What the user sees per device in `wsm devices list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbDeviceStatus {
    pub device: HostUsbDevice,
    pub attached: bool,
    /// Attached automatically while macOS runs (iPhone / iPad).
    pub auto: bool,
    /// The user took it back; not attached again until it is unplugged.
    pub kept_on_host: bool,
    pub last_error: Option<String>,
}

/// Auto-attach state for one VM. Devices added over QMP exist only in one QEMU process, so the
/// state is reset when QEMU stops or is replaced ([`UsbBridge::observe`]).
#[derive(Debug, Default)]
pub struct UsbBridge {
    qemu_pid: Option<u32>,
    alive: bool,
    /// QEMU device id -> what it matches.
    attached: BTreeMap<String, UsbAttachSpec>,
    /// Taken back by the user at runtime, with the number of ticks the device has been missing.
    kept_on_host: BTreeMap<UsbId, u8>,
    failures: BTreeMap<UsbId, Failure>,
}

impl UsbBridge {
    /// Track the VM state and QEMU process. A new or stopped QEMU has none of the devices added
    /// over QMP, only the ones on its command line (`boot_ids`). Returns whether to attach now.
    pub fn observe(&mut self, running: bool, paused: bool, qemu_pid: Option<u32>, boot_ids: &[UsbId]) -> bool {
        let alive = running || paused;
        if alive != self.alive || (alive && qemu_pid != self.qemu_pid) {
            self.attached.clear();
            self.failures.clear();
            if alive {
                for id in boot_ids {
                    let spec = UsbAttachSpec::by_id(*id);
                    self.attached.insert(spec.qdev_id.clone(), spec);
                }
            }
            self.alive = alive;
            self.qemu_pid = if alive { qemu_pid } else { None };
        }
        running
    }

    pub fn qemu_pid(&self) -> Option<u32> {
        self.qemu_pid
    }

    /// Devices to attach now, given what QEMU sees on the host. Call [`UsbBridge::record`] with
    /// the outcome of each.
    pub fn plan(&mut self, devices: &[HostUsbDevice], policy: &AutoAttachPolicy) -> Vec<UsbAttachSpec> {
        let present: BTreeSet<UsbId> = devices.iter().map(|d| d.id).collect();
        // Forget "keep on host" and the retry count only after the device stayed away a while.
        self.kept_on_host.retain(|id, missing| {
            if present.contains(id) {
                *missing = 0;
                true
            } else {
                *missing += 1;
                *missing < FORGET_AFTER_MISSING_TICKS
            }
        });
        self.failures.retain(|id, f| {
            if present.contains(id) {
                f.missing = 0;
                true
            } else {
                f.missing += 1;
                f.missing < FORGET_AFTER_MISSING_TICKS
            }
        });

        let mut groups: BTreeMap<UsbId, Vec<&HostUsbDevice>> = BTreeMap::new();
        for d in devices {
            if policy.wants(d.id) && !self.kept_on_host.contains_key(&d.id) {
                groups.entry(d.id).or_default().push(d);
            }
        }

        let mut out = Vec::new();
        for (id, group) in groups {
            if self.failures.get(&id).is_some_and(|f| f.count >= MAX_ATTACH_FAILURES) {
                continue; // QEMU keeps refusing it; `wsm devices list` shows why
            }
            let by_id = self
                .attached
                .values()
                .filter(|s| s.id == id && s.host.is_none())
                .count();
            let uncovered: Vec<&&HostUsbDevice> = group
                .iter()
                .filter(|d| {
                    let loc = d.location();
                    !self
                        .attached
                        .values()
                        .any(|s| s.id == id && s.host.as_ref().is_some_and(|h| h.same_place(&loc)))
                })
                .collect();
            if uncovered.len() <= by_id {
                continue;
            }
            if group.len() == 1 {
                // Alone of its kind: match by vendor and product only so QEMU follows it.
                out.push(UsbAttachSpec::by_id(id));
            } else {
                // Identical devices: the ones a vendor/product match already took are unknown,
                // so the extra ones are pinned to their physical port.
                for d in uncovered.into_iter().skip(by_id) {
                    out.push(UsbAttachSpec::at(id, d.location()));
                }
            }
        }
        out
    }

    /// Record the result of a `device_add` made for the QEMU process `qemu_pid`.
    pub fn record(&mut self, spec: &UsbAttachSpec, qemu_pid: Option<u32>, result: Result<(), String>) {
        if qemu_pid != self.qemu_pid || !self.alive {
            return; // QEMU was replaced meanwhile; the next tick starts over
        }
        match result {
            Ok(()) => {
                self.failures.remove(&spec.id);
                self.attached.insert(spec.qdev_id.clone(), spec.clone());
            }
            Err(e) => {
                let f = self.failures.entry(spec.id).or_default();
                f.count = f.count.saturating_add(1);
                f.last_error = e;
            }
        }
    }

    /// The user asked for `id`: forget "keep on host" and earlier failures. Returns the device
    /// to add, or `None` if it is already attached by vendor and product.
    pub fn manual_attach(&mut self, id: UsbId) -> Option<UsbAttachSpec> {
        self.kept_on_host.remove(&id);
        self.failures.remove(&id);
        let spec = UsbAttachSpec::by_id(id);
        (!self.attached.contains_key(&spec.qdev_id)).then_some(spec)
    }

    /// The user took `id` back: keep it on the host until it is unplugged and return the QEMU
    /// device ids to remove. The plain vendor/product id is always included, since a device may
    /// have been attached before this daemon started.
    pub fn manual_detach(&mut self, id: UsbId) -> Vec<String> {
        self.kept_on_host.insert(id, 0);
        let mut ids: Vec<String> = self
            .attached
            .iter()
            .filter(|(_, s)| s.id == id)
            .map(|(k, _)| k.clone())
            .collect();
        self.attached.retain(|_, s| s.id != id);
        if !ids.contains(&id.qdev_id()) {
            ids.insert(0, id.qdev_id());
        }
        ids
    }

    pub fn is_kept_on_host(&self, id: UsbId) -> bool {
        self.kept_on_host.contains_key(&id)
    }

    pub fn status(&self, devices: &[HostUsbDevice], policy: &AutoAttachPolicy) -> Vec<UsbDeviceStatus> {
        devices
            .iter()
            .map(|d| {
                let loc = d.location();
                let attached = self.attached.values().any(|s| {
                    s.id == d.id && s.host.as_ref().is_none_or(|h| h.same_place(&loc))
                });
                UsbDeviceStatus {
                    device: d.clone(),
                    attached,
                    auto: policy.wants(d.id),
                    kept_on_host: self.kept_on_host.contains_key(&d.id),
                    last_error: self.failures.get(&d.id).map(|f| f.last_error.clone()),
                }
            })
            .collect()
    }
}

/// Where QEMU runs, for error hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbHostKind {
    /// QEMU for Windows (WHPX, reims-vgpu): libusb through UsbDk.
    WindowsNative,
    /// QEMU inside WSL2: devices reach it through usbipd-win.
    WindowsWsl,
    Linux,
}

/// Shown while QEMU for Windows has an iPhone or iPad (WSM #326: macOS's request to switch the
/// phone to the mode Finder and Xcode use fails over UsbDk, again and again).
pub const IOS_ON_WINDOWS_NOTE: &str = "An iPhone or iPad given to QEMU for Windows can be missing in Finder and Xcode although macOS lists it as a USB device. This is a known problem of QEMU with UsbDk (https://github.com/mxhm11cr/WSM/issues/326) without a fix yet.";

/// What to check when QEMU refuses a device.
pub fn attach_failure_hint(kind: UsbHostKind, usbdk_installed: bool) -> String {
    match kind {
        UsbHostKind::WindowsNative => {
            let mut s = String::new();
            if !usbdk_installed {
                s.push_str("UsbDk is not installed: QEMU for Windows needs it to open USB devices (https://github.com/daynix/UsbDk/releases, then reboot). ");
            }
            s.push_str("Close Apple Devices, iTunes, 3uTools or anything else on Windows that uses the device; Windows' Apple Mobile Device Service can also hold it (stop it with `sc stop \"Apple Mobile Device Service\"` as administrator).");
            s
        }
        UsbHostKind::WindowsWsl => "With the WSL2 backend the device must be shared with WSL by usbipd-win: run `usbipd bind --busid <BUSID>` once as administrator (`usbipd list` shows the bus ID); wsmd then attaches it with `usbipd attach --wsl --auto-attach`. Close Apple Devices or iTunes on Windows first.".to_string(),
        UsbHostKind::Linux => "QEMU needs read/write access to the device under /dev/bus/usb: install the udev rule (`wsm devices udev-rule | sudo tee /etc/udev/rules.d/99-orchard-usb.rules`, then `sudo udevadm control --reload && sudo udevadm trigger`) and replug. If usbmuxd runs on the host it holds iPhones: `sudo systemctl stop usbmuxd` (and `sudo systemctl mask --runtime usbmuxd` so plugging in does not restart it).".to_string(),
    }
}

/// Whether the UsbDk driver QEMU for Windows uses for USB passthrough is installed.
pub fn usbdk_installed() -> bool {
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        std::path::Path::new(&root)
            .join("System32")
            .join("drivers")
            .join("UsbDk.sys")
            .is_file()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// udev rule for Linux hosts: lets the logged-in user (and the `kvm` group, for daemons and
/// containers) open Apple devices, so QEMU's usb-host can claim an iPhone or iPad.
pub const LINUX_UDEV_RULE: &str = include_str!("../../../packaging/linux/99-orchard-usb.rules");

/// Root shell script run inside WSL2 while QEMU runs there: gives the QEMU user access to the
/// `/dev/bus/usb` nodes of the passed devices (a node is created again on every re-enumeration,
/// so this repeats), stops a usbmuxd that would hold an iPhone, and exits once QEMU is gone.
pub fn wsl_usb_access_script(ids: &[UsbId], all_apple: bool) -> String {
    let mut patterns: Vec<String> = ids.iter().map(UsbId::to_string).collect();
    if all_apple {
        patterns.insert(0, format!("{APPLE_VENDOR_ID:04x}:*"));
    }
    if patterns.is_empty() {
        return String::new();
    }
    let case = patterns.join("|");
    format!(
        "systemctl stop usbmuxd >/dev/null 2>&1; n=0; while :; do \
for d in /sys/bus/usb/devices/*; do [ -r \"$d/idVendor\" ] || continue; \
case \"$(cat \"$d/idVendor\"):$(cat \"$d/idProduct\")\" in {case}) \
f=$(printf '/dev/bus/usb/%03d/%03d' \"$(cat \"$d/busnum\")\" \"$(cat \"$d/devnum\")\"); \
[ -e \"$f\" ] && chmod 666 \"$f\";; esac; done; \
n=$((n+1)); if [ $n -gt 60 ] && ! grep -qx qemu-system-x86 /proc/[0-9]*/comm 2>/dev/null; then exit 0; fi; sleep 2; done"
    )
}

/// One device from `usbipd state` (usbipd-win 4 or later).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbipdDevice {
    /// `None` when the device is not plugged in (a remembered, bound device).
    pub busid: Option<String>,
    pub id: Option<UsbId>,
    pub description: String,
    /// Bound with `usbipd bind` (needs administrator rights once).
    pub shared: bool,
    /// Attached to WSL right now.
    pub attached: bool,
}

/// Parse `usbipd state` JSON.
pub fn parse_usbipd_state(json: &str) -> Result<Vec<UsbipdDevice>, serde_json::Error> {
    let v: Value = serde_json::from_str(json)?;
    let devices = v
        .get("Devices")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    Ok(devices
        .iter()
        .map(|d| {
            let s = |k: &str| d.get(k).and_then(Value::as_str).map(str::to_string);
            let not_null = |k: &str| d.get(k).is_some_and(|x| !x.is_null());
            UsbipdDevice {
                busid: s("BusId").filter(|b| !b.is_empty()),
                id: s("InstanceId").as_deref().and_then(parse_windows_instance_id),
                description: s("Description").unwrap_or_default(),
                shared: not_null("PersistedGuid")
                    || d.get("IsForced").and_then(Value::as_bool).unwrap_or(false),
                attached: not_null("ClientIPAddress"),
            }
        })
        .collect())
}

/// `USB\VID_05AC&PID_12A8\...` -> `05ac:12a8`.
pub fn parse_windows_instance_id(instance_id: &str) -> Option<UsbId> {
    let upper = instance_id.to_ascii_uppercase();
    let v = upper.find("VID_")?;
    let p = upper.find("PID_")?;
    Some(UsbId {
        vendor: u16::from_str_radix(upper.get(v + 4..v + 8)?, 16).ok()?,
        product: u16::from_str_radix(upper.get(p + 4..p + 8)?, 16).ok()?,
    })
}

/// What the usbipd-win supervisor should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsbipdAction {
    /// Start `usbipd attach --wsl --busid <busid> --auto-attach` (re-attaches after every reset).
    StartAutoAttach { busid: String, id: UsbId },
    /// The device is not shared yet; the user has to run `usbipd bind` once as administrator.
    NeedsBind { busid: String, id: UsbId, description: String },
    /// Stop forwarding and give the device back to Windows (`usbipd detach`).
    Stop { busid: String },
}

/// Supervises usbipd-win for the WSL2 backend: which bus IDs have an auto-attach process.
#[derive(Debug, Default)]
pub struct UsbipdSupervisor {
    running: BTreeMap<String, UsbId>,
    failures: BTreeMap<String, u8>,
    bind_hint_shown: BTreeSet<String>,
}

impl UsbipdSupervisor {
    /// Decide what to start or stop. `wants` says which devices go to macOS (iPhones, configured
    /// IDs) and `keep` which ones the user keeps on the host.
    pub fn plan(
        &mut self,
        devices: &[UsbipdDevice],
        wants: impl Fn(UsbId) -> bool,
        keep: impl Fn(UsbId) -> bool,
    ) -> Vec<UsbipdAction> {
        let present: BTreeSet<&str> = devices.iter().filter_map(|d| d.busid.as_deref()).collect();
        // A device that was unplugged gets a fresh start (and a fresh bind hint).
        self.failures.retain(|b, _| present.contains(b.as_str()));
        self.bind_hint_shown.retain(|b| present.contains(b.as_str()));

        let mut out = Vec::new();
        for (busid, id) in &self.running {
            if keep(*id) || !wants(*id) {
                out.push(UsbipdAction::Stop { busid: busid.clone() });
            }
        }
        for d in devices {
            let (Some(busid), Some(id)) = (d.busid.as_ref(), d.id) else {
                continue;
            };
            if !wants(id) || keep(id) || self.running.contains_key(busid) {
                continue;
            }
            if !d.shared {
                if self.bind_hint_shown.insert(busid.clone()) {
                    out.push(UsbipdAction::NeedsBind {
                        busid: busid.clone(),
                        id,
                        description: d.description.clone(),
                    });
                }
                continue;
            }
            if self.failures.get(busid).copied().unwrap_or(0) >= MAX_ATTACH_FAILURES {
                continue;
            }
            out.push(UsbipdAction::StartAutoAttach { busid: busid.clone(), id });
        }
        out
    }

    pub fn started(&mut self, busid: &str, id: UsbId) {
        self.running.insert(busid.to_string(), id);
    }

    /// The auto-attach process ended. `failed`: count it against the retry limit.
    pub fn exited(&mut self, busid: &str, failed: bool) {
        self.running.remove(busid);
        if failed {
            *self.failures.entry(busid.to_string()).or_default() += 1;
        }
    }

    pub fn stopped(&mut self, busid: &str) {
        self.running.remove(busid);
    }

    /// Every bus ID with a running auto-attach process (to stop them when the VM stops).
    pub fn running(&self) -> Vec<String> {
        self.running.keys().cloned().collect()
    }

    /// Bus IDs that need `usbipd bind` (for `wsm devices list`).
    pub fn needs_bind(&self) -> impl Iterator<Item = &String> {
        self.bind_hint_shown.iter()
    }
}

/// Guidance for a device that usbipd-win does not share yet.
pub fn usbipd_bind_hint(busid: &str, id: UsbId, description: &str) -> String {
    format!(
        "{description} ({id}, bus ID {busid}) is not shared with WSL yet. Run once in an administrator terminal: usbipd bind --busid {busid}   Orchard then forwards it to macOS automatically (usbipd attach --wsl --busid {busid} --auto-attach)."
    )
}

// QMP helpers. Each takes an already connected client so the transport (TCP today) can change
// without touching the logic above.

/// Host USB devices as QEMU sees them (HMP `info usbhost`). Fails if this QEMU has no USB host
/// support.
pub async fn qmp_info_usbhost(qmp: &mut QmpClient) -> Result<Vec<HostUsbDevice>, QmpError> {
    let text = qmp.human_monitor_command("info usbhost").await?;
    if text.contains("unknown command") || text.contains("not supported") {
        return Err(QmpError::RemoteError(format!(
            "this QEMU build has no USB host passthrough: {}",
            text.trim()
        )));
    }
    Ok(parse_info_usbhost(&text))
}

/// Add a `usb-host` device. An id that already exists counts as attached.
pub async fn qmp_usb_host_add(qmp: &mut QmpClient, spec: &UsbAttachSpec) -> Result<(), QmpError> {
    match qmp.execute("device_add", Some(spec.device_add_arguments())).await {
        Ok(_) => Ok(()),
        Err(QmpError::RemoteError(e)) if e.contains("Duplicate") => Ok(()),
        Err(e) => Err(e),
    }
}

/// Remove a device by id. A device that does not exist counts as removed.
pub async fn qmp_device_del(qmp: &mut QmpClient, qdev_id: &str) -> Result<(), QmpError> {
    match qmp.execute("device_del", Some(json!({ "id": qdev_id }))).await {
        Ok(_) => Ok(()),
        Err(QmpError::RemoteError(e)) if e.contains("not found") || e.contains("DeviceNotFound") => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IPHONE: UsbId = UsbId::new(0x05ac, 0x12a8);
    const IPAD: UsbId = UsbId::new(0x05ac, 0x12ab);

    fn dev(id: UsbId, bus: u32, addr: u32, port: &str) -> HostUsbDevice {
        HostUsbDevice {
            id,
            bus,
            addr,
            port: Some(port.into()),
            speed: None,
            class: None,
            name: None,
        }
    }

    fn ios_policy() -> AutoAttachPolicy {
        AutoAttachPolicy {
            ios: true,
            ..Default::default()
        }
    }

    fn running(b: &mut UsbBridge, pid: u32) {
        assert!(b.observe(true, false, Some(pid), &[]));
    }

    #[test]
    fn ios_range_boundaries() {
        assert!(!is_ios_device(UsbId::new(0x05ac, 0x128f)));
        assert!(is_ios_device(UsbId::new(0x05ac, 0x1290)));
        for newer in [0x12af, 0x12b0, 0x12bf] {
            assert!(is_ios_device(UsbId::new(0x05ac, newer)), "{newer:04x}");
        }
        assert!(!is_ios_device(UsbId::new(0x05ac, 0x12c0)));
        assert!(!is_ios_device(UsbId::new(0x1234, 0x12a8)));
        assert!(is_apple_restore_mode(UsbId::new(0x05ac, 0x1281)));
        assert!(is_apple_restore_mode(UsbId::new(0x05ac, 0x1227)));
        assert!(!is_apple_restore_mode(IPHONE));
    }

    #[test]
    fn usb_id_parse_and_format() {
        assert_eq!(UsbId::parse("05ac:12a8"), Some(IPHONE));
        assert_eq!(UsbId::parse(" 0x05AC:0x12A8 "), Some(IPHONE));
        assert_eq!(UsbId::parse("5ac:12a8"), None);
        assert_eq!(UsbId::parse("05ac-12a8"), None);
        assert_eq!(UsbId::parse("zzzz:12a8"), None);
        assert_eq!(IPHONE.to_string(), "05ac:12a8");
        assert_eq!(IPHONE.qdev_id(), "usb-05ac-12a8");
        assert_eq!(parse_usb_ids(["05ac:12a8", "bad", "05AC:12A8", "8087:0033"]), vec![IPHONE, UsbId::new(0x8087, 0x0033)]);
    }

    #[test]
    fn boot_devices_have_stable_ids_and_no_duplicates() {
        let d = DevicesConfig {
            bluetooth_passthrough: true,
            bluetooth_usb: Some("8087:0033".into()),
            usb_passthrough: vec!["05ac:12a8".into(), "0x05ac:0x12a8".into(), "nope".into()],
            ..Default::default()
        };
        let ids = boot_usb_ids(&d);
        assert_eq!(ids, vec![UsbId::new(0x8087, 0x0033), IPHONE]);
        assert_eq!(
            boot_usb_host_device(IPHONE),
            "usb-host,id=usb-05ac-12a8,bus=xhci.0,vendorid=0x05ac,productid=0x12a8"
        );
    }

    #[test]
    fn parses_info_usbhost() {
        let text = "  Bus 1, Addr 7, Port 2.1, Speed 480 Mb/s\r\n    Class 00: USB device 05ac:12a8, iPhone\r\n  Bus 2, Addr 3, Port 4, Speed 12 Mb/s\r\n    Class e0: USB device 8087:0033\r\n  Bus 3, Addr 9, Port ?, Speed 5000 Mb/s\r\n    Mass storage: USB device 0781:5581, Ultra, USB 3.0\r\n";
        let d = parse_info_usbhost(text);
        assert_eq!(d.len(), 3);
        assert_eq!(d[0].id, IPHONE);
        assert_eq!((d[0].bus, d[0].addr), (1, 7));
        assert_eq!(d[0].port.as_deref(), Some("2.1"));
        assert_eq!(d[0].speed.as_deref(), Some("480 Mb/s"));
        assert_eq!(d[0].class.as_deref(), Some("Class 00"));
        assert_eq!(d[0].name.as_deref(), Some("iPhone"));
        assert_eq!(d[1].name, None);
        assert_eq!(d[2].port, None);
        assert_eq!(d[2].class.as_deref(), Some("Mass storage"));
        assert_eq!(d[2].name.as_deref(), Some("Ultra, USB 3.0"));
        assert!(parse_info_usbhost("").is_empty());
    }

    #[test]
    fn device_add_arguments_match_by_id_or_port() {
        let a = UsbAttachSpec::by_id(IPHONE).device_add_arguments();
        assert_eq!(
            a,
            json!({"driver":"usb-host","id":"usb-05ac-12a8","bus":"xhci.0","vendorid":0x05ac,"productid":0x12a8})
        );
        let spec = UsbAttachSpec::at(IPHONE, dev(IPHONE, 1, 7, "2.1").location());
        assert_eq!(spec.qdev_id, "usb-05ac-12a8-1-2.1");
        let a = spec.device_add_arguments();
        assert_eq!(a["hostbus"], 1);
        assert_eq!(a["hostport"], "2.1");
        assert!(a.get("hostaddr").is_none());
        let no_port = HostLocation { bus: 2, port: None, addr: 9 };
        let spec = UsbAttachSpec::at(IPHONE, no_port);
        assert_eq!(spec.qdev_id, "usb-05ac-12a8-2-a9");
        assert_eq!(spec.device_add_arguments()["hostaddr"], 9);
    }

    #[test]
    fn attaches_an_iphone_once_and_follows_reenumeration() {
        let mut b = UsbBridge::default();
        let p = ios_policy();
        running(&mut b, 10);
        let other = dev(UsbId::new(0x046d, 0x085e), 1, 2, "1");
        let plan = b.plan(&[dev(IPHONE, 1, 7, "2"), other.clone()], &p);
        assert_eq!(plan, vec![UsbAttachSpec::by_id(IPHONE)]);
        b.record(&plan[0], Some(10), Ok(()));
        assert!(b.plan(&[dev(IPHONE, 1, 7, "2")], &p).is_empty());
        // "Trust This Computer": gone for a moment, back at a new address. QEMU follows it.
        assert!(b.plan(&[], &p).is_empty());
        assert!(b.plan(&[dev(IPHONE, 1, 8, "2")], &p).is_empty());
        let st = b.status(&[dev(IPHONE, 1, 8, "2"), other], &p);
        assert!(st[0].attached && st[0].auto);
        assert!(!st[1].attached && !st[1].auto);
    }

    #[test]
    fn disabled_policy_and_config_keep_on_host_attach_nothing() {
        let mut b = UsbBridge::default();
        running(&mut b, 1);
        assert!(b.plan(&[dev(IPHONE, 1, 7, "2")], &AutoAttachPolicy::default()).is_empty());
        let p = AutoAttachPolicy { ios: true, restore_mode: false, keep_on_host: vec![IPHONE] };
        assert!(b.plan(&[dev(IPHONE, 1, 7, "2")], &p).is_empty());
        assert_eq!(b.plan(&[dev(IPAD, 1, 3, "3")], &p).len(), 1);
        // Recovery mode only when asked for.
        let rec = UsbId::new(0x05ac, 0x1281);
        assert!(b.plan(&[dev(rec, 1, 4, "4")], &p).is_empty());
        let p = AutoAttachPolicy { ios: true, restore_mode: true, keep_on_host: vec![] };
        assert_eq!(b.plan(&[dev(rec, 1, 4, "4")], &p).len(), 1);
    }

    #[test]
    fn gives_up_after_bounded_failures_and_retries_after_replug() {
        let mut b = UsbBridge::default();
        let p = ios_policy();
        running(&mut b, 1);
        let phone = [dev(IPHONE, 1, 7, "2")];
        for _ in 0..MAX_ATTACH_FAILURES {
            let plan = b.plan(&phone, &p);
            assert_eq!(plan.len(), 1);
            b.record(&plan[0], Some(1), Err("busy".into()));
        }
        assert!(b.plan(&phone, &p).is_empty());
        assert_eq!(b.status(&phone, &p)[0].last_error.as_deref(), Some("busy"));
        // A short disconnect (re-enumeration) does not reset the count.
        assert!(b.plan(&[], &p).is_empty());
        assert!(b.plan(&phone, &p).is_empty());
        // Unplugged for good, then plugged back in: try again.
        for _ in 0..FORGET_AFTER_MISSING_TICKS {
            assert!(b.plan(&[], &p).is_empty());
        }
        assert_eq!(b.plan(&phone, &p).len(), 1);
    }

    #[test]
    fn keep_on_host_lasts_until_unplugged() {
        let mut b = UsbBridge::default();
        let p = ios_policy();
        running(&mut b, 1);
        let phone = [dev(IPHONE, 1, 7, "2")];
        let plan = b.plan(&phone, &p);
        b.record(&plan[0], Some(1), Ok(()));
        assert_eq!(b.manual_detach(IPHONE), vec!["usb-05ac-12a8".to_string()]);
        assert!(b.plan(&phone, &p).is_empty());
        assert!(b.status(&phone, &p)[0].kept_on_host);
        // Re-enumerating does not count as unplugging.
        assert!(b.plan(&[], &p).is_empty());
        assert!(b.plan(&phone, &p).is_empty());
        for _ in 0..FORGET_AFTER_MISSING_TICKS {
            b.plan(&[], &p);
        }
        assert_eq!(b.plan(&phone, &p).len(), 1);
    }

    #[test]
    fn manual_attach_clears_keep_on_host_and_skips_attached() {
        let mut b = UsbBridge::default();
        running(&mut b, 1);
        b.manual_detach(IPHONE);
        let spec = b.manual_attach(IPHONE).unwrap();
        assert!(!b.is_kept_on_host(IPHONE));
        b.record(&spec, Some(1), Ok(()));
        assert_eq!(b.manual_attach(IPHONE), None);
    }

    #[test]
    fn qemu_restart_resets_state_and_seeds_boot_devices() {
        let mut b = UsbBridge::default();
        let p = ios_policy();
        assert!(b.observe(true, false, Some(1), &[IPAD]));
        let phone = [dev(IPHONE, 1, 7, "2"), dev(IPAD, 1, 8, "3")];
        // The iPad is on the command line already.
        let plan = b.plan(&phone, &p);
        assert_eq!(plan, vec![UsbAttachSpec::by_id(IPHONE)]);
        b.record(&plan[0], Some(1), Ok(()));
        assert!(b.plan(&phone, &p).is_empty());
        // Paused keeps the devices, but no attaching meanwhile.
        assert!(!b.observe(false, true, Some(1), &[IPAD]));
        assert!(b.plan(&phone, &p).is_empty());
        // New QEMU: the QMP-added iPhone is gone.
        assert!(b.observe(true, false, Some(2), &[IPAD]));
        assert_eq!(b.plan(&phone, &p), vec![UsbAttachSpec::by_id(IPHONE)]);
        // A result for the old process is ignored.
        b.record(&UsbAttachSpec::by_id(IPHONE), Some(1), Ok(()));
        assert_eq!(b.plan(&phone, &p).len(), 1);
        // Stopped: everything forgotten.
        assert!(!b.observe(false, false, None, &[IPAD]));
        assert!(b.status(&phone, &p).iter().all(|s| !s.attached));
    }

    #[test]
    fn identical_devices_are_pinned_to_their_port() {
        let mut b = UsbBridge::default();
        let p = ios_policy();
        running(&mut b, 1);
        let one = [dev(IPHONE, 1, 7, "2")];
        let plan = b.plan(&one, &p);
        b.record(&plan[0], Some(1), Ok(()));
        // A second iPhone of the same model.
        let two = [dev(IPHONE, 1, 7, "2"), dev(IPHONE, 1, 9, "3")];
        let plan = b.plan(&two, &p);
        assert_eq!(plan.len(), 1);
        assert!(plan[0].host.is_some());
        b.record(&plan[0], Some(1), Ok(()));
        assert!(b.plan(&two, &p).is_empty());
        // Both plugged in before macOS started: both pinned.
        let mut b = UsbBridge::default();
        running(&mut b, 1);
        let plan = b.plan(&two, &p);
        assert_eq!(plan.len(), 2);
        assert!(plan.iter().all(|s| s.host.is_some()));
        assert_ne!(plan[0].qdev_id, plan[1].qdev_id);
    }

    #[test]
    fn parses_usbipd_state() {
        let json = r#"{"Devices":[
            {"BusId":"1-4","ClientIPAddress":null,"Description":"Apple Mobile Device USB Composite Device","InstanceId":"USB\\VID_05AC&PID_12A8\\00008110000","IsForced":false,"PersistedGuid":null,"StubInstanceId":null},
            {"BusId":"2-1","ClientIPAddress":"172.20.0.2","Description":"Webcam","InstanceId":"USB\\VID_046D&PID_085E\\1","IsForced":false,"PersistedGuid":"6e9a0b4b-0000-0000-0000-000000000000","StubInstanceId":null},
            {"BusId":null,"ClientIPAddress":null,"Description":"Old","InstanceId":"USB\\VID_8087&PID_0033\\x","IsForced":true,"PersistedGuid":null,"StubInstanceId":null}
        ]}"#;
        let d = parse_usbipd_state(json).unwrap();
        assert_eq!(d.len(), 3);
        assert_eq!(d[0].busid.as_deref(), Some("1-4"));
        assert_eq!(d[0].id, Some(IPHONE));
        assert!(!d[0].shared && !d[0].attached);
        assert!(d[1].shared && d[1].attached);
        assert_eq!(d[2].busid, None);
        assert!(d[2].shared);
        assert!(parse_usbipd_state("not json").is_err());
        assert_eq!(parse_windows_instance_id("USB\\VID_05ac&PID_12ab\\abc"), Some(IPAD));
        assert_eq!(parse_windows_instance_id("PCI\\VEN_8086"), None);
    }

    #[test]
    fn usbipd_supervisor_binds_once_starts_once_and_stops_on_keep() {
        let mk = |shared| UsbipdDevice {
            busid: Some("1-4".into()),
            id: Some(IPHONE),
            description: "iPhone".into(),
            shared,
            attached: false,
        };
        let mut s = UsbipdSupervisor::default();
        let wants = |id: UsbId| is_ios_device(id);
        let no_keep = |_: UsbId| false;
        let a = s.plan(&[mk(false)], wants, no_keep);
        assert!(matches!(&a[..], [UsbipdAction::NeedsBind { busid, .. }] if busid == "1-4"));
        assert!(s.plan(&[mk(false)], wants, no_keep).is_empty(), "hint shown once");
        assert_eq!(s.needs_bind().count(), 1);
        let a = s.plan(&[mk(true)], wants, no_keep);
        assert_eq!(a, vec![UsbipdAction::StartAutoAttach { busid: "1-4".into(), id: IPHONE }]);
        s.started("1-4", IPHONE);
        assert!(s.plan(&[mk(true)], wants, no_keep).is_empty());
        // Unplugged: --auto-attach waits for it, nothing to do.
        assert!(s.plan(&[], wants, no_keep).is_empty());
        let a = s.plan(&[mk(true)], wants, |_| true);
        assert_eq!(a, vec![UsbipdAction::Stop { busid: "1-4".into() }]);
        s.stopped("1-4");
        assert!(s.running().is_empty());
    }

    #[test]
    fn usbipd_supervisor_retries_are_bounded() {
        let d = [UsbipdDevice {
            busid: Some("3-1".into()),
            id: Some(IPHONE),
            description: String::new(),
            shared: true,
            attached: false,
        }];
        let mut s = UsbipdSupervisor::default();
        for _ in 0..MAX_ATTACH_FAILURES {
            assert_eq!(s.plan(&d, is_ios_device, |_| false).len(), 1);
            s.started("3-1", IPHONE);
            s.exited("3-1", true);
        }
        assert!(s.plan(&d, is_ios_device, |_| false).is_empty());
        // Replugged: fresh start.
        s.plan(&[], is_ios_device, |_| false);
        assert_eq!(s.plan(&d, is_ios_device, |_| false).len(), 1);
    }

    #[test]
    fn wsl_access_script_covers_apple_and_configured_ids() {
        assert!(wsl_usb_access_script(&[], false).is_empty());
        let s = wsl_usb_access_script(&[UsbId::new(0x8087, 0x0033)], true);
        assert!(s.contains("05ac:*|8087:0033)"), "{s}");
        assert!(s.contains("chmod 666"));
        assert!(s.contains("grep -qx qemu-system-x86 /proc/[0-9]*/comm"));
        assert!(s.contains("systemctl stop usbmuxd"));
    }

    #[test]
    fn hints_name_the_host_prerequisite() {
        assert!(attach_failure_hint(UsbHostKind::WindowsNative, false).contains("UsbDk"));
        assert!(!attach_failure_hint(UsbHostKind::WindowsNative, true).contains("UsbDk is not installed"));
        assert!(attach_failure_hint(UsbHostKind::WindowsNative, true).contains("Apple Mobile Device Service"));
        assert!(attach_failure_hint(UsbHostKind::WindowsWsl, true).contains("usbipd bind"));
        assert!(attach_failure_hint(UsbHostKind::Linux, true).contains("usbmuxd"));
        assert!(LINUX_UDEV_RULE.contains("05ac"));
    }
}
