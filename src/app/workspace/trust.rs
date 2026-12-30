//! SSH trust is managed per endpoint. Filtering never hides some of the keys
//! that would be removed by a single confirmation.
use super::{Modal, NoticeSource, TextInput, Workspace};
use crate::app::ui::{self, ButtonStyle, Icon};
use gpui::{
    App, Context, Entity, ListAlignment, ListState, PromptLevel, Window, div, list, prelude::*, px,
    rgb,
};
use rustterm::config::{self, HostKey, KnownHosts, known_hosts::TrustedHost};
use rustterm::i18n::{Message, messages as key, tr};
use std::{path::Path, rc::Rc, sync::Arc};

struct Record {
    target: TrustedHost,
    endpoint: String,
    fingerprints: Vec<String>,
}

impl Record {
    fn load(path: &Path) -> config::Result<Vec<Arc<Self>>> {
        let hosts = KnownHosts::load(path)?;
        let mut records = Vec::with_capacity(hosts.entries().len());
        for host in hosts.entries() {
            let fingerprints = host
                .keys
                .iter()
                .map(HostKey::fingerprint)
                .collect::<config::Result<_>>()?;
            records.push(Arc::new(Self {
                endpoint: config::ssh::endpoint(&host.host, host.port),
                target: host.clone(),
                fingerprints,
            }));
        }
        records.sort_unstable_by(|a, b| {
            a.target
                .host
                .cmp(&b.target.host)
                .then(a.target.port.cmp(&b.target.port))
        });
        Ok(records)
    }

    fn matches(&self, terms: &[(&str, String)]) -> bool {
        terms.iter().all(|(original, lower)| {
            self.endpoint.contains(lower)
                || self.target.keys.iter().any(|k| k.algorithm.contains(lower))
                || self.fingerprints.iter().any(|fp| fp.contains(original))
        })
    }

    fn row(self: &Arc<Self>, index: usize, cx: &mut Context<Workspace>) -> impl IntoElement {
        let record = self.clone();
        let heading =
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id("endpoint")
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .tooltip(ui::hint(self.endpoint.clone()))
                        .child(self.endpoint.clone()),
                )
                .child(
                    ui::styled_icon_button(
                        "forget-host",
                        Icon::Trash,
                        key::WORKSPACE_DELETE_THIS_TRUST_RECORD,
                        ButtonStyle::Danger,
                    )
                    .debug_selector(move || format!("trust-remove-{index}"))
                    .map(ui::preserve_input_focus)
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        ws.forget_host(record.clone(), window, cx)
                    })),
                );
        div()
            .id(gpui::SharedString::from(self.endpoint.clone()))
            .debug_selector(move || format!("trust-host-{index}"))
            .w_full()
            .pr(px(ui::SCROLLBAR_WIDTH))
            .py_2()
            .border_b_1()
            .border_color(rgb(ui::colors().border))
            .child(heading)
            .children(
                self.target
                    .keys
                    .iter()
                    .zip(&self.fingerprints)
                    .enumerate()
                    .map(|(i, (key, fp))| {
                        div()
                            .id(("host-key", i))
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(12.))
                            .text_color(rgb(ui::colors().muted))
                            .child(
                                div().min_w_0().flex_1().child(key.algorithm.clone()).child(
                                    div()
                                        .font_family(ui::MONOSPACE_FONT)
                                        .text_color(rgb(ui::colors().text))
                                        .whitespace_normal()
                                        .child(fp.clone()),
                                ),
                            )
                            .child(
                                div()
                                    .debug_selector(move || format!("trust-copy-{index}-{i}"))
                                    .flex_shrink_0()
                                    .child(ui::copy_fingerprint_button(fp.clone())),
                            )
                    }),
            )
    }
}

pub(super) struct TrustDialog {
    pub(super) filter: Entity<TextInput>,
    records: Option<Vec<Arc<Record>>>,
    visible: Rc<[Arc<Record>]>,
    list: ListState,
}

impl TrustDialog {
    fn new(cx: &mut App) -> Self {
        Self {
            filter: cx.new(|cx| TextInput::new(key::WORKSPACE_TRUST_FILTER, false, cx)),
            records: None,
            visible: Rc::default(),
            list: ListState::new(0, ListAlignment::Top, px(140.)),
        }
    }

    pub(super) fn refilter(&mut self, cx: &App) {
        let Some(records) = &self.records else { return };
        let terms: Vec<_> = self
            .filter
            .read(cx)
            .value()
            .split_whitespace()
            .map(|s| (s, s.to_ascii_lowercase()))
            .collect();
        self.visible = records
            .iter()
            .filter(|r| r.matches(&terms))
            .cloned()
            .collect();
        self.list
            .reset_with_uniform_height(self.visible.len(), px(84.));
    }

    fn can_clear(&self, cx: &App) -> bool {
        let input = self.filter.read(cx);
        !input.value().is_empty() || input.edit_rejected()
    }

    pub(super) fn render(&self, cx: &mut Context<Workspace>) -> impl IntoElement {
        let filter = div()
            .debug_selector(|| "trust-filter".into())
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .child(div().min_w_0().flex_1().child(self.filter.clone()))
            .when(self.can_clear(cx), |row| {
                row.child(
                    ui::icon_button(
                        "clear-trust-filter",
                        Icon::Close,
                        key::WORKSPACE_CLEAR_FILTER,
                    )
                    .debug_selector(|| "clear-trust-filter".into())
                    .map(ui::preserve_input_focus)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.clear_trust_filter(window, cx);
                    })),
                )
            });
        let body = div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(filter);
        let empty = match &self.records {
            None => Some(key::WORKSPACE_LOADING_HOST_TRUST),
            Some(records) if records.is_empty() => Some(key::WORKSPACE_TRUST_EMPTY),
            Some(_) if self.visible.is_empty() => Some(key::WORKSPACE_TRUST_NO_RESULTS),
            _ => None,
        };
        if let Some(label) = empty {
            return body.child(
                div()
                    .debug_selector(|| "trust-no-results".into())
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(ui::colors().muted))
                    .child(tr(label)),
            );
        }
        let note = div()
            .text_size(px(12.))
            .text_color(rgb(ui::colors().muted))
            .child(tr(key::WORKSPACE_TRUST_GUIDANCE));
        let visible = self.visible.clone();
        let rows = list(
            self.list.clone(),
            cx.processor(move |_, index: usize, _, cx| {
                visible[index].row(index, cx).into_any_element()
            }),
        );
        body.child(note).child(
            div()
                .relative()
                .min_h_0()
                .flex_1()
                .flex()
                .flex_col()
                .child(rows.min_h_0().flex_1())
                .child(ui::list_scrollbar(
                    "trusted-hosts-scroll",
                    self.list.clone(),
                )),
        )
    }
}

impl Workspace {
    pub(super) fn clear_trust_filter(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(Modal::Trust(trust)) = self.modal_in(window) else {
            return false;
        };
        if !trust.can_clear(cx) {
            return false;
        }
        trust.filter.update(cx, |input, cx| {
            if !input.has_pending_input() {
                input.choose_value("", window, cx);
            }
        });
        true
    }

    pub(super) fn open_trust(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.remember_popup_focus(window, cx);
        self.dismiss_window_modal(window, cx);
        let trust = TrustDialog::new(cx);
        let filter = trust.filter.clone();
        self.ui_for_mut(window).dialog.modal = Some(Modal::Trust(trust));
        self.bind_modal(window, cx);
        let path = self.path.join("known_hosts.toml");
        let task = cx
            .background_executor()
            .spawn(async move { Record::load(&path) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            crate::app::interaction::update_origin(&this, cx, |this, window, cx| {
                this.trust_loaded(&filter, result, None, window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn forget_host(&mut self, record: Arc<Record>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Modal::Trust(trust)) = self.modal_in(window) else {
            return;
        };
        let filter = trust.filter.clone();
        if filter.read(cx).submission_blocker().is_some() {
            return;
        }
        let Some(permit) = self.host_state(window).prompts.acquire() else {
            return;
        };
        let response = window.prompt(
            PromptLevel::Warning,
            &rustterm::trf!(
                key::WORKSPACE_REMOVE_TRUSTED_KEYS,
                endpoint = record.endpoint
            ),
            Some(tr(
                key::WORKSPACE_ONLY_THE_DISPLAYED_RECORDS_WILL_BE_REMOVED_VERIFY_THE_FINGERPRINT,
            )),
            &[tr(key::COMMON_CANCEL), tr(key::WORKSPACE_REMOVE_TRUST)],
            cx,
        );
        let path = self.path.join("known_hosts.toml");
        cx.spawn_in(window, async move |this, cx| {
            if response.await != Ok(1) || !permit.is_valid() {
                return;
            }
            let (result, error) = cx
                .background_executor()
                .spawn(async move {
                    let host = &record.target;
                    let removal = KnownHosts::remove_if_unchanged_and_save(
                        &path, &host.host, host.port, &host.keys,
                    );
                    // A rejected confirmation may mean another session replaced the key.
                    (Record::load(&path), removal.err().map(Message::from_error))
                })
                .await;
            drop(permit);
            crate::app::interaction::update_origin(&this, cx, |this, window, cx| {
                this.trust_loaded(&filter, result, error, window, cx);
            });
        })
        .detach();
    }

    fn trust_loaded(
        &mut self,
        filter: &Entity<TextInput>,
        result: config::Result<Vec<Arc<Record>>>,
        removal_error: Option<Message>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog = &mut self.ui_for_mut(window).dialog;
        if let Some(Modal::Trust(trust)) = &mut dialog.modal
            && &trust.filter == filter
        {
            match result {
                Ok(records) => {
                    let position = trust.list.logical_scroll_top();
                    let refreshing = trust.records.replace(records).is_some();
                    trust.refilter(cx);
                    if refreshing {
                        trust.list.scroll_to(position);
                        filter.read(cx).focus_handle().focus(window, cx);
                    }
                    dialog.error = removal_error;
                }
                Err(error) => {
                    self.dismiss_window_modal(window, cx);
                    self.restore_popup_focus(window, cx);
                    self.notices.report_in(
                        window,
                        NoticeSource::Workspace,
                        Message::from_error(error),
                    );
                }
            }
        } else if let Some(error) = removal_error {
            self.notices
                .report_in(window, NoticeSource::Workspace, error);
        }
        cx.notify();
    }
}
