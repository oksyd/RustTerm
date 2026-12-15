//! Read untrusted .rdp files into an editable draft. Only explicitly supported
//! properties cross this boundary. Credentials and host-resource paths never do.
use super::*;
use crate::config::ConfigError;
use rustrdp::AudioOutput;
use std::{collections::BTreeMap, net::Ipv6Addr, str::FromStr};

#[cfg(test)]
mod tests;

fn malformed() -> ConfigError {
    invalid(i18n_key::RDP_FILE_INVALID)
}

fn decode(bytes: &[u8]) -> Result<String> {
    if bytes.len() > RdpConfig::MAX_RDP_FILE_SIZE {
        return Err(malformed());
    }
    if let [a, b, body @ ..] = bytes
        && matches!((*a, *b), (0xff, 0xfe) | (0xfe, 0xff))
    {
        let order = if *a == 0xff {
            u16::from_le_bytes
        } else {
            u16::from_be_bytes
        };
        let (words, tail) = body.as_chunks::<2>();
        if !tail.is_empty() {
            return Err(malformed());
        }
        char::decode_utf16(words.iter().copied().map(order))
            .collect::<std::result::Result<_, _>>()
            .map_err(|_| malformed())
    } else {
        std::str::from_utf8(bytes.trim_ascii_start())
            .map(|s| s.trim_start_matches('\u{feff}').to_owned())
            .map_err(|_| malformed())
    }
}

struct Properties<'a>(BTreeMap<String, (&'a str, &'a str)>);
impl<'a> Properties<'a> {
    fn parse(text: &'a str) -> Result<Self> {
        let mut values = BTreeMap::new();
        for line in text.trim_end_matches('\0').lines() {
            let line = line.trim_start();
            if line.is_empty() || line.starts_with([';', '#']) {
                continue;
            }
            if line.chars().any(|c| c.is_control() && c != '\t') || values.len() >= 512 {
                return Err(malformed());
            }
            let (key, rest) = line.split_once(':').ok_or_else(malformed)?;
            let (kind, value) = rest.split_once(':').ok_or_else(malformed)?;
            let key = key.trim().to_ascii_lowercase();
            if key.is_empty()
                || key.len() > 128
                || !matches!(kind, "s" | "i" | "b")
                || values.insert(key, (kind, value)).is_some()
            {
                return Err(malformed());
            }
        }
        Ok(Self(values))
    }

    fn property(&self, name: &str, expected: &str) -> Result<Option<&'a str>> {
        match self.0.get(name) {
            Some((kind, value)) if *kind == expected => Ok(Some(value)),
            Some(_) => Err(malformed()),
            None => Ok(None),
        }
    }
    fn text(&self, name: &str) -> Result<&'a str> {
        Ok(self.property(name, "s")?.unwrap_or_default())
    }
    fn number<T: FromStr>(&self, name: &str) -> Result<Option<T>> {
        self.property(name, "i")?
            .map(|s| s.trim().parse::<T>().map_err(|_| malformed()))
            .transpose()
    }
    fn flag(&self, name: &str, default: bool) -> Result<bool> {
        match self.number::<u8>(name)? {
            None => Ok(default),
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            _ => Err(malformed()),
        }
    }

    fn address(&self) -> Result<(String, u16)> {
        let value = self.text("full address")?.trim();
        let (host, inline) = if let Some(ip) = value.strip_prefix('[') {
            let (ip, tail) = ip.split_once(']').ok_or_else(malformed)?;
            ip.parse::<Ipv6Addr>().map_err(|_| malformed())?;
            (
                ip,
                if tail.is_empty() {
                    None
                } else {
                    Some(tail.strip_prefix(':').ok_or_else(malformed)?)
                },
            )
        } else if value.parse::<Ipv6Addr>().is_ok() {
            (value, None)
        } else {
            value
                .split_once(':')
                .map_or((value, None), |(a, b)| (a, Some(b)))
        };
        let inline = inline
            .map(|p| p.parse::<u16>().map_err(|_| malformed()))
            .transpose()?;
        let port = self.number::<u16>("server port")?;
        if inline.zip(port).is_some_and(|(a, b)| a != b) {
            return Err(malformed());
        }
        Ok((
            known_hosts::normalize_host(host)?,
            inline.or(port).unwrap_or(3389),
        ))
    }

    fn gateway(&self) -> Result<Option<String>> {
        let name = self.text("gatewayhostname")?.trim();
        match self.number::<u8>("gatewayusagemethod")? {
            Some(0 | 4) => Ok(None),
            None if name.is_empty() => Ok(None),
            Some(1..=3) | None if !name.is_empty() => Ok(Some(name.to_owned())),
            _ => Err(malformed()),
        }
    }

    fn session(&self) -> Result<RdpSession> {
        let shortcuts = match self.number::<u8>("keyboardhook")?.unwrap_or(2) {
            0 => RdpShortcuts::Local,
            1 => RdpShortcuts::Remote,
            2 => RdpShortcuts::Fullscreen,
            _ => return Err(malformed()),
        };
        let fullscreen = match self.number::<u8>("screen mode id")?.unwrap_or(1) {
            1 => false,
            2 => true,
            _ => return Err(malformed()),
        };
        Ok(RdpSession {
            preconnection_blob: Some(self.text("pcb")?.to_owned()).filter(|s| !s.is_empty()),
            admin: self.flag(
                "administrative session",
                self.flag("connect to console", false)?,
            )?,
            public_mode: self.flag("public mode", false)?,
            fullscreen,
            shortcuts,
            wallpaper: !self.flag("disable wallpaper", false)?,
            show_window_contents: !self.flag("disable full window drag", false)?,
            menu_animations: !self.flag("disable menu anims", false)?,
            themes: !self.flag("disable themes", false)?,
            cursor_shadow: !self.flag("disable cursor shadow", false)?,
            cursor_settings: !self.flag("disable cursor setting", false)?,
            font_smoothing: self.flag("allow font smoothing", true)?,
            ..Default::default()
        })
    }
}

impl RdpConfig {
    /// Bound reads even if a file changes while the picker is open.
    pub const MAX_RDP_FILE_SIZE: usize = 1024 * 1024;

    /// Parse UTF-8 and BOM-tagged UTF-16 connection settings. The result may
    /// lack a username, which must be supplied before saving or connecting.
    pub fn import_rdp(bytes: &[u8]) -> Result<Self> {
        let text = decode(bytes)?;
        let fields = Properties::parse(&text)?;
        let (host, port) = fields.address()?;
        let username = fields.text("username")?.trim();
        let mut domain = fields.text("domain")?.trim();
        let username = if let Some((prefix, user)) = username.split_once('\\') {
            if !domain.is_empty() && !domain.eq_ignore_ascii_case(prefix) {
                return Err(malformed());
            }
            domain = prefix;
            user
        } else {
            username
        };
        let session = fields.session()?;
        let mut c = Self {
            host,
            port,
            username: username.to_owned(),
            domain: (!domain.is_empty()).then(|| domain.to_owned()),
            gateway: fields.gateway()?,
            load_balance_info: Some(fields.text("loadbalanceinfo")?.to_owned())
                .filter(|s| !s.is_empty()),
            persistent_bitmap_cache: !session.public_mode
                && fields.flag("bitmapcachepersistenable", false)?,
            session,
            clipboard: fields.flag("redirectclipboard", false)?,
            clipboard_files: false,
            compression: fields.flag("compression", true)?,
            redirect_time_zone: fields.flag("redirecttimezone", false)?,
            audio_output: match fields.number::<u8>("audiomode")?.unwrap_or(0) {
                0 => AudioOutput::Client,
                1 => AudioOutput::Server,
                2 => AudioOutput::Off,
                _ => return Err(malformed()),
            },
            color_depth: fields.number("session bpp")?.unwrap_or(32),
            desktop_scale: fields.number("desktopscalefactor")?,
            ..Self::default()
        };
        let width = fields.number("desktopwidth")?;
        let height = fields.number("desktopheight")?;
        c.width = width.unwrap_or(c.width);
        c.height = height.unwrap_or(c.height);
        c.dynamic_resolution =
            fields.flag("dynamic resolution", width.is_none() && height.is_none())?;
        if fields.flag("remoteapplicationmode", false)? {
            c.remote_app = Some(RdpRemoteApp {
                program: fields.text("remoteapplicationprogram")?.to_owned(),
                arguments: fields.text("remoteapplicationcmdline")?.to_owned(),
                working_directory: fields.text("shell working directory")?.to_owned(),
            });
            c.dynamic_resolution = false;
        } else {
            c.session.alternate_shell = fields.text("alternate shell")?.to_owned();
            c.session.working_directory = fields.text("shell working directory")?.to_owned();
            // mstsc /l numbers are local to the exporting machine. A specific
            // selection must never become "all displays" on a different host.
            if fields.flag("use multimon", false)?
                && fields.text("selectedmonitors")?.trim().is_empty()
            {
                c.local_monitors = Some(Vec::new());
                c.dynamic_resolution = false;
            }
        }
        c.validate_fields(false)?;
        Ok(c)
    }

    /// Generate an unsigned UTF-16LE file for mstsc. Never downgrade a tunnel
    /// into a direct connection or export authentication and device secrets.
    pub fn export_rdp(&self) -> Result<Vec<u8>> {
        self.validate_fields(false)?;
        if self.gateway_account.is_some()
            || self.security.gateway_mode != RdpGatewayMode::Auto
            || self.security.restricted_admin
            || !matches!(
                self.security.authentication,
                RdpAuthentication::Ntlm | RdpAuthentication::Tls
            )
        {
            return Err(invalid(i18n_key::RDP_FILE_AUTH_POLICY));
        }
        if self.session.multiparty || self.session.preconnection_id.is_some() {
            return Err(invalid(i18n_key::RDP_PRECONNECTION_EXPORT));
        }
        if self.vpn.is_some() || self.ssh_profile.is_some() {
            return Err(invalid(i18n_key::RDP_FILE_ROUTE));
        }
        let host = if self.host.parse::<Ipv6Addr>().is_ok() {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let mut file = FileSettings::default();
        file.text("full address", &format!("{host}:{}", self.port))?;
        file.text("username", &self.username)?;
        if let Some(domain) = &self.domain {
            file.text("domain", domain)?
        }
        if let Some(pcb) = &self.session.preconnection_blob {
            file.text("pcb", pcb)?;
        }
        if let Some(route) = &self.load_balance_info {
            file.text("loadbalanceinfo", route)?;
        }
        if let Some(gateway) = &self.gateway {
            file.text(
                "gatewayhostname",
                gateway.trim_prefix("https://").trim_suffix('/'),
            )?;
            file.int("gatewayusagemethod", 1);
        }
        let s = &self.session;
        file.int("screen mode id", if s.fullscreen { 2 } else { 1 });
        file.int(
            "keyboardhook",
            match s.shortcuts {
                RdpShortcuts::Local => 0,
                RdpShortcuts::Remote => 1,
                RdpShortcuts::Fullscreen => 2,
            },
        );
        file.int(
            "audiomode",
            match self.audio_output {
                AudioOutput::Client => 0,
                AudioOutput::Server => 1,
                AudioOutput::Off => 2,
            },
        );
        file.int("desktopwidth", self.width.into());
        file.int("desktopheight", self.height.into());
        if let Some(scale) = self.desktop_scale {
            file.int("desktopscalefactor", scale);
        }
        file.int("session bpp", self.color_depth.into());
        file.int("authentication level", 2);
        file.int("enablecredsspsupport", u32::from(self.security.uses_nla()));
        for (key, flag) in [
            ("administrative session", s.admin),
            ("public mode", s.public_mode),
            ("dynamic resolution", self.uses_dynamic_resolution()),
            (
                "use multimon",
                self.remote_app.is_none()
                    && self.local_monitors.as_ref().is_some_and(Vec::is_empty),
            ),
            ("compression", self.compression),
            ("bitmapcachepersistenable", self.persistent_bitmap_cache),
            ("disable wallpaper", !s.wallpaper),
            ("disable full window drag", !s.show_window_contents),
            ("disable menu anims", !s.menu_animations),
            ("disable themes", !s.themes),
            ("disable cursor shadow", !s.cursor_shadow),
            ("disable cursor setting", !s.cursor_settings),
            ("allow font smoothing", s.font_smoothing),
            ("redirectclipboard", self.clipboard),
            ("redirecttimezone", self.redirect_time_zone),
            ("redirectprinters", false),
            ("redirectsmartcards", false),
            ("redirectcomports", false),
            ("audiocapturemode", false),
            ("redirectwebauthn", false),
            ("redirectlocation", false),
            ("remoteapplicationmode", self.remote_app.is_some()),
        ] {
            file.int(key, u32::from(flag));
        }
        if let Some(app) = &self.remote_app {
            file.text("remoteapplicationprogram", &app.program)?;
            file.text("remoteapplicationcmdline", &app.arguments)?;
            file.text("shell working directory", &app.working_directory)?;
        } else if !s.alternate_shell.is_empty() {
            file.text("alternate shell", &s.alternate_shell)?;
            file.text("shell working directory", &s.working_directory)?;
        }
        Ok([0xff, 0xfe]
            .into_iter()
            .chain(file.0.encode_utf16().flat_map(u16::to_le_bytes))
            .collect())
    }
}

#[derive(Default)]
struct FileSettings(String);
impl FileSettings {
    fn text(&mut self, name: &str, value: &str) -> Result<()> {
        if value.chars().any(char::is_control) {
            return Err(malformed());
        }
        self.0.push_str(&format!("{name}:s:{value}\r\n"));
        Ok(())
    }
    fn int(&mut self, name: &str, value: u32) {
        self.0.push_str(&format!("{name}:i:{value}\r\n"));
    }
}
