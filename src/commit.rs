//! Save a session while other programs save to the same repository.

use std::{
    fs::{File, TryLockError},
    future::ready,
    io::{self, ErrorKind},
    path::PathBuf,
    pin::pin,
    sync::Arc,
};

use futures_util::{
    TryStreamExt,
    future::{Either, select},
};
use icechunk::{
    Repository, Store,
    conflicts::detector::ConflictDetector,
    format::snapshot::{SnapshotInfo, SnapshotProperties},
    repository::VersionInfo,
    session::{Session, SessionErrorKind},
};
use serde_json::Value;
use tokio::sync::{Mutex, MutexGuard, oneshot};

use crate::{Result, SnapshotId};

// Every failed try means that another writer saved, so this only stops a
// writer that keeps losing.
pub(crate) const TRIES: usize = 1000;

const LOCK: &str = "grid62.lock";
// Every save stores a random value of its own under this name in its snapshot.
const SAVE_ID: &str = "grid62_save_id";

/// Commit only if nothing was saved since the session was opened.
pub(crate) async fn commit_alone(
    repository: &Arc<Repository>,
    store: &Store,
    message: &str,
) -> Result<SnapshotId> {
    commit(repository, store, message, 1).await
}

/// Commit on top of other changes, unless they touch the same chunks or metadata.
pub(crate) async fn commit_merged(
    repository: &Arc<Repository>,
    store: &Store,
    message: &str,
) -> Result<SnapshotId> {
    commit(repository, store, message, TRIES).await
}

async fn commit(
    repository: &Arc<Repository>,
    store: &Store,
    message: &str,
    tries: usize,
) -> Result<SnapshotId> {
    let mut session = store.session().write_owned().await;
    if !session.has_uncommitted_changes() {
        return Ok(session.snapshot_id().clone());
    }
    let repository = repository.clone();
    let message = message.to_owned();
    let (mut caller, result) = oneshot::channel();
    // A task of its own holds the folder's lock. It always runs on, while the
    // caller may stop polling this save and wait for another one. Dropping a
    // commit does not stop a file write that has begun, so the task also
    // finishes that.
    tokio::spawn(async move {
        let save_id = SnapshotId::random().to_string().into();
        let result = run(
            &repository,
            &mut session,
            &message,
            &save_id,
            tries,
            &mut caller,
        )
        .await;
        drop(session);
        drop(caller.send(result));
    });
    result.await.expect("the commit does not panic")
}

async fn run(
    repository: &Repository,
    session: &mut Session,
    message: &str,
    save_id: &Value,
    mut tries: usize,
    caller: &mut oneshot::Sender<Result<SnapshotId>>,
) -> Result<SnapshotId> {
    let _turn = match select(pin!(caller.closed()), pin!(turn(folder(repository)))).await {
        // The caller dropped this save before it began, and sees no error.
        Either::Left(_) => return Err(io::Error::from(ErrorKind::Interrupted).into()),
        Either::Right((turn, _)) => turn?,
    };
    let properties = SnapshotProperties::from([(SAVE_ID.to_owned(), save_id.clone())]);
    loop {
        let commit = session.commit(message).properties(properties.clone());
        let conflict = match commit.execute().await {
            Ok(saved) => return Ok(saved),
            Err(e) => e,
        };
        let SessionErrorKind::Conflict {
            actual_parent: Some(tip),
            ..
        } = &conflict.kind
        else {
            return Err(conflict.into());
        };
        let base = session.snapshot_id();
        let Some(own) = own_version(repository, tip, base, save_id).await? else {
            return Err(conflict.into());
        };
        // The answer to a request can get lost after it saved. If another
        // writer saves before the next try, that looks like a conflict.
        if own != *base {
            let saved = VersionInfo::SnapshotId(own.clone());
            *session = repository.readonly_session(&saved).await?;
            return Ok(own);
        }
        tries -= 1;
        if tries == 0 || caller.is_closed() || !rebase(repository, session, tip, save_id).await? {
            return Err(conflict.into());
        }
    }
}

// Move the session onto the newest version. False if the branch was reset
// after `tip` was read.
async fn rebase(
    repository: &Repository,
    session: &mut Session,
    tip: &SnapshotId,
    save_id: &Value,
) -> Result<bool> {
    // A failed rebase can stop halfway. Move a copy, so that a refused session
    // stays on the version it was made from.
    let mut moved = session.clone();
    moved.rebase(&ConflictDetector).await?;
    let (newer, base) = (moved.snapshot_id(), session.snapshot_id());
    if newer != tip
        && own_version(repository, newer, base, save_id)
            .await?
            .is_none()
    {
        return Ok(false);
    }
    *session = moved;
    Ok(true)
}

// The newest version in the history of `tip` that this save made or is based
// on. None after a reset of the branch. The staged chunks can then hold edits
// that were undone.
async fn own_version(
    repository: &Repository,
    tip: &SnapshotId,
    base: &SnapshotId,
    save_id: &Value,
) -> Result<Option<SnapshotId>> {
    let own = |s: &SnapshotInfo| s.id == *base || s.metadata.get(SAVE_ID) == Some(save_id);
    let tip = VersionInfo::SnapshotId(tip.clone());
    let history = repository.ancestry(&tip).await?;
    let mut history = pin!(history.try_filter(|s| ready(own(s))));
    Ok(history.try_next().await?.map(|s| s.id))
}

// Object stores replace the newest version only if it is still the one that was
// checked. In a local folder Icechunk checks and replaces it in two steps.
fn folder(repository: &Repository) -> Option<PathBuf> {
    let info = repository.storage().storage_info();
    let (_, path) = info.fields.into_iter().find(|(name, _)| *name == "path")?;
    (info.backend_type == "local filesystem").then(|| path.into())
}

/// The right to save to a folder, until it is dropped or the program ends.
struct Turn {
    _task: MutexGuard<'static, ()>,
    _program: File,
}

async fn turn(folder: Option<PathBuf>) -> io::Result<Option<Turn>> {
    // One task at a time waits for other programs.
    static TASKS: Mutex<()> = Mutex::const_new(());
    let Some(folder) = folder else {
        return Ok(None);
    };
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
    Ok(Some(Turn {
        _task: task,
        _program: file,
    }))
}

#[cfg(test)]
mod tests {
    use icechunk::new_in_memory_storage;
    use tokio::sync::RwLock;

    use super::*;
    use crate::{Level::M100, Patch, Window, World, Zone};

    const LAYER: &str = "height";

    fn cell(col: usize) -> Window {
        Window::new(Zone::new(10).unwrap(), M100, 0, col, 1, 1).unwrap()
    }

    async fn create() -> World {
        let storage = new_in_memory_storage().await.unwrap();
        let repo = Repository::create(None, storage, Default::default(), None, true);
        let world = World::create(repo.await.unwrap()).await.unwrap();
        world.create_layer(LAYER, M100, "m").await.unwrap();
        world
    }

    // A session on the newest version with one edited cell.
    async fn edit(world: &World, col: usize) -> Session {
        let session = world.repository().writable_session("main").await.unwrap();
        let store = Store::from_session(Arc::new(RwLock::new(session))).await;
        let patch = Patch {
            layer: LAYER,
            window: cell(col),
            values: &[1.],
        };
        World::stage(&store, &[patch]).await.unwrap();
        store.session().read().await.clone()
    }

    #[tokio::test]
    async fn a_save_is_found_after_its_answer_got_lost() {
        let world = create().await;
        let mut session = edit(&world, 0).await;
        // A copy saves, so the session itself never hears of it. Then another
        // writer builds on the new value.
        let id = Value::from("id");
        let properties = SnapshotProperties::from([(SAVE_ID.to_owned(), id.clone())]);
        let mut copy = session.clone();
        let commit = copy.commit("Save").properties(properties);
        let saved = commit.execute().await.unwrap();
        let newer = world.write(LAYER, cell(0), &[2.]).await.unwrap();

        let (mut caller, _result) = oneshot::channel();
        let found = run(&world.0, &mut session, "Save", &id, TRIES, &mut caller).await;
        assert_eq!(found.unwrap(), saved);
        assert_eq!(*session.snapshot_id(), saved);
        assert_eq!(world.latest().await.unwrap(), newer);
    }

    #[tokio::test]
    async fn a_reset_right_before_the_merge_leaves_the_session_where_it_was() {
        let world = create().await;
        let before = world.latest().await.unwrap();
        let undone = world.write(LAYER, cell(0), &[1.]).await.unwrap();
        let mut session = edit(&world, 1).await;
        let tip = world.write(LAYER, cell(1000), &[1.]).await.unwrap();
        // The commit has already found `undone` in the history of `tip`.
        let reset = world.repository().reset_branch("main", &before, None);
        reset.await.unwrap();
        world.write(LAYER, cell(1000), &[2.]).await.unwrap();

        let moved = rebase(&world.0, &mut session, &tip, &Value::Null).await;
        assert!(!moved.unwrap());
        assert_eq!(*session.snapshot_id(), undone);
    }
}
