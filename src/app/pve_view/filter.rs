use rustterm::pve::{Vm, VmStatus};

/// The list, count and keyboard navigation share this ordering until the inventory or filter changes.
pub(super) fn visible_rows(
    inventory: &[Vm],
    query: &str,
    node: Option<&str>,
    state: Option<VmStatus>,
) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    inventory
        .iter()
        .enumerate()
        .filter_map(|(index, vm)| {
            let matches = node.is_none_or(|node| node == vm.node)
                && state.is_none_or(|state| state == vm.status)
                && (query.is_empty()
                    || vm.name.to_lowercase().contains(&query)
                    || vm.node.to_lowercase().contains(&query)
                    || vm.id.to_string().contains(&query));
            matches.then_some(index)
        })
        .collect()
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
