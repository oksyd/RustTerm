use super::{Action, ChannelEvent};
use crate::{Error, Limits, Monitor, Result, wire::Reader};

pub(crate) struct LayoutRequest {
    monitors: Vec<Monitor>,
    on_rejection: OnRejection,
}

#[derive(Clone, Copy)]
enum OnRejection {
    Discard,
    RetainAndNotify,
    Retain,
}

impl LayoutRequest {
    pub(crate) fn explicit(monitors: Vec<Monitor>) -> Self {
        Self {
            monitors,
            on_rejection: OnRejection::Discard,
        }
    }

    pub(crate) fn viewport(width: u16, height: u16, scale: u32) -> Self {
        Self {
            monitors: vec![Monitor {
                scale,
                ..Monitor::primary(width, height)
            }],
            on_rejection: OnRejection::RetainAndNotify,
        }
    }

    fn primary_scale(&self) -> Result<u32> {
        self.monitors
            .iter()
            .find(|monitor| monitor.primary)
            .map(|monitor| monitor.scale)
            .ok_or(Error::Invalid("monitor layout has no primary"))
    }
}

pub(super) struct DisplayControl {
    limits: Limits,
    server_limits: Option<(u32, u128)>,
    pending_layout: Option<LayoutRequest>,
    desktop_scale: u32,
}

impl DisplayControl {
    pub(super) fn new(limits: Limits) -> Self {
        Self {
            limits,
            server_limits: None,
            pending_layout: None,
            desktop_scale: 100,
        }
    }
    pub(super) fn configure(&mut self, monitors: &[Monitor], desktop_scale: u32) {
        self.pending_layout =
            (!monitors.is_empty()).then(|| LayoutRequest::explicit(monitors.to_vec()));
        self.desktop_scale = desktop_scale;
    }
    pub(super) fn closed(&mut self) {
        self.server_limits = None;
    }

    pub(super) fn ready(&self) -> bool {
        self.server_limits.is_some()
    }

    pub(super) fn cancel_viewport(&mut self) {
        self.pending_layout
            .take_if(|request| !matches!(request.on_rejection, OnRejection::Discard));
    }
    pub(super) fn resize(&mut self, width: u16, height: u16) -> Result<Vec<Action>> {
        self.layout(LayoutRequest::explicit(vec![Monitor {
            scale: self.desktop_scale,
            ..Monitor::primary(width, height)
        }]))
    }
    pub(super) fn layout(&mut self, request: LayoutRequest) -> Result<Vec<Action>> {
        crate::monitor::validate(&request.monitors, self.limits)?;
        if matches!(request.on_rejection, OnRejection::Discard) {
            self.check_server_limits(&request.monitors)?;
            self.desktop_scale = request.primary_scale()?;
        }
        self.pending_layout = Some(request);
        self.send_layout()
    }
    pub(super) fn receive(&mut self, data: &[u8]) -> Result<Vec<Action>> {
        let mut reader = Reader::new(data);
        let kind = reader.u32_le()?;
        let length = reader.u32_le()? as usize;
        if length != data.len() {
            return Err(Error::Invalid("display control PDU length"));
        }
        if kind != 5 {
            return Err(Error::Unsupported("display control PDU"));
        }
        let monitors = reader.u32_le()?;
        let factor_a = reader.u32_le()?;
        let factor_b = reader.u32_le()?;
        reader.finish()?;
        // MS-RDPEDISP 3.2.5: zero permits no layout until the next CAPS.
        let area = u128::from(monitors) * u128::from(factor_a) * u128::from(factor_b);
        self.server_limits = Some((monitors, area));
        let mut actions = vec![Action::Event(ChannelEvent::DisplayReady)];
        match self.send_layout() {
            Ok(update) => actions.extend(update),
            Err(error) => actions.push(Action::Event(ChannelEvent::RequestRejected(error))),
        }
        Ok(actions)
    }

    fn check_server_limits(&self, monitors: &[Monitor]) -> Result<()> {
        let Some((max_monitors, max_area)) = self.server_limits else {
            return Ok(());
        };
        if monitors.len() as u32 > max_monitors {
            return Err(Error::Limit("server monitor count"));
        }
        let area: u128 = monitors
            .iter()
            .map(|m| u128::from(m.width) * u128::from(m.height))
            .sum();
        if area > max_area {
            return Err(Error::Limit("server display area"));
        }
        Ok(())
    }
    fn send_layout(&mut self) -> Result<Vec<Action>> {
        if !self.ready() {
            return Ok(Vec::new());
        }
        let Some(mut request) = self.pending_layout.take() else {
            return Ok(Vec::new());
        };
        // Initial monitor definitions are staged by configure() before CAPS.
        crate::monitor::validate(&request.monitors, self.limits)?;
        if let Err(error) = self.check_server_limits(&request.monitors) {
            let on_rejection = request.on_rejection;
            if !matches!(on_rejection, OnRejection::Discard) {
                request.on_rejection = OnRejection::Retain;
                self.pending_layout = Some(request);
            }
            return if matches!(on_rejection, OnRejection::Retain) {
                Ok(Vec::new())
            } else {
                Err(error)
            };
        }
        if !matches!(request.on_rejection, OnRejection::Discard) {
            self.desktop_scale = request.primary_scale()?;
        }
        let monitors = &request.monitors;
        let mut data = Vec::new();
        for value in [
            2,
            16 + monitors.len() as u32 * 40,
            40,
            monitors.len() as u32,
        ] {
            data.extend_from_slice(&value.to_le_bytes());
        }
        for monitor in monitors {
            for value in [
                u32::from(monitor.primary),
                monitor.left as u32,
                monitor.top as u32,
                u32::from(monitor.width),
                u32::from(monitor.height),
                0,
                0,
                u32::from(monitor.orientation),
                monitor.scale,
                100,
            ] {
                data.extend_from_slice(&value.to_le_bytes());
            }
        }
        let mut actions = vec![Action::Send(data)];
        if !matches!(request.on_rejection, OnRejection::Discard)
            && let [target] = request.monitors.as_slice()
        {
            actions.push(Action::Event(ChannelEvent::ViewportSubmitted(
                target.clone(),
            )));
        }
        Ok(actions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(count: u32, a: u32, b: u32) -> Vec<u8> {
        [5, 20, count, a, b].map(u32::to_le_bytes).concat()
    }

    #[test]
    fn zero_display_limits_reject_only_the_layout_until_capabilities_change() {
        let mut display = DisplayControl::new(Limits::default());
        for limits in [caps(0, 1280, 720), caps(1, 0, 720), caps(1, 1280, 0)] {
            display.closed();
            assert!(!display.ready());
            assert!(
                display
                    .layout(LayoutRequest::viewport(1280, 720, 100))
                    .unwrap()
                    .is_empty()
            );
            assert!(matches!(
                display.receive(&limits).unwrap().as_slice(),
                [
                    Action::Event(ChannelEvent::DisplayReady),
                    Action::Event(ChannelEvent::RequestRejected(Error::Limit(_)))
                ]
            ));
            assert!(display.resize(800, 600).is_err());
            assert!(matches!(
                display.receive(&caps(1, 1280, 720)).unwrap().as_slice(),
                [Action::Event(ChannelEvent::DisplayReady), Action::Send(layout), Action::Event(ChannelEvent::ViewportSubmitted(_))]
                    if layout.len() == 56 && layout[28..32] == 1280u32.to_le_bytes()
            ));
        }
    }
}
