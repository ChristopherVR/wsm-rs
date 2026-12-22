//! Raw GPT disk images holding one FAT32 EFI System Partition.
//!
//! Used to build the OpenCore boot disk: a protective MBR, primary and backup GPT headers
//! and partition entry arrays (CRC32 checked), and a FAT32 ESP formatted with `fatfs`.
//! The whole image is assembled in memory; callers write the returned bytes to disk.

use std::io::{Cursor, Read, Write};

use anyhow::{Context, Result, bail};

/// Logical sector size of the image.
pub const SECTOR: u64 = 512;
/// GPT partition type GUID of an EFI System Partition.
pub const ESP_TYPE_GUID: &str = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B";

const ENTRY_COUNT: u64 = 128;
const ENTRY_SIZE: u64 = 128;
/// Sectors taken by one partition entry array (128 entries of 128 bytes).
const ENTRY_ARRAY_SECTORS: u64 = ENTRY_COUNT * ENTRY_SIZE / SECTOR;
/// First partition starts at 1 MiB, the usual alignment.
const ESP_START_LBA: u64 = 2048;
/// Smallest image with room for a FAT32 ESP of 512-byte clusters (65525+ clusters).
pub const MIN_IMAGE_BYTES: u64 = 40 * 1024 * 1024;

/// Parse a GUID string (`XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX`) into its on-disk GPT form:
/// the first three fields little-endian, the last two as written.
pub fn guid_to_bytes(guid: &str) -> Result<[u8; 16]> {
    let hex: String = guid.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 || guid.len() != 36 {
        bail!("malformed GUID {guid}");
    }
    let mut raw = [0u8; 16];
    for (i, b) in raw.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
            .with_context(|| format!("malformed GUID {guid}"))?;
    }
    raw[0..4].reverse();
    raw[4..6].reverse();
    raw[6..8].reverse();
    Ok(raw)
}

/// 16 random bytes shaped as an RFC 4122 version 4 UUID (big-endian string order).
pub fn random_uuid_bytes() -> Result<[u8; 16]> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("OS random generator failed: {e}"))?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    Ok(b)
}

/// Format UUID bytes (string order) as upper-case `8-4-4-4-12` text.
pub fn format_uuid(b: &[u8; 16]) -> String {
    let h: Vec<String> = b.iter().map(|x| format!("{x:02X}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        h[0..4].concat(),
        h[4..6].concat(),
        h[6..8].concat(),
        h[8..10].concat(),
        h[10..16].concat()
    )
}

/// Byte range (offset, length) of the ESP inside an image of `image_bytes`.
pub fn esp_range(image_bytes: u64) -> (u64, u64) {
    let total = image_bytes / SECTOR;
    let last_usable = total - 2 - ENTRY_ARRAY_SECTORS;
    (
        ESP_START_LBA * SECTOR,
        (last_usable - ESP_START_LBA + 1) * SECTOR,
    )
}

/// Build a raw GPT disk image of `image_bytes` whose single EFI System Partition (FAT32,
/// label `label`) contains `files`, given as (`/`-separated path, contents) pairs.
pub fn build_esp_image(
    image_bytes: u64,
    label: &str,
    files: &[(String, Vec<u8>)],
) -> Result<Vec<u8>> {
    if image_bytes < MIN_IMAGE_BYTES || !image_bytes.is_multiple_of(SECTOR) {
        bail!("EFI image size must be a multiple of {SECTOR} and at least {MIN_IMAGE_BYTES} bytes");
    }
    let mut img = vec![0u8; usize::try_from(image_bytes)?];
    write_gpt(&mut img)?;

    let (esp_off, esp_len) = esp_range(image_bytes);
    let esp = &mut img[esp_off as usize..(esp_off + esp_len) as usize];
    let mut volume_id = [0u8; 4];
    getrandom::fill(&mut volume_id)
        .map_err(|e| anyhow::anyhow!("OS random generator failed: {e}"))?;
    let mut label_bytes = [b' '; 11];
    for (dst, src) in label_bytes.iter_mut().zip(label.bytes()) {
        *dst = src.to_ascii_uppercase();
    }
    fatfs::format_volume(
        Cursor::new(&mut *esp),
        fatfs::FormatVolumeOptions::new()
            .fat_type(fatfs::FatType::Fat32)
            .bytes_per_cluster(SECTOR as u32)
            .volume_id(u32::from_le_bytes(volume_id))
            .volume_label(label_bytes),
    )
    .context("failed to format the EFI System Partition as FAT32")?;
    // Record where the volume starts on the disk (BPB "hidden sectors") in the boot sector
    // and its FAT32 backup copy (sector 6); fatfs leaves it 0.
    for boot_sector in [0usize, 6] {
        let at = boot_sector * SECTOR as usize + 0x1C;
        esp[at..at + 4].copy_from_slice(&(ESP_START_LBA as u32).to_le_bytes());
    }

    {
        let fs = fatfs::FileSystem::new(Cursor::new(&mut *esp), fatfs::FsOptions::new())
            .context("failed to open the new FAT32 volume")?;
        {
            let root = fs.root_dir();
            for (path, data) in files {
                let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
                let Some((name, dirs)) = parts.split_last() else {
                    bail!("empty path in EFI image file list");
                };
                let mut dir = root.clone();
                for d in dirs {
                    // `create_dir` opens the directory when it already exists.
                    dir = dir
                        .create_dir(d)
                        .with_context(|| format!("failed to create {d} in ESP"))?;
                }
                let mut f = dir
                    .create_file(name)
                    .with_context(|| format!("failed to create {path} in ESP"))?;
                f.truncate()?;
                f.write_all(data)
                    .with_context(|| format!("failed to write {path} to ESP"))?;
                f.flush()?;
            }
        }
        fs.unmount().context("failed to flush the FAT32 volume")?;
    }
    Ok(img)
}

/// Read one file (`/`-separated path) from the ESP of an image built by [`build_esp_image`].
pub fn read_esp_file(image: &mut [u8], path: &str) -> Result<Vec<u8>> {
    let (esp_off, esp_len) = esp_range(image.len() as u64);
    let esp = image
        .get_mut(esp_off as usize..(esp_off + esp_len) as usize)
        .context("image is smaller than its partition table says")?;
    let fs = fatfs::FileSystem::new(Cursor::new(esp), fatfs::FsOptions::new())?;
    let mut data = Vec::new();
    {
        let mut f = fs.root_dir().open_file(path)?;
        f.read_to_end(&mut data)?;
    }
    Ok(data)
}

/// Replace the contents of one existing file in the ESP of an image built by [`build_esp_image`].
pub fn replace_esp_file(image: &mut [u8], path: &str, data: &[u8]) -> Result<()> {
    let (esp_off, esp_len) = esp_range(image.len() as u64);
    let esp = image
        .get_mut(esp_off as usize..(esp_off + esp_len) as usize)
        .context("image is smaller than its partition table says")?;
    let fs = fatfs::FileSystem::new(Cursor::new(esp), fatfs::FsOptions::new())?;
    {
        let mut f = fs.root_dir().open_file(path)?;
        f.truncate()?;
        f.write_all(data).with_context(|| format!("failed to write {path} to ESP"))?;
        f.flush()?;
    }
    fs.unmount().context("failed to flush the FAT32 volume")
}

fn write_gpt(img: &mut [u8]) -> Result<()> {
    let total = img.len() as u64 / SECTOR;
    let last_lba = total - 1;
    let backup_entries_lba = last_lba - ENTRY_ARRAY_SECTORS;
    let first_usable = 2 + ENTRY_ARRAY_SECTORS;
    let last_usable = backup_entries_lba - 1;

    // Protective MBR: one 0xEE partition covering the whole disk.
    let mbr_len = u32::try_from(total - 1).unwrap_or(u32::MAX);
    let pe = &mut img[446..462];
    pe[0] = 0x00;
    pe[1..4].copy_from_slice(&[0x00, 0x02, 0x00]);
    pe[4] = 0xEE;
    pe[5..8].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
    pe[8..12].copy_from_slice(&1u32.to_le_bytes());
    pe[12..16].copy_from_slice(&mbr_len.to_le_bytes());
    img[510] = 0x55;
    img[511] = 0xAA;

    // Partition entry array (identical copy for primary and backup).
    let mut entries = vec![0u8; (ENTRY_COUNT * ENTRY_SIZE) as usize];
    {
        let e = &mut entries[0..ENTRY_SIZE as usize];
        e[0..16].copy_from_slice(&guid_to_bytes(ESP_TYPE_GUID)?);
        e[16..32].copy_from_slice(&gpt_random_guid()?);
        e[32..40].copy_from_slice(&ESP_START_LBA.to_le_bytes());
        e[40..48].copy_from_slice(&last_usable.to_le_bytes());
        // Attributes (48..56) stay 0.
        for (i, unit) in "EFI System Partition".encode_utf16().enumerate() {
            e[56 + i * 2..58 + i * 2].copy_from_slice(&unit.to_le_bytes());
        }
    }
    let entries_crc = crc32fast::hash(&entries);
    let disk_guid = gpt_random_guid()?;

    let header = |my_lba: u64, alt_lba: u64, entries_lba: u64| -> [u8; 92] {
        let mut h = [0u8; 92];
        h[0..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&my_lba.to_le_bytes());
        h[32..40].copy_from_slice(&alt_lba.to_le_bytes());
        h[40..48].copy_from_slice(&first_usable.to_le_bytes());
        h[48..56].copy_from_slice(&last_usable.to_le_bytes());
        h[56..72].copy_from_slice(&disk_guid);
        h[72..80].copy_from_slice(&entries_lba.to_le_bytes());
        h[80..84].copy_from_slice(&(ENTRY_COUNT as u32).to_le_bytes());
        h[84..88].copy_from_slice(&(ENTRY_SIZE as u32).to_le_bytes());
        h[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        let crc = crc32fast::hash(&h);
        h[16..20].copy_from_slice(&crc.to_le_bytes());
        h
    };

    let sector = |lba: u64| (lba * SECTOR) as usize;
    img[sector(1)..sector(1) + 92].copy_from_slice(&header(1, last_lba, 2));
    img[sector(2)..sector(2) + entries.len()].copy_from_slice(&entries);
    img[sector(backup_entries_lba)..sector(backup_entries_lba) + entries.len()]
        .copy_from_slice(&entries);
    img[sector(last_lba)..sector(last_lba) + 92].copy_from_slice(&header(
        last_lba,
        1,
        backup_entries_lba,
    ));
    Ok(())
}

/// A random GUID in GPT on-disk byte order.
fn gpt_random_guid() -> Result<[u8; 16]> {
    guid_to_bytes(&format_uuid(&random_uuid_bytes()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGE: u64 = 64 * 1024 * 1024;

    fn u64_at(b: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
    }

    fn u32_at(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn guid_round_trips_to_gpt_byte_order() {
        let b = guid_to_bytes(ESP_TYPE_GUID).unwrap();
        assert_eq!(
            b,
            [
                0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E,
                0xC9, 0x3B
            ]
        );
        assert!(guid_to_bytes("not-a-guid").is_err());
        let u = format_uuid(&random_uuid_bytes().unwrap());
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
    }

    #[test]
    fn builds_gpt_with_fat32_esp_and_files() {
        let files = vec![
            ("EFI/BOOT/BOOTx64.efi".to_string(), b"boot".to_vec()),
            (
                "EFI/OC/Drivers/OpenRuntime.efi".to_string(),
                vec![7u8; 70_000],
            ),
            ("EFI/OC/config.plist".to_string(), b"<plist/>".to_vec()),
        ];
        let mut img = build_esp_image(IMAGE, "EFI", &files).unwrap();
        let total = IMAGE / SECTOR;

        // Protective MBR.
        assert_eq!(img[450], 0xEE);
        assert_eq!(&img[510..512], &[0x55, 0xAA]);

        // Primary header and CRCs.
        let h = &img[512..512 + 92];
        assert_eq!(&h[0..8], b"EFI PART");
        let mut zeroed = h.to_vec();
        zeroed[16..20].fill(0);
        assert_eq!(u32_at(h, 16), crc32fast::hash(&zeroed));
        assert_eq!(u64_at(h, 32), total - 1);
        let entries = &img[1024..1024 + 16384];
        assert_eq!(u32_at(h, 88), crc32fast::hash(entries));
        assert_eq!(&entries[0..16], &guid_to_bytes(ESP_TYPE_GUID).unwrap());
        assert_eq!(u64_at(entries, 32), 2048);
        assert_eq!(u64_at(entries, 40), total - 34);

        // Backup header points back at the primary and at the backup entry array.
        let b_off = ((total - 1) * SECTOR) as usize;
        let b = &img[b_off..b_off + 92];
        assert_eq!(&b[0..8], b"EFI PART");
        assert_eq!(u64_at(b, 24), total - 1);
        assert_eq!(u64_at(b, 32), 1);
        assert_eq!(u64_at(b, 72), total - 33);
        let be_off = ((total - 33) * SECTOR) as usize;
        assert_eq!(&img[be_off..be_off + 16384], entries);

        // The ESP is FAT32 and holds the files.
        {
            let (off, len) = esp_range(IMAGE);
            let esp = &mut img[off as usize..(off + len) as usize];
            assert_eq!(u32_at(esp, 0x1C), 2048, "hidden sectors");
            let fs = fatfs::FileSystem::new(Cursor::new(esp), fatfs::FsOptions::new()).unwrap();
            assert_eq!(fs.fat_type(), fatfs::FatType::Fat32);
        }
        assert_eq!(
            read_esp_file(&mut img, "EFI/BOOT/BOOTx64.efi").unwrap(),
            b"boot"
        );
        assert_eq!(
            read_esp_file(&mut img, "EFI/OC/Drivers/OpenRuntime.efi").unwrap(),
            vec![7u8; 70_000]
        );
        assert_eq!(
            read_esp_file(&mut img, "EFI/OC/config.plist").unwrap(),
            b"<plist/>"
        );
        assert!(read_esp_file(&mut img, "EFI/OC/missing.efi").is_err());
    }
}
