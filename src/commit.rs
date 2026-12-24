//! Save a session while other programs save to the same repository.

use std::{
    fs::{self, File},
    future::{pending, ready},
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    pin::pin,
    sync::{Arc, LazyLock},
    thread,
};

use futures_util::{
    TryStreamExt,
    future::{Either, select},
};
use icechunk::{
    Repository, Store,
    conflicts::detector::ConflictDetector,
    format::{
        IcechunkFormatErrorKind,
        snapshot::{SnapshotInfo, SnapshotProperties},
    },
    repository::{RepositoryErrorKind, VersionInfo},
    session::{Session, SessionError, SessionErrorKind},
    storage::StorageErrorKind,
};
use serde_json::Value;
use tokio::{
    runtime::{Builder, Handle},
    sync::{Mutex, MutexGuard, oneshot},
    task::spawn_blocking,
};

use crate::{Error, Result, SnapshotId};

// Every failed try means that another writer saved, so this only stops a
// writer that keeps losing.
pub(crate) const TRIES: usize = 1000;

const LOCK: &str = "grid62.lock";
// "No locks available" has no `ErrorKind`.
const ENOLCK: i32 = if cfg!(target_os = "linux") { 37 } else { 77 };
// Every save stores a random value of its own under this name in its snapshot.
const SAVE_ID: &str = "grid62_save_id";

/// A repository and the folder that its writers lock.
#[derive(Debug)]
pub(crate) struct Shared {
    pub(crate) repository: Repository,
    folder: Option<PathBuf>,
}

impl Shared {
    pub(crate) fn new(repository: Repository) -> Arc<Self> {
        let folder = folder(&repository);
        Arc::new(Self { repository, folder })
    }
}

// Object stores replace the newest version only if it is still the one that was
// checked. In a local folder Icechunk checks and replaces it in two steps.
fn folder(repository: &Repository) -> Option<PathBuf> {
    let info = repository.storage().storage_info();
    let (_, path) = info.fields.into_iter().find(|(name, _)| *name == "path")?;
    // Like Icechunk, stay in this folder if the program changes its own.
    let full = || fs::canonicalize(&path).unwrap_or(path.clone().into());
    (info.backend_type == "local filesystem").then(full)
}

// Saves to folders run here. If the caller's runtime ended during a file write
// or stopped running its tasks, the lock would be free too early or never.
static FOLDERS: LazyLock<Handle> = LazyLock::new(|| {
    let runtime = Builder::new_current_thread().enable_all().build();
    let runtime = runtime.expect("the system can start a runtime");
    let handle = runtime.handle().clone();
    thread::spawn(move || runtime.block_on(pending::<()>()));
    handle
});

/// Commit only if nothing was saved since the session was opened.
pub(crate) async fn commit_alone(
    shared: &Arc<Shared>,
    store: &Store,
    message: &str,
) -> Result<SnapshotId> {
    commit(shared, store, message, 1).await
}

/// Commit on top of other changes, unless they touch the same chunks or metadata.
pub(crate) async fn commit_merged(
    shared: &Arc<Shared>,
    store: &Store,
    message: &str,
) -> Result<SnapshotId> {
    commit(shared, store, message, TRIES).await
}

async fn commit(
    shared: &Arc<Shared>,
    store: &Store,
    message: &str,
    tries: usize,
) -> Result<SnapshotId> {
    let mut session = store.session().write_owned().await;
    if !session.has_uncommitted_changes() {
        return Ok(session.snapshot_id().clone());
    }
    let shared = shared.clone();
    let message = message.to_owned();
    // Closes when the caller drops this future.
    let (mut caller, _open) = oneshot::channel();
    let runtime = match shared.folder {
        Some(_) => FOLDERS.clone(),
        None => Handle::current(),
    };
    // A task of its own always runs on, while the caller may stop polling this
    // save and wait for another one.
    let task = runtime.spawn(async move {
        let id = SnapshotId::random().to_string().into();
        run(&shared, &mut session, &message, &id, tries, &mut caller).await
    });
    // The caller's runtime cancels the task when it ends.
    let cancelled = |e| SessionError::capture(SessionErrorKind::ConcurrencyError(e));
    task.await.map_err(cancelled)?
}

async fn run(
    Shared { repository, folder }: &Shared,
    session: &mut Session,
    message: &str,
    save_id: &Value,
    mut tries: usize,
    caller: &mut oneshot::Sender<()>,
) -> Result<SnapshotId> {
    let _turn = match select(pin!(caller.closed()), pin!(turn(folder.clone()))).await {
        // The caller dropped this save before it began, and sees no error.
        Either::Left(_) => return Err(Error::Lock(ErrorKind::Interrupted.into())),
        Either::Right((turn, _)) => turn.map_err(Error::Lock)?,
    };
    let properties = SnapshotProperties::from([(SAVE_ID.to_owned(), save_id.clone())]);
    // The answer to a request can get lost after it saved. That looks like a
    // conflict if another writer saves before the next try.
    let (own, error) = loop {
        let commit = session.commit(message).properties(properties.clone());
        let error = match commit.execute().await {
            Ok(saved) => return Ok(saved),
            Err(e) => e,
        };
        let base = session.snapshot_id();
        let SessionErrorKind::Conflict {
            actual_parent: Some(tip),
            ..
        } = &error.kind
        else {
            break (newest_own(repository, session, save_id).await, error);
        };
        let Some(own) = own_version(repository, tip, base, save_id).await? else {
            break (None, error);
        };
        if own != *base {
            break (Some(own), error);
        }
        tries -= 1;
        if tries == 0 || caller.is_closed() || !rebase(repository, session, tip, save_id).await? {
            break (None, error);
        }
    };
    let own = own.ok_or(error)?;
    let saved = VersionInfo::SnapshotId(own.clone());
    if let Ok(saved) = repository.readonly_session(&saved).await {
        *session = saved;
    }
    Ok(own)
}

// Move the session onto the newest version. False if Icechunk cannot tell
// whether that is safe, or if the branch was reset after `tip` was read.
async fn rebase(
    repository: &Repository,
    session: &mut Session,
    tip: &SnapshotId,
    save_id: &Value,
) -> Result<bool> {
    // Icechunk does not compare what this session moved or replaced.
    let changes = session.status().await?;
    let mut created = changes.new_groups.iter().chain(&changes.new_arrays);
    let deleted = |p| changes.deleted_groups.contains(p) || changes.deleted_arrays.contains(p);
    if !changes.moved_nodes.is_empty() || created.any(deleted) {
        return Ok(false);
    }
    // A failed rebase can stop halfway. Move a copy, so that a refused session
    // stays on the version it was made from.
    let mut moved = session.clone();
    match moved.rebase(&ConflictDetector).await {
        Err(e) if history_changed(&e) => return Ok(false),
        result => result?,
    }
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

// Whether a version or its changes were not found, because the branch was reset
// or versions expired meanwhile. Icechunk then merges from the first version
// on, which may not contain the array of a conflict yet.
pub(crate) fn history_changed(error: &SessionError) -> bool {
    use SessionErrorKind::{BadSnapshotChainForDiff, ConflictingPathNotFound, RepositoryError};
    match &error.kind {
        BadSnapshotChainForDiff | ConflictingPathNotFound(_) => true,
        RepositoryError(kind) => not_found(kind),
        _ => false,
    }
}

pub(crate) fn not_found(error: &RepositoryErrorKind) -> bool {
    use IcechunkFormatErrorKind::SnapshotIdNotFound;
    use RepositoryErrorKind::{FormatError, SnapshotNotFound, StorageError};
    matches!(
        error,
        SnapshotNotFound { .. }
            | FormatError(SnapshotIdNotFound { .. })
            | StorageError(StorageErrorKind::ObjectNotFound)
    )
}

// The version that this save made, if it did and can be found.
async fn newest_own(
    repository: &Repository,
    session: &Session,
    save_id: &Value,
) -> Option<SnapshotId> {
    let base = session.snapshot_id();
    let tip = repository.lookup_branch(session.branch()?).await.ok()?;
    let own = own_version(repository, &tip, base, save_id).await.ok()??;
    (own != *base).then_some(own)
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

/// The right to save to a folder, until it is dropped or the program ends.
struct Turn {
    _program: File,
    _task: MutexGuard<'static, ()>,
}

async fn turn(folder: Option<PathBuf>) -> io::Result<Option<Turn>> {
    // One task at a time waits for other programs.
    static TASKS: Mutex<()> = Mutex::const_new(());
    let Some(folder) = folder else {
        return Ok(None);
    };
    let _task = TASKS.lock().await;
    let lock = move || {
        let _program = lock(&folder.join(LOCK))?;
        Ok(Some(Turn { _program, _task }))
    };
    spawn_blocking(lock).await?
}

fn lock(path: &Path) -> io::Result<File> {
    // Network drives lock only writable files. Another user's file may be
    // readable only, which is enough on a local disk.
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .or_else(|e| File::open(path).map_err(|_| e))?;
    match file.lock() {
        // Some network drives have no locks. Saving there works as before.
        Err(e) if e.kind() == ErrorKind::Unsupported || e.raw_os_error() == Some(ENOLCK) => (),
        result => result?,
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use std::env;

    use icechunk::{
        Storage, format::format_constants::SpecVersionBin, new_in_memory_storage,
        new_local_filesystem_storage,
    };

    use super::*;
    use crate::{DataType, Level::M100, Patch, Window, World, Zone, metadata::create_layer};

    const LAYER: &str = "height";

    fn cell(col: usize) -> Window {
        Window::new(Zone::new(10).unwrap(), M100, 0, col, 1, 1).unwrap()
    }

    // One version creates the layer together with the chunk of cell 2000.
    async fn create(storage: Arc<dyn Storage + Send + Sync>, format: SpecVersionBin) -> World {
        let repo = Repository::create(storage).spec_version(format).execute();
        let world = World::create(repo.await.unwrap()).await.unwrap();
        let store = world.writer().await.unwrap();
        let layer = create_layer(&store, LAYER, M100, "m", DataType::Float32);
        layer.await.unwrap();
        stage(&store, 2000).await;
        world.commit(&store, "Create").await.unwrap();
        world
    }

    async fn stage(store: &Store, col: usize) {
        let patch = Patch {
            layer: LAYER,
            window: cell(col),
            values: &[1.],
        };
        World::stage(store, &[patch]).await.unwrap();
    }

    // A session on the newest version with one edited cell.
    async fn edit(world: &World, col: usize) -> Session {
        let store = world.writer().await.unwrap();
        stage(&store, col).await;
        store.session().read().await.clone()
    }

    #[tokio::test]
    async fn a_save_is_found_after_its_answer_got_lost() {
        let folder = env::temp_dir().join(format!("grid62-lost-{}", std::process::id()));
        let storage = new_local_filesystem_storage(&folder).await.unwrap();
        let world = create(storage, SpecVersionBin::V2).await;
        let (mut caller, _open) = oneshot::channel();
        let snapshots = folder.join("snapshots");
        for broken in [false, true] {
            let id = Value::from(broken);
            let mut session = edit(&world, 0).await;
            // A copy saves, so the session itself never hears of it. Then
            // another writer builds on the new value.
            let mut copy = session.clone();
            let saved = run(&world.0, &mut copy, "Save", &id, TRIES, &mut caller).await;
            let saved = saved.unwrap();
            let newer = world.write(LAYER, cell(0), &[2.]).await.unwrap();
            if broken {
                // The next try fails before it can find a conflict.
                fs::rename(&snapshots, folder.join("moved")).unwrap();
                fs::write(&snapshots, "").unwrap();
                let id = Value::from("not saved");
                let mut other = session.clone();
                let lost = run(&world.0, &mut other, "Save", &id, TRIES, &mut caller).await;
                assert!(!lost.unwrap_err().is_conflict());
            }
            let found = run(&world.0, &mut session, "Save", &id, TRIES, &mut caller).await;
            assert_eq!(found.unwrap(), saved);
            assert_eq!(*session.snapshot_id(), saved);
            assert_eq!(world.latest().await.unwrap(), newer);
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[tokio::test]
    async fn a_reset_right_before_the_merge_leaves_the_session_where_it_was() {
        for format in [SpecVersionBin::V1, SpecVersionBin::V2] {
            let world = create(new_in_memory_storage().await.unwrap(), format).await;
            let before = world.latest().await.unwrap();
            let undone = world.write(LAYER, cell(0), &[1.]).await.unwrap();
            let sessions = [edit(&world, 1).await, edit(&world, 2001).await];
            let tip = world.write(LAYER, cell(1000), &[1.]).await.unwrap();
            // The commit has already found `undone` in the history of `tip`.
            let reset = world.repository().reset_branch("main", &before, None);
            reset.await.unwrap();
            world.write(LAYER, cell(1000), &[2.]).await.unwrap();

            for mut session in sessions {
                let moved = rebase(world.repository(), &mut session, &tip, &Value::Null).await;
                assert!(!moved.unwrap());
                assert_eq!(*session.snapshot_id(), undone);
            }
        }
    }

    #[tokio::test]
    async fn a_missing_version_means_that_the_history_changed() {
        for format in [SpecVersionBin::V1, SpecVersionBin::V2] {
            let world = create(new_in_memory_storage().await.unwrap(), format).await;
            let versions = [SnapshotId::random(), world.latest().await.unwrap()];
            let [gone, newest] = versions.map(VersionInfo::SnapshotId);
            let missing = world.repository().diff(&gone, &newest).await;
            assert!(history_changed(&missing.unwrap_err()));
        }
    }
}
