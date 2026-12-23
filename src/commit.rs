//! Save a session while other programs save to the same repository.

use std::{
    fs::{File, TryLockError},
    future::ready,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

use futures_util::TryStreamExt;
use icechunk::{
    Repository, Store, conflicts::detector::ConflictDetector, repository::VersionInfo,
    session::SessionErrorKind,
};
use tokio::sync::{Mutex, MutexGuard, oneshot};

use crate::{Result, SnapshotId};

// Every failed try means that another writer saved, so this only stops a
// writer that keeps losing.
pub(crate) const TRIES: usize = 100;

const LOCK: &str = "grid62.lock";

/// Commit only if nothing was saved since the session was opened.
pub(crate) async fn commit_alone(
    folder: Option<&Path>,
    store: &Store,
    message: &str,
) -> Result<SnapshotId> {
    commit(folder, store, message, None).await
}

/// Commit on top of other changes, unless they touch the same chunks or metadata.
pub(crate) async fn commit_merged(
    repository: &Repository,
    store: &Store,
    message: &str,
) -> Result<SnapshotId> {
    let folder = folder(repository);
    commit(folder.as_deref(), store, message, Some(repository)).await
}

async fn commit(
    folder: Option<&Path>,
    store: &Store,
    message: &str,
    merge: Option<&Repository>,
) -> Result<SnapshotId> {
    let mut session = store.session().write_owned().await;
    if !session.has_uncommitted_changes() {
        return Ok(session.snapshot_id().clone());
    }
    let base = session.snapshot_id().clone();
    let mut turn = match folder {
        Some(folder) => Some(turn(folder).await?),
        None => None,
    };
    let mut tries = 1;
    loop {
        let message = message.to_owned();
        // Dropping a commit does not stop a file write that has begun. A task
        // keeps the folder locked until that write is done.
        let task = tokio::spawn(async move {
            let result = session.commit(message).execute().await;
            (result, session, turn)
        });
        let result;
        (result, session, turn) = task.await.expect("the commit does not panic");
        let conflict = match result {
            Ok(id) => return Ok(id),
            Err(e) => e,
        };
        let moved = matches!(conflict.kind, SessionErrorKind::Conflict { .. });
        let Some(repository) = merge.filter(|_| moved && tries < TRIES) else {
            return Err(conflict.into());
        };
        session.rebase(&ConflictDetector).await?;
        // After a reset of the branch, the staged chunks can hold edits that
        // are no longer part of its history.
        let tip = VersionInfo::SnapshotId(session.snapshot_id().clone());
        let history = std::pin::pin!(repository.ancestry(&tip).await?);
        if !history
            .try_any(|snapshot| ready(snapshot.id == base))
            .await?
        {
            return Err(conflict.into());
        }
        tries += 1;
    }
}

// Object stores replace the newest version only if it is still the one that was
// checked. In a local folder Icechunk checks and replaces it in two steps.
pub(crate) fn folder(repository: &Repository) -> Option<PathBuf> {
    let info = repository.storage().storage_info();
    let (_, path) = info.fields.into_iter().find(|(name, _)| *name == "path")?;
    (info.backend_type == "local filesystem").then(|| path.into())
}

/// The right to save to a folder, until it is dropped or the program ends.
struct Turn {
    _task: MutexGuard<'static, ()>,
    _program: File,
}

async fn turn(folder: &Path) -> io::Result<Turn> {
    // One task at a time waits for other programs.
    static TASKS: Mutex<()> = Mutex::const_new(());
    let task = TASKS.lock().await;
    let path = folder.join(LOCK);
    // Network drives lock only writable files. Another user's file may be
    // readable only, which is enough on a local disk.
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .or_else(|e| File::open(&path).map_err(|_| e))?;
    let file = match file.try_lock() {
        Ok(()) => file,
        Err(TryLockError::WouldBlock) => {
            // The program that holds the lock may need all of tokio's blocking
            // threads, and a program can exit while this one still waits.
            let (sender, receiver) = oneshot::channel();
            std::thread::spawn(move || sender.send(file.lock().map(|()| file)));
            receiver.await.expect("the thread sends its result")?
        }
        // Some network drives have no locks. Saving there works as before.
        Err(TryLockError::Error(e)) if e.kind() == ErrorKind::Unsupported => file,
        Err(TryLockError::Error(e)) => return Err(e),
    };
    Ok(Turn {
        _task: task,
        _program: file,
    })
}
