use super::*;
mod bar;

/// The editor and every view-local position move with the key, including
/// search results indexed into the exact page that produced them.
pub(super) struct Document {
    pub id: usize,
    pub database: u32,
    pub pinned: bool,
    pub selected_key: Option<Vec<u8>>,
    pub entry_filter: Option<collection::EntryFilter>,
    pub info: Option<KeyInfo>,
    pub ttl_read_at: std::time::Instant,
    pub detail_page: PageRequest,
    pub detail_history: Vec<PageRequest>,
    pub selected_row: Option<usize>,
    pub navigation: Navigation,
    pub editor: Option<Editor>,
    pub details: value::Details,
    pub raw_scroll: UniformListScrollHandle,
    pub json_scroll: UniformListScrollHandle,
    pub row_scroll: UniformListScrollHandle,
    pub preview_json: bool,
    pub stale: bool,
}

impl Document {
    pub fn new(id: usize, database: u32) -> Self {
        Self {
            id,
            database,
            pinned: false,
            selected_key: None,
            entry_filter: None,
            info: None,
            ttl_read_at: std::time::Instant::now(),
            detail_page: PageRequest::default(),
            detail_history: Vec::new(),
            selected_row: None,
            navigation: Navigation::Keys,
            editor: None,
            details: value::Details::default(),
            raw_scroll: UniformListScrollHandle::default(),
            json_scroll: UniformListScrollHandle::default(),
            row_scroll: UniformListScrollHandle::default(),
            preview_json: true,
            stale: false,
        }
    }

    pub fn open(&self) -> bool {
        self.selected_key.is_some() || self.editor.is_some()
    }

    fn matches(&self, db: u32, key: &[u8]) -> bool {
        self.database == db && self.selected_key.as_deref() == Some(key)
    }
}

/// The foreground document is stored on the view. Parked documents are kept
/// in display order on either side of its slot. Switching moves, never clones.
#[derive(Default)]
pub(super) struct Tabs {
    parked: Vec<Document>,
    slot: usize,
    next_id: usize,
    pub switching: Option<usize>,
    scroll: gpui::ScrollHandle,
}

impl Tabs {
    pub fn documents<'a>(&'a self, doc: &'a Document) -> impl Iterator<Item = &'a Document> {
        let (left, right) = self.parked.split_at(self.slot.min(self.parked.len()));
        left.iter().chain(doc.open().then_some(doc)).chain(right)
    }

    fn park(&mut self, current: &mut Document, database: u32) {
        self.next_id = self.next_id.wrapping_add(1);
        let old = std::mem::replace(current, Document::new(self.next_id, database));
        if old.open() {
            self.parked.insert(self.slot.min(self.parked.len()), old);
        }
        self.slot = self.parked.len();
    }

    fn activate(&mut self, current: &mut Document, id: usize) {
        if current.id == id {
            return;
        }
        self.park(current, current.database);
        if let Some(index) = self.parked.iter().position(|doc| doc.id == id) {
            self.slot = index;
            *current = self.parked.remove(index);
        }
    }

    fn open(&mut self, current: &mut Document, db: u32, key: Vec<u8>, pinned: bool) {
        if !current.matches(db, &key) {
            let existing = self
                .parked
                .iter()
                .find(|doc| doc.matches(db, &key))
                .map(|doc| doc.id);
            if let Some(id) = existing {
                self.activate(current, id);
            } else {
                self.park(current, db);
                if !pinned
                    && let Some(index) = self
                        .parked
                        .iter()
                        .position(|doc| doc.database == db && !doc.pinned && doc.editor.is_none())
                {
                    self.parked.remove(index);
                    self.slot = index;
                }
                current.selected_key = Some(key);
            }
        }
        current.pinned |= pinned;
    }

    pub fn database_changed(&mut self, current: &mut Document, database: u32) {
        self.park(current, database);
        let target = self
            .switching
            .take()
            .and_then(|id| {
                self.parked
                    .iter()
                    .position(|d| d.id == id && d.database == database)
            })
            .or_else(|| self.parked.iter().rposition(|d| d.database == database));
        if let Some(index) = target {
            self.slot = index;
            *current = self.parked.remove(index);
        }
    }

    pub fn clear_switch(&mut self) {
        self.switching = None;
    }

    pub fn invalidate(&mut self, current: &mut Document, affected: impl Fn(&Document) -> bool) {
        for doc in self.parked.iter_mut().chain(std::iter::once(current)) {
            if affected(doc) {
                doc.stale = true;
            }
        }
    }

    fn remove(&mut self, current: &mut Document, id: usize) {
        if current.id == id {
            *current = Document::new(id, current.database);
            if let Some(index) = self
                .parked
                .iter()
                .enumerate()
                .filter(|(_, d)| d.database == current.database)
                .min_by_key(|(i, _)| i.abs_diff(self.slot))
                .map(|(i, _)| i)
            {
                self.slot = index;
                *current = self.parked.remove(index);
            }
        } else if let Some(index) = self.parked.iter().position(|doc| doc.id == id) {
            self.parked.remove(index);
            if index < self.slot {
                self.slot -= 1;
            }
        }
    }
}

impl RedisView {
    pub(super) fn can_browse(&self) -> bool {
        self.request_blocker().is_none() && !self.window_state.is_locked()
    }

    pub(super) fn can_select_key(&self) -> bool {
        self.can_browse()
            || (self.reading.is_some()
                && self.can_switch_tab()
                && self.state == ConnectionState::Connected)
    }

    pub(super) fn can_switch_tab(&self) -> bool {
        !self.native_pending
            && !self.closed
            && !self.window_state.is_locked()
            && (self.busy.is_none() || self.reading.is_some())
    }

    pub(super) fn activate_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.set_browser(true);
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn begin_edit(&mut self, action: &EditAction, cx: &mut Context<Self>) {
        if matches!(action, EditAction::Create(_)) {
            self.tabs.park(&mut self.doc, self.database);
        }
        self.doc.pinned = true;
        self.workspace.prefer_key();
        self.workspace.show_content();
        self.clear_success();
        cx.notify();
    }

    pub(super) fn has_other_draft(&self, key: &[u8]) -> bool {
        self.tabs
            .parked
            .iter()
            .any(|d| d.editor.is_some() && d.matches(self.database, key))
    }

    pub(super) fn finish_mutation(&mut self, key: Option<Vec<u8>>, cx: &mut Context<Self>) {
        let previous = self.doc.selected_key.clone();
        self.doc.editor = None;
        if previous != key
            && let Some(old) = previous.as_deref()
        {
            self.scan.remove(old);
        }
        let Some(key) = key else {
            self.remove_document(self.doc.id, cx);
            return;
        };
        if previous.as_ref() != Some(&key) {
            // A successful NX write can replace an expired key whose previous
            // value is still open. Keep the foreground tab and retire its stale twin.
            if let Some(other) = self
                .tabs
                .parked
                .iter()
                .find(|doc| doc.matches(self.database, &key))
                .map(|d| d.id)
            {
                self.tabs.remove(&mut self.doc, other);
            }
            self.scan.insert(key.clone());
            self.clear_detail();
            self.doc.selected_key = Some(key.clone());
            self.doc.pinned = true;
            self.reveal_key(&key);
        }
        self.doc.stale = true;
        self.inspect(
            key,
            self.doc.detail_page.clone(),
            self.doc.detail_history.clone(),
            cx,
        );
        self.reveal_tab();
    }

    pub(super) fn dismiss_creation(&mut self, cx: &mut Context<Self>) {
        self.remove_document(self.doc.id, cx);
    }

    pub(super) fn open_key(
        &mut self,
        key: Vec<u8>,
        pinned: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_document(key, pinned, false, window, cx);
    }

    pub(super) fn jump_to_key(
        &mut self,
        key: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_document(key, false, true, window, cx);
    }

    fn select_document(
        &mut self,
        key: Vec<u8>,
        pinned: bool,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_select_key()
            || (self.client.is_none()
                && !self
                    .tabs
                    .documents(&self.doc)
                    .any(|doc| doc.matches(self.database, &key)))
        {
            return;
        }
        self.tabs.open(&mut self.doc, self.database, key, pinned);
        self.doc.navigation = Navigation::Keys;
        self.show_document(force, window, cx);
    }

    fn show_document(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.prefer_key();
        if !self.compact() || self.doc.info.is_some() || self.doc.editor.is_some() {
            self.workspace.show_content();
        }
        self.error = None;
        self.clear_success();
        self.focus.focus(window, cx);
        self.reveal_tab();
        self.load_document(force, cx);
        cx.notify();
    }

    pub(super) fn load_document(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(key) = self.doc.selected_key.clone() else {
            return;
        };
        if self.doc.editor.is_some() || self.reading.is_some() || !self.can_browse() {
            return;
        }
        if force
            || self.doc.stale
            || self
                .doc
                .info
                .as_ref()
                .is_none_or(|info| info.kind == KeyType::Missing)
        {
            self.inspect(
                key,
                self.doc.detail_page.clone(),
                self.doc.detail_history.clone(),
                cx,
            );
        }
    }

    fn activate_document(
        &mut self,
        id: usize,
        pin: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_switch_tab() {
            return;
        }
        let Some(db) = self
            .tabs
            .documents(&self.doc)
            .find(|d| d.id == id)
            .map(|d| d.database)
        else {
            return;
        };
        if db != self.database {
            if self.can_browse() {
                self.tabs.switching = Some(id);
                self.scan(self.scan.pattern.clone(), ScanIntent::Database(db), cx);
            }
            return;
        }
        self.tabs.activate(&mut self.doc, id);
        self.doc.pinned |= pin;
        if let Some(key) = self.doc.selected_key.clone() {
            self.reveal_key(&key);
        }
        self.show_document(false, window, cx);
    }

    fn remove_document(&mut self, id: usize, cx: &mut Context<Self>) {
        let was_current = self.doc.id == id;
        self.tabs.remove(&mut self.doc, id);
        if was_current {
            self.error = None;
            if let Some(key) = self.doc.selected_key.clone() {
                self.reveal_key(&key);
            }
            self.load_document(false, cx);
        }
        self.reveal_tab();
        cx.notify();
    }

    fn close_document(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_switch_tab() {
            return;
        }
        let Some(dirty) = self
            .tabs
            .documents(&self.doc)
            .find(|d| d.id == id)
            .map(|d| d.editor.is_some())
        else {
            return;
        };
        if !dirty {
            if self.doc.id == id {
                self.focus.focus(window, cx);
            }
            self.remove_document(id, cx);
            return;
        }
        let Some(permit) = self.window_state.prompts.acquire() else {
            return;
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            tr(i18n_key::REDIS_DISCARD_DRAFT),
            None,
            &[tr(i18n_key::COMMON_CANCEL), tr(i18n_key::COMMON_DISCARD)],
            cx,
        );
        self.native_pending = true;
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let discard = answer.await == Ok(1);
            let _ = this.update(cx, |this, cx| {
                this.native_pending = false;
                if discard && permit.is_valid() && this.generation == generation && !this.closed {
                    this.remove_document(id, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::redis_view::tests::redis_pane;

    #[gpui::test]
    fn reducing_the_workspace_width_keeps_the_active_tab_close_button_visible(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        cx.simulate_resize(gpui::size(gpui::px(1060.), gpui::px(560.)));
        view.update_in(cx, |v, _, cx| {
            v.state = ConnectionState::Connected;
            v.set_layout_size((1060., 560.), cx);
            for id in 101..104 {
                v.tabs.open(
                    &mut v.doc,
                    0,
                    format!("account:profile:{id}").into_bytes(),
                    true,
                );
            }
            v.reveal_tab();
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_resize(gpui::size(gpui::px(360.), gpui::px(560.)));
        view.update_in(cx, |v, _, cx| v.set_layout_size((360., 560.), cx));
        cx.run_until_parked();
        let strip = cx.debug_bounds("redis-workspace-tabs").unwrap();
        let active = cx.debug_bounds("redis-key-tab-3").unwrap();
        assert!(
            active.left() >= strip.left() && active.right() <= strip.right(),
            "{active:?} vs {strip:?}"
        );
    }

    #[test]
    fn a_preview_reuses_its_slot_and_pinned_keys_are_unique_per_database() {
        let mut tabs = Tabs::default();
        let mut current = Document::new(0, 0);
        let names = |tabs: &Tabs, current: &Document| {
            tabs.documents(current)
                .map(|doc| (doc.database, doc.selected_key.clone().unwrap(), doc.pinned))
                .collect::<Vec<_>>()
        };
        tabs.open(&mut current, 0, b"old".to_vec(), false);
        tabs.open(&mut current, 0, b"keep".to_vec(), true);
        tabs.open(&mut current, 0, b"latest".to_vec(), false);
        assert_eq!(
            names(&tabs, &current),
            [(0, b"latest".to_vec(), false), (0, b"keep".to_vec(), true)]
        );
        tabs.open(&mut current, 0, b"latest".to_vec(), true);
        let pinned = current.id;
        tabs.database_changed(&mut current, 1);
        tabs.open(&mut current, 1, b"latest".to_vec(), false);
        assert_eq!(names(&tabs, &current).len(), 3);
        tabs.switching = Some(pinned);
        tabs.database_changed(&mut current, 0);
        assert_eq!(current.id, pinned);
        assert!(current.pinned);
        tabs.remove(&mut current, pinned);
        assert_eq!(current.selected_key.as_deref(), Some(b"keep".as_slice()));
    }

    #[gpui::test]
    fn recreating_an_expired_key_replaces_its_old_tab_without_a_duplicate(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, |view, window, cx| {
            view.state = ConnectionState::Connected;
            view.tabs
                .open(&mut view.doc, view.database, b"expiring".to_vec(), true);
            view.create_key(window, cx);
            view.finish_mutation(Some(b"expiring".to_vec()), cx);
            assert_eq!(view.tabs.documents(&view.doc).count(), 1);
            assert_eq!(
                view.doc.selected_key.as_deref(),
                Some(b"expiring".as_slice())
            );
        });
    }

    #[gpui::test]
    fn switching_databases_then_closing_a_background_draft_requires_consent(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, |view, window, cx| {
            view.state = ConnectionState::Connected;
            view.create_key(window, cx);
            let draft = view.doc.id;
            view.doc
                .editor
                .as_ref()
                .unwrap()
                .name
                .update(cx, |i, cx| i.set_value("user:1", cx));
            view.commit_database(1, cx);
            view.tabs.open(&mut view.doc, 1, b"user:1".to_vec(), true);
            view.close_document(draft, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.cx.has_pending_prompt());
        cx.cx.simulate_prompt_answer(tr(i18n_key::COMMON_CANCEL));
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            assert_eq!(view.database, 1);
            let previous = view.tabs.parked.first().unwrap();
            assert_eq!(
                previous.editor.as_ref().unwrap().name.read(cx).value(),
                "user:1"
            );
            assert!(view.has_unsaved_changes());
        });
    }
    #[gpui::test]
    fn creating_a_key_cannot_replace_an_open_edit_on_an_expired_key(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, |view, window, cx| {
            view.state = ConnectionState::Connected;
            view.update_detail(
                b"cache".to_vec(),
                KeyInfo {
                    kind: KeyType::String,
                    length: 1,
                    ttl_ms: -1,
                    data: KeyData::String(b"a".to_vec()),
                    next: None,
                },
                PageRequest::default(),
                vec![],
            );
            view.edit_value(false, window, cx);
            view.create_key(window, cx);
            view.doc
                .editor
                .as_ref()
                .unwrap()
                .name
                .update(cx, |input, cx| input.set_value("cache", cx));
            view.save_editor(cx);
            assert!(
                view.error.is_some(),
                "a different tab owns the previous edit to cache"
            );
            assert_eq!(
                view.tabs
                    .documents(&view.doc)
                    .filter(|doc| doc.editor.is_some())
                    .count(),
                2
            );
        });
    }
    #[gpui::test]
    fn escape_in_a_compact_browser_never_discards_a_hidden_draft(app: &mut gpui::TestAppContext) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, |view, window, cx| {
            view.state = ConnectionState::Connected;
            view.set_layout_size((402., 440.), cx);
            view.create_key(window, cx);
            view.doc
                .editor
                .as_ref()
                .unwrap()
                .name
                .update(cx, |input, cx| input.set_value("new-key", cx));
            view.open_search(window, cx);
            assert!(view.layout() == Layout::Browser);
        });
        cx.simulate_keystrokes("escape");
        view.read_with(cx, |view, cx| {
            assert!(view.has_unsaved_changes());
            assert_eq!(
                view.doc.editor.as_ref().unwrap().name.read(cx).value(),
                "new-key"
            );
        });
    }
    fn two_documents(
        app: &mut gpui::TestAppContext,
    ) -> (Entity<RedisView>, &mut gpui::VisualTestContext) {
        let (view, cx) = redis_pane(app);
        view.update_in(cx, |view, window, cx| {
            window.activate_window();
            view.state = ConnectionState::Connected;
            view.set_layout_size((990., 550.), cx);
            view.scan.replace(KeyPage {
                keys: vec![b"fields".to_vec(), b"other".to_vec()],
                next_cursor: 0,
            });
            view.tabs
                .open(&mut view.doc, view.database, b"other".to_vec(), true);
            view.update_detail(
                b"other".to_vec(),
                KeyInfo {
                    kind: KeyType::String,
                    length: 0,
                    ttl_ms: -1,
                    data: KeyData::String(vec![]),
                    next: None,
                },
                PageRequest::default(),
                vec![],
            );
            view.tabs
                .open(&mut view.doc, view.database, b"fields".to_vec(), true);
            view.update_detail(
                b"fields".to_vec(),
                KeyInfo {
                    kind: KeyType::Hash,
                    length: 2,
                    ttl_ms: -1,
                    data: KeyData::Hash(vec![
                        (b"first".to_vec(), b"A".to_vec()),
                        (b"second".to_vec(), b"B".to_vec()),
                    ]),
                    next: None,
                },
                PageRequest::default(),
                vec![],
            );
            view.select_entry(0, window, cx);
        });
        (view, cx)
    }

    #[gpui::test]
    fn returning_to_a_selected_field_keeps_arrow_keys_inside_the_collection(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = two_documents(app);
        view.update_in(cx, |view, window, cx| {
            let fields = view.doc.id;
            let other = view.tabs.parked.first().unwrap().id;
            view.activate_document(other, false, window, cx);
            view.activate_document(fields, false, window, cx);
        });
        cx.simulate_keystrokes("down");
        view.read_with(cx, |view, _| {
            assert_eq!(view.doc.selected_key.as_deref(), Some(b"fields".as_slice()));
            assert_eq!(view.doc.selected_row, Some(1));
        });
    }

    #[gpui::test]
    fn committed_fields_are_not_reused_if_the_refresh_is_interrupted(
        app: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = two_documents(app);
        let (client, _socket) = super::super::tests::delayed_redis();
        view.update_in(cx, |view, window, cx| {
            view.client = Some(client);
            view.finish_mutation(Some(b"fields".to_vec()), cx);
            let fields = view.doc.id;
            let other = view.tabs.parked.first().unwrap().id;
            view.activate_document(other, false, window, cx);
            view.busy = None;
            view.task = None;
            view.finish_inspect(
                Err(RedisError::Server),
                b"fields".to_vec(),
                PageRequest::default(),
                vec![],
                cx,
            );
            view.activate_document(fields, false, window, cx);
            assert_eq!(
                view.reading.as_deref(),
                Some(b"fields".as_slice()),
                "returning must reload the committed value"
            );
            view.disconnect(cx);
        });
    }
}
