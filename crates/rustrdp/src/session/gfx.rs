use super::{Event, FrameCallback, GraphicsFrame, Session};
use crate::{Error, Result, gfx::FrameEvent};
#[cfg(test)]
mod tests;

impl Session {
    pub(super) fn graphics_pipeline(
        &mut self,
        data: &[u8],
        events: &mut Vec<Event>,
        on_frame: &mut Option<&mut FrameCallback<'_>>,
    ) -> Result<()> {
        let gfx = self
            .gfx
            .as_mut()
            .ok_or(Error::Invalid("graphics channel state"))?;
        let info = &mut self.info;
        let input = &self.input;
        let acknowledgements = &mut self.frame_acknowledgements;
        let output_changed = gfx.receive(data, &mut self.graphics, |event, graphics| {
            match event {
                FrameEvent::MonitorLayout(layout) => {
                    events.push(Event::ServerMonitorLayout(layout))
                }
                FrameEvent::Begin(frame_id) => events.push(Event::GraphicsFrameBegin { frame_id }),
                FrameEvent::End { id, total, queued } => {
                    let acknowledgement =
                        Some(acknowledgements.complete_graphics(id, total, queued)?);
                    if let Some(callback) = on_frame.as_deref_mut() {
                        GraphicsFrame::deliver(graphics, id, 32, acknowledgement.clone(), callback);
                    }
                    events.push(Event::GraphicsFrameEnd {
                        frame_id: id,
                        acknowledgement,
                    });
                }
                FrameEvent::Reset { width, height } => {
                    info.width = width;
                    info.height = height;
                    info.color_depth = 32;
                    input.resize(width, height);
                    events.push(Event::Resized { width, height });
                }
            }
            Ok(())
        })?;
        if output_changed {
            events.push(Event::GraphicsChanged);
        }
        Ok(())
    }
}
