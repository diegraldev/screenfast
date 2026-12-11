//! Debounced project autosave: 600 ms window, newest snapshot only, serialised writes.
//!
//! One background worker owns the disk. [`Autosave::schedule`] replaces any older pending snapshot
//! and resets the debounce window; while a write is in flight a newer snapshot simply waits for
//! the worker, so an older save can never overwrite a newer document.

use crate::{SaveStatus, StorageError};
use ezdit_model::Project;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Default debounce window from the reference implementation.
pub const AUTOSAVE_DELAY: Duration = Duration::from_millis(600);

type SaveFn = Box<dyn Fn(&Project) -> Result<(), StorageError> + Send + 'static>;

enum Command {
    Schedule(Arc<Project>),
    Flush(Sender<Result<(), StorageError>>),
    Cancel,
    Stop,
}

/// Debounced autosave with serialised, newest-only writes.
///
/// The worker thread never touches UI state: status is published through [`Autosave::status`] and
/// failures stay readable (`SaveStatus::Error` holds the one-sentence message).
pub struct Autosave {
    sender: Sender<Command>,
    status: Arc<Mutex<SaveStatus>>,
    pending: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Autosave {
    /// Starts autosave with an explicit debounce window.
    pub fn new(
        save: impl Fn(&Project) -> Result<(), StorageError> + Send + 'static,
        delay: Duration,
    ) -> Result<Self, StorageError> {
        let status = Arc::new(Mutex::new(SaveStatus::Idle));
        let pending = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::channel();

        let worker_status = Arc::clone(&status);
        let worker_pending = Arc::clone(&pending);
        let save: SaveFn = Box::new(save);
        let worker = thread::Builder::new()
            .name("ezdit-autosave".to_owned())
            .spawn(move || run_worker(save, delay, &worker_status, &worker_pending, &receiver))
            .map_err(|error| StorageError::Io {
                path: "autosave".to_owned(),
                message: error.to_string(),
            })?;

        Ok(Self {
            sender,
            status,
            pending,
            worker: Some(worker),
        })
    }

    /// Starts autosave with the 600 ms reference debounce.
    pub fn with_default_delay(
        save: impl Fn(&Project) -> Result<(), StorageError> + Send + 'static,
    ) -> Result<Self, StorageError> {
        Self::new(save, AUTOSAVE_DELAY)
    }

    /// Queues a snapshot, replacing any older pending one and restarting the debounce window.
    ///
    /// Takes the store's `Arc<Project>` snapshot directly: cloning the Arc is
    /// O(1), so a 60 Hz slider drag never deep-clones the whole project on
    /// the UI thread just to hand it to the autosave worker. The worker
    /// derefs the Arc when serialising.
    pub fn schedule(&self, project: Arc<Project>) {
        self.pending.store(true, Ordering::SeqCst);
        if self.sender.send(Command::Schedule(project)).is_err() {
            self.pending.store(false, Ordering::SeqCst);
            self.set_status(SaveStatus::Error(
                "Autosave stopped; save this project manually.".to_owned(),
            ));
        }
    }

    /// Drops the pending snapshot without writing it; a write already in flight finishes.
    pub fn cancel(&self) {
        self.pending.store(false, Ordering::SeqCst);
        if self.sender.send(Command::Cancel).is_err() {
            self.set_status(SaveStatus::Error(
                "Autosave stopped; save this project manually.".to_owned(),
            ));
        }
    }

    /// Cancels the debounce window and writes the newest snapshot now.
    ///
    /// Waits for any write already in flight, so the returned status describes the newest
    /// snapshot. Errors are also published through [`Autosave::status`].
    pub fn flush(&self) -> Result<(), StorageError> {
        let (reply, answer) = mpsc::channel();
        self.sender
            .send(Command::Flush(reply))
            .map_err(|_| StorageError::Io {
                path: "autosave".to_owned(),
                message: "the autosave worker stopped".to_owned(),
            })?;
        answer.recv().map_err(|_| StorageError::Io {
            path: "autosave".to_owned(),
            message: "the autosave worker stopped".to_owned(),
        })?
    }

    /// Returns the current save status.
    #[must_use]
    pub fn status(&self) -> SaveStatus {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Returns `true` while a snapshot is waiting for its debounce window or a write.
    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }

    fn set_status(&self, status: SaveStatus) {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = status;
    }
}

impl Drop for Autosave {
    fn drop(&mut self) {
        let _ = self.sender.send(Command::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn set_shared_status(status: &Mutex<SaveStatus>, next: SaveStatus) {
    *status.lock().unwrap_or_else(PoisonError::into_inner) = next;
}

fn save_pending(
    pending: &mut Option<Arc<Project>>,
    save: &SaveFn,
    status: &Mutex<SaveStatus>,
    pending_flag: &AtomicBool,
) -> Result<(), StorageError> {
    let Some(project) = pending.take() else {
        pending_flag.store(false, Ordering::SeqCst);
        return Ok(());
    };
    pending_flag.store(false, Ordering::SeqCst);
    set_shared_status(status, SaveStatus::Saving);

    let outcome = catch_unwind(AssertUnwindSafe(|| save(&project))).unwrap_or_else(|_| {
        Err(StorageError::Io {
            path: project.id.to_string(),
            message: "the save callback panicked".to_owned(),
        })
    });

    match outcome {
        Ok(()) => {
            set_shared_status(status, SaveStatus::Saved);
            Ok(())
        }
        Err(error) => {
            set_shared_status(status, SaveStatus::Error(error.to_string()));
            Err(error)
        }
    }
}

fn run_worker(
    save: SaveFn,
    delay: Duration,
    status: &Mutex<SaveStatus>,
    pending_flag: &AtomicBool,
    receiver: &Receiver<Command>,
) {
    let mut pending: Option<Arc<Project>> = None;

    loop {
        if pending.is_some() {
            loop {
                match receiver.recv_timeout(delay) {
                    Ok(Command::Schedule(project)) => pending = Some(project),
                    Ok(Command::Flush(reply)) => {
                        let result = save_pending(&mut pending, &save, status, pending_flag);
                        let _ = reply.send(result);
                        break;
                    }
                    Ok(Command::Cancel) => {
                        pending = None;
                        pending_flag.store(false, Ordering::SeqCst);
                        break;
                    }
                    Ok(Command::Stop) => return,
                    Err(RecvTimeoutError::Timeout) => {
                        let _ = save_pending(&mut pending, &save, status, pending_flag);
                        break;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            continue;
        }

        match receiver.recv() {
            Ok(Command::Schedule(project)) => {
                pending = Some(project);
                pending_flag.store(true, Ordering::SeqCst);
            }
            Ok(Command::Flush(reply)) => {
                pending_flag.store(false, Ordering::SeqCst);
                let _ = reply.send(Ok(()));
            }
            Ok(Command::Cancel) => {}
            Ok(Command::Stop) | Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_core::ProjectId;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::Instant;

    fn project(name: &str) -> Project {
        Project::blank(ProjectId::from("p1"), name)
    }

    #[test]
    fn debounce_collapses_a_burst_into_the_newest_snapshot() {
        let saved = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&saved);
        let _autosave = Autosave::new(
            move |project| {
                sink.lock().expect("sink").push(project.name.clone());
                Ok(())
            },
            Duration::from_millis(30),
        )
        .expect("autosave");

        _autosave.schedule(Arc::new(project("one")));
        _autosave.schedule(Arc::new(project("two")));
        _autosave.schedule(Arc::new(project("three")));
        thread::sleep(Duration::from_millis(160));

        let names = saved.lock().expect("saved").clone();
        assert_eq!(names, vec!["three".to_owned()]);
        assert_eq!(_autosave.status(), SaveStatus::Saved);
        assert!(!_autosave.is_pending());
    }

    #[test]
    fn writes_are_serialised_and_ordered() {
        let saved = Arc::new(Mutex::new(Vec::<String>::new()));
        let in_write = Arc::new(AtomicBool::new(false));
        let overlap = Arc::new(AtomicBool::new(false));
        let (started_tx, started_rx) = mpsc::channel::<String>();
        let (done_tx, done_rx) = mpsc::channel::<String>();

        let sink = Arc::clone(&saved);
        let flag = Arc::clone(&in_write);
        let raced = Arc::clone(&overlap);
        let _autosave = Autosave::new(
            move |project| {
                if flag.swap(true, Ordering::SeqCst) {
                    raced.store(true, Ordering::SeqCst);
                }
                let _ = started_tx.send(project.name.clone());
                thread::sleep(Duration::from_millis(40));
                sink.lock().expect("sink").push(project.name.clone());
                flag.store(false, Ordering::SeqCst);
                let _ = done_tx.send(project.name.clone());
                Ok(())
            },
            Duration::from_millis(10),
        )
        .expect("autosave");

        // Queue the second snapshot only once the first write is actually running. A fixed sleep
        // is inherently racy: it can land inside the debounce window (both snapshots coalesce into
        // "second") or expire before the worker thread is scheduled (only "first" is written).
        _autosave.schedule(Arc::new(project("first")));
        let first_started = started_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the first write starts");
        assert_eq!(first_started, "first");

        _autosave.schedule(Arc::new(project("second")));
        let first_done = done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the first write finishes");
        assert_eq!(first_done, "first");
        let second_started = started_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the second write starts");
        assert_eq!(second_started, "second");
        let second_done = done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the second write finishes");
        assert_eq!(second_done, "second");

        let names = saved.lock().expect("saved").clone();
        assert_eq!(names, vec!["first".to_owned(), "second".to_owned()]);
        assert!(!overlap.load(Ordering::SeqCst), "writes must not overlap");
    }

    #[test]
    fn flush_writes_immediately_without_waiting_for_the_window() {
        let saved = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&saved);
        let autosave = Autosave::new(
            move |_project| {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            Duration::from_secs(60),
        )
        .expect("autosave");

        let started = Instant::now();
        autosave.schedule(Arc::new(project("now")));
        autosave.flush().expect("flush");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(saved.load(Ordering::SeqCst), 1);
        assert_eq!(autosave.status(), SaveStatus::Saved);
    }

    #[test]
    fn flush_with_nothing_pending_is_a_no_op() {
        let autosave =
            Autosave::new(|_project| Ok(()), Duration::from_millis(10)).expect("autosave");
        autosave.flush().expect("flush");
        assert_eq!(autosave.status(), SaveStatus::Idle);
    }

    #[test]
    fn a_failed_write_reports_a_readable_error() {
        let autosave = Autosave::new(
            |_project| {
                Err(StorageError::InvalidProject {
                    message: "the disk went away".to_owned(),
                })
            },
            Duration::from_millis(10),
        )
        .expect("autosave");

        autosave.schedule(Arc::new(project("doomed")));
        assert!(autosave.flush().is_err());
        let SaveStatus::Error(message) = autosave.status() else {
            panic!("expected an error status");
        };
        assert!(message.contains("the disk went away"));
    }

    #[test]
    fn cancel_discards_the_pending_snapshot_but_keeps_working() {
        let saved = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&saved);
        let autosave = Autosave::new(
            move |project| {
                sink.lock().expect("sink").push(project.name.clone());
                Ok(())
            },
            Duration::from_millis(150),
        )
        .expect("autosave");

        autosave.schedule(Arc::new(project("discarded")));
        autosave.cancel();
        thread::sleep(Duration::from_millis(220));
        assert!(saved.lock().expect("saved").is_empty());
        assert!(!autosave.is_pending());

        autosave.schedule(Arc::new(project("kept")));
        autosave.flush().expect("flush");
        assert_eq!(
            saved.lock().expect("saved").clone(),
            vec!["kept".to_owned()]
        );
    }

    #[test]
    fn dropping_discards_a_pending_snapshot_without_writing() {
        let saved = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&saved);
        {
            let autosave = Autosave::new(
                move |_project| {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
                Duration::from_secs(60),
            )
            .expect("autosave");
            autosave.schedule(Arc::new(project("unsaved")));
        }
        assert_eq!(saved.load(Ordering::SeqCst), 0);
    }
}
