//! One bounded, sorted key set for an explicit SCAN. Cursor zero means
//! completion only after a response, even if that response contained no keys.
use super::{key_index, tree};
use crate::app::ui::metrics;
use gpui::{ScrollStrategy, UniformListScrollHandle, px};
use rustterm::redis::{CommandEffect, KeyPage, KeyType};
use std::{collections::HashMap, num::NonZeroU64};

const MAX_KEYS: usize = 50_000;
const MAX_KEY_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default)]
enum Progress {
    #[default]
    Initial,
    More(NonZeroU64),
    Complete,
    Limited,
}

pub(in super::super) struct Scan {
    keys: Vec<Vec<u8>>,
    // Plain SCAN has no type metadata. Retain explicit inspections of keys
    // from this scan only. Sorted appends may change every row index.
    inspected: HashMap<Vec<u8>, KeyType>,
    pending_typed_insert: Option<Vec<u8>>,
    pub(in super::super) kind: Option<KeyType>,
    progress: Progress,
    pub(super) tree: tree::Tree,
    pub(in super::super) pattern: Vec<u8>,
    pub(super) scroll: UniformListScrollHandle,
}

impl Default for Scan {
    fn default() -> Self {
        Self {
            keys: Vec::new(),
            inspected: HashMap::new(),
            pending_typed_insert: None,
            kind: None,
            progress: Progress::Initial,
            tree: tree::Tree::default(),
            pattern: b"*".to_vec(),
            scroll: UniformListScrollHandle::default(),
        }
    }
}

impl Scan {
    pub(in super::super) fn keys(&self) -> &[Vec<u8>] {
        &self.keys
    }

    pub(in super::super) fn next(&self) -> u64 {
        match self.progress {
            Progress::More(cursor) => cursor.get(),
            _ => 0,
        }
    }

    pub(super) fn limited(&self) -> bool {
        matches!(self.progress, Progress::Limited)
    }

    pub(super) fn started(&self) -> bool {
        !matches!(self.progress, Progress::Initial)
    }

    pub(in super::super) fn replace(&mut self, page: KeyPage) {
        self.keys.clear();
        self.inspected.clear();
        self.pending_typed_insert = None;
        self.tree.focused_group = None;
        self.scroll.scroll_to_item_strict(0, ScrollStrategy::Top);
        self.extend(page);
    }

    pub(in super::super) fn record_type(&mut self, key: &[u8], kind: KeyType) {
        if let Some(pending) = self.pending_typed_insert.take()
            && pending == key
            && self.kind == Some(kind)
        {
            self.insert_visible(pending);
            self.reveal(key);
            return;
        }
        if key_index(&self.keys, key).is_none() {
            return;
        }
        if kind == KeyType::Missing || self.kind.is_some_and(|filter| filter != kind) {
            self.remove(key);
        } else if self.kind.is_none() && self.inspected.get(key) != Some(&kind) {
            self.inspected.insert(key.to_vec(), kind);
        }
    }

    pub(super) fn key_type(&self, key: &[u8]) -> Option<KeyType> {
        self.kind.or_else(|| self.inspected.get(key).copied())
    }

    pub(super) fn append(&mut self, page: KeyPage) {
        self.preserving_position(|scan| scan.extend(page));
    }

    fn extend(&mut self, mut page: KeyPage) {
        page.keys.sort_unstable();
        page.keys.dedup();
        let mut remaining =
            MAX_KEY_BYTES.saturating_sub(self.keys.iter().map(Vec::len).sum::<usize>());
        let mut count = MAX_KEYS.saturating_sub(self.keys.len());
        let mut limited = false;
        page.keys.retain(|key| {
            if key_index(&self.keys, key).is_some() {
                return false;
            }
            if count == 0 || key.len() > remaining {
                limited = true;
                return false;
            }
            count -= 1;
            remaining -= key.len();
            true
        });
        self.progress = match NonZeroU64::new(page.next_cursor) {
            _ if limited => Progress::Limited,
            Some(_) if count == 0 || remaining == 0 => Progress::Limited,
            Some(next) => Progress::More(next),
            None => Progress::Complete,
        };
        if page.keys.is_empty() && !self.keys.is_empty() {
            return;
        }
        self.keys.extend(page.keys);
        // Stable sort merges the two pre-sorted runs in linear time.
        self.keys.sort();
        self.tree.replace(&self.keys);
    }

    pub(in super::super) fn remove(&mut self, key: &[u8]) {
        if let Some(index) = key_index(&self.keys, key) {
            self.inspected.remove(key);
            self.preserving_position(|scan| {
                scan.keys.remove(index);
                scan.tree.replace(&scan.keys);
            });
        }
    }

    pub(in super::super) fn apply_console_changes(&mut self, effect: CommandEffect) {
        match effect {
            CommandEffect::None => {}
            CommandEffect::Change(key) => {
                self.inspected.remove(&key);
            }
            CommandEffect::Rename { from, to } => {
                self.remove(&from);
                self.inspected.remove(&to);
                // A rename guarantees the destination exists. For filtered scans
                // only Redis can determine whether the new name belongs here.
                if self.pattern == b"*" && self.kind.is_none() {
                    self.insert_visible(to);
                }
            }
            CommandEffect::Delete(removed) => self.preserving_position(|scan| {
                scan.inspected.retain(|key, _| !removed.contains(key));
                let before = scan.keys.len();
                scan.keys.retain(|key| !removed.contains(key));
                if scan.keys.len() != before {
                    scan.tree.replace(&scan.keys);
                }
            }),
        }
    }

    pub(in super::super) fn insert(&mut self, key: Vec<u8>) {
        // Redis applies MATCH. Never invent a match for a locally created key.
        if self.pattern != b"*" {
            return;
        }
        // Create and rename already request a fresh inspection after the write.
        if self.kind.is_some() {
            self.pending_typed_insert = Some(key);
            return;
        }
        self.insert_visible(key);
    }

    fn insert_visible(&mut self, key: Vec<u8>) {
        let Err(index) = self.keys.binary_search(&key) else {
            return;
        };
        if self.keys.len() == MAX_KEYS
            || self.keys.iter().map(Vec::len).sum::<usize>() + key.len() > MAX_KEY_BYTES
        {
            self.progress = Progress::Limited;
            return;
        }
        self.preserving_position(|scan| {
            scan.keys.insert(index, key);
            scan.tree.replace(&scan.keys);
        });
    }

    pub(super) fn switch_layout(&mut self) {
        self.tree.switch_layout(&self.keys);
    }

    pub(super) fn toggle(&mut self, index: usize) {
        self.tree.toggle(index, &self.keys);
    }

    pub(super) fn reveal(&mut self, key: &[u8]) {
        if let Some(index) = self.tree.reveal(&self.keys, key) {
            self.scroll.scroll_to_item(index, ScrollStrategy::Center);
        }
    }

    // Sorted additions can land before the viewport. Keep the old top row at
    // its fractional offset and keep keyboard focus on the same folder.
    fn preserving_position(&mut self, update: impl FnOnce(&mut Self)) {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let mut offset = handle.offset();
        let top = -f32::from(offset.y) / metrics::ROW;
        let anchor = (top > 0.)
            .then(|| self.tree.anchor(&self.keys, top as usize))
            .flatten();
        let focus = self
            .tree
            .focused_group
            .and_then(|i| self.tree.anchor(&self.keys, i));
        update(self);
        self.tree.focused_group = focus.and_then(|a| self.tree.find_anchor(&self.keys, &a));
        if let Some(index) = anchor.and_then(|a| self.tree.find_anchor(&self.keys, &a)) {
            offset.y = px(-(index as f32 + top.fract()) * metrics::ROW);
            handle.set_offset(offset);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(keys: &[&[u8]], next_cursor: u64) -> KeyPage {
        KeyPage {
            keys: keys.iter().map(|key| key.to_vec()).collect(),
            next_cursor,
        }
    }

    #[test]
    fn console_write_discards_the_previous_type_without_resetting_other_rows() {
        let mut scan = Scan::default();
        scan.replace(page(&[b"cart", b"order"], 23));
        scan.record_type(b"cart", KeyType::List);
        scan.record_type(b"order", KeyType::Hash);
        scan.apply_console_changes(CommandEffect::Change(b"cart".to_vec()));
        assert_eq!(scan.key_type(b"cart"), None);
        assert_eq!(scan.key_type(b"order"), Some(KeyType::Hash));
        assert_eq!(scan.next(), 23);
    }

    #[test]
    fn typed_mutations_wait_for_inspection_and_never_insert_unrelated_exact_lookups() {
        let mut scan = Scan {
            kind: Some(KeyType::Hash),
            ..Default::default()
        };
        scan.replace(page(&[b"order:1"], 47));
        scan.record_type(b"order:2", KeyType::Hash);
        scan.insert(b"order:3".to_vec());
        scan.record_type(b"order:3", KeyType::String);
        scan.insert(b"order:4".to_vec());
        assert_eq!(scan.keys(), [b"order:1".to_vec()]);
        scan.record_type(b"order:4", KeyType::Hash);
        assert_eq!(scan.keys(), [b"order:1".to_vec(), b"order:4".to_vec()]);
        assert_eq!(scan.next(), 47);
        scan.insert(b"order:5".to_vec());
        scan.replace(page(&[b"other-db"], 0));
        scan.record_type(b"order:5", KeyType::Hash);
        assert_eq!(scan.keys(), [b"other-db".to_vec()]);
    }

    #[test]
    fn a_sorted_insert_keeps_the_collapsed_folder_and_partial_scroll_position() {
        let mut scan = Scan::default();
        scan.replace(page(&[b"a", b"b:1", b"b:2", b"c"], 1));
        scan.toggle(1);
        let handle = scan.scroll.0.borrow().base_handle.clone();
        handle.set_offset(gpui::point(px(0.), px(-1.25 * metrics::ROW)));
        scan.append(page(&[b"0", b"b:0", b"b:1"], 2));
        assert_eq!(scan.tree.focused_group, Some(2));
        assert_eq!(handle.offset().y, px(-2.25 * metrics::ROW));
        let folder = scan.tree.rows[2].namespace.unwrap();
        assert!(folder.collapsed);
        assert_eq!(folder.count, 3);
    }

    #[test]
    fn local_updates_respect_the_scan_filter_and_do_not_advance_the_cursor() {
        let mut scan = Scan::default();
        scan.insert(b"a".to_vec());
        scan.insert(b"a".to_vec());
        assert_eq!(scan.keys(), [b"a".to_vec()]);
        scan.pattern = b"b:*".to_vec();
        scan.replace(page(&[b"b:1", b"b:2"], 45));
        scan.insert(b"c".to_vec());
        scan.remove(b"b:2");
        assert_eq!(scan.keys(), [b"b:1".to_vec()]);
        assert_eq!(scan.next(), 45);
    }

    #[test]
    fn a_scan_limit_is_visible_and_keeps_the_keys_already_loaded() {
        let mut scan = Scan::default();
        scan.tree.flat = true;
        scan.replace(KeyPage {
            keys: (1..MAX_KEYS).map(|i| i.to_be_bytes().to_vec()).collect(),
            next_cursor: 3,
        });
        scan.append(page(&[b"a", b"b"], 4));
        assert!(scan.limited());
        assert_eq!(scan.next(), 0);
        assert_eq!(scan.keys().len(), MAX_KEYS);
        assert_eq!(scan.keys()[0], 1_usize.to_be_bytes());
    }
}
