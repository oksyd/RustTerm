//! File managers receive URIs and never signal when the destination copy is done.
//! Keep every published source alive across pane closure until explicit cleanup or exit.
use gpui::{App, Global, Task};
use rustterm::config::Uuid;
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

struct Batch {
    directory: Arc<TempDir>,
    bytes: u64,
    ownership: CancellationToken,
}

#[derive(Default)]
pub(in crate::app) struct Staging {
    batches: HashMap<Uuid, Batch>,
    #[cfg(all(test, target_os = "linux"))]
    test_clipboard: Option<Vec<PathBuf>>,
    bytes: u64,
}

impl Global for Staging {}

impl Staging {
    pub(super) fn retain(
        directory: Arc<TempDir>,
        bytes: u64,
        ownership: CancellationToken,
        cx: &mut App,
    ) {
        let staging = cx.default_global::<Self>();
        staging.batches.insert(
            Uuid::new_v4(),
            Batch {
                directory,
                bytes,
                ownership,
            },
        );
        staging.bytes += bytes;
    }

    pub(in crate::app) fn usage(cx: &App) -> Option<u64> {
        let staging = cx.try_global::<Self>()?;
        (!staging.batches.is_empty()).then_some(staging.bytes)
    }

    pub(in crate::app) fn review(cx: &App) -> Option<Review> {
        let total = Self::usage(cx)?;
        let mut review = Review {
            total,
            removable: 0,
            ids: Vec::new(),
        };
        for (&id, batch) in &cx.global::<Self>().batches {
            if batch.ownership.is_cancelled() {
                review.ids.push(id);
                review.removable += batch.bytes;
            }
        }
        Some(review)
    }
}

pub(in crate::app) struct Review {
    pub total: u64,
    pub removable: u64,
    ids: Vec<Uuid>,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::app) enum Cleanup {
    Stale,
    Complete,
    OnClipboard,
    Failed,
}

impl Review {
    pub fn can_clean(&self) -> bool {
        !self.ids.is_empty()
    }

    // Consent covers only the already retired batches shown in this prompt.
    // Another window can have cleaned them while the prompt was open.
    pub fn clean(self, cx: &mut App) -> Task<Cleanup> {
        let staging = cx.global_mut::<Staging>();
        let approved = self
            .ids
            .into_iter()
            .filter_map(|id| {
                let batch = staging.batches.remove(&id)?;
                staging.bytes -= batch.bytes;
                Some(batch)
            })
            .collect::<Vec<_>>();
        if approved.is_empty() {
            return Task::ready(Cleanup::Stale);
        }
        // A clipboard manager can re-offer a former URI after we lose ownership.
        // Only query file formats, and do not touch the host clipboard in UI tests.
        #[cfg(all(target_os = "linux", test))]
        let snapshot = staging.test_clipboard.clone();
        #[cfg(all(target_os = "linux", not(test)))]
        let snapshot: Option<Vec<PathBuf>> = None;
        let task = cx.background_executor().spawn(async move {
            #[cfg(target_os = "linux")]
            let Ok(paths) = snapshot
                .map(Ok)
                .unwrap_or_else(super::file_clipboard::current_file_paths)
            else {
                return (Cleanup::Failed, approved);
            };
            #[cfg(not(target_os = "linux"))]
            let paths: Vec<PathBuf> = Vec::new();
            remove_unreferenced(approved, &paths)
        });
        cx.spawn(async move |cx| {
            let (result, remaining) = task.await;
            if remaining.is_empty() {
                return result;
            }
            cx.update(|cx| {
                for batch in remaining {
                    Staging::retain(batch.directory, batch.bytes, batch.ownership, cx);
                }
            });
            result
        })
    }
}

fn remove_unreferenced(batches: Vec<Batch>, paths: &[PathBuf]) -> (Cleanup, Vec<Batch>) {
    let mut result = Cleanup::Complete;
    let mut kept = Vec::new();
    for batch in batches {
        if paths
            .iter()
            .any(|path| path.starts_with(batch.directory.path()))
        {
            if result == Cleanup::Complete {
                result = Cleanup::OnClipboard;
            }
            kept.push(batch);
        } else if let Some(busy) = batch.remove() {
            result = Cleanup::Failed;
            kept.push(busy);
        }
    }
    (result, kept)
}

impl Batch {
    fn remove(self) -> Option<Self> {
        // The native clipboard worker can still be finishing a request.
        let mut dir = match Arc::try_unwrap(self.directory) {
            Ok(dir) => dir,
            Err(directory) => return Some(Self { directory, ..self }),
        };
        match std::fs::remove_dir_all(dir.path()) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                return Some(Self {
                    directory: Arc::new(dir),
                    ..self
                });
            }
        }
        dir.disable_cleanup(true);
        None
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use rustterm::i18n::{messages as key, tr};

    fn stage(text: &str, owner: &CancellationToken, cx: &mut App) -> PathBuf {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("example.txt");
        std::fs::write(&file, text).unwrap();
        Staging::retain(Arc::new(dir), text.len() as u64, owner.clone(), cx);
        file
    }

    fn review(cx: &mut gpui::VisualTestContext) -> (String, String) {
        cx.run_until_parked();
        let status = cx
            .debug_bounds("background-transfers")
            .expect("staged files remain accessible without an RDP tab");
        cx.simulate_click(status.center(), Default::default());
        cx.run_until_parked();
        cx.cx.pending_prompt().expect("review temporary files")
    }

    #[gpui::test]
    fn cancelling_storage_review_keeps_the_search_selection(app: &mut gpui::TestAppContext) {
        let (_dir, _ws, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        cx.update(|window, cx| {
            window.activate_window();
            let old = CancellationToken::new();
            stage("file", &old, cx);
            old.cancel();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-shift-f");
        cx.simulate_input("error X");
        cx.simulate_keystrokes("shift-left");
        let search = cx.update(|window, cx| window.focused(cx).unwrap());
        review(cx);
        cx.cx.simulate_prompt_answer(tr(key::COMMON_CANCEL));
        cx.run_until_parked();
        assert!(cx.update(|window, _| search.is_focused(window)));
        cx.simulate_input("42");
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        let text = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(text.as_deref(), Some("error 42"));
    }

    #[gpui::test]
    fn storage_review_waits_for_search_paste(app: &mut gpui::TestAppContext) {
        let (_dir, _ws, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        cx.update(|window, cx| {
            window.activate_window();
            stage("file", &CancellationToken::new(), cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-shift-f");
        cx.simulate_input("error ");
        let paste =
            cx.update(|_, cx| crate::app::clipboard::SelectionBuffer::Clipboard.request(cx));
        cx.simulate_keystrokes("ctrl-v");
        let badge = cx.debug_bounds("background-transfers").unwrap().center();
        cx.simulate_click(badge, Default::default());
        cx.run_until_parked();
        assert!(cx.cx.pending_prompt().is_none());
        cx.update(|_, cx| paste.publish("42".into(), cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        let text = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(text.as_deref(), Some("error 42"));
        assert_eq!(review(cx).1, tr(key::RDP_STAGED_CURRENT));
        cx.cx.simulate_prompt_answer(tr(key::COMMON_OK));
    }

    #[gpui::test]
    fn clipboard_storage_can_be_reviewed_after_closing_the_desktop(app: &mut gpui::TestAppContext) {
        let (_dir, _ws, ref mut cx) =
            crate::app::workspace::test_support::workspace(app, Default::default());
        cx.run_until_parked();
        let old = CancellationToken::new();
        let current = CancellationToken::new();
        let (a, b) = cx.update(|window, cx| {
            window.activate_window();
            cx.default_global::<Staging>().test_clipboard = Some(Vec::new());
            let a = stage("first", &old, cx);
            old.cancel();
            (a, stage("second", &current, cx))
        });
        let (title, detail) = review(cx);
        assert!(title.contains("11 B"));
        assert!(detail.contains("5 B"));
        cx.cx.simulate_prompt_answer(tr(key::COMMON_CANCEL));
        cx.run_until_parked();
        assert!(a.exists() && b.exists());

        review(cx);
        // The user copies something else while the confirmation dialog is open.
        current.cancel();
        let c = cx.update(|_, cx| stage("third", &CancellationToken::new(), cx));
        cx.cx.simulate_prompt_answer(tr(key::RDP_STAGED_CLEAN));
        cx.run_until_parked();
        assert!(!a.exists());
        assert!(b.exists() && c.exists());
        let (_, detail) = review(cx);
        assert!(detail.contains("6 B"));
        cx.cx.simulate_prompt_answer(tr(key::RDP_STAGED_CLEAN));
        cx.run_until_parked();
        assert!(!b.exists() && c.exists());
        assert_eq!(review(cx).1, tr(key::RDP_STAGED_CURRENT));
        cx.cx
            .simulate_prompt_answer(gpui::PromptButton::from(tr(key::COMMON_OK)).label());
        cx.run_until_parked();
        assert!(c.exists());
    }

    #[gpui::test]
    async fn clipboard_cleanup_can_retry_a_busy_source_and_never_double_counts_it(
        app: &mut gpui::TestAppContext,
    ) {
        let directory = Arc::new(tempfile::tempdir().unwrap());
        let path = directory.path().to_owned();
        let old = CancellationToken::new();
        old.cancel();
        let (first, other) = app.update(|cx| {
            cx.default_global::<Staging>().test_clipboard = Some(Vec::new());
            Staging::retain(directory.clone(), 0, old, cx);
            (Staging::review(cx).unwrap(), Staging::review(cx).unwrap())
        });
        assert!(first.can_clean());
        assert_eq!(app.update(|cx| first.clean(cx)).await, Cleanup::Failed);
        drop(directory);
        assert_eq!(app.update(|cx| other.clean(cx)).await, Cleanup::Stale);
        assert!(path.exists());
        let retry = app.update(|cx| Staging::review(cx).unwrap());
        assert_eq!(app.update(|cx| retry.clean(cx)).await, Cleanup::Complete);
        assert!(!path.exists());
        assert_eq!(app.update(|cx| Staging::usage(cx)), None);
    }
    #[gpui::test]
    async fn cleanup_keeps_a_file_reselected_from_clipboard_history(
        app: &mut gpui::TestAppContext,
    ) {
        let old = CancellationToken::new();
        old.cancel();
        let (first, second, task) = app.update(|cx| {
            let first = stage("restored", &old, cx);
            let second = stage("retired", &old, cx);
            let review = Staging::review(cx).unwrap();
            cx.global_mut::<Staging>().test_clipboard = Some(vec![first.clone()]);
            (first, second, review.clean(cx))
        });
        assert_eq!(task.await, Cleanup::OnClipboard);
        assert!(first.exists(), "the active URI must stay valid");
        assert!(!second.exists());
        assert_eq!(app.update(|cx| Staging::usage(cx)), Some(8));
    }
}
