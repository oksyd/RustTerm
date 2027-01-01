# RustRDP

[![crates.io version](https://img.shields.io/crates/v/rustrdp)](https://crates.io/crates/rustrdp)
[![Rust](https://img.shields.io/badge/rust-1.101.0%2B-orange.svg)](Cargo.toml)
[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)

A Sans-I/O RDP client protocol engine. Applications own the network, server
verification, sign-in, rendering, storage and device permissions.

The default build uses the Rust standard library. Enable `licensing` for CALs,
`auto-reconnect` for session recovery, `graphics` for the graphics pipeline,
`parallel` for parallel graphics work and `audio-codecs` for AAC and ADPCM.
The `enterprise` feature adds RD Gateway, Connection Broker routing, multiparty
control and enterprise device protocols. RustTerm enables it through
`rdp-enterprise`. Each device still requires explicit host permission.

## Driving a connection

1. Select a `connection::NegotiationMode`. For NLA, verify TLS and complete CredSSP on the same transport. Use RDSTLS only for a trusted handoff. With `enterprise`, send session selectors before negotiation through `connection::preconnection_pdu`.
2. Start a `Connector` and feed complete frames to `advance`. Process every packet and event in order.
3. If `license_requested` returns true, call `configure_licensing` with a stable identity, fresh entropy and any matching local CAL before advancing the packet. Protect issued licenses in local storage. Set `ClientConfig::license_code_page` for a specific ANSI license server.
4. Take the active `Session` from `HandshakeOutput`. Preserve its graphics and compression state, acknowledge presented frames and release tracked input when local focus is lost.

For a GNOME remote-login handoff, keep RDSTLS on the verified destination.
With `enterprise`, enable `Connector::with_server_redirection` for RDS
collections, parse `connection::BrokerRedirection` and validate each target.
The `gateway` module handles MS-TSGU messages and UDP authorization. The caller
authenticates the gateway, enforces its resource policy and owns the sockets.

When a remote clipboard descriptor omits a file size, the session queries the
server before emitting `Event::ClipboardFiles`. Track the offer ID and remaining
count with `Session::pending_clipboard_file_sizes`. If progress stalls, call
`Session::cancel_remote_files` for that offer, then `Session::request_clipboard`
to try the other formats. Send the resulting packets in order. A server that
explicitly declines a file list or size query triggers this fallback automatically.

## Protocol coverage

The effective capabilities depend on the selected features, profile and server response.

| Area | Scope |
| --- | --- |
| Connection | NLA, HYBRID_EX, TLS-only sessions, RDSTLS, GCC, MCS channel joins, activation and reactivation. |
| Session | Logon notifications, monitor layouts, desktop effects, startup programs, IME state, time zone, display control, `Session::refresh_rect`, frame acknowledgements and optional GFX quality feedback. |
| Transport | Fast-path fragmentation, coalesced Share PDUs, MPPC, NCrush, XCrush, UDP multitransport, channel migration and network measurements. The host provides TLS, DTLS and timing. |
| Classic graphics | 8/15/16/24/32-bit bitmaps, RLE, planar, NSCodec, palettes, pointers, GDI orders, offscreen surfaces and bitmap caches including revision 3. |
| Graphics pipeline | RemoteFX, Progressive, ClearCodec, planar, alpha, AVC420, AVC444/v2, scaled output and window mapping. Hosts can supply an H.264 decoder. GFX and classic bitmap persistence are opt-in. |
| Audio and video | Local, remote or disabled playback, static and dynamic RDPSND, microphone capture, PCM, G.711 and optional AAC/ADPCM codecs. MS-RDPEVOR uses H.264 and MS-RDPEGT geometry. |
| Input | Scan codes, Unicode, buttons, wheels, negotiated relative motion and lock-key synchronization. MS-RDPEI supports touch, a single pen in 2.0 and simultaneous pens in 3.0. Check `Session::pen_capacity` before sending pen samples. |
| Virtual channels | Register listeners in `ClientConfig::static_channels` and `dynamic_channels`. Dynamic versions 1–3 include mixed plain and RDP8-Lite blocks on reliable v3 channels. MS-RDPEECO and MS-RDPEMC are available for supported sessions. |
| RemoteApp | RAIL launch, focus, system commands, move and resize, window orders, icons, notification-area updates, IME synchronization and GFX window surfaces. The host creates native windows and forwards input. |
| Clipboard and drives | Text, images, HTML, streamed files, locks, drive hotplug, directory watches and byte-range locks. The host supplies the filesystem and enforces access permissions. |
| Cameras | The host selects cameras, requests permission and supplies media samples. |
| Enterprise | RD Gateway, RDS broker routing, session selectors, Restricted Admin, multiparty control, printers and XPS, smart cards, serial and parallel ports, USB, portable devices, WebAuthn and location. |

## Verification

The release build runs protocol tests for the shipped feature set on Ubuntu and
Windows, and minimal/all-feature suites on Ubuntu. Regression coverage includes
the offline server transcript, truncation at every connection phase, capability
selection, codec fixtures, channel framing and session lifecycle.

The `freerdp_clipboard` test replays a recorded FreeRDP 3.33.1 session. It
checks outgoing clipboard requests byte for byte and verifies file reads,
text fallback after refusals and the next copy on the same connection.
It runs offline without a FreeRDP installation or access to the system clipboard.

Run the test suites from the crate directory.

```sh
cargo test --no-default-features
cargo test --all-features
cargo clippy --all-features --all-targets -- -D warnings
```

The opt-in RustTerm integration test checks a live connection, decoded pixels
and presentation acknowledgements. Visual parity and device interoperability
require testing on the target server and client hardware.

Wire formats and capability rules follow Microsoft's
[RDP core specification](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpbcgr/732394f5-e2b5-4ac5-8a0a-35345386b0d1),
[graphics negotiation specification](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpegfx/31c6e2b1-335b-4a75-9454-bb2309958c21)
and the extension sections cited in the corresponding source modules.

See the [API reference](https://docs.rs/rustrdp) and
[offline example](examples/replay.rs). To build the documentation locally, run

```sh
cargo doc --all-features --no-deps
```
