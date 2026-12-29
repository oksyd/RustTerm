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
    key_bytes: usize,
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
            key_bytes: 0,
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
        self.keys = Vec::new();
        self.key_bytes = 0;
        self.inspected = HashMap::new();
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
        let mut remaining = MAX_KEY_BYTES - self.key_bytes;
        let mut count = MAX_KEYS.saturating_sub(self.keys.len());
        let mut added = Vec::new();
        let mut limited = false;
        page.keys.retain(|key| {
            let Err(index) = self.keys.binary_search(key) else {
                return false;
            };
            if count == 0 || key.len() > remaining {
                limited = true;
                return false;
            }
            count -= 1;
            remaining -= key.len();
            if !self.keys.is_empty() {
                added.push(index + added.len());
            }
            true
        });
        self.progress = match NonZeroU64::new(page.next_cursor) {
            _ if limited => Progress::Limited,
            Some(_) if count == 0 || remaining == 0 => Progress::Limited,
            Some(next) => Progress::More(next),
            None => Progress::Complete,
        };
        self.key_bytes = MAX_KEY_BYTES - remaining;
        if self.keys.is_empty() {
            self.keys = page.keys;
            self.tree.replace(&self.keys);
        } else if let Some(&first) = added.first() {
            // The duplicate checks already located every insertion point.
            // Move runs of key handles without comparing the key bytes again.
            let mut tail = self.keys.split_off(first).into_iter();
            self.keys.reserve(tail.len() + page.keys.len());
            for (&index, key) in added.iter().zip(page.keys) {
                self.keys
                    .extend(tail.by_ref().take(index - self.keys.len()));
                self.keys.push(key);
            }
            self.keys.extend(tail);
            self.tree.inserted(&self.keys, &added);
        }
    }

    pub(in super::super) fn remove(&mut self, key: &[u8]) {
        if let Some(index) = key_index(&self.keys, key) {
            self.remove_sorted(&[(index, key)]);
        }
    }

    fn remove_sorted(&mut self, removed: &[(usize, &[u8])]) {
        if removed.is_empty() {
            return;
        }
        self.preserving_position(|scan| {
            for &(_, key) in removed {
                scan.inspected.remove(key);
                scan.key_bytes -= key.len();
            }
            if let [(index, _)] = removed {
                scan.keys.remove(*index);
            } else {
                let mut deleted = removed.iter().map(|&(i, _)| i).peekable();
                let mut index = 0;
                scan.keys.retain(|_| {
                    let keep = deleted.next_if_eq(&index).is_none();
                    index += 1;
                    keep
                });
            }
            scan.tree.removed(&scan.keys, removed);
        });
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
            CommandEffect::Delete(removed) => {
                let mut deleted: Vec<_> = removed
                    .iter()
                    .filter_map(|key| key_index(&self.keys, key).map(|i| (i, key.as_slice())))
                    .collect();
                deleted.sort_unstable_by_key(|&(i, _)| i);
                self.remove_sorted(&deleted);
            }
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
        if self.keys.len() == MAX_KEYS || key.len() > MAX_KEY_BYTES - self.key_bytes {
            self.progress = Progress::Limited;
            return;
        }
        self.preserving_position(|scan| {
            scan.key_bytes += key.len();
            scan.keys.insert(index, key);
            scan.tree.inserted(&scan.keys, &[index]);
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
    fn a_small_new_scan_releases_the_previous_large_results_and_keeps_shared_folders() {
        let mut scan = Scan::default();
        for batch in 0..4 {
            scan.append(KeyPage {
                keys: (0..128)
                    .map(|n| format!("group{batch}{n:03}:child:key").into_bytes())
                    .collect(),
                next_cursor: batch + 1,
            });
        }
        for n in 0..128 {
            scan.record_type(
                format!("group0{n:03}:child:key").as_bytes(),
                KeyType::String,
            );
        }
        scan.toggle(0);
        scan.replace(page(&[b"group0000:child:key", b"other"], 0));
        assert_eq!(scan.keys().len(), 2);
        assert_eq!(scan.tree.rows.len(), 2);
        assert!(scan.tree.rows[0].namespace.unwrap().collapsed);
        assert_eq!(scan.key_type(b"group0000:child:key"), None);
        let retained = scan.keys.capacity() * size_of::<Vec<u8>>()
            + scan.inspected.capacity() * size_of::<(Vec<u8>, KeyType)>()
            + scan.tree.rows.capacity() * size_of::<tree::Row>();
        assert!(
            retained < 1024,
            "retained {retained} bytes of list buffers for two keys"
        );
        scan.toggle(0);
        assert_eq!(scan.tree.locate(0), Some(2));
    }

    #[test]
    fn interleaved_binary_keys_match_a_fresh_scan_after_local_changes() {
        let mut scan = Scan::default();
        let mut expected = std::collections::BTreeSet::new();
        for batch in [
            page(&[b"a:b:1", b"a:z", b"a:b:c:d:e:f:g:h", b"\xff:x"], 1),
            page(&[b"a:", b"a:b:2", b"a:b:1", b"a:b:c:d:e:f:g:i", b"\0"], 2),
            page(&[b"a", b"::", b"a:", b"a::b", b"a:b:2", b"\xff:y"], 3),
            page(&[b"", b"::", b":::", b"a:b:c:d:e:f:g:", b"\xff:"], 0),
        ] {
            expected.extend(batch.keys.iter().cloned());
            scan.append(batch);
            assert!(scan.keys.iter().eq(expected.iter()));
            let mut fresh = tree::Tree::default();
            fresh.replace(&scan.keys);
            assert_eq!(scan.tree.rows, fresh.rows);
        }
        scan.apply_console_changes(CommandEffect::Rename {
            from: b"a:z".to_vec(),
            to: b"a:b:1".to_vec(),
        });
        scan.apply_console_changes(CommandEffect::Delete(
            [b"a:b:2".to_vec(), b"unknown".to_vec()].into(),
        ));
        scan.insert(b"new:key".to_vec());
        assert_eq!(
            scan.key_bytes,
            scan.keys.iter().map(Vec::len).sum::<usize>()
        );
        let mut fresh = tree::Tree::default();
        fresh.replace(&scan.keys);
        assert_eq!(scan.tree.rows, fresh.rows);
    }

    #[test]
    fn local_deletions_and_renames_keep_unrelated_rows_and_scroll_position() {
        let mut scan = Scan::default();
        scan.replace(page(&[b"a:1", b"b:1", b"b:2", b"z:1", b"z:2"], 42));
        scan.toggle(2);
        let handle = scan.scroll.0.borrow().base_handle.clone();
        handle.set_offset(gpui::point(px(0.), px(-2.25 * metrics::ROW)));
        tree::ROWS_BUILT.set(0);
        scan.apply_console_changes(CommandEffect::Delete(
            [b"a:1".to_vec(), b"b:1".to_vec()].into(),
        ));
        assert_eq!(scan.tree.focused_group, Some(0));
        assert_eq!(handle.offset().y, px(-0.25 * metrics::ROW));
        let folder = scan.tree.rows[0].namespace.unwrap();
        assert!(folder.collapsed);
        assert_eq!(folder.count, 1);
        assert_eq!(tree::ROWS_BUILT.get(), 0);
        scan.apply_console_changes(CommandEffect::Rename {
            from: b"z:1".to_vec(),
            to: b"z:3".to_vec(),
        });
        assert_eq!(tree::ROWS_BUILT.get(), 1);
        let rows = scan.tree.rows.clone();
        scan.tree.replace(&scan.keys);
        assert_eq!(rows, scan.tree.rows);
        scan.switch_layout();
        tree::ROWS_BUILT.set(0);
        scan.remove(b"b:2");
        scan.remove(b"z:3");
        assert_eq!(scan.keys(), [b"z:2".to_vec()]);
        assert_eq!(scan.tree.rows.len(), 1);
        assert_eq!(tree::ROWS_BUILT.get(), 0);
        scan.switch_layout();
        scan.insert(b"b:3".to_vec());
        assert!(!scan.tree.rows[0].namespace.unwrap().collapsed);
        assert_eq!(scan.next(), 42);
    }

    #[test]
    fn adding_siblings_under_one_root_only_projects_new_branches() {
        let mut scan = Scan::default();
        scan.replace(KeyPage {
            keys: (0..100)
                .map(|n| format!("app:tenant{n:02}:item:1").into_bytes())
                .collect(),
            next_cursor: 1,
        });
        scan.toggle(2);
        tree::ROWS_BUILT.set(0);
        scan.append(page(
            &[
                b"app:tenant00:item:0",
                b"app:tenant42:item:3",
                b"app:tenant42:item:4",
                b"app:tenant99:new:1",
            ],
            2,
        ));
        let rebuilt = tree::ROWS_BUILT.get();
        let rows = scan.tree.rows.clone();
        scan.tree.replace(&scan.keys);
        assert_eq!(rows, scan.tree.rows);
        assert!(rebuilt <= 10, "rebuilt {rebuilt} rows");
    }

    #[test]
    fn scattered_pages_leave_untouched_namespaces_intact() {
        let mut scan = Scan::default();
        scan.replace(KeyPage {
            keys: (0..100)
                .map(|n| format!("group{n:02}:item:1").into_bytes())
                .collect(),
            next_cursor: 1,
        });
        scan.toggle(3);
        for flat in [false, true] {
            if flat {
                scan.switch_layout();
            }
            tree::ROWS_BUILT.set(0);
            let additions = if flat {
                page(
                    &[b"group04:item:2", b"group80:item:3", b"group99:item:1"],
                    0,
                )
            } else {
                page(
                    &[
                        b"group01:item:0",
                        b"group45:item:1",
                        b"group45:item:2",
                        b"group97:item:0",
                        b"group97:item:3",
                        b"x",
                    ],
                    2,
                )
            };
            scan.append(additions);
            let rebuilt = tree::ROWS_BUILT.get();
            let rows = scan.tree.rows.clone();
            scan.tree.replace(&scan.keys);
            assert_eq!(rows, scan.tree.rows);
            assert!(
                rebuilt <= if flat { 2 } else { 11 },
                "rebuilt {rebuilt} rows"
            );
        }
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
