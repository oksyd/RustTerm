use super::{
    Control, ListingState, LocalTarget, Picker, PickerMode, Purpose, RowAction, model::PlaceKind,
    ui,
};
use crate::app::{file_transfer::format_bytes, text_input::TextInput, ui::escaped_name};
use gpui::{
    AnyElement, Context, Div, FontWeight, IntoElement, MouseButton, Render, Window, div,
    prelude::*, px, rgb, rgba, uniform_list,
};
use rustterm::i18n::{messages as key, tr};
use std::{
    ops::Range,
    path::{Path, PathBuf},
};
use ui::file_sort::{Column, modified_time};

#[derive(Clone, Copy, PartialEq)]
enum Columns {
    Stacked,
    Compact,
    Wide,
}

impl Columns {
    fn modified_width(self) -> gpui::Pixels {
        px(if self == Self::Wide { 128. } else { 76. })
    }

    fn size_width(self) -> gpui::Pixels {
        px(if self == Self::Wide { 76. } else { 64. })
    }
}

// GPUI does not prepaint window tooltips while a prompt is open. Keep
// delayed hints inside this prompt so closing it also cancels pending work.
pub(super) struct PickerHint {
    text: gpui::SharedString,
    visible: bool,
    _delay: gpui::Task<()>,
}

fn selection_mark(checked: usize, total: usize) -> Div {
    let c = ui::colors();
    div()
        .size(px(15.))
        .flex_none()
        .rounded(px(3.))
        .border_1()
        .border_color(rgb(if checked > 0 { c.accent } else { c.faint }))
        .flex()
        .items_center()
        .justify_center()
        .when(checked > 0, |d| {
            let glyph = if checked == total {
                ui::icon(ui::Icon::Check)
                    .size(px(12.))
                    .text_color(rgb(c.on_accent))
                    .into_any_element()
            } else {
                div()
                    .w(px(9.))
                    .h(px(2.))
                    .bg(rgb(c.on_accent))
                    .into_any_element()
            };
            d.bg(rgb(c.accent)).child(glyph)
        })
}

impl Picker {
    fn hover_hint(
        text: impl Into<gpui::SharedString>,
        cx: &Context<Self>,
    ) -> impl Fn(&bool, &mut Window, &mut gpui::App) + 'static {
        let text = text.into();
        cx.listener(move |this, hovered, _, cx| {
            if *hovered {
                let delay = cx
                    .background_executor()
                    .timer(std::time::Duration::from_millis(500));
                this.hint = Some(PickerHint {
                    text: text.clone(),
                    visible: false,
                    _delay: cx.spawn(async move |this, cx| {
                        delay.await;
                        let _ = this.update(cx, |this, cx| {
                            if let Some(hint) = &mut this.hint {
                                hint.visible = true;
                                cx.notify();
                            }
                        });
                    }),
                });
            } else if this.hint.as_ref().is_some_and(|hint| hint.text == text) {
                this.clear_hint(cx);
            }
        })
    }

    pub(super) fn clear_hint(&mut self, cx: &mut Context<Self>) {
        if self.hint.take().is_some_and(|hint| hint.visible) {
            cx.notify();
        }
    }

    fn history_buttons(&self, cx: &Context<Self>) -> Div {
        use gpui::NavigationDirection::{Back, Forward};
        let buttons = [
            (Back, "picker-back", ui::Icon::ChevronLeft, key::SFTP_BACK),
            (
                Forward,
                "picker-forward",
                ui::Icon::ChevronRight,
                key::SFTP_FORWARD,
            ),
        ];
        div()
            .flex()
            .flex_none()
            .items_center()
            .children(buttons.map(|(direction, id, icon, label)| {
                ui::icon_button_enabled(id, icon, label, self.can_travel(direction, cx))
                    .debug_selector(move || id.into())
                    .on_hover(Self::hover_hint(tr(label).to_owned(), cx))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.travel(direction, window, cx)),
                    )
            }))
    }

    // Both selecting text and opening its menu can blur the other field before commit.
    fn preserve_edit(
        input: &gpui::Entity<TextInput>,
        cx: &Context<Self>,
    ) -> impl Fn(&gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static {
        let input = input.clone();
        cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
            if matches!(event.button, MouseButton::Left | MouseButton::Right)
                && input.read(cx).has_pending_input()
            {
                this.first_click = None;
                window.prevent_default();
                cx.stop_propagation();
            }
        })
    }

    fn address(&self, cx: &mut Context<Self>) -> Div {
        let c = ui::colors();
        let locations = div()
            .id("picker-locations")
            .relative()
            .child(ui::popup::measure_button(cx, |this, bounds| {
                this.locations_button.replace(bounds) != Some(bounds) && this.menu.is_some()
            }))
            .debug_selector(|| "picker-locations".into())
            .h_full()
            .px_3()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .when(
                self.menu.is_some() || self.control == Control::Places,
                |d| d.bg(rgb(c.selected)),
            )
            .hover(|s| s.bg(rgb(ui::colors().hover)))
            .child(ui::icon(ui::Icon::Desktop).text_color(rgb(c.muted)))
            .child(tr(key::PICKER_COMPUTER))
            .child(
                ui::icon(if self.menu.is_some() {
                    ui::Icon::ChevronUp
                } else {
                    ui::Icon::ChevronDown
                })
                .size(px(12.)),
            )
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(|this, _, _, cx| this.open_places(cx)));
        let contents = if self.editing_path() {
            div()
                .min_w_0()
                .flex_1()
                .child(self.path_input.clone())
                .into_any_element()
        } else {
            let mut path = div()
                .id("picker-path")
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .overflow_x_scroll()
                .track_scroll(&self.crumb_scroll)
                .cursor_text()
                .on_click(cx.listener(|this, _, window, cx| this.edit_path(window, cx)));
            for (i, (name, parent)) in self.crumbs.iter().enumerate() {
                let last = i + 1 == self.crumbs.len();
                let parent = parent.clone();
                let name = escaped_name(name).into_owned();
                path = path.child(
                    div()
                        .id(("picker-crumb", i))
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .when(i > 0, |d| {
                            d.child(ui::icon(ui::Icon::ChevronRight).size(px(12.)))
                        })
                        .child(
                            div()
                                .id(("crumb-label", i))
                                .on_hover(Self::hover_hint(
                                    escaped_name(&parent.to_string_lossy()).into_owned(),
                                    cx,
                                ))
                                .h(px(29.))
                                .px_2()
                                .flex()
                                .items_center()
                                .rounded_md()
                                .max_w(px(240.))
                                .text_color(rgb(if last { c.text } else { c.muted }))
                                .when(i + 2 == self.crumbs.len(), |d| {
                                    d.debug_selector(|| "picker-parent-crumb".into())
                                })
                                .when(last, |d| {
                                    d.debug_selector(|| "picker-edit-path".into())
                                        .font_weight(FontWeight::SEMIBOLD)
                                })
                                .hover(|s| s.bg(rgb(ui::colors().hover)))
                                .cursor_pointer()
                                .child(div().truncate().child(name))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    if last {
                                        this.edit_path(window, cx);
                                    } else {
                                        this.navigate(parent.clone(), window, cx);
                                    }
                                })),
                        ),
                );
            }
            path.into_any_element()
        };
        let can_refresh = self.directory.is_some() && self.listing_state == ListingState::Idle;
        div()
            .when_some(self.filename.as_ref(), |row, name| {
                row.capture_any_mouse_down(Self::preserve_edit(name, cx))
            })
            .min_h(px(38.))
            .w_full()
            .flex()
            .items_center()
            .min_w_0()
            .overflow_hidden()
            .rounded(px(7.))
            .border_1()
            .border_color(rgb(if self.editing_path() {
                c.accent
            } else {
                c.border
            }))
            .bg(rgb(c.input))
            .child(locations)
            .child(div().w_px().h(px(18.)).bg(rgb(c.border)))
            .child(contents)
            .child(
                ui::icon_button_enabled(
                    "picker-refresh",
                    ui::Icon::Refresh,
                    key::COMMON_REFRESH,
                    can_refresh,
                )
                .debug_selector(|| "picker-refresh".into())
                .mr_1()
                .on_hover(Self::hover_hint(
                    format!("{} · F5", tr(key::COMMON_REFRESH)),
                    cx,
                ))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
            )
    }

    fn places_menu(
        &self,
        rendering: ui::RenderPolicy,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let panel = self.panel_bounds?;
        let trigger = self.locations_button?;
        let places = self.menu.as_ref()?;
        let area = ui::popup::at_button(
            trigger,
            gpui::size(
                px(222.).min((panel.size.width - px(48.)).max(px(1.))),
                px(places.entries.len().max(1) as f32 * ui::metrics::ROW + 2. * ui::popup::PADDING),
            ),
            panel,
            false,
        );
        let menu = ui::popup::surface(rendering, "picker-places-menu")
            .debug_selector(|| "picker-places-menu".into())
            .absolute()
            .left(area.left() - panel.left())
            .top(area.top() - panel.top())
            .w(area.size.width)
            .max_h(area.size.height);
        if places.entries.is_empty() {
            let message = if places.loading.is_some() {
                key::TERMINAL_LOADING_FILES
            } else {
                key::PICKER_NO_LOCATIONS
            };
            return Some(
                menu.child(div().px_3().child(tr(message)))
                    .into_any_element(),
            );
        }
        let mut rows = ui::reveal_on_resize(div(), &places.scroll, places.cursor, cx)
            .id("picker-places-rows")
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&places.scroll);
        for (i, place) in places.entries.iter().enumerate() {
            let (icon, label) = match place.kind {
                PlaceKind::Home => (ui::Icon::Folder, tr(key::PICKER_HOME).to_owned()),
                PlaceKind::Downloads => (ui::Icon::Download, tr(key::PICKER_DOWNLOADS).to_owned()),
                #[cfg(not(windows))]
                PlaceKind::Root => (ui::Icon::Desktop, tr(key::PICKER_FILESYSTEM).to_owned()),
                PlaceKind::Volume => (ui::Icon::Desktop, escaped_name(&place.label).into_owned()),
            };
            rows = rows.child(
                ui::popup::row(("picker-place", i), true, places.cursor == i)
                    .on_hover(Self::hover_hint(
                        escaped_name(&place.path.to_string_lossy()).into_owned(),
                        cx,
                    ))
                    .when(place.kind == PlaceKind::Home, |d| {
                        d.debug_selector(|| "picker-place-home".into())
                    })
                    .child(ui::icon(icon))
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .when(places.current == Some(i), |d| {
                        d.child(ui::icon(ui::Icon::Check))
                    })
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.activate_place(i, window, cx)),
                    ),
            );
        }
        Some(menu.child(rows).into_any_element())
    }

    fn row(
        &self,
        i: usize,
        columns: Columns,
        file_target: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(dir) = &self.directory else {
            return div().into_any_element();
        };
        let Some(entry) = dir.row(i) else {
            return div().into_any_element();
        };
        let c = ui::colors();
        let generation = self.generation;
        let mode = self.purpose.mode();
        let single_file = matches!(mode, PickerMode::SaveFile | PickerMode::RdpFile);
        let selected = if single_file {
            !entry.is_dir && file_target == Some(entry.path.as_path())
        } else {
            dir.is_selected(i)
        };
        let wide = columns == Columns::Wide;
        let stacked = columns == Columns::Stacked;
        let name = escaped_name(&entry.name).into_owned();
        let display_size = entry.size.map(format_bytes).unwrap_or_default();
        let modified = entry
            .modified
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        let hint = format!(
            "{name}\n{} {}",
            tr(key::SFTP_MODIFIED),
            modified_time(modified, false)
        );
        let selectable = mode.accepts(entry.is_dir);
        let opens_on_double_click = entry.is_dir || single_file;
        let check = if selectable && !single_file {
            selection_mark(usize::from(selected), 1)
        } else {
            div().size(px(15.)).flex_none()
        };
        div()
            .id(("picker-row", i))
            .on_hover(Self::hover_hint(hint, cx))
            .debug_selector(|| format!("picker-row-{i}"))
            .h(px(super::ROW_HEIGHT))
            .w_full()
            .px_3()
            .py(px(1.))
            .child(
                div()
                    .flex()
                    .w_full()
                    .h_full()
                    .items_center()
                    .px_2()
                    .gap_2()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(if self.control == Control::List && self.cursor == Some(i) {
                        rgb(c.accent)
                    } else {
                        rgba(0)
                    })
                    .when(selected, |d| d.bg(rgb(c.selected)))
                    .when(!selected, |d| d.hover(|s| s.bg(rgb(ui::colors().hover))))
                    .child(check)
                    .child(ui::file_icons::column(ui::file_icons::marker(
                        &entry.name,
                        entry.is_dir,
                        false,
                        cx,
                    )))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .debug_selector(|| format!("picker-name-{i}"))
                            .child(div().truncate().child(ui::speed_search::highlighted(
                                name,
                                self.query.read(cx).value(),
                            )))
                            .when(stacked, |d| {
                                let detail = if self.sort.by_time() {
                                    modified_time(modified, true)
                                } else {
                                    display_size.clone()
                                };
                                d.line_height(px(15.)).child(
                                    div()
                                        .truncate()
                                        .text_color(rgb(c.muted))
                                        .text_size(px(11.))
                                        .child(detail),
                                )
                            }),
                    )
                    .when(!stacked && (wide || self.sort.by_time()), |d| {
                        d.child(
                            div()
                                .w(columns.modified_width())
                                .flex_none()
                                .truncate()
                                .text_color(rgb(c.muted))
                                .text_size(px(if wide { 12. } else { 11. }))
                                .child(modified_time(modified, !wide)),
                        )
                    })
                    .when(!stacked, |d| {
                        d.child(
                            div()
                                .w(columns.size_width())
                                .flex_none()
                                .text_right()
                                .text_color(rgb(c.muted))
                                .text_size(px(if wide { 12. } else { 11. }))
                                .child(display_size),
                        )
                    }),
            )
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    let first = this.first_click.take();
                    if generation != this.generation || !this.listing_ready() {
                        return;
                    }
                    let modifiers = event.modifiers();
                    let can_open = opens_on_double_click && !modifiers.modified();
                    if event.click_count() == 1 {
                        if this.resolve_changed_path(Control::List, window, cx) {
                            return;
                        }
                        this.first_click = can_open.then_some((generation, i));
                        let action = if modifiers.shift && this.purpose.mode().selects_sources() {
                            RowAction::Range {
                                additive: modifiers.control || modifiers.platform,
                            }
                        } else {
                            RowAction::Toggle
                        };
                        this.choose(i, action, window, cx);
                    } else if event.click_count() == 2 && can_open && first == Some((generation, i))
                    {
                        this.choose(i, RowAction::Open, window, cx);
                    }
                }),
            )
            .into_any_element()
    }

    fn batch_checkbox(&self, searching: bool, cx: &Context<Self>) -> gpui::Stateful<Div> {
        let (checked, total) = self.directory.as_ref().map_or((0, 0), |dir| {
            (dir.selected_count(), dir.source_indices().len())
        });
        let enabled = self.listing_ready() && !self.editing_path() && !searching && total > 0;
        let select = checked < total;
        let label = if select {
            key::COMMON_SELECT_ALL
        } else {
            key::PICKER_CLEAR_SELECTION
        };
        div()
            .id(("picker-select-all", self.generation))
            .debug_selector(|| "picker-select-all".into())
            .flex_none()
            .size(px(25.))
            .rounded_sm()
            .flex()
            .items_center()
            .justify_center()
            .child(selection_mark(checked, total))
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .when(!enabled, |d| d.opacity(0.45))
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(rgb(ui::colors().hover)))
                    .on_hover(Self::hover_hint(tr(label), cx))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.set_all(select, window, cx)),
                    )
            })
    }

    fn listing(
        &self,
        width: f32,
        target: Option<PathBuf>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let c = ui::colors();
        let searching = ui::speed_search::active(&self.query, window, cx);
        let position = self
            .cursor
            .and_then(|i| self.matches.rows().binary_search(&i).ok())
            .map_or(0, |i| i + 1);
        let layout = if width >= 550. {
            Columns::Wide
        } else if width >= 360. {
            Columns::Compact
        } else {
            Columns::Stacked
        };
        let header = |column| {
            ui::preserve_input_focus(ui::file_sort::header(self.sort, column)).on_click(
                cx.listener(move |this, _, window, cx| this.sort_files(column, window, cx)),
            )
        };
        let multi = self.purpose.mode().selects_sources();
        let columns = div()
            .h(px(30.))
            .flex_none()
            .flex()
            .items_center()
            .map(|bar| {
                if layout == Columns::Stacked {
                    bar.pl(px(if multi { 16. } else { 12. })).pr_3().gap_1()
                } else {
                    bar.pr(px(20. + ui::SCROLLBAR_WIDTH))
                        .pl(px(if multi { 16. } else { 92. }))
                        .gap_2()
                }
            })
            .when(multi, |bar| {
                bar.child(
                    self.batch_checkbox(searching, cx)
                        .when(layout != Columns::Stacked, |d| d.mr(px(43.))),
                )
            })
            .text_size(px(12.))
            .text_color(rgb(c.muted))
            .border_b_1()
            .border_color(rgb(c.border))
            .child(header(Column::Name).flex_1())
            .child(
                header(Column::Modified)
                    .w(layout.modified_width())
                    .flex_none(),
            )
            .child(header(Column::Size).w(layout.size_width()).flex_none());
        let n = self.directory.as_deref().map_or(0, super::Directory::len);
        let body = if n == 0 {
            let msg = if self.listing_state != ListingState::Idle {
                key::TERMINAL_LOADING_FILES
            } else if self.directory.is_none() || self.needs_refresh {
                key::TERMINAL_COULD_NOT_READ_THIS_DIRECTORY_CHANGE_THE_PATH_AND_TRY
            } else {
                key::TERMINAL_THIS_DIRECTORY_IS_EMPTY
            };
            ui::empty_state(ui::Icon::Folder, tr(msg))
                .flex_1()
                .into_any_element()
        } else {
            // GPUI retains a mouse press by element ID. A refreshed or sorted
            // listing must not deliver it to the next file at the same row.
            let ready = self.listing_ready();
            let list_id = if ready {
                "picker-files"
            } else {
                "picker-loading"
            };
            ui::keep_uniform_selection_visible(&self.scroll, self.cursor, px(super::ROW_HEIGHT));
            div()
                .when_some(self.filename.as_ref(), |list, name| {
                    list.capture_any_mouse_down(Self::preserve_edit(name, cx))
                })
                .relative()
                .flex_1()
                .min_h_0()
                .pr(px(ui::SCROLLBAR_WIDTH))
                .when(!ready, |d| d.opacity(0.55))
                .child(
                    uniform_list(
                        (list_id, self.generation),
                        n,
                        cx.processor(move |this, range: Range<usize>, _, cx| {
                            range
                                .map(|index| this.row(index, layout, target.as_deref(), cx))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .map(ui::preserve_scroll_axes)
                    .track_scroll(&self.scroll)
                    .size_full(),
                )
                .child(ui::scrollbars(
                    "picker-scroll",
                    None,
                    Some(self.scroll.0.borrow().base_handle.clone()),
                ))
                .into_any_element()
        };
        div()
            .relative()
            .min_h_0()
            .flex_1()
            .w_full()
            .flex()
            .flex_col()
            .bg(rgb(c.chrome))
            .border_t_1()
            .border_color(rgb(c.border))
            .child(columns)
            .child(body)
            .child(ui::speed_search::field(
                ui::RenderPolicy::for_window(window, cx),
                &self.query,
                searching,
                position,
                self.matches.rows().len(),
                -1.,
            ))
    }

    fn footer(&self, target: &LocalTarget, cx: &mut Context<Self>) -> Div {
        let c = ui::colors();
        let count = self
            .directory
            .as_ref()
            .map_or(0, |dir| dir.selected_count());
        let label = match self.purpose {
            Purpose::UploadFiles => rustterm::trf!(key::PICKER_UPLOAD_FILES, count = count),
            Purpose::UploadItems(_) => rustterm::trf!(key::PICKER_UPLOAD_ITEMS, count = count),
            Purpose::CopyToRemoteClipboard => tr(key::COMMON_COPY).into(),
            Purpose::ShareReadOnlyFolder => tr(key::PICKER_CONFIRM_SHARE).into(),
            Purpose::DownloadDirectory => tr(key::PICKER_SELECT_FOLDER).into(),
            Purpose::DownloadItems(count) => {
                rustterm::trf!(key::PICKER_DOWNLOAD_ITEMS, count = count)
            }
            Purpose::OpenRdp => tr(key::RDP_FILE_OPEN).into(),
            Purpose::SaveFile(_) | Purpose::SaveRdp(_) => tr(key::COMMON_SAVE).into(),
        };
        let unavailable = target.as_ref().err().copied();
        let over_capacity = self.capacity_error(cx);
        let enabled = unavailable.is_none() && over_capacity.is_none();
        let info = if self.purpose.mode().selects_sources() && count != 0 {
            self.directory
                .as_ref()
                .and_then(|dir| dir.selected_size())
                .map(|size| rustterm::trf!(key::PICKER_TOTAL_SIZE, size = format_bytes(size)))
        } else {
            None
        };
        div()
            .w_full()
            .flex_none()
            .border_t_1()
            .border_color(rgb(c.border))
            .px_5()
            .py_3()
            .flex()
            .flex_col()
            .gap_2()
            .children(self.destination_row(target, cx))
            .when_some(over_capacity, |footer, error| {
                footer.child(
                    div()
                        .debug_selector(|| "picker-over-capacity".into())
                        .text_size(px(12.))
                        .text_color(rgb(c.danger))
                        .child(error.render()),
                )
            })
            .when(matches!(self.purpose, Purpose::SaveRdp(_)), |d| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(rgb(c.muted))
                        .child(tr(key::RDP_FILE_EXPORT_NOTICE)),
                )
            })
            .when_some(self.filename.clone(), |d, input| {
                d.child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(tr(key::PICKER_FILENAME))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .rounded_md()
                                .bg(rgb(c.input))
                                .border_1()
                                .border_color(rgb(c.border))
                                .id("picker-filename")
                                .debug_selector(|| "picker-filename".into())
                                .capture_any_mouse_down(Self::preserve_edit(&self.path_input, cx))
                                .child(input),
                        ),
                )
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(c.muted))
                            .child(info.unwrap_or_default()),
                    )
                    .child(
                        ui::text_button(
                            "picker-cancel",
                            key::COMMON_CANCEL,
                            ui::ButtonStyle::Neutral,
                        )
                        .debug_selector(|| "picker-cancel".into())
                        .when(self.control == Control::Cancel, |d| {
                            d.border_color(rgb(c.accent))
                        })
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(gpui::PromptResponse(0)))),
                    )
                    .child(
                        ui::text_button_control(
                            "picker-accept",
                            label,
                            ui::ButtonStyle::Primary,
                            enabled,
                        )
                        // Blurring the search before mouse-up would restore the old file.
                        .map(ui::preserve_input_focus)
                        .when_some(unavailable, |button, reason| {
                            button.on_hover(Self::hover_hint(tr(reason), cx))
                        })
                        .debug_selector(|| "picker-accept".into())
                        .when(self.control == Control::Accept && enabled, |d| {
                            d.border_color(rgb(c.on_accent))
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.accept(cx))),
                    ),
            )
    }

    fn destination_row(&self, target: &LocalTarget, cx: &Context<Self>) -> Option<Div> {
        let label = match self.purpose {
            Purpose::UploadItems(_) => key::PICKER_REMOTE_FOLDER,
            Purpose::ShareReadOnlyFolder => key::PICKER_SHARED_FOLDER,
            Purpose::SaveFile(_)
            | Purpose::SaveRdp(_)
            | Purpose::DownloadItems(_)
            | Purpose::DownloadDirectory => key::PICKER_SAVE_TO,
            _ => return None,
        };
        let c = ui::colors();
        let row = div()
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(12.))
            .text_color(rgb(c.muted))
            .child(div().flex_none().child(tr(label)));
        let (path, separator) = match (&self.purpose, target) {
            (Purpose::UploadItems(remote), _) => (escaped_name(remote).into_owned(), '/'),
            (_, Ok(Some(path))) => (
                escaped_name(&path.to_string_lossy()).into_owned(),
                std::path::MAIN_SEPARATOR,
            ),
            (_, Err(reason)) => {
                let error = !matches!(
                    *reason,
                    key::TERMINAL_LOADING_FILES | key::PICKER_CONFIRM_PATH_FIRST
                );
                return Some(
                    row.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .when(error, |d| d.text_color(rgb(c.danger)))
                            .child(tr(reason)),
                    ),
                );
            }
            (_, Ok(None)) => return None,
        };
        // Give the last component priority over the parent when space is tight.
        let split = path
            .trim_end_matches(separator)
            .rfind(separator)
            .unwrap_or(0);
        let (parent, name) = path.split_at(split);
        Some(
            row.child(
                div()
                    .id("picker-destination")
                    .debug_selector(|| "picker-destination".into())
                    .flex()
                    .min_w_0()
                    .justify_end()
                    .overflow_hidden()
                    .text_color(rgb(c.text))
                    .child(div().min_w_0().truncate().child(parent.to_owned()))
                    .child(div().flex_none().whitespace_nowrap().child(name.to_owned()))
                    .on_hover(Self::hover_hint(path, cx)),
            ),
        )
    }
}

impl Render for Picker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A window switch ends both GPUI's pending press and our row double-click.
        let active = window.is_window_active();
        if !active {
            self.first_click = None;
        }
        let viewport = window.viewport_size();
        let width = (f32::from(viewport.width) - 24.).clamp(1., 800.);
        let height = (f32::from(viewport.height) - 24.).clamp(1., 500.);
        let c = ui::colors();
        let compact = width < 420.;
        let header = div()
            .w_full()
            .flex_none()
            .px(px(24.))
            .pt_3()
            .pb_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .w_full()
                    .h(px(34.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .id("picker-title")
                            .on_hover(Self::hover_hint(self.title.clone(), cx))
                            .text_size(px(19.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.title.clone()),
                    )
                    .when(compact, |title| title.child(self.history_buttons(cx)))
                    .child(
                        ui::icon_button("picker-close", ui::Icon::Close, key::COMMON_CLOSE)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(gpui::PromptResponse(0)))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(!compact, |row| row.child(self.history_buttons(cx)))
                    .child(div().flex_1().min_w_0().child(self.address(cx))),
            );
        let rendering = ui::RenderPolicy::for_window(window, cx);
        let target = self.local_target(cx);
        let footer = self.footer(&target, cx);
        let panel = ui::dialog_surface(rendering)
            .relative()
            .w(px(width))
            .h(px(height))
            .child(ui::popup::measure_button(cx, |this, bounds| {
                this.panel_bounds.replace(bounds) != Some(bounds) && this.menu.is_some()
            }))
            .child(header)
            .child(self.listing(width, target.ok().flatten(), window, cx))
            // Clearing an error on the first click must not move the row under the pointer.
            .when_some(self.error.clone(), |d, err| {
                d.child(
                    div()
                        .w_full()
                        .px_5()
                        .py_1()
                        .text_color(rgb(c.danger))
                        .child(err),
                )
            })
            .child(footer)
            .when(self.menu.is_some(), |d| {
                d.child(div().absolute().inset_0().occlude().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.menu = None;
                        window.prevent_default();
                        cx.stop_propagation();
                        cx.notify();
                    }),
                ))
                .children(self.places_menu(rendering, cx))
            });
        div()
            .id(("local-picker", usize::from(active)))
            .debug_selector(|| "local-picker".into())
            .size_full()
            .occlude()
            .bg(rgba(0x00000070))
            .flex()
            .items_center()
            .justify_center()
            .track_focus(&self.focus)
            .capture_any_mouse_down(cx.listener(
                |this, event: &gpui::MouseDownEvent, window, cx| {
                    this.clear_hint(cx);
                    if let MouseButton::Navigate(direction) = event.button {
                        this.travel(direction, window, cx);
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                },
            ))
            .capture_key_down(ui::root_key_listener(cx, |this, event, window, cx| {
                this.clear_hint(cx);
                this.key(event, window, cx);
            }))
            .on_key_down(cx.listener(|this, _, window, cx| {
                // The platform commits ordinary text via the focused input handler
                // only when the underlying key event propagates.
                if !this.editing_path()
                    && !this.query.read(cx).focus_handle().is_focused(window)
                    && !this
                        .filename
                        .as_ref()
                        .is_some_and(|input| input.read(cx).focus_handle().is_focused(window))
                {
                    cx.stop_propagation();
                }
            }))
            .on_key_up(|_, _, cx| cx.stop_propagation())
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll(cx.listener(|this, _, _, cx| {
                this.first_click = None;
                this.clear_hint(cx);
                cx.stop_propagation();
            }))
            .child(panel)
            .when_some(
                self.hint.as_ref().filter(|hint| hint.visible),
                |root, hint| {
                    let cursor = window.mouse_position();
                    let above = cursor.y > viewport.height / 2.;
                    root.child(
                        gpui::anchored()
                            .position(cursor)
                            .anchor(if above {
                                gpui::Anchor::BottomLeft
                            } else {
                                gpui::Anchor::TopLeft
                            })
                            .offset(gpui::point(px(0.), px(if above { -12. } else { 20. })))
                            .snap_to_window_with_margin(px(6.))
                            .child(ui::tooltip_surface(hint.text.clone(), window)),
                    )
                },
            )
            .children(TextInput::prompt_menu(
                [&self.path_input, &self.query]
                    .into_iter()
                    .chain(self.filename.iter()),
                window,
                cx,
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Picker, Purpose, pick};
    use futures_util::FutureExt;
    use gpui::{Entity, TestAppContext, VisualTestContext, px, size};
    use std::{cell::RefCell, rc::Rc};

    fn assert_destination(view: &Entity<Picker>, cx: &mut VisualTestContext, expected: &str) {
        let target = cx
            .debug_bounds("picker-destination")
            .expect("visible transfer destination");
        assert!(target.size.width > px(0.));
        cx.simulate_mouse_move(target.center(), None, Default::default());
        cx.run_until_parked();
        cx.background_executor
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert!(cx.debug_bounds("ui-tooltip").is_some());
        view.read_with(cx, |view, _| {
            assert_eq!(view.hint.as_ref().unwrap().text.as_ref(), expected);
        });
        cx.simulate_mouse_move(gpui::point(px(1.), px(1.)), None, Default::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn transfer_destination_follows_the_checked_folder_and_matches_submission(
        app: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let child = dir.path().join("项目资料");
        std::fs::create_dir(&child).unwrap();
        let output = Rc::new(RefCell::new(None));
        let (view, cx) = app.add_window_view(|w, cx| {
            Picker::new(
                Purpose::ShareReadOnlyFolder,
                "Share".into(),
                output.clone(),
                Some(dir.path().to_owned()),
                w,
                cx,
            )
        });
        cx.simulate_resize(size(px(340.), px(390.)));
        cx.update(|w, _| w.activate_window());
        cx.run_until_parked();
        assert_destination(&view, cx, dir.path().to_str().unwrap());
        let row = cx.debug_bounds("picker-row-0").unwrap();
        cx.simulate_click(row.center(), Default::default());
        cx.run_until_parked();
        assert_destination(&view, cx, child.to_str().unwrap());
        let accept = cx.debug_bounds("picker-accept").unwrap();
        cx.simulate_click(accept.center(), Default::default());
        assert_eq!(*output.borrow(), Some(vec![child]));
    }

    #[gpui::test]
    fn export_shows_the_same_rdp_filename_it_will_save(app: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let output = Rc::new(RefCell::new(None));
        let (view, cx) = app.add_window_view(|w, cx| {
            Picker::new(
                Purpose::SaveRdp("office.rdp".into()),
                "Export".into(),
                output.clone(),
                Some(dir.path().to_owned()),
                w,
                cx,
            )
        });
        cx.simulate_resize(size(px(360.), px(420.)));
        cx.update(|w, _| w.activate_window());
        cx.run_until_parked();
        let name = cx.debug_bounds("picker-filename").unwrap().center();
        cx.simulate_click(name, Default::default());
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("work");
        cx.run_until_parked();
        let expected = dir.path().join("work.rdp");
        assert_destination(&view, cx, expected.to_str().unwrap());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(*output.borrow(), Some(vec![expected]));
    }

    #[gpui::test]
    fn transfer_destination_keeps_the_remote_folder_when_browsing_local_files(
        app: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("source.txt");
        std::fs::write(&file, "").unwrap();
        let remote = "/srv/reports/monthly/部门/查阅/年度汇总/归档";
        let (view, cx) = app.add_window_view(|w, cx| {
            Picker::new(
                Purpose::UploadItems(remote.into()),
                "Upload".into(),
                Rc::new(RefCell::new(None)),
                Some(dir.path().to_owned()),
                w,
                cx,
            )
        });
        cx.simulate_resize(size(px(310.), px(390.)));
        cx.update(|w, _| w.activate_window());
        cx.run_until_parked();
        assert_destination(&view, cx, remote);
        let row = cx.debug_bounds("picker-row-0").unwrap();
        cx.simulate_click(row.center(), Default::default());
        cx.run_until_parked();
        assert_destination(&view, cx, remote);
    }

    #[gpui::test]
    fn locations_fit_a_narrow_picker_and_escape_returns_to_the_list(app: &mut TestAppContext) {
        let cx = app.add_empty_window();
        cx.simulate_resize(size(px(256.), px(320.)));
        let mut answer =
            std::pin::pin!(cx.update(|w, cx| pick(Purpose::UploadFiles, "test", w, cx)));
        cx.run_until_parked();
        let button = cx.debug_bounds("picker-locations").unwrap();
        cx.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
        let menu = cx.debug_bounds("picker-places-menu").unwrap();
        assert!(menu.right() <= px(244.) && menu.bottom() <= px(308.));
        cx.simulate_keystrokes("escape");
        assert!(answer.as_mut().now_or_never().is_none());
        cx.simulate_keystrokes("escape");
        assert_eq!(answer.now_or_never(), Some(None));
    }
    fn save_picker<'a>(
        app: &'a mut TestAppContext,
        dir: &std::path::Path,
    ) -> (Entity<Picker>, &'a mut VisualTestContext) {
        let (view, cx) = app.add_window_view(|w, cx| {
            Picker::new(
                Purpose::SaveFile("suggested".into()),
                "Save".into(),
                Default::default(),
                Some(dir.to_owned()),
                w,
                cx,
            )
        });
        cx.update(|w, _| w.activate_window());
        cx.run_until_parked();
        (view, cx)
    }

    fn show_volumes(
        picker: &Entity<Picker>,
        cx: &mut VisualTestContext,
        paths: &[&std::path::Path],
    ) {
        picker.update_in(cx, |picker, window, cx| {
            picker.focus_control(super::Control::List, window, cx);
            picker.show_places(
                paths
                    .iter()
                    .map(|path| super::super::model::Place {
                        path: path.to_path_buf(),
                        kind: super::PlaceKind::Volume,
                        label: path.display().to_string(),
                    })
                    .collect(),
            );
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("picker-places-menu").is_some());
    }

    #[gpui::test]
    fn reopening_locations_cannot_enter_a_previous_volume_before_refresh(app: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let removed = dir.path().join("Old volume");
        std::fs::create_dir(&removed).unwrap();
        let (view, cx) = save_picker(app, dir.path());
        show_volumes(&view, cx, &[&removed]);
        cx.simulate_keystrokes("escape");
        assert!(cx.debug_bounds("picker-places-menu").is_none());
        // The new volume list is still being read when Enter arrives.
        view.update_in(cx, |picker, window, cx| {
            picker.open_places(cx);
            picker.key(
                &gpui::KeyDownEvent {
                    keystroke: gpui::Keystroke::parse("enter").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                },
                window,
                cx,
            );
        });
        cx.run_until_parked();
        view.read_with(cx, |picker, _| {
            assert_eq!(picker.directory.as_ref().unwrap().path, dir.path());
        });
        assert!(cx.debug_bounds("picker-places-menu").is_some());
    }

    #[gpui::test]
    fn choosing_the_current_location_replaces_a_checked_download_folder(app: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let child = dir.path().join("reports");
        std::fs::create_dir(&child).unwrap();
        let output = Rc::new(RefCell::new(None));
        let (view, cx) = app.add_window_view(|w, cx| {
            Picker::new(
                Purpose::DownloadDirectory,
                "Download".into(),
                output.clone(),
                Some(dir.path().to_owned()),
                w,
                cx,
            )
        });
        cx.update(|w, _| w.activate_window());
        cx.run_until_parked();
        let row = cx.debug_bounds("picker-row-0").unwrap();
        cx.simulate_click(row.center(), Default::default());
        cx.simulate_keystrokes("f5");
        cx.run_until_parked();
        assert_destination(&view, cx, child.to_str().unwrap());
        show_volumes(&view, cx, &[dir.path()]);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let accept = cx.debug_bounds("picker-accept").unwrap();
        cx.simulate_click(accept.center(), Default::default());
        assert_eq!(*output.borrow(), Some(vec![dir.path().to_owned()]));
    }

    #[gpui::test]
    fn locations_enter_opens_the_closest_listed_ancestor(app: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let expected = dir.path().join("Disk");
        let child = expected.join("child");
        std::fs::create_dir_all(&child).unwrap();
        let (view, cx) = save_picker(app, &child);
        show_volumes(&view, cx, &[dir.path(), &expected]);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        view.read_with(cx, |picker, _| {
            assert_eq!(picker.directory.as_ref().unwrap().path, expected);
        });
    }

    #[gpui::test]
    fn shrinking_the_picker_keeps_the_selected_volume_ready_for_enter(app: &mut TestAppContext) {
        use super::super::model::{Place, PlaceKind};

        let dir = tempfile::tempdir().unwrap();
        let places = (0..8)
            .map(|n| {
                let label = format!("Disk {n}");
                let path = dir.path().join(&label);
                std::fs::create_dir(&path).unwrap();
                Place {
                    kind: PlaceKind::Volume,
                    label,
                    path,
                }
            })
            .collect();
        let (view, cx) = save_picker(app, dir.path());
        cx.simulate_resize(size(px(640.), px(600.)));
        cx.run_until_parked();
        view.update_in(cx, |view, w, cx| {
            view.focus_control(super::Control::List, w, cx)
        });
        let button = cx.debug_bounds("picker-locations").unwrap();
        cx.simulate_click(button.center(), Default::default());
        cx.run_until_parked();
        view.update_in(cx, |view, _, cx| {
            view.show_places(places);
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        cx.simulate_resize(size(px(400.), px(280.)));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(
                view.directory.as_ref().unwrap().path,
                dir.path().join("Disk 7")
            );
        });
    }

    #[gpui::test]
    fn a_relative_save_path_keeps_its_folder_during_history_navigation(app: &mut TestAppContext) {
        use gpui::NavigationDirection::Back;
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("current");
        let child = current.join("child");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::create_dir(dir.path().join("child")).unwrap();
        let (view, cx) = save_picker(app, dir.path());
        view.update_in(cx, |view, w, cx| view.navigate(current, w, cx));
        cx.run_until_parked();
        view.update_in(cx, |view, w, cx| {
            assert!(view.can_travel(Back, cx));
            view.travel(Back, w, cx);
            view.edit_path(w, cx);
        });
        cx.run_until_parked();
        cx.simulate_input("child");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let accept = cx.debug_bounds("picker-accept").unwrap();
        cx.simulate_click(accept.center(), Default::default());
        view.read_with(cx, |view, _| {
            assert_eq!(*view.output.borrow(), Some(vec![child.join("suggested")]));
        });
    }

    #[gpui::test]
    fn clicking_a_row_or_filename_waits_for_the_ime_to_commit_the_address(
        app: &mut TestAppContext,
    ) {
        use gpui::EntityInputHandler;

        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("报告");
        std::fs::create_dir(&destination).unwrap();
        std::fs::create_dir(dir.path().join("bao")).unwrap();
        let (view, cx) = save_picker(app, dir.path());
        let filename = cx.debug_bounds("picker-filename").unwrap();
        cx.simulate_click(filename.center(), Default::default());
        cx.simulate_keystrokes("ctrl-l");
        cx.run_until_parked();
        let address = view.read_with(cx, |view, _| view.path_input.clone());
        address.update_in(cx, |input, window, cx| {
            input.replace_and_mark_text_in_range(None, "bao", None, window, cx);
            assert!(input.is_composing());
        });
        cx.run_until_parked();
        for selector in ["picker-row-0", "picker-filename"] {
            let point = cx.debug_bounds(selector).unwrap().center();
            cx.simulate_click(point, Default::default());
            cx.run_until_parked();
            view.read_with(cx, |view, cx| {
                assert_eq!(view.directory.as_ref().unwrap().path, dir.path());
                assert!(address.read(cx).is_composing(), "{selector}");
            });
        }
        address.update_in(cx, |input, window, cx| {
            input.replace_text_in_range(None, "报告", window, cx);
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.directory.as_ref().unwrap().path, destination);
        });
    }

    #[gpui::test]
    fn save_waits_for_the_ime_to_commit_the_filename(app: &mut TestAppContext) {
        use gpui::EntityInputHandler;

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("existing.txt"), []).unwrap();
        let (view, cx) = save_picker(app, dir.path());
        let output = view.read_with(cx, |view, _| view.output.clone());
        let field = view.read_with(cx, |view, _| view.filename.clone().unwrap());
        let filename = cx.debug_bounds("picker-filename").unwrap();
        cx.simulate_click(filename.center(), Default::default());
        cx.simulate_keystrokes("ctrl-a");
        field.update_in(cx, |input, window, cx| {
            input.replace_and_mark_text_in_range(None, "bao", None, window, cx);
            assert!(input.is_composing());
        });
        cx.run_until_parked();
        let row = cx.debug_bounds("picker-row-0").unwrap().center();
        cx.simulate_keystrokes("alt-up");
        cx.simulate_click(row, Default::default());
        cx.run_until_parked();
        assert!(field.read_with(cx, |input, _| input.is_composing()));
        let accept = cx.debug_bounds("picker-accept").unwrap().center();
        cx.simulate_click(accept, Default::default());
        cx.run_until_parked();
        assert!(
            output.borrow().is_none(),
            "submitted before composition ended"
        );
        field.update_in(cx, |input, window, cx| {
            assert!(input.is_composing());
            input.replace_text_in_range(None, "报告.csv", window, cx);
        });
        cx.run_until_parked();
        cx.simulate_click(accept, Default::default());
        assert_eq!(*output.borrow(), Some(vec![dir.path().join("报告.csv")]));
    }

    #[gpui::test]
    fn picker_tab_resolves_the_corrected_path_while_the_old_lookup_is_pending(
        app: &mut TestAppContext,
    ) {
        use super::super::{Control, Directory, PickerMode, Visit};
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("reports");
        std::fs::create_dir(&target).unwrap();
        let (view, cx) = save_picker(app, dir.path());
        view.update_in(cx, |view, window, cx| view.edit_path(window, cx));
        cx.run_until_parked();
        cx.simulate_input("report");
        let stale = dir.path().join("report");
        let (release, gate) = tokio::sync::oneshot::channel();
        view.update_in(cx, |view, window, cx| {
            view.load(
                async move {
                    gate.await.unwrap();
                    Directory::open(&stale, PickerMode::SaveFile)
                },
                Visit::Input {
                    text: "report".into(),
                    next: Control::List,
                    refresh: false,
                },
                window,
                cx,
            );
        });
        cx.simulate_input("s");
        cx.simulate_keystrokes("tab");
        release.send(()).unwrap();
        cx.run_until_parked();
        let accept = cx.debug_bounds("picker-accept").unwrap();
        cx.simulate_click(accept.center(), Default::default());
        view.read_with(cx, |view, _| {
            assert_eq!(*view.output.borrow(), Some(vec![target.join("suggested")]));
        });
    }

    #[gpui::test]
    fn delayed_path_lookup_preserves_a_rejected_filename_edit(app: &mut TestAppContext) {
        use super::super::{Control, Directory, PickerMode, Visit};
        let dir = tempfile::tempdir().unwrap();
        let (view, cx) = save_picker(app, dir.path());
        let filename = cx.debug_bounds("picker-filename").unwrap();
        cx.simulate_click(filename.center(), Default::default());
        cx.run_until_parked();
        let file = dir.path().join("from-address.txt");
        let (release, gate) = tokio::sync::oneshot::channel();
        view.update_in(cx, |view, window, cx| {
            let path = file.to_str().unwrap().to_owned();
            view.path_input
                .update(cx, |input, cx| input.set_value(&path, cx));
            view.load(
                async move {
                    gate.await.unwrap();
                    Directory::open(&file, PickerMode::SaveFile)
                },
                Visit::Input {
                    text: path,
                    next: Control::Name,
                    refresh: false,
                },
                window,
                cx,
            );
        });
        crate::app::text_input::paste_oversized_text(cx);
        assert!(cx.debug_bounds("input-validation-error").is_some());
        release.send(()).unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        let output = view.read_with(cx, |view, _| view.output.clone());
        assert!(output.borrow().is_none(), "saved the address bar filename");
        assert!(cx.debug_bounds("input-validation-error").is_some());
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("corrected.txt");
        cx.simulate_keystrokes("enter");
        assert_eq!(
            *output.borrow(),
            Some(vec![dir.path().join("corrected.txt")])
        );
    }

    #[gpui::test]
    fn delayed_path_lookup_does_not_replace_a_rerouted_save_name(app: &mut TestAppContext) {
        use super::super::{Directory, PickerMode};
        let dir = tempfile::tempdir().unwrap();
        let stale = dir.path().join("stale");
        let (view, cx) = save_picker(app, dir.path());
        let output = view.read_with(cx, |view, _| view.output.clone());
        let (release, gate) = tokio::sync::oneshot::channel();
        cx.update(|w, cx| {
            view.update(cx, |view, cx| {
                view.edit_path(w, cx);
                view.load(
                    async move {
                        gate.await.unwrap();
                        Directory::open(&stale, PickerMode::SaveFile)
                    },
                    super::super::Visit::Input {
                        text: view.path_input.read(cx).value().to_owned(),
                        next: super::super::Control::List,
                        refresh: false,
                    },
                    w,
                    cx,
                );
            })
        });
        cx.run_until_parked();
        let filename = cx.debug_bounds("picker-filename").unwrap();
        cx.simulate_click(filename.center(), Default::default());
        cx.simulate_keystrokes("ctrl-a t y p e d");
        release.send(()).unwrap();
        cx.run_until_parked();
        assert_destination(&view, cx, dir.path().join("typed").to_str().unwrap());
        let accept = cx.debug_bounds("picker-accept").unwrap();
        cx.simulate_click(accept.center(), Default::default());
        assert_eq!(*output.borrow(), Some(vec![dir.path().join("typed")]));
    }
}
