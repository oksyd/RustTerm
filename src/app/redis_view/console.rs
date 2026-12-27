use super::*;
use crate::app::ui::{ButtonStyle, Icon, icon_button_with_reason, text_button_with_reason};
use gpui::{AnyElement, div, prelude::*, px, rgb};
use std::collections::HashMap;
use zeroize::Zeroizing;

mod find;

const MAX_CONSOLE_BYTES: usize = 128 * 1024;
const MAX_COMMAND_HISTORY: usize = 64;

pub(super) struct Console {
    pub(super) input: Entity<TextInput>,
    pub(super) revision: usize,
    pub(super) history: History,
    parked: HashMap<u32, (Zeroizing<String>, History)>,
    output: String,
    scroll: gpui::ScrollHandle,
    find: Option<find::Find>,
}

#[derive(Default)]
pub(super) struct History {
    commands: Vec<String>,
    index: Option<usize>,
    draft: Zeroizing<String>,
}

impl History {
    pub(super) fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }
}

impl Console {
    pub(super) fn new(cx: &mut Context<RedisView>) -> Self {
        Self {
            input: input(i18n_key::REDIS_REDIS_COMMAND_E_G_GET_USER_1, "", cx),
            revision: 0,
            history: History::default(),
            parked: HashMap::new(),
            output: String::new(),
            scroll: gpui::ScrollHandle::new(),
            find: None,
        }
    }

    pub(super) fn switch_database(&mut self, from: u32, to: u32, cx: &mut Context<RedisView>) {
        let (text, history) = self.parked.remove(&to).unwrap_or_default();
        let previous = std::mem::replace(&mut self.history, history);
        // Keep the subscribed input entity, but replace all its editing state.
        let draft = self.input.update(cx, |input, cx| {
            let draft = Zeroizing::new(input.value().to_owned());
            input.set_value(text.as_str(), cx);
            draft
        });
        if !draft.is_empty() || !previous.is_empty() {
            self.parked.insert(from, (draft, previous));
        }
        self.revision = self.revision.wrapping_add(1);
    }

    pub(super) fn append(&mut self, text: &str) {
        let discarded = append_console(&mut self.output, text);
        if let Some(find) = &mut self.find {
            find.refresh(&self.output, discarded);
            if find.has_match() {
                return;
            }
        }
        self.scroll.scroll_to_bottom();
    }

    pub(super) fn find_composing(&self, cx: &App) -> bool {
        self.find
            .as_ref()
            .is_some_and(|find| find.query.read(cx).is_composing())
    }

    fn remember_command(&mut self, command: &str) {
        let commands = &mut self.history.commands;
        if commands.last().is_none_or(|last| last != command) {
            commands.push(command.to_owned());
            let mut bytes = commands.iter().map(String::len).sum::<usize>();
            while commands.len() > MAX_COMMAND_HISTORY || bytes > MAX_CONSOLE_BYTES {
                bytes -= commands.remove(0).len();
            }
        }
        self.history.index = None;
        self.history.draft = Zeroizing::default();
    }

    pub(super) fn recall_command(&mut self, previous: bool, cx: &mut Context<RedisView>) {
        if self.history.is_empty() {
            return;
        }
        let history = &mut self.history;
        let next = match (history.index, previous) {
            (None, true) => {
                history.draft = Zeroizing::new(self.input.read(cx).value().to_owned());
                Some(history.commands.len() - 1)
            }
            (Some(index), true) => Some(index.saturating_sub(1)),
            (Some(index), false) if index + 1 < history.commands.len() => Some(index + 1),
            (Some(_), false) => None,
            (None, false) => return,
        };
        history.index = next;
        let command = next
            .map(|index| &history.commands[index])
            .unwrap_or(&history.draft);
        self.input
            .update(cx, |input, cx| input.set_value(command, cx));
        self.revision = self.revision.wrapping_add(1);
        cx.notify();
    }
}

impl RedisView {
    fn console_blocker(&self, cx: &gpui::App) -> Option<&'static str> {
        self.request_blocker()
            .or_else(|| self.console.input.read(cx).submission_blocker())
    }

    pub(super) fn execute(&mut self, cx: &mut Context<Self>) {
        if self.console_blocker(cx).is_some()
            || self.window_state.is_locked()
            || self.workspace.selected() != operations::Section::Console
        {
            return;
        }
        let command = self.console.input.read(cx).value().to_owned();
        if command.trim().is_empty() {
            return;
        }
        self.console.append(&format!(
            "{} {} › {command}",
            tr(i18n_key::REDIS_DB),
            self.database
        ));
        self.console.remember_command(&command);
        let args = match rustterm::redis::parse_command(&command) {
            Ok(args) => args,
            Err(error) => {
                self.console.append(&error.to_string());
                self.fail(error, cx);
                return;
            }
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        let database = self.database;
        let revision = self.console.revision;
        self.start(
            i18n_key::REDIS_RUNNING_COMMAND,
            async move {
                let result = client.command_with_effect(database, args).await;
                Ok(Completion::Console { result, revision })
            },
            cx,
        );
    }

    pub(super) fn apply_console_changes(&mut self, effect: CommandEffect, cx: &mut Context<Self>) {
        if effect == CommandEffect::None {
            return;
        }
        let affected = |doc: &tabs::Document| {
            doc.database == self.database
                && doc
                    .selected_key
                    .as_deref()
                    .is_some_and(|key| effect.affects(key))
        };
        let refresh = affected(&self.doc);
        self.tabs.invalidate(&mut self.doc, affected);
        self.scan.apply_console_changes(effect);
        if refresh {
            self.load_document(false, cx);
        }
    }

    pub(super) fn render_console(&self, cx: &mut Context<Self>) -> AnyElement {
        let console = &self.console;
        let output = div()
            .id("redis-console-output")
            .debug_selector(|| "redis-console-output".into())
            .flex_1().min_h_0()
            .overflow_y_scroll()
            .map(ui::preserve_scroll_axes)
            .track_scroll(&console.scroll)
            .px(px(14.)).py_2()
            .font_family(ui::MONOSPACE_FONT).text_size(px(13.)).line_height(px(20.))
            .when(console.output.is_empty(), |d| d.text_color(rgb(ui::colors().muted))
                .child(tr(i18n_key::REDIS_COMMANDS_USE_THE_SELECTED_DATABASE_RESULTS_ARE_BOUNDED_USE_PAGED)))
            .when(!console.output.is_empty(), |d| match &console.find {
                Some(find) => d.child(find.text(&console.output, &console.scroll)),
                None => d.child(console.output.clone()),
            });
        div()
            .min_w_0()
            .flex()
            .flex_col()
            .bg(rgb(ui::colors().input))
            .flex_1()
            .min_h_0()
            .when_some(console.find.as_ref(), |d, find| d.child(find.bar(cx)))
            .child(ui::scrollable(output, Some(console.scroll.clone())))
            .child(
                ui::dock_toolbar()
                    .bg(rgb(ui::colors().surface))
                    .gap_2()
                    .child(
                        div()
                            .text_color(rgb(ui::colors().accent))
                            .font_family(ui::MONOSPACE_FONT)
                            .id("redis-console-prompt")
                            .tooltip(ui::hint(tr(i18n_key::REDIS_COMMAND_HISTORY)))
                            .child(format!("{} {} ›", tr(i18n_key::REDIS_DB), self.database)),
                    )
                    .child(div().flex_1().min_w_0().child(console.input.clone()))
                    .child(
                        text_button_with_reason(
                            "redis-run-command",
                            i18n_key::REDIS_RUN,
                            ButtonStyle::Primary,
                            self.console_blocker(cx),
                        )
                        .map(ui::preserve_input_focus)
                        .on_click(cx.listener(|this, _, _, cx| this.execute(cx))),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn console_actions(&self, cx: &mut Context<Self>) -> gpui::Div {
        let empty = self
            .console
            .output
            .is_empty()
            .then_some(i18n_key::REDIS_NO_RESULTS);
        div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .child(
                icon_button_with_reason(
                    "redis-copy-result",
                    Icon::Copy,
                    i18n_key::REDIS_COPY_RESULT,
                    empty,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if !this.window_state.is_locked() && !this.console.output.is_empty() {
                        crate::app::clipboard::write(
                            cx,
                            ClipboardItem::new_string(this.console.output.clone()),
                        );
                        this.show_success(i18n_key::COMMON_RESULT_COPIED, cx);
                    }
                })),
            )
            .child(
                icon_button_with_reason(
                    "redis-clear-result",
                    Icon::Trash,
                    i18n_key::REDIS_CLEAR,
                    empty,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.console.output.clear();
                    if let Some(find) = &mut this.console.find {
                        find.refresh("", 0);
                    }
                    cx.notify();
                })),
            )
    }
}

fn append_console(output: &mut String, entry: &str) -> usize {
    if !output.is_empty() {
        output.push('\n');
    }
    output.push_str(entry);
    if output.len() > MAX_CONSOLE_BYTES {
        let mut start = output.len() - MAX_CONSOLE_BYTES;
        while !output.is_char_boundary(start) {
            start += 1;
        }
        output.drain(..start);
        return start;
    }
    0
}

pub(super) fn format_reply(value: &RedisValue) -> String {
    fn append(value: &RedisValue, depth: usize, output: &mut String) {
        if output.len() >= MAX_CONSOLE_BYTES || depth > 12 {
            return;
        }
        match value {
            RedisValue::Nil => output.push_str("(nil)"),
            RedisValue::Integer(number) => output.push_str(&number.to_string()),
            RedisValue::Bytes(bytes) => output.push_str(&value::preview(bytes)),
            RedisValue::Array(values) => {
                for (index, value) in values.iter().enumerate() {
                    if output.len() >= MAX_CONSOLE_BYTES {
                        output.push_str("\n…");
                        break;
                    }
                    output.push_str(&format!("\n{}{}) ", "  ".repeat(depth), index + 1));
                    append(value, depth + 1, output);
                }
            }
        }
    }
    let mut output = String::new();
    append(value, 0, &mut output);
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::redis_view::tests::redis_pane;

    fn console_pane(
        app: &mut gpui::TestAppContext,
    ) -> (Entity<RedisView>, &mut gpui::VisualTestContext) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.state = ConnectionState::Connected;
            view.set_layout_size((960., 590.), cx);
            view.select_section(operations::Section::Console, window, cx);
        });
        cx.run_until_parked();
        (view, cx)
    }

    fn switch(view: &Entity<RedisView>, cx: &mut gpui::VisualTestContext, db: u32) {
        view.update_in(cx, |view, _, cx| {
            view.complete(
                Completion::Scan {
                    page: Ok(KeyPage {
                        keys: vec![],
                        next_cursor: 0,
                    }),
                    pattern: b"*".to_vec(),
                    intent: ScanIntent::Database(db),
                },
                cx,
            );
            cx.notify();
        });
        cx.run_until_parked();
    }

    fn command(view: &Entity<RedisView>, cx: &mut gpui::VisualTestContext) -> String {
        view.read_with(cx, |view, cx| {
            view.console.input.read(cx).value().to_owned()
        })
    }

    #[gpui::test]
    fn find_in_console_does_not_replace_the_unsubmitted_command(app: &mut gpui::TestAppContext) {
        let (view, cx) = console_pane(app);
        view.update_in(cx, |view, _, cx| {
            view.console.append("DB 0 › GET order\n订单");
            cx.notify();
        });
        cx.simulate_input("GET draft");
        cx.simulate_keystrokes("ctrl-f");
        cx.run_until_parked();
        let search = cx
            .debug_bounds("redis-console-find")
            .expect("open output search");
        let output = cx.debug_bounds("redis-console-output").unwrap();
        assert!(search.bottom() <= output.top());
        cx.simulate_input("订单");
        cx.simulate_keystrokes("enter shift-enter escape");
        cx.run_until_parked();
        assert_eq!(command(&view, cx), "GET draft");
        view.update_in(cx, |view, window, cx| {
            assert!(
                view.console
                    .input
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            );
            assert!(view.console.history.is_empty());
            assert_eq!(view.console.output, "DB 0 › GET order\n订单");
        });
    }

    #[gpui::test]
    fn console_find_navigates_literal_hits_in_wrapped_output(app: &mut gpui::TestAppContext) {
        let (view, cx) = console_pane(app);
        cx.simulate_resize(gpui::size(px(360.), px(300.)));
        let scroll = view.update_in(cx, |view, window, cx| {
            view.set_layout_size((360., 300.), cx);
            view.console
                .append(&format!("GET [订单] {} get [订单]", "example ".repeat(200)));
            view.open_console_find(window, cx);
            view.console.scroll.clone()
        });
        cx.run_until_parked();
        cx.simulate_input("get [订单]");
        cx.run_until_parked();
        let top = scroll.offset().y;
        assert!(top.abs() < px(20.), "first match out of view: {top:?}");
        cx.simulate_keystrokes("shift-enter");
        cx.run_until_parked();
        let last = scroll.offset().y;
        assert!(
            last < top - px(100.),
            "did not wrap to last match: {last:?}"
        );
        let next = cx.debug_bounds("redis-find-next").unwrap();
        cx.simulate_click(next.center(), Default::default());
        cx.run_until_parked();
        assert_eq!(scroll.offset().y, top);
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(scroll.offset().y, last);
        view.update_in(cx, |view, _, cx| {
            view.console.append("\nget [订单]");
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(scroll.offset().y, last);
        let close = cx.debug_bounds("redis-close-console-find").unwrap();
        cx.simulate_click(close.center(), Default::default());
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert!(view.console.find.is_none()));
    }

    fn docked_key(
        app: &mut gpui::TestAppContext,
    ) -> (
        Entity<RedisView>,
        &mut gpui::VisualTestContext,
        std::net::TcpStream,
    ) {
        let (view, cx) = console_pane(app);
        let (client, wire) = super::super::tests::delayed_redis();
        view.update_in(cx, |view, _, cx| {
            view.client = Some(client);
            view.scan.replace(KeyPage {
                keys: vec![b"demo".to_vec(), b"other".to_vec()],
                next_cursor: 42,
            });
            view.scan.record_type(b"other", KeyType::Hash);
            view.update_detail(
                b"demo".to_vec(),
                KeyInfo {
                    kind: KeyType::String,
                    data: KeyData::String(b"current".to_vec()),
                    ttl_ms: -1,
                    length: 7,
                    next: None,
                },
                PageRequest::default(),
                vec![],
            );
            cx.notify();
        });
        cx.run_until_parked();
        (view, cx, wire)
    }

    fn run_console(
        view: &Entity<RedisView>,
        cx: &mut gpui::VisualTestContext,
        wire: &mut std::net::TcpStream,
        input: &str,
        reply: &[u8],
    ) {
        use std::io::Write;
        cx.simulate_input(input);
        cx.simulate_keystrokes("enter");
        let request = redis::Parser::new().parse_value(&mut *wire).unwrap();
        let expected = rustterm::redis::parse_command(input).unwrap();
        assert_eq!(
            request,
            redis::Value::Array(expected.into_iter().map(redis::Value::BulkString).collect())
        );
        wire.write_all(reply).unwrap();
        let start = std::time::Instant::now();
        while !command(view, cx).is_empty() {
            assert!(
                start.elapsed() < Duration::from_secs(3),
                "console did not finish"
            );
            std::thread::sleep(Duration::from_millis(2));
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn rejected_console_paste_does_not_run_the_previous_command(app: &mut gpui::TestAppContext) {
        let (view, cx, mut wire) = docked_key(app);
        cx.simulate_input("GET previous");
        crate::app::text_input::paste_oversized_text(cx);
        cx.simulate_keystrokes("enter");
        view.read_with(cx, |view, cx| {
            assert_eq!(view.console.input.read(cx).value(), "GET previous");
            assert!(!view.console.output.contains("GET previous"));
            assert!(view.error.is_some());
        });
        cx.simulate_keystrokes("ctrl-a");
        run_console(&view, cx, &mut wire, "GET demo", b"$7\r\ncurrent\r\n");
    }

    #[gpui::test]
    fn reading_in_the_docked_console_keeps_the_key_editable_and_scan_intact(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, mut wire) = docked_key(app);
        run_console(&view, cx, &mut wire, "gEt demo", b"$7\r\ncurrent\r\n");
        view.read_with(cx, |view, _| {
            assert!(
                view.enabled(),
                "GET must not disable editing or start a new SCAN"
            );
            assert_eq!(view.scan.next(), 42);
            assert!(view.key_pane_visible() && view.tool_visible());
        });
    }

    #[gpui::test]
    fn console_writes_only_invalidate_edits_to_affected_keys(app: &mut gpui::TestAppContext) {
        let (view, cx, mut wire) = docked_key(app);
        view.update_in(cx, |view, window, cx| {
            view.edit_ttl(window, cx);
            view.select_section(operations::Section::Console, window, cx);
        });
        cx.run_until_parked();
        run_console(&view, cx, &mut wire, "SET other demo", b"+OK\r\n");
        view.read_with(cx, |view, _| {
            assert!(
                view.doc.editor.is_some() && !view.review_required(),
                "an unrelated write must not invalidate this draft"
            );
            assert!(
                view.busy.is_none() && view.scan.next() == 42,
                "no additional SCAN"
            );
        });
        run_console(&view, cx, &mut wire, "EXPIRE demo 120", b":1\r\n");
        view.read_with(cx, |view, _| assert!(view.review_required()));
    }

    #[gpui::test]
    fn console_rename_moves_the_key_in_an_unfiltered_tree_only_on_success(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx, mut wire) = docked_key(app);
        run_console(&view, cx, &mut wire, "RENAMENX other demo", b":0\r\n");
        view.read_with(cx, |view, _| {
            assert_eq!(view.scan.keys(), [b"demo".to_vec(), b"other".to_vec()])
        });
        run_console(&view, cx, &mut wire, "RENAME other renamed", b"+OK\r\n");
        view.read_with(cx, |view, _| {
            assert_eq!(view.scan.keys(), [b"demo".to_vec(), b"renamed".to_vec()]);
            assert_eq!(view.scan.next(), 42);
        });
        run_console(&view, cx, &mut wire, "DEL renamed unused", b":1\r\n");
        view.read_with(cx, |view, _| {
            assert_eq!(view.scan.keys(), [b"demo".to_vec()])
        });
    }

    #[gpui::test]
    fn console_drafts_follow_successful_database_switches_only(app: &mut gpui::TestAppContext) {
        let (view, cx) = console_pane(app);
        cx.simulate_input("SET demo first");
        view.update_in(cx, |view, _, cx| {
            view.complete(
                Completion::Scan {
                    page: Err(RedisError::Server),
                    pattern: b"*".to_vec(),
                    intent: ScanIntent::Database(8),
                },
                cx,
            );
            assert_eq!(view.database, 0);
        });
        assert_eq!(command(&view, cx), "SET demo first");
        switch(&view, cx, 1);
        assert_eq!(command(&view, cx), "");
        cx.simulate_keystrokes("ctrl-z");
        assert_eq!(command(&view, cx), "");
        cx.simulate_input("GET demo");
        switch(&view, cx, 0);
        assert_eq!(command(&view, cx), "SET demo first");
        cx.simulate_keystrokes("ctrl-a backspace");
        switch(&view, cx, 1);
        assert_eq!(command(&view, cx), "GET demo");
        switch(&view, cx, 0);
        assert_eq!(command(&view, cx), "");
    }

    #[gpui::test]
    fn console_recall_position_and_unsubmitted_input_are_database_local(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = console_pane(app);
        view.update_in(cx, |view, _, _| view.console.remember_command("GET first"));
        cx.simulate_input("editing");
        cx.simulate_keystrokes("up");
        assert_eq!(command(&view, cx), "GET first");
        switch(&view, cx, 1);
        cx.simulate_keystrokes("up");
        assert_eq!(command(&view, cx), "");
        view.update_in(cx, |view, _, _| view.console.remember_command("GET second"));
        cx.simulate_keystrokes("up");
        assert_eq!(command(&view, cx), "GET second");
        switch(&view, cx, 0);
        assert_eq!(command(&view, cx), "GET first");
        cx.simulate_keystrokes("down");
        assert_eq!(command(&view, cx), "editing");
        switch(&view, cx, 1);
        assert_eq!(command(&view, cx), "GET second");
        cx.simulate_keystrokes("down up");
        assert_eq!(command(&view, cx), "GET second");
    }

    #[test]
    fn console_retains_recent_output_with_a_utf8_safe_limit() {
        let mut output = String::new();
        append_console(&mut output, "DB 0 › GET key");
        append_console(&mut output, "value");
        assert_eq!(output, "DB 0 › GET key\nvalue");
        append_console(&mut output, &"中".repeat(MAX_CONSOLE_BYTES));
        assert!(output.len() <= MAX_CONSOLE_BYTES);
        assert!(output.chars().all(|ch| ch == '中'));
        append_console(&mut output, "DB 0 › PING\nPONG");
        assert!(output.len() <= MAX_CONSOLE_BYTES);
        assert!(output.ends_with("DB 0 › PING\nPONG"));
    }
}
