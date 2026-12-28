//! Give the space of files deleted in macOS back to the Windows drive.
//!
//! macOS sends TRIM for deleted files. QEMU then marks their clusters in the `qcow2` image as zeros
//! and keeps them reserved for the same place on the disk (`discard-no-unref`; Orchard 0.1.25 let
//! QEMU free them instead). QEMU on Linux also punches a hole in the file. Not every QEMU on
//! Windows does, so the image can keep its largest size. NTFS can take back parts of a sparse
//! file, so Orchard releases these clusters itself once QEMU has closed the image.
//!
//! Only clusters that read as zeros or have a reference count of zero are released. The mapping
//! tables are read as well, and an image where a table still points at a free cluster is left
//! alone.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;

const MAGIC: u32 = 0x5146_49fb;
/// Bits 9 to 55 of a table entry: the offset in the file.
const OFFSET_MASK: u64 = 0x00ff_ffff_ffff_fe00;
const COMPRESSED: u64 = 1 << 62;
/// The cluster reads as zeros, whatever the file holds at its offset.
const ZERO: u64 = 1;
/// `incompatible_features` this code understands: only the compression type.
const KNOWN_FEATURES: u64 = 1 << 3;
/// An 80 GiB disk needs a few MiB of tables. Anything far larger is not a disk of ours.
const MAX_TABLE_BYTES: u64 = 64 << 20;

fn refuse(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.to_string())
}

fn read_at(f: &mut File, offset: u64, len: u64) -> io::Result<Vec<u8>> {
    if len > MAX_TABLE_BYTES {
        return Err(refuse("a table of the image is too large"));
    }
    let mut buf = vec![0; len as usize];
    f.seek(SeekFrom::Start(offset))?;
    f.read_exact(&mut buf)?;
    Ok(buf)
}

fn table(bytes: &[u8]) -> impl Iterator<Item = u64> + '_ {
    bytes.as_chunks::<8>().0.iter().map(|b| u64::from_be_bytes(*b))
}

/// Reference counts of all clusters in the file, and which of them the tables use.
struct Clusters {
    size: u64,
    used: Vec<bool>,
}

impl Clusters {
    /// A table points at `len` bytes at `offset`: they must be counted as used.
    fn expect_used(&self, offset: u64, len: u64) -> io::Result<()> {
        let first = (offset / self.size) as usize;
        let last = ((offset + len.max(1) - 1) / self.size) as usize;
        match self.used.get(first..=last) {
            Some(range) if range.iter().all(|used| *used) => Ok(()),
            // Past the end of the file: QEMU reads such clusters as zeros.
            None if first >= self.used.len() => Ok(()),
            None if self.used[first..].iter().all(|used| *used) => Ok(()),
            _ => Err(refuse("the image uses clusters that it counts as free")),
        }
    }
}

/// The `qcow2` version of the image at `path`, or `None` if it cannot be read or is no such image.
pub fn version(path: &Path) -> Option<u32> {
    let mut head = [0; 8];
    File::open(path).ok()?.read_exact(&mut head).ok()?;
    let [magic, version] = [&head[..4], &head[4..]].map(|b| u32::from_be_bytes(b.try_into().unwrap()));
    (magic == MAGIC).then_some(version)
}

/// The size of the disk that the image at `path` holds, in bytes.
pub fn virtual_size(path: &Path) -> io::Result<u64> {
    let mut head = [0; 32];
    File::open(path)?.read_exact(&mut head)?;
    if head[..4] != MAGIC.to_be_bytes() {
        return Err(refuse("not a qcow2 image"));
    }
    Ok(u64::from_be_bytes(head[24..].try_into().unwrap()))
}

/// Parts of the image file that hold no data, in order and joined where they touch.
pub fn free_ranges(f: &mut File) -> io::Result<Vec<Range<u64>>> {
    let file_len = f.metadata()?.len();
    let h = read_at(f, 0, 104)?;
    let u32_at = |at: usize| u32::from_be_bytes(h[at..at + 4].try_into().unwrap());
    let u64_at = |at: usize| u64::from_be_bytes(h[at..at + 8].try_into().unwrap());
    if u32_at(0) != MAGIC || u32_at(4) != 3 {
        return Err(refuse("not a qcow2 version 3 image"));
    }
    let cluster_bits = u32_at(20);
    if !(12..=21).contains(&cluster_bits) {
        return Err(refuse("unexpected cluster size"));
    }
    // Dirty and corrupt images are QEMU's to repair. Snapshots and bitmaps have tables of their own.
    if u64_at(72) & !KNOWN_FEATURES != 0 || u64_at(88) != 0 || u32_at(60) != 0 || u32_at(32) != 0 {
        return Err(refuse("the image is not clean, or uses features Orchard does not know"));
    }
    if u32_at(96) != 4 {
        return Err(refuse("unexpected reference count size"));
    }
    let size = 1u64 << cluster_bits;
    let (l1_entries, l1_offset) = (u32_at(36) as u64, u64_at(40));
    let (counts_offset, counts_len) = (u64_at(48), u32_at(56) as u64 * size);

    // A cluster is used when its reference count is not zero.
    let mut clusters = Clusters { size, used: vec![false; file_len.div_ceil(size) as usize] };
    let counts_table = read_at(f, counts_offset, counts_len)?;
    let per_block = (size / 2) as usize;
    let mut blocks = Vec::new();
    for (used, entry) in clusters.used.chunks_mut(per_block).zip(table(&counts_table)) {
        let block = entry & OFFSET_MASK;
        if block == 0 {
            continue;
        }
        blocks.push(block);
        let counts = read_at(f, block, size)?;
        for (used, count) in used.iter_mut().zip(counts.as_chunks::<2>().0) {
            *used = *count != [0, 0];
        }
    }

    // Everything that is in use must also be counted as used, or the image is damaged.
    clusters.expect_used(0, size)?;
    clusters.expect_used(counts_offset, counts_len)?;
    for block in blocks {
        clusters.expect_used(block, size)?;
    }
    clusters.expect_used(l1_offset, l1_entries * 8)?;
    let sector_bits = 62 - (cluster_bits - 8);
    let mut zeros = Vec::new();
    for l2 in table(&read_at(f, l1_offset, l1_entries * 8)?).map(|e| e & OFFSET_MASK).filter(|o| *o != 0) {
        clusters.expect_used(l2, size)?;
        for entry in table(&read_at(f, l2, size)?) {
            if entry & COMPRESSED != 0 {
                let offset = entry & ((1 << sector_bits) - 1);
                let sectors = ((entry & !(3 << 62)) >> sector_bits) + 1;
                clusters.expect_used(offset, sectors * 512 - offset % 512)?;
            } else if entry & OFFSET_MASK != 0 {
                clusters.expect_used(entry & OFFSET_MASK, size)?;
                if entry & ZERO != 0 {
                    zeros.push(((entry & OFFSET_MASK) / size) as usize);
                }
            }
        }
    }
    // Checked above: reserved, but without data. There are no snapshots that could share them.
    for i in zeros {
        if let Some(used) = clusters.used.get_mut(i) {
            *used = false;
        }
    }

    let mut free: Vec<Range<u64>> = Vec::new();
    for (i, _) in clusters.used.iter().enumerate().filter(|(_, used)| !**used) {
        let start = i as u64 * size;
        let end = (start + size).min(file_len);
        match free.last_mut() {
            Some(last) if last.end == start => last.end = end,
            _ => free.push(start..end),
        }
    }
    Ok(free)
}

/// Return the free clusters of the closed image at `path` to the drive. Returns how many bytes the
/// file takes less than before. Fails without a change while another program has the image open.
#[cfg(windows)]
pub fn release_free_space(path: &Path) -> io::Result<u64> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{FILE_ZERO_DATA_INFORMATION, FSCTL_SET_SPARSE, FSCTL_SET_ZERO_DATA};

    // Shared with nobody: QEMU can neither have the image open now nor open it meanwhile.
    let mut f = File::options().read(true).write(true).share_mode(0).open(path)?;
    let free = free_ranges(&mut f)?;
    if free.is_empty() {
        return Ok(0);
    }
    let before = size_on_drive(path)?;
    let handle = HANDLE(f.as_raw_handle());
    let mut returned = 0u32;
    // SAFETY: the handle stays open through both calls and the input buffer outlives each call.
    unsafe {
        // Without this, the next call would write zeros instead of freeing space, so stop if it fails.
        DeviceIoControl(handle, FSCTL_SET_SPARSE, None, 0, None, 0, Some(&mut returned), None)?;
        for range in free {
            let zero = FILE_ZERO_DATA_INFORMATION {
                FileOffset: range.start as i64,
                BeyondFinalZero: range.end as i64,
            };
            let input = std::ptr::from_ref(&zero).cast();
            let len = std::mem::size_of_val(&zero) as u32;
            DeviceIoControl(handle, FSCTL_SET_ZERO_DATA, Some(input), len, None, 0, Some(&mut returned), None)?;
        }
    }
    f.sync_all()?;
    Ok(before.saturating_sub(size_on_drive(path)?))
}

/// QEMU on Linux frees the space itself, while macOS runs.
#[cfg(not(windows))]
pub fn release_free_space(_path: &Path) -> io::Result<u64> {
    Ok(0)
}

/// Bytes the file takes on its drive, which for a sparse file is less than its length.
#[cfg(windows)]
pub fn size_on_drive(path: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{GetLastError, SetLastError, WIN32_ERROR};
    use windows::Win32::Storage::FileSystem::{GetCompressedFileSizeW, INVALID_FILE_SIZE};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut high = 0u32;
    // SAFETY: `wide` is a NUL-terminated path that outlives the call, and `high` is a valid u32.
    let low = unsafe {
        SetLastError(WIN32_ERROR(0));
        GetCompressedFileSizeW(windows::core::PCWSTR(wide.as_ptr()), Some(&mut high))
    };
    if low == INVALID_FILE_SIZE {
        // SAFETY: reads this thread's last error, set by the call above.
        unsafe { GetLastError() }.ok()?;
    }
    Ok(((high as u64) << 32) | low as u64)
}

#[cfg(not(windows))]
pub fn size_on_drive(path: &Path) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(std::fs::metadata(path)?.blocks() * 512)
}

#[cfg(test)]
mod tests {
    use super::*;

    const C: usize = 65536;

    /// Clusters: 0 header, 1 count table, 2 counts, 3 L1, 4 L2, 5 data, 6 and 7 free, 8 data, 9 free.
    fn image() -> Vec<u8> {
        let mut b = vec![0u8; 10 * C];
        let mut put = |at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
        put(0, &MAGIC.to_be_bytes());
        put(4, &3u32.to_be_bytes());
        put(20, &16u32.to_be_bytes());
        put(24, &(1u64 << 29).to_be_bytes());
        put(36, &1u32.to_be_bytes());
        put(40, &(3 * C as u64).to_be_bytes());
        put(48, &(C as u64).to_be_bytes());
        put(56, &1u32.to_be_bytes());
        put(96, &4u32.to_be_bytes());
        put(100, &104u32.to_be_bytes());
        put(C, &(2 * C as u64).to_be_bytes());
        for used in [0, 1, 2, 3, 4, 5, 8] {
            put(2 * C + used * 2, &1u16.to_be_bytes());
        }
        put(3 * C, &(4 * C as u64 | 1 << 63).to_be_bytes());
        put(4 * C, &(5 * C as u64 | 1 << 63).to_be_bytes());
        put(4 * C + 8, &(8 * C as u64 | 1 << 63).to_be_bytes());
        for data in [5, 6, 7, 8, 9] {
            put(data * C, &[0xab; C]);
        }
        b
    }

    fn write(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("wsm-qcow2-{name}-{}.qcow2", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn ranges(name: &str, bytes: &[u8]) -> io::Result<Vec<Range<u64>>> {
        let path = write(name, bytes);
        let result = free_ranges(&mut File::open(&path).unwrap());
        std::fs::remove_file(path).unwrap();
        result
    }

    #[test]
    fn finds_the_free_clusters() {
        let c = C as u64;
        assert_eq!(ranges("free", &image()).unwrap(), [6 * c..8 * c, 9 * c..10 * c]);
    }

    #[test]
    fn finds_clusters_reserved_for_zeros() {
        let c = C as u64;
        let mut b = image();
        b[4 * C + 8..4 * C + 16].copy_from_slice(&(8 * c | 1 << 63 | ZERO).to_be_bytes());
        assert_eq!(ranges("zeros", &b).unwrap(), [6 * c..10 * c]);
        // Marked as zeros but not counted as used: damaged.
        b[4 * C + 16..4 * C + 24].copy_from_slice(&(6 * c | ZERO).to_be_bytes());
        assert!(ranges("zeros-free", &b).is_err());
    }

    #[test]
    fn reads_the_version() {
        let path = write("version", &image());
        assert_eq!(version(&path), Some(3));
        std::fs::write(&path, [0; 8]).unwrap();
        assert_eq!(version(&path), None);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(version(&path), None);
    }

    #[test]
    fn leaves_a_doubtful_image_alone() {
        let change = |at: usize, v: &[u8]| {
            let mut b = image();
            b[at..at + v.len()].copy_from_slice(v);
            ranges("doubtful", &b)
        };
        // Data in cluster 6, which is counted as free.
        assert!(change(4 * C + 16, &(6 * C as u64 | 1 << 63).to_be_bytes()).is_err());
        // The same through a compressed cluster that starts in 5 and ends in 6.
        let compressed = COMPRESSED | (1 << 54) | (6 * C as u64 - 512);
        assert!(change(4 * C + 16, &compressed.to_be_bytes()).is_err());
        assert!(change(4 * C + 16, &(COMPRESSED | (6 * C as u64 - 512)).to_be_bytes()).is_ok());
        // Dirty, with a snapshot, encrypted, and not an image at all.
        assert!(change(72, &1u64.to_be_bytes()).is_err());
        assert!(change(60, &1u32.to_be_bytes()).is_err());
        assert!(change(32, &2u32.to_be_bytes()).is_err());
        assert!(change(0, &[0; 4]).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn frees_space_and_keeps_the_data() {
        let path = write("release", &image());
        let open = File::open(&path).unwrap();
        assert!(release_free_space(&path).is_err(), "changed an image that is open");
        drop(open);
        // Temporary folders on a drive without sparse files cannot run the rest.
        let Ok(freed) = release_free_space(&path) else {
            return std::fs::remove_file(path).unwrap();
        };
        assert_eq!(freed, 3 * C as u64);
        let after = std::fs::read(&path).unwrap();
        let before = image();
        assert_eq!(after.len(), before.len());
        assert!(after[..6 * C] == before[..6 * C] && after[8 * C..9 * C] == before[8 * C..9 * C]);
        assert_eq!(release_free_space(&path).unwrap(), 0, "nothing left to release");
        std::fs::remove_file(path).unwrap();
    }
}
