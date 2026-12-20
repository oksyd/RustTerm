//! One decision per collision, shared only by transfers submitted together.
use super::{SftpError, SftpTransferState, TransferState, set_progress};
use crate::i18n::messages as key;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SftpConflictPolicy {
    #[default]
    Rename,
    Skip,
    Overwrite,
    Ask(ConflictBatch),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SftpConflictKind {
    File,
    Directory,
    Incompatible,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SftpDecision {
    KeepBoth,
    Skip,
    Replace,
    Merge,
}

impl SftpConflictKind {
    pub(super) fn classify(directory: bool, target_dir: bool, target_file: bool) -> Self {
        match (directory, target_dir, target_file) {
            (true, true, _) => Self::Directory,
            (false, _, true) => Self::File,
            _ => Self::Incompatible,
        }
    }

    fn allows(self, decision: SftpDecision) -> bool {
        match decision {
            SftpDecision::KeepBoth | SftpDecision::Skip => true,
            SftpDecision::Replace => self == Self::File,
            SftpDecision::Merge => self == Self::Directory,
        }
    }
}

type Reply = oneshot::Sender<(SftpDecision, bool)>;

#[derive(Debug)]
pub struct ConflictItem {
    pub path: Arc<str>,
    pub size: Option<u64>,
    pub modified: Option<u64>,
}

pub(super) struct Collision {
    pub kind: SftpConflictKind,
    pub incoming: ConflictItem,
    pub existing: ConflictItem,
}

#[derive(Clone, Debug)]
pub struct SftpConflict {
    pub incoming: Arc<ConflictItem>,
    pub existing: Arc<ConflictItem>,
    pub kind: SftpConflictKind,
    reply: Arc<Mutex<Option<Reply>>>,
}

impl PartialEq for SftpConflict {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.reply, &other.reply)
    }
}
impl Eq for SftpConflict {}

impl SftpConflict {
    pub fn is_pending(&self) -> bool {
        self.reply
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|reply| !reply.is_closed())
    }

    /// A late click can only answer its original, still pending question.
    pub fn answer(&self, decision: SftpDecision, apply_to_batch: bool) -> bool {
        self.kind.allows(decision)
            && self
                .reply
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .is_some_and(|reply| reply.send((decision, apply_to_batch)).is_ok())
    }
}

#[derive(Clone, Debug, Default)]
pub struct ConflictBatch(Arc<tokio::sync::Mutex<HashMap<SftpConflictKind, SftpDecision>>>);

impl PartialEq for ConflictBatch {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for ConflictBatch {}

impl SftpConflictPolicy {
    pub fn ask() -> Self {
        Self::Ask(ConflictBatch::default())
    }

    pub(super) async fn resolve(
        &self,
        collision: Collision,
        state: &TransferState,
    ) -> Result<SftpDecision, SftpError> {
        use SftpDecision::*;
        let kind = collision.kind;
        match self {
            Self::Rename => Ok(KeepBoth),
            Self::Ask(batch) => tokio::select! {
                biased;
                _ = state.cancel.cancelled() => Err(SftpError::Cancelled),
                result = batch.ask(collision, state) => result,
            },
            _ if kind == SftpConflictKind::Directory => Ok(Merge),
            Self::Skip => Ok(Skip),
            Self::Overwrite if kind == SftpConflictKind::File => Ok(Replace),
            Self::Overwrite => Err(SftpError::Remote(
                crate::i18n::tr(
                    key::SFTP_OVERWRITE_CANNOT_REPLACE_FOLDERS_SYMBOLIC_LINKS_OR_SPECIAL_FILES,
                )
                .into(),
            )),
        }
    }
}

impl ConflictBatch {
    async fn ask(
        &self,
        collision: Collision,
        state: &TransferState,
    ) -> Result<SftpDecision, SftpError> {
        // Only collisions wait for a user decision. File I/O and other batches
        // run independently. Merging a directory cannot authorize replacement.
        let mut saved = self.0.lock().await;
        let kind = collision.kind;
        if let Some(&choice) = saved.get(&kind) {
            return Ok(choice);
        }
        let (reply, answer) = oneshot::channel();
        let conflict = SftpConflict {
            incoming: Arc::new(collision.incoming),
            existing: Arc::new(collision.existing),
            kind,
            reply: Arc::new(Mutex::new(Some(reply))),
        };
        set_progress(
            state,
            None,
            None,
            Some(SftpTransferState::Conflict(conflict)),
        );
        let (choice, apply) = answer.await.map_err(|_| SftpError::Cancelled)?;
        set_progress(state, None, None, Some(SftpTransferState::Running));
        if !kind.allows(choice) {
            return Err(SftpError::Cancelled);
        }
        if apply {
            saved.insert(kind, choice);
        }
        Ok(choice)
    }
}
