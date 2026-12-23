//! Save a session while other programs save to the same repository.

use std::{
    fs::{File, TryLockError},
    future::ready,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    pin::pin,
};

use futures_util::{
    TryStreamExt,
    future::{Either, select},
};
use icechunk::{
    Repository, Store,
    conflicts::detector::ConflictDetector,
    repository::VersionInfo,
    session::{Session, SessionErrorKind},
};
use tokio::sync::{Mutex, MutexGuard, OwnedRwLockWriteGuard, oneshot};

use crate::{Error, Result, SnapshotId};

// Every failed try means that another writer saved, so this only stops a
// writer that keeps losing.
pub(crate) const TRIES: usize = 1000;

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
    let mut tries = 1;
    loop {
        let result;
        (result, session) = commit_once(folder, session, message).await;
        let conflict = match result {
            Err(Error::Session(e)) => e,
            result => return result,
        };
        let tip = match &conflict.kind {
            SessionErrorKind::Conflict { actual_parent, .. } => actual_parent.clone(),
            _ => None,
        };
        let (Some(repository), Some(tip), true) = (merge, tip, tries < TRIES) else {
            return Err(conflict.into());
        };
        // After a reset of the branch, the staged chunks can hold edits that
        // are no longer part of its history. Move a copy, so that a refused or
        // dropped commit leaves the session on the version it was made from.
        let base = session.snapshot_id();
        if !follows(repository, &tip, base).await? {
            return Err(conflict.into());
        }
        let mut moved = session.clone();
        moved.rebase(&ConflictDetector).await?;
        if *moved.snapshot_id() != tip && !follows(repository, moved.snapshot_id(), base).await? {
            return Err(conflict.into());
        }
        *session = moved;
        tries += 1;
    }
}

async fn follows(repository: &Repository, tip: &SnapshotId, base: &SnapshotId) -> Result<bool> {
    let tip = VersionInfo::SnapshotId(tip.clone());
    let history = pin!(repository.ancestry(&tip).await?);
    Ok(history.try_any(|s| ready(s.id == *base)).await?)
}

type Guard = OwnedRwLockWriteGuard<Session>;

// A task of its own holds the folder's lock. It always runs on, while the
// caller may stop polling its save and wait for another one. Dropping a commit
// does not stop a file write that has begun, so the task also finishes that.
async fn commit_once(
    folder: Option<&Path>,
    mut session: Guard,
    message: &str,
) -> (Result<SnapshotId>, Guard) {
    let folder = folder.map(Path::to_owned);
    let message = message.to_owned();
    let (mut sender, receiver) = oneshot::channel();
    tokio::spawn(async move {
        let turn = match &folder {
            None => Ok(None),
            Some(folder) => match select(pin!(turn(folder)), pin!(sender.closed())).await {
                Either::Left((turn, _)) => turn.map(Some),
                Either::Right(_) => return,
            },
        };
        let result = match turn {
            Ok(_turn) => session.commit(message).execute().await.map_err(Error::from),
            Err(e) => Err(e.into()),
        };
        drop(sender.send((result, session)));
    });
    receiver.await.expect("the commit does not panic")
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
