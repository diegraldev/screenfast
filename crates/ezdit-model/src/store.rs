//! The document store: project, undo history, transactions and change notifications.
//!
//! The store is owned by the UI thread. Render, audio and export read an [`Arc<Project>`]
//! snapshot through [`Store::project_arc`]; they never borrow the store itself.

use crate::ClipId;
use crate::history::History;
use crate::schema::{Clip, Project};
use std::sync::Arc;

/// A pure edit command: mutate the project and return `true` when something changed.
pub type EditCommand = Box<dyn FnOnce(&mut Project) -> bool + Send>;

type Listener = Arc<dyn Fn()>;

/// The document store: project, undo history, transactions and change notifications.
pub struct Store {
    project: Arc<Project>,
    history: History,
    selected_clip: Option<ClipId>,
    listeners: Vec<(u64, Listener)>,
    next_listener: u64,
}

impl Store {
    /// Creates a store around an existing project with empty history.
    #[must_use]
    pub fn new(project: Project) -> Self {
        Self {
            project: Arc::new(project),
            history: History::new(),
            selected_clip: None,
            listeners: Vec::new(),
            next_listener: 1,
        }
    }

    /// Borrows the current project.
    #[must_use]
    pub fn project(&self) -> &Project {
        &self.project
    }

    /// Returns a cheap snapshot other threads may hold.
    #[must_use]
    pub fn project_arc(&self) -> Arc<Project> {
        Arc::clone(&self.project)
    }

    /// Returns the selected clip id, if any.
    #[must_use]
    pub fn selected_clip(&self) -> Option<&ClipId> {
        self.selected_clip.as_ref()
    }

    /// Replaces the selection and notifies listeners.
    pub fn select_clip(&mut self, clip: Option<ClipId>) {
        if self.selected_clip == clip {
            return;
        }
        self.selected_clip = clip;
        self.notify();
    }

    /// Runs one edit command as a single undo entry.
    ///
    /// Returns `true` when the command reported a change. While a transaction is open the edit
    /// joins the transaction instead of pushing its own undo entry.
    pub fn execute(&mut self, label: impl Into<String>, command: EditCommand) -> bool {
        let label = label.into();
        let previous = Arc::clone(&self.project);
        let project = Arc::make_mut(&mut self.project);
        if !command(project) {
            // No-op edit: restore the previous Arc so `Arc::ptr_eq` observers
            // (autosave scheduling, audio refit) see no change and no
            // spurious work is triggered. `make_mut` may have cloned the
            // project only to find nothing changed.
            self.project = previous;
            return false;
        }
        if self.history.in_transaction() {
            // The transaction snapshot already covers every mutation; only notify.
        } else {
            self.history.record(label, previous);
        }
        self.notify();
        true
    }

    /// Starts a transaction. Nested calls only increase the depth.
    ///
    /// Every edit until the matching [`Store::commit_transaction`] collapses into one undo entry;
    /// [`Store::cancel_transaction`] restores the snapshot taken here.
    pub fn begin_transaction(&mut self, label: impl Into<String>) {
        self.history.begin(label, Arc::clone(&self.project));
    }

    /// Commits the outermost transaction as one undo entry.
    pub fn commit_transaction(&mut self) {
        if self.history.commit(&self.project) {
            self.notify();
        }
    }

    /// Cancels the open transaction and restores its starting snapshot.
    pub fn cancel_transaction(&mut self) {
        if let Some(snapshot) = self.history.cancel() {
            self.project = snapshot;
            self.notify();
        }
    }

    /// Returns `true` while a transaction is open.
    #[must_use]
    pub fn in_transaction(&self) -> bool {
        self.history.in_transaction()
    }

    /// Undoes the last entry. Inside a transaction this cancels the gesture instead.
    pub fn undo(&mut self) -> bool {
        let mut project = Arc::clone(&self.project);
        if !self.history.undo(&mut project) {
            return false;
        }
        self.project = project;
        self.notify();
        true
    }

    /// Redoes the last undone entry.
    pub fn redo(&mut self) -> bool {
        let mut project = Arc::clone(&self.project);
        if !self.history.redo(&mut project) {
            return false;
        }
        self.project = project;
        self.notify();
        true
    }

    /// Returns `true` when there is something to undo.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    /// Returns `true` when there is something to redo.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    /// Returns the number of undo entries.
    #[must_use]
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    /// Replaces the document and clears history, selection and any transaction.
    pub fn load_project(&mut self, project: Project) {
        self.project = Arc::new(project);
        self.history.clear();
        self.selected_clip = None;
        self.notify();
    }

    /// Subscribes to document changes. Returns an id for [`Store::unsubscribe`].
    pub fn subscribe(&mut self, listener: impl Fn() + 'static) -> u64 {
        let id = self.next_listener;
        self.next_listener += 1;
        self.listeners.push((id, Arc::new(listener)));
        id
    }

    /// Removes a listener registered with [`Store::subscribe`].
    pub fn unsubscribe(&mut self, id: u64) {
        self.listeners.retain(|(listener_id, _)| *listener_id != id);
    }

    /// Iterates every clip on every track.
    pub fn clips(&self) -> impl Iterator<Item = &Clip> {
        self.project.clips()
    }

    fn notify(&self) {
        for (_, listener) in &self.listeners {
            listener();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProjectId;
    use crate::history::HISTORY_LIMIT;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn store() -> Store {
        Store::new(Project::blank(ProjectId::from("p"), "Untitled"))
    }

    fn rename(name: &'static str) -> EditCommand {
        Box::new(move |project| {
            if project.name == name {
                return false;
            }
            project.name = name.to_owned();
            true
        })
    }

    #[test]
    fn one_edit_is_one_undo_entry() {
        let mut store = store();
        assert!(store.execute("Rename", rename("A")));
        assert!(store.execute("Rename", rename("B")));
        assert_eq!(store.history_len(), 2);
        assert!(store.undo());
        assert_eq!(store.project().name, "A");
        assert!(store.redo());
        assert_eq!(store.project().name, "B");
    }

    #[test]
    fn unchanged_command_is_not_recorded() {
        let mut store = store();
        assert!(!store.execute("Noop", rename("Untitled")));
        assert_eq!(store.history_len(), 0);
    }

    #[test]
    fn noop_restores_the_previous_arc() {
        // Holding an external snapshot forces `Arc::make_mut` to clone on the
        // next edit; a no-op must still restore the original Arc so
        // `ptr_eq` observers (autosave, audio) see no change.
        let mut store = store();
        let snapshot = store.project_arc();
        assert!(!store.execute("Noop", rename("Untitled")));
        assert!(Arc::ptr_eq(&snapshot, &store.project_arc()));
        // And a mutating command that reports no change after touching the
        // document restores the snapshot too.
        assert!(!store.execute(
            "TouchNoop",
            Box::new(|project| {
                project.name = "Untitled".to_owned();
                false
            })
        ));
        assert!(Arc::ptr_eq(&snapshot, &store.project_arc()));
        assert_eq!(store.history_len(), 0);
    }

    #[test]
    fn transactions_collapse_edits() {
        let mut store = store();
        store.begin_transaction("Drag");
        assert!(store.execute("Move", rename("A")));
        assert!(store.execute("Move", rename("B")));
        assert_eq!(store.history_len(), 0);
        store.commit_transaction();
        assert_eq!(store.history_len(), 1);
        assert!(store.undo());
        assert_eq!(store.project().name, "Untitled");
    }

    #[test]
    fn cancel_restores_the_snapshot() {
        let mut store = store();
        store.begin_transaction("Drag");
        store.execute("Move", rename("A"));
        store.cancel_transaction();
        assert_eq!(store.project().name, "Untitled");
        assert_eq!(store.history_len(), 0);
    }

    #[test]
    fn undo_during_transaction_cancels_it() {
        let mut store = store();
        store.begin_transaction("Drag");
        store.execute("Move", rename("A"));
        assert!(store.undo());
        assert_eq!(store.project().name, "Untitled");
        assert!(!store.in_transaction());
        assert!(!store.can_undo());
    }

    #[test]
    fn history_is_capped() {
        let mut store = store();
        for index in 0..(HISTORY_LIMIT + 5) {
            let name = format!("Name {index}");
            store.execute(
                "Rename",
                Box::new(move |project| {
                    project.name = name.clone();
                    true
                }),
            );
        }
        assert_eq!(store.history_len(), HISTORY_LIMIT);
    }

    #[test]
    fn listeners_are_notified_and_removable() {
        let mut store = store();
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        let id = store.subscribe(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        store.execute("Rename", rename("A"));
        assert_eq!(count.load(Ordering::Relaxed), 1);
        store.unsubscribe(id);
        store.execute("Rename", rename("B"));
        assert_eq!(count.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn load_project_resets_history_and_selection() {
        let mut store = store();
        store.execute("Rename", rename("A"));
        store.select_clip(Some(ClipId::from("c")));
        store.load_project(Project::blank(ProjectId::from("q"), "Fresh"));
        assert_eq!(store.project().name, "Fresh");
        assert_eq!(store.history_len(), 0);
        assert!(store.selected_clip().is_none());
        assert!(!store.can_undo());
        assert!(!store.can_redo());
    }

    #[test]
    fn snapshots_are_shared_with_readers() {
        let mut store = store();
        let snapshot = store.project_arc();
        store.execute("Rename", rename("A"));
        assert_eq!(snapshot.name, "Untitled");
        assert!(!Arc::ptr_eq(&snapshot, &store.project_arc()));
    }
}
