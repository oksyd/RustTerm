<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/wordmark-dark.svg">
    <img src="assets/brand/wordmark.svg" width="280" height="56" alt="RustTerm">
  </picture>
</h1>

<p align="center">
  A native SSH and RDP client written in Rust for Windows and Linux, with built-in SFTP and database tools.
</p>

<p align="center">
  <a href="https://github.com/oksyd/RustTerm/releases/latest"><img src="https://img.shields.io/github/v/release/oksyd/RustTerm?label=Release" alt="Latest release"></a>
  <a href="https://github.com/oksyd/RustTerm/releases"><img src="https://img.shields.io/github/downloads/oksyd/RustTerm/total?label=Downloads" alt="Total release downloads"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache--2.0-blue" alt="Apache 2.0 license"></a>
</p>

<p align="center">
  <strong><a href="https://github.com/oksyd/RustTerm/releases/latest">Download</a></strong> ·
  <a href="#features">Features</a> ·
  <a href="#installation">Installation</a>
</p>

![RustTerm showing a terminal with timestamps and foldable command output beside grouped SSH, RDP, and database connections](.github/images/workspace.png)

## Features

- **Terminal** — Search scrollback, fold command output, and show line numbers and timestamps in local shells and SSH sessions.
- **Workspace** — Split panes, group SSH tabs, and move sessions between windows without disconnecting. Reopen closed tabs with their split layouts.
- **Remote desktop** — Connect to Windows and GNOME desktops over RDP with clipboard sharing, multiple monitors, and hardware-accelerated H.264 decoding where available.
- **File transfers** — Drag files into the SFTP browser to upload, double-click to download, or use `rz` and `sz` with built-in ZMODEM.
- **Networking** — Forward development ports automatically and choose an SSH tunnel, proxy, WireGuard, or Cisco AnyConnect for each connection.
- **Proxmox VE** — Start and stop QEMU guests, open a VNC console, or connect through a linked SSH or RDP profile.
- **Databases** — Query MySQL, PostgreSQL, ClickHouse, and SQLite, browse Redis keys, and search Elasticsearch indices.

## Installation

[Download the latest release](https://github.com/oksyd/RustTerm/releases/latest) for **x86_64**. In the Ubuntu command, replace `VERSION` with the release number.

| Platform | Package | Get started |
| --- | --- | --- |
| Ubuntu 24.04 / 26.04 | `.deb` | `sudo apt install ./rustterm-VERSION-linux-x86_64.deb` |
| Linux (per-user) | `.tar.gz` | Extract and run `./install.sh` without `sudo`. Requires Python 3.11+. |
| Windows (preview) | `.zip` | Extract the portable app to a writable folder and run `rustterm.exe`. |

In **Connections**, click **+** (New connection) to add a profile. Double-click the saved profile to connect.

<details>
<summary>System requirements and updates</summary>

Releases include SHA-256 checksums. Open **Settings → Updates** to check for releases or configure an HTTP proxy.

Linux requires X11 or Wayland, a working graphics driver, and system fonts. Saving passwords requires a Secret Service provider.

- **Ubuntu** — APT handles dependencies and requests authorization for upgrades. Uninstall with `sudo apt remove rustterm`.
- **Linux per-user installs** — RustTerm installs under `~/.local` without `sudo`. After changing `XDG_DATA_HOME`, rerun `./install.sh` or update RustTerm to move the launcher and icon. Locally modified files stay in the previous directory. A custom `--prefix` keeps both files under its own `share/`.
- **Windows (preview)** — You can also run `rustterm.exe` on its own. New installations download updates automatically. RustTerm installs verified updates when you quit or choose **Restart to update**.

</details>

## Quick reference

<details>
<summary>Remote desktop and RemoteApp</summary>

RDP uses Network Level Authentication by default. Public mode disables saved passwords and persistent bitmap caching.

- **Keyboard** — Click the desktop to take control. Hold <kbd>Ctrl</kbd>, press <kbd>Left Alt</kbd>, then release both to return control to the host.
- **Display** — Select adjacent monitors, primary first. On Ubuntu Wayland, <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>Break</kbd> returns from a secondary full-screen display to the workspace.
- **Sharing** — Set clipboard and device permissions per connection. If the server allows it, use **Shared folders** to add or remove read-only shares during a session.
- **RemoteApp** — Enter a published alias such as `||notepad`. Live Windows Server validation is pending.

RustTerm skips passwords, certificate exceptions, and local devices when importing or exporting `.rdp` files. Reselect monitors after import.

Build with [enterprise features](crates/rustrdp/README.md#protocol-coverage) for RD Gateway, Kerberos, or smart cards.

```sh
cargo build --release --locked --features rdp-enterprise
```

</details>

<details>
<summary>SSH tunnels, proxies, port forwarding, and VPNs</summary>

- **SSH production protection** — Enable it on the SSH profile and reconnect. RustTerm starts a plain shell, disables monitoring, service discovery and command output caching, and requires confirmation for multiline pastes. Scrollback, SFTP and manual forwarding remain available. If a host key changes, verify the new fingerprint independently before removing the old entry in **Connections → Manage trusted hosts**.
- **Tunnels** — Use jump hosts for SSH. Route RDP, Telnet, Proxmox VE, Redis, Elasticsearch, MySQL, PostgreSQL, or ClickHouse through a saved SSH profile. The SSH server resolves hostnames. RDP over SSH uses TCP.
- **Port forwarding** — Open **Ports** in an SSH session. Host service discovery requires Linux and `ss`. To discover published Docker and Compose ports, the SSH user needs the Docker CLI and access to the Docker socket. Forwarding defaults to loopback. To share a service with a phone, select a LAN interface and scan the QR code.
- **Proxy** — In **Network route**, choose **SOCKS5**, **HTTP CONNECT**, or **HTTPS CONNECT**. Enter `host:port` or `[IPv6]:port`. **Test proxy** opens a TCP tunnel to the target or first SSH jump host without signing in. The proxy resolves destination names. Use HTTPS CONNECT to encrypt proxy credentials. RDP uses TCP through these proxies.
- **VPN** — Select **WireGuard** or **Cisco AnyConnect VPN** and run **Test VPN gateway**, then **Test connection**. To use a VPN or proxy before SSH, configure it on the SSH profile and select that profile as the destination’s tunnel. System routes stay unchanged.
- **WireGuard** — Import a single-peer `.conf` file (up to 1,280 bytes) with an IPv4 interface address. Include the destination and any VPN DNS servers in `AllowedIPs`. RustTerm uses [BoringTun](https://github.com/cloudflare/boringtun) and stores the configuration in the system credential vault. Shell hooks are unsupported. RDP can negotiate UDP when the server supports it and the tunnel MTU is at least 1,260 bytes.
- **AnyConnect** — [CSTP](crates/cstp/README.md#protocol-coverage) supports IPv4 TCP and password authentication.

**Closing SSH tabs leaves forwarded ports active.** Stop them from the status bar or quit RustTerm.

</details>

<details>
<summary>Host monitoring, Proxmox VE, and ClickHouse</summary>

- **Resources** — Enable status bar monitoring to keep sampling CPU, memory, and network usage with the panel closed.
- **Proxmox VE** — Use an API token or a password (Linux PAM by default). Password sign-in supports TOTP and recovery keys. Verify the certificate's SHA-256 fingerprint or supply the cluster CA.
- **ClickHouse** — The default ports are 8123 (HTTP) and 8443 (HTTPS). Use SQL for edits. Choose **Export CSV** to save query results.

</details>

<details>
<summary>Configuration, backups, and Git sync</summary>

Back up both settings and session state. Copy external SSH keys and databases separately. RustTerm saves passwords in the system credential store.

| Data | Ubuntu defaults | Windows |
| --- | --- | --- |
| Settings, connections, SSH trust | `~/.config/rustterm/` | `%LOCALAPPDATA%\RustTerm\` |
| Session state | `~/.local/state/rustterm/` | `%LOCALAPPDATA%\RustTerm\state\` |
| Portable update recovery | — | `%LOCALAPPDATA%\RustTerm\state\updates\` |
| Logs | `~/.local/state/rustterm/logs/` | `%LOCALAPPDATA%\RustTerm\state\logs\` |
| Cache | `~/.cache/rustterm/` | `%LOCALAPPDATA%\RustTerm\cache\` |

Isolate development builds with `rustterm --config-dir <directory>`. Older releases may reject newer settings. Windows keeps update recovery files per installation, outside custom profiles.

**Encrypted Git sync**

1. Verify Git access to your personal repository. Set a lock password in **Settings → Security**.
2. Select the repository in **Settings → Git configuration sync**. RustTerm uses the `rustterm-sync` branch.
3. Keep the recovery key outside Git. On devices with a different lock password, use the original password or recovery key.

Saved passwords and imported SSH keys require separate opt-ins. External keys and SQLite files stay local.

Changing your lock password preserves the sync key. Someone with the old password and Git history can still recover it. If the password leaks, start sync in a fresh repository and rotate affected credentials.

</details>

## Built with Rust

RustTerm uses [GPUI](https://gpui.rs/) and [Alacritty's terminal engine](https://github.com/alacritty/alacritty/tree/master/alacritty_terminal). The interface is available in English and Simplified Chinese. This repository also contains two standalone Rust libraries.

- [RustRDP](crates/rustrdp/README.md) implements the Remote Desktop Protocol with a transport-independent client engine.
- [CSTP](crates/cstp/README.md) opens asynchronous TCP streams through Cisco AnyConnect-compatible VPN gateways.

## License

Licensed under [Apache-2.0](LICENSE).
