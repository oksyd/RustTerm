use rustterm::pve::{Vm, VmStatus};

/// The list, count and keyboard navigation share this ordering until the inventory or filter changes.
pub(super) fn visible_rows(
    inventory: &[Vm],
    query: &str,
    node: Option<&str>,
    state: Option<VmStatus>,
) -> Vec<usize> {
    let query = query.to_lowercase();
    let words: Vec<_> = query.split_whitespace().collect();
    inventory
        .iter()
        .enumerate()
        .filter_map(|(index, vm)| {
            let matches = node.is_none_or(|node| node == vm.node)
                && state.is_none_or(|state| state == vm.status)
                && matches_all(vm, &words);
            matches.then_some(index)
        })
        .collect()
}

fn matches_all(vm: &Vm, words: &[&str]) -> bool {
    if words.is_empty() {
        return true;
    }
    let name = vm.name.to_lowercase();
    let node = vm.node.to_lowercase();
    let id = vm.id.to_string();
    words
        .iter()
        .all(|word| name.contains(word) || node.contains(word) || id.contains(word))
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Column {
    Name,
    #[default]
    Id,
    Node,
    State,
}

#[derive(Default)]
pub(super) struct Order {
    pub by: Column,
    pub descending: bool,
}

impl Order {
    pub fn toggle(&mut self, column: Column) {
        self.descending = column == self.by && !self.descending;
        self.by = column;
    }

    pub fn apply(&self, rows: &mut [usize], inventory: &[Vm]) {
        // Proxmox returns the inventory in VM-ID order. Each sort is stable
        // so guests sharing a node or state remain easy to find by ID.
        match self.by {
            Column::Name => {
                rows.sort_by_cached_key(|&i| inventory[i].display_name().to_lowercase())
            }
            Column::Id => rows.sort_unstable_by_key(|&i| inventory[i].id),
            Column::Node => rows.sort_by_cached_key(|&i| inventory[i].node.to_lowercase()),
            Column::State => rows.sort_by_key(|&i| match inventory[i].status {
                VmStatus::Running => 0,
                VmStatus::Paused => 1,
                VmStatus::Stopped => 2,
                VmStatus::Unknown => 3,
            }),
        }
        if self.descending {
            rows.reverse();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_node_and_status_filter_one_ordered_inventory() {
        let vm = |id, name: &str, node: &str, status| Vm {
            id,
            name: name.into(),
            node: node.into(),
            status,
            cpus: 1,
            max_memory: 0,
        };
        let vms = [
            vm(101, "web", "Alpha", VmStatus::Running),
            vm(104, "WIN-BUILD", "Beta", VmStatus::Stopped),
            vm(107, "build", "Beta", VmStatus::Running),
        ];
        assert_eq!(visible_rows(&vms, "  bUiLd ", None, None), [1, 2]);
        assert_eq!(
            visible_rows(&vms, "BETA", None, Some(VmStatus::Running)),
            [2]
        );
        assert_eq!(visible_rows(&vms, "104", Some("Beta"), None), [1]);
        assert!(visible_rows(&vms, "104", Some("Alpha"), None).is_empty());
    }
}
