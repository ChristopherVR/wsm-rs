use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sysinfo::System;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostOs {
    Windows,
    Linux,
    MacOs,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HypervisorKind {
    /// Windows Hypervisor Platform (WHPX)
    Whpx,
    /// Windows 11 WSL2 Nested KVM (/dev/kvm) - native Linux KVM speed & MSR compatibility on Windows
    WslKvm,
    /// Linux Kernel-based Virtual Machine (KVM)
    Kvm,
    /// macOS Hypervisor.framework (for nested/dev testing)
    Hvf,
    /// No hardware hypervisor detected; fallback to software / simulator
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostCapabilities {
    pub os: HostOs,
    pub os_version: String,
    pub arch: String,
    pub logical_cpus: usize,
    pub total_memory_mb: u64,
    pub available_memory_mb: u64,
    pub hypervisor: HypervisorKind,
    pub hypervisor_available: bool,
    pub vulkan_loader_available: bool,
    pub qemu_path: Option<PathBuf>,
    #[serde(default)]
    pub reims_vgpu_available: bool,
    #[serde(default)]
    pub reims_rom_path: Option<PathBuf>,
    pub display_server: String,
    pub audio_backend: String,
    pub vsock_supported: bool,
    pub recommended_vcpus: u32,
    pub recommended_memory_mb: u64,
}

/// Probe the current Windows or Linux host for virtualization, Vulkan, QEMU, display, and audio capabilities.
pub fn detect_host_capabilities() -> HostCapabilities {
    // Only the memory is needed: `new_all` would list every process and disk of the host.
    let mut sys = System::new();
    sys.refresh_memory();

    let total_memory_mb = sys.total_memory() / (1024 * 1024);
    let available_memory_mb = sys.available_memory() / (1024 * 1024);
    let logical_cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);

    let os = if cfg!(target_os = "windows") {
        HostOs::Windows
    } else if cfg!(target_os = "linux") {
        HostOs::Linux
    } else if cfg!(target_os = "macos") {
        HostOs::MacOs
    } else {
        HostOs::Other
    };

    let os_version = System::long_os_version().unwrap_or_else(|| std::env::consts::OS.to_string());
    let vulkan_loader_available = detect_vulkan_loader();
    let reims_rom_path = find_reims_rom();
    let qemu_path = find_qemu_binary();
    let reims_vgpu_available = reims_rom_path.is_some()
        && qemu_path
            .as_ref()
            .map(|p| p.to_string_lossy().to_ascii_lowercase().contains("reims"))
            .unwrap_or(false);
    let (hypervisor, hypervisor_available) =
        detect_hypervisor(reims_vgpu_available && vulkan_loader_available);
    let display_server = detect_display_server();
    let audio_backend = detect_audio_backend();
    let vsock_supported = detect_vsock_support();

    let recommended_vcpus = (logical_cpus / 2).clamp(2, 16) as u32;
    let recommended_memory_mb = (total_memory_mb / 2).clamp(4096, 32768);

    HostCapabilities {
        os,
        os_version,
        arch: std::env::consts::ARCH.to_string(),
        logical_cpus,
        total_memory_mb,
        available_memory_mb,
        hypervisor,
        hypervisor_available,
        vulkan_loader_available,
        qemu_path,
        reims_vgpu_available,
        reims_rom_path,
        display_server,
        audio_backend,
        vsock_supported,
        recommended_vcpus,
        recommended_memory_mb,
    }
}

fn detect_hypervisor(prefer_native_reims: bool) -> (HypervisorKind, bool) {
    #[cfg(target_os = "windows")]
    {
        let force_wsl = std::env::var("WSM_HYPERVISOR")
            .map(|v| v.eq_ignore_ascii_case("wsl") || v.eq_ignore_ascii_case("wslkvm"))
            .unwrap_or(false);
        let force_whpx = std::env::var("WSM_HYPERVISOR")
            .map(|v| v.eq_ignore_ascii_case("whpx"))
            .unwrap_or(false);

        let whpx_ok = probe_windows_whpx();

        // When reims-vgpu + Vulkan + WHPX are ready, run natively on Windows WHPX for
        // Metal2Vulkan GPU acceleration, 60 Hz display, and native DirectSound audio.
        if !force_wsl && (prefer_native_reims || force_whpx) && whpx_ok {
            return (HypervisorKind::Whpx, true);
        }

        // Fallback: WSL2 nested KVM (/dev/kvm) when reims-vgpu is not installed. Stock QEMU on
        // WHPX does not boot macOS (it stops at the Apple logo), so one failed probe (WSL still
        // starting, or busy) must not pick it: try a few times first.
        let wsl_kvm = (0..3).any(|attempt| {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_secs(3));
            }
            crate::wsl::command()
                .args(["-u", "root", "-e", "sh", "-c", crate::wsl::LOAD_KVM_SCRIPT])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        });
        if wsl_kvm {
            return (HypervisorKind::WslKvm, true);
        }

        (HypervisorKind::Whpx, whpx_ok)
    }
    #[cfg(target_os = "linux")]
    {
        let _ = prefer_native_reims;
        let available = std::path::Path::new("/dev/kvm").exists();
        (HypervisorKind::Kvm, available)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = prefer_native_reims;
        (HypervisorKind::Hvf, true)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        let _ = prefer_native_reims;
        (HypervisorKind::None, false)
    }
}

/// Whether the Windows Hypervisor Platform can run a VM now (the Windows feature is on and the
/// hypervisor answers). Always false off Windows.
pub fn whpx_usable() -> bool {
    #[cfg(target_os = "windows")]
    {
        probe_windows_whpx()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

#[cfg(target_os = "windows")]
fn probe_windows_whpx() -> bool {
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
    use windows::core::s;
    unsafe {
        let Ok(hmod) = LoadLibraryA(s!("WinHvPlatform.dll")) else {
            return false;
        };
        type WhvGetCapFn = unsafe extern "system" fn(u32, *mut u32, u32, *mut u32) -> i32;
        let ok = if let Some(sym) = GetProcAddress(hmod, s!("WHvGetCapability")) {
            let func: WhvGetCapFn = std::mem::transmute(sym);
            let mut present = 0u32;
            let mut written = 0u32;
            func(0, &mut present, 4, &mut written) == 0 && present != 0
        } else {
            true
        };
        let _ = FreeLibrary(hmod);
        ok
    }
}

pub fn find_reims_rom() -> Option<PathBuf> {
    let base = crate::config::default_data_dir().join("runtime");
    let rom = base.join("reims-vgpu").join("firmware").join("ReimsGraphics.rom");
    if rom.is_file() {
        return Some(rom);
    }
    None
}

fn detect_vulkan_loader() -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::FreeLibrary;
        use windows::Win32::System::LibraryLoader::LoadLibraryA;
        use windows::core::s;
        unsafe {
            match LoadLibraryA(s!("vulkan-1.dll")) {
                Ok(hmod) => {
                    let _ = FreeLibrary(hmod);
                    true
                }
                Err(_) => false,
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        let candidates = [
            "/usr/lib/x86_64-linux-gnu/libvulkan.so.1",
            "/usr/lib64/libvulkan.so.1",
            "/usr/lib/libvulkan.so.1",
        ];
        candidates.iter().any(|p| std::path::Path::new(p).exists())
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        false
    }
}

fn find_qemu_binary() -> Option<PathBuf> {
    let exe_name = if cfg!(target_os = "windows") {
        "qemu-system-x86_64.exe"
    } else {
        "qemu-system-x86_64"
    };

    // 1. Explicit WSM_RUNTIME_DIR override (separate external runtime folder)
    if let Ok(rt_dir) = std::env::var("WSM_RUNTIME_DIR") {
        let candidate = PathBuf::from(rt_dir).join("qemu").join(exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    // 2. Bundled portable layout next to wsm executable (`<exe_dir>/runtime/qemu/`)
    if let Ok(exe_path) = std::env::current_exe()
        && let Some(exe_dir) = exe_path.parent()
    {
        let bundled_candidates = [
            exe_dir.join("runtime").join("qemu").join(exe_name),
            exe_dir.join("qemu").join(exe_name),
            exe_dir.join(exe_name),
        ];
        for candidate in bundled_candidates {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    // 3. Managed reims-vgpu runtime, then generic managed qemu
    let data_rt = crate::config::default_data_dir().join("runtime");
    for candidate in [
        data_rt.join("reims-vgpu").join("qemu").join("bin").join(exe_name),
        data_rt.join("qemu").join(exe_name),
    ] {
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    // 4. System PATH & standard install locations (non-bundled standalone binary mode)
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        // Official installer (winget, Chocolatey), Scoop, MSYS2: found even before a new
        // shell picks up the PATH entry the package manager added.
        let found = crate::config::windows_qemu_dirs(|k| std::env::var_os(k))
            .into_iter()
            .map(|d| d.join(exe_name))
            .find(|p| p.is_file());
        if found.is_some() {
            return found;
        }
    }

    #[cfg(target_os = "linux")]
    {
        let common = [
            "/usr/bin/qemu-system-x86_64",
            "/usr/local/bin/qemu-system-x86_64",
        ];
        for p in common {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
        }
    }

    None
}

fn detect_display_server() -> String {
    #[cfg(target_os = "windows")]
    {
        "Win32 / DWM (DirectComposition)".to_string()
    }
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            "Wayland (xdg-shell)".to_string()
        } else if std::env::var_os("DISPLAY").is_some() {
            "X11".to_string()
        } else {
            "Headless".to_string()
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        "Unknown".to_string()
    }
}

fn detect_audio_backend() -> String {
    #[cfg(target_os = "windows")]
    {
        "WASAPI (Low-Latency Shared/Exclusive)".to_string()
    }
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("PIPEWIRE_RUNTIME_DIR").is_some()
            || std::path::Path::new("/run/user/1000/pipewire-0").exists()
        {
            "PipeWire".to_string()
        } else {
            "PulseAudio / ALSA".to_string()
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        "Null".to_string()
    }
}

fn detect_vsock_support() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::path::Path::new("/dev/vhost-vsock").exists()
    }
    #[cfg(target_os = "windows")]
    {
        // Hyper-V sockets / AF_HYPERV or TCP loopback fallback.
        true
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        false
    }
}
