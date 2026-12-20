//! One Icechunk session per operation keeps reads consistent and updates atomic.

use std::sync::Arc;

use icechunk::{Repository, Store, format::Path, repository::VersionInfo, session::Session};
use tokio::sync::RwLock;

use crate::{DataType, Error, Level, Result, SnapshotId, Window, chunks, metadata};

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

    /// Read the latest snapshot in row-major order, starting at the northwest corner.
    pub async fn read(&self, layer: &str, window: Window) -> Result<Vec<f32>> {
        self.read_at(&self.latest().await?, layer, window).await
    }

    /// Read a fixed snapshot. Each read is limited to 2²⁸ cells (1 GiB of float32).
    pub async fn read_at(&self, id: &SnapshotId, layer: &str, window: Window) -> Result<Vec<f32>> {
        let store = self.reader(id).await?;
        let path = metadata::array_path(&store, layer, window).await?;
        chunks::read(&store, &path, window).await
    }

    /// Replace one window in one commit. NaN clears a cell.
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
    /// Overlapping edits apply in slice order. Callers supply projected values
    /// for each zone, including any overlap. Conflicting commits return an error.
    pub async fn update(&self, patches: &[Patch<'_>]) -> Result<SnapshotId> {
        let store = self.writer().await?;
        for patch in patches {
            let path = metadata::array_path(&store, patch.layer, patch.window).await?;
            chunks::write(&store, &path, patch.window, patch.values).await?;
        }
        commit(&store, "Update Grid62 raster data").await
    }

    pub(crate) async fn reader(&self, id: &SnapshotId) -> Result<Store> {
        let session = self
            .0
            .readonly_session(&VersionInfo::SnapshotId(id.clone()))
            .await?;
        metadata::checked(store(session).await).await
    }

    pub(crate) async fn writer(&self) -> Result<Store> {
        let session = self.0.writable_session("main").await?;
        metadata::checked(store(session).await).await
    }
}

async fn store(session: Session) -> Store {
    Store::from_session(Arc::new(RwLock::new(session))).await
}

pub(crate) async fn commit(store: &Store, message: impl Into<String>) -> Result<SnapshotId> {
    let session = store.session();
    let mut session = session.write().await;
    if !session.has_uncommitted_changes() {
        return Ok(session.snapshot_id().clone());
    }
    Ok(session.commit(message).execute().await?)
}
