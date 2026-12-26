//! Reads the text of macOS's last kernel panic from the VM's UEFI variables (`OVMF_VARS.fd`).
//!
//! Before it restarts, the kernel of an Intel macOS leaves the panic there, as `AAPL,PanicInfo0000`
//! and so on. When macOS panics before it has its disk, or while it is being installed, the text is
//! nowhere else. The names and the packing are those that OpenCorePkg documents
//! (`AppleVariable.h`, `ApplePanic.c`); the layout of the store is EDK2's `VariableFormat.h`.

use std::path::Path;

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
    let units = name.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0);
    let name: String = char::decode_utf16(units).collect::<Result<_, _>>().ok()?;
    let digits = name.strip_prefix("AAPL,PanicInfo").filter(|d| d.len() == 4)?;
    u32::from_str_radix(digits, 16).ok()
}

/// Eight characters of 7 bits are packed into each 7 bytes, from the low bit up. The text ends at
/// the first zero.
fn unpack(packed: &[u8]) -> String {
    packed
        .chunks_exact(7)
        .flat_map(|group| {
            let bits = group.iter().rev().fold(0u64, |bits, &b| bits << 8 | u64::from(b));
            (0..8).map(move |i| (bits >> (7 * i) & 0x7f) as u8)
        })
        .take_while(|&c| c != 0)
        .map(|c| if c.is_ascii_control() && c != b'\n' && c != b'\t' { ' ' } else { c as char })
        .collect()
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
}
