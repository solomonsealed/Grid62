//! Raster operations on pinned snapshots and caller-owned Icechunk sessions.

use std::sync::Arc;

use icechunk::{
    Repository, Store,
    format::Path,
    repository::VersionInfo,
    session::Session,
    store::{StoreError, StoreErrorKind},
};
use tokio::sync::RwLock;

use crate::{
    DataType, Error, LayerInfo, Level, Result, SnapshotId, Window, chunks,
    commit::{Shared, TRIES, commit_alone, commit_merged},
    metadata,
    task::run,
};

/// A versioned grid on the `main` branch of an Icechunk repository.
#[derive(Debug)]
pub struct World(pub(crate) Arc<Shared>);

/// One rectangular replacement in a batch of edits.
#[derive(Debug, Clone, Copy)]
pub struct Patch<'a> {
    /// Name of an existing layer.
    pub layer: &'a str,
    /// Cells in one projection at the layer's native resolution.
    pub window: Window,
    /// North-to-south rows of west-to-east values. NaN clears a cell.
    pub values: &'a [f32],
}

impl World {
    /// Initialize Grid62 on an empty `main` branch, refusing to overwrite any nodes.
    pub async fn create(repository: Repository) -> Result<Self> {
        let session = repository.writable_session("main").await?;
        let first = session
            .list_nodes(&Path::root())
            .await?
            .next()
            .transpose()?;
        if first.is_some() {
            return Err(Error::NotEmpty);
        }
        let store = store(session).await;
        metadata::initialize(&store).await?;
        let world = Self(Shared::new(repository));
        commit_alone(&world.0, &store, "Initialize Grid62").await?;
        Ok(world)
    }

    /// Open a Grid62 repository without making any changes.
    pub async fn open(repository: Repository) -> Result<Self> {
        let world = Self(Shared::new(repository));
        world.reader(&world.latest().await?).await?;
        Ok(world)
    }

    /// Access the underlying Icechunk repository, for example to tag a snapshot.
    pub fn repository(&self) -> &Repository {
        &self.0.repository
    }

    /// Resolve `main` to an immutable snapshot ID.
    pub async fn latest(&self) -> Result<SnapshotId> {
        Ok(self.repository().lookup_branch("main").await?)
    }

    /// Create a sparse float32 layer in all zones. Use `"1"` for dimensionless data.
    ///
    /// Names may contain ASCII letters, digits, underscores, dots and hyphens.
    /// Each layer has one native cell size. Unwritten cells read as NaN.
    pub async fn create_layer(&self, name: &str, level: Level, units: &str) -> Result<SnapshotId> {
        self.create_layer_with_type(name, level, units, DataType::Float32)
            .await
    }

    /// Create a layer with a specific storage type in every zone.
    ///
    /// Integer layers accept whole values in the range documented on [`DataType`]
    /// and NaN. Invalid values cause the entire update to fail.
    pub async fn create_layer_with_type(
        &self,
        name: &str,
        level: Level,
        units: &str,
        data_type: DataType,
    ) -> Result<SnapshotId> {
        let message = format!("Create layer {name}");
        let mut tries = 0;
        loop {
            let store = self.writer().await?;
            metadata::create_layer(&store, name, level, units, data_type).await?;
            if let Some(id) = self.save(&store, &message, &mut tries).await? {
                return Ok(id);
            }
        }
    }

    /// Look up one layer at a fixed snapshot without listing the catalog.
    ///
    /// Checks the Grid62 root and the named layer. Each data read still
    /// validates the arrays it uses.
    pub async fn layer_info_at(&self, id: &SnapshotId, layer: &str) -> Result<LayerInfo> {
        let store = self.reader(id).await?;
        metadata::layer_info(&store, layer).await
    }

    /// Look up one layer in the caller's read-only or writable Icechunk store.
    ///
    /// As with [`Self::read_in`], release session locks first and avoid
    /// concurrent edits while reading. The store selects the snapshot.
    pub async fn layer_info_in(store: &Store, layer: &str) -> Result<LayerInfo> {
        metadata::check_root(store).await?;
        metadata::layer_info(store, layer).await
    }

    /// Read the latest snapshot in row-major order, starting at the northwest corner.
    pub async fn read(&self, layer: &str, window: Window) -> Result<Vec<f32>> {
        self.read_at(&self.latest().await?, layer, window).await
    }

    /// Read a fixed snapshot. Each read is limited to 2²⁸ cells (1 GiB of float32).
    ///
    /// Requests up to 16 chunks at a time and decodes them one by one.
    pub async fn read_at(&self, id: &SnapshotId, layer: &str, window: Window) -> Result<Vec<f32>> {
        let store = self.reader(id).await?;
        read_window(&store, layer, window).await
    }

    /// Read a native window from the caller's Icechunk session, including
    /// any changes made by [`Self::stage`]. Accepts read-only and writable stores.
    ///
    /// The store selects the repository and snapshot. Grid62 validates its
    /// root, layer and array and applies the same limits as [`Self::read_at`].
    /// Release session locks before calling and avoid concurrent edits to
    /// the same session while the read spans multiple chunks.
    pub async fn read_in(store: &Store, layer: &str, window: Window) -> Result<Vec<f32>> {
        metadata::check_root(store).await?;
        read_window(store, layer, window).await
    }

    /// Replace one window in one commit. NaN clears a cell.
    ///
    /// Returns the current snapshot if every cell already holds its new value.
    pub async fn write(&self, layer: &str, window: Window, values: &[f32]) -> Result<SnapshotId> {
        self.update(&[Patch {
            layer,
            window,
            values,
        }])
        .await
    }

    /// Commit all windows together, including windows in different zones or layers.
    ///
    /// Overlapping edits apply in slice order. Consecutive patches contained in
    /// the same chunk share one load and flush. Callers supply projected values
    /// for each zone, including any overlap. Use [`Self::stage`] to include
    /// other Zarr data in the same commit.
    ///
    /// Several tasks and programs can save at the same time. Changes to
    /// different chunks are combined. If another program changed one of the
    /// same chunks, the patches are applied again on top of its version, so
    /// the later save decides a cell that both changed. To compute new values
    /// from the current ones, use [`Self::commit`].
    ///
    /// Chunks keep their stored data unless a patch changes one of their values.
    /// If none do, this returns the current snapshot without a commit.
    /// If you drop the future during the commit, the save can still finish.
    pub async fn update(&self, patches: &[Patch<'_>]) -> Result<SnapshotId> {
        let mut tries = 0;
        loop {
            let store = self.writer().await?;
            stage_patches(&store, patches).await?;
            let message = "Update Grid62 raster data";
            if let Some(id) = self.save(&store, message, &mut tries).await? {
                return Ok(id);
            }
        }
    }

    // None asks the caller to repeat its edit on the newest snapshot, because
    // another writer changed the same chunks. Callers keep the loop, since the
    // future of an async closure cannot move to a spawned task.
    pub(crate) async fn save(
        &self,
        store: &Store,
        message: &str,
        tries: &mut usize,
    ) -> Result<Option<SnapshotId>> {
        *tries += 1;
        match self.commit(store, message).await {
            Err(e) if e.is_conflict() && *tries < TRIES => Ok(None),
            result => result.map(Some),
        }
    }

    /// Save a session of this repository that was edited with [`Self::stage`],
    /// including any other data in it.
    ///
    /// Changes that other programs saved since the session was opened are kept
    /// if they touch other chunks and other Zarr metadata. If not, nothing is
    /// saved and [`Error::is_conflict`] is true for the error. Open a new
    /// session then and repeat the edit. The same goes for any other save if
    /// the session moved or replaced a group or an array. A change to a chunk
    /// that you only read goes unnoticed. Without changes, this returns the
    /// session's base snapshot.
    ///
    /// After another error, such as a lost connection, the save may still have
    /// worked. Look for it in the history, and do not commit the same session
    /// again. If you drop the future during the commit, the save can still
    /// finish.
    ///
    /// Prefer this to Icechunk's own commit. In a local folder, Icechunk can
    /// silently lose one of two simultaneous commits. Grid62 locks the folder.
    ///
    /// # Example
    ///
    /// Raise a cell by half a metre without undoing a change that another
    /// program makes in the meantime.
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use grid62::{Level, Patch, Window, World, icechunk::{self, Repository, Store}};
    /// # use tokio::sync::RwLock;
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// # let storage = icechunk::new_in_memory_storage().await?;
    /// # let repo = Repository::create(storage).execute().await?;
    /// # let world = World::create(repo).await?;
    /// # world.create_layer("elevation", Level::M1, "m").await?;
    /// # let window = Window::at_point(-122.3, 47.6, Level::M1)?;
    /// # world.write("elevation", window, &[42.]).await?;
    /// let saved = loop {
    ///     let session = world.repository().writable_session("main").await?;
    ///     let store = Store::from_session(Arc::new(RwLock::new(session))).await;
    ///     let height = World::read_in(&store, "elevation", window).await?[0];
    ///     let patch = Patch { layer: "elevation", window, values: &[height + 0.5] };
    ///     World::stage(&store, &[patch]).await?;
    ///     match world.commit(&store, "Raise the cell").await {
    ///         Err(e) if e.is_conflict() => continue,
    ///         result => break result?,
    ///     }
    /// };
    /// # assert_eq!(world.read_at(&saved, "elevation", window).await?, [42.5]);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn commit(&self, store: &Store, message: &str) -> Result<SnapshotId> {
        commit_merged(&self.0, store, message).await
    }

    /// Apply patches in order to the caller's writable Icechunk store without
    /// committing. Use [`Self::read_in`] to inspect the edits before publication.
    ///
    /// The store selects the repository and branch. Serialize edits to the
    /// session and release any session lock before calling Grid62. Save it with
    /// [`Self::commit`] after all raster and application writes succeed.
    ///
    /// # Errors
    ///
    /// A failed or cancelled call may leave earlier changes in the session.
    /// Drop all handles without committing, or call
    /// `store.session().write().await.discard_changes()?` to discard **all**
    /// pending changes, including application data.
    ///
    /// # Example
    ///
    /// ```
    #[doc = include_str!("../examples/session.rs")]
    /// ```
    pub async fn stage(store: &Store, patches: &[Patch<'_>]) -> Result<()> {
        metadata::check_root(store).await?;
        if store.read_only().await {
            return Err(StoreError::capture(StoreErrorKind::ReadOnly).into());
        }
        stage_patches(store, patches).await
    }

    pub(crate) async fn reader(&self, id: &SnapshotId) -> Result<Store> {
        let (shared, version) = (self.0.clone(), VersionInfo::SnapshotId(id.clone()));
        let session = run(async move { Ok(shared.repository.readonly_session(&version).await?) });
        checked_store(session.await?).await
    }

    pub(crate) async fn writer(&self) -> Result<Store> {
        let session = self.repository().writable_session("main").await?;
        checked_store(session).await
    }
}

async fn store(session: Session) -> Store {
    Store::from_session(Arc::new(RwLock::new(session))).await
}

async fn checked_store(session: Session) -> Result<Store> {
    let store = store(session).await;
    metadata::check_root(&store).await?;
    Ok(store)
}

async fn read_window(store: &Store, layer: &str, window: Window) -> Result<Vec<f32>> {
    let path = metadata::array_path(store, layer, window).await?;
    chunks::read(store, &path, window).await
}

// A patch crossing a chunk boundary always runs alone. Its full input must
// pass validation before the first of its chunks can be staged.
fn same_chunk(a: &Patch<'_>, b: &Patch<'_>) -> bool {
    use chunks::SIDE;
    let address = |w: Window| {
        let start = (w.row() / SIDE, w.col() / SIDE);
        let end = (
            (w.row() + w.rows() - 1) / SIDE,
            (w.col() + w.cols() - 1) / SIDE,
        );
        (start == end).then_some(start)
    };
    a.layer == b.layer
        && a.window.zone() == b.window.zone()
        && a.window.level() == b.window.level()
        && address(a.window).is_some_and(|key| address(b.window) == Some(key))
}

async fn stage_patches(store: &Store, patches: &[Patch<'_>]) -> Result<()> {
    for run in patches.chunk_by(same_chunk) {
        let first = run[0];
        let path = metadata::array_path(store, first.layer, first.window).await?;
        chunks::write_run(store, &path, first.window, first.values, &run[1..]).await?;
    }
    Ok(())
}
