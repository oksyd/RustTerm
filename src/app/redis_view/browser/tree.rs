//! A projection of the sorted keys loaded so far. Only leaves refer to actionable keys.
use std::collections::HashSet;

// Keep labels readable in a narrow pane, even for keys with many separators.
const MAX_DEPTH: u8 = 6;

#[cfg(test)]
thread_local! {
    pub(super) static ROWS_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PARENT_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Namespace {
    pub end: usize,
    pub count: usize,
    pub collapsed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub first: usize,
    pub start: usize,
    pub depth: u8,
    pub namespace: Option<Namespace>,
}

pub(super) struct Anchor {
    path: Vec<u8>,
    folder: bool,
}

#[derive(Default)]
pub(super) struct Tree {
    pub rows: Vec<Row>,
    pub flat: bool,
    pub focused_group: Option<usize>,
    collapsed: HashSet<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Movement {
    Focus(usize),
    Toggle(usize),
}

impl Movement {
    pub fn index(self) -> usize {
        match self {
            Self::Focus(index) | Self::Toggle(index) => index,
        }
    }
}

impl Tree {
    pub fn replace(&mut self, keys: &[Vec<u8>]) {
        self.collapsed.retain(|prefix| {
            let first = keys.partition_point(|key| key < prefix);
            keys.get(first).is_some_and(|key| key.starts_with(prefix))
        });
        self.rebuild(keys);
        // A new scan may replace many pages with a handful of matches.
        // Keep space for another page, but release a previous large listing.
        self.rows.shrink_to(self.rows.len() * 2);
        self.collapsed.shrink_to(self.collapsed.len() * 2);
    }

    // Deletions can only shrink a namespace or remove it entirely. Indices
    // refer to the old key set and are sorted in ascending order.
    pub fn removed(&mut self, keys: &[Vec<u8>], removed: &[(usize, &[u8])]) {
        // A collapsed folder may be hidden by another folder or by flat mode.
        for (shift, &(index, key)) in removed.iter().enumerate() {
            if self.collapsed.is_empty() {
                break;
            }
            let at = index - shift;
            let mut start = 0;
            for depth in 0..MAX_DEPTH {
                let Some(prefix) = namespace_prefix(key, start, depth) else {
                    break;
                };
                if !keys[at..].first().is_some_and(|k| k.starts_with(prefix))
                    && !keys[..at].last().is_some_and(|k| k.starts_with(prefix))
                {
                    self.collapsed.remove(prefix);
                }
                start = prefix.len();
            }
        }
        if self.flat {
            self.rows.truncate(keys.len());
            return;
        }
        // No rows before the first affected root can change.
        let (first, key) = removed[0];
        let start = namespace_prefix(key, 0, 0).map_or(first, |prefix| {
            keys[..first].partition_point(|k| k.as_slice() < prefix)
        });
        let first_row = self.rows.partition_point(|row| row.first < start);
        let mut write = first_row;
        let mut shift = 0;
        for read in first_row..self.rows.len() {
            let mut row = self.rows[read];
            while removed.get(shift).is_some_and(|&(i, _)| i < row.first) {
                shift += 1;
            }
            if let Some(group) = &mut row.namespace {
                let end = row.first + group.count;
                group.count -= removed[shift..].partition_point(|&(i, _)| i < end);
                if group.count == 0 {
                    continue;
                }
            } else if removed.get(shift).is_some_and(|&(i, _)| i == row.first) {
                continue;
            }
            row.first -= shift;
            self.rows[write] = row;
            write += 1;
        }
        self.rows.truncate(write);
    }

    // Indices are in the merged key set. Flat rows only identify a position,
    // so even an insertion at the very beginning only needs extra tail rows.
    pub fn inserted(&mut self, keys: &[Vec<u8>], added: &[usize]) {
        if self.flat {
            let first = self.rows.len();
            self.append(&keys[first..], first, 0, 0);
            return;
        }
        let Some(&first) = added.first() else { return };
        let start = branch(keys, first, 0, 0).start;
        let tail = self
            .rows
            .split_off(self.rows.partition_point(|row| row.first < start));
        if tail.is_empty() {
            self.append(&keys[start..], start, 0, 0);
        } else {
            self.merge(keys, &tail, added, 0);
        }
    }

    // Walk only branches containing additions. An old folder keeps its
    // collapsed state. Its children, when visible, form another sorted run.
    fn merge(&mut self, keys: &[Vec<u8>], mut old: &[Row], mut added: &[usize], mut shift: usize) {
        let Row { start, depth, .. } = old[0];
        while let Some(&index) = added.first() {
            let range = branch(keys, index, start, depth);
            let count = added.partition_point(|&next| next < range.end);
            let (before, rest) =
                old.split_at(old.partition_point(|row| row.first + shift < range.start));
            self.extend_shifted(before, shift);
            let (affected, after) =
                rest.split_at(rest.partition_point(|row| row.first + shift + count < range.end));
            if let [folder, children @ ..] = affected
                && let Some(namespace) = folder.namespace
            {
                self.rows.push(Row {
                    first: range.start,
                    namespace: Some(Namespace {
                        count: range.len(),
                        ..namespace
                    }),
                    ..*folder
                });
                if !children.is_empty() {
                    self.merge(keys, children, &added[..count], shift);
                }
            } else {
                self.append(&keys[range.clone()], range.start, start, depth);
            }
            old = after;
            added = &added[count..];
            shift += count;
        }
        self.extend_shifted(old, shift);
    }

    fn extend_shifted(&mut self, rows: &[Row], shift: usize) {
        self.rows.extend(rows.iter().map(|row| Row {
            first: row.first + shift,
            ..*row
        }));
    }

    pub fn switch_layout(&mut self, keys: &[Vec<u8>]) {
        self.flat = !self.flat;
        self.rebuild(keys);
    }

    pub fn reveal(&mut self, keys: &[Vec<u8>], key: &[u8]) -> Option<usize> {
        self.focused_group = None;
        let index = super::key_index(keys, key)?;
        let row = self.locate(index)?;
        // Clear hidden descendants on the path before opening the first
        // visible ancestor. Its children will be projected only once.
        let mut start = 0;
        for depth in 0..MAX_DEPTH {
            let Some(prefix) = namespace_prefix(key, start, depth) else {
                break;
            };
            self.collapsed.remove(prefix);
            start = prefix.len();
        }
        if self.rows[row]
            .namespace
            .is_some_and(|group| group.collapsed)
        {
            self.expand(row, keys);
            return self.locate(index);
        }
        Some(row)
    }

    fn expand(&mut self, index: usize, keys: &[Vec<u8>]) {
        let row = &mut self.rows[index];
        let Some(group) = row.namespace.as_mut() else {
            return;
        };
        group.collapsed = false;
        let (first, depth) = (row.first, row.depth);
        let children = &keys[first..first + group.count];
        let start = group.end;
        // Project into the existing buffer, then move the new run next to
        // its parent. Unrelated rows keep their original key indices.
        let before = self.rows.len();
        self.append(children, first, start, depth + 1);
        let added = self.rows.len() - before;
        self.rows[index + 1..].rotate_right(added);
    }

    fn rebuild(&mut self, keys: &[Vec<u8>]) {
        self.focused_group = None;
        self.rows.clear();
        self.append(keys, 0, 0, 0);
    }

    fn append(&mut self, mut keys: &[Vec<u8>], mut first: usize, start: usize, depth: u8) {
        while !keys.is_empty() {
            #[cfg(test)]
            ROWS_BUILT.update(|n| n + 1);
            let namespace = self.namespace(keys, start, depth);
            self.rows.push(Row {
                first,
                start,
                depth,
                namespace,
            });
            let count = if let Some(group) = namespace {
                if !group.collapsed {
                    self.append(&keys[..group.count], first, group.end, depth + 1);
                }
                group.count
            } else {
                1
            };
            keys = &keys[count..];
            first += count;
        }
    }

    fn namespace(&self, keys: &[Vec<u8>], start: usize, depth: u8) -> Option<Namespace> {
        if self.flat {
            return None;
        }
        let first = keys.first()?;
        let prefix = namespace_prefix(first, start, depth)?;
        let end = prefix.len();
        let count = keys.partition_point(|key| key.starts_with(prefix));
        Some(Namespace {
            end,
            count,
            collapsed: self.collapsed.contains(&first[..end]),
        })
    }

    pub fn toggle(&mut self, index: usize, keys: &[Vec<u8>]) {
        let Some(row) = self.rows.get_mut(index) else {
            return;
        };
        let Some(group) = row.namespace.as_mut() else {
            return;
        };
        let prefix = &keys[row.first][..group.end];
        if group.collapsed {
            self.collapsed.remove(prefix);
            self.expand(index, keys);
        } else {
            self.collapsed.insert(prefix.to_vec());
            group.collapsed = true;
            let next = row.first + group.count;
            let end = self.rows.partition_point(|row| row.first < next);
            self.rows.drain(index + 1..end);
        }
        self.focused_group = Some(index);
    }

    pub fn anchor(&self, keys: &[Vec<u8>], index: usize) -> Option<Anchor> {
        let row = self.rows.get(index)?;
        let key = keys.get(row.first)?;
        Some(Anchor {
            path: row
                .namespace
                .map_or(key.as_slice(), |group| &key[..group.end])
                .to_vec(),
            folder: row.namespace.is_some(),
        })
    }

    pub fn find_anchor(&self, keys: &[Vec<u8>], anchor: &Anchor) -> Option<usize> {
        if !anchor.folder {
            return self.locate(super::key_index(keys, &anchor.path)?);
        }
        self.folder_index(keys, &anchor.path)
    }

    fn folder_index(&self, keys: &[Vec<u8>], prefix: &[u8]) -> Option<usize> {
        let first = keys.partition_point(|key| {
            #[cfg(test)]
            PARENT_PROBES.update(|n| n + 1);
            key.as_slice() < prefix
        });
        if !keys.get(first)?.starts_with(prefix) {
            return None;
        }
        let start = self.rows.partition_point(|row| {
            #[cfg(test)]
            PARENT_PROBES.update(|n| n + 1);
            row.first < first
        });
        self.rows[start..]
            .iter()
            .take_while(|row| row.first == first)
            .position(|row| {
                #[cfg(test)]
                PARENT_PROBES.update(|n| n + 1);
                row.namespace.is_some_and(|group| group.end == prefix.len())
            })
            .map(|index| start + index)
    }

    /// Ancestors precede their leaves. For a hidden key this returns the
    /// collapsed ancestor, keeping focus visible without forcing it open.
    pub fn locate(&self, key_index: usize) -> Option<usize> {
        self.rows
            .partition_point(|row| row.first <= key_index)
            .checked_sub(1)
    }

    pub fn movement(
        &self,
        keys: &[Vec<u8>],
        key: &str,
        current: Option<usize>,
    ) -> Option<Movement> {
        use Movement::{Focus, Toggle};
        let index = current.unwrap_or(0);
        let row = self.rows.get(index)?;
        match key {
            "enter" if row.namespace.is_some() => Some(Toggle(index)),
            "enter" => Some(Focus(index)),
            "left" if row.namespace.is_some_and(|group| !group.collapsed) => Some(Toggle(index)),
            "left" if row.depth == 0 => None,
            "left" if self.rows[index - 1].depth < row.depth => Some(Focus(index - 1)),
            "left" => self
                .folder_index(keys, &keys[row.first][..row.start])
                .map(Focus),
            "right" => Some(if row.namespace?.collapsed {
                Toggle(index)
            } else {
                Focus(index + 1)
            }),
            _ => super::adjacent_index(key, self.rows.len(), current).map(Focus),
        }
    }
}

fn namespace_prefix(key: &[u8], start: usize, depth: u8) -> Option<&[u8]> {
    if depth >= MAX_DEPTH {
        return None;
    }
    let segment = key[start..].iter().position(|&byte| byte == b':')?;
    Some(&key[..=start + segment])
}

fn branch(keys: &[Vec<u8>], index: usize, start: usize, depth: u8) -> std::ops::Range<usize> {
    let Some(prefix) = namespace_prefix(&keys[index], start, depth) else {
        return index..index + 1;
    };
    let first = keys[..index].partition_point(|k| k.as_slice() < prefix);
    let count = keys[index..].partition_point(|k| k.starts_with(prefix));
    first..index + count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn left_from_a_distant_child_returns_to_its_folder_without_walking_all_siblings() {
        let keys = (0..512)
            .map(|i| format!("app:data:{i:03}").into_bytes())
            .collect::<Vec<_>>();
        let mut tree = Tree::default();
        tree.replace(&keys);
        PARENT_PROBES.set(0);
        assert_eq!(
            tree.movement(&keys, "left", tree.locate(511)),
            Some(Movement::Focus(1))
        );
        let visits = PARENT_PROBES.get();
        assert!(visits < 32, "examined {visits} rows to reach the parent");
        tree.switch_layout(&keys);
        PARENT_PROBES.set(0);
        assert_eq!(tree.movement(&keys, "left", tree.locate(511)), None);
        assert_eq!(PARENT_PROBES.get(), 0);
    }

    #[test]
    fn incremental_tree_toggle_only_builds_the_opened_children() {
        let keys = vec![b"a:b:1".to_vec(), b"a:c:2".to_vec(), b"z:3".to_vec()];
        let mut tree = Tree::default();
        tree.replace(&keys);
        let original = tree.rows.clone();
        ROWS_BUILT.set(0);
        tree.toggle(1, &keys);
        assert_eq!(tree.focused_group, Some(1));
        assert_eq!(tree.locate(0), Some(1));
        assert_eq!(tree.locate(1), Some(3));
        assert_eq!(ROWS_BUILT.get(), 0);
        tree.toggle(1, &keys);
        assert_eq!(tree.rows, original);
        assert_eq!(ROWS_BUILT.get(), 1);
    }

    #[test]
    fn incremental_tree_reveal_opens_nested_folders_in_one_pass() {
        let keys = vec![b"a:b:1".to_vec(), b"a:c:2".to_vec(), b"z:3".to_vec()];
        let mut tree = Tree::default();
        tree.replace(&keys);
        for index in [3, 1, 0] {
            tree.toggle(index, &keys);
        }
        ROWS_BUILT.set(0);
        assert_eq!(tree.reveal(&keys, &keys[0]), Some(2));
        assert!(tree.focused_group.is_none());
        assert_eq!(tree.locate(1), Some(3));
        assert!(tree.rows[3].namespace.unwrap().collapsed);
        assert_eq!(tree.locate(2), Some(5));
        assert_eq!(ROWS_BUILT.get(), 3);
        let rows = tree.rows.clone();
        tree.replace(&keys);
        assert_eq!(tree.rows, rows);
    }

    #[test]
    fn key_namespaces_show_each_level_even_with_one_leaf() {
        let keys = vec![b"user:region:17:profile".to_vec()];
        let mut tree = Tree::default();
        tree.replace(&keys);
        assert_eq!(
            tree.rows.iter().map(|row| row.depth).collect::<Vec<_>>(),
            [0, 1, 2, 3]
        );
        assert_eq!(tree.rows[3].start, 15);
        tree.toggle(1, &keys);
        tree.replace(&keys);
        assert_eq!(tree.rows.len(), 2);
        assert!(
            tree.rows[1]
                .namespace
                .is_some_and(|folder| folder.collapsed)
        );
    }

    #[test]
    fn binary_keys_empty_segments_and_standalone_prefixes_are_all_reachable() {
        let raw: &[&[u8]] = &[
            b"",
            b":",
            b"::",
            b"x",
            b"x:",
            b"x::a",
            b"x::b",
            b"\xff:\0",
            b"\xff:\xff",
        ];
        let keys: Vec<_> = raw.iter().map(|bytes| bytes.to_vec()).collect();
        let mut tree = Tree::default();
        tree.replace(&keys);
        let leaves: Vec<_> = tree
            .rows
            .iter()
            .filter(|row| row.namespace.is_none())
            .map(|row| row.first)
            .collect();
        assert_eq!(leaves, (0..keys.len()).collect::<Vec<_>>());
        for (index, key) in keys.iter().enumerate() {
            let row = tree.rows[tree.locate(index).unwrap()];
            assert_eq!(keys[row.first], *key);
        }
        let prefixes: Vec<_> = tree
            .rows
            .iter()
            .filter_map(|row| Some(&keys[row.first][..row.namespace?.end]))
            .collect();
        assert_eq!(prefixes, [&b":"[..], b"::", b"x:", b"x::", b"\xff:"]);
    }

    #[test]
    fn nested_groups_survive_a_refresh_by_prefix_and_skip_hidden_rows() {
        let mut keys = vec![b"a:b:c:1".to_vec(), b"a:b:c:2".to_vec(), b"b:c:d".to_vec()];
        let mut tree = Tree::default();
        tree.replace(&keys);
        assert_eq!(tree.rows.len(), 8);
        assert_eq!(tree.rows[0].namespace.unwrap().end, 2);
        assert_eq!(
            tree.movement(&keys, "left", Some(3)),
            Some(Movement::Focus(2))
        );
        assert_eq!(
            tree.movement(&keys, "left", Some(2)),
            Some(Movement::Toggle(2))
        );
        tree.toggle(0, &keys);
        keys.insert(0, b"0".to_vec());
        tree.replace(&keys);
        assert_eq!(tree.locate(2), Some(1));
        assert_eq!(
            tree.movement(&keys, "down", Some(1)),
            Some(Movement::Focus(2))
        );
        assert_eq!(tree.rows[2].first, 3);
        assert_eq!(
            tree.movement(&keys, "right", Some(1)),
            Some(Movement::Toggle(1))
        );
        tree.toggle(1, &keys);
        assert_eq!(tree.locate(2), Some(5));
    }

    #[test]
    fn opening_an_exact_key_reveals_only_its_ancestors() {
        let keys = vec![
            b"a:b:1".to_vec(),
            b"a:b:2".to_vec(),
            b"a:c:1".to_vec(),
            b"a:c:2".to_vec(),
        ];
        let mut tree = Tree::default();
        tree.replace(&keys);
        for index in [4, 1, 0] {
            tree.toggle(index, &keys);
        }
        assert_eq!(tree.rows.len(), 1);
        assert_eq!(tree.reveal(&keys, b"a:b:2"), Some(3));
        assert_eq!(tree.rows.len(), 5);
        assert!(tree.rows[4].namespace.unwrap().collapsed);
    }
}
