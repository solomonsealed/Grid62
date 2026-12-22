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

use crate::{DataType, Error, LayerInfo, Level, Result, SnapshotId, Window, chunks, metadata};

/// A versioned grid on the `main` branch of an Icechunk repository.
#[derive(Debug)]
pub struct World(Repository);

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
        commit(&store, "Initialize Grid62").await?;
        Ok(Self(repository))
    }

    /// Open a Grid62 repository without making any changes.
    pub async fn open(repository: Repository) -> Result<Self> {
        let world = Self(repository);
        world.reader(&world.latest().await?).await?;
        Ok(world)
    }

    /// Access the underlying Icechunk repository, for example to tag a snapshot.
    pub fn repository(&self) -> &Repository {
        &self.0
    }

    /// Resolve `main` to an immutable snapshot ID.
    pub async fn latest(&self) -> Result<SnapshotId> {
        Ok(self.0.lookup_branch("main").await?)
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
        let store = self.writer().await?;
        metadata::create_layer(&store, name, level, units, data_type).await?;
        commit(&store, format!("Create layer {name}")).await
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
    /// for each zone, including any overlap. Conflicting commits return an error.
    /// Use [`Self::stage`] to include other Zarr data in the same commit.
    ///
    /// Chunks keep their stored data unless a patch changes one of their values.
    /// If none do, this returns the current snapshot without a commit.
    pub async fn update(&self, patches: &[Patch<'_>]) -> Result<SnapshotId> {
        let store = self.writer().await?;
        stage_patches(&store, patches).await?;
        commit(&store, "Update Grid62 raster data").await
    }

    /// Apply patches in order to the caller's writable Icechunk store without
    /// committing. Use [`Self::read_in`] to inspect the edits before publication.
    ///
    /// The store selects the repository and branch. Serialize edits to the
    /// session and release any session lock before calling Grid62. Commit only
    /// after all raster and application writes succeed.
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
        let session = self
            .0
            .readonly_session(&VersionInfo::SnapshotId(id.clone()))
            .await?;
        checked_store(session).await
    }

    pub(crate) async fn writer(&self) -> Result<Store> {
        let session = self.0.writable_session("main").await?;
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

pub(crate) async fn commit(store: &Store, message: impl Into<String>) -> Result<SnapshotId> {
    let session = store.session();
    let mut session = session.write().await;
    if !session.has_uncommitted_changes() {
        return Ok(session.snapshot_id().clone());
    }
    Ok(session.commit(message).execute().await?)
}
