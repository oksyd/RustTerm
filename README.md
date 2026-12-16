<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/wordmark-dark.svg">
    <img src="assets/brand/wordmark.svg" width="320" height="64" alt="RustTerm">
  </picture>
</h1>

[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)
[![Built with Rust](https://img.shields.io/badge/Built%20with-Rust-orange.svg)](Cargo.toml)
[![Platforms: Ubuntu and Windows](https://img.shields.io/badge/Platforms-Ubuntu%20%7C%20Windows-0078D4.svg)](#installation)
[![Release](https://github.com/oksyd/RustTerm/actions/workflows/release.yml/badge.svg)](https://github.com/oksyd/RustTerm/actions/workflows/release.yml)
[![Download](https://img.shields.io/badge/Download-Releases-2ea44f.svg)](https://github.com/oksyd/RustTerm/releases)

A native desktop workspace for terminals, remote desktops, and databases, built with Rust, GPUI, and the Alacritty terminal engine.

## Features

- **Terminal sessions** — local shells and SSH, searchable scrollback, output and selection-match highlighting, optional line numbers and timestamps.
- **Organized workspaces** — automatic SSH tab groups and split panes. Drag tabs between windows without disconnecting. Closing a window ends only its sessions. Choose **Quit** to close all windows.
- **Docker over SSH** — Compose project grouping, container details, bounded streaming logs, on-demand statistics, lifecycle controls, and container terminals.
- **Development ports** — visual SSH forwarding, automatic Linux service discovery, Compose published ports, and optional LAN links with QR codes. Forwarding is shared across tabs of the same connection profile.
- **Resource monitoring** — open the Resources panel to see CPU, memory, and network usage for the active Linux SSH host or container. Enable status bar monitoring to keep sampling while the panel is closed.
- **File transfers** — browse, upload and download over SFTP, with read-only text previews. Built-in ZMODEM supports remote `rz` / `sz`.
- **Remote desktops** — embedded [RDP](crates/rustrdp/README.md) with clipboard integration, multi-monitor layouts, RemoteApp and automatic reconnection when supported by the server.
- **Proxmox VE** — browse QEMU guests, control their power, open a VNC console, and link saved SSH or RDP connections. Sign in with a username and password (Linux PAM by default) or an API token. Password sign-in supports TOTP and recovery keys. For a cluster-issued HTTPS certificate, verify its SHA-256 fingerprint on first use or supply the cluster CA. SSH tunnels and Cisco AnyConnect are supported.
- **Data tools** — native Redis, Elasticsearch, MySQL, PostgreSQL, ClickHouse, and SQLite clients alongside your terminals.
- **Desktop integration** — saved connection profiles, system credential storage, and English / Simplified Chinese interfaces.

## Remote desktop

Create an RDP profile or open a `.rdp` file to review its settings before connecting. Import and export omit passwords, certificate exceptions and local devices. Choose specific monitors again on the destination PC. Virtual layouts transfer as the resolution of one screen. Export is unavailable when a file cannot preserve the route or sign-in policy.

- **Sign-in** — Network Level Authentication is the default. TLS-only sessions require explicit selection and interactive sign-in. Public mode disables saved passwords and persistent bitmap caching.
- **Display** — Use **Display** to choose adjacent monitors on servers with Display Control. The first selected monitor becomes primary. Each monitor supports up to 8192 pixels per axis. The desktop can span up to 32,766 pixels per axis and 33,554,432 pixels in total. On Ubuntu Wayland, Ctrl+Alt+Break on a secondary full-screen display returns to the workspace.
- **Input** — Choose a keyboard layout and whether system shortcuts go to the host, the remote desktop or only to full-screen sessions. Press Ctrl and left Alt together, then release both to return control to the host. Touch and pen support depend on the local digitizer and remote input capabilities.
- **Local resources** — Choose clipboard access, audio, microphones, cameras and shared folders per connection. Use **Shared folders** during a session to add a read-only folder or stop sharing when the server permits it.
- **RemoteApp** — Enter a published application alias such as `||notepad` and optionally set arguments and a working directory. This requires a configured RemoteApp server. Live Windows Server validation is pending.

H.264 can use hardware decoding on Windows and Ubuntu. RustTerm falls back to OpenH264 when the device, plugin or format is unavailable.

Both platforms support PCM and G.711 audio. Linux builds also include AAC and ADPCM. On Windows, enable these codecs with `--features rustrdp/audio-codecs`.

### Optional enterprise support

Standard builds include Windows and GNOME desktops, SSH and VPN routes, and RemoteApp. Build with `cargo build --release --locked --features rdp-enterprise` to add the following options.

- RD Gateway over WebSocket or paired HTTPS, RDS collections, session selection and shared desktop control.
- Kerberos, smart card sign-in, Restricted Admin and WebAuthn.
- Printers, smart cards, serial and parallel ports, USB and portable devices, and location.

Both builds read the same profiles. Standard builds preserve enterprise profiles and explain the requirement before connecting. They never bypass a configured gateway.

## Network routes and services

SSH uses jump hosts. RDP, Telnet, Redis, Elasticsearch, MySQL, PostgreSQL and ClickHouse can use an existing SSH connection on both platforms. Target names resolve on the SSH server and TLS verifies the target hostname. RDP over SSH uses TCP.

For an SSH or RDP host behind a Cisco AnyConnect SSL VPN, open **Advanced → Network route → Cisco AnyConnect VPN** and enter the HTTPS gateway URL, VPN username and VPN password. Use **Test VPN gateway** to verify the credentials and tunnel before filling in the destination. **Test connection** checks the complete route to the SSH or RDP host. RustTerm opens the tunnel in-process and resolves the destination through the gateway’s DNS. Other applications keep their existing network routes. The built-in client supports IPv4 TCP and XML password authentication. [Protocol support](crates/cstp/README.md)

ClickHouse connects over HTTP/HTTPS (8123/8443), with SSH tunnels, SQL queries, and CSV export. Its table editor supports browsing; use SQL to modify data.

Open **Docker** from a connected SSH terminal. The remote Linux host needs Docker CLI and permission to access its Unix socket; rootless and custom sockets are supported. No local Docker installation or exposed Docker TCP port is needed. Panel collection pauses when hidden; the active container console can continue sampling for its status bar. Container consoles follow Docker exec semantics: use `exit` to end the shell; closing a console disconnects it and may leave its process running.

Open **Ports** from an SSH terminal to add rules or enable automatic forwarding. Discovery requires Linux and `ss`; Compose discovery also requires Docker CLI access to the system Docker socket. Automatic forwards listen on loopback by default; choose a specific local interface to share a service with your phone. Forwarding continues after closing terminal tabs and stops when RustTerm exits. The status bar opens the background port manager.

## Installation

Download your platform's x86_64 package from [Releases](https://github.com/oksyd/RustTerm/releases). Each package includes a SHA-256 checksum.

**Ubuntu 24.04 / 26.04:** download the `.deb` package and install it (replace `<version>` with the release version):

```sh
sudo apt install ./rustterm-<version>-linux-x86_64.deb
```

Launch **RustTerm** from your application menu or run `rustterm`. In-app updates download the new `.deb` and request system authorization to install it through APT. You can also install a newer `.deb` manually; uninstall with `sudo apt remove rustterm`.

For installation without `sudo`, extract the `.tar.gz` and run `./install.sh` (Python 3.11+). This installs to `~/.local` and supports in-app updates.

An X11 or Wayland desktop, a working graphics driver, and system font libraries are required. Saving passwords requires a Secret Service.

**Windows portable ZIP.** Extract the archive or copy just `rustterm.exe` to a writable folder such as your Desktop. You can turn on **Automatically download Windows updates** in **Settings → Updates**. It is enabled by default for new configurations. RustTerm verifies each download and installs it when you quit. Choose **Restart RustTerm** to apply it immediately.

Windows packages are preview builds. Full desktop runtime validation is pending. Click the remote desktop to capture keyboard input. By default, Alt+Tab and the Windows key go to the remote session. Manage update checks and the optional HTTP proxy in **Settings → Updates**.

## User files

| Content | Ubuntu (default) | Windows |
| --- | --- | --- |
| Settings, connections, SSH trust | `~/.config/rustterm/` | `%LOCALAPPDATA%\RustTerm\` |
| Session restore state | `~/.local/state/rustterm/` | `%LOCALAPPDATA%\RustTerm\state\` |
| Diagnostic logs | `~/.local/state/rustterm/logs/` | `%LOCALAPPDATA%\RustTerm\state\logs\` |
| Disposable cache | `~/.cache/rustterm/` | `%LOCALAPPDATA%\RustTerm\cache\` |

Ubuntu respects `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, and `XDG_CACHE_HOME`. Windows resolves LocalAppData through the system's Known Folder API. Passwords stay in the system credential store. RustTerm stores window layouts and recent connections separately from preferences. If a layout is damaged, RustTerm preserves the original data and opens a fresh workspace.

With workspace restoration enabled, tabs and splits appear before sign-in. The selected session starts first. If a tab needs credentials, choose **Connect** in that tab to continue.

Use `rustterm --config-dir <directory>` for an isolated profile. Its configuration, `state/`, and `cache/` live under that directory. Credentials still use the system vault. Back up the configuration directory to preserve settings and connections. Include the state directory to restore sessions. User-selected databases, SSH keys, and downloaded files stay at their chosen locations.

Use a separate `--config-dir` for development builds: newer settings may not be readable by older releases. Startup errors show a desktop dialog; Ubuntu packages include Zenity for this purpose.

## Personal Git sync

In **Settings → Security**, set an application lock password. Then open **Settings → Git configuration sync**, enter an existing personal repository and synchronize. Git must be installed and already able to access the repository using your SSH agent or HTTPS credential helper. RustTerm writes encrypted snapshots to its own `rustterm-sync` branch. Save the recovery key somewhere outside the repository.

On another device, set its local lock password and connect to the same repository. Use the original sync password or recovery key if the device passwords differ. Saved connection passwords and imported SSH private keys each have a separate opt-in. To move a file-based SSH key between devices, choose **Import private key** in the SSH connection first. External key files, local shells, SQLite files, and device-specific paths stay on their respective devices. Disconnecting sync keeps the current configuration and the remote backup. Changing the lock password rewraps the same sync key. A previous password together with repository history can still recover that key. If it was exposed, use a fresh repository to create a new sync key and rotate any exposed connection credentials.

## License

Licensed under [Apache-2.0](LICENSE).
