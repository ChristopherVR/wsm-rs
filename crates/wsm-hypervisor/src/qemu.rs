use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use wsm_core::gpu_fallback::GraphicsChoice;
use wsm_core::{DiskBus, GpuBackendKind, HostOs, HypervisorKind, NetworkMode, WsmConfig};


/// Complete specification of a QEMU invocation ready to spawn or inspect.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QemuCommandSpec {
    pub binary: PathBuf,
    pub args: Vec<String>,
    pub hypervisor: HypervisorKind,
    pub host_os: HostOs,
}

impl QemuCommandSpec {
    pub fn to_command_line(&self) -> String {
        let mut parts = Vec::with_capacity(self.args.len() + 1);
        parts.push(self.binary.display().to_string());
        for arg in &self.args {
            // Never print the user's Apple SMC key (vm-cmd output gets pasted into bug reports).
            let masked;
            let arg = if let Some(i) = arg.find(",osk=") {
                masked = format!("{},osk=<apple-smc-key>", &arg[..i]);
                &masked
            } else {
                arg
            };
            if arg.contains(' ') {
                parts.push(format!("\"{arg}\""));
            } else {
                parts.push(arg.clone());
            }
        }
        parts.join(" ")
    }
}

/// Whether Mac apps need more pixels than macOS draws at 1x to look sharp on this PC.
fn wants_retina(ui_scale: &str) -> bool {
    ui_scale.trim().parse().unwrap_or_else(|_| host_scale_percent()) > 100
}

/// The largest Windows display scale among the connected monitors.
#[cfg(windows)]
fn host_scale_percent() -> u32 {
    use windows::Win32::Foundation::{LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
        SetThreadDpiAwarenessContext,
    };
    unsafe extern "system" fn largest(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> windows::core::BOOL {
        let (mut x, mut y) = (0, 0);
        if unsafe { GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y) }.is_ok() {
            let dpi = unsafe { &mut *(out.0 as *mut u32) };
            *dpi = (*dpi).max(x);
        }
        true.into()
    }
    let mut dpi = 96u32;
    unsafe {
        let before = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = EnumDisplayMonitors(None, None, Some(largest), LPARAM(&raw mut dpi as isize));
        SetThreadDpiAwarenessContext(before);
    }
    dpi * 100 / 96
}

#[cfg(not(windows))]
fn host_scale_percent() -> u32 {
    100
}

fn parse_size(text: &str) -> Option<(u32, u32)> {
    let (w, h) = text.trim().split_once('x')?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

/// Whether macOS can use a screen of this size (the same limits as WSM PR #330).
fn usable_size(&(w, h): &(u32, u32)) -> bool {
    (1024..=7680).contains(&w) && (720..=4320).contains(&h)
}

/// The size of the PC's main screen in pixels.
#[cfg(windows)]
fn host_resolution() -> Option<(u32, u32)> {
    use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    // SAFETY: `mode` is a valid buffer with its size set. No name means the main screen.
    unsafe { EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut mode) }
        .as_bool()
        .then_some((mode.dmPelsWidth, mode.dmPelsHeight))
}

/// The preferred mode of the first connected screen.
#[cfg(not(windows))]
fn host_resolution() -> Option<(u32, u32)> {
    let mut screens: Vec<_> =
        std::fs::read_dir("/sys/class/drm").ok()?.filter_map(|e| Some(e.ok()?.path())).collect();
    screens.sort();
    screens.iter().find_map(|s| {
        let status = std::fs::read_to_string(s.join("status")).ok()?;
        let modes = std::fs::read_to_string(s.join("modes")).ok()?;
        if status.trim() == "connected" { parse_size(modes.lines().next()?) } else { None }
    })
}

/// The virtual display in pixels. `retina` doubles it, up to 4K: macOS then draws everything at
/// the same size with twice the detail.
fn guest_resolution(configured: &str, retina: bool) -> String {
    let native = configured.trim().eq_ignore_ascii_case("native");
    let (w, h) = if native { host_resolution().filter(usable_size) } else { parse_size(configured) }
        .unwrap_or((1920, 1080));
    let by = if retina && w == 1920 && h * 2 <= 2160 { 2 } else { 1 };
    format!("{}x{}", w * by, h * by)
}

/// Build a high-performance, multi-threaded QEMU command line tailored for macOS on
/// Windows (WSL2 KVM or WHPX) or Linux (KVM).
pub fn build_macos_qemu_command(
    config: &WsmConfig,
    host_os: HostOs,
    hypervisor: HypervisorKind,
) -> QemuCommandSpec {
    build_macos_qemu_command_with_display(config, host_os, hypervisor, false)
}

/// Convert a Windows path to the path QEMU sees inside WSL2: `C:\Users\...` becomes
/// `/mnt/c/Users/...`, and a file inside Orchard's WSL distribution (`\\wsl.localhost\Orchard\...`)
/// its Linux path.
pub fn windows_path_to_wsl(path: &std::path::Path) -> String {
    wsm_core::wsl::linux_path(path)
}

/// The graphics `config` asks for without probing the host: basic for `[gpu] backend =
/// "basic"`, else reims-vgpu (used only when it is installed). The daemon refines this with the
/// GPU check and the recorded fallback (see `wsm_core::gpu_fallback::choose_graphics`).
pub fn configured_graphics(config: &WsmConfig) -> GraphicsChoice {
    if config.gpu.backend == GpuBackendKind::Basic {
        GraphicsChoice::Basic
    } else {
        GraphicsChoice::Reims
    }
}

/// Whether this host runs reims-vgpu's QEMU for `config` (its ROM is installed and the VM does
/// not run inside WSL2).
pub fn reims_runtime_installed(config: &WsmConfig, hypervisor: HypervisorKind) -> bool {
    hypervisor != HypervisorKind::WslKvm
        && config.vm.reims_rom.as_ref().is_some_and(|p| p.is_file())
}

pub fn build_macos_qemu_command_with_display(
    config: &WsmConfig,
    host_os: HostOs,
    hypervisor: HypervisorKind,
    gui: bool,
) -> QemuCommandSpec {
    build_macos_qemu_command_with_graphics(
        config,
        host_os,
        hypervisor,
        gui,
        configured_graphics(config),
    )
}

/// Build the QEMU command with an explicit graphics choice. With reims-vgpu installed and
/// [`GraphicsChoice::Basic`], the VM keeps reims-vgpu's machine layout (its QEMU is the one
/// that boots macOS on WHPX) but draws through VMware SVGA instead of the host GPU.
pub fn build_macos_qemu_command_with_graphics(
    config: &WsmConfig,
    host_os: HostOs,
    hypervisor: HypervisorKind,
    gui: bool,
    graphics: GraphicsChoice,
) -> QemuCommandSpec {
    let is_wsl_kvm = hypervisor == HypervisorKind::WslKvm;
    let reims_rom = if !is_wsl_kvm {
        config.vm.reims_rom.clone().filter(|p| p.is_file())
    } else {
        None
    };
    let use_reims_vgpu = reims_rom.is_some();
    // The reims-graphics-pci device itself (GPU acceleration), only when chosen.
    let reims_gfx_rom = reims_rom.as_ref().filter(|_| graphics == GraphicsChoice::Reims);
    let vnc_display = config.daemon.vnc_port().saturating_sub(5900);
    let fmt_path = |p: &std::path::Path| -> String {
        if is_wsl_kvm {
            windows_path_to_wsl(p)
        } else {
            wsm_core::qemu_path(p).display().to_string()
        }
    };

    let binary = if is_wsl_kvm {
        PathBuf::from("qemu-system-x86_64")
    } else {
        config.vm.qemu_binary.clone().unwrap_or_else(|| {
            if host_os == HostOs::Windows {
                PathBuf::from("qemu-system-x86_64.exe")
            } else {
                PathBuf::from("qemu-system-x86_64")
            }
        })
    };

    let mut args = Vec::with_capacity(96);

    // 1. Machine & Hypervisor Acceleration
    // macOS wants an even core count; honor the configured value instead of rounding up to a
    // power of two (which used to turn 6 vCPUs into 8, more than a 6-core host has).
    let vcpus = even_vcpus(config.vm.vcpus);
    if use_reims_vgpu {
        let machine = match host_os {
            HostOs::Linux => "q35,sata=off,memory-backend=ram,dump-guest-core=off,max-ram-below-4g=1G",
            _ => "q35,sata=off,memory-backend=ram,max-ram-below-4g=1G",
        };
        let ram_backend = if host_os == HostOs::Linux {
            // QEMU fills the RAM before the first vCPU runs, so every CPU of the host can help.
            // It lowers a number that is too high by itself.
            let threads = std::thread::available_parallelism().map_or(vcpus as usize, |n| n.get());
            format!(
                "memory-backend-memfd,id=ram,size={}M,share=on,prealloc=on,prealloc-threads={threads}",
                config.vm.memory_mb
            )
        } else {
            format!("memory-backend-ram,id=ram,size={}M,share=on", config.vm.memory_mb)
        };
        let accel = match hypervisor {
            HypervisorKind::Whpx => "whpx",
            HypervisorKind::Kvm => "kvm",
            HypervisorKind::Hvf => "hvf",
            _ => "tcg,thread=multi",
        };
        args.extend([
            "-name".into(),
            config.vm.name.clone(),
            "-machine".into(),
            machine.into(),
            "-object".into(),
            ram_backend,
            "-accel".into(),
            accel.into(),
            "-m".into(),
            format!("{}M", config.vm.memory_mb),
            "-cpu".into(),
            "Skylake-Client-noTSX-IBRS,kvm=on,vendor=GenuineIntel,+invtsc,vmware-cpuid-freq=on,+ssse3,+sse4.2,+popcnt,+avx,+avx2,+aes,+xsave,+xsaveopt,+fma,+bmi1,+bmi2,+f16c,+movbe".into(),
            "-smp".into(),
            format!("{vcpus},sockets=1,cores={vcpus},threads=1"),
            "-global".into(),
            "ICH9-LPC.acpi-pci-hotplug-with-bridge-support=off".into(),
            "-global".into(),
            "ICH9-LPC.disable_s3=1".into(),
            "-device".into(),
            "pcie-root-port,bus=pcie.0,addr=0x1,slot=1,speed=16,width=32".into(),
        ]);
    } else {
        let accel_arg = match hypervisor {
            HypervisorKind::Whpx => "whpx,kernel-irqchip=off",
            HypervisorKind::Kvm | HypervisorKind::WslKvm => "kvm",
            HypervisorKind::Hvf => "hvf",
            HypervisorKind::None => "tcg,thread=multi",
        };

        args.extend([
            "-name".into(),
            format!("{},process=wsm-vm", config.vm.name),
            "-machine".into(),
            format!("q35,accel={accel_arg},usb=on,vmport=off"),
        ]);

        // 2. CPU Topology & Apple-compatible CPUID flags
        let cpu_flags = match hypervisor {
            HypervisorKind::Kvm | HypervisorKind::WslKvm => {
                "Haswell-noTSX,kvm=on,vendor=GenuineIntel,+invtsc,vmware-cpuid-freq=on,+ssse3,+sse4.2,+popcnt,+avx,+avx2,+aes,+xsave,+xsaveopt,+fma,+bmi1,+bmi2,+f16c,+movbe"
            }
            HypervisorKind::Whpx => {
                "Haswell-noTSX,vendor=GenuineIntel,vmware-cpuid-freq=on,+ssse3,+sse4.2,+popcnt,+avx,+avx2,+aes,+xsave,+xsaveopt,+fma,+bmi1,+bmi2,+f16c,+movbe"
            }
            _ => "Penryn,vendor=GenuineIntel,+ssse3,+sse4.2,+popcnt,+aes",
        };

        args.extend([
            "-cpu".into(),
            cpu_flags.into(),
            "-smp".into(),
            format!("{vcpus},sockets=1,cores={vcpus},threads=1"),
            "-m".into(),
            format!("{}M", config.vm.memory_mb),
        ]);
    }

    // 3. No virtio-balloon device. macOS 26 has a driver for it (AppleVirtIOBalloon), untested
    // here. On Windows, unused RAM goes back without it (`crate::memory`).

    // 4. Apple SMC & UEFI (OVMF) + OpenCore Bootloader
    args.extend([
        "-device".into(),
        format!(
            "isa-applesmc,osk={}",
            wsm_core::smc_key::load_apple_smc_key()
                .unwrap_or_else(|_| wsm_core::smc_key::SMC_KEY_PLACEHOLDER.to_string())
        ),
        "-smbios".into(),
        "type=2".into(),
    ]);
    if use_reims_vgpu {
        args.extend([
            "-smbios".into(),
            "type=17,speed=2666,memory_type=26".into(),
        ]);
    }
    args.extend([
        "-drive".into(),
        format!(
            "if=pflash,format=raw,readonly=on,file={}",
            fmt_path(&config.vm.ovmf_code)
        ),
        "-drive".into(),
        format!(
            "if=pflash,format=raw,file={}",
            fmt_path(&config.vm.ovmf_vars)
        ),
    ]);

    // OpenCore EFI boot disk (explicit slot 0x2 in reims-vgpu mode avoids pcie-root-port at 0x1).
    // Images built by `wsm setup` are raw GPT disks (`OpenCore.img`); older installs keep qcow2.
    // The first-boot setup starts the recovery image through its own boot disk.
    let recovery_boot = wsm_core::setup_state::active_recovery_boot_image(&config.data_dir());
    let opencore_image = recovery_boot.as_ref().unwrap_or(&config.vm.opencore_image);
    let opencore_format = if opencore_image
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("img") || e.eq_ignore_ascii_case("raw"))
    {
        "raw"
    } else {
        "qcow2"
    };
    args.extend([
        "-device".into(),
        if use_reims_vgpu {
            "ich9-ahci,id=sata,addr=0x2".into()
        } else {
            "ich9-ahci,id=sata".into()
        },
        "-drive".into(),
        format!(
            "id=OpenCoreBoot,if=none,format={opencore_format},file={}",
            fmt_path(opencore_image)
        ),
        "-device".into(),
        "ide-hd,bus=sata.2,drive=OpenCoreBoot,bootindex=1".into(),
    ]);

    // Main macOS root volume attached on AHCI SATA with detect-zeroes + 32M L2 cache
    let hdd_bus = if use_reims_vgpu { "sata.3" } else { "sata.4" };
    // Installer / recovery media: attached only while macOS is not installed yet, so it can
    // never hijack OpenCore's automatic boot selection afterwards.
    let recovery_bus = if use_reims_vgpu { "sata.4" } else { "sata.3" };
    let media = select_install_media(config);
    // Apple's installer and `diskutil list internal` expect an internal disk, so VirtIO is for
    // the installed system.
    let virtio_disk = media.is_none() && config.vm.disk_bus == DiskBus::Virtio;
    if let Some(media) = media {
        let is_raw = media
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("img"));
        // An IDE hard disk cannot be read-only in QEMU ("Block node is read-only"), so the raw
        // image gets a throwaway write layer instead (`snapshot=on`): the file is never changed.
        let (format, device, protect) =
            if is_raw { ("raw", "ide-hd", "snapshot=on") } else { ("dmg", "ide-cd", "readonly=on") };
        args.extend([
            "-drive".into(),
            format!(
                "id=MacRecovery,if=none,format={format},{protect},file={}",
                fmt_path(&media)
            ),
            "-device".into(),
            format!("{device},bus={recovery_bus},drive=MacRecovery"),
        ]);
        // Apple's full installer, downloaded on the host by `wsm install-os`: a raw disk whose
        // bytes are the package. Recovery copies it to Macintosh HD instead of downloading macOS
        // through the VM's network. A throwaway write layer keeps the file unchanged.
        if let Some((pkg, _)) = wsm_core::setup_state::installer_link(&config.data_dir()) {
            args.extend(installer_disk_args(&fmt_path(&pkg)));
        }
    }

    // While Apple's installer writes tens of GiB, macOS's flushes (0.2 s each on a Windows
    // drive) are the slowest part, and only a power cut on the host could make them matter: the
    // install would start over. From the first-boot setup on, flushes reach the drive. So they do
    // when no `wsm install-os` is at work: after one that failed, or was closed 15 minutes ago,
    // the user may finish by hand and keep files there. A QEMU that runs at that moment stays as
    // it is until it stops.
    let installing = wsm_core::setup_state::setup_in_progress(&config.data_dir())
        && wsm_core::setup_state::install_media_wanted(&config.data_dir()) == Some(true);
    let cache = if installing { "unsafe" } else { "writeback" };
    let keeps_trimmed = use_reims_vgpu
        || match hypervisor {
            // Orchard's own distribution has a current QEMU. Any other is not asked.
            HypervisorKind::WslKvm => wsm_core::wsl::distro().as_deref() == Some(wsm_core::wsl::DISTRO),
            _ => host_os == HostOs::Linux && stock_qemu_keeps_trimmed(&binary),
        };
    let trim = trim_options(keeps_trimmed, crate::qcow2::version(&config.vm.disk_image));
    args.extend([
        "-drive".into(),
        format!(
            "id=MacHDD,if=none,format=qcow2,cache={cache},aio=threads,{trim},l2-cache-size=32M,file={}",
            fmt_path(&config.vm.disk_image)
        ),
    ]);
    // What macOS deletes leaves the image file again: macOS sends TRIM to any VirtIO disk that
    // takes it, but over SATA only to a disk that calls itself an Apple SSD.
    if virtio_disk {
        let mut device = String::from("virtio-blk-pci,drive=MacHDD");
        if use_reims_vgpu {
            device.push_str(",addr=0x8");
        }
        // Not for QEMU on Windows: there, the thread made some reads wait 1 to 15 ms instead of
        // 0.1 ms, and reading the same files took up to twice as long.
        if config.vm.enable_iothreads && (host_os == HostOs::Linux || is_wsl_kvm) {
            args.extend(["-object".into(), "iothread,id=iothread-disk0".into()]);
            device.push_str(",iothread=iothread-disk0");
        }
        if use_reims_vgpu && reads_ahead(&binary) {
            let list = fmt_path(&starts_list(&config.vm.disk_image)).replace(',', ",,");
            device.push_str(&format!(",read-ahead={list}"));
        }
        args.extend(["-device".into(), device]);
    } else {
        args.extend([
            "-device".into(),
            format!("ide-hd,bus={hdd_bus},drive=MacHDD,rotation_rate=1,model={SATA_DISK_MODEL}"),
        ]);
    }
    args.extend(work_disk_args(config, &fmt_path));

    // 5. Display / vGPU: reims-graphics-pci (Metal 3 -> Vulkan, 60 Hz) or vmware-svga fallback
    if let Some(rom) = reims_gfx_rom {
        let res = guest_resolution(
            &config.vm.display_resolution,
            host_os == HostOs::Windows && wants_retina(&config.compositor.ui_scale),
        );
        args.extend([
            "-vga".into(),
            "none".into(),
            "-device".into(),
            format!(
                "reims-graphics-pci,id=gfx,bus=pcie.0,addr=0x4,resolution={res},romfile={}",
                fmt_path(rom)
            ),
            "-display".into(),
            "none".into(),
            "-vnc".into(),
            format!("127.0.0.1:{vnc_display},display=gfx"),
        ]);
    } else if use_reims_vgpu {
        // Basic graphics on reims-vgpu's machine layout: VMware SVGA in the slot the vGPU uses.
        args.extend([
            "-vga".into(),
            "none".into(),
            "-device".into(),
            "vmware-svga,vgamem_mb=256,bus=pcie.0,addr=0x4".into(),
            "-display".into(),
            "none".into(),
            "-vnc".into(),
            format!("127.0.0.1:{vnc_display}"),
        ]);
    } else {
        args.extend([
            "-display".into(),
            "none".into(),
            "-vnc".into(),
            // Loopback only: the VNC server has no password. (In WSL2 mode WSL forwards
            // Windows localhost into the distro, so loopback still reaches the viewer.)
            format!("127.0.0.1:{vnc_display}"),
            "-device".into(),
            "vmware-svga,vgamem_mb=256".into(),
        ]);
    }
    let _ = gui;

    // 6. Native macOS VirtIO-Net (reims-vgpu) or vmxnet3 networking + Guest Agent & safaridriver port forwarding
    let net_queues = vcpus.min(8);
    let (_, agent_port) = split_host_port(&config.daemon.guest_agent_addr);
    let wd_port = config.daemon.webdriver_port;
    let host_bridge = if is_wsl_kvm {
        let exe = std::env::current_exe().unwrap_or_else(|_| "wsm.exe".into());
        wsm_core::wsl::guest_forwards(
            &exe,
            // The host-desktop port only gets a relay when macOS connects (`wsm host-desktop`).
            &[config.daemon.bridge_drops_port, config.daemon.bridge_webdav_port, config.daemon.host_desktop_port()],
        )
    } else {
        String::new()
    };
    let netdev = match config.vm.network_mode {
        NetworkMode::UserSlirp => format!(
            "user,id=net0,hostname=orchard,ipv6=off,hostfwd=tcp:127.0.0.1:{agent_port}-:47901,hostfwd=tcp:127.0.0.1:{wd_port}-:4444{host_bridge}"
        ),
        NetworkMode::Bridged => "bridge,id=net0,br=wsmbr0".to_string(),
        NetworkMode::VirtioVhost => {
            if host_os == HostOs::Linux {
                format!("tap,id=net0,vhost=on,queues={net_queues}")
            } else {
                format!(
                    "user,id=net0,hostname=orchard,ipv6=off,hostfwd=tcp:127.0.0.1:{agent_port}-:47901,hostfwd=tcp:127.0.0.1:{wd_port}-:4444{host_bridge}"
                )
            }
        }
    };
    // Without `mac=` every VM gets QEMU's 52:54:00:12:34:56.
    let mac = config
        .vm
        .mac_address
        .as_deref()
        .filter(|m| is_unicast_mac(m))
        .map_or_else(String::new, |m| format!(",mac={m}"));
    args.extend([
        "-netdev".into(),
        netdev,
        "-device".into(),
        if use_reims_vgpu {
            format!("virtio-net-pci,netdev=net0,addr=0x3{mac}")
        } else {
            // Same slot as the virtio-net card: OpenCore marks the device at this path built-in
            // (`NIC_DEVICE_PATH`), which iMessage and FaceTime require of en0.
            format!("vmxnet3,netdev=net0,addr=0x3{mac}")
        },
    ]);

    // 7. VirtIO-vsock on Linux (ultra-low-latency host<->guest channel without TCP stack overhead)
    if host_os == HostOs::Linux && hypervisor == HypervisorKind::Kvm {
        args.extend([
            "-device".into(),
            "vhost-vsock-pci,guest-cid=3".into(),
        ]);
    }

    // 8. USB xHCI controller for 1 ms keyboard & absolute tablet pointer injection. Seven USB 2
    // and seven USB 3 ports leave room for an iPhone or iPad next to keyboard, tablet,
    // Bluetooth and webcam (QEMU's default is four of each). No more than 15 in all: macOS
    // does not see a 16th.
    args.extend([
        "-device".into(),
        if use_reims_vgpu {
            "qemu-xhci,id=xhci,addr=0x5,conditional-intr-mapping=on,p2=7,p3=7".into()
        } else {
            "qemu-xhci,id=xhci,p2=7,p3=7".into()
        },
        "-device".into(),
        "usb-kbd,bus=xhci.0".into(),
        "-device".into(),
        "usb-tablet,bus=xhci.0".into(),
    ]);

    // 9. Low-Latency Audio Output & Microphone Input (VirtIO-Sound on reims-vgpu, ICH9 HDA fallback)
    let audio_enabled = config.audio.enabled && (config.devices.audio_output || config.devices.audio_input);
    if audio_enabled {
        let audiodev = if is_wsl_kvm {
            // macOS has no driver for these sound cards, so they never carry sound: Orchard Audio
            // relays it through orchard-agent and wsmd instead. Connecting them to WSLg's
            // PulseAudio only made QEMU fail to start whenever PulseAudio was not up yet (right
            // after WSL starts).
            "none,id=audio0"
        } else if host_os == HostOs::Windows {
            "dsound,id=audio0"
        } else if pipewire_answers() {
            "pipewire,id=audio0"
        } else {
            // QEMU exits at start when its PipeWire server is missing (ssh, containers, services).
            "none,id=audio0"
        };
        if use_reims_vgpu {
            args.extend([
                "-audiodev".into(),
                // macOS plays 32-bit float at 48 kHz. QEMU's default turns that into 16 bit at
                // 44.1 kHz, which cuts loud samples, and the host converts it again (after
                // reims-vgpu 131a1de79).
                format!("{audiodev},out.fixed-settings=off,in.fixed-settings=off"),
                "-device".into(),
                "virtio-sound-pci,id=audio,audiodev=audio0,addr=0x7,streams=1".into(),
            ]);
        } else {
            let hda_codec = if config.audio.enable_microphone && config.devices.audio_input {
                "hda-duplex,audiodev=audio0"
            } else {
                "hda-output,audiodev=audio0"
            };
            args.extend([
                "-audiodev".into(),
                audiodev.into(),
                "-device".into(),
                "ich9-intel-hda".into(),
                "-device".into(),
                hda_codec.into(),
            ]);
        }
    }

    // 9b. Host USB Hardware Passthrough (Bluetooth, Webcam, and custom USB devices via xHCI).
    // Each gets a stable `id` so wsmd can detach it at runtime (`device_del`). iPhones and iPads
    // are attached later over QMP by wsmd's auto-attach, not here.
    for id in crate::usb::boot_usb_ids(&config.devices) {
        args.extend(["-device".into(), crate::usb::boot_usb_host_device(id)]);
    }

    // 9c. Read-only setup stick (`wsm install-os` / `wsm repair`): carries the scripts, and for
    // the first-boot setup the account and orchard-agent, into macOS Recovery. External USB, so
    // the disk selection in Recovery (`diskutil list internal physical`) never sees it.
    let stick = wsm_core::setup_state::setup_stick_path(&config.data_dir());
    if stick.is_file() {
        args.extend(setup_stick_args(&fmt_path(&stick)));
    }

    // 10. Host folders are not passed to QEMU: QEMU for Windows has no 9p or virtiofs device.
    // They are served by wsmd's host bridge over WebDAV and mounted by orchard-agent at
    // /Volumes/Host.

    // 11. QMP Control Socket (pause/resume, hotplug, dynamic localhost port forwarding).
    // A private AF_UNIX socket, never a TCP port: QMP has no authentication.
    args.extend([
        "-qmp".into(),
        config.daemon.qmp_endpoint(is_wsl_kvm).qemu_arg(),
    ]);

    QemuCommandSpec {
        binary,
        args,
        hypervisor,
        host_os,
    }
}

/// Six hex pairs of one card's address. Anything else would add options to QEMU's `-device`.
fn is_unicast_mac(text: &str) -> bool {
    let pairs: Vec<&str> = text.split(':').collect();
    pairs.len() == 6
        && pairs.iter().all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
        && u8::from_str_radix(pairs[0], 16).is_ok_and(|first| first & 1 == 0)
}

/// Round the configured vCPU count down to an even number between 2 and 64.
fn even_vcpus(configured: u32) -> u32 {
    let v = configured.clamp(2, 64);
    v - (v % 2)
}

/// Installed macOS disks are many GiB; an image below this is still waiting for an install.
const FRESH_DISK_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// The temporary work disk (`vm.work_disk`, used by `wsm macos27 build`) as an extra VirtIO
/// disk, when the file exists. Commas in the path are doubled for QEMU's option parser.
fn work_disk_args(config: &WsmConfig, fmt_path: &dyn Fn(&std::path::Path) -> String) -> Vec<String> {
    let Some(disk) = config.vm.work_disk.as_deref().filter(|p| p.is_file()) else {
        return Vec::new();
    };
    vec![
        "-drive".into(),
        format!(
            "file={},if=none,id=OrchardWork,format=qcow2,cache=writeback",
            fmt_path(disk).replace(',', ",,")
        ),
        "-device".into(),
        "virtio-blk-pci,drive=OrchardWork".into(),
    ]
}

/// How the macOS disk takes TRIM and zeros, for a QEMU that `keeps_trimmed` clusters (QEMU 8.1 and
/// later) and an image of qcow2 version `image` (`None`: not known, so a new one).
///
/// With `discard=unmap` alone, a trimmed cluster is free at once and the next write can take it,
/// while the table in the file still says that it belongs to the trimmed place. If QEMU is killed
/// or crashes then, that place reads the other write's data, and `qemu-img check` finds nothing
/// wrong. `discard-no-unref` keeps the cluster reserved, so this cannot happen (reims-vgpu's
/// reims-ctl does the same). Where QEMU or the image cannot do that, TRIM stays off.
fn trim_options(keeps_trimmed: bool, image: Option<u32>) -> &'static str {
    if keeps_trimmed && image.is_none_or(|v| v >= 3) {
        "discard=unmap,discard-no-unref=on,detect-zeroes=unmap"
    } else {
        "detect-zeroes=on"
    }
}

/// Whether the installed QEMU knows `discard-no-unref`. Asked once per process.
fn stock_qemu_keeps_trimmed(binary: &std::path::Path) -> bool {
    static KEEPS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *KEEPS.get_or_init(|| ask_qemu(binary, &["--version"]).is_some_and(|said| version_keeps_trimmed(&said)))
}

/// What QEMU prints for a question such as `--version`, or `None` if it does not start or takes
/// longer than 3 seconds: a QEMU that hangs must not hold up macOS.
fn ask_qemu(binary: &std::path::Path, args: &[&str]) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(binary);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().ok()?;
    // Read while it runs: a long answer fills the pipe, and QEMU would wait for a reader.
    let mut out = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut said = Vec::new();
        let _ = out.read_to_end(&mut said);
        let _ = tx.send(said);
    });
    let said = rx.recv_timeout(std::time::Duration::from_secs(3)).ok();
    let _ = child.kill();
    let _ = child.wait();
    said.map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// Where QEMU keeps the list of what macOS read from `disk` while it started (`read-ahead`). It is
/// a hint of about 100 KB that QEMU makes, checks and replaces by itself, and can be deleted.
pub fn starts_list(disk: &std::path::Path) -> PathBuf {
    disk.with_extension("starts")
}

/// Whether this QEMU can read what macOS's last start read into the host's memory ahead of the
/// next one (`read-ahead` of its VirtIO disk). reims-vgpu's can from 2026-12-28 on; another QEMU
/// ends at once on the option. Asked again when the program changes, as `wsm gpu install` can
/// replace it while wsmd runs.
fn reads_ahead(binary: &std::path::Path) -> bool {
    type Asked = (PathBuf, std::time::SystemTime, bool);
    static ASKED: std::sync::Mutex<Option<Asked>> = std::sync::Mutex::new(None);
    let Ok(changed) = std::fs::metadata(binary).and_then(|m| m.modified()) else {
        return false;
    };
    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((path, at, answer)) = asked.as_ref()
        && path == binary
        && *at == changed
    {
        return *answer;
    }
    // Without an answer (a virus scanner can hold up a new QEMU's first run) ask again next time.
    let Some(said) = ask_qemu(binary, &["-device", "virtio-blk-pci,help"]) else {
        return false;
    };
    let answer = lists_property(&said, "read-ahead");
    *asked = Some((binary.to_path_buf(), changed, answer));
    answer
}

/// Whether the answer to `-device TYPE,help` has the property `name`.
fn lists_property(help: &str, name: &str) -> bool {
    help.lines().any(|l| l.trim_start().strip_prefix(name).is_some_and(|rest| rest.starts_with('=')))
}

/// `discard-no-unref` came with QEMU 8.1.
fn version_keeps_trimmed(text: &str) -> bool {
    let Some(version) = text.split_once("version ").map(|(_, v)| v) else {
        return false;
    };
    let mut parts = version.split(|c: char| !c.is_ascii_digit()).map(|n| n.parse::<u32>().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0)) >= (8, 1)
}

/// Name of the emulated SATA disk. macOS trims SATA disks only when the name starts with
/// `APPLE SSD`.
const SATA_DISK_MODEL: &str = "APPLE SSD SM1024G";

/// Installer media to attach, if macOS has not been installed onto the disk yet: the configured
/// `vm.install_media`, else the recovery image fetched by `wsm setup --download`.
fn select_install_media(config: &WsmConfig) -> Option<PathBuf> {
    select_install_media_in(config, &config.data_dir())
}

/// [`select_install_media`] with an explicit data folder. While `wsm install-os` keeps a setup
/// state file, that state decides (attached until the first-boot setup starts, so a failed
/// install whose disk already grew keeps its recovery image); without one, a disk below 2 GiB
/// counts as not installed yet. The first-boot setup's own boot disk always needs it.
fn select_install_media_in(config: &WsmConfig, data_dir: &std::path::Path) -> Option<PathBuf> {
    let wanted = wsm_core::setup_state::active_recovery_boot_image(data_dir).is_some()
        || wsm_core::setup_state::install_media_wanted(data_dir).unwrap_or_else(|| {
            std::fs::metadata(&config.vm.disk_image)
                .map(|m| m.len() < FRESH_DISK_MAX_BYTES)
                .unwrap_or(true)
        });
    if !wanted {
        return None;
    }
    find_install_media(config, data_dir)
}

/// The installer media on this host, whether or not the VM needs it now.
pub fn find_install_media(config: &WsmConfig, data_dir: &std::path::Path) -> Option<PathBuf> {
    if let Some(media) = config.vm.install_media.as_ref().filter(|p| p.is_file()) {
        return Some(media.clone());
    }
    let recovery_dir = data_dir.join("runtime").join("recovery");
    ["BaseSystem.img", "BaseSystem.dmg"]
        .iter()
        .map(|n| recovery_dir.join(n))
        .find(|p| p.is_file())
}

/// QEMU arguments attaching Apple's installer package `path` as a raw SATA disk (port 5, free
/// in both the reims-vgpu and the basic layout).
pub fn installer_disk_args(path: &str) -> Vec<String> {
    vec![
        "-drive".into(),
        format!(
            "id=OrchardInstaller,if=none,format=raw,snapshot=on,file={}",
            path.replace(',', ",,")
        ),
        "-device".into(),
        "ide-hd,bus=sata.5,drive=OrchardInstaller".into(),
    ]
}

/// QEMU arguments attaching the raw image `path` as a read-only USB stick.
pub fn setup_stick_args(path: &str) -> Vec<String> {
    vec![
        "-drive".into(),
        format!(
            "id=OrchardSetup,if=none,format=raw,readonly=on,file={}",
            path.replace(',', ",,")
        ),
        "-device".into(),
        "usb-storage,bus=xhci.0,drive=OrchardSetup,removable=on".into(),
    ]
}

fn split_host_port(addr: &str) -> (&str, &str) {
    addr.rsplit_once(':').unwrap_or(("127.0.0.1", "47901"))
}

/// Whether the user's PipeWire server accepts connections. A socket left by one that ended does not.
fn pipewire_answers() -> bool {
    #[cfg(unix)]
    {
        std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|d| {
            let socket = std::path::Path::new(&d).join("pipewire-0");
            crate::qmp::connect_within(&socket, std::time::Duration::from_secs(2)).is_ok()
        })
    }
    #[cfg(not(unix))]
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_property_in_qemus_answer() {
        let help = "virtio-blk-pci options:\n  iothread=<link<iothread>>\n  read-ahead=<str>\n  x-read-ahead-seconds=<uint32> -  (default: 60)\n";
        assert!(lists_property(help, "read-ahead"));
        assert!(!lists_property("  x-read-ahead-seconds=<uint32>\n  read-ahead-x=<str>\n", "read-ahead"));
        assert!(!lists_property("", "read-ahead"));
    }

    #[test]
    fn the_list_of_starts_is_beside_the_disk() {
        assert_eq!(starts_list(std::path::Path::new("/a.b/macos.qcow2")), PathBuf::from("/a.b/macos.starts"));
        assert!(!reads_ahead(std::path::Path::new("/no/such/qemu")));
    }

    /// `REIMS_QEMU=<qemu-system-x86_64> cargo test -p wsm-hypervisor reads_ahead -- --ignored`,
    /// with `REIMS_EXPECT=no` for one from before 2026-12-28.
    #[test]
    #[ignore = "needs reims-vgpu's QEMU"]
    fn reims_qemu_reads_ahead() {
        let qemu = PathBuf::from(std::env::var_os("REIMS_QEMU").expect("REIMS_QEMU"));
        let want = std::env::var("REIMS_EXPECT").as_deref() != Ok("no");
        for _ in 0..3 {
            let start = std::time::Instant::now();
            assert_eq!(reads_ahead(&qemu), want);
            println!("{:?}", start.elapsed());
        }
    }

    #[test]
    fn generates_windows_whpx_command() {
        let mut cfg = WsmConfig::default();
        cfg.vm.reims_rom = None;
        let spec = build_macos_qemu_command(&cfg, HostOs::Windows, HypervisorKind::Whpx);
        let cmd = spec.to_command_line();
        assert!(cmd.contains("accel=whpx,kernel-irqchip=off"));
        assert!(cmd.contains("isa-applesmc,osk=<apple-smc-key>"), "key must be masked: {cmd}");
        assert!(spec.args.iter().any(|a| a.starts_with("isa-applesmc,osk=") && !a.contains('<')));
        assert!(!cmd.contains("virtio-balloon-pci"));
        assert!(cmd.contains("-audiodev dsound,id=audio0 "), "{cmd}");
        assert!(!cmd.contains("iothread"), "slower on Windows: {cmd}");
        assert!(cmd.contains("hostfwd=tcp:127.0.0.1:4444-:4444"));
        let qmp = &spec.args[spec.args.iter().position(|a| a == "-qmp").unwrap() + 1];
        assert!(qmp.starts_with("unix:") && qmp.contains("qmp-47902.sock"), "{qmp}");
        assert!(!cmd.contains("tcp:127.0.0.1:47902"), "QMP must not listen on TCP: {cmd}");
    }

    #[test]
    fn wsl_kvm_qmp_socket_lives_in_the_wsl_home() {
        let mut cfg = WsmConfig::default();
        cfg.vm.reims_rom = None;
        let spec = build_macos_qemu_command(&cfg, HostOs::Windows, HypervisorKind::WslKvm);
        let qmp = &spec.args[spec.args.iter().position(|a| a == "-qmp").unwrap() + 1];
        assert_eq!(qmp, "unix:.orchard/run/qmp-47902.sock,server=on,wait=off");
    }

    #[test]
    fn disk_thread_is_for_qemu_on_linux() {
        let dir = std::env::temp_dir().join(format!("wsm-iothread-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = WsmConfig::default();
        cfg.vm.reims_rom = None;
        cfg.vm.data_dir = Some(dir.clone());
        cfg.vm.disk_image = dir.join("macos.qcow2");
        let disk = std::fs::File::create(&cfg.vm.disk_image).unwrap();
        disk.set_len(FRESH_DISK_MAX_BYTES).unwrap();
        for (host, hypervisor, thread) in [
            (HostOs::Windows, HypervisorKind::Whpx, false),
            (HostOs::Windows, HypervisorKind::WslKvm, true),
            (HostOs::Linux, HypervisorKind::Kvm, true),
        ] {
            let cmd = build_macos_qemu_command(&cfg, host, hypervisor).to_command_line();
            assert!(cmd.contains("virtio-blk-pci,drive=MacHDD"), "{cmd}");
            assert_eq!(cmd.contains("iothread=iothread-disk0"), thread, "{cmd}");
        }
        drop(disk);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trim_is_on_only_where_a_crash_cannot_mix_up_data() {
        let safe = "discard=unmap,discard-no-unref=on,detect-zeroes=unmap";
        assert_eq!(trim_options(true, Some(3)), safe);
        assert_eq!(trim_options(true, None), safe);
        for (keeps, image) in [(false, Some(3)), (false, None), (true, Some(2))] {
            assert_eq!(trim_options(keeps, image), "detect-zeroes=on");
        }
        assert!(version_keeps_trimmed("QEMU emulator version 8.1.0"));
        assert!(version_keeps_trimmed("QEMU emulator version 11.1.90 (v11.1.0-1)"));
        assert!(version_keeps_trimmed("QEMU emulator version 10.0.2 (Debian 1:10.0.2)"));
        for old in ["QEMU emulator version 8.0.5", "QEMU emulator version 6.2.0 (Debian 1:6.2)", "", "version "] {
            assert!(!version_keeps_trimmed(old), "{old}");
        }
    }

    #[test]
    fn retina_doubles_the_display_up_to_4k() {
        assert_eq!(guest_resolution("1920x1080", false), "1920x1080");
        assert_eq!(guest_resolution("1920x1080", true), "3840x2160");
        assert_eq!(guest_resolution("auto", true), "3840x2160");
        for unchanged in ["1600x900", "2560x1440", "3840x2160"] {
            assert_eq!(guest_resolution(unchanged, true), unchanged);
        }
        // Whatever screen this PC has, or none.
        assert!(parse_size(&guest_resolution("native", false)).is_some_and(|s| usable_size(&s)));
        assert!(!usable_size(&(800, 600)) && !usable_size(&(15360, 2160)));
        assert!(usable_size(&(5120, 1440)) && usable_size(&(1920, 1200)));
    }

    #[test]
    fn generates_windows_whpx_reims_vgpu_command() {
        let tmp = std::env::temp_dir().join("wsm_test_reims.rom");
        std::fs::write(&tmp, b"ROM").unwrap();
        let mut cfg = WsmConfig::default();
        cfg.vm.reims_rom = Some(tmp.clone());
        cfg.compositor.ui_scale = "150".into();
        let retina = build_macos_qemu_command(&cfg, HostOs::Windows, HypervisorKind::Whpx).to_command_line();
        assert!(retina.contains("resolution=3840x2160"));
        cfg.compositor.ui_scale = "100".into();
        let spec = build_macos_qemu_command(&cfg, HostOs::Windows, HypervisorKind::Whpx);
        let cmd = spec.to_command_line();
        let _ = std::fs::remove_file(&tmp);
        assert!(cmd.contains("-accel whpx"));
        assert!(cmd.contains("reims-graphics-pci,id=gfx,bus=pcie.0,addr=0x4,resolution=1920x1080"));
        assert!(cmd.contains("-vnc 127.0.0.1:0,display=gfx"));
        assert!(cmd.contains("-audiodev dsound,id=audio0,out.fixed-settings=off,in.fixed-settings=off "), "{cmd}");
        assert!(cmd.contains("virtio-sound-pci,id=audio,audiodev=audio0,addr=0x7,streams=1"));
        assert!(!cmd.contains("prealloc"));
        assert!(cmd.contains("memory-backend-ram,id=ram"));
        assert!(cmd.contains("max-ram-below-4g=1G"));
        assert!(cmd.contains("discard=unmap,discard-no-unref=on,detect-zeroes=unmap,l2-cache-size=32M"));
        assert!(cmd.contains("qemu-xhci,id=xhci,addr=0x5,conditional-intr-mapping=on,p2=7,p3=7"));
        assert!(!cmd.contains("virtio-balloon-pci"));
    }

    #[test]
    fn generates_linux_kvm_reims_vgpu_command() {
        let rom = std::env::temp_dir().join(format!("wsm_test_reims_linux_{}.rom", std::process::id()));
        std::fs::write(&rom, b"ROM").unwrap();
        let mut cfg = WsmConfig::default();
        cfg.vm.reims_rom = Some(rom.clone());
        cfg.vm.vcpus = 2;
        let cmd = build_macos_qemu_command(&cfg, HostOs::Linux, HypervisorKind::Kvm).to_command_line();
        let _ = std::fs::remove_file(&rom);
        let cpus = std::thread::available_parallelism().unwrap();
        assert!(cmd.contains(&format!("prealloc=on,prealloc-threads={cpus} ")), "{cmd}");
        let own = "id=audio0,out.fixed-settings=off,in.fixed-settings=off ";
        assert!(cmd.contains(&format!("pipewire,{own}")) || cmd.contains(&format!("none,{own}")), "{cmd}");
    }

    #[test]
    fn only_a_recorded_mac_address_changes_the_network_card() {
        let rom = std::env::temp_dir().join(format!("wsm_test_reims_mac_{}.rom", std::process::id()));
        std::fs::write(&rom, b"ROM").unwrap();
        for (reims, card) in [(false, "vmxnet3"), (true, "virtio-net-pci")] {
            let mut cfg = WsmConfig::default();
            cfg.vm.reims_rom = reims.then(|| rom.clone());
            let nic = |cfg: &WsmConfig| {
                let spec = build_macos_qemu_command(cfg, HostOs::Linux, HypervisorKind::Kvm);
                spec.args.into_iter().find(|a| a.starts_with(card)).unwrap()
            };
            let plain = format!("{card},netdev=net0,addr=0x3");
            assert_eq!(nic(&cfg), plain);
            cfg.vm.mac_address = Some("a4:5e:60:01:02:03".into());
            assert_eq!(nic(&cfg), format!("{plain},mac=a4:5e:60:01:02:03"));
            for bad in ["a5:5e:60:01:02:03", "a4:5e:60:01:02", "a4:5e:60:01:02:03,romfile=x", ""] {
                cfg.vm.mac_address = Some(bad.into());
                assert_eq!(nic(&cfg), plain, "{bad}");
            }
        }
        let _ = std::fs::remove_file(&rom);
    }

    #[test]
    fn duplicate_or_invalid_usb_ids_never_reach_qemu() {
        let mut cfg = WsmConfig::default();
        cfg.vm.reims_rom = None;
        cfg.devices.usb_passthrough = vec!["05ac:12a8".into(), "05AC:12A8".into(), "bogus".into()];
        let cmd = build_macos_qemu_command(&cfg, HostOs::Linux, HypervisorKind::Kvm).to_command_line();
        assert_eq!(cmd.matches("id=usb-05ac-12a8").count(), 1, "{cmd}");
        assert!(!cmd.contains("bogus"));
    }

    #[test]
    fn basic_graphics_keeps_the_reims_machine_but_drops_the_vgpu() {
        let tmp = std::env::temp_dir().join(format!("wsm_test_reims_basic_{}.rom", std::process::id()));
        std::fs::write(&tmp, b"ROM").unwrap();
        let mut cfg = WsmConfig::default();
        cfg.vm.reims_rom = Some(tmp.clone());
        cfg.daemon.vnc_addr = "127.0.0.1:6000".into();
        let gpu = build_macos_qemu_command_with_graphics(
            &cfg, HostOs::Windows, HypervisorKind::Whpx, false, GraphicsChoice::Reims,
        )
        .to_command_line();
        assert!(gpu.contains("reims-graphics-pci"), "{gpu}");
        assert!(gpu.contains("-vnc 127.0.0.1:100,display=gfx"), "moved VNC port: {gpu}");
        let basic = build_macos_qemu_command_with_graphics(
            &cfg, HostOs::Windows, HypervisorKind::Whpx, false, GraphicsChoice::Basic,
        )
        .to_command_line();
        let _ = std::fs::remove_file(&tmp);
        assert!(!basic.contains("reims-graphics-pci"), "{basic}");
        assert!(basic.contains("-accel whpx"), "reims machine layout kept: {basic}");
        assert!(basic.contains("vmware-svga,vgamem_mb=256,bus=pcie.0,addr=0x4"), "{basic}");
        assert!(basic.contains("-vnc 127.0.0.1:100"), "{basic}");
        // `[gpu] backend = "basic"` picks the same without an explicit choice.
        cfg.gpu.backend = GpuBackendKind::Basic;
        assert_eq!(configured_graphics(&cfg), GraphicsChoice::Basic);
    }

    #[test]
    fn generates_linux_kvm_command_with_vsock_and_pipewire() {
        let mut cfg = WsmConfig::default();
        cfg.vm.reims_rom = None;
        let spec = build_macos_qemu_command(&cfg, HostOs::Linux, HypervisorKind::Kvm);
        let cmd = spec.to_command_line();
        assert!(cmd.contains("accel=kvm"));
        assert!(cmd.contains("vhost-vsock-pci,guest-cid=3"));
        assert!(cmd.contains("pipewire,id=audio0") || cmd.contains("none,id=audio0"));
        assert!(cmd.contains("Haswell-noTSX,kvm=on"));
    }

    #[test]
    fn generates_wsl_kvm_audio_bluetooth_and_usb_passthrough() {
        let mut cfg = WsmConfig::default();
        cfg.devices.bluetooth_passthrough = true;
        cfg.devices.bluetooth_usb = Some("8087:0033".into());
        cfg.devices.webcam_passthrough = true;
        cfg.devices.webcam_usb = Some("046d:085e".into());
        cfg.devices.usb_passthrough.push("05ac:12a8".into());
        let spec = build_macos_qemu_command(&cfg, HostOs::Windows, HypervisorKind::WslKvm);
        let cmd = spec.to_command_line();
        assert!(cmd.contains("none,id=audio0"), "{cmd}");
        // macOS reaches the host bridge on Windows' loopback through a relay, not WSL's.
        assert!(cmd.contains("guestfwd=tcp:10.0.2.2:47905-cmd:"), "{cmd}");
        assert!(cmd.contains("__orchard-tcp-relay 47906"), "{cmd}");
        assert!(cmd.contains("__orchard-tcp-relay 47907"), "{cmd}");
        assert!(cmd.contains("hda-duplex,audiodev=audio0"));
        assert!(cmd.contains("usb-host,id=usb-8087-0033,bus=xhci.0,vendorid=0x8087,productid=0x0033"));
        assert!(cmd.contains("usb-host,id=usb-046d-085e,bus=xhci.0,vendorid=0x046d,productid=0x085e"));
        assert!(cmd.contains("usb-host,id=usb-05ac-12a8,bus=xhci.0,vendorid=0x05ac,productid=0x12a8"));
        assert!(cmd.contains("qemu-xhci,id=xhci,p2=7,p3=7"), "{cmd}");
        // OpenCore marks PciRoot(0x0)/Pci(0x3,0x0) built-in for iMessage: the NIC must be there.
        assert!(cmd.contains("vmxnet3,netdev=net0,addr=0x3"), "{cmd}");
        // VNC has no password: it must never listen beyond loopback, even in WSL2 mode.
        assert!(cmd.contains("-vnc 127.0.0.1:0"));
        assert!(!cmd.contains("-vnc :0"));
    }

    #[test]
    fn never_claims_common_dev_server_ports_or_unusable_devices() {
        let mut cfg = WsmConfig::default();
        cfg.vm.reims_rom = None;
        cfg.shared_folders.push(wsm_core::SharedFolderConfig {
            tag: "proj".into(),
            host_path: std::env::temp_dir(),
            guest_mount: "/Volumes/Host/Proj".into(),
            read_only: false,
        });
        for (os, hv) in [
            (HostOs::Windows, HypervisorKind::Whpx),
            (HostOs::Linux, HypervisorKind::Kvm),
            (HostOs::Windows, HypervisorKind::WslKvm),
        ] {
            let cmd = build_macos_qemu_command(&cfg, os, hv).to_command_line();
            assert!(!cmd.contains(":3000-"), "{cmd}");
            assert!(!cmd.contains(":8080-"), "{cmd}");
            assert!(!cmd.contains("virtio-9p"), "{cmd}");
            assert!(!cmd.contains("-fsdev"), "{cmd}");
        }
    }

    #[test]
    fn keeps_configured_even_vcpu_count() {
        assert_eq!(even_vcpus(6), 6);
        assert_eq!(even_vcpus(8), 8);
        assert_eq!(even_vcpus(7), 6);
        assert_eq!(even_vcpus(1), 2);
        assert_eq!(even_vcpus(12), 12);
        assert_eq!(even_vcpus(500), 64);
        let mut cfg = WsmConfig::default();
        cfg.vm.reims_rom = None;
        cfg.vm.vcpus = 6;
        let cmd = build_macos_qemu_command(&cfg, HostOs::Linux, HypervisorKind::Kvm).to_command_line();
        assert!(cmd.contains("-smp 6,sockets=1,cores=6,threads=1"), "{cmd}");
    }

    #[test]
    fn attaches_install_media_only_while_disk_is_fresh() {
        let dir = std::env::temp_dir().join(format!("wsm-media-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let media = dir.join("Installer.dmg");
        std::fs::write(&media, b"dmg").unwrap();
        let disk = dir.join("macos.qcow2");

        let tmp_rom = dir.join("reims.rom");
        std::fs::write(&tmp_rom, b"ROM").unwrap();
        let mut cfg = WsmConfig::default();
        // Isolate the test from a completed install in the user's default instance.
        cfg.vm.data_dir = Some(dir.clone());
        cfg.vm.disk_image = disk.clone();
        cfg.vm.install_media = Some(media.clone());
        cfg.vm.reims_rom = Some(tmp_rom);

        // No disk yet (about to install): media attached, also with the reims vGPU.
        let cmd = build_macos_qemu_command(&cfg, HostOs::Windows, HypervisorKind::Whpx).to_command_line();
        assert!(cmd.contains("id=MacRecovery,if=none,format=dmg,readonly=on"), "{cmd}");
        assert!(cmd.contains("ide-cd,bus=sata.4,drive=MacRecovery"), "{cmd}");

        // Disk already holds an installed macOS (sparse file > 2 GiB): media is left out.
        let f = std::fs::File::create(&disk).unwrap();
        f.set_len(FRESH_DISK_MAX_BYTES + 1).unwrap();
        drop(f);
        let cmd = build_macos_qemu_command(&cfg, HostOs::Windows, HypervisorKind::Whpx).to_command_line();
        assert!(!cmd.contains("MacRecovery"), "{cmd}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn setup_state_decides_whether_recovery_stays_attached() {
        use wsm_core::setup_state::{SetupMode, SetupStage, SetupState, save};
        let dir = std::env::temp_dir().join(format!("wsm-media-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("runtime").join("recovery")).unwrap();
        let img = dir.join("runtime").join("recovery").join("BaseSystem.img");
        std::fs::write(&img, b"img").unwrap();
        let disk = dir.join("macos.qcow2");
        let f = std::fs::File::create(&disk).unwrap();
        f.set_len(FRESH_DISK_MAX_BYTES + 1).unwrap();
        drop(f);
        let mut cfg = WsmConfig::default();
        cfg.vm.data_dir = Some(dir.clone());
        cfg.vm.disk_image = disk;
        cfg.vm.install_media = None;
        let command = |cfg: &WsmConfig| {
            build_macos_qemu_command(cfg, HostOs::Windows, HypervisorKind::Whpx).to_command_line()
        };

        // No state: the size rule says installed.
        assert_eq!(select_install_media_in(&cfg, &dir), None);
        let cmd = command(&cfg);
        assert!(cmd.contains("id=MacHDD,if=none,format=qcow2,cache=writeback,"), "{cmd}");
        assert!(!cmd.contains("iothread"), "{cmd}");
        assert!(cmd.contains("virtio-blk-pci,drive=MacHDD") && !cmd.contains(SATA_DISK_MODEL), "{cmd}");
        cfg.vm.disk_bus = DiskBus::Sata;
        let cmd = command(&cfg);
        assert!(cmd.contains(SATA_DISK_MODEL) && !cmd.contains("virtio-blk-pci"), "{cmd}");
        cfg.vm.disk_bus = DiskBus::Virtio;
        // An install in progress keeps the recovery image although the disk already grew.
        let mut st = SetupState::new(SetupMode::Automatic, "sequoia", 80, 1);
        st.enter(SetupStage::Installing, wsm_core::setup_state::unix_now());
        save(&dir, &st).unwrap();
        assert_eq!(select_install_media_in(&cfg, &dir), Some(img.clone()));
        let cmd = command(&cfg);
        assert!(cmd.contains("id=MacHDD,if=none,format=qcow2,cache=unsafe,"), "{cmd}");
        assert!(cmd.contains(SATA_DISK_MODEL) && !cmd.contains("virtio-blk-pci"), "{cmd}");
        // It stays after a failure or an abandoned run, but then the user may work in macOS.
        st.fail("no space", None, wsm_core::setup_state::unix_now());
        save(&dir, &st).unwrap();
        for _ in 0..2 {
            let cmd = command(&cfg);
            assert!(cmd.contains("id=MacHDD,if=none,format=qcow2,cache=writeback,"), "{cmd}");
            assert!(cmd.contains("drive=MacRecovery"), "{cmd}");
            st.enter(SetupStage::Installing, 2);
            save(&dir, &st).unwrap();
        }
        // From the first-boot setup on, it is gone, and what macOS flushes reaches the drive.
        st.enter(SetupStage::FirstBootSetup, 3);
        save(&dir, &st).unwrap();
        assert_eq!(select_install_media_in(&cfg, &dir), None);
        assert!(command(&cfg).contains("id=MacHDD,if=none,format=qcow2,cache=writeback,"));
        // Only the setup's own boot disk brings it back, for the start that uses it.
        let boot = wsm_core::setup_state::recovery_boot_image_path(&dir);
        std::fs::create_dir_all(boot.parent().unwrap()).unwrap();
        std::fs::write(&boot, b"img").unwrap();
        // The setup above last moved in 1970: a disk it left behind must not start Recovery.
        assert_eq!(select_install_media_in(&cfg, &dir), None);
        assert!(!command(&cfg).contains("OpenCore-recovery.img"));
        st.progress(0.1, "", wsm_core::setup_state::unix_now());
        save(&dir, &st).unwrap();
        assert_eq!(select_install_media_in(&cfg, &dir), Some(img.clone()));
        let cmd = command(&cfg);
        assert!(cmd.contains("OpenCore-recovery.img") && cmd.contains("drive=MacRecovery"), "{cmd}");
        // Also to erase a broken-off installation, but never while macOS installs.
        for (stage, used) in [(SetupStage::BootingRecovery, true), (SetupStage::Installing, false)] {
            st.enter(stage, wsm_core::setup_state::unix_now());
            save(&dir, &st).unwrap();
            assert_eq!(command(&cfg).contains("OpenCore-recovery.img"), used);
        }
        st.enter(SetupStage::FirstBootSetup, wsm_core::setup_state::unix_now());
        save(&dir, &st).unwrap();
        std::fs::remove_file(&boot).unwrap();
        let cmd = command(&cfg);
        assert!(!cmd.contains("OpenCore-recovery.img") && !cmd.contains("MacRecovery"), "{cmd}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn installer_disk_is_a_protected_sata_disk_on_a_free_port() {
        let a = installer_disk_args("/data,x/InstallAssistant.pkg");
        assert_eq!(a[1], "id=OrchardInstaller,if=none,format=raw,snapshot=on,file=/data,,x/InstallAssistant.pkg");
        assert_eq!(a[3], "ide-hd,bus=sata.5,drive=OrchardInstaller");
    }

    #[test]
    fn setup_stick_is_a_read_only_usb_disk() {
        let a = setup_stick_args("/mnt/c/data,x/orchard-setup.img");
        assert_eq!(a[0], "-drive");
        assert_eq!(a[1], "id=OrchardSetup,if=none,format=raw,readonly=on,file=/mnt/c/data,,x/orchard-setup.img");
        assert_eq!(a[3], "usb-storage,bus=xhci.0,drive=OrchardSetup,removable=on");
    }

    #[test]
    fn opencore_drive_format_follows_extension() {
        let mut cfg = WsmConfig::default();
        cfg.vm.reims_rom = None;
        cfg.vm.opencore_image = PathBuf::from("OpenCore.img");
        let cmd = build_macos_qemu_command(&cfg, HostOs::Linux, HypervisorKind::Kvm).to_command_line();
        assert!(cmd.contains("id=OpenCoreBoot,if=none,format=raw,"), "{cmd}");
        cfg.vm.opencore_image = PathBuf::from("OpenCore.qcow2");
        let cmd = build_macos_qemu_command(&cfg, HostOs::Linux, HypervisorKind::Kvm).to_command_line();
        assert!(cmd.contains("id=OpenCoreBoot,if=none,format=qcow2,"), "{cmd}");
    }

    #[test]
    fn attaches_work_disk_only_when_it_exists() {
        let dir = std::env::temp_dir().join(format!("wsm-workdisk,test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let work = dir.join("work.qcow2");
        let mut cfg = WsmConfig::default();
        cfg.vm.reims_rom = None;
        cfg.vm.work_disk = Some(work.clone());
        let cmd = build_macos_qemu_command(&cfg, HostOs::Linux, HypervisorKind::Kvm);
        assert!(!cmd.args.iter().any(|a| a.contains("OrchardWork")), "{cmd:?}");

        std::fs::write(&work, b"qcow2").unwrap();
        let cmd = build_macos_qemu_command(&cfg, HostOs::Linux, HypervisorKind::Kvm);
        let drive = cmd.args.iter().find(|a| a.contains("id=OrchardWork")).unwrap();
        assert!(drive.contains("wsm-workdisk,,test-"), "{drive}");
        assert!(drive.ends_with(",if=none,id=OrchardWork,format=qcow2,cache=writeback"), "{drive}");
        assert!(cmd.args.iter().any(|a| a == "virtio-blk-pci,drive=OrchardWork"));

        cfg.vm.work_disk = None;
        let cmd = build_macos_qemu_command(&cfg, HostOs::Linux, HypervisorKind::Kvm);
        assert!(!cmd.args.iter().any(|a| a.contains("OrchardWork")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
