//! Both local and SFTP lists keep checked rows in display order.
use std::{collections::BTreeSet, ops::Range};

pub(in crate::app) fn select_range(
    selected: &mut BTreeSet<usize>,
    range: Range<usize>,
    additive: bool,
    mut changed: impl FnMut(usize, bool),
) {
    if !additive {
        while let Some(&row) = selected.first().filter(|&&row| row < range.start) {
            selected.pop_first();
            changed(row, false);
        }
        while let Some(&row) = selected.last().filter(|&&row| row >= range.end) {
            selected.pop_last();
            changed(row, false);
        }
    }
    // Ordinary Shift movement changes only the edges. A sparse selection
    // from Ctrl-clicks can have holes anywhere in the requested interval.
    let edges = selected.first().copied().zip(selected.last().copied());
    let count = selected.len();
    let mut add = |row| {
        if selected.insert(row) {
            changed(row, true);
        }
    };
    if let Some((first, last)) = edges
        && last - first + 1 == count
    {
        (range.start..range.end.min(first)).for_each(&mut add);
        (range.start.max(last + 1)..range.end).for_each(add);
    } else {
        range.for_each(add);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_ranges_match_replacement_and_union_for_every_small_selection() {
        for mask in 0..32 {
            let before: BTreeSet<_> = (0..5).filter(|i| (1 << i) & mask != 0).collect();
            for start in 0..=5 {
                for end in start..=5 {
                    for additive in [false, true] {
                        let mut rows = before.clone();
                        let mut expected = if additive {
                            before.clone()
                        } else {
                            BTreeSet::new()
                        };
                        expected.extend(start..end);
                        let mut changes = Vec::new();
                        select_range(&mut rows, start..end, additive, |row, added| {
                            changes.push((row, added));
                        });
                        assert_eq!(rows, expected);
                        assert_eq!(changes.len(), before.symmetric_difference(&rows).count());
                        for (row, added) in changes {
                            assert_eq!(added, rows.contains(&row));
                            assert_ne!(added, before.contains(&row));
                        }
                    }
                }
            }
        }
    }
}
