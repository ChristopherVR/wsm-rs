//! The VM's UEFI variables (`OVMF_VARS.fd`): reads the text of macOS's last kernel panic from them,
//! and repairs a file that OVMF was still rewriting when QEMU ended ([`repair_store`]).
//!
//! Before it restarts, the kernel of an Intel macOS leaves the panic there, as `AAPL,PanicInfo0000`
//! and so on. When macOS panics before it has its disk, or while it is being installed, the text is
//! nowhere else. The names and the packing are those that OpenCorePkg documents
//! (`AppleVariable.h`, `ApplePanic.c`); the layout of the store is EDK2's `VariableFormat.h`.

use std::io::{ErrorKind, Write as _};
use std::path::Path;

use anyhow::Context as _;

/// `gEfiAuthenticatedVariableGuid`: a store whose variables have the 60-byte header.
const STORE_GUID: [u8; 16] = [
    0x78, 0x2c, 0xf3, 0xaa, 0x7b, 0x94, 0x9a, 0x43, 0xa1, 0x80, 0x2e, 0x14, 0x4e, 0xc3, 0x77, 0x92,
];
/// `gAppleBootVariableGuid`, 7C436110-AB2A-4BBB-A880-FE41995C9F82.
const APPLE_GUID: [u8; 16] = [
    0x10, 0x61, 0x43, 0x7c, 0x2a, 0xab, 0xbb, 0x4b, 0xa8, 0x80, 0xfe, 0x41, 0x99, 0x5c, 0x9f, 0x82,
];
const STORE_HEADER: usize = 28;
const VARIABLE_HEADER: usize = 60;
/// Far more than any OVMF variable store holds.
const MAX_FILE: u64 = 16 << 20;

/// The last panic in the variable store at `path`, if there is one.
pub fn last_panic_in(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(MAX_FILE).read_to_end(&mut bytes).ok()?;
    last_panic(&bytes)
}

/// The last panic in the variable store image `fd`. The firmware marks a variable as deleted and
/// keeps its bytes until it needs the room, so this also finds a panic that macOS has since read
/// and deleted.
pub fn last_panic(fd: &[u8]) -> Option<String> {
    if fd.get(40..44)? != b"_FVH" {
        return None;
    }
    let start = u16::from_le_bytes(fd.get(48..50)?.try_into().ok()?) as usize;
    if fd.get(start..start.checked_add(16)?)? != STORE_GUID {
        return None;
    }
    let size = u32_at(fd, start + 16)?;
    let store = &fd[start..start.saturating_add(size).min(fd.len())];

    let mut last: Vec<u8> = Vec::new();
    // The number the next variable of the same panic has.
    let mut next = None;
    let mut at = STORE_HEADER;
    while store.get(at..at + 2) == Some(&[0xaa, 0x55]) {
        let (Some(name_len), Some(data_len)) = (u32_at(store, at + 36), u32_at(store, at + 40)) else { break };
        let name_at = at + VARIABLE_HEADER;
        let Some(data_at) = name_at.checked_add(name_len) else { break };
        let Some(end) = data_at.checked_add(data_len) else { break };
        let (Some(name), Some(data)) = (store.get(name_at..data_at), store.get(data_at..end)) else { break };
        // Both high bits are cleared once the variable is written completely.
        let written = store[at + 2] & 0xc0 == 0;
        if written
            && store[at + 44..name_at] == APPLE_GUID
            && let Some(number) = panic_number(name)
        {
            if number == 0 {
                last.clear();
                next = Some(0);
            }
            if next == Some(number) {
                last.extend_from_slice(data);
                next = Some(number + 1);
            } else {
                next = None;
            }
        }
        let Some(following) = align(end) else { break };
        at = following;
    }
    let text = unpack(&last);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn u32_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// Each header begins at a multiple of 4 bytes. On x86 the data follows the name without a gap.
fn align(n: usize) -> Option<usize> {
    Some(n.checked_add(3)? & !3)
}

/// The number in a UTF-16 name `AAPL,PanicInfo%04x`.
fn panic_number(name: &[u8]) -> Option<u32> {
    let units = name.as_chunks().0.iter().map(|&c| u16::from_le_bytes(c)).take_while(|&u| u != 0);
    let name: String = char::decode_utf16(units).collect::<Result<_, _>>().ok()?;
    let digits = name.strip_prefix("AAPL,PanicInfo").filter(|d| d.len() == 4)?;
    u32::from_str_radix(digits, 16).ok()
}

/// Eight characters of 7 bits are packed into each 7 bytes, from the low bit up. The text ends at
/// the first zero.
fn unpack(packed: &[u8]) -> String {
    packed
        .as_chunks::<7>()
        .0
        .iter()
        .flat_map(|group| {
            let bits = group.iter().rev().fold(0u64, |bits, &b| bits << 8 | u64::from(b));
            (0..8).map(move |i| (bits >> (7 * i) & 0x7f) as u8)
        })
        .take_while(|&c| c != 0)
        .map(|c| if c.is_ascii_control() && c != b'\n' && c != b'\t' { ' ' } else { c as char })
        .collect()
}

/// The flash block of OVMF, and the size of its event log and of its work area
/// (`OvmfPkgDefines.fdf.inc`).
const BLOCK: usize = 0x1000;
/// `EFI_FIRMWARE_VOLUME_HEADER` with one block map entry and the end entry (`PiFirmwareVolume.h`).
const VOLUME_HEADER: usize = 72;
/// `gEfiSystemNvDataFvGuid` (`SystemNvDataGuid.h`).
const NV_DATA_GUID: [u8; 16] = [
    0x8d, 0x2b, 0xf1, 0xff, 0x96, 0x76, 0x8b, 0x4c, 0xa9, 0x85, 0x27, 0x47, 0x07, 0x5b, 0x4f, 0x50,
];
/// `gEfiVariableGuid`: a store whose variables have the 32-byte header (`VariableFormat.h`).
const PLAIN_STORE_GUID: [u8; 16] = [
    0x16, 0x36, 0xcf, 0xdd, 0x75, 0x32, 0x64, 0x41, 0x98, 0xb6, 0xfe, 0x85, 0x70, 0x7f, 0xfe, 0x7d,
];
const PLAIN_VARIABLE_HEADER: usize = 32;
/// `VARIABLE_STORE_FORMATTED`, `VARIABLE_STORE_HEALTHY` and the reserved fields (`VariableFormat.h`).
const STORE_READY: [u8; 8] = [0x5a, 0xfe, 0, 0, 0, 0, 0, 0];
/// `EFI_FAULT_TOLERANT_WORKING_BLOCK_HEADER` of a valid work area, as `VarStore.fdf.inc` has it. The
/// firmware ignores a work area that begins with anything else (`UpdateWorkingBlock.c`).
const WORK_HEADER: [u8; 32] = [
    0x2b, 0x29, 0x58, 0x9e, 0x68, 0x7c, 0x7d, 0x49, 0xa0, 0xce, 0x65, 0x00, 0xfd, 0x9f, 0x1b, 0x95, //
    0x2c, 0xaf, 0x2c, 0x64, 0xfe, 0xff, 0xff, 0xff, 0xe0, 0x0f, 0, 0, 0, 0, 0, 0,
];
/// The size of `EFI_FAULT_TOLERANT_WRITE_HEADER`, and also of `EFI_FAULT_TOLERANT_WRITE_RECORD`
/// (`SystemNvDataGuid.h`). Both begin with a byte of flags; a flag is set when its bit is 0.
const WORK_ENTRY: usize = 40;
const FLAGS: u8 = 0b111;
/// `HeaderAllocated` and `WritesAllocated` are set, `Complete` is not.
const WRITE_OPEN: u8 = 0b100;
/// `SpareComplete` is set, `BootBlockUpdate` and `DestinationComplete` are not.
const ONLY_SPARE_DONE: u8 = 0b101;
/// `Complete` in the header, `DestinationComplete` in the record.
const DONE: u8 = 0b100;

/// The parts of an `OVMF_VARS.fd`: the live store, one block of event log, one block of work area,
/// and the spare area (`OvmfPkgDefines.fdf.inc`).
struct Layout {
    live: usize,
    spare: usize,
}

/// `FD_SIZE_IN_KB` 4096, and then 2048 and 1024.
const LAYOUTS: [Layout; 2] =
    [Layout { live: 0x40000, spare: 0x42000 }, Layout { live: 0xe000, spare: 0x10000 }];

impl Layout {
    fn of(len: u64) -> Option<&'static Layout> {
        LAYOUTS.iter().find(|l| l.total() as u64 == len)
    }

    const fn work_at(&self) -> usize {
        self.live + BLOCK
    }

    const fn spare_at(&self) -> usize {
        self.live + 2 * BLOCK
    }

    const fn total(&self) -> usize {
        self.spare_at() + self.spare
    }

    /// The file as the OVMF build makes it, without any variable (`VarStore.fdf.inc`).
    fn empty_store(&self) -> Vec<u8> {
        let mut image = vec![0; 16];
        image.extend(NV_DATA_GUID);
        image.extend((self.total() as u64).to_le_bytes());
        image.extend(b"_FVH");
        image.extend(0x0004_feff_u32.to_le_bytes()); // Attributes
        image.extend((VOLUME_HEADER as u16).to_le_bytes());
        image.extend([0, 0]); // Checksum
        image.extend([0, 0, 0, 2]); // ExtHeaderOffset, Reserved, Revision
        image.extend(((self.total() / BLOCK) as u32).to_le_bytes());
        image.extend((BLOCK as u32).to_le_bytes());
        image.extend([0; 8]);
        let checksum = sum16(&image).wrapping_neg();
        image[50..52].copy_from_slice(&checksum.to_le_bytes());

        image.extend(STORE_GUID);
        image.extend(((self.live - VOLUME_HEADER) as u32).to_le_bytes());
        image.extend(STORE_READY);
        image.resize(self.work_at(), 0xff);
        image.extend(WORK_HEADER);
        image.resize(self.total(), 0xff);
        image
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Repair {
    /// The new store was complete in the spare area.
    CopyFinished,
    /// The spare area is damaged, the live store is still complete. OVMF must not copy.
    CopyCancelled,
    /// Both are damaged. The variables in front of the damage in the live store stay.
    PartlyKept,
    /// Nothing could be saved.
    Emptied,
}

/// Repairs the variable store at `path` if OVMF was stopped while it rewrote it, so that the VM can
/// start. Call it only while no QEMU uses the file. Returns a sentence for the user if it changed
/// something. The old file stays beside the new one, as `OVMF_VARS.fd.broken`.
///
/// OVMF does not recover by itself. If the first block of the live store is incomplete, it erases
/// the whole file, with the spare area and the records in it (`InitializeVariableFvHeader` in
/// `QemuFlashFvbServicesRuntimeDxe/FwBlockService.c`), and then stops because it finds no variable
/// store. Else it finishes the copy, but only after it read the incomplete store into its cache
/// (`VariableNonVolatile.c`), and loses variables.
pub fn repair_store(path: &Path) -> anyhow::Result<Option<String>> {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("failed to look at {}", path.display())),
    };
    if !meta.is_file() || Layout::of(meta.len()).is_none() {
        return Ok(None);
    }
    let old = std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    let Some((new, repair)) = repaired(&old) else { return Ok(None) };

    let kept = keep_copy(path, &old, &meta.permissions())
        .with_context(|| format!("failed to keep a copy of the damaged {}", path.display()))?;
    if let Err(e) = crate::config::write_file_atomically(path, &new) {
        // Else every further attempt leaves one more copy of the same file.
        let _ = std::fs::remove_file(path.with_file_name(&kept));
        return Err(e).with_context(|| format!("failed to write the repaired {}", path.display()));
    }
    if std::fs::metadata(path)?.permissions() != meta.permissions() {
        std::fs::set_permissions(path, meta.permissions())
            .with_context(|| format!("failed to set the permissions of {}", path.display()))?;
    }

    let name = file_name(path);
    Ok(Some(match repair {
        Repair::CopyFinished => format!(
            "The VM was stopped while its firmware rewrote the UEFI variables ({name}), so Orchard \
             finished that from the firmware's own copy: no variables were lost, and the incomplete \
             file is kept as {kept}."
        ),
        Repair::CopyCancelled => format!(
            "The VM was stopped while its firmware rewrote the UEFI variables ({name}) and the new copy \
             is damaged, so Orchard kept the variables as they were before: none were lost, and the \
             file with the damaged copy is kept as {kept}."
        ),
        Repair::PartlyKept => format!(
            "The VM was stopped while its firmware rewrote the UEFI variables ({name}) and both copies \
             are damaged, so Orchard kept those it could still read: others may be lost, the startup \
             disk chosen in macOS and its boot arguments may have to be set again, the macOS disk is \
             unchanged, and the damaged file is kept as {kept}."
        ),
        Repair::Emptied => format!(
            "The VM's UEFI variables ({name}) were incomplete and could not be recovered, so Orchard \
             replaced them with an empty set: the startup disk chosen in macOS and its boot arguments \
             have to be set again, the macOS disk is unchanged, and the incomplete file is kept as \
             {kept}."
        ),
    }))
}

/// What the file has to contain instead of `image`, or `None` if it can stay as it is.
fn repaired(image: &[u8]) -> Option<(Vec<u8>, Repair)> {
    let layout = Layout::of(image.len() as u64)?;
    let live = image.get(..layout.live)?;
    let work = image.get(layout.work_at()..layout.spare_at())?;
    let spare = image.get(layout.spare_at()..)?.get(..layout.live)?;

    if let Some(open) = open_copy(work, layout) {
        let spare_is_complete = is_complete(spare, layout);
        if live == spare && spare_is_complete {
            // Only the flags are missing. The firmware makes the same copy again before it accepts
            // a new variable (`InitFtwProtocol` in `FtwMisc.c`), so that changes nothing.
            return None;
        }
        if !spare_is_complete
            && let Some(end) = intact_end(live, layout)
        {
            // The firmware would copy the damaged spare area. The flag that `FtwAbort` sets
            // (`FaultTolerantWrite.c`) prevents that.
            let mut new = image.to_vec();
            new[layout.work_at() + open.header] &= !DONE;
            let repair =
                if is_erased(&live[end..]) { Repair::CopyCancelled } else { Repair::PartlyKept };
            // The firmware trusts the sizes in each header, so nothing damaged may stay.
            new[end..layout.live].fill(0xff);
            return Some((new, repair));
        }
        if spare_is_complete {
            // The same end state as after `FtwRestart` (`FaultTolerantWrite.c`). The next start has
            // nothing to repeat, so it cannot put this store over a newer one.
            let mut new = image.to_vec();
            new[..layout.live].copy_from_slice(spare);
            new[layout.work_at() + open.record] &= !DONE;
            new[layout.work_at() + open.header] &= !DONE;
            new[layout.spare_at()..].fill(0xff);
            return Some((new, Repair::CopyFinished));
        }
    }
    (variables_in(live, layout).is_none()).then(|| (layout.empty_store(), Repair::Emptied))
}

/// Where the work area has the entries of a write.
struct OpenCopy {
    header: usize,
    record: usize,
}

/// The write whose spare area is complete and whose copy to the live store is not. The search is
/// that of `FtwGetLastWriteHeader` (`FtwMisc.c`): past all complete writes. Only the write that
/// `FtwVariableSpace` (`Reclaim.c`) asks for counts: one record, no private data, the whole store.
fn open_copy(work: &[u8], layout: &Layout) -> Option<OpenCopy> {
    if work.get(..WORK_HEADER.len())? != WORK_HEADER {
        return None;
    }
    let mut header = WORK_HEADER.len();
    loop {
        let flags = *work.get(header)?;
        let writes = u64_at(work, header + 24)?;
        let private = u64_at(work, header + 32)?;
        if flags & DONE == 0 {
            let records = private.checked_add(WORK_ENTRY as u64)?.checked_mul(writes)?;
            header = header.checked_add(WORK_ENTRY)?.checked_add(usize::try_from(records).ok()?)?;
            continue;
        }
        let record = header + WORK_ENTRY;
        // Lba, Offset, Length, and RelativeOffset from the spare area back to the live store.
        let expected = [
            0,
            VOLUME_HEADER as u64,
            (layout.live - VOLUME_HEADER) as u64,
            (layout.spare_at() as u64).wrapping_neg(),
        ];
        let is_open = flags & FLAGS == WRITE_OPEN
            && (writes, private) == (1, 0)
            && work.get(record)? & FLAGS == ONLY_SPARE_DONE
            && (0..4).all(|i| u64_at(work, record + 8 + 8 * i) == Some(expected[i]));
        return is_open.then_some(OpenCopy { header, record });
    }
}

/// Where the variable store begins in `volume` and the size of its variable headers, if the firmware
/// accepts the headers of both: `ValidateFvHeader` (`FwBlockService.c`) and `InitRealNonVolatileVariableStore`
/// (`VariableNonVolatile.c`). Without them the VM does not start. It copes with damage behind them.
fn variables_in(volume: &[u8], layout: &Layout) -> Option<(usize, usize)> {
    let header_len = usize::from(u16::from_le_bytes(volume.get(48..50)?.try_into().ok()?));
    let header_ok = volume.get(16..32)? == NV_DATA_GUID
        && u64_at(volume, 32)? == layout.total() as u64
        && volume.get(40..44)? == b"_FVH"
        && volume.get(55)? == &2
        && u32_at(volume, 60)? == BLOCK
        && header_len.is_multiple_of(2)
        && sum16(volume.get(..header_len)?) == 0;
    let store = volume.get(header_len..)?;
    let variable_header = match store.get(..16)? {
        guid if guid == STORE_GUID => VARIABLE_HEADER,
        guid if guid == PLAIN_STORE_GUID => PLAIN_VARIABLE_HEADER,
        _ => return None,
    };
    let store_ok = u32_at(store, 16)? == store.len() && store.get(20..22)? == &STORE_READY[..2];
    (header_ok && store_ok).then_some((header_len, variable_header))
}

/// Whether `volume` is a store as `Reclaim` (`RuntimeDxe/Variable.c`) writes it: variables without a
/// gap, and only erased bytes behind them. More than the flag says, because a PC that loses power
/// can have written the flag to its disk and not the spare area.
fn is_complete(volume: &[u8], layout: &Layout) -> bool {
    intact_end(volume, layout).is_some_and(|end| is_erased(&volume[end..]))
}

/// Where the variables in `volume` end, or where the first damaged one begins. `None` if the firmware
/// does not accept the store at all.
fn intact_end(volume: &[u8], layout: &Layout) -> Option<usize> {
    let (store, header) = variables_in(volume, layout)?;
    let mut at = align(store + STORE_HEADER)?.min(volume.len());
    while volume.get(at..at + 2) == Some(&[0xaa, 0x55]) {
        let Some(end) = variable_end(volume, at, header) else { break };
        let Some(next) = align(end).filter(|&next| next <= volume.len()) else { break };
        // `VAR_ADDED`, alone or with `VAR_IN_DELETED_TRANSITION` (`VariableFormat.h`): in use.
        let in_use = matches!(volume[at + 2], 0x3f | 0x3e);
        // The copy erases and writes whole blocks. One that is erased took a part of this variable.
        let mut blocks = at / BLOCK + 1..end.div_ceil(BLOCK);
        if in_use && blocks.any(|b| volume[b * BLOCK..].iter().take(BLOCK).all(|&b| b == 0xff)) {
            break;
        }
        at = next;
    }
    Some(at)
}

/// The end of the variable at `at`. As for the firmware (`NameSizeOfVariable` in `VariableParsing.c`),
/// one whose header was not written completely has neither name nor data.
fn variable_end(volume: &[u8], at: usize, header: usize) -> Option<usize> {
    const UNSET: usize = u32::MAX as usize;
    // NameSize and DataSize are the last fields before the 16 bytes of VendorGuid.
    let name = u32_at(volume, at + header - 24)?;
    let data = u32_at(volume, at + header - 20)?;
    let begun = volume.get(at + 2)? == &0xff || [name, data, u32_at(volume, at + 4)?].contains(&UNSET);
    if begun { Some(at + header) } else { (at + header).checked_add(name)?.checked_add(data) }
}

fn is_erased(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| b == 0xff)
}

/// Writes `bytes` beside `path` under the first free name of `<name>.broken`, `<name>.broken.2` and
/// so on, and returns that name.
fn keep_copy(path: &Path, bytes: &[u8], permissions: &std::fs::Permissions) -> std::io::Result<String> {
    let first = format!("{}.broken", file_name(path));
    let mut name = first.clone();
    let mut number = 1u32;
    loop {
        let copy = path.with_file_name(&name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&copy) {
            Ok(mut file) => {
                let written = file.write_all(bytes).and_then(|()| file.sync_all());
                drop(file);
                return match written.and_then(|()| std::fs::set_permissions(&copy, permissions.clone())) {
                    Ok(()) => Ok(name),
                    Err(e) => {
                        let _ = std::fs::remove_file(&copy);
                        Err(e)
                    }
                };
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists && number < u32::MAX => {
                number += 1;
                name = format!("{first}.{number}");
            }
            Err(e) => return Err(e),
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(|| "OVMF_VARS.fd".into(), |n| n.to_string_lossy().into_owned())
}

/// `CalculateSum16`: a valid volume header sums to 0 (`PiFirmwareVolume.h`).
fn sum16(b: &[u8]) -> u16 {
    b.as_chunks().0.iter().fold(0, |sum, &pair| sum.wrapping_add(u16::from_le_bytes(pair)))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIVE: u8 = 0x3f;
    const DELETED: u8 = 0x3c;

    fn pack(text: &str) -> Vec<u8> {
        let mut text = text.as_bytes().to_vec();
        text.resize(text.len().next_multiple_of(8), 0);
        text.chunks(8)
            .flat_map(|c| {
                let bits = c.iter().rev().fold(0u64, |bits, &b| bits << 7 | u64::from(b));
                bits.to_le_bytes()[..7].to_vec()
            })
            .collect()
    }

    fn variable(state: u8, guid: [u8; 16], name: &str, data: &[u8]) -> Vec<u8> {
        let name: Vec<u8> = name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        let mut v = vec![0xaa, 0x55, state, 0];
        v.resize(36, 0);
        v.extend((name.len() as u32).to_le_bytes());
        v.extend((data.len() as u32).to_le_bytes());
        v.extend(guid);
        v.extend(name);
        v.extend(data);
        v.resize(v.len().next_multiple_of(4), 0xff);
        v
    }

    fn image(variables: &[Vec<u8>]) -> Vec<u8> {
        let mut fd = vec![0; 72];
        fd[40..44].copy_from_slice(b"_FVH");
        fd[48] = 72;
        fd.extend(STORE_GUID);
        fd.extend(8192u32.to_le_bytes());
        fd.extend([0x5a, 0xfe, 0, 0, 0, 0, 0, 0]);
        fd.extend(variables.concat());
        fd.resize(16384, 0xff);
        fd
    }

    /// A panic over several variables, cut where the packed groups do not end.
    fn panic(state: u8, text: &str) -> Vec<Vec<u8>> {
        let packed = pack(text);
        let parts = packed.chunks(10).enumerate();
        parts.map(|(i, d)| variable(state, APPLE_GUID, &format!("AAPL,PanicInfo{i:04x}"), d)).collect()
    }

    #[test]
    fn reads_the_last_panic_also_after_macos_deleted_it() {
        let old = "panic(cpu 0 caller 0x1): an older one, with more text than the last";
        let new = "panic(cpu 1 caller 0xffffff80): \"Non-monotonic time\"\nline 2";
        let mut vars = vec![variable(LIVE, APPLE_GUID, "boot-args", b"-v")];
        vars.extend(panic(DELETED, old));
        vars.push(variable(LIVE, [7; 16], "AAPL,PanicInfo0000", &pack("not Apple's")));
        assert_eq!(last_panic(&image(&vars)).as_deref(), Some(old));
        vars.extend(panic(DELETED, new));
        assert_eq!(last_panic(&image(&vars)).as_deref(), Some(new));
    }

    /// `AAPL,PanicInfo0000` as `virt-fw-vars` writes it into Ubuntu's `OVMF_VARS_4M.fd`: the name
    /// takes 38 bytes, and the data begins right after it.
    #[test]
    fn data_follows_the_name_without_a_gap() {
        let v = variable(LIVE, APPLE_GUID, "AAPL,PanicInfo0000", &pack("panic(cp"));
        assert_eq!(v[36..44], [38, 0, 0, 0, 7, 0, 0, 0]);
        assert_eq!(v[60 + 38..60 + 45], [0xf0, 0xb0, 0x3b, 0x3d, 0x46, 0x8d, 0xe1]);
        assert_eq!(last_panic(&image(&[v])).as_deref(), Some("panic(cp"));
    }

    #[test]
    fn a_store_without_a_panic_has_none() {
        assert_eq!(last_panic(&image(&[])), None);
        assert_eq!(last_panic(&image(&[variable(LIVE, APPLE_GUID, "boot-args", b"-v")])), None);
        // The write of the variable never finished.
        assert_eq!(last_panic(&image(&panic(0x7f, "panic"))), None);
        assert_eq!(last_panic(b"QFI\xfb"), None);
        assert_eq!(last_panic(&[]), None);
    }

    #[test]
    fn a_damaged_store_does_not_break_the_report() {
        let whole = image(&panic(LIVE, "panic(cpu 0): a text over some variables"));
        for len in 0..600 {
            last_panic(&whole[..len]);
        }
        for at in 0..600 {
            let mut fd = whole.clone();
            fd[at] ^= 0xff;
            last_panic(&fd);
            fd[at..at + 4].fill(0xff);
            last_panic(&fd);
        }
    }

    #[test]
    fn control_characters_do_not_reach_the_report() {
        assert_eq!(unpack(&pack("a\u{1b}[31mb\tc\nd")), "a [31mb\tc\nd");
    }

    /// A folder of its own for a test, removed afterwards.
    struct Folder(std::path::PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("wsm-uefi-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Folder(dir)
        }

        fn vars(&self, image: &[u8]) -> std::path::PathBuf {
            let path = self.0.join("OVMF_VARS.fd");
            std::fs::write(&path, image).unwrap();
            path
        }

        fn names(&self) -> Vec<String> {
            let entries = std::fs::read_dir(&self.0).unwrap();
            let mut names: Vec<_> =
                entries.map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Enough variables to fill more than one block, so that a cut can also hit them.
    fn some_variables(seed: u8) -> Vec<u8> {
        let mut all = variable(LIVE, APPLE_GUID, "boot-args", &[seed; 20]);
        for i in 0..12u8 {
            all.extend(variable(LIVE, [i; 16], &format!("Boot{i:04x}"), &[seed ^ i; 701]));
        }
        all
    }

    fn with_variables(layout: &Layout, variables: &[u8]) -> Vec<u8> {
        let mut image = layout.empty_store();
        let start = VOLUME_HEADER + STORE_HEADER;
        image[start..start + variables.len()].copy_from_slice(variables);
        image
    }

    /// The entries of one rewrite of the store: `FtwAllocate` and `FtwWrite`.
    fn work_entries(layout: &Layout, header: u8, record: u8) -> Vec<u8> {
        let mut e = vec![0xff; 80];
        e[0] = header;
        e[4..20].fill(0x11);
        e[24..32].copy_from_slice(&1u64.to_le_bytes());
        e[32..40].fill(0);
        e[40] = record;
        e[48..56].fill(0);
        e[56..64].copy_from_slice(&72u64.to_le_bytes());
        e[64..72].copy_from_slice(&(layout.live as u64 - 72).to_le_bytes());
        e[72..80].copy_from_slice(&(-(layout.live as i64 + 0x2000)).to_le_bytes());
        e
    }

    /// The file at the moment when the spare area is complete, and the live store that it is for.
    /// Two earlier rewrites are in the work area.
    fn before_the_copy(layout: &Layout) -> (Vec<u8>, Vec<u8>) {
        let mut image = with_variables(layout, &some_variables(1));
        let new = with_variables(layout, &some_variables(2))[..layout.live].to_vec();
        let mut work = work_entries(layout, 0xf8, 0xf9);
        work.extend(work_entries(layout, 0xf8, 0xff)); // aborted
        work.extend(work_entries(layout, 0xfc, 0xfd));
        let at = layout.work_at() + 32;
        image[at..at + work.len()].copy_from_slice(&work);
        image[layout.spare_at()..][..layout.live].copy_from_slice(&new);
        (image, new)
    }

    #[test]
    fn the_empty_store_is_the_one_of_the_ovmf_build() {
        // File size, checksum and store size, from `VarStore.fdf.inc`.
        let expected = [(0x84000, 0xb8af_u16, 0x3ffb8), (0x20000, 0xf919, 0xdfb8)];
        for (layout, (len, checksum, store)) in LAYOUTS.iter().zip(expected) {
            let image = layout.empty_store();
            assert_eq!(image.len(), len);
            assert_eq!(image[50..52], checksum.to_le_bytes());
            assert_eq!(u32_at(&image, 72 + 16), Some(store));
            assert!(is_complete(&image[..layout.live], layout));
            assert_eq!(repaired(&image), None);
        }
    }

    #[test]
    fn an_intact_store_stays_as_it_is() {
        for layout in &LAYOUTS {
            let image = with_variables(layout, &some_variables(1));
            let dir = Folder::new("intact");
            let path = dir.vars(&image);
            assert_eq!(repair_store(&path).unwrap(), None);
            assert_eq!(std::fs::read(&path).unwrap(), image);
            assert_eq!(dir.names(), ["OVMF_VARS.fd"]);
        }
    }

    #[test]
    fn a_copy_cut_anywhere_is_finished() {
        for layout in &LAYOUTS {
            let (before, new) = before_the_copy(layout);
            let blocks = layout.live / BLOCK;
            // The firmware first erases each block and then writes each block.
            let mut cuts = vec![before.clone()];
            for n in [1, 2, blocks - 1, blocks] {
                let mut image = before.clone();
                image[..n * BLOCK].fill(0xff);
                cuts.push(image);
            }
            for written in [1, 40, 80, BLOCK / 2, BLOCK, BLOCK + 100, 2 * BLOCK] {
                let mut image = before.clone();
                image[..layout.live].fill(0xff);
                image[..written].copy_from_slice(&new[..written]);
                cuts.push(image);
            }
            for (i, image) in cuts.iter().enumerate() {
                let (after, repair) = repaired(image).unwrap_or_else(|| panic!("cut {i}"));
                assert_eq!(repair, Repair::CopyFinished, "cut {i}");
                assert!(after[..layout.live] == new, "cut {i}");
                // The firmware has nothing to repeat, and finds its flags and spare area as usual.
                let work = &after[layout.work_at()..layout.spare_at()];
                assert!(open_copy(work, layout).is_none());
                assert_eq!((work[32 + 160], work[32 + 200]), (0xf8, 0xf9));
                assert!(after[layout.spare_at()..].iter().all(|&b| b == 0xff));
                assert_eq!(repaired(&after), None, "cut {i}");
            }
        }
    }

    #[test]
    fn a_complete_copy_without_its_flag_is_left_to_the_firmware() {
        for layout in &LAYOUTS {
            let (mut image, new) = before_the_copy(layout);
            image[..layout.live].copy_from_slice(&new);
            assert_eq!(repaired(&image), None);
        }
    }

    /// Spare areas that lack a block although the flag says that they are complete.
    fn damaged_spares(before: &[u8], layout: &Layout) -> [Vec<u8>; 3] {
        // The headers, some variables, and the end of the last variable.
        [0, 1, 2].map(|block| {
            let mut image = before.to_vec();
            image[layout.spare_at() + block * BLOCK..][..BLOCK].fill(0xff);
            image
        })
    }

    #[test]
    fn an_unfinished_spare_area_is_not_used() {
        for layout in &LAYOUTS {
            let (before, _) = before_the_copy(layout);
            let record = layout.work_at() + 32 + 200;
            let mut unflagged = before.clone();
            unflagged[record] = 0xff;
            let mut other_target = before.clone();
            other_target[record + 8] = 1;
            let mut no_work_area = before.clone();
            no_work_area[layout.work_at()..layout.spare_at()].fill(0xff);
            let not_open = [unflagged, other_target, no_work_area];
            for (i, image) in not_open.iter().enumerate() {
                assert_eq!(repaired(image), None, "the firmware does not copy, case {i}");
            }
            let mut images = damaged_spares(&before, layout).to_vec();
            images.extend(not_open);
            for (i, mut image) in images.into_iter().enumerate() {
                image[..layout.live].fill(0xff);
                let (after, repair) = repaired(&image).unwrap();
                assert_eq!(repair, Repair::Emptied, "case {i}");
                assert!(after == layout.empty_store());
            }
        }
    }

    #[test]
    fn a_damaged_spare_area_cannot_replace_a_good_store() {
        for layout in &LAYOUTS {
            let (before, _) = before_the_copy(layout);
            for (i, image) in damaged_spares(&before, layout).iter().enumerate() {
                let (after, repair) = repaired(image).unwrap_or_else(|| panic!("case {i}"));
                assert_eq!(repair, Repair::CopyCancelled, "case {i}");
                // The one flag is all that changes.
                let mut expected = image.clone();
                assert_eq!(expected[layout.work_at() + 32 + 160], 0xfc);
                expected[layout.work_at() + 32 + 160] = 0xf8;
                assert!(after == expected, "case {i}");
                assert!(open_copy(&after[layout.work_at()..layout.spare_at()], layout).is_none());
                assert_eq!(repaired(&after), None, "case {i}");
            }
        }
    }

    #[test]
    fn of_two_damaged_stores_the_readable_variables_stay() {
        // `some_variables`: 100 bytes at 100, then 780 bytes each. The fifth of those ends in the
        // second block.
        let (cut_at, all_end) = (200 + 4 * 780, 200 + 12 * 780);
        for layout in &LAYOUTS {
            let (before, _) = before_the_copy(layout);
            let mut stray = before.clone();
            stray[layout.live - 16] = 0;
            let mut erased = before.clone();
            erased[BLOCK..layout.live].fill(0xff);
            // Only the block with the last 4 bytes of a variable is missing, others follow.
            let mut hole = before.clone();
            hole[BLOCK..2 * BLOCK].fill(0xff);
            let mut too_long = before.clone();
            too_long[200 + 2 * 780 + 40..][..4].copy_from_slice(&0x7fff_fff0_u32.to_le_bytes());
            let mut nothing = before.clone();
            nothing[100 + 36..104 + 36].copy_from_slice(&0x7fff_fff0_u32.to_le_bytes());
            let cases = [
                (stray, all_end),
                (erased, cut_at),
                (hole, cut_at),
                (too_long, 200 + 2 * 780),
                (nothing, 100),
            ];
            for (i, (live, end)) in cases.iter().enumerate() {
                for image in damaged_spares(live, layout) {
                    let (after, repair) = repaired(&image).unwrap_or_else(|| panic!("case {i}"));
                    assert_eq!(repair, Repair::PartlyKept, "case {i}");
                    assert!(after[..*end] == before[..*end], "case {i}");
                    assert!(is_erased(&after[*end..layout.live]), "case {i}");
                    assert!(is_complete(&after[..layout.live], layout), "case {i}");
                    assert_eq!(repaired(&after), None, "case {i}");
                }
            }
        }
    }

    /// QEMU ended while the firmware added a variable. The next one follows as the firmware puts it.
    #[test]
    fn a_variable_that_was_never_written_is_no_damage() {
        for layout in &LAYOUTS {
            let mut variables = some_variables(1);
            let mut begun = variable(0xff, [3; 16], "begun", &[]);
            begun[40..44].copy_from_slice(&5000u32.to_le_bytes());
            begun.truncate(60);
            variables.extend(begun);
            variables.extend(variable(LIVE, [4; 16], "next", b"data"));
            // The header is there, the data is not.
            variables.extend(variable(0x7f, [5; 16], "without data", &[0xff; 6000]));
            let image = with_variables(layout, &variables);
            assert!(is_complete(&image[..layout.live], layout));
        }
    }

    #[test]
    fn a_store_that_the_firmware_does_not_accept_is_emptied() {
        for layout in &LAYOUTS {
            for fill in [0xff, 0] {
                let (after, repair) = repaired(&vec![fill; layout.total()]).unwrap();
                assert_eq!(repair, Repair::Emptied);
                assert!(after == layout.empty_store());
                assert_eq!(repaired(&after), None);
            }
            // After its own attempt the firmware leaves a good volume header and no store header.
            let mut image = layout.empty_store();
            image[VOLUME_HEADER..].fill(0xff);
            assert_eq!(repaired(&image).unwrap().1, Repair::Emptied);
        }
    }

    #[test]
    fn damage_that_the_firmware_copes_with_stays() {
        for layout in &LAYOUTS {
            let mut image = with_variables(layout, &some_variables(1));
            image[BLOCK..layout.live].fill(0xff);
            assert_eq!(repaired(&image), None);
        }
    }

    #[test]
    fn a_store_with_plain_variables_is_understood() {
        let layout = &LAYOUTS[1];
        let mut image = layout.empty_store();
        image[72..88].copy_from_slice(&PLAIN_STORE_GUID);
        let mut v = vec![0xaa, 0x55, LIVE, 0, 7, 0, 0, 0, 4, 0, 0, 0, 5, 0, 0, 0];
        v.extend([9; 16]);
        v.extend([b'a', 0, 0, 0, 1, 2, 3, 4, 5]);
        image[100..100 + v.len()].copy_from_slice(&v);
        assert!(is_complete(&image[..layout.live], layout));
        image[100 + v.len() + 3] = 0;
        assert!(!is_complete(&image[..layout.live], layout));
    }

    #[test]
    fn the_file_is_replaced_once_and_the_old_ones_are_kept() {
        let layout = &LAYOUTS[0];
        let (mut cut, new) = before_the_copy(layout);
        cut[..layout.live].fill(0xff);
        let dir = Folder::new("kept");
        let path = dir.vars(&cut);
        std::fs::write(dir.0.join("OVMF_VARS.fd.broken"), b"earlier").unwrap();

        let said = repair_store(&path).unwrap().unwrap();
        assert!(said.contains("no variables were lost"), "{said}");
        assert!(said.ends_with("kept as OVMF_VARS.fd.broken.2."), "{said}");
        let after = std::fs::read(&path).unwrap();
        assert!(after[..layout.live] == new);
        assert_eq!(repair_store(&path).unwrap(), None);
        assert!(std::fs::read(&path).unwrap() == after);

        let erased = vec![0xff; layout.total()];
        std::fs::write(&path, &erased).unwrap();
        let said = repair_store(&path).unwrap().unwrap();
        assert!(said.contains("startup disk") && said.contains("boot arguments"), "{said}");
        assert!(said.ends_with("kept as OVMF_VARS.fd.broken.3."), "{said}");
        assert_eq!(repair_store(&path).unwrap(), None);

        let (before, _) = before_the_copy(layout);
        let [mut image, ..] = damaged_spares(&before, layout);
        for (says, number) in [("none were lost", 4), ("others may be lost", 5)] {
            std::fs::write(&path, &image).unwrap();
            let said = repair_store(&path).unwrap().unwrap();
            assert!(said.contains(says), "{said}");
            assert!(said.ends_with(&format!("kept as OVMF_VARS.fd.broken.{number}.")), "{said}");
            assert_eq!(repair_store(&path).unwrap(), None);
            let kept = dir.0.join(format!("OVMF_VARS.fd.broken.{number}"));
            assert!(std::fs::read(kept).unwrap() == image);
            image[layout.live - 16] = 0;
        }

        assert_eq!(std::fs::read(dir.0.join("OVMF_VARS.fd.broken")).unwrap(), b"earlier");
        assert!(std::fs::read(dir.0.join("OVMF_VARS.fd.broken.2")).unwrap() == cut);
        assert!(std::fs::read(dir.0.join("OVMF_VARS.fd.broken.3")).unwrap() == erased);
        assert_eq!(dir.names().len(), 6);
    }

    #[cfg(unix)]
    #[test]
    fn the_permissions_stay() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = Folder::new("mode");
        let path = dir.vars(&vec![0xff; LAYOUTS[1].total()]);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        repair_store(&path).unwrap().unwrap();
        for name in dir.names() {
            let mode = std::fs::metadata(dir.0.join(&name)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
        }
    }

    #[test]
    fn other_files_stay_as_they_are() {
        let dir = Folder::new("other");
        assert_eq!(repair_store(&dir.0.join("missing.fd")).unwrap(), None);
        assert_eq!(repair_store(&dir.0).unwrap(), None);
        for len in [0, 1, 0x1ffff, 0x20001, 0x83fff, 0x84001] {
            let path = dir.vars(&vec![0xff; len]);
            assert_eq!(repair_store(&path).unwrap(), None);
            assert_eq!(std::fs::metadata(&path).unwrap().len(), len as u64);
        }
        assert_eq!(dir.names(), ["OVMF_VARS.fd"]);
    }

    #[test]
    fn no_input_makes_the_repair_panic() {
        // xorshift, so that each run has the same bytes.
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for layout in &LAYOUTS {
            let (before, _) = before_the_copy(layout);
            for len in (0..200).chain([layout.live, layout.work_at() + 50, before.len() - 1]) {
                assert_eq!(repaired(&before[..len]), None);
                open_copy(&before[layout.work_at()..][..len.min(BLOCK)], layout);
                is_complete(&before[..len], layout);
                is_complete(&before[layout.spare_at()..][..len.min(layout.live)], layout);
            }
            let noise: Vec<u8> = (0..layout.total()).map(|_| random() as u8).collect();
            assert_eq!(repaired(&noise).unwrap().1, Repair::Emptied);

            // Noise where the sizes and flags are, in an otherwise good file.
            for _ in 0..300 {
                let mut image = before.clone();
                let area = [0, layout.work_at(), layout.spare_at()][random() as usize % 3];
                for _ in 0..1 + random() % 4 {
                    let at = area + random() as usize % 400;
                    let value = [random(), u64::MAX, 0, 1 << 63][random() as usize % 4];
                    let len = 1 + random() as usize % 8;
                    image[at..at + len].copy_from_slice(&value.to_le_bytes()[..len]);
                }
                if let Some((after, _)) = repaired(&image) {
                    assert_eq!(after.len(), image.len());
                    assert_eq!(repaired(&after), None);
                }
            }
        }
    }

    /// For a check by hand against a real OVMF: `ORCHARD_VARS=<file> cargo test -p wsm-core --
    /// --ignored repair_the_file_named`.
    #[test]
    #[ignore = "changes the file named in ORCHARD_VARS"]
    fn repair_the_file_named_in_the_environment() {
        let path = std::env::var_os("ORCHARD_VARS").expect("ORCHARD_VARS");
        println!("{:?}", repair_store(Path::new(&path)).unwrap());
    }
}
