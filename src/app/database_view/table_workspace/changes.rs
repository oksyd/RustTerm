use super::{CellMode, CellValue};
use rustterm::database::DatabaseError;
use rustterm::database::table::RowChange;
use std::collections::BTreeMap;

type Assignments = Vec<(usize, CellValue)>;

/// A staged deletion can be undone. Only its original identity is ever sent to SQL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PendingRow {
    Insert {
        values: Assignments,
    },
    Update {
        original: Vec<CellValue>,
        values: Assignments,
    },
    Delete {
        original: Vec<CellValue>,
        suspended: Assignments,
    },
}

impl PendingRow {
    pub(super) fn command(&self) -> RowChange {
        match self {
            Self::Insert { values } => RowChange::Insert {
                values: values.clone(),
            },
            Self::Update { original, values } => RowChange::Update {
                original: original.clone(),
                values: values.clone(),
            },
            Self::Delete { original, .. } => RowChange::Delete {
                original: original.clone(),
            },
        }
    }
}

pub(super) fn initial_mode(
    change: Option<&PendingRow>,
    column: usize,
    value: Option<&str>,
) -> CellMode {
    if matches!(change, Some(PendingRow::Insert { values }) if !values.iter().any(|(index, _)| *index == column))
    {
        CellMode::Default
    } else if value.is_none() {
        CellMode::Null
    } else {
        CellMode::Value
    }
}

pub(super) fn current_value<'a>(
    change: Option<&'a PendingRow>,
    original: Option<&'a [CellValue]>,
    column: usize,
) -> Option<&'a CellValue> {
    let assignments = match change {
        Some(PendingRow::Insert { values } | PendingRow::Update { values, .. }) => {
            values.as_slice()
        }
        _ => &[],
    };
    assignments
        .iter()
        .find(|(index, _)| *index == column)
        .map(|(_, value)| value)
        .or_else(|| original?.get(column))
}

/// None means omit an inserted field, while Some(Null) writes SQL NULL.
pub(super) fn stage_value(
    changes: &mut BTreeMap<usize, PendingRow>,
    originals: &[Vec<CellValue>],
    row: usize,
    column: usize,
    value: Option<CellValue>,
) -> Result<(), DatabaseError> {
    let Some(value) = value else {
        let Some(PendingRow::Insert { values }) = changes.get_mut(&row) else {
            return Err(DatabaseError::InvalidTableEdit);
        };
        values.retain(|(index, _)| *index != column);
        return Ok(());
    };
    if let Some(PendingRow::Insert { values }) = changes.get_mut(&row) {
        values.retain(|(index, _)| *index != column);
        values.push((column, value));
        return Ok(());
    }
    if matches!(changes.get(&row), Some(PendingRow::Delete { .. })) {
        return Err(DatabaseError::InvalidTableEdit);
    }
    let original = originals.get(row).ok_or(DatabaseError::InvalidTableEdit)?;
    let previous = original
        .get(column)
        .ok_or(DatabaseError::InvalidTableEdit)?;
    let change = changes.entry(row).or_insert_with(|| PendingRow::Update {
        original: original.clone(),
        values: Vec::new(),
    });
    let PendingRow::Update { values, .. } = change else {
        return Err(DatabaseError::InvalidTableEdit);
    };
    values.retain(|(index, _)| *index != column);
    if previous != &value {
        values.push((column, value));
    }
    if values.is_empty() {
        changes.remove(&row);
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DeleteEffect {
    RemoveInserted,
    RefreshRow,
}

pub(super) fn toggle_delete(
    changes: &mut BTreeMap<usize, PendingRow>,
    originals: &[Vec<CellValue>],
    row: usize,
) -> Result<DeleteEffect, DatabaseError> {
    if matches!(changes.get(&row), Some(PendingRow::Insert { .. })) {
        changes.remove(&row);
        *changes = std::mem::take(changes)
            .into_iter()
            .map(|(index, change)| (if index > row { index - 1 } else { index }, change))
            .collect();
        return Ok(DeleteEffect::RemoveInserted);
    }
    let original = originals.get(row).ok_or(DatabaseError::InvalidTableEdit)?;
    match changes.remove(&row) {
        Some(PendingRow::Delete {
            original,
            suspended,
        }) => {
            if !suspended.is_empty() {
                changes.insert(
                    row,
                    PendingRow::Update {
                        original,
                        values: suspended,
                    },
                );
            }
        }
        Some(PendingRow::Update { original, values }) => {
            changes.insert(
                row,
                PendingRow::Delete {
                    original,
                    suspended: values,
                },
            );
        }
        _ => {
            changes.insert(
                row,
                PendingRow::Delete {
                    original: original.clone(),
                    suspended: Vec::new(),
                },
            );
        }
    }
    Ok(DeleteEffect::RefreshRow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverting_a_cell_removes_only_its_pending_assignment() {
        let originals = vec![vec![
            CellValue::Integer("1".into()),
            CellValue::Text("before".into()),
            CellValue::Null,
        ]];
        let mut changes = BTreeMap::new();
        stage_value(
            &mut changes,
            &originals,
            0,
            1,
            Some(CellValue::Text("after".into())),
        )
        .unwrap();
        stage_value(
            &mut changes,
            &originals,
            0,
            2,
            Some(CellValue::Text(String::new())),
        )
        .unwrap();
        stage_value(
            &mut changes,
            &originals,
            0,
            1,
            Some(originals[0][1].clone()),
        )
        .unwrap();
        assert_eq!(
            changes.get(&0),
            Some(&PendingRow::Update {
                original: originals[0].clone(),
                values: vec![(2, CellValue::Text(String::new()))],
            })
        );
        stage_value(&mut changes, &originals, 0, 2, Some(CellValue::Null)).unwrap();
        assert!(changes.is_empty());
    }

    #[test]
    fn inserted_default_null_and_empty_string_are_distinct() {
        let mut changes = BTreeMap::from([(0, PendingRow::Insert { values: Vec::new() })]);
        assert!(initial_mode(changes.get(&0), 1, None) == CellMode::Default);
        stage_value(&mut changes, &[], 0, 1, Some(CellValue::Null)).unwrap();
        assert!(initial_mode(changes.get(&0), 1, None) == CellMode::Null);
        assert_eq!(
            changes.get(&0),
            Some(&PendingRow::Insert {
                values: vec![(1, CellValue::Null)]
            })
        );
        stage_value(
            &mut changes,
            &[],
            0,
            1,
            Some(CellValue::Text(String::new())),
        )
        .unwrap();
        assert_eq!(
            current_value(changes.get(&0), None, 1),
            Some(&CellValue::Text(String::new()))
        );
        assert!(initial_mode(changes.get(&0), 1, Some("")) == CellMode::Value);
        stage_value(&mut changes, &[], 0, 1, None).unwrap();
        assert_eq!(
            changes.get(&0),
            Some(&PendingRow::Insert { values: Vec::new() })
        );
        assert!(initial_mode(changes.get(&0), 1, None) == CellMode::Default);
    }

    #[test]
    fn deleting_and_restoring_an_existing_row_preserves_its_original_identity() {
        let originals = vec![vec![
            CellValue::Integer("1".into()),
            CellValue::Text("before".into()),
        ]];
        let mut changes = BTreeMap::new();
        stage_value(
            &mut changes,
            &originals,
            0,
            0,
            Some(CellValue::Integer("2".into())),
        )
        .unwrap();
        assert_eq!(
            toggle_delete(&mut changes, &originals, 0).unwrap(),
            DeleteEffect::RefreshRow
        );
        assert_eq!(
            changes.get(&0).map(PendingRow::command),
            Some(RowChange::Delete {
                original: originals[0].clone()
            })
        );
        assert!(stage_value(&mut changes, &originals, 0, 1, Some(CellValue::Null)).is_err());
        assert_eq!(
            toggle_delete(&mut changes, &originals, 0).unwrap(),
            DeleteEffect::RefreshRow
        );
        assert_eq!(
            changes[&0].command(),
            RowChange::Update {
                original: originals[0].clone(),
                values: vec![(0, CellValue::Integer("2".into()))],
            }
        );
        assert_eq!(originals[0][0], CellValue::Integer("1".into()));
    }

    #[test]
    fn removing_an_inserted_row_reindexes_later_drafts_without_changing_originals() {
        let originals = vec![vec![CellValue::Integer("1".into())]];
        let pending = PendingRow::Insert {
            values: vec![(0, CellValue::Integer("3".into()))],
        };
        let mut changes = BTreeMap::from([
            (1, PendingRow::Insert { values: Vec::new() }),
            (2, pending.clone()),
        ]);
        assert_eq!(
            toggle_delete(&mut changes, &originals, 1).unwrap(),
            DeleteEffect::RemoveInserted
        );
        assert_eq!(changes, BTreeMap::from([(1, pending)]));
        assert!(stage_value(&mut changes, &originals, 0, 0, None).is_err());
    }

    #[test]
    fn cell_editor_rejects_values_it_cannot_preserve_exactly() {
        use crate::app::text_input::can_edit_literal;
        assert!(can_edit_literal("\t中\n  text "));
        assert!(can_edit_literal(&"x".repeat(65_536)));
        assert!(!can_edit_literal(&"x".repeat(65_537)));
        for value in ["line\r\n", "nul\0byte", "escape\x1b[31m", "next\u{85}line"] {
            assert!(!can_edit_literal(value));
        }
    }
}
