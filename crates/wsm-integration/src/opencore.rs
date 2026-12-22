//! OpenCore boot image provisioning.
//!
//! QEMU boots macOS through an OpenCore EFI disk. Orchard never ships one: on setup it
//! downloads the official OpenCorePkg release from acidanthera (SHA-256 pinned), takes the
//! bootloader, a few drivers and one ACPI table from it, generates a `config.plist` tuned for
//! Orchard's QEMU machine from the release's `Docs/Sample.plist`, and writes a raw GPT disk
//! (`OpenCore.img`) with a FAT32 EFI System Partition.

use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use plist::{Dictionary, Value};
use sha2::{Digest, Sha256};

use crate::guest_kexts::GuestKext;
use crate::{efi_image, mac_serial};

/// Pinned OpenCorePkg release.
pub const OPENCORE_VERSION: &str = "1.0.8";
/// Official release archive of [`OPENCORE_VERSION`].
pub const OPENCORE_RELEASE_URL: &str =
    "https://github.com/acidanthera/OpenCorePkg/releases/download/1.0.8/OpenCore-1.0.8-RELEASE.zip";
/// SHA-256 of [`OPENCORE_RELEASE_URL`]; any other archive is refused.
pub const OPENCORE_RELEASE_SHA256: &str =
    "2011e8b7216ecb2645d97ea710df965947edd406846e92050b9bc4190be6d27b";
/// File name of the cached release archive.
pub const OPENCORE_RELEASE_FILE: &str = "OpenCore-1.0.8-RELEASE.zip";
/// Size of the generated boot disk.
pub const OPENCORE_IMAGE_BYTES: u64 = 64 * 1024 * 1024;
/// Name of the OpenCorePkg license file written into the image and the cache.
pub const OPENCORE_LICENSE_FILE: &str = "LICENSE-OpenCorePkg.txt";

/// OpenCorePkg's license (BSD-3-Clause, `LICENSE.txt` of the 1.0.8 source tree). The release
/// archive does not include it, so Orchard writes it next to the binaries it extracts.
pub const OPENCORE_LICENSE: &str = "\
OpenCorePkg (https://github.com/acidanthera/OpenCorePkg), BSD 3-Clause License

Copyright (c) 2016-2017, The HermitCrabs Lab
Copyright (c) 2016-2020, Download-Fritz
Copyright (c) 2017-2020, savvas
Copyright (c) 2016-2020, vit9696

All rights reserved.

Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its contributors may be used to endorse or promote products derived from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS \"AS IS\" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
";

const SAMPLE_PLIST: &str = "Docs/Sample.plist";
const ACPI_TABLE: &str = "SSDT-EC-USBX.aml";
const DRIVERS: [&str; 4] = [
    "OpenRuntime.efi",
    "OpenHfsPlus.efi",
    "OpenPartitionDxe.efi",
    "ResetNvramEntry.efi",
];
/// PCI path of the network card: slot 3 of the root complex (`addr=0x3` in `wsm_hypervisor`).
pub const NIC_DEVICE_PATH: &str = "PciRoot(0x0)/Pci(0x3,0x0)";
const APPLE_NVRAM_GUID: &str = "7C436110-AB2A-4BBB-A880-FE41995C9F82";
const CONFIG_PATH: &str = "EFI/OC/config.plist";
const DOWNLOAD_MAX_BYTES: u64 = 128 * 1024 * 1024;

/// Directory caching the OpenCorePkg release archive.
pub fn opencore_cache_dir() -> PathBuf {
    wsm_core::default_data_dir()
        .join("runtime")
        .join("opencore")
}

/// Where a generated OpenCore boot disk goes by default.
pub fn default_opencore_image_path() -> PathBuf {
    wsm_core::default_data_dir()
        .join("runtime")
        .join("firmware")
        .join("OpenCore.img")
}

/// Whether QEMU should open `path` as a raw disk (`.img`/`.raw`) rather than qcow2.
pub fn is_raw_disk_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("img") || e.eq_ignore_ascii_case("raw"))
}

/// Per-machine values OpenCore exposes to macOS through SMBIOS and NVRAM. Kept across rebuilds
/// of the same image so macOS keeps seeing the same machine. iMessage and FaceTime need all four
/// to be unique and well-formed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineIdentity {
    /// `PlatformInfo.Generic.SystemUUID`.
    pub system_uuid: String,
    /// `PlatformInfo.Generic.ROM` (6 bytes).
    pub rom: [u8; 6],
    /// `PlatformInfo.Generic.SystemSerialNumber` (`iMac20,1` format).
    pub serial: String,
    /// `PlatformInfo.Generic.MLB`, matching [`Self::serial`].
    pub mlb: String,
}

impl MachineIdentity {
    /// A fresh random identity: version 4 UUID, random unicast ROM, new serial and MLB.
    pub fn generate() -> Result<Self> {
        let mut rom = [0u8; 6];
        getrandom::fill(&mut rom)
            .map_err(|e| anyhow::anyhow!("OS random generator failed: {e}"))?;
        // Shaped like a MAC address: the multicast bit clear.
        rom[0] &= 0xFE;
        let pair = mac_serial::generate()?;
        Ok(Self {
            system_uuid: efi_image::format_uuid(&efi_image::random_uuid_bytes()?),
            rom,
            serial: pair.serial,
            mlb: pair.mlb,
        })
    }

    /// Read the identity from a generated `config.plist`. An image built before Orchard set a
    /// serial (Sample.plist placeholders) keeps its UUID and ROM and gets a new serial and MLB.
    pub fn from_config_plist(xml: &[u8]) -> Option<Self> {
        let root = Value::from_reader(Cursor::new(xml)).ok()?;
        let generic = root
            .as_dictionary()?
            .get("PlatformInfo")?
            .as_dictionary()?
            .get("Generic")?
            .as_dictionary()?;
        let system_uuid = generic.get("SystemUUID")?.as_string()?.to_string();
        let rom: [u8; 6] = generic.get("ROM")?.as_data()?.try_into().ok()?;
        let zero = system_uuid.chars().all(|c| c == '0' || c == '-');
        if system_uuid.len() != 36 || zero {
            return None;
        }
        let text = |k: &str| generic.get(k).and_then(Value::as_string).unwrap_or("").to_string();
        let (serial, mlb) = (text("SystemSerialNumber"), text("MLB"));
        let (serial, mlb) = if mac_serial::is_usable(&serial, &mlb) {
            (serial, mlb)
        } else {
            let pair = mac_serial::generate().ok()?;
            (pair.serial, pair.mlb)
        };
        Some(Self { system_uuid, rom, serial, mlb })
    }

    /// Read the identity from the `config.plist` of an existing OpenCore raw image.
    pub fn from_image(path: &Path) -> Option<Self> {
        if !is_raw_disk_image(path) {
            return None;
        }
        let mut img = std::fs::read(path).ok()?;
        let xml = efi_image::read_esp_file(&mut img, CONFIG_PATH).ok()?;
        Self::from_config_plist(&xml)
    }
}

/// What [`extract_payload`] takes from the release archive.
#[derive(Debug, Clone)]
pub struct OpenCorePayload {
    /// (path inside the ESP, contents) of every binary to install.
    pub files: Vec<(String, Vec<u8>)>,
    /// `Docs/Sample.plist`, the template for `config.plist`.
    pub sample_plist: Vec<u8>,
}

/// Pick the X64 bootloader, drivers, ACPI table and config template out of an OpenCorePkg
/// release archive.
pub fn extract_payload(zip_bytes: &[u8]) -> Result<OpenCorePayload> {
    let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes))
        .context("OpenCorePkg release is not a valid zip archive")?;
    let mut read = |name: &str| -> Result<Vec<u8>> {
        let mut f = archive
            .by_name(name)
            .with_context(|| format!("OpenCorePkg release is missing {name}"))?;
        let mut data = Vec::new();
        f.read_to_end(&mut data)
            .with_context(|| format!("failed to extract {name}"))?;
        Ok(data)
    };
    let mut files = vec![
        (
            "EFI/BOOT/BOOTx64.efi".to_string(),
            read("X64/EFI/BOOT/BOOTx64.efi")?,
        ),
        (
            "EFI/OC/OpenCore.efi".to_string(),
            read("X64/EFI/OC/OpenCore.efi")?,
        ),
    ];
    // `.contentVisibility` ("Disabled") hides OpenCore's own boot entry. Without it OpenCore,
    // with no saved default, picks its own disk first and loops back into itself instead of
    // booting macOS. `.contentFlavour` labels the entry.
    for marker in [
        "EFI/BOOT/.contentFlavour",
        "EFI/BOOT/.contentVisibility",
        "EFI/OC/.contentFlavour",
        "EFI/OC/.contentVisibility",
    ] {
        files.push((marker.to_string(), read(&format!("X64/{marker}"))?));
    }
    for driver in DRIVERS {
        files.push((
            format!("EFI/OC/Drivers/{driver}"),
            read(&format!("X64/EFI/OC/Drivers/{driver}"))?,
        ));
    }
    files.push((
        format!("EFI/OC/ACPI/{ACPI_TABLE}"),
        read(&format!("Docs/AcpiSamples/Binaries/{ACPI_TABLE}"))?,
    ));
    Ok(OpenCorePayload {
        files,
        sample_plist: read(SAMPLE_PLIST)?,
    })
}

/// Generate Orchard's OpenCore `config.plist` (XML) from OpenCorePkg's `Docs/Sample.plist`.
///
/// The values match a configuration that boots macOS 15 and 26 on Orchard's QEMU machine
/// (Q35, `Penryn`-class CPUID spoof, no kexts). Sample values not set here are kept.
pub fn generate_opencore_config_plist(
    sample_plist: &[u8],
    identity: &MachineIdentity,
) -> Result<Vec<u8>> {
    generate_opencore_config_plist_with(sample_plist, identity, false)
}

/// [`generate_opencore_config_plist`], plus the experimental macOS 27 boot changes
/// ([`apply_macos27_boot_config`]) when `macos27` is set.
pub fn generate_opencore_config_plist_with(
    sample_plist: &[u8],
    identity: &MachineIdentity,
    macos27: bool,
) -> Result<Vec<u8>> {
    generate_opencore_config_plist_opts(sample_plist, identity, macos27, true)
}

/// [`generate_opencore_config_plist_with`]; `hide_hypervisor` adds [`hide_vmm_patches`]
/// (`vm.hide_hypervisor`).
pub fn generate_opencore_config_plist_opts(
    sample_plist: &[u8],
    identity: &MachineIdentity,
    macos27: bool,
    hide_hypervisor: bool,
) -> Result<Vec<u8>> {
    let mut root = Value::from_reader(Cursor::new(sample_plist))
        .context("OpenCorePkg Sample.plist is not a valid property list")?;
    let dict = root
        .as_dictionary_mut()
        .context("OpenCorePkg Sample.plist root is not a dictionary")?;
    apply_orchard_config(dict, identity)?;
    if !hide_hypervisor {
        set_kernel_patches(dict, Vec::new())?;
    }
    if macos27 {
        apply_macos27_boot_config(dict)?;
    }
    let mut out = Vec::new();
    root.to_writer_xml(&mut out)
        .context("failed to serialize config.plist")?;
    out.push(b'\n');
    Ok(out)
}

fn apply_orchard_config(root: &mut Dictionary, id: &MachineIdentity) -> Result<()> {
    // ACPI: only the embedded controller + USB power table.
    {
        let acpi = dict(root, "ACPI")?;
        acpi.insert(
            "Add".into(),
            Value::Array(vec![entry(&[
                ("Comment", s("EC and USBX for macOS")),
                ("Enabled", b(true)),
                ("Path", s(ACPI_TABLE)),
            ])]),
        );
        acpi.insert("Delete".into(), Value::Array(vec![]));
        acpi.insert("Patch".into(), Value::Array(vec![]));
        let q = dict(acpi, "Quirks")?;
        clear_flags(q);
        q.insert("ResetLogoStatus".into(), b(true));
    }

    // Booter
    {
        let booter = dict(root, "Booter")?;
        booter.insert("MmioWhitelist".into(), Value::Array(vec![]));
        booter.insert("Patch".into(), Value::Array(vec![]));
        let q = dict(booter, "Quirks")?;
        clear_flags(q);
        for k in [
            "AvoidRuntimeDefrag",
            "EnableSafeModeSlide",
            "EnableWriteUnprotector",
            "ProvideCustomSlide",
        ] {
            q.insert(k.into(), b(true));
        }
        q.insert("ProvideMaxSlide".into(), i(0));
        q.insert("ResizeAppleGpuBars".into(), i(-1));
    }

    // Kernel: no kexts, CPUID spoof for the virtual CPU, `kern.hv_vmm_present` hidden.
    {
        let kernel = dict(root, "Kernel")?;
        for k in ["Add", "Block", "Force"] {
            kernel.insert(k.into(), Value::Array(vec![]));
        }
        kernel.insert("Patch".into(), Value::Array(hide_vmm_patches()));
        let emulate = dict(kernel, "Emulate")?;
        emulate.insert(
            "Cpuid1Data".into(),
            data(&hex16("54060500000000000000000000000000")),
        );
        emulate.insert(
            "Cpuid1Mask".into(),
            data(&hex16("ffffff00000000000000000000000000")),
        );
        emulate.insert("DummyPowerManagement".into(), b(true));
        let q = dict(kernel, "Quirks")?;
        clear_flags(q);
        for k in [
            "DisableLinkeditJettison",
            "ForceSecureBootScheme",
            "ProvideCurrentCpuInfo",
        ] {
            q.insert(k.into(), b(true));
        }
        q.insert("SetApfsTrimTimeout".into(), i(0));
        let scheme = dict(kernel, "Scheme")?;
        scheme.insert("FuzzyMatch".into(), b(true));
        scheme.insert("KernelArch".into(), s("Auto"));
        scheme.insert("KernelCache".into(), s("Auto"));
    }

    // Misc
    {
        let misc = dict(root, "Misc")?;
        let boot = dict(misc, "Boot")?;
        boot.insert("PickerMode".into(), s("Builtin"));
        boot.insert("ShowPicker".into(), b(false));
        boot.insert("Timeout".into(), i(1));
        boot.insert("HideAuxiliary".into(), b(false));
        boot.insert("PollAppleHotKeys".into(), b(true));
        boot.insert("LauncherOption".into(), s("Disabled"));
        let debug = dict(misc, "Debug")?;
        debug.insert("Target".into(), i(3));
        debug.insert("DisplayLevel".into(), i(2_147_483_650));
        debug.insert("AppleDebug".into(), b(false));
        let sec = dict(misc, "Security")?;
        sec.insert("SecureBootModel".into(), s("Disabled"));
        sec.insert("Vault".into(), s("Optional"));
        sec.insert("ScanPolicy".into(), i(0));
        sec.insert("DmgLoading".into(), s("Signed"));
        sec.insert("AllowSetDefault".into(), b(true));
        sec.insert("BlacklistAppleUpdate".into(), b(true));
        sec.insert("ExposeSensitiveData".into(), i(6));
        sec.insert("HaltLevel".into(), i(2_147_483_648));
        misc.insert("Tools".into(), Value::Array(vec![]));
        misc.insert("Entries".into(), Value::Array(vec![]));
    }

    // NVRAM
    {
        let nvram = dict(root, "NVRAM")?;
        let apple = dict(dict(nvram, "Add")?, APPLE_NVRAM_GUID)?;
        apple.insert("boot-args".into(), s("keepsyms=1 tlbto_us=0 vti=9"));
        apple.insert("csr-active-config".into(), data(&[0, 0, 0, 0]));
        apple.insert("prev-lang:kbd".into(), s("en-US:0"));
        apple.insert("run-efi-updater".into(), s("No"));
        // Delete before writing, so changed values replace what an older image stored.
        let delete = dict(nvram, "Delete")?;
        let mut names: Vec<Value> = delete
            .get(APPLE_NVRAM_GUID)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for name in ["boot-args", "csr-active-config"] {
            if !names.contains(&s(name)) {
                names.push(s(name));
            }
        }
        delete.insert(APPLE_NVRAM_GUID.into(), Value::Array(names));
        nvram.insert("WriteFlash".into(), b(true));
    }

    // DeviceProperties: the network card is built-in, so macOS reports en0 as built-in
    // (iMessage and FaceTime refuse to activate otherwise). QEMU places it at this address.
    {
        let dp = dict(root, "DeviceProperties")?;
        let mut props = Dictionary::new();
        props.insert("built-in".into(), data(&[1]));
        dict(dp, "Add")?.insert(NIC_DEVICE_PATH.into(), Value::Dictionary(props));
    }

    // PlatformInfo: a real-format serial and MLB (Sample.plist ships placeholders that Apple's
    // services reject). UpdateNVRAM also writes ROM and MLB to the variables iMessage reads.
    {
        let pi = dict(root, "PlatformInfo")?;
        pi.insert("Automatic".into(), b(true));
        pi.insert("UpdateDataHub".into(), b(true));
        pi.insert("UpdateNVRAM".into(), b(true));
        pi.insert("UpdateSMBIOS".into(), b(true));
        pi.insert("UpdateSMBIOSMode".into(), s("Create"));
        let g = dict(pi, "Generic")?;
        g.insert("SystemProductName".into(), s("iMac20,1"));
        g.insert("SpoofVendor".into(), b(true));
        g.insert("SystemUUID".into(), s(&id.system_uuid));
        g.insert("ROM".into(), data(&id.rom));
        g.insert("SystemSerialNumber".into(), s(&id.serial));
        g.insert("MLB".into(), s(&id.mlb));
    }

    // UEFI
    {
        let uefi = dict(root, "UEFI")?;
        uefi.insert("ConnectDrivers".into(), b(true));
        uefi.insert(
            "Drivers".into(),
            Value::Array(
                DRIVERS
                    .iter()
                    .map(|d| {
                        entry(&[
                            ("Arguments", s("")),
                            ("Comment", s("")),
                            ("Enabled", b(true)),
                            ("HideVerbose", b(false)),
                            ("LoadEarly", b(false)),
                            ("Path", s(d)),
                        ])
                    })
                    .collect(),
            ),
        );
        let apfs = dict(uefi, "APFS")?;
        apfs.insert("EnableJumpstart".into(), b(true));
        apfs.insert("HideVerbose".into(), b(true));
        apfs.insert("MinDate".into(), i(-1));
        apfs.insert("MinVersion".into(), i(-1));
        dict(uefi, "Audio")?.insert("AudioSupport".into(), b(false));
        dict(uefi, "Input")?.insert("KeySupport".into(), b(true));
        let out = dict(uefi, "Output")?;
        out.insert("ProvideConsoleGop".into(), b(true));
        out.insert("TextRenderer".into(), s("BuiltinGraphics"));
        // Keep the firmware's GOP mode (Sample.plist asks for "Max").
        out.insert("Resolution".into(), s(""));
        let po = dict(uefi, "ProtocolOverrides")?;
        clear_flags(po);
        po.insert("FirmwareVolume".into(), b(true));
        let q = dict(uefi, "Quirks")?;
        clear_flags(q);
        for v in q.values_mut() {
            if matches!(v, Value::Integer(_)) {
                *v = i(0);
            }
        }
        q.insert("EnableVectorAcceleration".into(), b(true));
        q.insert("RequestBootVarRouting".into(), b(true));
        q.insert("ResizeGpuBars".into(), i(-1));
    }
    Ok(())
}

/// OpenCore `InstanceIdentifier` of the experimental macOS 27 configuration. macOS 26's boot
/// entry is hidden from this instance only (`.contentVisibility` = `ORCHARD27:Disabled`).
pub const MACOS27_INSTANCE_ID: &str = "ORCHARD27";
/// `csr-active-config` Liberator needs in macOS 26's configuration while macOS 27 is built
/// (0x00000A03, little-endian).
pub const MACOS27_CSR_ACTIVE_CONFIG: [u8; 4] = [0x03, 0x0A, 0x00, 0x00];
/// reims-vgpu's Metal driver kexts. Liberator caps them at `MaxKernel` 26.99.99.
pub const REIMS_VGPU_KEXTS: [&str; 3] = ["Graft.kext", "ReimsGraphics.kext", "RgfxGate.kext"];
/// Apple graphics kexts OpenCore injects from the user's macOS 27.2 Kernel Debug Kit, in their
/// final `Kernel.Add` order (index 0, 1, 2). macOS 27's kernelmanagerd crashes under Liberator's
/// translator, so kexts from the system collection never register on their own.
pub const MACOS27_KDK_KEXTS: [&str; 3] = [
    "AppleGraphicsDeviceControl",
    "IOAcceleratorFamily2",
    "AppleGPUWrangler",
];

/// The changes the experimental macOS 27 build makes to the OpenCore configuration that boots
/// macOS 27 (the same edits `scripts/macos27/orchard27-build.sh fixconfig` makes with `plutil`
/// inside macOS). Adapted from WSM (mxhm11cr/WSM, Apache-2.0) `wsm27-build.sh` (`fixconfig`).
///
/// - Disables Liberator's NVIDIA driver (`NVRM.kext`): the VM has no NVIDIA GPU.
/// - Lifts `MaxKernel` to 99.99.99 on reims-vgpu's kexts when the config carries them.
/// - Adds `Kernel.Add` entries for the three KDK graphics kexts at index 0 (`MinKernel` 27.0.0).
///   The kext bundles themselves must be copied into `EFI/OC/Kexts` from the user's own KDK.
/// - Appends `a2x_hangwd=0` to `boot-args` (the translator's hang watchdog restarts slow first
///   boots) and drops the verbose-boot switches Liberator adds: each line they print takes a
///   third of a second or more in a VM.
/// - Adds [`macos27_root_busy_patches`].
/// - `ShowPicker` = false and `InstanceIdentifier` = [`MACOS27_INSTANCE_ID`].
///
/// Running it twice changes nothing more.
pub fn apply_macos27_boot_config(root: &mut Dictionary) -> Result<()> {
    {
        let kernel = dict(root, "Kernel")?;
        if !kernel.contains_key("Add") {
            kernel.insert("Add".into(), Value::Array(vec![]));
        }
        let add = kernel
            .get_mut("Add")
            .and_then(Value::as_array_mut)
            .context("config.plist Kernel.Add is not an array")?;
        let bundle = |e: &Value| {
            e.as_dictionary()
                .and_then(|d| d.get("BundlePath"))
                .and_then(Value::as_string)
                .map(str::to_string)
        };
        for e in add.iter_mut() {
            let Some(bp) = bundle(e) else { continue };
            let Some(d) = e.as_dictionary_mut() else { continue };
            if bp == "NVRM.kext" {
                d.insert("Enabled".into(), b(false));
            } else if REIMS_VGPU_KEXTS.contains(&bp.as_str()) {
                d.insert("MaxKernel".into(), s("99.99.99"));
            }
        }
        let have = |add: &Vec<Value>, name: &str| {
            add.iter().any(|e| bundle(e).as_deref() == Some(&format!("{name}.kext")))
        };
        if !have(add, MACOS27_KDK_KEXTS[0]) {
            // Inserted at 0 in reverse, as the guest script does, so the final order is
            // MACOS27_KDK_KEXTS.
            for name in MACOS27_KDK_KEXTS.iter().rev() {
                if have(add, name) {
                    continue;
                }
                add.insert(
                    0,
                    entry(&[
                        ("Arch", s("x86_64")),
                        ("BundlePath", s(&format!("{name}.kext"))),
                        ("Comment", s("Orchard: macOS 27 graphics (KDK 26B123)")),
                        ("Enabled", b(true)),
                        ("ExecutablePath", s(&format!("Contents/MacOS/{name}"))),
                        ("MaxKernel", s("")),
                        ("MinKernel", s("27.0.0")),
                        ("PlistPath", s("Contents/Info.plist")),
                    ]),
                );
            }
        }
    }
    {
        let apple = dict(dict(dict(root, "NVRAM")?, "Add")?, APPLE_NVRAM_GUID)?;
        let args = apple
            .get("boot-args")
            .and_then(Value::as_string)
            .unwrap_or("")
            .to_string();
        let mut kept: Vec<&str> = args
            .split_whitespace()
            .filter(|a| {
                *a != "-v" && !["a2x_conlive=", "pci_log=", "pci_log_mode="].iter().any(|p| a.starts_with(p))
            })
            .collect();
        if !kept.contains(&"a2x_hangwd=0") {
            kept.push("a2x_hangwd=0");
        }
        apple.insert("boot-args".into(), s(&kept.join(" ")));
    }
    {
        let kernel = dict(root, "Kernel")?;
        if !kernel.contains_key("Patch") {
            kernel.insert("Patch".into(), Value::Array(vec![]));
        }
        let patches = kernel
            .get_mut("Patch")
            .and_then(Value::as_array_mut)
            .context("config.plist Kernel.Patch is not an array")?;
        for patch in macos27_root_busy_patches() {
            if !patches.contains(&patch) {
                patches.push(patch);
            }
        }
    }
    let boot = dict(dict(root, "Misc")?, "Boot")?;
    boot.insert("ShowPicker".into(), b(false));
    boot.insert("InstanceIdentifier".into(), s(MACOS27_INSTANCE_ID));
    Ok(())
}

/// Kernel patches that stop macOS 27 from waiting 240 s for the IOKit root at every boot.
///
/// The kernel marks the root busy until kernelmanagerd checks in. macOS 27's kernelmanagerd is
/// arm64e and crashes under the translator, so it never does, and WindowServer waits out its full
/// timeout. These turn the `adjustBusy(1)` of `StartIOKitMatching` and the `adjustBusy(-1)` of
/// `iokitDaemonLaunched` into `adjustBusy(0)`. The byte patterns are WSM's (mxhm11cr/WSM,
/// Apache-2.0, `wsm27-build.sh`), which measured the desktop after about 60 s instead of 336 s on
/// 27.2. A kernel without them boots unpatched.
fn macos27_root_busy_patches() -> Vec<Value> {
    let patch = |what: &str, find: &[u8], replace: &[u8]| {
        entry(&[
            ("Arch", s("x86_64")),
            ("Base", s("")),
            ("Comment", s(&format!("Orchard: IOKit root not held for kernelmanagerd ({what})"))),
            ("Count", i(1)),
            ("Enabled", b(true)),
            ("Find", data(find)),
            ("Identifier", s("kernel")),
            ("Limit", i(0)),
            ("Mask", data(&[])),
            ("MaxKernel", s("27.99.99")),
            ("MinKernel", s("27.0.0")),
            ("Replace", data(replace)),
            ("ReplaceMask", data(&[])),
            ("Skip", i(0)),
        ])
    };
    vec![
        patch(
            "StartIOKitMatching",
            b"\x48\x8b\x80\x30\x06\x00\x00\xbe\x01\x00\x00\x00\x48\x83\xc4\x08\x5b\x5d\xff\xe0",
            b"\x48\x8b\x80\x30\x06\x00\x00\xbe\x00\x00\x00\x00\x48\x83\xc4\x08\x5b\x5d\xff\xe0",
        ),
        patch(
            "iokitDaemonLaunched",
            b"\x48\x8b\x07\xbe\xff\xff\xff\xff\xff\x90\x30\x06\x00\x00",
            b"\x48\x8b\x07\xbe\x00\x00\x00\x00\xff\x90\x30\x06\x00\x00",
        ),
    ]
}

/// macOS 26's side of the macOS 27 build: `csr-active-config` = 0x00000A03 (SIP lowered), which
/// Liberator needs. The build keeps an unchanged copy of the 26 boot image for Recovery.
pub fn apply_macos27_sip(root: &mut Dictionary) -> Result<()> {
    let apple = dict(dict(dict(root, "NVRAM")?, "Add")?, APPLE_NVRAM_GUID)?;
    apple.insert("csr-active-config".into(), data(&MACOS27_CSR_ACTIVE_CONFIG));
    Ok(())
}

fn set_kernel_patches(root: &mut Dictionary, patches: Vec<Value>) -> Result<()> {
    dict(root, "Kernel")?.insert("Patch".into(), Value::Array(patches));
    Ok(())
}

/// Kernel patches that make `kern.hv_vmm_present` read 0.
///
/// Since macOS 14 the Apple Account service (akd) refuses to provision a machine that reports a
/// hypervisor: sign-in fails with "An unknown error occurred" and the log shows
/// `Provisioning failed. No Anisette for you today! AKAnisetteError -8008` before the password
/// is checked. These swap the names of the `hv_vmm_present` and `hibernatecount` sysctls in the
/// kernel's string table (both 14 bytes), so the first reads the hibernation count: 0 while
/// hibernation is off, which orchard-agent's guest settings keep. The kernel itself still sees
/// the hypervisor CPUID bit. A point release that moves these strings only stops the patch from
/// matching; OpenCore then boots unpatched. From the Proxmox community (forum.proxmox.com
/// thread 153301, post 697832).
fn hide_vmm_patches() -> Vec<Value> {
    let patch = |comment: &str, min_kernel: &str, find: &[u8], replace: &[u8]| {
        entry(&[
            ("Arch", s("x86_64")),
            ("Base", s("")),
            ("Comment", s(comment)),
            ("Count", i(1)),
            ("Enabled", b(true)),
            ("Find", data(find)),
            ("Identifier", s("kernel")),
            ("Limit", i(0)),
            ("Mask", data(&[])),
            ("MaxKernel", s("")),
            ("MinKernel", s(min_kernel)),
            ("Replace", data(replace)),
            ("ReplaceMask", data(&[])),
            ("Skip", i(0)),
        ])
    };
    vec![
        patch(
            "Orchard: kern.hv_vmm_present reads 0 (1 of 2)",
            "20.4.0",
            b"hibernatehidready\0hibernatecount\0",
            b"hibernatehidready\0hv_vmm_present\0",
        ),
        patch(
            "Orchard: kern.hv_vmm_present reads 0 (2 of 2)",
            "22.0.0",
            b"boot session UUID\0hv_vmm_present\0",
            b"boot session UUID\0hibernatecount\0",
        ),
    ]
}

/// Child dictionary `key` of `parent`, created when missing.
fn dict<'a>(parent: &'a mut Dictionary, key: &str) -> Result<&'a mut Dictionary> {
    if !parent.contains_key(key) {
        parent.insert(key.into(), Value::Dictionary(Dictionary::new()));
    }
    parent
        .get_mut(key)
        .and_then(Value::as_dictionary_mut)
        .with_context(|| format!("config.plist key {key} is not a dictionary"))
}

/// Set every boolean in `d` to false.
fn clear_flags(d: &mut Dictionary) {
    for v in d.values_mut() {
        if matches!(v, Value::Boolean(_)) {
            *v = Value::Boolean(false);
        }
    }
}

fn entry(fields: &[(&str, Value)]) -> Value {
    let mut d = Dictionary::new();
    for (k, v) in fields {
        d.insert((*k).into(), v.clone());
    }
    Value::Dictionary(d)
}

fn s(v: &str) -> Value {
    Value::String(v.into())
}

fn b(v: bool) -> Value {
    Value::Boolean(v)
}

fn i(v: i64) -> Value {
    Value::Integer(v.into())
}

fn data(v: &[u8]) -> Value {
    Value::Data(v.to_vec())
}

fn hex16(h: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (n, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&h[n * 2..n * 2 + 2], 16).unwrap_or(0);
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `config` with a `Kernel > Add` entry for each of `kexts`, after the entries it has, in the
/// set's order (the order OpenCore loads them in), and the `clump_size=16` boot argument:
/// macOS then maps memory for the GPU 64 KiB at a time instead of 16, which reims-vgpu measured
/// as about 40% fewer mappings. Unchanged when `kexts` is empty.
fn add_guest_kexts(config: &[u8], kexts: &[GuestKext]) -> Result<Vec<u8>> {
    if kexts.is_empty() {
        return Ok(config.to_vec());
    }
    let mut root = Value::from_reader_xml(config)
        .context("generated config.plist does not parse")?
        .into_dictionary()
        .context("generated config.plist is not a dictionary")?;
    let kernel = dict(&mut root, "Kernel")?;
    if !kernel.contains_key("Add") {
        kernel.insert("Add".into(), Value::Array(vec![]));
    }
    let add = kernel
        .get_mut("Add")
        .and_then(Value::as_array_mut)
        .context("config.plist Kernel.Add is not an array")?;
    for k in kexts {
        add.retain(|e| {
            e.as_dictionary()
                .and_then(|d| d.get("BundlePath"))
                .and_then(Value::as_string)
                != Some(k.bundle.as_str())
        });
        add.push(k.add_entry());
    }
    let apple = dict(dict(dict(&mut root, "NVRAM")?, "Add")?, APPLE_NVRAM_GUID)?;
    let args = apple.get("boot-args").and_then(Value::as_string).unwrap_or("").to_string();
    if !args.split_whitespace().any(|a| a.starts_with("clump_size=")) {
        apple.insert("boot-args".into(), s(format!("{args} clump_size=16").trim()));
    }
    let mut out = Vec::new();
    Value::Dictionary(root)
        .to_writer_xml(&mut out)
        .context("failed to write config.plist")?;
    Ok(out)
}

/// Return the cached OpenCorePkg release archive in `cache_dir`, downloading it first when it
/// is missing or does not match [`OPENCORE_RELEASE_SHA256`]. A download with any other hash
/// is refused.
pub async fn ensure_release_zip(cache_dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(cache_dir)
        .with_context(|| format!("failed to create {}", cache_dir.display()))?;
    let zip_path = cache_dir.join(OPENCORE_RELEASE_FILE);
    if let Ok(cached) = std::fs::read(&zip_path) {
        if sha256_hex(&cached) == OPENCORE_RELEASE_SHA256 {
            return Ok(zip_path);
        }
        let _ = std::fs::remove_file(&zip_path);
    }

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(600))
        .build()?;
    let resp = client
        .get(OPENCORE_RELEASE_URL)
        .send()
        .await
        .with_context(|| format!("failed to download {OPENCORE_RELEASE_URL}"))?
        .error_for_status()
        .with_context(|| format!("failed to download {OPENCORE_RELEASE_URL}"))?;
    if resp
        .content_length()
        .is_some_and(|n| n > DOWNLOAD_MAX_BYTES)
    {
        bail!("OpenCorePkg release download is unexpectedly large");
    }
    let body = resp
        .bytes()
        .await
        .with_context(|| format!("failed to download {OPENCORE_RELEASE_URL}"))?;
    let got = sha256_hex(&body);
    if got != OPENCORE_RELEASE_SHA256 {
        bail!(
            "OpenCorePkg {OPENCORE_VERSION} download failed verification: SHA-256 {got}, expected {OPENCORE_RELEASE_SHA256}"
        );
    }
    let partial = cache_dir.join(format!(
        "{OPENCORE_RELEASE_FILE}.{}.partial",
        std::process::id()
    ));
    std::fs::write(&partial, &body)?;
    std::fs::rename(&partial, &zip_path).inspect_err(|_| {
        let _ = std::fs::remove_file(&partial);
    })?;
    let _ = std::fs::write(cache_dir.join(OPENCORE_LICENSE_FILE), OPENCORE_LICENSE);
    Ok(zip_path)
}

/// Build the OpenCore boot disk from release archive bytes, loading `kexts` (reims-vgpu's guest
/// drivers, [`crate::guest_kexts`]; empty for basic graphics). Returns the image and the
/// `config.plist` written into it.
pub fn build_opencore_image(
    zip_bytes: &[u8],
    identity: &MachineIdentity,
    hide_hypervisor: bool,
    kexts: &[GuestKext],
) -> Result<(Vec<u8>, Vec<u8>)> {
    let payload = extract_payload(zip_bytes)?;
    let config =
        generate_opencore_config_plist_opts(&payload.sample_plist, identity, false, hide_hypervisor)?;
    let config = add_guest_kexts(&config, kexts)?;
    let mut files = payload.files;
    for k in kexts {
        files.extend(k.esp_files());
    }
    files.push((CONFIG_PATH.to_string(), config.clone()));
    files.push((
        OPENCORE_LICENSE_FILE.to_string(),
        OPENCORE_LICENSE.as_bytes().to_vec(),
    ));
    let image = efi_image::build_esp_image(OPENCORE_IMAGE_BYTES, "OPENCORE", &files)?;
    Ok((image, config))
}

/// Build the OpenCore boot disk at `output` from the release archive at `zip_path`, keeping the
/// machine identity of an image already at `output`, with the guest kext set in `kext_dir` when
/// given ([`crate::guest_kexts::read_set`]). The file is replaced atomically.
pub fn write_opencore_image(
    zip_path: &Path,
    output: &Path,
    hide_hypervisor: bool,
    kext_dir: Option<&Path>,
) -> Result<()> {
    let zip_bytes = std::fs::read(zip_path)
        .with_context(|| format!("failed to read {}", zip_path.display()))?;
    if sha256_hex(&zip_bytes) != OPENCORE_RELEASE_SHA256 {
        bail!(
            "{} does not match the pinned OpenCorePkg {OPENCORE_VERSION} release",
            zip_path.display()
        );
    }
    let identity = match MachineIdentity::from_image(output) {
        Some(id) => id,
        None => MachineIdentity::generate()?,
    };
    let kexts = match kext_dir {
        Some(d) => crate::guest_kexts::read_set(d)?,
        None => Vec::new(),
    };
    let (image, _) = build_opencore_image(&zip_bytes, &identity, hide_hypervisor, &kexts)?;
    let dir = output
        .parent()
        .context("OpenCore image path has no parent directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;
    let partial = output.with_extension(format!("img.{}.partial", std::process::id()));
    std::fs::write(&partial, &image)
        .with_context(|| format!("failed to write {}", partial.display()))?;
    std::fs::rename(&partial, output)
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&partial);
        })
        .with_context(|| format!("failed to move the OpenCore image to {}", output.display()))?;
    Ok(())
}

/// OpenCore `ScanPolicy` that offers HFS+ systems only (`OC_SCAN_FILE_SYSTEM_LOCK` |
/// `OC_SCAN_ALLOW_FS_HFS`).
const SCAN_HFS_ONLY: i64 = 0x0000_0201;

/// Write a copy of the boot disk `source` to `output` that starts Apple's recovery image even
/// when macOS is installed. The recovery image is HFS+ and an installed macOS is APFS, so with
/// this scan policy the recovery image is the only system OpenCore can find: no key has to be
/// held at the right moment.
pub fn write_recovery_boot_image(source: &Path, output: &Path) -> Result<()> {
    if !is_raw_disk_image(source) {
        bail!("{} is not a raw OpenCore image", source.display());
    }
    let mut image = std::fs::read(source).with_context(|| format!("failed to read {}", source.display()))?;
    let config = efi_image::read_esp_file(&mut image, CONFIG_PATH)?;
    let mut root = Value::from_reader(Cursor::new(&config))
        .context("invalid OpenCore config.plist")?
        .into_dictionary()
        .context("OpenCore config.plist is not a dictionary")?;
    dict(dict(&mut root, "Misc")?, "Security")?.insert("ScanPolicy".into(), i(SCAN_HFS_ONLY));
    let mut config = Vec::new();
    Value::Dictionary(root).to_writer_xml(&mut config)?;
    efi_image::replace_esp_file(&mut image, CONFIG_PATH, &config)?;
    if let Some(dir) = output.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(output, &image).with_context(|| format!("failed to write {}", output.display()))
}

/// Result of [`ensure_opencore_image`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCoreImageStatus {
    /// Image QEMU should boot (store it in `vm.opencore_image`).
    pub path: PathBuf,
    /// Whether this call built the image.
    pub built: bool,
}

/// Where a (re)built image for the configured `opencore_image` goes: the configured path when
/// it already names a raw image, otherwise [`default_opencore_image_path`] (a qcow2 path is
/// never overwritten with a raw image).
pub fn opencore_image_target(configured: &Path) -> PathBuf {
    if is_raw_disk_image(configured) {
        configured.to_path_buf()
    } else {
        default_opencore_image_path()
    }
}

/// Make sure a bootable OpenCore image exists. Nothing is built while `configured` exists
/// (unless `rebuild`); otherwise the image is built from the pinned OpenCorePkg release,
/// downloaded into `cache_dir` on first use. `hide_hypervisor`: `vm.hide_hypervisor`.
/// `kext_dir`: reims-vgpu's guest kext set, loaded when given.
pub async fn ensure_opencore_image(
    configured: &Path,
    cache_dir: &Path,
    rebuild: bool,
    hide_hypervisor: bool,
    kext_dir: Option<PathBuf>,
) -> Result<OpenCoreImageStatus> {
    if !rebuild && configured.is_file() {
        return Ok(OpenCoreImageStatus {
            path: configured.to_path_buf(),
            built: false,
        });
    }
    let target = opencore_image_target(configured);
    if !rebuild && target.is_file() {
        return Ok(OpenCoreImageStatus {
            path: target,
            built: false,
        });
    }
    let zip_path = ensure_release_zip(cache_dir).await?;
    let out = target.clone();
    tokio::task::spawn_blocking(move || {
        write_opencore_image(&zip_path, &out, hide_hypervisor, kext_dir.as_deref())
    })
        .await??;
    Ok(OpenCoreImageStatus {
        path: target,
        built: true,
    })
}

/// Generate the `config.plist` Orchard would put into a new image (identity taken from the
/// existing raw image at `existing_image` when there is one). Downloads the release on first use.
pub async fn render_config_plist(
    existing_image: &Path,
    cache_dir: &Path,
    hide_hypervisor: bool,
) -> Result<Vec<u8>> {
    let zip_path = ensure_release_zip(cache_dir).await?;
    let zip_bytes = std::fs::read(&zip_path)?;
    let payload = extract_payload(&zip_bytes)?;
    let identity = match MachineIdentity::from_image(existing_image) {
        Some(id) => id,
        None => MachineIdentity::generate()?,
    };
    generate_opencore_config_plist_opts(&payload.sample_plist, &identity, false, hide_hypervisor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const FAKE_SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Booter</key>
  <dict>
    <key>Quirks</key>
    <dict>
      <key>SetupVirtualMap</key><true/>
      <key>FixupAppleEfiImages</key><true/>
      <key>ProvideMaxSlide</key><integer>0</integer>
    </dict>
  </dict>
  <key>Kernel</key>
  <dict>
    <key>Add</key><array><dict><key>BundlePath</key><string>Lilu.kext</string></dict></array>
    <key>Quirks</key><dict><key>XhciPortLimit</key><true/><key>SetApfsTrimTimeout</key><integer>-1</integer></dict>
  </dict>
  <key>Misc</key>
  <dict>
    <key>Security</key><dict><key>Vault</key><string>Secure</string></dict>
  </dict>
  <key>NVRAM</key>
  <dict>
    <key>Add</key>
    <dict>
      <key>7C436110-AB2A-4BBB-A880-FE41995C9F82</key>
      <dict><key>boot-args</key><string>-v keepsyms=1</string></dict>
    </dict>
  </dict>
  <key>PlatformInfo</key>
  <dict>
    <key>Generic</key>
    <dict>
      <key>MLB</key><string>M0000000000000001</string>
      <key>SystemSerialNumber</key><string>W00000000001</string>
    </dict>
  </dict>
  <key>UEFI</key>
  <dict>
    <key>Quirks</key><dict><key>TscSyncTimeout</key><integer>5</integer><key>EnableVmx</key><true/></dict>
  </dict>
</dict>
</plist>
"#;

    fn fake_release_zip() -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let mut add = |name: &str, data: &[u8]| {
            w.start_file(name, opts).unwrap();
            w.write_all(data).unwrap();
        };
        add("X64/EFI/BOOT/BOOTx64.efi", b"bootx64");
        add("X64/EFI/OC/OpenCore.efi", b"opencore");
        for dir in ["BOOT", "OC"] {
            add(&format!("X64/EFI/{dir}/.contentFlavour"), b"OpenCore");
            add(&format!("X64/EFI/{dir}/.contentVisibility"), b"Disabled");
        }
        for d in DRIVERS {
            add(&format!("X64/EFI/OC/Drivers/{d}"), d.as_bytes());
        }
        add("X64/EFI/OC/Drivers/OpenCanopy.efi", b"unused");
        add("Docs/AcpiSamples/Binaries/SSDT-EC-USBX.aml", b"ssdt");
        add(SAMPLE_PLIST, FAKE_SAMPLE.as_bytes());
        w.finish().unwrap().into_inner()
    }

    fn get<'a>(v: &'a Value, path: &[&str]) -> &'a Value {
        path.iter().fold(v, |v, k| {
            v.as_dictionary()
                .and_then(|d| d.get(k))
                .unwrap_or_else(|| panic!("missing {k}"))
        })
    }

    fn bundles(v: &Value) -> Vec<String> {
        get(v, &["Kernel", "Add"])
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                e.as_dictionary().unwrap().get("BundlePath").unwrap().as_string().unwrap().to_string()
            })
            .collect()
    }

    #[test]
    fn macos27_flag_is_off_by_default() {
        let id = MachineIdentity::generate().unwrap();
        let plain = generate_opencore_config_plist(FAKE_SAMPLE.as_bytes(), &id).unwrap();
        let off = generate_opencore_config_plist_with(FAKE_SAMPLE.as_bytes(), &id, false).unwrap();
        assert_eq!(plain, off);
        let v = Value::from_reader(Cursor::new(&plain)).unwrap();
        assert!(get(&v, &["Misc", "Boot"]).as_dictionary().unwrap().get("InstanceIdentifier").is_none());
    }

    #[test]
    fn hide_hypervisor_can_be_turned_off() {
        let id = MachineIdentity::generate().unwrap();
        let patches = |hide: bool| {
            let xml = generate_opencore_config_plist_opts(FAKE_SAMPLE.as_bytes(), &id, false, hide).unwrap();
            let v = Value::from_reader(Cursor::new(xml)).unwrap();
            get(&v, &["Kernel", "Patch"]).as_array().unwrap().len()
        };
        assert_eq!(patches(true), 2);
        assert_eq!(patches(false), 0);
    }

    #[test]
    fn macos27_flag_applies_the_boot_changes() {
        let id = MachineIdentity::generate().unwrap();
        let xml = generate_opencore_config_plist_with(FAKE_SAMPLE.as_bytes(), &id, true).unwrap();
        let v = Value::from_reader(Cursor::new(&xml)).unwrap();
        assert_eq!(
            bundles(&v),
            [
                "AppleGraphicsDeviceControl.kext",
                "IOAcceleratorFamily2.kext",
                "AppleGPUWrangler.kext"
            ]
        );
        let first = get(&v, &["Kernel", "Add"]).as_array().unwrap()[0].clone();
        assert_eq!(get(&first, &["MinKernel"]), &s("27.0.0"));
        assert_eq!(get(&first, &["Arch"]), &s("x86_64"));
        assert_eq!(
            get(&first, &["ExecutablePath"]),
            &s("Contents/MacOS/AppleGraphicsDeviceControl")
        );
        assert_eq!(
            get(&v, &["NVRAM", "Add", APPLE_NVRAM_GUID, "boot-args"]),
            &s("keepsyms=1 tlbto_us=0 vti=9 a2x_hangwd=0")
        );
        assert_eq!(get(&v, &["Misc", "Boot", "ShowPicker"]), &b(false));
        assert_eq!(get(&v, &["Misc", "Boot", "InstanceIdentifier"]), &s("ORCHARD27"));
    }

    #[test]
    fn macos27_changes_fit_a_liberator_staged_config_and_are_idempotent() {
        let kext = |name: &str, max: &str| {
            entry(&[
                ("BundlePath", s(name)),
                ("Enabled", b(true)),
                ("MaxKernel", s(max)),
            ])
        };
        let mut root = Dictionary::new();
        dict(&mut root, "Kernel").unwrap().insert(
            "Add".into(),
            Value::Array(vec![
                kext("Lilu.kext", ""),
                kext("NVRM.kext", ""),
                kext("Graft.kext", "26.99.99"),
                kext("ReimsGraphics.kext", "26.99.99"),
                kext("RgfxGate.kext", "26.99.99"),
            ]),
        );
        dict(dict(dict(&mut root, "NVRAM").unwrap(), "Add").unwrap(), APPLE_NVRAM_GUID)
            .unwrap()
            .insert("boot-args".into(), s("-v a2x_hangwd=0 a2x_conlive=1 pci_log=0x1 pci_log_mode=2 keepsyms=1"));
        apply_macos27_boot_config(&mut root).unwrap();
        let once = Value::Dictionary(root.clone());
        apply_macos27_boot_config(&mut root).unwrap();
        let v = Value::Dictionary(root);
        assert_eq!(v, once);
        assert_eq!(bundles(&v)[..3], MACOS27_KDK_KEXTS.map(|k| format!("{k}.kext")));
        let add = get(&v, &["Kernel", "Add"]).as_array().unwrap();
        let find = |name: &str| add.iter().find(|e| get(e, &["BundlePath"]) == &s(name)).unwrap();
        assert_eq!(get(find("NVRM.kext"), &["Enabled"]), &b(false));
        assert_eq!(get(find("Lilu.kext"), &["Enabled"]), &b(true));
        for k in REIMS_VGPU_KEXTS {
            assert_eq!(get(find(k), &["MaxKernel"]), &s("99.99.99"));
        }
        // Already present: not appended twice. Verbose switches are gone.
        assert_eq!(
            get(&v, &["NVRAM", "Add", APPLE_NVRAM_GUID, "boot-args"]),
            &s("a2x_hangwd=0 keepsyms=1")
        );
        let patches = get(&v, &["Kernel", "Patch"]).as_array().unwrap();
        assert_eq!(patches.len(), 2);
        // The guest script writes the same bytes as base64.
        let script = include_str!("../../../scripts/macos27/orchard27-build.sh");
        for p in patches {
            use base64::Engine as _;
            let b64 = |k: &str| base64::engine::general_purpose::STANDARD.encode(get(p, &[k]).as_data().unwrap());
            assert!(script.contains(&format!("|{}|{}\"", b64("Find"), b64("Replace"))));
            assert_eq!(get(p, &["MinKernel"]), &s("27.0.0"));
        }
    }

    #[test]
    fn macos27_sip_value_is_0xa03_little_endian() {
        let mut root = Dictionary::new();
        apply_macos27_sip(&mut root).unwrap();
        let v = Value::Dictionary(root);
        assert_eq!(
            get(&v, &["NVRAM", "Add", APPLE_NVRAM_GUID, "csr-active-config"]),
            &data(&[0x03, 0x0A, 0x00, 0x00])
        );
        // The guest script writes the same bytes as base64 "AwoAAA==".
        assert_eq!(u32::from_le_bytes(MACOS27_CSR_ACTIVE_CONFIG), 0x0A03);
    }

    #[test]
    fn config_sets_orchard_values() {
        let id = MachineIdentity::generate().unwrap();
        let xml = generate_opencore_config_plist(FAKE_SAMPLE.as_bytes(), &id).unwrap();
        let v = Value::from_reader(Cursor::new(&xml)).unwrap();

        let bq = ["Booter", "Quirks"];
        assert_eq!(get(&v, &[bq[0], bq[1], "SetupVirtualMap"]), &b(false));
        assert_eq!(get(&v, &[bq[0], bq[1], "FixupAppleEfiImages"]), &b(false));
        assert_eq!(get(&v, &[bq[0], bq[1], "AvoidRuntimeDefrag"]), &b(true));
        assert_eq!(get(&v, &[bq[0], bq[1], "ResizeAppleGpuBars"]), &i(-1));
        assert_eq!(get(&v, &["Kernel", "Add"]), &Value::Array(vec![]));
        assert_eq!(get(&v, &["Kernel", "Quirks", "XhciPortLimit"]), &b(false));
        let patches = get(&v, &["Kernel", "Patch"]).as_array().unwrap();
        assert_eq!(patches.len(), 2);
        let field = |n: usize, k: &str| patches[n].as_dictionary().unwrap()[k].clone();
        for n in 0..2 {
            let (find, replace) = (field(n, "Find"), field(n, "Replace"));
            let (find, replace) = (find.as_data().unwrap(), replace.as_data().unwrap());
            assert_eq!(find.len(), replace.len(), "a kernel patch must keep the length");
            assert_eq!(field(n, "Identifier"), s("kernel"));
            assert_eq!(field(n, "Enabled"), b(true));
        }
        assert_eq!(
            field(0, "Replace").as_data().unwrap(),
            &b"hibernatehidready\0hv_vmm_present\0"[..]
        );
        assert_eq!(
            field(1, "Find").as_data().unwrap(),
            &b"boot session UUID\0hv_vmm_present\0"[..]
        );
        assert_eq!(
            get(&v, &["Kernel", "Quirks", "ProvideCurrentCpuInfo"]),
            &b(true)
        );
        assert_eq!(get(&v, &["Kernel", "Quirks", "SetApfsTrimTimeout"]), &i(0));
        assert_eq!(
            get(&v, &["Kernel", "Emulate", "Cpuid1Data"]),
            &data(&[0x54, 0x06, 0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
        );
        assert_eq!(
            get(&v, &["Kernel", "Emulate", "Cpuid1Mask"]),
            &data(&[0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
        );
        assert_eq!(get(&v, &["Misc", "Security", "Vault"]), &s("Optional"));
        assert_eq!(
            get(&v, &["Misc", "Security", "SecureBootModel"]),
            &s("Disabled")
        );
        assert_eq!(get(&v, &["Misc", "Security", "ScanPolicy"]), &i(0));
        assert_eq!(get(&v, &["Misc", "Boot", "ShowPicker"]), &b(false));
        assert_eq!(
            get(&v, &["Misc", "Debug", "DisplayLevel"]),
            &i(2_147_483_650)
        );
        let nv = ["NVRAM", "Add", APPLE_NVRAM_GUID];
        assert_eq!(
            get(&v, &[nv[0], nv[1], nv[2], "boot-args"]),
            &s("keepsyms=1 tlbto_us=0 vti=9")
        );
        assert_eq!(
            get(&v, &[nv[0], nv[1], nv[2], "csr-active-config"]),
            &data(&[0, 0, 0, 0])
        );
        let deleted = get(&v, &["NVRAM", "Delete", APPLE_NVRAM_GUID])
            .as_array()
            .unwrap();
        assert!(deleted.contains(&s("boot-args")) && deleted.contains(&s("csr-active-config")));
        let g = ["PlatformInfo", "Generic"];
        assert_eq!(get(&v, &[g[0], g[1], "SystemProductName"]), &s("iMac20,1"));
        assert_eq!(get(&v, &[g[0], g[1], "SystemSerialNumber"]), &s(&id.serial));
        assert_eq!(get(&v, &[g[0], g[1], "MLB"]), &s(&id.mlb));
        assert!(mac_serial::is_usable(&id.serial, &id.mlb), "{id:?}");
        assert_eq!(id.rom[0] & 1, 0, "ROM must be a unicast MAC");
        assert_eq!(
            get(&v, &["DeviceProperties", "Add", NIC_DEVICE_PATH, "built-in"]),
            &data(&[1])
        );
        assert_eq!(MachineIdentity::from_config_plist(&xml), Some(id));
        let drivers = get(&v, &["UEFI", "Drivers"]).as_array().unwrap();
        let paths: Vec<&str> = drivers
            .iter()
            .map(|d| {
                d.as_dictionary()
                    .unwrap()
                    .get("Path")
                    .unwrap()
                    .as_string()
                    .unwrap()
            })
            .collect();
        assert_eq!(paths, DRIVERS);
        assert_eq!(get(&v, &["UEFI", "Quirks", "TscSyncTimeout"]), &i(0));
        assert_eq!(get(&v, &["UEFI", "Quirks", "EnableVmx"]), &b(false));
        assert_eq!(get(&v, &["UEFI", "Quirks", "ResizeGpuBars"]), &i(-1));
        assert_eq!(
            get(&v, &["UEFI", "ProtocolOverrides", "FirmwareVolume"]),
            &b(true)
        );
        let acpi = get(&v, &["ACPI", "Add"]).as_array().unwrap();
        assert_eq!(acpi.len(), 1);
        assert_eq!(
            acpi[0].as_dictionary().unwrap().get("Path"),
            Some(&s(ACPI_TABLE))
        );
    }

    #[test]
    fn placeholder_serial_is_replaced_and_uuid_rom_kept() {
        let mut id = MachineIdentity::generate().unwrap();
        id.serial = mac_serial::SAMPLE_SERIAL.into();
        id.mlb = mac_serial::SAMPLE_MLB.into();
        let xml = generate_opencore_config_plist(FAKE_SAMPLE.as_bytes(), &id).unwrap();
        let read = MachineIdentity::from_config_plist(&xml).unwrap();
        assert_eq!((&read.system_uuid, read.rom), (&id.system_uuid, id.rom));
        assert!(mac_serial::is_usable(&read.serial, &read.mlb), "{read:?}");
        // A real pair survives a rebuild.
        let again = generate_opencore_config_plist(FAKE_SAMPLE.as_bytes(), &read).unwrap();
        assert_eq!(MachineIdentity::from_config_plist(&again), Some(read));
    }

    #[test]
    fn builds_image_from_release_zip() {
        let zip = fake_release_zip();
        let id = MachineIdentity::generate().unwrap();
        let (mut img, config) = build_opencore_image(&zip, &id, true, &[]).unwrap();
        assert_eq!(img.len() as u64, OPENCORE_IMAGE_BYTES);
        let read = |img: &mut Vec<u8>, p: &str| efi_image::read_esp_file(img, p).unwrap();
        assert_eq!(read(&mut img, "EFI/BOOT/BOOTx64.efi"), b"bootx64");
        // Hides OpenCore's own entry, so it boots macOS instead of itself.
        assert_eq!(read(&mut img, "EFI/BOOT/.contentVisibility"), b"Disabled");
        assert_eq!(read(&mut img, "EFI/OC/.contentVisibility"), b"Disabled");
        assert_eq!(read(&mut img, "EFI/OC/OpenCore.efi"), b"opencore");
        for d in DRIVERS {
            assert_eq!(read(&mut img, &format!("EFI/OC/Drivers/{d}")), d.as_bytes());
        }
        assert!(efi_image::read_esp_file(&mut img, "EFI/OC/Drivers/OpenCanopy.efi").is_err());
        assert_eq!(read(&mut img, "EFI/OC/ACPI/SSDT-EC-USBX.aml"), b"ssdt");
        assert_eq!(read(&mut img, CONFIG_PATH), config);
        assert_eq!(
            read(&mut img, OPENCORE_LICENSE_FILE),
            OPENCORE_LICENSE.as_bytes()
        );
    }

    #[test]
    fn loads_reims_guest_kexts_into_the_image() {
        let dir = crate::guest_kexts::tests::fake_set("oc");
        let kexts = crate::guest_kexts::read_set(&dir).unwrap();
        let id = MachineIdentity::generate().unwrap();
        let (mut img, config) = build_opencore_image(&fake_release_zip(), &id, true, &kexts).unwrap();
        assert_eq!(
            efi_image::read_esp_file(&mut img, "EFI/OC/Kexts/Graft.kext/Contents/MacOS/Graft").unwrap(),
            b"fake kext binary"
        );
        let v = Value::from_reader_xml(&config[..]).unwrap();
        let add = get(&v, &["Kernel", "Add"]).as_array().unwrap();
        assert_eq!(add.len(), 1);
        let e = add[0].as_dictionary().unwrap();
        assert_eq!(e.get("BundlePath").and_then(Value::as_string), Some("Graft.kext"));
        assert_eq!(e.get("Enabled"), Some(&Value::Boolean(true)));
        assert_eq!(
            get(&v, &["NVRAM", "Add", APPLE_NVRAM_GUID, "boot-args"]),
            &s("keepsyms=1 tlbto_us=0 vti=9 clump_size=16")
        );
        // The identity is the same as without kexts.
        assert_eq!(MachineIdentity::from_config_plist(&config), Some(id));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recovery_boot_image_offers_hfs_only_and_changes_nothing_else() {
        let zip = fake_release_zip();
        let id = MachineIdentity::generate().unwrap();
        let (image, config) = build_opencore_image(&zip, &id, true, &[]).unwrap();
        let dir = std::env::temp_dir().join(format!("wsm-oc-recovery-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (source, output) = (dir.join("OpenCore.img"), dir.join("setup").join("recovery.img"));
        std::fs::write(&source, &image).unwrap();
        write_recovery_boot_image(&source, &output).unwrap();
        assert_eq!(std::fs::read(&source).unwrap(), image, "the usual boot disk is untouched");
        let mut made = std::fs::read(&output).unwrap();
        assert_eq!(made.len(), image.len());
        let changed = efi_image::read_esp_file(&mut made, CONFIG_PATH).unwrap();
        let mut want = Value::from_reader(Cursor::new(&config)).unwrap();
        let security = want.as_dictionary_mut().unwrap().get_mut("Misc").unwrap();
        let security = security.as_dictionary_mut().unwrap().get_mut("Security").unwrap();
        security.as_dictionary_mut().unwrap().insert("ScanPolicy".into(), i(513));
        assert_eq!(Value::from_reader(Cursor::new(&changed)).unwrap(), want);
        assert!(write_recovery_boot_image(&dir.join("missing.img"), &output).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_archive_missing_files() {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        w.start_file(
            "Docs/Sample.plist",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        w.write_all(FAKE_SAMPLE.as_bytes()).unwrap();
        let zip = w.finish().unwrap().into_inner();
        let err = extract_payload(&zip).unwrap_err().to_string();
        assert!(err.contains("BOOTx64.efi"), "{err}");
    }

    #[test]
    fn rebuild_keeps_identity_and_refuses_unpinned_zip() {
        let dir = std::env::temp_dir().join(format!("wsm-oc-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join(OPENCORE_RELEASE_FILE);
        std::fs::write(&zip_path, fake_release_zip()).unwrap();
        let out = dir.join("OpenCore.img");
        let err = write_opencore_image(&zip_path, &out, true, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("does not match"), "{err}");
        assert!(!out.exists());

        // An image built earlier keeps its SMBIOS identity across a rebuild.
        let id = MachineIdentity::generate().unwrap();
        let (img, _) = build_opencore_image(&fake_release_zip(), &id, true, &[]).unwrap();
        std::fs::write(&out, img).unwrap();
        assert_eq!(MachineIdentity::from_image(&out), Some(id));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn picks_raw_target_for_rebuilds() {
        assert!(is_raw_disk_image(Path::new("x/OpenCore.img")));
        assert!(is_raw_disk_image(Path::new("x/OpenCore.RAW")));
        assert!(!is_raw_disk_image(Path::new("x/OpenCore.qcow2")));
        let custom = PathBuf::from("inst").join("OpenCore.img");
        assert_eq!(opencore_image_target(&custom), custom);
        assert_eq!(
            opencore_image_target(Path::new("fw/OpenCore.qcow2")),
            default_opencore_image_path()
        );
    }

    /// Development check against the real release: set `WSM_OC_ZIP` to the downloaded
    /// OpenCorePkg zip and `WSM_OC_OUT` to an output directory, then run with `--ignored`.
    /// Writes `OpenCore.img` and `config.plist` there for `ocvalidate` and `7z l`.
    #[test]
    #[ignore = "needs the real OpenCorePkg release zip (WSM_OC_ZIP, WSM_OC_OUT)"]
    fn build_from_real_release() {
        let zip = PathBuf::from(std::env::var("WSM_OC_ZIP").unwrap());
        let out_dir = PathBuf::from(std::env::var("WSM_OC_OUT").unwrap());
        std::fs::create_dir_all(&out_dir).unwrap();
        let out = out_dir.join("OpenCore.img");
        write_opencore_image(&zip, &out, true, None).unwrap();
        let mut img = std::fs::read(&out).unwrap();
        let config = efi_image::read_esp_file(&mut img, CONFIG_PATH).unwrap();
        std::fs::write(out_dir.join("config.plist"), config).unwrap();
    }
}
