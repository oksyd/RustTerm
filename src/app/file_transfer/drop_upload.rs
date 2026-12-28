use super::*;
use gpui::{
    Bounds, DispatchPhase, DragMoveEvent, ExternalPaths, FileDropEvent, HitboxBehavior,
    MouseUpEvent, Pixels, Point, Stateful,
};

/// A row is meaningful only within the listing that was shown during the drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Destination {
    generation: usize,
    folder: Option<usize>,
}

pub(super) struct Target {
    destination: Destination,
    files: ExternalPaths,
}

impl FileTransferView {
    pub(super) fn accepts_drop(&self, cx: &App) -> bool {
        self.listing_unavailable().is_none()
            && self.menu.is_none()
            && !self.editing_path(cx)
            && !self.has_pending_input(cx)
    }

    fn destination_at(
        &self,
        generation: usize,
        position: Point<Pixels>,
        bounds: Bounds<Pixels>,
        cx: &App,
    ) -> Option<Destination> {
        if generation != self.generation || !bounds.contains(&position) || !self.accepts_drop(cx) {
            return None;
        }
        let current = Destination {
            generation,
            folder: None,
        };
        if self.entries.is_empty() {
            return Some(current);
        }
        if position.x >= bounds.right() - px(ui::SCROLLBAR_WIDTH) {
            return None;
        }
        let scroll = &self.scroll.0.borrow().base_handle;
        let y = position.y - bounds.top() - scroll.offset().y;
        let index = (f32::from(y) / FILE_ROW_HEIGHT).floor() as usize;
        match self.entries.get(index) {
            Some(entry) if entry.is_symlink => None,
            Some(entry) if entry.is_dir => Some(Destination {
                generation,
                folder: Some(index),
            }),
            _ => Some(current),
        }
    }

    fn preview(&self) -> Option<Destination> {
        self.drop_target.as_ref().map(|target| target.destination)
    }

    pub(super) fn dropping_into(&self, index: usize) -> bool {
        self.preview()
            == Some(Destination {
                generation: self.generation,
                folder: Some(index),
            })
    }

    fn directory_for(&self, destination: Destination) -> Option<&str> {
        if destination.generation != self.generation {
            return None;
        }
        match destination.folder {
            Some(index) => self.entries.get(index).map(|entry| entry.path.as_str()),
            None => Some(&self.directory),
        }
    }

    pub(super) fn end_drag(&mut self, cx: &mut Context<Self>) {
        self.finish_drag(None, cx);
    }

    fn preview_drag(
        &mut self,
        generation: usize,
        event: &DragMoveEvent<ExternalPaths>,
        cx: &mut Context<Self>,
    ) {
        let Some(destination) =
            self.destination_at(generation, event.event.position, event.bounds, cx)
        else {
            return self.end_drag(cx);
        };
        if self.preview() == Some(destination) {
            return;
        }
        if let Some(target) = &mut self.drop_target {
            target.destination = destination;
        } else {
            self.drop_target = Some(Target {
                destination,
                files: event.drag(cx).clone(),
            });
        }
        cx.notify();
    }

    fn finish_drag(&mut self, released: Option<Destination>, cx: &mut Context<Self>) {
        let Some(target) = self.drop_target.take() else {
            return;
        };
        if Some(target.destination) == released
            && let Some(directory) = self.directory_for(target.destination)
            && !target.files.paths().is_empty()
        {
            self.enqueue_upload(directory.to_owned(), target.files.paths(), cx);
        }
        self.navigate_pending(cx);
        self.refresh_completed_uploads(cx);
        cx.notify();
    }

    pub(super) fn drop_zone(
        &self,
        listing: Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<gpui::Div> {
        let generation = self.generation;
        let weak = cx.weak_entity();
        listing
            .relative()
            .child(
                gpui::canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                    move |bounds, hitbox, window, _| {
                        let exit = weak.clone();
                        window.on_mouse_event(move |event: &FileDropEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture
                                && matches!(event, FileDropEvent::Exited | FileDropEvent::Ended)
                            {
                                let _ = exit.update(cx, |view, cx| view.end_drag(cx));
                            }
                        });
                        // GPUI translates external drops to mouse-up without leaving
                        // keyboard mode. Test the release point, not hover styling.
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                            if phase == DispatchPhase::Bubble
                                && event.button == MouseButton::Left
                                && cx.has_active_drag()
                                && hitbox.is_hovered_at(event.position, window)
                            {
                                let _ = weak.update(cx, |view, cx| {
                                    if view.drop_target.is_some() {
                                        let released = view.destination_at(
                                            generation,
                                            event.position,
                                            bounds,
                                            cx,
                                        );
                                        view.finish_drag(released, cx);
                                        cx.stop_propagation();
                                    }
                                });
                            }
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
            .debug_selector(|| "sftp-drop-zone".into())
            .on_drag_move(
                cx.listener(move |this, event, _, cx| this.preview_drag(generation, event, cx)),
            )
    }

    pub(super) fn drop_header(&self, cx: &Context<Self>) -> Option<gpui::Div> {
        let directory = escaped_name(self.directory_for(self.preview()?)?);
        let (parent, leaf) = directory.split_at(directory.rfind('/').unwrap_or_default());
        let host = escaped_name(self.terminal.read(cx).endpoint()).into_owned();
        Some(
            div()
                .debug_selector(|| "sftp-drop-target".into())
                .h(px(FILE_ROW_HEIGHT))
                .flex_shrink_0()
                .flex()
                .items_center()
                .px_2()
                .gap_1()
                .bg(rgb(ui::colors().selected))
                .text_color(rgb(ui::colors().accent))
                .text_size(px(11.))
                .child(ui::icon(Icon::Upload).size(px(14.)))
                .child(div().max_w(gpui::relative(0.45)).truncate().child(host))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .when(!parent.is_empty(), |path| {
                            path.child(div().min_w_0().truncate().child(parent.to_owned()))
                        })
                        .child(
                            div()
                                .debug_selector(|| "sftp-drop-leaf".into())
                                .max_w_full()
                                .flex_shrink_0()
                                .truncate()
                                .child(leaf.to_owned()),
                        ),
                ),
        )
    }
}
