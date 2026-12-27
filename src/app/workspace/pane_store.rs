//! A mounted pane owns its subscriptions, verification and tools. Moving it
//! between windows leaves this entry intact. Replacing it drops the whole entry.
use super::{Pane, authentication::Authentication, window_ui::PaneUi};
use crate::app::{command_view::CommandHistoryView, file_transfer::FileTransferView};
use gpui::{Entity, Subscription};
use std::{collections::HashMap, ops::Index};

struct Attached<T> {
    view: Entity<T>,
    _subscription: Subscription,
}

pub(super) struct MountedPane {
    pub pane: Pane,
    _subscription: Subscription,
    pub ui: PaneUi,
    pub authentication: Option<Authentication>,
    files: Option<Attached<FileTransferView>>,
    commands: Option<Attached<CommandHistoryView>>,
    pub diagnostic: Option<&'static str>,
}

impl MountedPane {
    pub fn bind_files(&mut self, view: Entity<FileTransferView>, subscription: Subscription) {
        self.files = Some(Attached {
            view,
            _subscription: subscription,
        });
    }

    pub fn close_files(&mut self) {
        self.files = None;
    }

    pub fn bind_commands(&mut self, view: Entity<CommandHistoryView>, subscription: Subscription) {
        self.commands = Some(Attached {
            view,
            _subscription: subscription,
        });
    }

    pub fn commands(&self) -> Option<&Entity<CommandHistoryView>> {
        self.commands.as_ref().map(|tool| &tool.view)
    }

    pub fn files(&self) -> Option<&Entity<FileTransferView>> {
        self.files.as_ref().map(|tool| &tool.view)
    }
}

#[derive(Default)]
pub(super) struct Panes(HashMap<usize, MountedPane>);

impl Panes {
    pub fn install(&mut self, id: usize, pane: Pane, subscription: Subscription) -> Option<Pane> {
        let entry = MountedPane {
            pane,
            _subscription: subscription,
            ui: PaneUi::default(),
            authentication: None,
            files: None,
            commands: None,
            diagnostic: None,
        };
        self.0.insert(id, entry).map(|old| old.pane)
    }

    pub fn remove(&mut self, id: &usize) -> Option<Pane> {
        self.0.remove(id).map(|entry| entry.pane)
    }

    pub fn mounted(&self, id: usize) -> Option<&MountedPane> {
        self.0.get(&id)
    }

    pub fn mounted_mut(&mut self, id: usize) -> Option<&mut MountedPane> {
        self.0.get_mut(&id)
    }

    pub fn entries_mut(&mut self) -> impl Iterator<Item = &mut MountedPane> {
        self.0.values_mut()
    }

    pub fn files(&self, id: usize) -> Option<&Entity<FileTransferView>> {
        self.mounted(id)?.files()
    }

    pub fn file_views(&self) -> impl Iterator<Item = &Entity<FileTransferView>> {
        self.0.values().filter_map(MountedPane::files)
    }

    pub fn clear_files(&mut self) {
        self.entries_mut().for_each(MountedPane::close_files);
    }

    pub fn get(&self, id: &usize) -> Option<&Pane> {
        self.0.get(id).map(|entry| &entry.pane)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&usize, &Pane)> {
        self.0.iter().map(|(id, entry)| (id, &entry.pane))
    }

    pub fn keys(&self) -> impl Iterator<Item = &usize> {
        self.0.keys()
    }

    pub fn values(&self) -> impl Iterator<Item = &Pane> {
        self.0.values().map(|entry| &entry.pane)
    }

    pub fn contains_key(&self, id: &usize) -> bool {
        self.0.contains_key(id)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Index<&usize> for Panes {
    type Output = Pane;
    fn index(&self, id: &usize) -> &Pane {
        &self.0[id].pane
    }
}
