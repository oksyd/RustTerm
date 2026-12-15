//! A portable device grant binds a local WPD interface to a session-only client ID.
use rustrdp::pnp;
use std::collections::BTreeMap;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::Hub;
#[cfg(windows)]
pub use windows::portable_devices;

#[derive(Clone)]
struct Local {
    token: String,
    path: Vec<u16>,
    wire: pnp::Device,
}
struct Catalog {
    enabled: Vec<String>,
    next: u32,
    live: BTreeMap<u32, Local>,
}

impl Catalog {
    fn new(enabled: Vec<String>) -> Self {
        Self {
            enabled,
            next: 1,
            live: Default::default(),
        }
    }
    fn path(&self, id: u32) -> Option<&[u16]> {
        self.live.get(&id).map(|d| d.path.as_slice())
    }
    fn descriptions(&self) -> Vec<pnp::Device> {
        self.live.values().map(|d| d.wire.clone()).collect()
    }
    fn update(&mut self, mut attached: Vec<Local>) {
        self.live.retain(|_, current| {
            attached
                .iter()
                .any(|new| new.token == current.token && new.path == current.path)
        });
        for token in &self.enabled {
            if self.live.values().any(|d| &d.token == token) {
                continue;
            }
            let mut candidates = attached
                .iter()
                .enumerate()
                .filter(|(_, d)| &d.token == token);
            let Some((index, _)) = candidates.next() else {
                continue;
            };
            if candidates.next().is_some() {
                continue;
            }
            let Some(next) = self.next.checked_add(1) else {
                break;
            };
            let mut local = attached.swap_remove(index);
            local.wire.id = self.next;
            self.live.insert(self.next, local);
            self.next = next;
        }
    }
}

fn allowed_open(request: &pnp::Open) -> bool {
    request.disposition == 3
        && request.access & !0xc0000000 == 0
        && request.share & !3 == 0
        && request.flags & !0x40000080 == 0
}

fn media_ids(hardware: &[String], compatible: &[String]) -> bool {
    hardware
        .iter()
        .any(|s| s.to_ascii_uppercase().starts_with(r"USB\VID_"))
        && compatible.iter().any(|s| {
            matches!(
                s.to_ascii_uppercase().as_str(),
                r"USB\MS_COMP_MTP"
                    | r"USB\CLASS_06&SUBCLASS_01&PROT_01"
                    | r"USB\CLASS_06&SUBCLASS_01"
                    | r"USB\CLASS_06"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(token: &str, label: &str) -> Local {
        Local {
            token: token.into(),
            path: "local path".encode_utf16().collect(),
            wire: pnp::Device {
                id: 0,
                interfaces: vec![[1; 16]],
                hardware: vec![],
                compatible: vec![],
                description: label.into(),
            },
        }
    }
    #[test]
    fn selection_and_hotplug_never_retarget_existing_handle_ids() {
        let mut catalog = Catalog::new(vec!["one".into()]);
        let devices = vec![sample("one", "Music player"), sample("two", "Private")];
        catalog.update(devices.clone());
        let first = catalog.descriptions();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].description, "Music player");
        assert!(catalog.path(first[0].id).is_some());
        catalog.update(devices.clone().into_iter().rev().collect());
        assert_eq!(catalog.descriptions()[0].id, first[0].id);
        catalog.update(vec![]);
        assert!(catalog.path(first[0].id).is_none());
        catalog.update(devices);
        assert_ne!(catalog.descriptions()[0].id, first[0].id);
    }
    #[test]
    fn portable_io_rejects_unrelated_drivers_and_destructive_dispositions() {
        let mut open = pnp::Open {
            device_id: 0,
            access: 0xc0000000,
            share: 3,
            disposition: 3,
            flags: 0x40000080,
        };
        assert!(allowed_open(&open));
        open.disposition = 2;
        assert!(!allowed_open(&open));
        open.disposition = 3;
        open.flags |= 0x4000000;
        assert!(!allowed_open(&open));
        assert!(media_ids(
            &[r"USB\VID_AABB&PID_CCDD".into()],
            &[r"USB\Class_06&SubClass_01&Prot_01".into()]
        ));
        assert!(media_ids(
            &[r"USB\VID_AABB&PID_CCDD".into()],
            &[r"USB\MS_COMP_MTP".into()]
        ));
        assert!(!media_ids(
            &[r"USBSTOR\Disk".into()],
            &[r"USB\Class_08".into()]
        ));
    }
}
