//! Host TCP listening-port discovery for `GET /<token>/host-ports` (lets the guest forward
//! `localhost:<port>` to host dev servers).

/// Well-known system ports and Orchard's own services, never offered to the guest.
pub(super) const INTERNAL_EXCLUDED_PORTS: [u16; 18] = [
    22, 53, 135, 139, 445, 4444, 5900, 47900, 47901, 47902, 47903, 47904, 47905, 47906, 47907,
    47908, 47909, 47910,
];

/// Sorted, deduplicated host TCP listening ports in `1024..49152` not in `excluded`.
/// Blocking: call from `spawn_blocking`.
pub(super) fn listening_host_ports(excluded: &[u16]) -> Vec<u16> {
    let mut ports: Vec<u16> = raw_listening_ports()
        .into_iter()
        .filter(|p| (1024..49152).contains(p) && !excluded.contains(p))
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

#[cfg(target_os = "linux")]
fn raw_listening_ports() -> Vec<u16> {
    let mut ports = Vec::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        if let Ok(text) = std::fs::read_to_string(path) {
            ports.extend(parse_proc_net_tcp(&text));
        }
    }
    ports
}

/// Parse `/proc/net/tcp{,6}`: state `0A` is LISTEN, local address is `HEXADDR:HEXPORT`.
#[cfg(any(target_os = "linux", test))]
pub(super) fn parse_proc_net_tcp(text: &str) -> Vec<u16> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let mut cols = line.split_whitespace();
            let local = cols.nth(1)?;
            let state = cols.nth(1)?;
            if state != "0A" {
                return None;
            }
            let (_, port) = local.rsplit_once(':')?;
            u16::from_str_radix(port, 16).ok()
        })
        .collect()
}

#[cfg(windows)]
fn raw_listening_ports() -> Vec<u16> {
    use windows::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6TABLE_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
        TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6};

    /// Fetch the raw table for one address family (retrying if it grows between calls).
    fn table(af: u32) -> Option<Vec<u64>> {
        let mut size = 0u32;
        for _ in 0..4 {
            // u64 storage keeps the buffer 8-byte aligned for the table structs.
            let mut buf = vec![0u64; (size as usize).div_ceil(8).max(1)];
            let mut len = (buf.len() * 8) as u32;
            // SAFETY: buf is valid for `len` bytes; the API writes at most `len` bytes and
            // updates `len` to the required size when the buffer is too small.
            let rc = unsafe {
                GetExtendedTcpTable(
                    Some(buf.as_mut_ptr().cast()),
                    &mut len,
                    false,
                    af,
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                )
            };
            match rc {
                0 => return Some(buf),
                122 /* ERROR_INSUFFICIENT_BUFFER */ => size = len,
                _ => return None,
            }
        }
        None
    }

    let mut ports = Vec::new();
    if let Some(buf) = table(AF_INET.0 as u32) {
        // SAFETY: the API filled the buffer with a MIB_TCPTABLE_OWNER_PID of dwNumEntries rows.
        unsafe {
            let t = &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
            let rows = std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize);
            ports.extend(rows.iter().map(|r| u16::from_be(r.dwLocalPort as u16)));
        }
    }
    if let Some(buf) = table(AF_INET6.0 as u32) {
        // SAFETY: as above, for MIB_TCP6TABLE_OWNER_PID.
        unsafe {
            let t = &*(buf.as_ptr() as *const MIB_TCP6TABLE_OWNER_PID);
            let rows = std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize);
            ports.extend(rows.iter().map(|r| u16::from_be(r.dwLocalPort as u16)));
        }
    }
    ports
}

#[cfg(not(any(windows, target_os = "linux")))]
fn raw_listening_ports() -> Vec<u16> {
    Vec::new()
}
