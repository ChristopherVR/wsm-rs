//! The setup stick: a small raw disk image (MBR, one FAT32 partition labelled `ORCHARD`) that
//! QEMU attaches as a read-only USB stick while `wsm install-os` / `wsm repair` drive macOS
//! Recovery. Recovery mounts it at `/Volumes/ORCHARD`, so the host types short lines that run
//! the scripts on it instead of typing whole scripts key by key.
//!
//! For the first-boot setup the stick also carries the account (user name, password and its
//! `kcpassword` form), the agent token, the prebuilt orchard-agent and its LaunchAgent. The
//! image is private to the host user and deleted when the setup finishes.
//!
//! Carrying the steps on a read-only USB stick follows WSM PR #33 and its first-boot payload
//! stick (https://github.com/mxhm11cr/WSM, Apache-2.0); independent implementation.

use std::io::{Cursor, Read, Write};

use anyhow::{Context, Result, bail};

/// Volume label of the stick (`/Volumes/ORCHARD` in macOS).
pub const STICK_LABEL: &str = "ORCHARD";
/// The step script at the root of the stick.
pub const STEPS_FILE: &str = "orchard-setup.sh";
/// Folder on the stick holding the first-boot setup payload.
pub const PAYLOAD_DIR: &str = "setup";
/// The step script's text (shipped inside `wsm`).
pub const SETUP_SCRIPT: &str = include_str!("../../../../scripts/provision/orchard-setup.sh");

const SECTOR: u64 = 512;
const PARTITION_START_LBA: u64 = 2048;
/// Smallest stick: FAT32 with 512-byte clusters needs at least 65525 clusters.
const MIN_STICK_BYTES: u64 = 64 * 1024 * 1024;

/// Apple's 11-byte XOR key for `/etc/kcpassword` (automatic login).
const KCPASSWORD_KEY: [u8; 11] = [
    0x7D, 0x89, 0x52, 0x23, 0xD2, 0xBC, 0xDD, 0xEA, 0xA3, 0xB9, 0x1F,
];

/// Encode a macOS password in the `/etc/kcpassword` format: XOR with Apple's key, padded with
/// zero bytes to a multiple of 12.
pub fn encode_kcpassword(password: &str) -> Vec<u8> {
    let raw = password.as_bytes();
    let padded_len = (raw.len() + 12) / 12 * 12;
    (0..padded_len)
        .map(|i| raw.get(i).copied().unwrap_or(0) ^ KCPASSWORD_KEY[i % KCPASSWORD_KEY.len()])
        .collect()
}

/// Random password of `len` letters and digits: typable on any keyboard layout and safe in
/// shell words.
pub fn random_password(len: usize) -> Result<String> {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut out = String::with_capacity(len);
    let mut buf = [0u8; 64];
    while out.len() < len {
        getrandom::fill(&mut buf)
            .map_err(|e| anyhow::anyhow!("OS random generator failed: {e}"))?;
        for b in buf {
            // Rejection sampling keeps every character equally likely.
            let limit = 256 - (256 % ALPHABET.len());
            if (b as usize) < limit && out.len() < len {
                out.push(ALPHABET[b as usize % ALPHABET.len()] as char);
            }
        }
    }
    Ok(out)
}

/// Whether `user` is a safe macOS short user name for the setup (lower-case letters, digits,
/// `_`, starting with a letter, at most 31 characters).
pub fn is_valid_user_name(user: &str) -> bool {
    !user.is_empty()
        && user.len() <= 31
        && user.starts_with(|c: char| c.is_ascii_lowercase())
        && user
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// LaunchAgent that starts orchard-agent at login (same job as `scripts/install-agent.sh`).
pub fn agent_launch_agent_plist(user: &str) -> Result<Vec<u8>> {
    let mut d = plist::Dictionary::new();
    d.insert("Label".into(), "dev.orchard.agent".into());
    d.insert(
        "ProgramArguments".into(),
        plist::Value::Array(vec![format!("/Users/{user}/.orchard/orchard-agent").into()]),
    );
    d.insert("RunAtLoad".into(), true.into());
    d.insert("KeepAlive".into(), true.into());
    d.insert("StandardOutPath".into(), "/tmp/orchard-agent.log".into());
    d.insert("StandardErrorPath".into(), "/tmp/orchard-agent.log".into());
    let mut out = Vec::new();
    plist::Value::Dictionary(d)
        .to_writer_xml(&mut out)
        .context("cannot write the LaunchAgent plist")?;
    Ok(out)
}

/// Setup Assistant panes a device-management server can skip (`SkipSetupItems`).
pub const SKIP_SETUP_ITEMS: &[&str] = &[
    "Accessibility",
    "AdditionalPrivacySettings",
    "Appearance",
    "AppleID",
    "AppStore",
    "Biometric",
    "Diagnostics",
    "DisplayTone",
    "EnableLockdownMode",
    "FileVault",
    "iCloudDiagnostics",
    "iCloudStorage",
    "Intelligence",
    "Keyboard",
    "Location",
    "Lockdown",
    "OSShowcase",
    "Payment",
    "Privacy",
    "Region",
    "Registration",
    "Restore",
    "Safety",
    "ScreenSaver",
    "ScreenTime",
    "Siri",
    "SoftwareUpdate",
    "TapToSetup",
    "TermsOfAddress",
    "TOS",
    "TouchIDSetup",
    "UnlockWithWatch",
    "Wallpaper",
    "Welcome",
];

/// Managed Setup Assistant preferences that skip every pane.
pub fn setup_skip_plist() -> Result<Vec<u8>> {
    let mut d = plist::Dictionary::new();
    d.insert(
        "SkipSetupItems".into(),
        plist::Value::Array(SKIP_SETUP_ITEMS.iter().map(|s| (*s).into()).collect()),
    );
    for k in [
        "SkipCloudSetup",
        "SkipiCloudStorageSetup",
        "SkipPrivacySetup",
        "SkipSiriSetup",
        "SkipTrueTone",
        "SkipScreenTime",
        "SkipTouchIDSetup",
        "SkipFirstLoginOptimization",
    ] {
        d.insert(k.into(), true.into());
    }
    let mut out = Vec::new();
    plist::Value::Dictionary(d)
        .to_writer_xml(&mut out)
        .context("cannot write the Setup Assistant plist")?;
    Ok(out)
}

/// Block appended to `~/.zshenv` for interop (same text as `scripts/install-agent.sh`).
pub const ZSHENV_INTEROP: &str = r#"# >>> orchard interop >>>
export PATH="$PATH:$HOME/.orchard/bin"
command_not_found_handler() {
  if [[ "$1" == *.exe || "$1" == *.EXE ]]; then
    wsmhost "$@"
    return $?
  fi
  print -u2 "zsh: command not found: $1"
  return 127
}
# <<< orchard interop <<<
"#;

/// What the first-boot setup puts on the new system.
#[derive(Debug, Clone)]
pub struct FirstBootPayload {
    pub user: String,
    pub password: String,
    /// Host agent token (`<data>/agent-token`).
    pub agent_token: String,
    /// wsmd's bridge port the agent reaches the host on.
    pub bridge_port: u16,
    /// Prebuilt orchard-agent (x86_64 Mach-O), if one is available.
    pub agent_binary: Option<Vec<u8>>,
    /// `wsmhost` interop shim.
    pub wsmhost: Vec<u8>,
    /// Setup Assistant `DidSee*` keys to mark as seen.
    pub did_see_keys: Vec<String>,
}

/// Files of the stick: the step script, plus the first-boot payload when given.
pub fn stick_files(payload: Option<&FirstBootPayload>) -> Result<Vec<(String, Vec<u8>)>> {
    let mut files = vec![(
        STEPS_FILE.to_string(),
        SETUP_SCRIPT.replace("\r\n", "\n").into_bytes(),
    )];
    let Some(p) = payload else {
        return Ok(files);
    };
    if !is_valid_user_name(&p.user) {
        bail!("'{}' is not a valid macOS user name", p.user);
    }
    if p.password.is_empty() || !p.password.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("the setup password must be letters and digits");
    }
    let mut add = |name: &str, data: Vec<u8>| files.push((format!("{PAYLOAD_DIR}/{name}"), data));
    add("user", p.user.clone().into_bytes());
    add("password", p.password.clone().into_bytes());
    add("kcpassword", encode_kcpassword(&p.password));
    add("agent-token", p.agent_token.clone().into_bytes());
    add("bridge-port", format!("{}\n", p.bridge_port).into_bytes());
    add("didsee-keys", p.did_see_keys.join("\n").into_bytes());
    add("setup-skip.plist", setup_skip_plist()?);
    if let Some(bin) = &p.agent_binary {
        add("orchard-agent", bin.clone());
        add("agent.plist", agent_launch_agent_plist(&p.user)?);
        add("wsmhost", p.wsmhost.clone());
        add("zshenv", ZSHENV_INTEROP.as_bytes().to_vec());
    }
    Ok(files)
}

/// Size of a stick that holds `content_bytes` of files with room to spare.
fn stick_size(content_bytes: u64) -> u64 {
    let want = content_bytes + content_bytes / 4 + 16 * 1024 * 1024;
    want.max(MIN_STICK_BYTES).div_ceil(1024 * 1024) * 1024 * 1024
}

/// Byte range of the FAT32 partition in a stick image of `image_bytes`.
fn partition_range(image_bytes: u64) -> (u64, u64) {
    let start = PARTITION_START_LBA * SECTOR;
    (start, image_bytes - start)
}

/// Build the stick image (MBR with one FAT32-LBA partition) holding `files`.
pub fn build_stick_image(files: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    let content: u64 = files.iter().map(|(_, d)| d.len() as u64 + 4096).sum();
    let size = stick_size(content);
    let mut img = vec![0u8; usize::try_from(size)?];
    let (off, len) = partition_range(size);
    // MBR: one active-less partition of type 0x0C (FAT32, LBA) from 1 MiB to the end.
    let sectors = u32::try_from(len / SECTOR).context("stick image too large")?;
    let pe = &mut img[446..462];
    pe[0] = 0x00;
    pe[1..4].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    pe[4] = 0x0C;
    pe[5..8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    pe[8..12].copy_from_slice(&(PARTITION_START_LBA as u32).to_le_bytes());
    pe[12..16].copy_from_slice(&sectors.to_le_bytes());
    img[440..444].copy_from_slice(&0x4F52_4348u32.to_le_bytes()); // disk signature
    img[510] = 0x55;
    img[511] = 0xAA;

    let part = &mut img[off as usize..(off + len) as usize];
    let mut label = [b' '; 11];
    for (d, s) in label.iter_mut().zip(STICK_LABEL.bytes()) {
        *d = s;
    }
    fatfs::format_volume(
        Cursor::new(&mut *part),
        fatfs::FormatVolumeOptions::new()
            .fat_type(fatfs::FatType::Fat32)
            .bytes_per_cluster(SECTOR as u32)
            .volume_label(label),
    )
    .context("cannot format the setup stick")?;
    for boot_sector in [0usize, 6] {
        // BPB hidden sectors: where the volume starts on the disk.
        let at = boot_sector * SECTOR as usize + 0x1C;
        part[at..at + 4].copy_from_slice(&(PARTITION_START_LBA as u32).to_le_bytes());
    }
    {
        let fs = fatfs::FileSystem::new(Cursor::new(&mut *part), fatfs::FsOptions::new())
            .context("cannot open the setup stick volume")?;
        {
            let root = fs.root_dir();
            for (path, data) in files {
                let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
                let Some((name, dirs)) = parts.split_last() else {
                    bail!("empty path in the setup stick file list");
                };
                let mut dir = root.clone();
                for d in dirs {
                    dir = dir
                        .create_dir(d)
                        .with_context(|| format!("cannot create {d}"))?;
                }
                let mut f = dir
                    .create_file(name)
                    .with_context(|| format!("cannot create {path}"))?;
                f.truncate()?;
                f.write_all(data)
                    .with_context(|| format!("cannot write {path}"))?;
                f.flush()?;
            }
        }
        fs.unmount()
            .context("cannot flush the setup stick volume")?;
    }
    Ok(img)
}

/// Read one file back from a stick image (tests and diagnostics).
pub fn read_stick_file(image: &mut [u8], path: &str) -> Result<Vec<u8>> {
    let (off, len) = partition_range(image.len() as u64);
    let part = image
        .get_mut(off as usize..(off + len) as usize)
        .context("image too small")?;
    let fs = fatfs::FileSystem::new(Cursor::new(part), fatfs::FsOptions::new())?;
    let mut data = Vec::new();
    fs.root_dir().open_file(path)?.read_to_end(&mut data)?;
    Ok(data)
}

/// Volume label of a stick image (tests).
pub fn stick_label(image: &mut [u8]) -> Result<String> {
    let (off, len) = partition_range(image.len() as u64);
    let part = image
        .get_mut(off as usize..(off + len) as usize)
        .context("image too small")?;
    let fs = fatfs::FileSystem::new(Cursor::new(part), fatfs::FsOptions::new())?;
    Ok(fs.volume_label())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(agent: bool) -> FirstBootPayload {
        FirstBootPayload {
            user: "orchard".into(),
            password: "Abc123xyz".into(),
            agent_token: "tok".into(),
            bridge_port: 47905,
            agent_binary: agent.then(|| vec![0xCF, 0xFA, 0xED, 0xFE, 7, 0, 0, 1]),
            wsmhost: b"#!/usr/bin/env python3\n".to_vec(),
            did_see_keys: vec!["DidSeeSiriSetup".into(), "DidSeePrivacy".into()],
        }
    }

    #[test]
    fn kcpassword_matches_apples_format() {
        let enc = encode_kcpassword("orchard");
        assert_eq!(enc.len(), 12);
        assert_eq!(enc[0], b'o' ^ 0x7D);
        assert_eq!(enc[7], 0xEA, "terminating NUL xor key byte 7");
        // A 12-byte password gets a whole block of padding.
        assert_eq!(encode_kcpassword("123456789012").len(), 24);
        assert_eq!(encode_kcpassword("").len(), 12);
        // XOR again restores the password.
        let back: Vec<u8> = enc
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ KCPASSWORD_KEY[i % 11])
            .collect();
        assert_eq!(&back[..7], b"orchard");
    }

    #[test]
    fn passwords_are_random_alphanumeric() {
        let a = random_password(20).unwrap();
        let b = random_password(20).unwrap();
        assert_eq!(a.len(), 20);
        assert_ne!(a, b);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
        assert!(!a.contains(['0', 'O', 'l', '1', 'I']));
    }

    #[test]
    fn validates_user_names() {
        assert!(is_valid_user_name("orchard"));
        assert!(is_valid_user_name("dev_2"));
        for bad in ["", "Orchard", "2dev", "a b", "x;rm", &"a".repeat(32)] {
            assert!(!is_valid_user_name(bad), "{bad}");
        }
    }

    #[test]
    fn plists_parse_back() {
        let p = plist::Value::from_reader_xml(&agent_launch_agent_plist("orchard").unwrap()[..])
            .unwrap();
        let d = p.as_dictionary().unwrap();
        assert_eq!(d["Label"].as_string(), Some("dev.orchard.agent"));
        assert_eq!(
            d["ProgramArguments"].as_array().unwrap()[0].as_string(),
            Some("/Users/orchard/.orchard/orchard-agent")
        );
        assert_eq!(d["KeepAlive"].as_boolean(), Some(true));
        let s = plist::Value::from_reader_xml(&setup_skip_plist().unwrap()[..]).unwrap();
        let s = s.as_dictionary().unwrap();
        let items = s["SkipSetupItems"].as_array().unwrap();
        assert!(items.iter().any(|v| v.as_string() == Some("AppleID")));
        assert_eq!(s["SkipSiriSetup"].as_boolean(), Some(true));
    }

    #[test]
    fn install_stick_holds_only_the_script() {
        let files = stick_files(None).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, STEPS_FILE);
        assert!(!files[0].1.contains(&b'\r'));
    }

    #[test]
    fn first_boot_payload_layout() {
        let files = stick_files(Some(&payload(true))).unwrap();
        let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
        for want in [
            "orchard-setup.sh",
            "setup/user",
            "setup/password",
            "setup/kcpassword",
            "setup/agent-token",
            "setup/bridge-port",
            "setup/didsee-keys",
            "setup/setup-skip.plist",
            "setup/orchard-agent",
            "setup/agent.plist",
            "setup/wsmhost",
            "setup/zshenv",
        ] {
            assert!(names.contains(&want), "missing {want}: {names:?}");
        }
        let get = |n: &str| files.iter().find(|(f, _)| f == n).unwrap().1.clone();
        assert_eq!(get("setup/kcpassword"), encode_kcpassword("Abc123xyz"));
        assert_eq!(get("setup/bridge-port"), b"47905\n");
        assert_eq!(get("setup/didsee-keys"), b"DidSeeSiriSetup\nDidSeePrivacy");
        // Without a prebuilt agent, no agent files.
        let files = stick_files(Some(&payload(false))).unwrap();
        assert!(
            !files
                .iter()
                .any(|(n, _)| n.contains("agent.plist") || n.ends_with("orchard-agent"))
        );
        assert!(files.iter().any(|(n, _)| n == "setup/agent-token"));
        // Unsafe values are refused.
        let mut bad = payload(true);
        bad.password = "pa ss".into();
        assert!(stick_files(Some(&bad)).is_err());
        bad = payload(true);
        bad.user = "Root".into();
        assert!(stick_files(Some(&bad)).is_err());
    }

    #[test]
    fn stick_image_is_an_mbr_fat32_disk_with_the_files() {
        let files = stick_files(Some(&payload(true))).unwrap();
        let mut img = build_stick_image(&files).unwrap();
        assert_eq!(img.len() as u64, MIN_STICK_BYTES);
        assert_eq!(&img[510..512], &[0x55, 0xAA]);
        assert_eq!(img[446 + 4], 0x0C);
        assert_eq!(u32::from_le_bytes(img[454..458].try_into().unwrap()), 2048);
        assert_eq!(stick_label(&mut img).unwrap().trim(), "ORCHARD");
        assert_eq!(
            read_stick_file(&mut img, "setup/password").unwrap(),
            b"Abc123xyz"
        );
        assert_eq!(
            read_stick_file(&mut img, "orchard-setup.sh").unwrap(),
            SETUP_SCRIPT.replace("\r\n", "\n").into_bytes()
        );
        assert_eq!(
            read_stick_file(&mut img, "setup/orchard-agent").unwrap()[..4],
            [0xCF, 0xFA, 0xED, 0xFE]
        );
    }

    #[test]
    fn large_payloads_get_a_larger_stick() {
        let big = vec![(
            "setup/orchard-agent".to_string(),
            vec![7u8; 60 * 1024 * 1024],
        )];
        let mut img = build_stick_image(&big).unwrap();
        assert!(img.len() as u64 > 60 * 1024 * 1024 + MIN_STICK_BYTES / 4);
        assert_eq!(
            read_stick_file(&mut img, "setup/orchard-agent")
                .unwrap()
                .len(),
            60 * 1024 * 1024
        );
    }

    #[test]
    fn setup_script_has_every_step_the_host_calls() {
        for f in [
            "orchard_prep_disk()",
            "orchard_pick_target()",
            "orchard_start_install()",
            "orchard_open_installer()",
            "orchard_offline_setup()",
        ] {
            assert!(SETUP_SCRIPT.contains(f), "{f}");
        }
        assert!(SETUP_SCRIPT.contains("--agreetolicense"));
        assert!(!SETUP_SCRIPT.contains('\u{2014}'), "no em-dash");
    }

    /// Runs `call` after the setup script and `stubs` in a real shell, with `V` a new folder.
    /// Returns the exit status, the folder and the paths `chflags` got below it.
    #[cfg(unix)]
    fn run_setup_script(name: &str, stubs: &str, call: &str) -> (Option<i32>, std::path::PathBuf, Vec<String>) {
        let dir = std::env::temp_dir().join(format!("wsm-setup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("vol").join("Applications")).unwrap();
        std::fs::create_dir_all(dir.join("vol").join("Library")).unwrap();
        let script = dir.join(STEPS_FILE);
        std::fs::write(&script, SETUP_SCRIPT).unwrap();
        let run = format!(
            ". '{}'; V='{}'; orchard_pick_target() {{ :; }}\nchflags() {{ echo \"$@\" >> '{}'; false; }}\n{stubs}\n{call}",
            script.display(),
            dir.join("vol").display(),
            dir.join("flags").display()
        );
        let status = std::process::Command::new("bash").arg("-c").arg(run).status().unwrap();
        let log = std::fs::read_to_string(dir.join("flags")).unwrap_or_default();
        let root = dir.join("vol").display().to_string();
        let paths = log.lines().map(|l| l.replace(&root, "V")).collect();
        (status.code(), dir, paths)
    }

    /// Stands in for an attached package disk of 9 bytes and for the tools that copy and expand it.
    #[cfg(unix)]
    const INSTALLER_STUBS: &str = r#"
diskutil() { echo '/dev/disk9 (internal):'; }
orchard_size_bytes() { echo 512; }
dd() { case "$*" in *of=*) : > "$P" ;; *) printf 'pkg-bytes' ;; esac; }
stat() { wc -c < "$3" | tr -d ' '; }
installer() {
    mkdir -p "$V/Applications/Install macOS Ventura.app/Contents/Resources"
    touch "$V/Applications/Install macOS Ventura.app/Contents/Resources/startosinstall"
    chmod 755 "$V/Applications/Install macOS Ventura.app/Contents/Resources/startosinstall"
}"#;

    #[cfg(unix)]
    #[test]
    fn installer_copy_leaves_no_restricted_folders() {
        let cleared = ["norestricted V", "norestricted V/Applications", "norestricted V/Library"];
        // The second call finds the app expanded. A `chflags` that fails does not fail the step.
        for call in ["orchard_stage_installer 9", "orchard_stage_installer 9 && : > \"$V/../flags\"; orchard_stage_installer 9"] {
            let (code, dir, paths) = run_setup_script("stage", INSTALLER_STUBS, call);
            assert_eq!(code, Some(0), "{call}");
            assert_eq!(paths, cleared, "{call}");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    /// Only the host's "erase" gets past an existing APFS volume. (The volume's own check looks at
    /// /Volumes/Macintosh HD, which is not on the machine that runs the tests.)
    #[cfg(unix)]
    #[test]
    fn prep_disk_erases_only_when_told() {
        let stubs = r#"
orchard_find_target_disk() { echo /dev/disk0; }
diskutil() { case "$1" in list) echo APFS ;; *) echo "$@" >> "$V/../flags" ;; esac; }
[() { case "$*" in *'/Volumes/Macintosh HD ]'*) return 0 ;; *) builtin [ "$@" ;; esac; }"#;
        for (call, erased) in [("orchard_prep_disk 80", 0), ("orchard_prep_disk 80 erase", 1)] {
            let (code, dir, lines) = run_setup_script("prep", stubs, call);
            std::fs::remove_dir_all(&dir).unwrap();
            assert_eq!(code, Some(0), "{call}");
            assert_eq!(lines.iter().filter(|l| l.starts_with("eraseDisk")).count(), erased, "{call}: {lines:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn repair_clears_the_restricted_flag_on_macos_13_only() {
        let call = |version: &str| {
            let stubs = format!(
                "orchard_find_data_volume() {{ D=$V; }}\ndefaults() {{ echo {version}; }}\nmkdir -p \"$V/Users/orchard\"; \
                 P=\"$V/..\"; echo orchard > \"$P/user\"; touch \"$P/password\" \"$P/kcpassword\""
            );
            // It stops right after: there is no local directory.
            let (code, dir, paths) = run_setup_script("repair", &stubs, "orchard_offline_setup \"$P\"");
            std::fs::remove_dir_all(&dir).unwrap();
            assert_eq!(code, Some(1));
            paths
        };
        assert_eq!(call("13.7.8"), [
            "norestricted V",
            "norestricted V/Applications",
            "norestricted V/Library",
            "norestricted V/Users",
            "-R norestricted V/Users/orchard",
        ]);
        assert!(call("14.8").is_empty() && call("26.1").is_empty());
    }

    /// `wsm repair` on a signed-in account: dscl asks for the old password on the terminal
    /// unless it is given, and nothing answers there.
    #[test]
    fn setup_script_never_lets_dscl_prompt() {
        for line in SETUP_SCRIPT.lines().filter(|l| l.contains("-passwd ")) {
            assert!(line.contains("</dev/null"), "{line}");
        }
        assert!(SETUP_SCRIPT.contains("\"$OLD_PW\" \"$PW\" </dev/null"));
    }
}
