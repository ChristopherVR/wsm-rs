//! Host port preflight: make sure every loopback port an instance uses can be opened before
//! QEMU and wsmd start, and move a taken or OS-reserved port to a free alternative.
//!
//! On Windows, Hyper-V, WSL2 and WinNAT reserve blocks of TCP ports (`netsh int ipv4 show
//! excludedportrange protocol=tcp`), usually in steps of 100. A port inside such a block cannot
//! be bound even though nothing listens on it, and QEMU then fails with an opaque error. The
//! search therefore tries the default first and then steps by 100, which also steps out of the
//! reserved block. The approach follows WSM's SSH port move (PR #118).

use std::collections::BTreeSet;

use crate::config::DaemonConfig;

/// An inclusive range of ports the OS reserved (Windows excluded port range).
pub type PortRange = (u16, u16);

/// How far each new candidate is from the previous one (Hyper-V / WinNAT reserve blocks of 100).
pub const PORT_STEP: u16 = 100;

/// Ports from here up are Windows' default dynamic range, which the OS hands out and reserves at
/// will; a search that starts below it stays below it.
const DYNAMIC_RANGE_START: u16 = 49152;

/// One of the ports an instance uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortRole {
    Control,
    GuestAgent,
    Qmp,
    Vnc,
    WebDriver,
    BridgeDrops,
    BridgeWebdav,
}

impl PortRole {
    pub fn label(self) -> &'static str {
        match self {
            PortRole::Control => "wsmd control",
            PortRole::GuestAgent => "orchard-agent",
            PortRole::Qmp => "QEMU QMP",
            PortRole::Vnc => "VNC display",
            PortRole::WebDriver => "WebDriver (safaridriver)",
            PortRole::BridgeDrops => "host bridge file drops",
            PortRole::BridgeWebdav => "host bridge WebDAV",
        }
    }

    /// The config key that holds this port, for messages.
    pub fn config_key(self) -> &'static str {
        match self {
            PortRole::Control => "daemon.control_addr",
            PortRole::GuestAgent => "daemon.guest_agent_addr",
            PortRole::Qmp => "daemon.qmp_addr",
            PortRole::Vnc => "daemon.vnc_addr",
            PortRole::WebDriver => "daemon.webdriver_port",
            PortRole::BridgeDrops => "daemon.bridge_drops_port",
            PortRole::BridgeWebdav => "daemon.bridge_webdav_port",
        }
    }
}

/// A port that had to move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortMove {
    pub role: PortRole,
    pub from: u16,
    pub to: u16,
    /// Why the old port could not be used.
    pub reason: PortProblem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortProblem {
    /// Another program listens on it.
    InUse,
    /// Inside a range Windows reserved (Hyper-V, WSL2, WinNAT).
    Excluded,
}

impl std::fmt::Display for PortMove {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let why = match self.reason {
            PortProblem::InUse => "in use by another program",
            PortProblem::Excluded => "reserved by Windows (excluded port range)",
        };
        write!(
            f,
            "{} port {} is {why}; using {} ({})",
            self.role.label(),
            self.from,
            self.to,
            self.role.config_key()
        )
    }
}

/// A port preflight could not fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortFailure {
    pub role: PortRole,
    pub port: u16,
}

/// Parse `host:port` (IPv4, `localhost`, or `[v6]:port`) into its port. `None` for anything
/// that is not a TCP address (for example a Unix socket path).
pub fn tcp_port_of(addr: &str) -> Option<u16> {
    let (host, port) = addr.trim().rsplit_once(':')?;
    if host.is_empty() || host.contains('/') || host.contains('\\') {
        return None;
    }
    port.parse().ok().filter(|p| *p != 0)
}

/// Replace the port of a `host:port` address, keeping the host.
pub fn with_port(addr: &str, port: u16) -> String {
    match addr.trim().rsplit_once(':') {
        Some((host, _)) => format!("{host}:{port}"),
        None => format!("127.0.0.1:{port}"),
    }
}

/// The TCP ports `daemon` uses, with their roles. QMP is included only while it is a TCP
/// address (a Unix socket or named pipe needs no port).
pub fn instance_ports(daemon: &DaemonConfig) -> Vec<(PortRole, u16)> {
    let mut out = Vec::with_capacity(7);
    let addr_ports = [
        (PortRole::Control, daemon.control_addr.as_str()),
        (PortRole::GuestAgent, daemon.guest_agent_addr.as_str()),
        (PortRole::Qmp, daemon.qmp_addr.as_str()),
        (PortRole::Vnc, daemon.vnc_addr.as_str()),
    ];
    for (role, addr) in addr_ports {
        if let Some(p) = tcp_port_of(addr) {
            out.push((role, p));
        }
    }
    out.push((PortRole::WebDriver, daemon.webdriver_port));
    out.push((PortRole::BridgeDrops, daemon.bridge_drops_port));
    out.push((PortRole::BridgeWebdav, daemon.bridge_webdav_port));
    out
}

/// Write `port` for `role` into `daemon`.
pub fn set_instance_port(daemon: &mut DaemonConfig, role: PortRole, port: u16) {
    match role {
        PortRole::Control => daemon.control_addr = with_port(&daemon.control_addr, port),
        PortRole::GuestAgent => daemon.guest_agent_addr = with_port(&daemon.guest_agent_addr, port),
        PortRole::Qmp => daemon.qmp_addr = with_port(&daemon.qmp_addr, port),
        PortRole::Vnc => daemon.vnc_addr = with_port(&daemon.vnc_addr, port),
        PortRole::WebDriver => daemon.webdriver_port = port,
        PortRole::BridgeDrops => daemon.bridge_drops_port = port,
        PortRole::BridgeWebdav => daemon.bridge_webdav_port = port,
    }
}

/// Parse the output of `netsh int ipv4 show excludedportrange protocol=tcp`:
///
/// ```text
/// Protocol tcp Port Exclusion Ranges
///
/// Start Port    End Port
/// ----------    --------
///       5357        5357
///      47900       47999
///      50000       50059     *
///
/// * - Administered port exclusions.
/// ```
///
/// Any line holding two port numbers (start <= end) is a range; headers, the legend, and
/// localized text are ignored.
pub fn parse_excluded_port_ranges(text: &str) -> Vec<PortRange> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut nums = line
            .split_whitespace()
            .map_while(|w| w.parse::<u32>().ok());
        let (Some(start), Some(end)) = (nums.next(), nums.next()) else {
            continue;
        };
        if start == 0 || start > end || end > u16::MAX as u32 {
            continue;
        }
        out.push((start as u16, end as u16));
    }
    out
}

/// Whether `port` lies in one of `ranges`.
pub fn is_excluded(port: u16, ranges: &[PortRange]) -> bool {
    ranges.iter().any(|&(s, e)| (s..=e).contains(&port))
}

/// Candidates for a port whose default is `preferred`: the default itself, then every
/// `PORT_STEP` above it. A search that starts below the dynamic range (49152) stays below it;
/// one that starts inside it runs to 65535.
pub fn port_candidates(preferred: u16) -> impl Iterator<Item = u16> {
    let limit = if preferred < DYNAMIC_RANGE_START {
        DYNAMIC_RANGE_START - 1
    } else {
        u16::MAX
    };
    (0u32..)
        .map(move |k| preferred as u32 + k * PORT_STEP as u32)
        .take_while(move |p| *p <= limit as u32)
        .map(|p| p as u16)
}

/// Pick a port for `preferred`: the first candidate (see [`port_candidates`]) that is not in an
/// excluded range, not in `avoid` (ports other roles or instances already use), and that
/// `is_free` accepts.
pub fn pick_port(
    preferred: u16,
    excluded: &[PortRange],
    avoid: &BTreeSet<u16>,
    mut is_free: impl FnMut(u16) -> bool,
) -> Option<u16> {
    port_candidates(preferred)
        .find(|&p| !is_excluded(p, excluded) && !avoid.contains(&p) && is_free(p))
}

/// Check every port of `daemon` and move the ones that cannot be used. `avoid` holds ports
/// other instances are configured with; `ours` holds ports this instance's own running wsmd
/// already listens on (they are fine as they are). Returns the moves applied to `daemon`, or
/// the ports for which no alternative was found (then `daemon` is left unchanged).
pub fn plan_port_moves(
    daemon: &mut DaemonConfig,
    excluded: &[PortRange],
    avoid: &BTreeSet<u16>,
    ours: &BTreeSet<u16>,
    mut is_free: impl FnMut(u16) -> bool,
) -> Result<Vec<PortMove>, Vec<PortFailure>> {
    let ports = instance_ports(daemon);
    // Every port this instance keeps is off limits for the ones that move.
    let mut taken: BTreeSet<u16> = avoid.clone();
    let mut problems = Vec::new();
    for &(role, port) in &ports {
        let problem = if ours.contains(&port) {
            None
        } else if is_excluded(port, excluded) {
            Some(PortProblem::Excluded)
        } else if !is_free(port) {
            Some(PortProblem::InUse)
        } else {
            None
        };
        match problem {
            Some(p) => problems.push((role, port, p)),
            None => {
                taken.insert(port);
            }
        }
    }
    let mut moves = Vec::new();
    let mut failures = Vec::new();
    for (role, port, reason) in problems {
        // Candidates only go up, so a VNC port stays >= 5900 (QEMU's display number is port - 5900).
        let found = pick_port(port, excluded, &taken, &mut is_free);
        match found {
            Some(to) => {
                taken.insert(to);
                moves.push(PortMove { role, from: port, to, reason });
            }
            None => failures.push(PortFailure { role, port }),
        }
    }
    if !failures.is_empty() {
        return Err(failures);
    }
    for m in &moves {
        set_instance_port(daemon, m.role, m.to);
    }
    Ok(moves)
}

/// Whether nothing on the host listens on `port` on loopback or any wildcard address. Binding
/// only `127.0.0.1` is not enough: on Windows that succeeds even while a host server listens on
/// `0.0.0.0:port` (without `SO_EXCLUSIVEADDRUSE`). Windows reports a port in an excluded range
/// as access denied, which also counts as not free.
pub fn host_port_free(port: u16) -> bool {
    use std::io::ErrorKind;
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    // Binding is enough to check availability. Never start a wildcard listener
    // just to probe a port, which can prompt for network access on Windows.
    fn probe(addr: SocketAddr) -> std::io::Result<()> {
        use socket2::{Domain, Protocol, Socket, Type};
        let socket = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
        socket.bind(&addr.into())
    }
    if probe((Ipv4Addr::LOCALHOST, port).into()).is_err() {
        return false;
    }
    for addr in [
        SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)),
        SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ] {
        match probe(addr) {
            Ok(()) => {}
            // Taken, or reserved/excluded by the OS (Windows reports WSAEACCES for those).
            Err(e) if matches!(e.kind(), ErrorKind::AddrInUse | ErrorKind::PermissionDenied) => {
                return false;
            }
            // No IPv6 on this host (or similar): nothing can be listening there.
            Err(_) => {}
        }
    }
    true
}

/// The TCP port ranges Windows reserved (empty on other systems or when `netsh` fails).
pub fn excluded_port_ranges() -> Vec<PortRange> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let out = std::process::Command::new("netsh")
            .args(["int", "ipv4", "show", "excludedportrange", "protocol=tcp"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output();
        match out {
            Ok(o) if o.status.success() => {
                parse_excluded_port_ranges(&String::from_utf8_lossy(&o.stdout))
            }
            _ => Vec::new(),
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NETSH: &str = "\r\nProtocol tcp Port Exclusion Ranges\r\n\r\nStart Port    End Port\r\n----------    --------\r\n      5357        5357\r\n     47900       47999\r\n     50000       50059     *\r\n\r\n* - Administered port exclusions.\r\n";

    #[test]
    fn parses_netsh_excluded_ranges() {
        assert_eq!(
            parse_excluded_port_ranges(NETSH),
            vec![(5357, 5357), (47900, 47999), (50000, 50059)]
        );
        assert!(parse_excluded_port_ranges("").is_empty());
        // Localized headers and stray numbers are ignored; reversed or zero ranges too.
        let odd = "Protokoll tcp Portausschlussbereiche\n  1  0\n 0 10\n 70000 70001\n 4444 4444\n";
        assert_eq!(parse_excluded_port_ranges(odd), vec![(4444, 4444)]);
    }

    #[test]
    fn candidates_step_by_100_and_stay_below_the_dynamic_range() {
        let c: Vec<u16> = port_candidates(47900).collect();
        assert_eq!(&c[..3], &[47900, 48000, 48100]);
        assert_eq!(*c.last().unwrap(), 49100);
        let hi: Vec<u16> = port_candidates(65400).collect();
        assert_eq!(hi, vec![65400, 65500]);
    }

    #[test]
    fn picks_first_free_port_outside_excluded_and_avoided() {
        let excluded = [(47900, 47999)];
        let avoid: BTreeSet<u16> = [48001].into_iter().collect();
        assert_eq!(pick_port(47901, &excluded, &avoid, |_| true), Some(48101));
        assert_eq!(pick_port(4444, &[], &BTreeSet::new(), |p| p != 4444), Some(4544));
        assert_eq!(pick_port(49100, &[], &BTreeSet::new(), |_| false), None);
    }

    #[test]
    fn moves_only_ports_that_are_taken_and_keeps_the_rest() {
        let mut d = DaemonConfig::for_instance(0);
        let excluded = [(47900, 47902)];
        let busy = [4444u16, 5900];
        let moves =
            plan_port_moves(&mut d, &excluded, &BTreeSet::new(), &BTreeSet::new(), |p| {
            !busy.contains(&p)
        }).unwrap();
        let summary: Vec<(PortRole, u16, u16)> = moves.iter().map(|m| (m.role, m.from, m.to)).collect();
        assert_eq!(
            summary,
            vec![
                (PortRole::Control, 47900, 48000),
                (PortRole::GuestAgent, 47901, 48001),
                (PortRole::Qmp, 47902, 48002),
                (PortRole::Vnc, 5900, 6000),
                (PortRole::WebDriver, 4444, 4544),
            ]
        );
        assert_eq!(moves[0].reason, PortProblem::Excluded);
        assert_eq!(moves[4].reason, PortProblem::InUse);
        assert_eq!(d.control_addr, "127.0.0.1:48000");
        assert_eq!(d.guest_agent_addr, "127.0.0.1:48001");
        assert_eq!(d.qmp_addr, "127.0.0.1:48002");
        assert_eq!(d.vnc_addr, "127.0.0.1:6000");
        assert_eq!(d.vnc_port(), 6000);
        assert_eq!(d.webdriver_port, 4544);
        assert_eq!(d.bridge_drops_port, 47905, "free ports never move");
        assert_eq!(d.bridge_webdav_port, 47906);
    }

    #[test]
    fn a_moved_port_never_lands_on_one_the_instance_or_others_keep() {
        let mut d = DaemonConfig::for_instance(0);
        // 47905 is busy; 48005 is another instance's port: next is 48105.
        let avoid: BTreeSet<u16> = [48005].into_iter().collect();
        let moves = plan_port_moves(&mut d, &[], &avoid, &BTreeSet::new(), |p| p != 47905).unwrap();
        assert_eq!(moves.len(), 1);
        assert_eq!(d.bridge_drops_port, 48105);
    }

    #[test]
    fn nothing_found_leaves_the_config_unchanged() {
        let mut d = DaemonConfig::for_instance(0);
        let before = d.clone();
        let err = plan_port_moves(&mut d, &[], &BTreeSet::new(), &BTreeSet::new(), |p| {
            !(47906..=49151).contains(&p) || p % 100 != 6
        })
            .unwrap_err();
        assert_eq!(err, vec![PortFailure { role: PortRole::BridgeWebdav, port: 47906 }]);
        assert_eq!(d.bridge_webdav_port, before.bridge_webdav_port);
    }

    #[test]
    fn ports_our_own_wsmd_holds_stay_even_inside_an_excluded_range() {
        let mut d = DaemonConfig::for_instance(0);
        let ours: BTreeSet<u16> = [47900, 47905, 47906].into_iter().collect();
        let moves = plan_port_moves(&mut d, &[(47900, 47999)], &BTreeSet::new(), &ours, |p| {
            !ours.contains(&p)
        })
        .unwrap();
        let moved: Vec<PortRole> = moves.iter().map(|m| m.role).collect();
        assert_eq!(moved, vec![PortRole::GuestAgent, PortRole::Qmp]);
        assert_eq!(d.control_addr, "127.0.0.1:47900");
        assert_eq!(d.guest_agent_addr, "127.0.0.1:48001");
    }

    #[test]
    fn qmp_over_a_socket_path_is_not_a_port() {
        let mut d = DaemonConfig::for_instance(0);
        d.qmp_addr = "unix:/run/wsm/qmp.sock".into();
        assert!(instance_ports(&d).iter().all(|(r, _)| *r != PortRole::Qmp));
        d.qmp_addr = r"\\.\pipe\wsm-qmp".into();
        assert!(instance_ports(&d).iter().all(|(r, _)| *r != PortRole::Qmp));
        assert_eq!(tcp_port_of("127.0.0.1:47902"), Some(47902));
        assert_eq!(tcp_port_of("[::1]:47902"), Some(47902));
        assert_eq!(with_port("localhost:1", 2), "localhost:2");
    }

    #[test]
    fn a_bound_wildcard_is_busy_even_before_listen() {
        use socket2::{Domain, Protocol, Socket, Type};
        let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
        let addr = std::net::SocketAddr::from(([0, 0, 0, 0], 0));
        socket.bind(&addr.into()).unwrap();
        let port = socket.local_addr().unwrap().as_socket().unwrap().port();
        assert!(!host_port_free(port));
        drop(socket);
        assert!(host_port_free(port));
    }

    #[test]
    fn a_held_port_is_not_free() {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(!host_port_free(port));
        drop(l);
    }
}
