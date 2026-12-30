use super::response::Content;
use super::*;
use crate::app::json_view::{Document, JsonView};
use crate::app::ui::Icon;
use gpui::{AnyElement, Div, UniformListScrollHandle, div, prelude::*, px, rgb, uniform_list};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    Documents,
    Document(usize),
    #[default]
    Json,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Target {
    #[default]
    Search,
    Mapping,
}

#[derive(Default)]
struct Panel {
    stale: bool,
    response: Option<PreparedResponse>,
    error: Option<Message>,
    scroll: UniformListScrollHandle,
}

#[derive(Default)]
pub(super) struct Results {
    search: Panel,
    mapping: Panel,
    pub target: Target,
    pub pending: Option<Target>,
    last_body: String,
    page: Page,
    list_scroll: UniformListScrollHandle,
    open_document: Option<Task<()>>,
}

impl Results {
    fn active(&self) -> &Panel {
        match self.target {
            Target::Search => &self.search,
            Target::Mapping => &self.mapping,
        }
    }

    fn panel_mut(&mut self, target: Target) -> &mut Panel {
        match target {
            Target::Search => &mut self.search,
            Target::Mapping => &mut self.mapping,
        }
    }

    pub fn has_mapping(&self) -> bool {
        self.mapping.response.is_some()
    }

    pub fn error(&self) -> Option<&Message> {
        self.active().error.as_ref()
    }

    pub fn set_error(&mut self, target: Target, error: Option<Message>) {
        self.panel_mut(target).error = error;
    }

    fn loading(&self) -> bool {
        self.pending == Some(self.target)
    }

    pub fn begin(&mut self, target: Target) {
        self.target = target;
        self.pending = Some(target);
        let panel = self.panel_mut(target);
        panel.error = None;
        // Cancellation and network failures should leave the last result visible
        // without presenting its HTTP status as a response to a new request.
        panel.stale = panel.response.is_some();
    }

    pub fn show_response(&mut self, query: Option<Query>, response: PreparedResponse) {
        let panel = if let Some(query) = query {
            self.open_document = None;
            self.page = if response.content.view().is_none() {
                Page::Documents
            } else {
                Page::Json
            };
            self.last_body = query.body;
            self.list_scroll = UniformListScrollHandle::default();
            &mut self.search
        } else {
            &mut self.mapping
        };
        panel.stale = false;
        panel.response = Some(response);
        panel.scroll = UniformListScrollHandle::default();
    }

    fn page(&self) -> Page {
        match self.target {
            Target::Mapping => Page::Json,
            Target::Search => self.page,
        }
    }

    fn switch_page(&mut self, page: Page) {
        // Keep only the position with each indexed document. The live handle
        // belongs to the visible page, including pending scroll requests.
        let position = self.search.scroll.0.borrow().base_handle.offset();
        if let Some(Content::Ready { offset, .. }) = self.content_mut(Target::Search, self.page) {
            *offset = position;
        }
        self.page = page;
        self.search.scroll = UniformListScrollHandle::default();
        if let Some(Content::Ready { offset, .. }) = self.document() {
            self.search
                .scroll
                .0
                .borrow()
                .base_handle
                .set_offset(*offset);
        }
    }

    fn response(&self) -> Option<&PreparedResponse> {
        self.active().response.as_ref()
    }

    fn document(&self) -> Option<&Content> {
        let response = self.response()?;
        match self.page() {
            Page::Documents => None,
            Page::Json => Some(&response.content),
            Page::Document(index) => Some(&response.hits.as_ref()?.get(index)?.content),
        }
    }

    fn content_mut(&mut self, target: Target, page: Page) -> Option<&mut Content> {
        let response = self.panel_mut(target).response.as_mut()?;
        match page {
            Page::Documents => None,
            Page::Json => Some(&mut response.content),
            Page::Document(index) => Some(&mut response.hits.as_mut()?.get_mut(index)?.content),
        }
    }

    fn out_of_date(&self, draft: &str) -> bool {
        self.active().stale || (self.target == Target::Search && self.last_body != draft)
    }
}

impl JsonView for ElasticsearchView {
    fn can_copy_json(&self) -> bool {
        !self.window_state.is_locked() && !self.window_state.prompts.is_blocked()
    }

    fn preview_document(&self) -> Option<&Document> {
        self.results.document()?.view()
    }

    fn preview_document_mut(&mut self) -> Option<&mut Document> {
        let page = self.results.page();
        match self.results.content_mut(self.results.target, page)? {
            Content::Ready { view, .. } => Some(view),
            Content::Unopened(_) => None,
        }
    }

    fn preview_scroll(&self) -> UniformListScrollHandle {
        self.results.active().scroll.clone()
    }
}

impl ElasticsearchView {
    pub fn copy_json(&self, cx: &mut Context<Self>) {
        if let Some(response) = self.results.response() {
            self.copy_content(&response.content, cx);
        }
    }

    fn copy_content(&self, content: &Content, cx: &mut Context<Self>) {
        if self.can_copy_json()
            && let Some(json) = content.json()
        {
            crate::app::clipboard::write(cx, ClipboardItem::new_string(json.to_owned()));
        }
    }

    fn switch_result(&mut self, page: Page, cx: &mut Context<Self>) {
        if self.window_state.is_locked()
            || self.window_state.prompts.is_blocked()
            || self.results.page == page
        {
            return;
        }
        self.results.open_document = None;
        if let Some(Content::Unopened(source)) = self.results.content_mut(Target::Search, page) {
            let source = source.clone();
            let task = cx
                .background_executor()
                .spawn(async move { source.index() });
            self.results.open_document = Some(cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |this, cx| {
                    this.results.open_document = None;
                    let Some(content) = this.results.content_mut(Target::Search, page) else {
                        return;
                    };
                    match result {
                        Ok(indexed) => *content = indexed,
                        Err(error) => {
                            this.results.page = Page::Documents;
                            this.results
                                .set_error(Target::Search, Some(Message::from_error(error)));
                        }
                    }
                    cx.notify();
                });
            }));
        }
        self.results.switch_page(page);
        cx.notify();
    }

    pub(super) fn render_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(response) = self.results.response() else {
            return ui::empty_state(
                Icon::Search,
                tr(if self.results.loading() {
                    msg::ES_QUERYING
                } else if self.results.target == Target::Mapping {
                    msg::ES_MAPPING_IDLE
                } else {
                    msg::ES_IDLE
                }),
            )
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .into_any_element();
        };
        let page = self.results.page();
        div()
            // Row numbers and toolbar actions only identify a target within one response.
            .id(response.id)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(self.result_toolbar(response, cx))
            .child(if page == Page::Documents {
                self.document_list(response, cx)
            } else if self.results.target == Target::Search && self.results.open_document.is_some()
            {
                ui::empty_state(Icon::Search, tr(msg::ES_LOADING))
                    .flex_1()
                    .into_any_element()
            } else {
                self.string_preview(cx).into_any_element()
            })
            .child(response_footer(response))
            .into_any_element()
    }

    fn result_toolbar(&self, response: &PreparedResponse, cx: &mut Context<Self>) -> Div {
        let page = self.results.page();
        let mut toolbar = render::tab_bar().border_t_1();
        if let Page::Document(index) = page {
            toolbar = toolbar
                .child(
                    ui::icon_button("es-documents", Icon::ChevronLeft, msg::ES_DOCUMENTS)
                        .debug_selector(|| "es-back-to-documents".into())
                        .on_click(
                            cx.listener(|this, _, _, cx| this.switch_result(Page::Documents, cx)),
                        ),
                )
                .when_some(
                    response.hits.as_ref().and_then(|hits| hits.get(index)),
                    |bar, hit| {
                        bar.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(ui::MONOSPACE_FONT)
                                .child(format!("{} / {}", hit.index, hit.id)),
                        )
                    },
                );
        } else if self.results.target == Target::Search && response.hits.is_some() {
            toolbar = toolbar.children(
                [
                    ("es-documents", msg::ES_DOCUMENTS, Page::Documents),
                    ("es-json", msg::ES_JSON, Page::Json),
                ]
                .map(|(id, label, destination)| {
                    render::tab(id, label, destination == page, true).on_click(
                        cx.listener(move |this, _, _, cx| this.switch_result(destination, cx)),
                    )
                }),
            );
        } else {
            toolbar = toolbar.child(tr(msg::ES_RESULT));
        }
        toolbar = toolbar
            .child(div().flex_1())
            .when(self.results.loading(), |bar| {
                bar.child(status_text(
                    "es-running",
                    tr(msg::ES_QUERYING).to_string(),
                    ui::colors().muted,
                ))
            })
            .when(
                !self.results.loading() && self.results.out_of_date(self.query.read(cx).value()),
                |bar| {
                    bar.child(status_text(
                        "es-previous",
                        tr(msg::ES_PREVIOUS_RESPONSE).to_string(),
                        ui::colors().warning,
                    ))
                },
            )
            .when(self.json_foldable(), |bar| {
                bar.child(self.json_fold_button(cx))
            });
        if matches!(page, Page::Document(_)) {
            if self.results.open_document.is_some() {
                return toolbar;
            }
            toolbar.child(
                ui::icon_button("es-copy-document", Icon::Copy, msg::ES_COPY_DOCUMENT)
                    .debug_selector(|| "es-copy-document".into())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(content) = this.results.document() {
                            this.copy_content(content, cx);
                        }
                    })),
            )
        } else {
            toolbar.child(
                ui::icon_button("es-copy", Icon::Copy, msg::ES_COPY)
                    .on_click(cx.listener(|this, _, _, cx| this.copy_json(cx))),
            )
        }
    }
    fn document_row(
        hit: &super::response::Hit,
        index: usize,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        div()
            .id(("es-document", index))
            .w_full()
            .debug_selector(move || format!("es-document-{index}"))
            .flex()
            .flex_col()
            .justify_center()
            .h(px(56.))
            .min_w_0()
            .px_3()
            .gap_1()
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(ui::colors().hover)))
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(ui::icon(Icon::ChevronRight).text_color(rgb(ui::colors().muted)))
                    .child(
                        div()
                            .truncate()
                            .text_color(rgb(ui::colors().accent))
                            .child(hit.index.clone()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(ui::MONOSPACE_FONT)
                            .child(hit.id.clone()),
                    ),
            )
            .child(
                div()
                    .truncate()
                    .pl(px(22.))
                    .text_size(px(12.))
                    .text_color(rgb(ui::colors().muted))
                    .child(hit.summary.clone()),
            )
            .on_click(
                cx.listener(move |this, _, _, cx| this.switch_result(Page::Document(index), cx)),
            )
    }

    fn document_list(&self, response: &PreparedResponse, cx: &mut Context<Self>) -> AnyElement {
        let count = response.hits.as_ref().map_or(0, Vec::len);
        if count == 0 {
            return ui::empty_state(Icon::Search, tr(msg::ES_NO_HITS))
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .into_any_element();
        }
        let scroll = self.results.list_scroll.0.borrow().base_handle.clone();
        div()
            .flex()
            .flex_col()
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .pr(px(ui::SCROLLBAR_WIDTH))
            .child(
                uniform_list(
                    "es-hits",
                    count,
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        let Some(hits) = this
                            .results
                            .response()
                            .and_then(|response| response.hits.as_ref())
                        else {
                            return vec![];
                        };
                        range
                            .filter_map(|index| {
                                hits.get(index)
                                    .map(|hit| Self::document_row(hit, index, cx))
                            })
                            .collect()
                    }),
                )
                .track_scroll(&self.results.list_scroll)
                .w_full()
                .min_w_0()
                .flex_1()
                .min_h_0(),
            )
            .child(ui::scrollbars("es-document-scroll", None, Some(scroll)))
            .into_any_element()
    }
}

fn status_text(id: &'static str, text: String, color: u32) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .tooltip(ui::hint(text.clone()))
        .min_w_0()
        .truncate()
        .text_size(px(12.))
        .text_color(rgb(color))
        .child(text)
}

fn response_footer(response: &PreparedResponse) -> Div {
    let colors = ui::colors();
    let mut footer = ui::dock_footer();
    if response.timed_out {
        footer = footer.child(status_text(
            "es-timeout",
            tr(msg::ES_TIMED_OUT).to_string(),
            colors.warning,
        ));
    }
    if response.failed_shards > 0 {
        footer = footer.child(status_text(
            "es-failed-shards",
            rustterm::trf!(msg::ES_FAILED_SHARDS, count = response.failed_shards),
            colors.warning,
        ));
    }
    if let Some(hits) = &response.hits {
        footer = footer.child(status_text(
            "es-hit-count",
            if let Some(total) = &response.total {
                rustterm::trf!(msg::ES_HIT_COUNT, shown = hits.len(), total = total.clone())
            } else {
                rustterm::trf!(msg::ES_SHOWN_COUNT, shown = hits.len())
            },
            colors.muted,
        ));
    }
    let status = rustterm::trf!(
        msg::ES_RESPONSE_STATUS,
        status = response.status,
        milliseconds = response.milliseconds.to_string()
    );
    footer.child(div().flex_1()).child(status_text(
        "es-http-status",
        status,
        if response.status >= 400 {
            colors.danger
        } else {
            colors.muted
        },
    ))
}
