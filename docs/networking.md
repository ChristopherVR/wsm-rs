---
title: Networking
nav_order: 9
---

# Networking

macOS reaches the network through the host, and Orchard mirrors `localhost` servers in both directions: a dev server on Windows or Linux is reachable from Safari at `http://localhost:<port>`, and a server running in macOS is reachable from host tools at `http://localhost:<port>`. This page explains how that works, which ports are reserved, and how the host-side ports are protected.

## How macOS is connected

By default the VM uses QEMU's user-mode networking (`network_mode = "user-slirp"`):

- macOS gets outbound network access through the host, behind NAT. Its traffic leaves the host as traffic of the QEMU process, so host VPNs, proxies and firewall rules that apply to that process apply to macOS too.
- Inside macOS, the host is reachable at **`10.0.2.2`**. A host server listening on loopback can always be reached there, for example `http://10.0.2.2:3000`.
- IPv6 is turned off for the VM network (`ipv6=off`), so macOS networking is IPv4 only.
- Nothing on your LAN can connect into macOS, and macOS is not given its own address on your LAN.

## Reach host servers from macOS

You do not need `10.0.2.2` for most work: `orchard-agent` mirrors host servers onto macOS loopback. About every 1.5 seconds it asks `wsmd` which TCP ports are listening on the host, then listens on the same port on `127.0.0.1` and `::1` inside macOS and relays each connection to the host. So inside macOS:

```bash
curl http://localhost:3000        # reaches the dev server running on Windows or Linux
```

Because the address is a real `localhost`, browsers treat it as a secure context: service workers, secure cookies, WebSockets and hot reload behave as they do on the host.

Which host ports are mirrored:

- Ports `1024` to `49151` only.
- Not Orchard's own ports (see [Reserved ports](#reserved-ports)) and not `22`, `53`, `135`, `139` or `445`.
- When the host server stops listening, the mirror is removed again.
- If a macOS program already listens on that port inside macOS, the mirror cannot take it and macOS keeps its own server.

When you open a loopback URL with `wsm run safari <url>`, `wsm safari <url>`, `wsm ios open <url>` or the [MCP server](tutorials/ai-agents-mcp.md), `wsm` also asks the agent to mirror that exact port before Safari navigates. That works for any port in the URL, including `80` and `443`.

There is no `wsm.toml` switch for this direction. The agent skips it only when its environment has `ORCHARD_AGENT_NO_PORT_MIRROR=1`.

## Reach macOS servers from the host

[![Localhost forwarding in both directions](media/localhost-forwarding.gif)](media/localhost-forwarding.mp4)

With `localhost_forwarding` on (the default), `wsmd` checks every 5 seconds which TCP ports are listening inside macOS and forwards each one to the same port on host `127.0.0.1`, through QEMU. Start a server in macOS and open it on the host:

```bash
# In a macOS shell (run `wsm` on the host to open one):
cd /Volumes/Host/D/site
python3 -m http.server 8000 --bind 0.0.0.0
# then on the host, open http://localhost:8000
```

Rules:

- **Ports `1024` and up only**, and never a [reserved port](#reserved-ports).
- **Host ports in use are skipped.** A port is forwarded only if nothing on the host listens on it, on `127.0.0.1`, `0.0.0.0`, `::` or `::1`. Orchard never steals a port from a host server. On Windows, ports inside an excluded port range (for example ranges reserved by Hyper-V) are skipped the same way.
- **Forwards follow the server.** When the macOS server stops listening, the forward is removed within about 5 seconds. Forwards are added again automatically after the VM restarts.
- **Listen on all interfaces inside macOS.** QEMU delivers forwarded connections to the VM's network address, not to macOS loopback, so a server bound only to `127.0.0.1` inside macOS is detected but cannot accept them. Start servers with `0.0.0.0` (or `::`) as the host, for example `--host 0.0.0.0` for Vite or `--bind 0.0.0.0` for Python's `http.server`.
- **Host loopback only.** The forwarded port is bound to `127.0.0.1` on the host, so other machines on your network cannot reach it.

### Turn it off

```toml
[vm]
localhost_forwarding = false
```

This stops forwarding macOS servers to the host. It does not affect the mirroring of host servers into macOS described above. The setting is read when `wsmd` starts; see [Applying changes](config.md#applying-changes).

## Reserved ports

Orchard uses a fixed block of loopback ports for each instance. The default instance (`macOS`) uses:

| Port (host loopback) | Used for | `wsm.toml` key |
|---|---|---|
| `47900` | `wsmd` control plane (CLI to daemon) | `[daemon] control_addr` |
| `47901` | `orchard-agent`, forwarded from macOS port `47901` | `[daemon] guest_agent_addr` |
| `47902` | QEMU QMP monitor | `[daemon] qmp_addr` |
| `47905` | Host bridge drops server (drag and drop, `wsm install`, interop, port discovery) | `[daemon] bridge_drops_port` |
| `47906` | Host bridge WebDAV server (the `/Volumes/Host` share) | `[daemon] bridge_webdav_port` |
| `5900` | QEMU VNC display | `[daemon] vnc_addr` |
| `4444` | Safari WebDriver, forwarded from macOS `safaridriver` on port `4444` | `[daemon] webdriver_port` |

Each imported instance gets its own block: index `N` (1 to 99) uses `47900 + 10 x N` and up for the control, agent, QMP, drops and WebDAV ports, VNC `5900 + N`, and WebDriver `44440 + N`. See [Manage instances](instances.md).

These ranges are excluded from localhost forwarding in both directions, for every possible instance, not only the running one: `4444`, `5900` to `5999`, `44441` to `44539` and `47900` to `48899`. Ports a running daemon was configured with outside those ranges are excluded too.

### Port preflight

Before a command starts `wsmd` or the VM (`wsm start`, `wsm run`, `wsm view`, `wsm shell`, `wsm install-os` and the other commands that need macOS), `wsm` checks every port in the table above for that instance:

- it must be free on `127.0.0.1`, `0.0.0.0`, `::` and `::1`;
- on Windows it must not be inside a range Windows reserved for Hyper-V, WSL 2 or WinNAT (`netsh int ipv4 show excludedportrange protocol=tcp`). Those ports cannot be opened even though nothing listens on them.

A port that fails moves to the first free port 100 higher (then 200, 300, ...), staying below `49152`, and never onto a port another instance is configured with. Steps of 100 also step out of the reserved blocks, which Windows hands out in blocks of 100. `wsm` prints each move and saves the new ports in the instance's `wsm.toml`, for example:

```text
wsm: WebDriver (safaridriver) port 4444 is in use by another program; using 4544 (daemon.webdriver_port)
wsm: saved the new ports in C:\Users\you\AppData\Roaming\wsm-rs\wsm\config\wsm.toml
```

The check is skipped while the instance's VM is running (its own processes hold the ports). If `wsmd` is idle with a port that has to move, `wsm` stops that `wsmd`, and the next command starts it with the new ports. When no free port is found, the command stops and names the ports; set others in `[daemon]` by hand. Moved ports only affect the host side: macOS still sees the agent on `47901` and `safaridriver` on `4444`.

## Security of the host-side ports

Every service Orchard runs on the host binds to loopback, so nothing is exposed to your network and no inbound firewall rule is needed:

- **QEMU VNC and QMP** listen on `127.0.0.1` only. Neither has authentication, so Orchard never mirrors these ports into macOS, where software inside the VM could otherwise reach the host's VM console or monitor.
- **The agent port** is forwarded from host `127.0.0.1:47901`. Every request must carry the agent token, which `wsmd` generates and stores in its data folder and `wsm agent install` copies into macOS (`~/Library/Application Support/Orchard/agent-token`, mode 600).
- **The host bridge** (drops and WebDAV servers) listens on `127.0.0.1` and is reached by macOS as `10.0.2.2`. Every request must start with a secret path segment (the WebDAV server uses a value derived from the token, because macOS shows the mount source to every local user), and the `Host` header must be a loopback or QEMU gateway address, which blocks DNS rebinding from web pages open on the host.
- **Interop** runs host programs only through the drops server, only with the raw token, and only when `[interop] enabled = true`. See [Interoperability](interop.md#turn-host-interop-off).

Keep in mind that host-to-macOS mirroring makes every host loopback server in the mirrored range reachable from software inside macOS. That is what makes `localhost` development work, and the reason Orchard's own unauthenticated ports are excluded.

## Safari WebDriver

`safaridriver` listens on port `4444` inside macOS. QEMU forwards it to host `127.0.0.1:<webdriver_port>` (`4444` for the default instance, `44440 + N` for imported instance `N`) whenever the VM runs. Start it with:

```bash
wsm safari http://localhost:3000 --webdriver
```

Then point Selenium, WebdriverIO or another WebDriver client at `http://127.0.0.1:4444`. Enable **Safari > Settings > Developer > Allow remote automation** once inside macOS first. See [Safari and WebDriver testing](tutorials/safari-webdriver.md).

## Other network modes

`[vm] network_mode` accepts three values. Only the default is usable with Orchard's integration today:

| Value | What QEMU gets |
|---|---|
| `user-slirp` (default) | User-mode networking with the agent and WebDriver forwards. Everything on this page depends on it. |
| `bridged` | `-netdev bridge,br=wsmbr0`. You must create the `wsmbr0` bridge and QEMU's bridge helper permissions yourself. |
| `virtio-vhost` | On Linux hosts, `-netdev tap` with vhost (you provide the tap device). On Windows it falls back to `user-slirp`. |

With `bridged`, or `virtio-vhost` on Linux, QEMU does not forward the agent port, the WebDriver port or any localhost ports, and macOS has no `10.0.2.2` gateway to the host bridge. `wsm` commands that need the agent, host drives, drag and drop, interop and localhost forwarding stop working. These modes are not tested.

## Related pages

- [Interoperability](interop.md)
- [Advanced settings configuration](config.md)
- [Safari and WebDriver testing](tutorials/safari-webdriver.md)
- [Troubleshooting](troubleshooting.md)
