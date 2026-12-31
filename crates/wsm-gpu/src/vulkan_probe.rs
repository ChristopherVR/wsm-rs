//! Host Vulkan probe: loader, instance version, and every physical GPU with the properties
//! reims-vgpu depends on.
//!
//! The device-level floor check (create an instance, enumerate physical devices treating
//! `VK_INCOMPLETE` as success, read each device's `apiVersion`, require Vulkan 1.3 and
//! `shaderInt64`) is adapted from WSM (https://github.com/mxhm11cr/WSM), Copyright 2026 mxhm11cr
//! and WSM contributors, Apache-2.0 (`src/wsm-core/src/host_probe.cpp`); modified for Orchard.

use std::ffi::{c_char, c_void};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use wsm_core::gpu_fallback::refused_kernel;
use wsm_core::locale::{FormatMessage, render};

/// reims-vgpu needs Vulkan 1.3 on the physical device.
pub const REIMS_MIN_API: (u32, u32) = (1, 3);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VulkanDeviceInfo {
    pub name: String,
    pub vendor_id: u32,
    pub vendor: String,
    pub device_id: u32,
    /// `discrete`, `integrated`, `virtual`, `cpu`, or `other`.
    pub device_type: String,
    /// Device Vulkan API version (`major.minor.patch`).
    pub api_version: String,
    pub driver_version: String,
    pub shader_int64: bool,
    /// Meets reims-vgpu's floor (Vulkan 1.3 and `shaderInt64`, not a CPU renderer).
    pub meets_reims_floor: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VulkanProbeInfo {
    pub loader_found: bool,
    pub library_name: String,
    pub instance_api_version: Option<String>,
    /// Physical devices the loader reported (empty when the instance could not be created).
    #[serde(default)]
    pub devices: Vec<VulkanDeviceInfo>,
    /// Index into `devices` of the GPU reims-vgpu is most likely to use (first discrete GPU,
    /// else the first device that meets the floor, else the first device).
    #[serde(default)]
    pub selected_device: Option<usize>,
    /// A GPU meets reims-vgpu's floor.
    pub hardware_acceleration_ready: bool,
    /// Why the check failed (`None` when it passed).
    #[serde(default)]
    pub problem: Option<String>,
}

impl VulkanProbeInfo {
    pub fn selected(&self) -> Option<&VulkanDeviceInfo> {
        self.selected_device.and_then(|i| self.devices.get(i))
    }

    /// The probe result as the input of [`wsm_core::gpu_fallback::choose_graphics`].
    pub fn floor(&self) -> wsm_core::gpu_fallback::GpuFloor {
        use wsm_core::gpu_fallback::GpuFloor;
        if self.hardware_acceleration_ready {
            GpuFloor::Ok
        } else {
            GpuFloor::Below(
                self.problem
                    .clone()
                    .unwrap_or_else(|| "no suitable Vulkan GPU".into()),
            )
        }
    }
}

/// `VK_MAKE_API_VERSION` parts (variant bits ignored).
pub fn decode_api_version(v: u32) -> (u32, u32, u32) {
    ((v >> 22) & 0x7F, (v >> 12) & 0x3FF, v & 0xFFF)
}

/// Driver versions are vendor-encoded: NVIDIA packs 10.8.8.6 bits, Intel on Windows 18.14,
/// everyone else uses the Vulkan API version layout.
pub fn decode_driver_version(vendor_id: u32, v: u32) -> String {
    match vendor_id {
        0x10DE => format!(
            "{}.{}.{}.{}",
            (v >> 22) & 0x3FF,
            (v >> 14) & 0xFF,
            (v >> 6) & 0xFF,
            v & 0x3F
        ),
        0x8086 if cfg!(windows) => format!("{}.{}", v >> 14, v & 0x3FFF),
        _ => {
            let (a, b, c) = decode_api_version(v);
            format!("{a}.{b}.{c}")
        }
    }
}

pub fn vendor_name(vendor_id: u32) -> &'static str {
    match vendor_id {
        0x1002 | 0x1022 => "AMD",
        0x10DE => "NVIDIA",
        0x8086 => "Intel",
        0x13B5 => "ARM",
        0x5143 => "Qualcomm",
        0x106B => "Apple",
        0x1414 => "Microsoft",
        0x10005 => "Mesa",
        _ => "unknown",
    }
}

fn device_type_name(t: u32) -> &'static str {
    match t {
        1 => "integrated",
        2 => "discrete",
        3 => "virtual",
        4 => "cpu",
        _ => "other",
    }
}

/// Whether a device with API `api` (raw), type `device_type` (raw) and `shader_int64` meets
/// reims-vgpu's floor. A CPU renderer (llvmpipe, SwiftShader) never does.
pub fn meets_reims_floor(api: u32, device_type: u32, shader_int64: bool) -> bool {
    let (maj, min, _) = decode_api_version(api);
    device_type != 4 && (maj, min) >= REIMS_MIN_API && shader_int64
}

/// The device reims-vgpu most likely draws on: the first discrete GPU, else the first that
/// meets the floor, else the first one.
pub fn select_device(devices: &[VulkanDeviceInfo]) -> Option<usize> {
    devices
        .iter()
        .position(|d| d.device_type == "discrete")
        .or_else(|| devices.iter().position(|d| d.meets_reims_floor))
        .or(if devices.is_empty() { None } else { Some(0) })
}

/// The overall verdict for a device list: `None` when a device meets the floor, else why not.
pub fn floor_problem(devices: &[VulkanDeviceInfo]) -> Option<String> {
    floor_problem_with(devices, render)
}

fn floor_problem_with(devices: &[VulkanDeviceInfo], msg: FormatMessage) -> Option<String> {
    if devices.iter().any(|d| d.meets_reims_floor) {
        return None;
    }
    let Some(best) = select_device(devices).and_then(|i| devices.get(i)) else {
        return Some(msg("the Vulkan driver reports no GPU", &[]));
    };
    let mut why = Vec::new();
    if best.device_type == "cpu" {
        why.push(msg("it is a CPU renderer, not a GPU", &[]));
    }
    let parts: Vec<u32> = best.api_version.split('.').filter_map(|p| p.parse().ok()).collect();
    if parts.len() >= 2 && (parts[0], parts[1]) < REIMS_MIN_API {
        why.push(msg("Vulkan {} is below 1.3", &[&best.api_version]));
    }
    if !best.shader_int64 {
        why.push(msg("no shaderInt64", &[]));
    }
    if why.is_empty() {
        why.push(msg("below reims-vgpu's floor", &[]));
    }
    Some(format!("{} ({}): {}", best.name, best.vendor, why.join(", ")))
}

/// A GPU's device file that this user may not open, and the group that may.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ClosedNode {
    path: PathBuf,
    group: Option<String>,
}

/// The first render node, when this user can open none. Opening one, unlike reading its mode,
/// respects the access logind gives to who sits at the PC.
#[cfg(target_os = "linux")]
fn closed_render_node() -> Option<ClosedNode> {
    use std::os::unix::fs::MetadataExt;
    let mut nodes: Vec<PathBuf> = std::fs::read_dir("/dev/dri")
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("renderD"))
        .map(|e| e.path())
        .collect();
    nodes.sort();
    let mut closed = None;
    for path in nodes {
        match std::fs::OpenOptions::new().read(true).write(true).open(&path) {
            Ok(_) => return None,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => closed = closed.or(Some(path)),
            Err(_) => {}
        }
    }
    let path = closed?;
    // Joining a group helps only where the group may read and write.
    let group = std::fs::metadata(&path)
        .ok()
        .filter(|m| m.mode() & 0o060 == 0o060)
        .and_then(|m| group_name(&std::fs::read_to_string("/etc/group").ok()?, m.gid()));
    Some(ClosedNode { path, group })
}

#[cfg(not(target_os = "linux"))]
fn closed_render_node() -> Option<ClosedNode> {
    None
}

/// The groups distributions have for GPUs and similar devices. In a container, the number of the
/// device's group can be that of another one, such as `kmem` or `disk`, which opens far more.
#[cfg(any(target_os = "linux", test))]
const DEVICE_GROUPS: [&str; 3] = ["kvm", "render", "video"];

/// The name of group `gid` in the text of `/etc/group`, if it is one to join for a GPU.
#[cfg(any(target_os = "linux", test))]
fn group_name(etc_group: &str, gid: u32) -> Option<String> {
    etc_group.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next().filter(|n| DEVICE_GROUPS.contains(n))?;
        (fields.nth(1)?.parse() == Ok(gid)).then(|| name.to_owned())
    })
}

/// `problem`, and what to do where the driver found no GPU because this user may not open one.
fn with_closed_node(
    devices: &[VulkanDeviceInfo],
    problem: String,
    closed: impl FnOnce() -> Option<ClosedNode>,
    msg: FormatMessage,
) -> String {
    if devices.iter().any(|d| d.device_type != "cpu") {
        return problem;
    }
    let Some(ClosedNode { path, group }) = closed() else { return problem };
    let node = path.display();
    let closed = match group {
        Some(group) => msg(
            "this user cannot open {}. Add yourself to the {} group (`sudo usermod -aG {} $USER`), then sign out and in again",
            &[&node, &group, &group],
        ),
        None => msg("this user cannot open {}", &[&node]),
    };
    format!("{problem}; {closed}")
}

/// A kernel reims-vgpu refuses puts the host below its floor, whatever the GPU.
fn with_kernel(problem: Option<String>, refused: Option<String>, msg: FormatMessage) -> Option<String> {
    let Some(release) = refused else { return problem };
    let kernel = msg("reims-vgpu needs Linux 7.2 or newer, and this PC runs {}", &[&release]);
    Some(match problem {
        Some(problem) => format!("{problem}; {kernel}"),
        None => kernel,
    })
}

/// Why `/dev/udmabuf` does not open for this user, and what helps. reims-vgpu reads the guest's
/// memory through it on every GPU. `None` where it opens, and on other hosts than Linux.
pub fn udmabuf_problem_with(msg: FormatMessage) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let path = "/dev/udmabuf";
        let error = std::fs::OpenOptions::new().read(true).write(true).open(path).err()?;
        let group = std::fs::metadata(path)
            .ok()
            .filter(|m| m.mode() & 0o060 == 0o060)
            .and_then(|m| group_name(&std::fs::read_to_string("/etc/group").ok()?, m.gid()));
        Some(udmabuf_text(error.kind(), group, msg))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = msg;
        None
    }
}

#[cfg(any(target_os = "linux", test))]
fn udmabuf_text(error: std::io::ErrorKind, group: Option<String>, msg: FormatMessage) -> String {
    let path = "/dev/udmabuf";
    let why = match (error, group) {
        (std::io::ErrorKind::PermissionDenied, Some(group)) => msg(
            "this user cannot open {}. Add yourself to the {} group (`sudo usermod -aG {} $USER`), then sign out and in again",
            &[&path, &group, &group],
        ),
        (std::io::ErrorKind::PermissionDenied, None) => msg(
            "only root may open {}. Let the kvm group open it with a udev rule ({}), then run {}",
            &[
                &path,
                &"`KERNEL==\"udmabuf\", GROUP=\"kvm\", MODE=\"0660\"` > /etc/udev/rules.d/99-udmabuf.rules",
                &"`sudo udevadm control --reload && sudo udevadm trigger`",
            ],
        ),
        _ => msg("{} cannot be opened. Load its module with `sudo modprobe udmabuf`", &[&path]),
    };
    msg("reims-vgpu needs /dev/udmabuf: {}", &[&why])
}

// --- Minimal Vulkan FFI (only what the probe needs) ---

type VkInstance = *mut c_void;
type VkPhysicalDevice = *mut c_void;
type VkResult = i32;
const VK_SUCCESS: VkResult = 0;
const VK_INCOMPLETE: VkResult = 5;

#[repr(C)]
struct VkApplicationInfo {
    s_type: u32,
    p_next: *const c_void,
    p_application_name: *const c_char,
    application_version: u32,
    p_engine_name: *const c_char,
    engine_version: u32,
    api_version: u32,
}

#[repr(C)]
struct VkInstanceCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    p_application_info: *const VkApplicationInfo,
    enabled_layer_count: u32,
    pp_enabled_layer_names: *const *const c_char,
    enabled_extension_count: u32,
    pp_enabled_extension_names: *const *const c_char,
}

/// `VkPhysicalDeviceProperties` is 824 bytes on 64-bit targets; only the leading fixed fields
/// are read (apiVersion, driverVersion, vendorID, deviceID, deviceType, deviceName[256]).
#[repr(C, align(8))]
struct PropsBuf([u8; 2048]);

/// `VkPhysicalDeviceFeatures`: 55 `VkBool32`s; `shaderInt64` is the 41st.
#[repr(C)]
struct FeaturesBuf([u32; 64]);
const SHADER_INT64_INDEX: usize = 40;

type VkEnumerateInstanceVersionFn = unsafe extern "system" fn(*mut u32) -> VkResult;
type VkCreateInstanceFn =
    unsafe extern "system" fn(*const VkInstanceCreateInfo, *const c_void, *mut VkInstance) -> VkResult;
type VkDestroyInstanceFn = unsafe extern "system" fn(VkInstance, *const c_void);
type VkEnumeratePhysicalDevicesFn =
    unsafe extern "system" fn(VkInstance, *mut u32, *mut VkPhysicalDevice) -> VkResult;
type VkGetPhysicalDevicePropertiesFn = unsafe extern "system" fn(VkPhysicalDevice, *mut PropsBuf);
type VkGetPhysicalDeviceFeaturesFn = unsafe extern "system" fn(VkPhysicalDevice, *mut FeaturesBuf);

fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

/// Enumerate physical devices through the loader. Errors are returned as text for the report.
///
/// # Safety
/// `lib` must be a Vulkan loader.
unsafe fn enumerate_devices(
    lib: &libloading::Library,
    instance_api: u32,
) -> Result<Vec<VulkanDeviceInfo>, String> {
    let sym = |name: &[u8]| -> Result<*const c_void, String> {
        unsafe { lib.get::<*const c_void>(name) }
            .map(|s| *s)
            .map_err(|_| {
                format!(
                    "the Vulkan loader has no {}",
                    String::from_utf8_lossy(&name[..name.len() - 1])
                )
            })
    };
    let (create, destroy, enum_pd, get_props, get_feats) = unsafe {
        (
            std::mem::transmute::<*const c_void, VkCreateInstanceFn>(sym(b"vkCreateInstance\0")?),
            std::mem::transmute::<*const c_void, VkDestroyInstanceFn>(sym(b"vkDestroyInstance\0")?),
            std::mem::transmute::<*const c_void, VkEnumeratePhysicalDevicesFn>(sym(
                b"vkEnumeratePhysicalDevices\0",
            )?),
            std::mem::transmute::<*const c_void, VkGetPhysicalDevicePropertiesFn>(sym(
                b"vkGetPhysicalDeviceProperties\0",
            )?),
            std::mem::transmute::<*const c_void, VkGetPhysicalDeviceFeaturesFn>(sym(
                b"vkGetPhysicalDeviceFeatures\0",
            )?),
        )
    };

    // Ask for 1.3, or less if the loader itself is older (a 1.0 loader rejects anything else).
    let want = (1u32 << 22) | (3u32 << 12);
    let app = VkApplicationInfo {
        s_type: 0, // VK_STRUCTURE_TYPE_APPLICATION_INFO
        p_next: std::ptr::null(),
        p_application_name: c"Orchard".as_ptr(),
        application_version: 1,
        p_engine_name: c"Orchard".as_ptr(),
        engine_version: 1,
        api_version: want.min(instance_api.max(1 << 22)),
    };
    let ci = VkInstanceCreateInfo {
        s_type: 1, // VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO
        p_next: std::ptr::null(),
        flags: 0,
        p_application_info: &app,
        enabled_layer_count: 0,
        pp_enabled_layer_names: std::ptr::null(),
        enabled_extension_count: 0,
        pp_enabled_extension_names: std::ptr::null(),
    };
    let mut instance: VkInstance = std::ptr::null_mut();
    let r = unsafe { create(&ci, std::ptr::null(), &mut instance) };
    if r != VK_SUCCESS || instance.is_null() {
        return Err(format!("vkCreateInstance failed ({r}); is a GPU driver with Vulkan installed?"));
    }

    // Hybrid AMD + NVIDIA laptops answer even the count query with VK_INCOMPLETE; it still
    // carries the count.
    let listed = |r: VkResult| r == VK_SUCCESS || r == VK_INCOMPLETE;
    let mut count = 0u32;
    let mut handles: Vec<VkPhysicalDevice> = Vec::new();
    let mut result = Ok(());
    if !listed(unsafe { enum_pd(instance, &mut count, std::ptr::null_mut()) }) {
        result = Err("vkEnumeratePhysicalDevices failed".to_string());
    } else if count > 0 {
        handles = vec![std::ptr::null_mut(); count as usize];
        if listed(unsafe { enum_pd(instance, &mut count, handles.as_mut_ptr()) }) {
            handles.truncate(count as usize);
        } else {
            result = Err("vkEnumeratePhysicalDevices failed".to_string());
            handles.clear();
        }
    }

    let mut devices = Vec::with_capacity(handles.len());
    for &pd in &handles {
        if pd.is_null() {
            continue;
        }
        let mut props = Box::new(PropsBuf([0u8; 2048]));
        let mut feats = Box::new(FeaturesBuf([0u32; 64]));
        unsafe {
            get_props(pd, &mut *props);
            get_feats(pd, &mut *feats);
        }
        let b = &props.0;
        let api = read_u32(b, 0);
        let driver = read_u32(b, 4);
        let vendor_id = read_u32(b, 8);
        let device_id = read_u32(b, 12);
        let dtype = read_u32(b, 16);
        let name_bytes = &b[20..20 + 256];
        let end = name_bytes.iter().position(|&c| c == 0).unwrap_or(name_bytes.len());
        let name = String::from_utf8_lossy(&name_bytes[..end]).trim().to_string();
        let shader_int64 = feats.0[SHADER_INT64_INDEX] != 0;
        let (ma, mi, pa) = decode_api_version(api);
        devices.push(VulkanDeviceInfo {
            name: if name.is_empty() { "unnamed GPU".into() } else { name },
            vendor_id,
            vendor: vendor_name(vendor_id).to_string(),
            device_id,
            device_type: device_type_name(dtype).to_string(),
            api_version: format!("{ma}.{mi}.{pa}"),
            driver_version: decode_driver_version(vendor_id, driver),
            shader_int64,
            meets_reims_floor: meets_reims_floor(api, dtype, shader_int64),
        });
    }
    unsafe { destroy(instance, std::ptr::null()) };
    result.map(|()| devices)
}

/// Load the host Vulkan loader (`vulkan-1.dll` on Windows, `libvulkan.so.1` on Linux) without
/// linking against it, create an instance, and check every physical GPU against reims-vgpu's
/// floor (Vulkan 1.3, `shaderInt64`). `hardware_acceleration_ready` is true only when a real
/// GPU passes.
pub fn probe_vulkan() -> VulkanProbeInfo {
    probe_vulkan_with(render)
}

/// Translate the GPU check for interactive use. Device and driver identifiers stay intact.
pub fn probe_vulkan_with(msg: FormatMessage) -> VulkanProbeInfo {
    let lib_name = if cfg!(target_os = "windows") {
        "vulkan-1.dll"
    } else if cfg!(target_os = "macos") {
        "libMoltenVK.dylib"
    } else {
        "libvulkan.so.1"
    };

    let lib = unsafe { libloading::Library::new(lib_name) };
    let Ok(lib) = lib else {
        return VulkanProbeInfo {
            loader_found: false,
            library_name: lib_name.to_string(),
            instance_api_version: None,
            devices: Vec::new(),
            selected_device: None,
            hardware_acceleration_ready: false,
            problem: Some(msg("no Vulkan loader ({}); install your GPU driver", &[&lib_name])),
        };
    };

    // vkEnumerateInstanceVersion is missing from Vulkan 1.0 loaders.
    let instance_api = unsafe {
        match lib.get::<VkEnumerateInstanceVersionFn>(b"vkEnumerateInstanceVersion\0") {
            Ok(func) => {
                let mut raw = 0u32;
                if func(&mut raw) == VK_SUCCESS { raw } else { 1 << 22 }
            }
            Err(_) => 1 << 22,
        }
    };
    let (ma, mi, pa) = decode_api_version(instance_api);

    let (devices, problem) = match unsafe { enumerate_devices(&lib, instance_api) } {
        Ok(devices) => {
            let problem = floor_problem_with(&devices, msg);
            (devices, problem)
        }
        Err(e) => (Vec::new(), Some(e)),
    };
    let problem = problem.map(|p| with_closed_node(&devices, p, closed_render_node, msg));
    let problem = with_kernel(problem, refused_kernel(), msg);
    let selected_device = select_device(&devices);

    VulkanProbeInfo {
        loader_found: true,
        library_name: lib_name.to_string(),
        instance_api_version: Some(format!("{ma}.{mi}.{pa}")),
        hardware_acceleration_ready: problem.is_none(),
        devices,
        selected_device,
        problem,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(name: &str, ty: &str, api: &str, int64: bool) -> VulkanDeviceInfo {
        let parts: Vec<u32> = api.split('.').map(|p| p.parse().unwrap()).collect();
        let raw = (parts[0] << 22) | (parts[1] << 12) | parts[2];
        let dtype = match ty {
            "integrated" => 1,
            "discrete" => 2,
            "cpu" => 4,
            _ => 0,
        };
        VulkanDeviceInfo {
            name: name.into(),
            vendor_id: 0x1002,
            vendor: "AMD".into(),
            device_id: 1,
            device_type: ty.into(),
            api_version: api.into(),
            driver_version: "1.0.0".into(),
            shader_int64: int64,
            meets_reims_floor: meets_reims_floor(raw, dtype, int64),
        }
    }

    #[test]
    fn localizing_the_floor_check_preserves_hardware_names() {
        let old = [dev("GPU {}", "discrete", "1.2.175", false)];
        let problem = floor_problem_with(&old, |key, values| {
            match key {
                "Vulkan {} is below 1.3" => render("Vulkan {} ist älter als 1.3", values),
                "no shaderInt64" => "kein shaderInt64".to_owned(),
                _ => panic!("unexpected message {key}"),
            }
        }).unwrap();
        assert!(problem.starts_with("GPU {}"));
        assert!(problem.ends_with("Vulkan 1.2.175 ist älter als 1.3, kein shaderInt64"));
    }

    #[test]
    fn floor_needs_vulkan_13_int64_and_a_real_gpu() {
        let v = |a: u32, b: u32| (a << 22) | (b << 12);
        assert!(meets_reims_floor(v(1, 3), 2, true));
        assert!(meets_reims_floor(v(1, 4), 1, true));
        assert!(!meets_reims_floor(v(1, 2), 2, true));
        assert!(!meets_reims_floor(v(1, 3), 1, false));
        assert!(!meets_reims_floor(v(1, 3), 4, true), "llvmpipe is not a GPU");
    }

    #[test]
    fn reports_why_no_device_qualifies() {
        assert_eq!(floor_problem(&[]).unwrap(), "the Vulkan driver reports no GPU");
        let old = [dev("GeForce GT 730", "discrete", "1.2.175", true)];
        assert!(floor_problem(&old).unwrap().contains("Vulkan 1.2.175 is below 1.3"));
        let iris = [dev("Intel Iris Xe", "integrated", "1.3.260", false)];
        assert!(floor_problem(&iris).unwrap().contains("no shaderInt64"));
        let cpu = [dev("llvmpipe", "cpu", "1.3.255", true)];
        assert!(floor_problem(&cpu).unwrap().contains("CPU renderer"));
        let hybrid = [
            dev("Radeon 780M", "integrated", "1.3.270", true),
            dev("GeForce RTX 4060", "discrete", "1.3.277", true),
        ];
        assert!(floor_problem(&hybrid).is_none());
        assert_eq!(select_device(&hybrid), Some(1), "the discrete GPU is preferred");
    }

    #[test]
    fn finds_the_group_of_a_render_node() {
        let file = "root:x:0:\nbroken\nvideo:x:44:me\n:x:7:\nodd:x:many:\nrender:x:993:\nkmem:x:15:\ndisk:x:6:\n";
        assert_eq!(group_name(file, 993).as_deref(), Some("render"));
        assert_eq!(group_name(file, 44).as_deref(), Some("video"));
        for gid in [0, 7, 100, 15, 6] {
            assert_eq!(group_name(file, gid), None, "{gid}");
        }
    }

    #[test]
    fn names_the_group_only_where_no_gpu_was_found() {
        let told = |devices: &[VulkanDeviceInfo], group: Option<&str>| {
            let closed = || Some(ClosedNode { path: "/dev/dri/renderD128".into(), group: group.map(Into::into) });
            floor_problem(devices).map(|p| with_closed_node(devices, p, closed, render))
        };
        let cpu = dev("llvmpipe", "cpu", "1.3.255", true);
        let old = dev("GeForce GT 730", "discrete", "1.2.175", true);
        let none = told(&[], Some("render")).unwrap();
        assert!(none.starts_with("the Vulkan driver reports no GPU; this user cannot open /dev/dri/renderD128. "), "{none}");
        assert!(none.contains("`sudo usermod -aG render $USER`"), "{none}");
        assert_eq!(told(&[], None).unwrap(), "the Vulkan driver reports no GPU; this user cannot open /dev/dri/renderD128");
        let software = told(std::slice::from_ref(&cpu), Some("render")).unwrap();
        assert!(software.contains("CPU renderer") && software.contains("the render group"), "{software}");
        for found in [vec![old.clone()], vec![cpu, old]] {
            assert_eq!(told(&found, Some("render")), floor_problem(&found));
        }
        assert_eq!(told(&[dev("Radeon 780M", "integrated", "1.3.270", true)], Some("render")), None);
        assert_eq!(with_closed_node(&[], "x".into(), || None, render), "x");
    }

    #[test]
    fn an_old_kernel_is_below_the_floor() {
        let old = || Some("6.18.1".to_string());
        assert_eq!(with_kernel(None, None, render), None);
        assert_eq!(
            with_kernel(None, old(), render).unwrap(),
            "reims-vgpu needs Linux 7.2 or newer, and this PC runs 6.18.1"
        );
        let both = with_kernel(Some("no shaderInt64".into()), old(), render).unwrap();
        assert!(both.starts_with("no shaderInt64; ") && both.ends_with("6.18.1"), "{both}");
    }

    #[test]
    fn says_what_opens_udmabuf() {
        use std::io::ErrorKind;
        let group = udmabuf_text(ErrorKind::PermissionDenied, Some("kvm".into()), render);
        assert!(group.contains("`sudo usermod -aG kvm $USER`"), "{group}");
        let root = udmabuf_text(ErrorKind::PermissionDenied, None, render);
        assert!(root.contains("udev") && !root.contains("usermod"), "{root}");
        let missing = udmabuf_text(ErrorKind::NotFound, None, render);
        assert!(missing.contains("`sudo modprobe udmabuf`"), "{missing}");
    }

    #[test]
    fn decodes_versions_by_vendor() {
        assert_eq!(decode_api_version((1 << 22) | (3 << 12) | 277), (1, 3, 277));
        // NVIDIA 551.86 -> 551.86.0.0
        let nv = (551 << 22) | (86 << 14);
        assert_eq!(decode_driver_version(0x10DE, nv), "551.86.0.0");
        assert_eq!(decode_driver_version(0x1002, (2 << 22) | 279), "2.0.279");
        assert_eq!(vendor_name(0x8086), "Intel");
        assert_eq!(vendor_name(0xFFFF), "unknown");
    }

    #[test]
    fn probing_never_panics() {
        // Whatever this machine has (no loader, no GPU, a real GPU), the probe returns a report
        // and only claims readiness with a device that meets the floor.
        let info = probe_vulkan();
        if info.hardware_acceleration_ready {
            assert!(info.devices.iter().any(|d| d.meets_reims_floor));
        } else {
            assert!(info.problem.is_some());
        }
    }
}
