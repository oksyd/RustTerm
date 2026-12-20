use super::*;
use gpui::{AnyElement, div, prelude::*, px, rgb};
use rustterm::database::TransactionStatus;
use rustterm::i18n::messages as i18n_key;

#[derive(Clone, Copy)]
enum TransactionAction {
    Begin,
    Commit,
    Rollback,
}

impl DatabaseView {
    fn transaction_action(&mut self, action: TransactionAction, cx: &mut Context<Self>) {
        if !self.available() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let generation = self.generation;
        self.busy = Some(i18n_key::DATABASE_UPDATING_TRANSACTION);
        self.error = None;
        let task = cx.background_executor().spawn(async move {
            match action {
                TransactionAction::Begin => client.begin().await,
                TransactionAction::Commit => client.commit().await,
                TransactionAction::Rollback => client.rollback().await,
            }
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.closed || this.generation != generation {
                    return;
                }
                this.busy = None;
                match result {
                    Ok(()) => {
                        if !matches!(action, TransactionAction::Begin) {
                            for document in &mut this.documents {
                                if let Some(table) = &mut document.table
                                    && !table.has_local_edit()
                                {
                                    table.invalidate();
                                    document.output = None;
                                    document.visible_rows.clear();
                                    document.value_view = None;
                                }
                            }
                            if let Some(table) = this.table_workspace() {
                                this.select_table_section(table.section, cx);
                            }
                        }
                    }
                    Err(error) => this.fail(error, cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn render_transaction(&self, cx: &Context<Self>) -> AnyElement {
        let state = self.client.as_ref().map_or(
            TransactionStatus::Unknown,
            DatabaseClient::transaction_status,
        );
        let label = match state {
            TransactionStatus::Idle => i18n_key::DATABASE_AUTO_COMMIT,
            TransactionStatus::Active => i18n_key::DATABASE_TRANSACTION_ACTIVE,
            TransactionStatus::Failed => i18n_key::DATABASE_TRANSACTION_FAILED_ROLLBACK_REQUIRED,
            TransactionStatus::Unknown => i18n_key::DATABASE_TRANSACTION_STATE_UNKNOWN,
        };
        let unavailable = self.request_blocker();
        let compact = self.viewport_size.0 < 680.;
        let color = match state {
            TransactionStatus::Idle => ui::colors().muted,
            TransactionStatus::Active => ui::colors().accent,
            _ => ui::colors().warning,
        };
        div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_1()
            .when(!compact || state != TransactionStatus::Idle, |bar| {
                bar.child(
                    div()
                        .id("transaction-status")
                        .min_w_0()
                        .max_w(px(190.))
                        .truncate()
                        .text_size(px(11.))
                        .text_color(rgb(color))
                        .tooltip(ui::hint(tr(label)))
                        .when(!compact, |d| d.child(tr(label)))
                        .when(compact, |d| {
                            d.child(
                                ui::icon(if state == TransactionStatus::Active {
                                    ui::Icon::Pulse
                                } else {
                                    ui::Icon::Warning
                                })
                                .text_color(rgb(color)),
                            )
                        }),
                )
            })
            .when(state == TransactionStatus::Idle, |bar| {
                bar.child(
                    render::action(
                        "begin-transaction",
                        i18n_key::DATABASE_BEGIN,
                        unavailable,
                        ui::ButtonStyle::Neutral,
                    )
                    .when(compact, |d| d.px_1())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.transaction_action(TransactionAction::Begin, cx)
                    })),
                )
            })
            .when(state != TransactionStatus::Idle, |bar| {
                bar.child(
                    render::action(
                        "commit-transaction",
                        i18n_key::DATABASE_COMMIT,
                        unavailable.or((state != TransactionStatus::Active).then_some(label)),
                        ui::ButtonStyle::Neutral,
                    )
                    .when(compact, |d| d.px_1())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.transaction_action(TransactionAction::Commit, cx)
                    })),
                )
            })
            .when(state != TransactionStatus::Idle, |bar| {
                bar.child(
                    render::action(
                        "rollback-transaction",
                        i18n_key::DATABASE_ROLLBACK,
                        unavailable,
                        ui::ButtonStyle::Neutral,
                    )
                    .debug_selector(|| "rollback-transaction".into())
                    .when(compact, |d| d.px_1())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.transaction_action(TransactionAction::Rollback, cx)
                    })),
                )
            })
            .into_any_element()
    }
}
