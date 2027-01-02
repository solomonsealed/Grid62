//! Read one snapshot any number of times, while `main` moves on.

use std::sync::Arc;

use icechunk::Store;

use crate::{
    Centres, Error, LayerInfo, Level, Overview, Result, SnapshotId, Window, World, chunks,
    commit::Shared, index::coordinates, metadata, mosaic::sample,
};

/// One snapshot, open for any number of reads.
///
/// Open it with [`World::at`]. Later saves never change what it returns, and
/// it can be shared between tasks. All methods check the layer and the arrays
/// that they read.
///
/// ```
/// # use grid62::{Level, Window, World, icechunk::{self, Repository}};
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// # let storage = icechunk::new_in_memory_storage().await?;
/// # let repo = Repository::create(storage).execute().await?;
/// # let world = World::create(repo).await?;
/// # world.create_layer("elevation", Level::M1, "m").await?;
/// # let window = Window::at_point(-122.3, 47.6, Level::M1)?;
/// # let survey = world.write("elevation", window, &[42.]).await?;
/// let view = world.at(&survey).await?;
/// world.write("elevation", window, &[43.]).await?;
/// assert_eq!(view.read("elevation", window).await?, [42.]);
///
/// let latest = world.at(&world.latest().await?).await?;
/// assert_eq!(latest.read("elevation", window).await?, [43.]);
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct View {
    id: SnapshotId,
    pub(crate) store: Store,
    pub(crate) shared: Arc<Shared>,
}

impl World {
    /// Open one snapshot for reading. Use [`Self::latest`] for the newest one.
    pub async fn at(&self, id: &SnapshotId) -> Result<View> {
        let store = self.reader(id).await?;
        let (id, shared) = (id.clone(), self.0.clone());
        Ok(View { id, store, shared })
    }
}

impl View {
    /// The snapshot that this view reads.
    pub fn id(&self) -> &SnapshotId {
        &self.id
    }

    /// Look up one layer without listing the catalog.
    pub async fn layer_info(&self, layer: &str) -> Result<LayerInfo> {
        metadata::layer_info(&self.store, layer).await
    }

    /// Read native cells in row-major order, starting at the northwest corner.
    ///
    /// Each read is limited to 2²⁸ cells (1 GiB of float32). It requests up to
    /// 16 chunks at a time and decodes them one by one.
    pub async fn read(&self, layer: &str, window: Window) -> Result<Vec<f32>> {
        let path = metadata::array_path(&self.store, layer, window).await?;
        chunks::read(&self.store, &path, window).await
    }

    /// Read a window of a stored overview. The returned source ID identifies
    /// the native data it represents, even after later native edits.
    pub async fn read_overview(&self, layer: &str, window: Window) -> Result<Overview> {
        let (zone, level) = (window.zone(), window.level());
        let info = metadata::layer(&self.store, layer).await?;
        let (source, reduction) = info.provenance(&self.store, zone, level).await?;
        let path = info.array(&self.store, zone, level).await?;
        let values = chunks::read(&self.store, &path, window).await?;
        Ok(Overview {
            source,
            reduction,
            values,
        })
    }

    /// List the stored chunks that a window touches, without reading raster
    /// data. See [`World::stored_chunks_at`] for details and an example.
    pub async fn stored_chunks(&self, layer: &str, window: Window) -> Result<Vec<[usize; 2]>> {
        let info = metadata::layer(&self.store, layer).await?;
        let (zone, level) = (window.zone(), window.level());
        if level != info.native {
            info.provenance(&self.store, zone, level).await?;
        }
        let array = info.array(&self.store, zone, level).await?;
        let [rows, cols] = window.chunk_ranges();
        Ok(coordinates(&self.store, &array)
            .await?
            .into_iter()
            .filter(|(r, c)| rows.contains(r) && cols.contains(c))
            .map(|(r, c)| [r, c])
            .collect())
    }

    /// Sample native cells at the centres of a [`MosaicGrid`](crate::MosaicGrid)
    /// or a [`MosaicPlan`](crate::MosaicPlan), across zone boundaries.
    ///
    /// Each centre selects the nearest cell in its primary zone. A centre on
    /// the edge between two cells selects the southern or eastern one. A missing
    /// value stays NaN, even when another zone overlaps the point. The result
    /// is in row-major order. A centre that cannot be projected fails the
    /// whole read, and a plan for another cell size returns [`Error::NoLevel`].
    ///
    /// Requests up to 16 source chunks at a time and decodes them one by one.
    ///
    /// ```no_run
    /// # use grid62::{Level, MosaicGrid, SnapshotId, World};
    /// # async fn example(world: &World, before: &SnapshotId, after: &SnapshotId) -> Result<(), grid62::Error> {
    /// // Read across zones 32 and 33 at 12°E.
    /// let grid = MosaicGrid::geographic([11.8, 59.95, 12.2, 60.05], [128, 256])?;
    /// let heights = world.at(after).await?.sample("elevation", &grid).await?;
    /// assert_eq!(heights.len(), 128 * 256);
    ///
    /// // Project the centres once to compare snapshots on the same grid.
    /// let plan = grid.plan(Level::M25)?;
    /// let a = world.at(before).await?.sample("elevation", &plan).await?;
    /// let b = world.at(after).await?.sample("elevation", &plan).await?;
    /// # Ok(()) }
    /// ```
    pub async fn sample(&self, layer: &str, centres: impl Into<Centres<'_>>) -> Result<Vec<f32>> {
        let centres = centres.into();
        let info = metadata::layer(&self.store, layer).await?;
        match centres.level() {
            Some(level) if level != info.native => Err(Error::NoLevel(layer.into(), level)),
            _ => sample(&self.store, &info, info.native, None, centres).await,
        }
    }

    /// Sample a stored overview at the centres of a [`MosaicGrid`](crate::MosaicGrid)
    /// or a [`MosaicPlan`](crate::MosaicPlan) for the same level.
    ///
    /// Addresses work as in [`sample`](Self::sample), with the nearest cell of
    /// the overview in the primary zone of each centre. Use
    /// [`XyzTile::overview_level`](crate::XyzTile::overview_level) to choose
    /// the level for a map tile.
    ///
    /// Native edits leave stored overviews unchanged. To find out whether they
    /// still match this snapshot, call [`overview_status`](Self::overview_status).
    /// All sampled zones must record the same source and reduction, otherwise
    /// this returns [`Error::Incompatible`]. The native level, and any level
    /// without a stored overview, returns [`Error::NoLevel`]. A plan for
    /// another level returns [`Error::PlanLevel`].
    ///
    /// ```
    /// # use grid62::{Level, Reduction, World, XyzTile, icechunk::{self, Repository}};
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// # let storage = icechunk::new_in_memory_storage().await?;
    /// # let repo = Repository::create(storage).execute().await?;
    /// # let world = World::create(repo).await?;
    /// # world.create_layer("elevation", Level::M100, "m").await?;
    /// # let bounds = [-123.0, 47.0, -121.0, 48.0];
    /// # let survey = world.write_from("elevation", bounds, Level::M100, |_, _| Some(9.)).await?;
    /// let id = world.rebuild_overviews("elevation", Reduction::Mean).await?;
    /// let view = world.at(&id).await?;
    /// let tile = XyzTile::new(7, 20, 44)?;
    /// if let Some(level) = tile.overview_level(Level::M100) {
    ///     let overview = view.sample_overview("elevation", level, &tile.grid()?).await?;
    ///     assert_eq!(level, Level::M500);
    ///     assert_eq!(overview.source, survey);
    ///     assert_eq!(overview.values.len(), 256 * 256);
    /// #   assert!(overview.values.contains(&9.));
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn sample_overview(
        &self,
        layer: &str,
        level: Level,
        centres: impl Into<Centres<'_>>,
    ) -> Result<Overview> {
        let centres = centres.into();
        if let Some(plan) = centres.level().filter(|plan| *plan != level) {
            return Err(Error::PlanLevel { plan, level });
        }
        let zone = centres.first_zone()?;
        let info = metadata::layer(&self.store, layer).await?;
        let (source, reduction) = info.provenance(&self.store, zone, level).await?;
        let provenance = Some((&source, reduction));
        let values = sample(&self.store, &info, level, provenance, centres).await?;
        Ok(Overview {
            source,
            reduction,
            values,
        })
    }
}
