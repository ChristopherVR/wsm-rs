use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use wsm_core::{HostOs, HypervisorKind, NetworkMode, WsmConfig};

/// Standard Apple SMC OSK key required by macOS Darwin kernels during boot.
pub const APPLE_SMC_OSK: &str =
    "REMOVED-user-supplied-see-docs-apple-smc-key-md";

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
            if arg.contains(' ') {
                parts.push(format!("\"{arg}\""));
            } else {
                parts.push(arg.clone());
            }
        }
        parts.join(" ")
    }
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

/// Convert a Windows path (`C:\Users\...`) to its WSL2 mount path (`/mnt/c/Users/...`).
pub fn windows_path_to_wsl(path: &std::path::Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let s = s.strip_prefix("//?/").unwrap_or(&s);
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = s[2..].trim_start_matches('/');
        format!("/mnt/{drive}/{rest}")
    } else {
        s.to_string()
    }
}

pub fn build_macos_qemu_command_with_display(
    config: &WsmConfig,
    host_os: HostOs,
    hypervisor: HypervisorKind,
    gui: bool,
) -> QemuCommandSpec {
    let is_wsl_kvm = hypervisor == HypervisorKind::WslKvm;
    let reims_rom = if !is_wsl_kvm {
        config.vm.reims_rom.clone().filter(|p| p.is_file())
    } else {
        None
    };
    let use_reims_vgpu = reims_rom.is_some();
    let fmt_path = |p: &std::path::Path| -> String {
        if is_wsl_kvm {
            windows_path_to_wsl(p)
        } else {
            p.display().to_string()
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
    let vcpus = config.vm.vcpus.next_power_of_two().clamp(2, 8);
    if use_reims_vgpu {
        let machine = match host_os {
            HostOs::Linux => "q35,sata=off,memory-backend=ram,dump-guest-core=off,max-ram-below-4g=1G",
            _ => "q35,sata=off,memory-backend=ram,max-ram-below-4g=1G",
        };
        let ram_backend = if host_os == HostOs::Linux {
            format!(
                "memory-backend-memfd,id=ram,size={}M,share=on,prealloc=on,prealloc-threads={vcpus}",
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

    // 3. VirtIO Ballooning (for dynamic RAM reclaim when macOS is idle)
    // In reims-vgpu mode, place on explicit PCI slot 0x8 so it never collides with ich9-ahci at 0x2.
    args.extend([
        "-device".into(),
        if use_reims_vgpu {
            "virtio-balloon-pci,id=balloon0,free-page-reporting=on,addr=0x8".into()
        } else {
            "virtio-balloon-pci,id=balloon0,free-page-reporting=on".into()
        },
    ]);

    // 4. Apple SMC & UEFI (OVMF) + OpenCore Bootloader
    args.extend([
        "-device".into(),
        format!("isa-applesmc,osk={APPLE_SMC_OSK}"),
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

    // Dedicated I/O threads for non-blocking parallel disk I/O
    if config.vm.enable_iothreads && !use_reims_vgpu {
        args.extend(["-object".into(), "iothread,id=iothread-disk0".into()]);
    }

    // OpenCore EFI boot disk (explicit slot 0x2 in reims-vgpu mode avoids pcie-root-port at 0x1)
    args.extend([
        "-device".into(),
        if use_reims_vgpu {
            "ich9-ahci,id=sata,addr=0x2".into()
        } else {
            "ich9-ahci,id=sata".into()
        },
        "-drive".into(),
        format!(
            "id=OpenCoreBoot,if=none,format=qcow2,file={}",
            fmt_path(&config.vm.opencore_image)
        ),
        "-device".into(),
        "ide-hd,bus=sata.2,drive=OpenCoreBoot,bootindex=1".into(),
    ]);

    // Auto-attach official Apple BaseSystem recovery image (only when not yet installed or non-reims)
    let recovery_dir = wsm_core::default_data_dir()
        .join("runtime")
        .join("recovery");
    let recovery_img = recovery_dir.join("BaseSystem.img");
    let recovery_dmg = recovery_dir.join("BaseSystem.dmg");
    if !use_reims_vgpu {
        if recovery_img.is_file() {
            args.extend([
                "-drive".into(),
                format!(
                    "id=MacRecovery,if=none,format=raw,file={}",
                    fmt_path(&recovery_img)
                ),
                "-device".into(),
                "ide-hd,bus=sata.3,drive=MacRecovery".into(),
            ]);
        } else if recovery_dmg.is_file() {
            args.extend([
                "-drive".into(),
                format!(
                    "id=MacRecovery,if=none,format=dmg,readonly=on,file={}",
                    fmt_path(&recovery_dmg)
                ),
                "-device".into(),
                "ide-cd,bus=sata.3,drive=MacRecovery".into(),
            ]);
        }
    }

    // Main macOS root volume attached on AHCI SATA with detect-zeroes + 32M L2 cache
    let hdd_bus = if use_reims_vgpu { "sata.3" } else { "sata.4" };
    args.extend([
        "-drive".into(),
        format!(
            "id=MacHDD,if=none,format=qcow2,cache=writeback,aio=threads,detect-zeroes=on,l2-cache-size=32M,file={}",
            fmt_path(&config.vm.disk_image)
        ),
        "-device".into(),
        if use_reims_vgpu {
            format!("ide-hd,bus={hdd_bus},drive=MacHDD,rotation_rate=1")
        } else {
            format!("ide-hd,bus={hdd_bus},drive=MacHDD")
        },
    ]);

    // 5. Display / vGPU: reims-graphics-pci (Metal 3 -> Vulkan, 60 Hz) or vmware-svga fallback
    if let Some(rom) = &reims_rom {
        let res = if config.vm.display_resolution.contains('x') {
            config.vm.display_resolution.as_str()
        } else {
            "1920x1080"
        };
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
            "127.0.0.1:0,display=gfx".into(),
        ]);
    } else {
        args.extend([
            "-display".into(),
            "none".into(),
            "-vnc".into(),
            if is_wsl_kvm { ":0".into() } else { "127.0.0.1:0".into() },
            "-device".into(),
            "vmware-svga,vgamem_mb=256".into(),
        ]);
    }
    let _ = gui;

    // 6. Native macOS VirtIO-Net (reims-vgpu) or vmxnet3 networking + Guest Agent & safaridriver port forwarding
    let net_queues = vcpus.min(8);
    let (_, agent_port) = split_host_port(&config.daemon.guest_agent_addr);
    let netdev = match config.vm.network_mode {
        NetworkMode::UserSlirp => format!(
            "user,id=net0,hostname=orchard,ipv6=off,hostfwd=tcp:127.0.0.1:{agent_port}-:47901,hostfwd=tcp:127.0.0.1:4444-:4444,hostfwd=tcp:127.0.0.1:3000-:3000,hostfwd=tcp:127.0.0.1:8080-:8080"
        ),
        NetworkMode::Bridged => "bridge,id=net0,br=wsmbr0".to_string(),
        NetworkMode::VirtioVhost => {
            if host_os == HostOs::Linux {
                format!("tap,id=net0,vhost=on,queues={net_queues}")
            } else {
                format!(
                    "user,id=net0,hostname=orchard,ipv6=off,hostfwd=tcp:127.0.0.1:{agent_port}-:47901,hostfwd=tcp:127.0.0.1:4444-:4444,hostfwd=tcp:127.0.0.1:3000-:3000,hostfwd=tcp:127.0.0.1:8080-:8080"
                )
            }
        }
    };
    args.extend([
        "-netdev".into(),
        netdev,
        "-device".into(),
        if use_reims_vgpu {
            "virtio-net-pci,netdev=net0,addr=0x3".into()
        } else {
            "vmxnet3,netdev=net0".into()
        },
    ]);

    // 7. VirtIO-vsock on Linux (ultra-low-latency host<->guest channel without TCP stack overhead)
    if host_os == HostOs::Linux && hypervisor == HypervisorKind::Kvm {
        args.extend([
            "-device".into(),
            "vhost-vsock-pci,guest-cid=3".into(),
        ]);
    }

    // 8. USB xHCI controller for 1 ms keyboard & absolute tablet pointer injection
    args.extend([
        "-device".into(),
        if use_reims_vgpu {
            "qemu-xhci,id=xhci,addr=0x5,conditional-intr-mapping=on,p2=7,p3=7".into()
        } else {
            "qemu-xhci,id=xhci".into()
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
            // WSLg bridges /mnt/wslg/PulseServer directly to Windows 11 speakers & microphone
            "pa,id=audio0,server=unix:/mnt/wslg/PulseServer"
        } else if host_os == HostOs::Windows {
            "dsound,id=audio0"
        } else {
            "pipewire,id=audio0"
        };
        if use_reims_vgpu {
            args.extend([
                "-audiodev".into(),
                audiodev.into(),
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

    // 9b. Host USB Hardware Passthrough (Bluetooth, Webcam, and custom USB devices via xHCI)
    let mut usb_ids: Vec<&str> = Vec::new();
    if config.devices.bluetooth_passthrough {
        if let Some(id) = config.devices.bluetooth_usb.as_deref() {
            usb_ids.push(id);
        }
    }
    if config.devices.webcam_passthrough {
        if let Some(id) = config.devices.webcam_usb.as_deref() {
            usb_ids.push(id);
        }
    }
    for id in &config.devices.usb_passthrough {
        usb_ids.push(id.as_str());
    }
    for id in usb_ids {
        if let Some((vid, pid)) = parse_usb_vid_pid(id) {
            args.extend([
                "-device".into(),
                format!("usb-host,bus=xhci.0,vendorid=0x{vid},productid=0x{pid}"),
            ]);
        }
    }

    // 10. Host Shared Folders (VirtIO-9p / VirtIO-fs descriptors)
    for (idx, folder) in config.shared_folders.iter().enumerate() {
        if host_os == HostOs::Linux {
            let ro = if folder.read_only { ",readonly=on" } else { "" };
            args.extend([
                "-fsdev".into(),
                format!(
                    "local,id=fsdev{idx},path={},security_model=mapped-xattr{ro}",
                    folder.host_path.display()
                ),
                "-device".into(),
                format!(
                    "virtio-9p-pci,id=fs{idx},fsdev=fsdev{idx},mount_tag={}",
                    folder.tag
                ),
            ]);
        }
    }

    // 11. QMP Control Socket (for live pause/resume, ballooning, hotplug, snapshots)
    let (qmp_host, qmp_port) = split_host_port(&config.daemon.qmp_addr);
    args.extend([
        "-qmp".into(),
        format!("tcp:{qmp_host}:{qmp_port},server=on,wait=off"),
    ]);

    QemuCommandSpec {
        binary,
        args,
        hypervisor,
        host_os,
    }
}

fn parse_usb_vid_pid(spec: &str) -> Option<(&str, &str)> {
    let (v, p) = spec.trim().split_once(':')?;
    let v = v.trim().trim_start_matches("0x").trim_start_matches("0X");
    let p = p.trim().trim_start_matches("0x").trim_start_matches("0X");
    if v.len() == 4
        && p.len() == 4
        && v.chars().all(|c| c.is_ascii_hexdigit())
        && p.chars().all(|c| c.is_ascii_hexdigit())
    {
        Some((v, p))
    } else {
        None
    }
}

fn split_host_port(addr: &str) -> (&str, &str) {
    addr.rsplit_once(':').unwrap_or(("127.0.0.1", "47901"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_windows_whpx_command() {
        let mut cfg = WsmConfig::default();
        cfg.vm.reims_rom = None;
        let spec = build_macos_qemu_command(&cfg, HostOs::Windows, HypervisorKind::Whpx);
        let cmd = spec.to_command_line();
        assert!(cmd.contains("accel=whpx,kernel-irqchip=off"));
        assert!(cmd.contains("isa-applesmc"));
        assert!(cmd.contains("virtio-balloon-pci"));
        assert!(cmd.contains("dsound,id=audio0"));
        assert!(cmd.contains("iothread,id=iothread-disk0"));
        assert!(cmd.contains("hostfwd=tcp:127.0.0.1:4444-:4444"));
    }

    #[test]
    fn generates_windows_whpx_reims_vgpu_command() {
        let tmp = std::env::temp_dir().join("wsm_test_reims.rom");
        std::fs::write(&tmp, b"ROM").unwrap();
        let mut cfg = WsmConfig::default();
        cfg.vm.reims_rom = Some(tmp.clone());
        let spec = build_macos_qemu_command(&cfg, HostOs::Windows, HypervisorKind::Whpx);
        let cmd = spec.to_command_line();
        let _ = std::fs::remove_file(&tmp);
        assert!(cmd.contains("-accel whpx"));
        assert!(cmd.contains("reims-graphics-pci,id=gfx,bus=pcie.0,addr=0x4,resolution=1920x1080"));
        assert!(cmd.contains("-vnc 127.0.0.1:0,display=gfx"));
        assert!(cmd.contains("virtio-sound-pci,id=audio,audiodev=audio0,addr=0x7,streams=1"));
        assert!(cmd.contains("memory-backend-ram,id=ram"));
        assert!(cmd.contains("max-ram-below-4g=1G"));
        assert!(cmd.contains("detect-zeroes=on,l2-cache-size=32M"));
        assert!(cmd.contains("virtio-balloon-pci,id=balloon0,free-page-reporting=on,addr=0x8"));
    }

    #[test]
    fn generates_linux_kvm_command_with_vsock_and_pipewire() {
        let mut cfg = WsmConfig::default();
        cfg.vm.reims_rom = None;
        let spec = build_macos_qemu_command(&cfg, HostOs::Linux, HypervisorKind::Kvm);
        let cmd = spec.to_command_line();
        assert!(cmd.contains("accel=kvm"));
        assert!(cmd.contains("vhost-vsock-pci,guest-cid=3"));
        assert!(cmd.contains("pipewire,id=audio0"));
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
        assert!(cmd.contains("pa,id=audio0,server=unix:/mnt/wslg/PulseServer"));
        assert!(cmd.contains("hda-duplex,audiodev=audio0"));
        assert!(cmd.contains("usb-host,bus=xhci.0,vendorid=0x8087,productid=0x0033"));
        assert!(cmd.contains("usb-host,bus=xhci.0,vendorid=0x046d,productid=0x085e"));
        assert!(cmd.contains("usb-host,bus=xhci.0,vendorid=0x05ac,productid=0x12a8"));
    }
}
