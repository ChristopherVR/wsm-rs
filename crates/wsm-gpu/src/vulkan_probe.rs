use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VulkanProbeInfo {
    pub loader_found: bool,
    pub library_name: String,
    pub instance_api_version: Option<String>,
    pub hardware_acceleration_ready: bool,
}

type VkEnumerateInstanceVersionFn = unsafe extern "system" fn(*mut u32) -> i32;

/// Dynamically probe the host Vulkan loader (`vulkan-1.dll` on Windows, `libvulkan.so.1` on Linux)
/// and query the Vulkan instance API version without hard-linking against the Vulkan SDK.
pub fn probe_vulkan() -> VulkanProbeInfo {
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
            hardware_acceleration_ready: false,
        };
    };

    let version_str = unsafe {
        match lib.get::<VkEnumerateInstanceVersionFn>(b"vkEnumerateInstanceVersion\0") {
            Ok(func) => {
                let mut raw_ver = 0u32;
                if func(&mut raw_ver) == 0 {
                    let major = (raw_ver >> 22) & 0x7F;
                    let minor = (raw_ver >> 12) & 0x3FF;
                    let patch = raw_ver & 0xFFF;
                    Some(format!("{major}.{minor}.{patch}"))
                } else {
                    Some("1.0.0".to_string())
                }
            }
            Err(_) => Some("1.0.0".to_string()),
        }
    };

    VulkanProbeInfo {
        loader_found: true,
        library_name: lib_name.to_string(),
        instance_api_version: version_str,
        hardware_acceleration_ready: true,
    }
}
