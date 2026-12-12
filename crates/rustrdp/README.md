# RustRDP

[![crates.io version](https://img.shields.io/crates/v/rustrdp)](https://crates.io/crates/rustrdp)
[![Rust](https://img.shields.io/badge/rust-1.100.0%2B-orange.svg)](Cargo.toml)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)

A Sans-I/O RDP client protocol library. Applications provide networking, verified
TLS authentication (CredSSP or RDSTLS handoffs), rendering and operating-system integration.

Default builds use only the standard library. Optional features add CAL exchange
(`licensing`), session recovery (`auto-reconnect`), the graphics pipeline (`graphics`) and AAC/ADPCM audio (`audio-codecs`).

## Protocol coverage

Capability advertisements must match the implemented messages, enabled features
and connection settings. Server confirmation determines the codecs actually
permitted on the connection. Unsupported extensions must stay unadvertised.

| Area | Implemented scope and boundaries |
| --- | --- |
| Connection | NLA/HYBRID_EX and explicit RDSTLS negotiation; GCC, MCS channel joins, licensing completion, activation and reactivation. The caller supplies verified TLS and authentication. |
| Desktop settings | Color depth, desktop scale, monitor layout, font smoothing, independent audio playback and microphone flags. Callers can supply a UTC bias and recurring daylight saving rules through `ClientConfig::time_zone`. The default is unnamed UTC. |
| Session | Coalesced Share PDUs, startup status/error notifications, fast-path fragmentation, disconnects and frame acknowledgements. Optional automatic reconnection uses a volatile cookie bound to the authenticated session. |
| Bulk compression | Receive MPPC (4.0 and 5.0), NCrush (6.0) and XCrush (6.1). Set `ClientConfig::bulk_compression` to the highest package to offer. The default is off. |
| Bitmap graphics | Raw 8/15/16/24/32-bit, interleaved RLE, planar, NSCodec, palettes, surface commands and pointers. NSCodec and lossy planar modes are opt-in. Classic GDI handles blits, multi-rectangle orders, NineGrid, lines, polygons, ellipses, glyphs and saved regions. Bitmap, glyph, fragment, brush and offscreen caches have explicit limits. |
| Graphics pipeline | RemoteFX, Progressive, ClearCodec, planar, alpha, AVC420 and AVC444/v2. Includes surface copies, bitmap cache, reset and scaled desktop output mapping for negotiated GFX 10.5–10.7. AVC follows the confirmed version and flags. Callers may provide a platform H.264 decoder. OpenH264 handles unsupported devices and formats. |
| Video | MS-RDPEVOR H.264 presentations use MS-RDPEGT geometry, clipping and desktop composition. Requires the graphics pipeline and permission to use lossy codecs. |
| Cache | Opt-in persistent cache import and export for GFX and classic revision 2 bitmap caches. The host authenticates the peer and stores the bitmaps. |
| Input | Fast/slow-path scancodes, Unicode, mouse buttons and wheels, with capability checks and release of tracked keys/buttons. Use `Input::RelativeMouse` with native pointer deltas only when `ConnectionInfo::relative_mouse()` is true. Hosts can synchronize Caps, Num, Scroll and Kana Lock on focus and receive server keyboard indicator updates. MS-RDPEI sends native multitouch frames and negotiates version 2.0 for single-pen hover, tip contact, buttons, pressure, twist and tilt. Hosts receive the server IME open state and conversion flags in `Event::KeyboardIme`. |
| Virtual channels | Bounded static-channel reassembly and dynamic-channel versions 1–3. Reliable v3 channels decode mixed plain and RDP8-Lite blocks with independent histories. When bulk compression is enabled, the client compresses outgoing blocks only if it saves bytes. One ECHO listener supports server-initiated probes over TCP or reliable UDP (MS-RDPEECO). |
| RemoteApp | Standard RAIL handshake, application execution, launch results, window/desktop orders, focus, system commands and local move/resize messages. The caller owns native windows and input. Enhanced RemoteApp/GFX window mapping and notification-area integration are not implemented. |
| Clipboard | Unicode text, image/HTML formats, file streaming and locking, subject to caller policy and peer capabilities. |
| Audio | Static RDPSND and reliable or lossy dynamic playback, microphone negotiation, PCM and optional AAC/ADPCM codecs. The caller owns devices and capture permission. |
| Display and devices | Dynamic monitor layouts, server monitor rectangles from Share and GFX updates, and drive redirection. Enable `ClientConfig::live_drives` and wait for `Event::Drives` with `hotplug` before calling `Session::attach_drive` or `Session::detach_drive`. The caller performs filesystem operations and directory change notifications. Register an optional printer, serial port or smart-card reader with `ClientConfig::peripherals`. Handle `Event::DriveRequest` for the announced device ID and return its completion. |
| Host extensions | Register named listeners in `ClientConfig::dynamic_channels`. Handle `Event::DynamicChannel` and reply with `Session::send_dynamic_channel`. The `camera`, `usb` and `webauthn` modules handle protocol messages. The caller owns devices, permissions and user interaction. Camera streams expose native media types. USB supports alternate settings, per-packet isochronous completion and ASAP scheduling. |
| Multitransport | UDP transports, authenticated tunnel framing, channel migration and network measurement. The caller supplies TLS/DTLS, sockets and timing. |
| Licensing | Optional CAL challenge, issuance, upgrades and reuse. On `Connector::license_requested`, call `configure_licensing` with a stable client identity, fresh entropy and any matching local CAL before advancing the packet. New license requests currently require ISO-8859-1 user and machine names. Protect each `HandshakeOutput::issued_license` in local storage. |

For Connection Broker, enable `Connector::with_server_redirection`, parse the
handoff with `connection::BrokerRedirection::parse` and validate the destination
before using `connection::broker_request`. The `gateway` module handles MS-TSGU
packets. The caller verifies the destination, authenticates to the gateway and
supplies the network transport.
Enhanced RemoteApp and Standard RDP Security remain outside this library's scope.

## Verification

The release build runs protocol tests for the shipped feature set on Ubuntu and
Windows, and minimal/all-feature suites on Ubuntu. Regression coverage includes
the offline server transcript, truncation at every connection phase, capability
selection, codec fixtures, channel framing and session lifecycle.

From this directory:

```sh
cargo test --no-default-features
cargo test --all-features
cargo clippy --all-features --all-targets -- -D warnings
```

Real-server coverage remains separate: the opt-in RustTerm RDP integration test
checks connection, decoded pixels and presentation acknowledgements. Unit tests
do not establish visual parity with mstsc or compatibility with every server.

Wire formats and capability rules follow Microsoft's
[RDP core specification](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpbcgr/732394f5-e2b5-4ac5-8a0a-35345386b0d1),
[graphics negotiation specification](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpegfx/31c6e2b1-335b-4a75-9454-bb2309958c21)
and the extension sections cited in the corresponding source modules.

See the [API reference](https://docs.rs/rustrdp) and
[offline example](examples/replay.rs). To build the documentation from the crate directory:

```sh
cargo doc --all-features --no-deps
```
