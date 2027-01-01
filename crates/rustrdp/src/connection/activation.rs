//! Capability exchange and finalization, MS-RDPBCGR 2.2.1.13–22 / 2.2.7.

use crate::{
    ClientConfig, ConnectionInfo, Error, Result,
    wire::{self, Reader},
};

struct ServerCapabilities {
    multifragment: bool,
    large_pointer: u16,
    bitmap_cache: Option<crate::graphics::gdi::CacheV2>,
    rail: u32,
    window_list: u32,
    icons: (u8, u16),
}

const NSCODEC_GUID: [u8; 16] = [
    0xb9, 0x1b, 0x8d, 0xca, 0x0f, 0x00, 0x4f, 0x15, 0x58, 0x9f, 0xae, 0x2d, 0x1a, 0x87, 0xe2, 0xd6,
];

/// Accept a Demand Active Share Control PDU, including its six-byte header.
///
/// The returned packets include Confirm Active and connection finalization.
/// Keep input disabled until [`ActivationFinalizer`] accepts the server replies.
pub(crate) fn reactivate(
    config: &ClientConfig,
    info: &mut ConnectionInfo,
    demand_active: &[u8],
    cache: Option<&mut Vec<crate::CachedBitmap>>,
) -> Result<Vec<Vec<u8>>> {
    activate_cached(config, info, demand_active, true, cache)
}

#[cfg(test)]
pub(super) fn activate(
    config: &ClientConfig,
    info: &mut ConnectionInfo,
    packet: &[u8],
    reactivation: bool,
) -> Result<Vec<Vec<u8>>> {
    activate_cached(config, info, packet, reactivation, None)
}

pub(super) fn activate_cached(
    config: &ClientConfig,
    info: &mut ConnectionInfo,
    packet: &[u8],
    reactivation: bool,
    mut cache: Option<&mut Vec<crate::CachedBitmap>>,
) -> Result<Vec<Vec<u8>>> {
    if packet.len() > config.limits.max_pdu {
        return Err(Error::Limit("Demand Active PDU"));
    }
    // Commit negotiated state only after the entire PDU and outbound packets
    // have been checked, so malformed reactivation cannot resize the display.
    let mut negotiated = info.clone();
    let mut capabilities = demand_active(config, &mut negotiated, packet)?;
    let send_list = capabilities.bitmap_cache.is_some() && !reactivation;
    if config.remote_app.is_some() || negotiated.color_depth <= 8 {
        capabilities.bitmap_cache = None;
    } else if let Some(negotiated) = &mut capabilities.bitmap_cache {
        negotiated.send_list = send_list;
        negotiated.persistent = cache.is_some();
    }
    let mut packets = vec![confirm_active(config, &negotiated, &capabilities)?];
    let mut synchronize = [1, 0, 0, 0];
    synchronize[2..4].copy_from_slice(&negotiated.server_id.to_le_bytes());
    packets.push(wire::share_data(
        negotiated.user_id,
        negotiated.io_channel_id,
        negotiated.share_id,
        31,
        &synchronize,
    )?);
    for action in [4u16, 1] {
        let mut control = [0; 8];
        control[..2].copy_from_slice(&action.to_le_bytes());
        packets.push(wire::share_data(
            negotiated.user_id,
            negotiated.io_channel_id,
            negotiated.share_id,
            20,
            &control,
        )?);
    }
    if !reactivation {
        let keys = cache
            .as_mut()
            .map(|entries| {
                crate::graphics::gdi::prepare_keys(
                    entries,
                    &negotiated,
                    config.limits,
                    capabilities.bitmap_cache.is_some_and(|v| v.persistent),
                )
            })
            .unwrap_or_default();
        if send_list {
            // MS-RDPBCGR 2.2.1.17.1. Only cache 2 is persistent. Empty clients
            // complete initialization with a single FIRST | LAST list.
            const PER_LIST: usize = 169;
            let total = keys.len();
            let mut start = 0;
            loop {
                let end = (start + PER_LIST).min(total);
                let mut list = vec![0u8; 24];
                list[4..6].copy_from_slice(&((end - start) as u16).to_le_bytes());
                list[14..16].copy_from_slice(&(total as u16).to_le_bytes());
                list[20] = u8::from(start == 0) | (u8::from(end == total) << 1);
                for key in &keys[start..end] {
                    list.extend(key.to_le_bytes());
                }
                packets.push(wire::share_data(
                    negotiated.user_id,
                    negotiated.io_channel_id,
                    negotiated.share_id,
                    43,
                    &list,
                )?);
                if end == total {
                    break;
                }
                start = end;
            }
        }
    }
    packets.push(wire::share_data(
        negotiated.user_id,
        negotiated.io_channel_id,
        negotiated.share_id,
        39,
        &[0, 0, 0, 0, 3, 0, 50, 0],
    )?);
    *info = negotiated;
    Ok(packets)
}

pub(super) fn share_body(packet: &[u8], kind: u16) -> Result<&[u8]> {
    let mut reader = Reader::new(packet);
    if usize::from(reader.u16_le()?) != packet.len() || reader.u16_le()? != (kind | 0x10) {
        return Err(Error::Invalid("Share Control header"));
    }
    let _source = reader.u16_le()?;
    Ok(reader.remaining())
}

/// Notifications can precede the first Demand Active. In particular, preserve
/// the server's Set Error Info code instead of reporting a malformed activation.
pub(super) fn before_demand(packet: &[u8]) -> Result<bool> {
    match packet.get(2..4) {
        Some([0x16, 0]) => {
            let mut reader = Reader::new(share_body(packet, 6)?);
            let _share = reader.u32_le()?;
            let length = usize::from(reader.u16_le()?);
            reader.skip(length)?;
            reader.finish()?;
            Ok(true)
        }
        Some([0x17, 0]) => {
            let mut reader = Reader::new(share_body(packet, 7)?);
            reader.skip(8)?; // shareId, padding, streamId, uncompressedLength
            let kind = reader.u8()?;
            if reader.u8()? != 0 || reader.u16_le()? != 0 {
                return Err(Error::Unsupported("compressed startup notification"));
            }
            if !matches!(kind, 47 | 54) {
                return Err(Error::Invalid("notification before Demand Active"));
            }
            let code = reader.u32_le()?;
            reader.finish()?;
            if kind == 47 && code != 0 {
                return Err(Error::Disconnect(code));
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn demand_active(
    config: &ClientConfig,
    info: &mut ConnectionInfo,
    packet: &[u8],
) -> Result<ServerCapabilities> {
    let mut reader = Reader::new(share_body(packet, 1)?);
    info.server_id = u16::from_le_bytes([packet[4], packet[5]]);
    // FreeRDP can use the attached client's user ID as the Share Control source.
    if info.server_id < 1001 {
        return Err(Error::Invalid("server channel identifier"));
    }
    info.share_id = reader.u32_le()?;
    let descriptor_length = usize::from(reader.u16_le()?);
    let capabilities_length = usize::from(reader.u16_le()?);
    reader.skip(descriptor_length)?;
    let mut caps = Reader::new(reader.take(capabilities_length)?);
    let count = usize::from(caps.u16_le()?);
    caps.skip(2)?;
    if count > 64 {
        return Err(Error::Limit("capability count"));
    }
    let mut seen = [false; 32];
    let mut server = ServerCapabilities {
        multifragment: false,
        large_pointer: 0,
        bitmap_cache: None,
        rail: 0,
        window_list: 0,
        icons: (0, 0),
    };
    info.fastpath_input = false;
    info.unicode_input = false;
    info.relative_mouse = false;
    info.mouse_extended = false;
    info.horizontal_wheel = false;
    info.vc_chunk_size = 1600;
    info.surface_commands = 0;
    info.nscodec = false;
    info.frame_acknowledgements = false;
    info.refresh_rect_supported = false;
    info.suppress_output_supported = false;
    for _ in 0..count {
        let kind = usize::from(caps.u16_le()?);
        let length = usize::from(caps.u16_le()?);
        if length < 4 {
            return Err(Error::Invalid("capability length"));
        }
        if let Some(entry) = seen.get_mut(kind) {
            if *entry {
                return Err(Error::Invalid("duplicate capability"));
            }
            *entry = true;
        }
        let mut cap = Reader::new(caps.take(length - 4)?);
        match kind {
            1 => {
                cap.skip(4)?;
                if cap.u16_le()? != 0x0200 {
                    return Err(Error::Unsupported("capability protocol version"));
                }
                cap.skip(12)?;
                info.refresh_rect_supported = cap.u8()? != 0;
                info.suppress_output_supported = cap.u8()? != 0;
            }
            2 => {
                info.color_depth = cap.u16_le()?;
                if !matches!(info.color_depth, 8 | 15 | 16 | 24 | 32) {
                    return Err(Error::Unsupported("desktop color depth"));
                }
                cap.skip(6)?;
                info.width = cap.u16_le()?;
                info.height = cap.u16_le()?;
                config.limits.frame_bytes(info.width, info.height)?;
                cap.skip(12)?;
            }
            13 => {
                let flags = cap.u16_le()?;
                if flags & 1 == 0 {
                    return Err(Error::Invalid("server scancode capability"));
                }
                info.fastpath_input = flags & 0x28 != 0;
                info.unicode_input = flags & 0x10 != 0;
                info.relative_mouse = flags & 0x80 != 0 && config.remote_app.is_none();
                info.mouse_extended = flags & 4 != 0;
                info.horizontal_wheel = flags & 0x100 != 0;
                cap.skip(82)?;
            }
            18 => {
                server.bitmap_cache = (cap.u8()? & 1 != 0).then(Default::default);
                cap.skip(3)?;
            }
            20 => {
                let _compression = cap.u32_le()?;
                if cap.remaining_len() >= 4 {
                    let chunk = cap.u32_le()? as usize;
                    if !(1600..=16256).contains(&chunk) {
                        return Err(Error::Invalid("virtual channel chunk size"));
                    }
                    if chunk > config.limits.max_channel_message {
                        return Err(Error::Limit("virtual channel chunk size"));
                    }
                    info.vc_chunk_size = chunk;
                }
            }
            23 => server.rail = cap.u32_le()?,
            24 => {
                server.window_list = cap.u32_le()?;
                server.icons = (
                    cap.u8()?.min(crate::remote_app::ICON_CACHES),
                    cap.u16_le()?.min(crate::remote_app::ICON_ENTRIES),
                );
            }
            26 => {
                let _server_max_request = cap.u32_le()?;
                server.multifragment = true;
            }
            27 => server.large_pointer = cap.u16_le()? & 3,
            28 => {
                info.surface_commands = cap.u32_le()? & 0x52;
                cap.skip(4)?;
            }
            29 => {
                let count = cap.u8()?;
                for _ in 0..count {
                    let guid = cap.take(16)?;
                    let _server_codec_id = cap.u8()?;
                    let length = usize::from(cap.u16_le()?);
                    cap.skip(length)?;
                    if guid == NSCODEC_GUID {
                        // Server properties are opaque. FreeRDP sends four
                        // reserved bytes, not the three-byte client container.
                        info.nscodec = true;
                    }
                }
                cap.finish()?;
            }
            30 => {
                let _server_window = cap.u32_le()?;
                info.frame_acknowledgements = true;
            }
            _ => continue,
        }
        // A capability may acquire fields in a later protocol revision.
        // Known mandatory prefixes are checked; extension bytes are opaque.
    }
    caps.finish()?;
    let _session_id = reader.u32_le()?;
    reader.finish()?;
    if !seen[1] || !seen[2] || !seen[13] {
        return Err(Error::Invalid(
            "missing general, bitmap or input capability",
        ));
    }
    if config.remote_app.is_some() && (server.rail & 1 == 0 || server.window_list == 0) {
        return Err(Error::Unsupported("server RemoteApp capabilities"));
    }
    if config.remote_app.is_some() {
        use crate::remote_app::shell::{HANDSHAKE_EX, IME, SERVER_IME, SHELL};
        let mut flags = 1 | SHELL;
        if server.rail & IME != 0 {
            flags |= IME | SERVER_IME;
        }
        if config.graphics_pipeline {
            flags |= HANDSHAKE_EX;
        }
        info.rail_support = flags & server.rail;
        info.surface_commands &= !0x10;
    } // no per-desktop frame markers
    // NSCodec always discards chroma bits, even at color-loss level 1.
    info.nscodec &= config.allow_lossy_bitmaps
        && info.color_depth == 32
        && (info.surface_commands & 0x42 != 0
            || (config.remote_app.is_none() && server.bitmap_cache.is_some()));
    info.frame_acknowledgements &=
        config.frame_acknowledgements.is_some() && info.surface_commands & 0x10 != 0;
    Ok(server)
}

fn capability(out: &mut Vec<u8>, count: &mut u16, kind: u16, data: &[u8]) {
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&((data.len() + 4) as u16).to_le_bytes());
    out.extend_from_slice(data);
    *count += 1;
}

fn confirm_active(
    config: &ClientConfig,
    info: &ConnectionInfo,
    server: &ServerCapabilities,
) -> Result<Vec<u8>> {
    let mut caps = Vec::new();
    let mut count = 0;

    let mut general = [0; 20];
    // TS_GENERAL_CAPABILITYSET. Do not claim an X server on Wayland.
    general[..4].copy_from_slice(&match std::env::consts::OS {
        "windows" => [1, 0, 3, 0],
        "ios" => [5, 0, 0, 0],
        "macos" => [6, 0, 0, 0],
        "android" => [7, 0, 0, 0],
        _ if cfg!(unix) => [4, 0, 0, 0],
        _ => [0; 4],
    });
    general[4..6].copy_from_slice(&0x0200u16.to_le_bytes());
    // Microsoft servers require LONG_CREDENTIALS_SUPPORTED together with
    // FASTPATH_OUTPUT_SUPPORTED (MS-RDPBCGR 6, notes 24–25). Save Session Info
    // already accepts the long logon form during activation and active sessions.
    let flags = 0x0405u16 | u16::from(config.auto_reconnect_enabled()) << 3;
    general[10..12].copy_from_slice(&flags.to_le_bytes());
    capability(&mut caps, &mut count, 1, &general);

    let mut bitmap = [0; 24];
    bitmap[..2].copy_from_slice(&info.color_depth.to_le_bytes());
    for offset in [2, 4, 6, 14, 16, 20] {
        bitmap[offset..offset + 2].copy_from_slice(&1u16.to_le_bytes());
    }
    bitmap[8..10].copy_from_slice(&info.width.to_le_bytes());
    bitmap[10..12].copy_from_slice(&info.height.to_le_bytes());
    bitmap[19] = 8 | if config.allow_lossy_bitmaps { 6 } else { 0 };
    capability(&mut caps, &mut count, 2, &bitmap);

    let mut orders = [0; 84];
    orders[20..22].copy_from_slice(&1u16.to_le_bytes());
    orders[22..24].copy_from_slice(&20u16.to_le_bytes());
    orders[26..28].copy_from_slice(&1u16.to_le_bytes());
    orders[30..32].copy_from_slice(&0x000au16.to_le_bytes());
    let mut cache_caps = [0; 36];
    if config.remote_app.is_none() {
        crate::graphics::gdi::advertise(
            info.color_depth,
            &mut orders,
            &mut cache_caps,
            server.bitmap_cache,
        );
    }
    let classic = config.remote_app.is_none();
    let nine_grid = if classic && info.color_depth > 8 {
        crate::graphics::gdi::nine_grid_capability(config.limits, &mut orders)
    } else {
        None
    };
    capability(&mut caps, &mut count, 3, &orders);
    capability(
        &mut caps,
        &mut count,
        if server.bitmap_cache.is_some() { 19 } else { 4 },
        &cache_caps,
    );

    if classic && info.color_depth == 8 {
        capability(&mut caps, &mut count, 10, &[6, 0, 0, 0]);
    }
    let cache = config.limits.max_pointer_cache as u16;
    let mut pointer = [0; 6];
    pointer[..2].copy_from_slice(&1u16.to_le_bytes());
    pointer[2..4].copy_from_slice(&cache.to_le_bytes());
    pointer[4..6].copy_from_slice(&cache.to_le_bytes());
    capability(&mut caps, &mut count, 8, &pointer);

    let mut input = [0; 84];
    let flags = 0x0001u16
        | if info.relative_mouse { 0x80 } else { 0 }
        | if info.mouse_extended { 4 } else { 0 }
        | if info.horizontal_wheel { 0x100 } else { 0 }
        | if info.fastpath_input { 0x0028 } else { 0 }
        | if info.unicode_input { 0x0010 } else { 0 };
    input[..2].copy_from_slice(&flags.to_le_bytes());
    input[4..8].copy_from_slice(&config.desktop.keyboard.layout.to_le_bytes());
    input[8..20].copy_from_slice(&config.desktop.keyboard.hardware());
    capability(&mut caps, &mut count, 13, &input);
    capability(&mut caps, &mut count, 15, &u32::from(classic).to_le_bytes());
    let glyphs = if classic {
        crate::graphics::gdi::glyph_capability()
    } else {
        [0; 48]
    };
    capability(&mut caps, &mut count, 16, &glyphs);
    let offscreen = if classic {
        crate::graphics::gdi::offscreen_capability(info.color_depth, config.limits)
    } else {
        [0; 8]
    };
    capability(&mut caps, &mut count, 17, &offscreen);
    if let Some(grid) = nine_grid {
        capability(&mut caps, &mut count, 21, &grid);
    }

    let mut channel = [0; 8];
    if config.bulk_compression.is_some() {
        channel[..4].copy_from_slice(&1u32.to_le_bytes()); // VCCAPS_COMPR_SC
    }
    channel[4..8].copy_from_slice(&(info.vc_chunk_size as u32).to_le_bytes());
    capability(&mut caps, &mut count, 20, &channel);
    if config.remote_app.is_some() {
        capability(&mut caps, &mut count, 23, &info.rail_support.to_le_bytes());
        let mut windows = [0; 7];
        windows[..4].copy_from_slice(&server.window_list.min(2).to_le_bytes());
        windows[4] = server.icons.0;
        windows[5..].copy_from_slice(&server.icons.1.to_le_bytes());
        capability(&mut caps, &mut count, 24, &windows);
    }
    capability(&mut caps, &mut count, 12, &[0; 4]); // no beep
    capability(&mut caps, &mut count, 14, &[1, 0, 0, 0]);

    if info.surface_commands != 0 {
        let mut commands = [0; 8];
        commands[..4].copy_from_slice(&info.surface_commands.to_le_bytes());
        capability(&mut caps, &mut count, 28, &commands);
    }
    if info.nscodec {
        let mut codec = vec![1];
        codec.extend_from_slice(&NSCODEC_GUID);
        codec.push(1);
        codec.extend_from_slice(&3u16.to_le_bytes());
        codec.extend_from_slice(&[1, 1, 3]);
        capability(&mut caps, &mut count, 29, &codec);
    }
    if info.frame_acknowledgements
        && let Some(window) = config.frame_acknowledgements
    {
        capability(&mut caps, &mut count, 30, &window.get().to_le_bytes());
    }

    if server.multifragment {
        let maximum = u32::try_from(config.limits.max_pdu.min(config.limits.max_bitmap_bytes))
            .map_err(|_| Error::Limit("multifragment buffer"))?;
        capability(&mut caps, &mut count, 26, &maximum.to_le_bytes());
        let mut flags = 0u16;
        if config.limits.max_pointer_size >= 96 && maximum >= 38_055 {
            flags |= server.large_pointer & 1;
        }
        if config.limits.max_pointer_size >= 384 && maximum >= 608_299 {
            flags |= server.large_pointer & 2;
        }
        if flags != 0 {
            capability(&mut caps, &mut count, 27, &flags.to_le_bytes());
        }
    }

    let descriptor = b"RustRDP\0";
    let mut body = Vec::with_capacity(caps.len() + descriptor.len() + 14);
    body.extend_from_slice(&info.share_id.to_le_bytes());
    body.extend_from_slice(&1002u16.to_le_bytes());
    body.extend_from_slice(&(descriptor.len() as u16).to_le_bytes());
    body.extend_from_slice(&((caps.len() + 4) as u16).to_le_bytes());
    body.extend_from_slice(descriptor);
    body.extend_from_slice(&count.to_le_bytes());
    body.extend_from_slice(&[0, 0]);
    body.extend_from_slice(&caps);
    wire::mcs_send_data(
        info.user_id,
        info.io_channel_id,
        &wire::share_control(info.user_id, 3, &body)?,
    )
}

/// Validates server Synchronize, Cooperate, Granted Control and Font Map PDUs.
/// Receives Share Data payloads after the session has decompressed them.
#[derive(Debug)]
pub(crate) struct ActivationFinalizer {
    share_id: u32,
    stage: u8,
}

impl ActivationFinalizer {
    pub fn new(info: &ConnectionInfo) -> Self {
        Self {
            share_id: info.share_id,
            stage: 0,
        }
    }

    #[cfg(test)]
    pub fn advance(&mut self, packet: &[u8]) -> Result<bool> {
        if self.stage >= 4 {
            return Err(Error::Invalid("completed activation"));
        }
        let mut reader = Reader::new(share_body(packet, 7)?);
        let share_id = reader.u32_le()?;
        reader.skip(2)?; // pad, streamId (zero is permitted for Synchronize)
        let _uncompressed_length = reader.u16_le()?;
        let kind = reader.u8()?;
        let compression = reader.u8()?;
        let compressed_length = reader.u16_le()?;
        if compression != 0 || compressed_length != 0 {
            return Err(Error::Unsupported("compressed activation PDU"));
        }
        self.advance_data(share_id, kind, reader.remaining())
    }

    pub(crate) fn advance_data(&mut self, share_id: u32, kind: u8, payload: &[u8]) -> Result<bool> {
        if self.stage >= 4 {
            return Err(Error::Invalid("completed activation"));
        }
        let mut reader = Reader::new(payload);
        if kind == 47 {
            let code = reader.u32_le()?;
            reader.finish()?;
            if code != 0 {
                return Err(Error::Disconnect(code));
            }
            return Ok(false);
        }
        if kind == 54 {
            let _status = reader.u32_le()?;
            reader.finish()?;
            return Ok(false);
        }
        if share_id != self.share_id {
            return Err(Error::Invalid("activation share identifier"));
        }
        match (self.stage, kind) {
            (0, 31) => {
                if reader.u16_le()? != 1 {
                    return Err(Error::Invalid("Synchronize message type"));
                }
                reader.skip(2)?;
            }
            (1 | 2, 20) => {
                let expected = if self.stage == 1 { 4 } else { 2 };
                if reader.u16_le()? != expected {
                    return Err(Error::Invalid("activation control action"));
                }
                reader.skip(6)?;
            }
            (3, 40) => reader.skip(8)?,
            _ => return Err(Error::Invalid("activation PDU sequence")),
        }
        // The synchronization target, control identifiers and all Font Map
        // fields MUST be ignored (MS-RDPBCGR 3.2.5.3.19–22).
        reader.finish()?;
        self.stage += 1;
        Ok(self.stage == 4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> ConnectionInfo {
        let config = ClientConfig::default();
        ConnectionInfo {
            user_id: 1001,
            server_id: 1002,
            io_channel_id: 1003,
            share_id: 1,
            width: config.width,
            height: config.height,
            color_depth: 32,
            channels: vec![],
            fastpath_input: true,
            unicode_input: true,
            relative_mouse: false,
            mouse_extended: true,
            horizontal_wheel: true,
            vc_chunk_size: 1600,
            surface_commands: 0,
            nscodec: false,
            frame_acknowledgements: false,
            refresh_rect_supported: false,
            rail_support: 0,
            reconnecting: false,
            suppress_output_supported: false,
            message_channel_id: None,
            multitransport_flags: 0,
        }
    }

    fn demand(surface_commands: Option<u32>, nscodec: bool) -> Vec<u8> {
        demand_with_acknowledgements(surface_commands, nscodec, false)
    }

    fn demand_with_acknowledgements(
        surface_commands: Option<u32>,
        nscodec: bool,
        acknowledgements: bool,
    ) -> Vec<u8> {
        let mut caps = Vec::new();
        let mut count = 0;
        let mut general = [0; 20];
        general[4..6].copy_from_slice(&0x0200u16.to_le_bytes());
        capability(&mut caps, &mut count, 1, &general);
        let mut bitmap = [0; 24];
        bitmap[..2].copy_from_slice(&32u16.to_le_bytes());
        bitmap[8..10].copy_from_slice(&2u16.to_le_bytes());
        bitmap[10..12].copy_from_slice(&2u16.to_le_bytes());
        capability(&mut caps, &mut count, 2, &bitmap);
        let mut input = [0; 84];
        input[..2].copy_from_slice(&1u16.to_le_bytes());
        capability(&mut caps, &mut count, 13, &input);
        if let Some(flags) = surface_commands {
            let mut commands = flags.to_le_bytes().to_vec();
            commands.extend_from_slice(&[0; 4]);
            capability(&mut caps, &mut count, 28, &commands);
        }
        if nscodec {
            let mut codec = vec![1];
            codec.extend_from_slice(&NSCODEC_GUID);
            codec.push(1);
            codec.extend_from_slice(&4u16.to_le_bytes());
            codec.extend_from_slice(&[0; 4]); // FreeRDP server container.
            capability(&mut caps, &mut count, 29, &codec);
        }
        if acknowledgements {
            capability(&mut caps, &mut count, 30, &0u32.to_le_bytes());
        }
        let mut body = 1u32.to_le_bytes().to_vec();
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&((caps.len() + 4) as u16).to_le_bytes());
        body.extend_from_slice(&count.to_le_bytes());
        body.extend_from_slice(&[0; 2]);
        body.extend_from_slice(&caps);
        body.extend_from_slice(&[0; 4]);
        wire::share_control(1002, 1, &body).unwrap()
    }

    fn confirmed_caps(packet: &[u8]) -> Vec<(u16, Vec<u8>)> {
        let mut mcs = Reader::new(wire::x224_payload(packet).unwrap());
        assert_eq!(mcs.u8().unwrap(), 0x64);
        mcs.skip(5).unwrap();
        let length = wire::per_length(&mut mcs).unwrap();
        let mut body = Reader::new(share_body(mcs.take(length).unwrap(), 3).unwrap());
        mcs.finish().unwrap();
        body.skip(6).unwrap();
        let descriptor_length = usize::from(body.u16_le().unwrap());
        let capabilities_length = usize::from(body.u16_le().unwrap());
        body.skip(descriptor_length).unwrap();
        let mut caps = Reader::new(body.take(capabilities_length).unwrap());
        body.finish().unwrap();
        let count = caps.u16_le().unwrap();
        caps.skip(2).unwrap();
        let mut result = Vec::new();
        for _ in 0..count {
            let kind = caps.u16_le().unwrap();
            let length = usize::from(caps.u16_le().unwrap());
            result.push((kind, caps.take(length - 4).unwrap().to_vec()));
        }
        caps.finish().unwrap();
        result
    }

    #[test]
    fn relative_mouse_tracks_the_current_input_capability() {
        let mut info = info();
        for enabled in [true, false] {
            let mut request = demand(None, false);
            let index = request
                .windows(5)
                .position(|data| data == [13, 0, 88, 0, 1])
                .unwrap();
            if enabled {
                request[index + 4] |= 0x80;
            }
            let replies = reactivate(&ClientConfig::default(), &mut info, &request, None).unwrap();
            let (_, input) = confirmed_caps(&replies[0])
                .into_iter()
                .find(|(kind, _)| *kind == 13)
                .unwrap();
            assert_eq!(input[0] & 0x80 != 0, enabled);
        }
    }

    #[test]
    fn remote_app_requires_both_capabilities_and_declines_enhanced_graphics() {
        let config = ClientConfig {
            remote_app: Some(crate::remote_app::RemoteApp {
                program: "||calc".into(),
                ..Default::default()
            }),
            dynamic_resolution: false,
            ..Default::default()
        };
        let mut info = info();
        assert_eq!(
            activate(&config, &mut info, &demand(None, false), false).unwrap_err(),
            Error::Unsupported("server RemoteApp capabilities")
        );
        let mut request = demand(Some(0x52), true);
        let count = u16::from_le_bytes([request[14], request[15]]);
        let length = u16::from_le_bytes([request[12], request[13]]);
        let mut rail_caps = Vec::new();
        let mut rail_count = 0;
        capability(
            &mut rail_caps,
            &mut rail_count,
            23,
            &0xffffu32.to_le_bytes(),
        );
        capability(&mut rail_caps, &mut rail_count, 24, &[2, 0, 0, 0, 3, 12, 0]);
        request[14..16].copy_from_slice(&(count + rail_count).to_le_bytes());
        request[12..14].copy_from_slice(&(length + rail_caps.len() as u16).to_le_bytes());
        request.splice(request.len() - 4..request.len() - 4, rail_caps);
        let total = request.len() as u16;
        request[..2].copy_from_slice(&total.to_le_bytes());
        let response = activate(&config, &mut info, &request, false).unwrap();
        let caps = confirmed_caps(&response[0]);
        assert_eq!(
            caps.iter().find(|(kind, _)| *kind == 23).unwrap().1,
            0x1du32.to_le_bytes()
        );
        assert_eq!(
            caps.iter().find(|(kind, _)| *kind == 24).unwrap().1,
            [2, 0, 0, 0, 3, 12, 0]
        );
        assert_eq!(info.surface_commands, 0x42);
        assert!(!info.frame_acknowledgements);
    }

    #[test]
    fn refresh_rect_uses_the_negotiated_flag_and_inclusive_screen_coordinates() {
        use crate::graphics::Damage;
        for supported in [false, true] {
            let mut info = info();
            let mut server = demand(None, false);
            let general = server.windows(4).position(|p| p == [1, 0, 24, 0]).unwrap();
            server[general + 4 + 18] = u8::from(supported);
            server[general + 4 + 19] = 1;
            let config = ClientConfig::default();
            activate(&config, &mut info, &server, false).unwrap();
            let mut s = crate::Session::new(config, info.clone()).unwrap();
            let pixel = Damage {
                x: 1,
                y: 0,
                width: 1,
                height: 1,
            };
            let area = Damage {
                x: 0,
                y: 1,
                width: 2,
                height: 1,
            };
            let expected = wire::share_data(
                info.user_id,
                info.io_channel_id,
                info.share_id,
                33,
                &[2, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 1, 0, 1, 0],
            )
            .unwrap();
            assert_eq!(
                s.refresh_rect(&[pixel, area]).unwrap(),
                supported.then_some(expected)
            );
            if supported {
                for bad in [
                    vec![],
                    vec![area; 256],
                    vec![Damage { x: 1, ..area }],
                    vec![Damage { height: 0, ..area }],
                ] {
                    assert!(s.refresh_rect(&bad).is_err());
                }
            }
            s.set_display_updates(false).unwrap();
            assert!(s.refresh_rect(&[area]).unwrap().is_none());
        }
    }

    #[test]
    fn negotiated_display_suppression_restores_the_current_full_desktop_once() {
        for supported in [false, true] {
            let mut info = info();
            let mut server = demand(None, false);
            let general = server.windows(4).position(|p| p == [1, 0, 24, 0]).unwrap();
            server[general + 4 + 19] = u8::from(supported);
            let config = ClientConfig::default();
            activate(&config, &mut info, &server, false).unwrap();
            let packet = |payload: &[u8]| {
                wire::share_data(info.user_id, info.io_channel_id, info.share_id, 35, payload)
                    .unwrap()
            };
            let mut session = crate::Session::new(config, info.clone()).unwrap();
            assert_eq!(session.set_display_updates(true).unwrap(), None);
            assert_eq!(
                session.set_display_updates(false).unwrap(),
                supported.then(|| packet(&[0; 4]))
            );
            assert_eq!(session.set_display_updates(false).unwrap(), None);
            assert_eq!(
                session.set_display_updates(true).unwrap(),
                supported.then(|| packet(&[1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0]))
            );
            assert_eq!(session.set_display_updates(true).unwrap(), None);
        }
    }

    #[test]
    fn server_may_use_the_attached_user_as_its_share_source() {
        let mut info = info();
        info.user_id = 1002;
        activate(
            &ClientConfig::default(),
            &mut info,
            &demand(None, false),
            false,
        )
        .unwrap();
        assert_eq!(info.server_id, info.user_id);
        let mut invalid = demand(None, false);
        invalid[4..6].copy_from_slice(&1000u16.to_le_bytes());
        assert!(activate(&ClientConfig::default(), &mut info, &invalid, false).is_err());
        assert_eq!(info.server_id, 1002);
    }

    #[test]
    fn surface_negotiation_preserves_lossless_policy_and_server_capabilities() {
        for allow_lossy_bitmaps in [false, true] {
            let config = ClientConfig {
                allow_lossy_bitmaps,
                ..ClientConfig::default()
            };
            let mut info = info();
            let packets =
                activate(&config, &mut info, &demand(Some(0xffff_ffff), true), false).unwrap();
            assert_eq!(info.surface_commands, 0x52);
            assert_eq!(info.nscodec, allow_lossy_bitmaps);
            let caps = confirmed_caps(&packets[0]);
            let commands = &caps.iter().find(|(kind, _)| *kind == 28).unwrap().1;
            assert_eq!(commands, &[0x52, 0, 0, 0, 0, 0, 0, 0]);
            let codec = caps.iter().find(|(kind, _)| *kind == 29);
            assert_eq!(codec.is_some(), allow_lossy_bitmaps);
            if let Some((_, codec)) = codec {
                assert_eq!(codec[0], 1);
                assert_eq!(&codec[1..17], &NSCODEC_GUID);
                assert_eq!(&codec[17..], &[1, 3, 0, 1, 1, 3]);
            }
            assert!(!caps.iter().any(|(kind, _)| *kind == 30));
            let packets = reactivate(&config, &mut info, &demand(None, false), None).unwrap();
            assert_eq!(info.surface_commands, 0);
            assert!(!info.nscodec);
            assert!(
                !confirmed_caps(&packets[0])
                    .iter()
                    .any(|(kind, _)| matches!(kind, 28..=30))
            );
        }
        let config = ClientConfig {
            allow_lossy_bitmaps: true,
            ..ClientConfig::default()
        };
        let mut info = info();
        activate(&config, &mut info, &demand(Some(0x10), true), false).unwrap();
        assert_eq!(info.surface_commands, 0x10);
        assert!(!info.nscodec);
    }

    #[test]
    fn frame_acknowledgements_require_opt_in_server_support_and_frame_markers() {
        for window in [None, std::num::NonZeroU32::new(3)] {
            for server_acknowledgements in [false, true] {
                for commands in [None, Some(0x42), Some(0x52)] {
                    let config = ClientConfig {
                        frame_acknowledgements: window,
                        ..ClientConfig::default()
                    };
                    let mut info = info();
                    let packets = activate(
                        &config,
                        &mut info,
                        &demand_with_acknowledgements(commands, true, server_acknowledgements),
                        false,
                    )
                    .unwrap();
                    let expected = window.is_some()
                        && server_acknowledgements
                        && commands.is_some_and(|flags| flags & 0x10 != 0);
                    assert_eq!(info.frame_acknowledgements(), expected);
                    let caps = confirmed_caps(&packets[0]);
                    let acknowledgement = caps.iter().find(|(kind, _)| *kind == 30);
                    assert_eq!(acknowledgement.is_some(), expected);
                    if let Some((_, data)) = acknowledgement {
                        assert_eq!(data, &3u32.to_le_bytes());
                    }
                    let packets =
                        reactivate(&config, &mut info, &demand(None, false), None).unwrap();
                    assert!(!info.frame_acknowledgements());
                    assert!(
                        !confirmed_caps(&packets[0])
                            .iter()
                            .any(|(kind, _)| *kind == 30)
                    );
                }
            }
        }
    }

    #[test]
    fn frame_acknowledgement_window_is_finite_and_disabled_by_default() {
        let mut config = ClientConfig::default();
        assert_eq!(config.frame_acknowledgements, None);
        config.frame_acknowledgements = std::num::NonZeroU32::new(64);
        assert!(config.validate().is_ok());
        config.frame_acknowledgements = std::num::NonZeroU32::new(65);
        assert_eq!(
            config.validate(),
            Err(Error::Invalid("frame acknowledgement window"))
        );
    }

    #[test]
    fn classic_orders_and_cache_sizes_match_the_supported_color_depth() {
        let config = ClientConfig::default();
        let mut info = info();
        let server = ServerCapabilities {
            multifragment: true,
            large_pointer: 3,
            bitmap_cache: None,
            rail: 0,
            window_list: 0,
            icons: (0, 0),
        };
        for depth in [32, 24, 16, 8] {
            info.color_depth = depth;
            let caps = confirmed_caps(&confirm_active(&config, &info, &server).unwrap());
            let cap = |id| &caps.iter().find(|(kind, _)| *kind == id).unwrap().1;
            let supported: Vec<_> = cap(3)[32..64]
                .iter()
                .enumerate()
                .filter_map(|(i, n)| (*n == 1).then_some(i))
                .collect();
            if depth == 8 {
                assert!(
                    supported.contains(&0) && supported.contains(&3) && supported.contains(&27)
                );
                assert!(!supported.contains(&7));
                assert_eq!(&cap(4)[24..28], &[88, 2, 0, 1]);
                assert_eq!(cap(17)[0], 1);
                assert_eq!(cap(10), &[6, 0, 0, 0]);
                continue;
            }
            assert_eq!(
                supported,
                [
                    0, 1, 2, 3, 4, 7, 8, 9, 11, 15, 16, 17, 18, 19, 20, 21, 22, 24, 25, 26, 27
                ]
            );
            assert_eq!(cap(15), &[1, 0, 0, 0]);
            assert_eq!(&cap(3)[72..76], &230400u32.to_le_bytes());
            assert_eq!(&cap(16)[36..], &[64, 0, 0, 1, 0, 1, 0, 1, 3, 0, 0, 0]);
            assert_eq!(cap(17)[0], 1);
            assert_eq!(cap(21), &[2, 0, 0, 0, 0, 10, 0, 1]);
            assert_eq!(
                u16::from_le_bytes([cap(17)[4], cap(17)[5]]),
                2560 * depth.div_ceil(8)
            );
            assert_eq!(&cap(17)[6..], &100u16.to_le_bytes());
        }
    }
    #[test]
    fn keyboard_description_matches_client_core_and_input_capabilities() {
        let mut config = ClientConfig::default();
        config.desktop.keyboard = crate::KeyboardLayout {
            layout: 0x10407,
            language: 0x407,
            kind: 7,
            subtype: 2,
            function_keys: 15,
        };
        let mcs = crate::Connector::new(config.clone(), crate::SecurityProtocol::Hybrid)
            .unwrap()
            .start()
            .unwrap();
        let core = mcs.windows(4).position(|b| b == [1, 192, 234, 0]).unwrap();
        assert_eq!(&mcs[core + 16..core + 20], &0x10407u32.to_le_bytes());
        let server = ServerCapabilities {
            multifragment: true,
            large_pointer: 0,
            bitmap_cache: None,
            rail: 0,
            window_list: 0,
            icons: (0, 0),
        };
        let pdu = confirm_active(&config, &info(), &server).unwrap();
        let caps = confirmed_caps(&pdu);
        let input = &caps.iter().find(|(id, _)| *id == 13).unwrap().1;
        assert_eq!(
            &input[4..20],
            &[7, 4, 1, 0, 7, 0, 0, 0, 2, 0, 0, 0, 15, 0, 0, 0]
        );
        assert_eq!(&mcs[core + 56..core + 68], &input[8..20]);
    }
    #[test]
    fn confirm_active_advertises_complete_fast_path_output_support() {
        let config = ClientConfig::default();
        let info = info();
        let server = ServerCapabilities {
            multifragment: true,
            large_pointer: 3,
            bitmap_cache: None,
            rail: 0,
            window_list: 0,
            icons: (0, 0),
        };
        let packet = confirm_active(&config, &info, &server).unwrap();
        let caps = confirmed_caps(&packet);
        let general = &caps.iter().find(|(kind, _)| *kind == 1).unwrap().1;
        assert_eq!(general.len(), 20);
        if cfg!(windows) {
            assert_eq!(&general[..4], &[1, 0, 3, 0]);
        } else if cfg!(target_os = "linux") {
            assert_eq!(&general[..4], &[4, 0, 0, 0]);
        }
        assert_eq!(u16::from_le_bytes([general[10], general[11]]), 0x0405);
    }
    #[test]
    fn classic_bitmap_keys_are_chunked_before_font_list_and_filtered_by_origin() {
        let config = ClientConfig::default();
        let mut info = info();
        let mut demand = demand(None, false);
        let before = demand.len() - 4;
        demand.splice(before..before, [18, 0, 8, 0, 1, 0, 0, 0]);
        for (pos, inc) in [(0, 8), (12, 8), (14, 1)] {
            let length = u16::from_le_bytes([demand[pos], demand[pos + 1]]);
            demand[pos..pos + 2].copy_from_slice(&(length + inc).to_le_bytes());
        }
        let volatile = activate_cached(&config, &mut info, &demand, false, None).unwrap();
        let caps = confirmed_caps(&volatile[0]);
        let rev2 = &caps.iter().find(|(k, _)| *k == 19).unwrap().1;
        assert_eq!(&rev2[..4], &[3, 0, 0, 3]);
        assert_eq!(rev2[15], 0);
        assert_eq!(volatile.len(), 6);
        let resumed = activate_cached(&config, &mut info, &demand, true, None).unwrap();
        let caps = confirmed_caps(&resumed[0]);
        assert_eq!(caps.iter().find(|(k, _)| *k == 19).unwrap().1[0], 2);
        assert_eq!(resumed.len(), 5);
        let item = |key, origin| crate::CachedBitmap {
            key,
            origin,
            width: 1,
            height: 1,
            pixels: vec![1, 2, 3, 255],
        };
        let mut cache: Vec<_> = (0..170)
            .map(|k| item(k, crate::BitmapOrigin::Classic(32)))
            .collect();
        cache.push(item(99, crate::BitmapOrigin::Classic(16)));
        cache.push(item(123, crate::BitmapOrigin::Graphics));
        let packets =
            activate_cached(&config, &mut info, &demand, false, Some(&mut cache)).unwrap();
        let caps = confirmed_caps(&packets[0]);
        let rev2 = &caps.iter().find(|(k, _)| *k == 19).unwrap().1;
        let order = &caps.iter().find(|(k, _)| *k == 3).unwrap().1;
        assert_eq!(order[30] & 0x80, 0x80);
        assert_eq!(&order[66..68], &[2, 0]);
        assert_eq!(&rev2[..4], &[3, 0, 0, 3]);
        assert_eq!(rev2[15] & 128, 128);
        assert!(caps.iter().all(|(k, _)| *k != 4));
        assert_eq!(packets.len(), 7);
        for (packet, count, first, mask) in
            [(&packets[4], 169usize, 0u64, 1), (&packets[5], 1, 169, 2)]
        {
            let body = &packet[packet.len() - (24 + count * 8)..];
            assert_eq!(body[4], count as u8);
            assert_eq!(body[14], 170);
            assert_eq!(body[20], mask);
            assert_eq!(&body[24..32], &first.to_le_bytes());
        }
        assert_eq!(cache.len(), 171);
    }
}
