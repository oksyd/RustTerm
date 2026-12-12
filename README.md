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
- **Organized workspaces** — automatic SSH tab groups and split panes. Drag a tab out of the tab bar to open it in its own window, or drop it onto another window’s tab bar to merge. The session stays connected.
- **Docker over SSH** — Compose project grouping, container details, bounded streaming logs, on-demand statistics, lifecycle controls, and container terminals.
- **Development ports** — visual SSH forwarding, automatic Linux service discovery, Compose published ports, and optional LAN links with QR codes. Forwarding is shared across tabs of the same connection profile.
- **Resource monitoring** — open the Resources panel to see CPU, memory, and network usage for the active Linux SSH host or container. Enable status bar monitoring to keep sampling while the panel is closed.
- **File transfers** — browse, upload and download over SFTP, with read-only text previews. Built-in ZMODEM supports remote `rz` / `sz`.
- **Remote desktops** — embedded RDP with TLS/NLA, clipboard integration, RemoteApp windows, and automatic reconnection to an existing session when the server supports it. Use the Display menu to switch between a single window and adjacent local displays when the server supports Display Control. The first selected display becomes the remote primary. Fixed and window-sized sessions support ultrawide and 5K resolutions up to 8192 pixels per axis and 32 megapixels overall. On Ubuntu Wayland, Ctrl+Alt+Break on a secondary fullscreen display returns to the workspace. Windows also supports touch and pen input.
- **Proxmox VE** — browse QEMU guests, control their power, open a VNC console, and link saved SSH or RDP connections. Sign in with a username and password (Linux PAM by default) or an API token. Password sign-in supports TOTP and recovery keys. For a cluster-issued HTTPS certificate, verify its SHA-256 fingerprint on first use or supply the cluster CA. SSH tunnels and Cisco AnyConnect are supported.
- **Data tools** — native Redis, Elasticsearch, MySQL, PostgreSQL, ClickHouse, and SQLite clients alongside your terminals.
- **Desktop integration** — saved connection profiles, system credential storage, and English / Simplified Chinese interfaces.

If the server supports **Relative mouse mode**, enable it in the remote desktop menu and click the desktop to capture the mouse. Press Ctrl and left Alt together, then release both to free the pointer.

Under **Local resources**, choose folders or a time zone to redirect on connection. If the server allows live drive changes, use **Shared folders** in the desktop menu to add a read-only folder or stop sharing a folder for this session. These actions leave the saved profile unchanged. File changes on Linux and Windows are reported when the remote file manager requests notifications.

**Local resources** also controls the camera, default printer, smart cards, serial port, USB device and Windows WebAuthn. These permissions stay on this computer. Locking RustTerm revokes device access until reconnection.

- Choose the default camera or a specific device. If that device is missing, RustTerm keeps the selection and shares no camera. The remote host chooses a native MJPEG or YUY2 format. RustTerm prefers 720p at 30 fps and limits each frame to 4 MiB.
- Printing uses the default CUPS queue via `lp` on Linux or the default Windows printer with a matching driver on the server.
- USB requires exactly one matching `VID:PID` with vendor-specific interfaces. Supported transfers include control, bulk, interrupt and isochronous input and output with ASAP scheduling.
- WebAuthn uses Windows Security for registration and sign-in. The HTTPS origin must match the relying party's host exactly.

Under **Advanced**, optionally set an RD Gateway and list trusted RDS session hosts by name or IP. The gateway uses the desktop account and requires WebSocket over HTTPS with a trusted certificate. Legacy RPC and dual HTTP transports are unsupported. Encrypted bitmap caching is optional and local to this computer.

When an authenticated RDS host requests a client access license (CAL), RustTerm uses the system credential vault for its installation identity and encryption key. Issued licenses stay encrypted in local application state and are excluded from configuration sync.

Connection information shows the remote input method when the server reports it. On Windows, RustTerm can also apply the reported mode to a private input context while the desktop has keyboard control.

H.264 sessions can use hardware decoding on Windows and Ubuntu. Ubuntu uses an available GStreamer 1.x VA-API or NVIDIA decoder. RustTerm falls back to OpenH264 if the device, plugin, or video format is unavailable.

To launch a published Windows application, select **RemoteApp** in an RDP connection and enter its alias (for example, `||notepad`). The server must have RemoteApp configured. Optional arguments and a working directory are supported. Standard RemoteApp is implemented; Windows server interoperability has not yet been verified on a live deployment.

Remote connections support SSH routing: SSH uses jump hosts; RDP, Telnet, Redis, Elasticsearch, MySQL, PostgreSQL, and ClickHouse can use a saved SSH connection on Ubuntu and Windows. Target names resolve from the SSH server, and TLS continues to verify the target hostname. RDP over SSH uses TCP.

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

Windows packages are preview builds. Full desktop runtime validation is pending. Click the RDP desktop to give it keyboard control. In both windowed and full-screen sessions, Alt+Tab switches remote apps and the Windows key goes to the remote desktop. Press Ctrl and left Alt together, then release both to return control to Windows. Remote audio plays through the default Windows output device. Windows supports microphone redirection through its default communications input. Manage update checks and the optional HTTP proxy in **Settings → Updates**.

## User files

| Content | Ubuntu (default) | Windows |
| --- | --- | --- |
| Settings, connections, SSH trust | `~/.config/rustterm/` | `%LOCALAPPDATA%\RustTerm\` |
| Session restore state | `~/.local/state/rustterm/` | `%LOCALAPPDATA%\RustTerm\state\` |
| Diagnostic logs | `~/.local/state/rustterm/logs/` | `%LOCALAPPDATA%\RustTerm\state\logs\` |
| Disposable cache | `~/.cache/rustterm/` | `%LOCALAPPDATA%\RustTerm\cache\` |

Ubuntu respects `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, and `XDG_CACHE_HOME`. Windows resolves LocalAppData through the system's Known Folder API. Passwords stay in the system credential store. Existing inline session state and diagnostic logs migrate on startup; connections and saved password references remain intact.

Use `rustterm --config-dir <directory>` for an isolated profile: its configuration, `state/`, and `cache/` live under that directory. Credentials still use the system vault. Back up the configuration directory to preserve settings and connections; include the state directory to preserve session restoration. User-selected databases, SSH keys, and downloaded files stay at their chosen locations.

Use a separate `--config-dir` for development builds: newer settings may not be readable by older releases. Startup errors show a desktop dialog; Ubuntu packages include Zenity for this purpose.

## Personal Git sync

In **Settings → Security**, set an application lock password. Then open **Settings → Git configuration sync**, enter an existing personal repository and synchronize. Git must be installed and already able to access the repository using your SSH agent or HTTPS credential helper. RustTerm writes encrypted snapshots to its own `rustterm-sync` branch. Save the recovery key somewhere outside the repository.

On another device, set its local lock password and connect to the same repository. Use the original sync password or recovery key if the device passwords differ. Saved connection passwords and imported SSH private keys each have a separate opt-in. To move a file-based SSH key between devices, choose **Import private key** in the SSH connection first. External key files, local shells, SQLite files, and device-specific paths stay on their respective devices. Disconnecting sync keeps the current configuration and the remote backup. Changing the lock password rewraps the same sync key. A previous password together with repository history can still recover that key. If it was exposed, use a fresh repository to create a new sync key and rotate any exposed connection credentials.

## License

Licensed under [Apache-2.0](LICENSE).
