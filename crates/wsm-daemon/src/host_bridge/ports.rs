//! Host TCP listening-port discovery for `GET /<token>/host-ports` (lets the guest forward
//! `localhost:<port>` to host dev servers).

use std::time::Duration;

/// Well-known system ports, never offered to the guest.
pub(super) const INTERNAL_EXCLUDED_PORTS: [u16; 5] = [22, 53, 135, 139, 445];

/// How often a waiting `/host-ports` request looks at the ports again.
pub(super) const WAIT_CHECK: Duration = Duration::from_secs(1);

/// Longest time a `/host-ports` request may wait for a change.
const MAX_WAIT: Duration = Duration::from_secs(25);

/// The `wait` (seconds) and `known` (comma-separated ports) of a `/host-ports` query. Without
/// both, or with anything that does not parse, the request is answered at once.
pub(super) fn parse_wait(query: &str) -> (Duration, Option<Vec<u16>>) {
    let value = |name: &str| {
        query.split('&').find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == name).map(|(_, v)| v))
    };
    let wait = value("wait").and_then(|v| v.parse().ok()).map_or(Duration::ZERO, Duration::from_secs);
    let known = value("known").and_then(|v| {
        let mut ports = v
            .split(',')
            .filter(|p| !p.is_empty())
            .map(|p| p.parse::<u16>().ok())
            .collect::<Option<Vec<_>>>()?;
        ports.sort_unstable();
        ports.dedup();
        Some(ports)
    });
    (wait.min(MAX_WAIT), known)
}

/// Highest instance index `wsm --import` hands out (see `next_instance_index` in wsm-cli).
const MAX_INSTANCE_INDEX: u16 = 99;

/// True for every port any Orchard instance may use (`DaemonConfig::for_instance`): the
/// 10-port block `47900 + 10 * index` (control, guest agent, QMP, drops, WebDAV, ...), VNC
/// `5900..=5999`, and WebDriver (`4444` for the default instance, `44440 + index` otherwise).
/// Mirroring any of these into macOS would hand the guest the host's unauthenticated QMP
/// monitor or VNC console, so they are excluded for all instances, not just the running one.
pub(super) fn is_orchard_port(p: u16) -> bool {
    let blocks_end = 47900 + 10 * MAX_INSTANCE_INDEX + 9;
    (47900..=blocks_end).contains(&p)
        || (5900..=5999).contains(&p)
        || p == 4444
        || (44441..=44440 + MAX_INSTANCE_INDEX).contains(&p)
}

/// Sorted, deduplicated host TCP listening ports in `1024..49152` that are neither Orchard's
/// own (see [`is_orchard_port`]) nor in `excluded`. Blocking: call from `spawn_blocking`.
pub(super) fn listening_host_ports(excluded: &[u16]) -> Vec<u16> {
    filter_ports(raw_listening_ports(), excluded)
}

fn filter_ports(raw: Vec<u16>, excluded: &[u16]) -> Vec<u16> {
    let mut ports: Vec<u16> = raw
        .into_iter()
        .filter(|p| (1024..49152).contains(p) && !is_orchard_port(*p) && !excluded.contains(p))
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// Port of a `host:port` address string (`None` for Unix socket paths and unparsable values).
pub(super) fn addr_port(addr: &str) -> Option<u16> {
    let (_, port) = addr.trim().rsplit_once(':')?;
    port.parse().ok()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_needs_a_valid_list_of_known_ports() {
        assert_eq!(parse_wait(""), (Duration::ZERO, None));
        assert_eq!(parse_wait("wait=20&known=8080,3000,3000"), (Duration::from_secs(20), Some(vec![3000, 8080])));
        assert_eq!(parse_wait("known=&wait=5"), (Duration::from_secs(5), Some(vec![])));
        assert_eq!(parse_wait("wait=9999&known=1"), (MAX_WAIT, Some(vec![1])));
        assert_eq!(parse_wait("wait=20&known=80,x").1, None);
        assert_eq!(parse_wait("wait=-1&known=99999"), (Duration::ZERO, None));
    }

    #[test]
    fn every_instance_block_is_excluded() {
        for index in 0..=MAX_INSTANCE_INDEX {
            let d = wsm_core::DaemonConfig::for_instance(index);
            let mut own = vec![d.webdriver_port, d.vnc_port(), d.bridge_drops_port, d.bridge_webdav_port];
            own.extend([&d.control_addr, &d.guest_agent_addr, &d.qmp_addr].map(|a| addr_port(a).unwrap()));
            for p in own {
                assert!(is_orchard_port(p), "instance {index}: port {p}");
            }
            let base = 47900 + 10 * index;
            assert!((base..base + 10).all(is_orchard_port), "instance {index}");
        }
        for p in [5900, 5901, 5999, 47911, 47912, 48899, 44441, 44539] {
            assert!(is_orchard_port(p), "{p}");
        }
        for p in [3000, 5173, 8080, 5899, 6000, 44440, 44540, 48900] {
            assert!(!is_orchard_port(p), "{p}");
        }
    }

    #[test]
    fn filter_drops_orchard_and_explicit_ports() {
        let raw = vec![8080, 47912, 5901, 3000, 3000, 9000, 44442, 80, 50000];
        assert_eq!(filter_ports(raw, &[9000]), vec![3000, 8080]);
    }

    #[test]
    fn addr_ports() {
        assert_eq!(addr_port("127.0.0.1:47912"), Some(47912));
        assert_eq!(addr_port("[::1]:5901"), Some(5901));
        assert_eq!(addr_port("/run/wsm/control.sock"), None);
    }
}
