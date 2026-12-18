use super::*;
use gpui::{DispatchPhase, DragMoveEvent, ExternalPaths, FileDropEvent, Stateful};

/// A row is meaningful only within the listing that was shown during the drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Target {
    generation: usize,
    folder: Option<usize>,
}

impl FileTransferView {
    pub(super) fn accepts_drop(&self, cx: &App) -> bool {
        self.unavailable_reason(true).is_none()
            && self.menu.is_none()
            && !self.editing_path(cx)
            && !self.input_composing(cx)
    }

    fn target_for_row(&self, row: Option<usize>) -> Option<Target> {
        let folder = if let Some(index) = row {
            let entry = self.entries.get(index)?;
            if entry.is_symlink {
                return None;
            }
            entry.is_dir.then_some(index)
        } else {
            None
        };
        Some(Target {
            generation: self.generation,
            folder,
        })
    }

    fn hover_target(&self, event: &DragMoveEvent<ExternalPaths>, cx: &App) -> Option<Target> {
        let position = event.event.position;
        if !event.bounds.contains(&position) || !self.accepts_drop(cx) {
            return None;
        }
        if self.entries.is_empty() {
            return self.target_for_row(None);
        }
        if position.x >= event.bounds.right() - px(ui::SCROLLBAR_WIDTH) {
            return None;
        }
        let scroll = &self.scroll.0.borrow().base_handle;
        let y = position.y - event.bounds.top() - scroll.offset().y;
        let index = (f32::from(y) / FILE_ROW_HEIGHT).floor() as usize;
        self.target_for_row((index < self.entries.len()).then_some(index))
    }

    pub(super) fn dropping_into(&self, index: usize) -> bool {
        self.drop_target
            == Some(Target {
                generation: self.generation,
                folder: Some(index),
            })
    }

    fn destination(&self) -> Option<&str> {
        let target = self
            .drop_target
            .filter(|t| t.generation == self.generation)?;
        match target.folder {
            Some(index) => self.entries.get(index).map(|entry| entry.path.as_str()),
            None => Some(&self.directory),
        }
    }

    pub(super) fn end_drag(&mut self, cx: &mut Context<Self>) {
        if self.drop_target.take().is_some() {
            self.navigate_pending(cx);
            self.refresh_completed_uploads(cx);
            cx.notify();
        }
    }

    pub(super) fn drop_upload(
        &mut self,
        row: Option<usize>,
        generation: usize,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) {
        // Use GPUI's actual drop hitbox to verify the preview before any I/O.
        if self.accepts_drop(cx)
            && generation == self.generation
            && self.target_for_row(row) == self.drop_target
            && let Some(directory) = self.destination()
            && !paths.is_empty()
        {
            self.enqueue_upload(directory.to_owned(), paths, cx);
        }
        self.end_drag(cx);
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
                    |_, _, _| (),
                    move |_, _, window, _| {
                        window.on_mouse_event(move |event: &FileDropEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture
                                && matches!(event, FileDropEvent::Exited)
                            {
                                let _ = weak.update(cx, |view, cx| view.end_drag(cx));
                            }
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
            .debug_selector(|| "sftp-drop-zone".into())
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                    let next = this.hover_target(event, cx);
                    if this.drop_target != next {
                        if let Some(target) = next {
                            this.drop_target = Some(target);
                            cx.notify();
                        } else {
                            this.end_drag(cx);
                        }
                    }
                }),
            )
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                this.drop_upload(None, generation, paths.paths(), cx);
            }))
    }

    pub(super) fn drop_header(&self, cx: &Context<Self>) -> Option<gpui::Div> {
        let directory = escaped_name(self.destination()?);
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
