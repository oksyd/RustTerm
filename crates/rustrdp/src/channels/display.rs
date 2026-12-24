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
    max_area: Option<u128>,
    max_monitors: u32,
    pending_layout: Option<LayoutRequest>,
    desktop_scale: u32,
}

impl DisplayControl {
    pub(super) fn new(limits: Limits) -> Self {
        Self {
            limits,
            max_area: None,
            max_monitors: 0,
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
        self.max_area = None;
        self.max_monitors = 0;
    }

    pub(super) fn ready(&self) -> bool {
        self.max_area.is_some()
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
        if monitors == 0 || factor_a == 0 || factor_b == 0 {
            return Err(Error::Invalid("display control capabilities"));
        }
        self.max_monitors = monitors;
        self.max_area = Some(u128::from(monitors) * u128::from(factor_a) * u128::from(factor_b));
        let mut actions = vec![Action::Event(ChannelEvent::DisplayReady)];
        match self.send_layout() {
            Ok(update) => actions.extend(update),
            Err(error) => actions.push(Action::Event(ChannelEvent::RequestRejected(error))),
        }
        Ok(actions)
    }

    fn check_server_limits(&self, monitors: &[Monitor]) -> Result<()> {
        if self.max_monitors != 0 && monitors.len() as u32 > self.max_monitors {
            return Err(Error::Limit("server monitor count"));
        }
        let area: u128 = monitors
            .iter()
            .map(|m| u128::from(m.width) * u128::from(m.height))
            .sum();
        if self.max_area.is_some_and(|max| area > max) {
            return Err(Error::Limit("server display area"));
        }
        Ok(())
    }
    fn send_layout(&mut self) -> Result<Vec<Action>> {
        if self.max_area.is_none() {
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
