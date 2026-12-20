//! A projection of the sorted keys loaded so far. Only leaves refer to actionable keys.
use std::collections::HashSet;

// Keep labels readable in a narrow pane, even for keys with many separators.
const MAX_DEPTH: u8 = 6;

#[derive(Clone, Copy)]
pub(super) struct Namespace {
    pub end: usize,
    pub count: usize,
    pub collapsed: bool,
}

#[derive(Clone, Copy)]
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
    }

    pub fn switch_layout(&mut self, keys: &[Vec<u8>]) {
        self.flat = !self.flat;
        self.rebuild(keys);
    }

    pub fn reveal(&mut self, keys: &[Vec<u8>], key: &[u8]) -> Option<usize> {
        self.focused_group = None;
        let index = super::key_index(keys, key)?;
        let before = self.collapsed.len();
        self.collapsed.retain(|prefix| !key.starts_with(prefix));
        if self.collapsed.len() != before {
            self.rebuild(keys);
        }
        self.locate(index)
    }

    fn rebuild(&mut self, keys: &[Vec<u8>]) {
        self.focused_group = None;
        self.rows.clear();
        self.append(keys, 0, 0, 0);
    }

    fn append(&mut self, mut keys: &[Vec<u8>], mut first: usize, start: usize, depth: u8) {
        while !keys.is_empty() {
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
        if self.flat || depth >= MAX_DEPTH {
            return None;
        }
        let first = keys.first()?;
        let segment = first[start..].iter().position(|&byte| byte == b':')?;
        let prefix = &first[..start + segment + 1];
        let end = prefix.len();
        let count = keys.partition_point(|key| key.starts_with(prefix));
        Some(Namespace {
            end,
            count,
            collapsed: self.collapsed.contains(&first[..end]),
        })
    }

    pub fn toggle(&mut self, index: usize, keys: &[Vec<u8>]) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        let Some(group) = row.namespace else { return };
        let prefix = &keys[row.first][..group.end];
        if !self.collapsed.remove(prefix) {
            self.collapsed.insert(prefix.to_vec());
        }
        self.rebuild(keys);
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
        let first = keys.partition_point(|key| key < &anchor.path);
        if !keys.get(first)?.starts_with(&anchor.path) {
            return None;
        }
        let start = self.rows.partition_point(|row| row.first < first);
        self.rows[start..]
            .iter()
            .take_while(|row| row.first == first)
            .position(|row| {
                row.namespace
                    .is_some_and(|group| group.end == anchor.path.len())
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

    pub fn movement(&self, key: &str, current: Option<usize>) -> Option<Movement> {
        use Movement::{Focus, Toggle};
        let index = current.unwrap_or(0);
        let row = self.rows.get(index)?;
        match key {
            "enter" if row.namespace.is_some() => Some(Toggle(index)),
            "enter" => Some(Focus(index)),
            "left" if row.namespace.is_some_and(|group| !group.collapsed) => Some(Toggle(index)),
            "left" => self.rows[..index]
                .iter()
                .rposition(|parent| parent.depth < row.depth)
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

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(tree.movement("left", Some(3)), Some(Movement::Focus(2)));
        assert_eq!(tree.movement("left", Some(2)), Some(Movement::Toggle(2)));
        tree.toggle(0, &keys);
        keys.insert(0, b"0".to_vec());
        tree.replace(&keys);
        assert_eq!(tree.locate(2), Some(1));
        assert_eq!(tree.movement("down", Some(1)), Some(Movement::Focus(2)));
        assert_eq!(tree.rows[2].first, 3);
        assert_eq!(tree.movement("right", Some(1)), Some(Movement::Toggle(1)));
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
