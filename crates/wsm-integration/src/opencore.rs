use wsm_core::WsmConfig;

/// Generate a minimal, QEMU-ready OpenCore `config.plist` XML profile for x86_64 macOS guests.
pub fn generate_opencore_config_plist(config: &WsmConfig) -> String {
    let boot_args = "-v keepsyms=1 debug=0x100 agdpmod=pikera wsm_headless=1";
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>NVRAM</key>
    <dict>
        <key>Add</key>
        <dict>
            <key>7C436110-AB2A-4BBB-A880-FE41995C9F82</key>
            <dict>
                <key>boot-args</key>
                <string>{boot_args}</string>
                <key>prev-lang:kbd</key>
                <string>en-US:0</string>
            </dict>
        </dict>
    </dict>
    <key>PlatformInfo</key>
    <dict>
        <key>Automatic</key>
        <true/>
        <key>Generic</key>
        <dict>
            <key>SystemProductName</key>
            <string>MacPro7,1</string>
            <key>ProcessorType</key>
            <integer>3842</integer>
        </dict>
    </dict>
    <key>Misc</key>
    <dict>
        <key>Boot</key>
        <dict>
            <key>ShowPicker</key>
            <false/>
            <key>Timeout</key>
            <integer>0</integer>
        </dict>
    </dict>
    <key>WSMMetadata</key>
    <dict>
        <key>VMName</key>
        <string>{vm_name}</string>
        <key>VCPUs</key>
        <integer>{vcpus}</integer>
        <key>MemoryMB</key>
        <integer>{memory_mb}</integer>
    </dict>
</dict>
</plist>
"#,
        vm_name = config.vm.name,
        vcpus = config.vm.vcpus,
        memory_mb = config.vm.memory_mb,
    )
}
